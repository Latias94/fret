use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use fret_tooling::{
    registry_lock::{
        FRET_LOCK_FILE, read_package_mappings, read_projection_hashes, valid_sha256,
        validate_relative_path,
    },
    sha256,
    upgrade::{FileTree, ProjectionSnapshot, UpgradeError, UpgradeFs, UpgradeState},
};

use crate::{
    files::PinnedDirectory,
    transaction::{WorkspaceLock, sync_dir},
};

const STORE: &str = ".fret-upgrade";
static STAGES: AtomicU64 = AtomicU64::new(0);

/// Native import storage rooted at a workspace. The registry lock is the
/// publication pointer: one rename switches the package directory and snapshot
/// address together. Previous directories remain available as rollback backups.
pub(crate) struct NativeUpgradeFs<'a> {
    root: PathBuf,
    package: String,
    precommit: Option<Box<dyn FnOnce() -> Result<(), UpgradeError> + 'a>>,
}

#[derive(Debug)]
pub struct NativeStage {
    path: Option<PathBuf>,
}

impl NativeStage {
    fn new(parent: &Path) -> io::Result<Self> {
        for _ in 0..128 {
            let number = STAGES.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(".fret-stage-{}-{number}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path: Some(path) }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "no free staging directory",
        ))
    }

    fn path(&self) -> &Path {
        self.path.as_deref().expect("stage has not been published")
    }
}

impl Drop for NativeStage {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = fs::remove_dir_all(path);
        }
    }
}

impl<'a> NativeUpgradeFs<'a> {
    pub fn new(
        workspace: impl AsRef<Path>,
        package: impl Into<String>,
    ) -> Result<Self, UpgradeError> {
        let root = workspace.as_ref().canonicalize()?;
        directory(&root)?;
        let package = package.into();
        fret_data::asset::PackageRoots::new()
            .insert(&package)
            .map_err(fret_tooling::registry_lock::LockReadError::from)?;
        Ok(Self {
            root,
            package,
            precommit: None,
        })
    }

    pub(super) fn before_activate(
        &mut self,
        check: impl FnOnce() -> Result<(), UpgradeError> + 'a,
    ) {
        self.precommit = Some(Box::new(check));
    }

    /// Persist the first install projection. `base` is the exact trusted
    /// projection received from the registry, not a read of customized files.
    #[cfg(test)]
    fn record_install(
        &mut self,
        source: fret_tooling::upgrade::ProjectionSource,
        base: &FileTree,
    ) -> Result<(), UpgradeError> {
        if self.package != source.package {
            return Err(UpgradeError::Integrity(
                "snapshot package does not match the selected import".into(),
            ));
        }
        let _guard = self.lock_workspace()?;
        let lock = self.read_lock()?;
        let path = self.import_path(&lock)?;
        let files = read_tree(&path)?;
        let state = UpgradeState::capture(&lock, source, base, &files)?;
        self.write_objects(&state)?;
        let pending = self.stage_lock(&state.lock)?;
        if self.read_lock()? != lock || read_tree(&path)? != files {
            return Err(UpgradeError::Stale);
        }
        self.activate_lock(&pending)?;
        Ok(())
    }

    fn import_path(&self, lock: &[u8]) -> Result<PathBuf, UpgradeError> {
        let packages = read_package_mappings(lock)?;
        let path = packages.get(&self.package).ok_or_else(|| {
            UpgradeError::Integrity(format!("no import directory for {}", self.package))
        })?;
        let folded = path.to_lowercase();
        if overlaps(&folded, STORE)
            || overlaps(&folded, FRET_LOCK_FILE)
            || packages.iter().any(|(package, other)| {
                package != &self.package && overlaps(&folded, &other.to_lowercase())
            })
        {
            return Err(UpgradeError::Integrity(format!(
                "overlapping import directory {path:?}"
            )));
        }
        let mut parent = self.root.clone();
        directory(&parent)?;
        let mut segments = path.split('/').peekable();
        while let Some(segment) = segments.next() {
            parent.push(segment);
            if segments.peek().is_some() {
                directory(&parent)?;
            }
        }
        Ok(parent)
    }

    fn read_lock(&self) -> io::Result<Vec<u8>> {
        read_file(&self.root.join(FRET_LOCK_FILE))
    }

    fn lock_workspace(&self) -> io::Result<WorkspaceLock> {
        let error = |error: Box<dyn std::error::Error>| io::Error::other(error.to_string());
        WorkspaceLock::new(&PinnedDirectory::new(&self.root).map_err(error)?).map_err(error)
    }

    fn store(&self) -> io::Result<PathBuf> {
        directory(&self.root)?;
        let store = self.root.join(STORE);
        ensure_directory(&store)?;
        Ok(store)
    }

    fn write_objects(&self, state: &UpgradeState) -> Result<(), UpgradeError> {
        let snapshot = state.projection()?;
        if snapshot.source.package != self.package {
            return Err(UpgradeError::Integrity(
                "projection package differs from the file store".into(),
            ));
        }
        let store = self.store()?;
        for (path, bytes) in &state.base {
            write_object(&store, &snapshot.base_files[path].sha256, bytes)?;
        }
        write_object(&store, &sha256(&state.snapshot), &state.snapshot)?;
        Ok(())
    }

    fn stage_lock(&self, bytes: &[u8]) -> io::Result<NativeStage> {
        let pending = NativeStage::new(&self.root)?;
        write_file(&pending.path().join(FRET_LOCK_FILE), bytes)?;
        Ok(pending)
    }

    fn activate_lock(&self, pending: &NativeStage) -> io::Result<()> {
        fs::rename(
            pending.path().join(FRET_LOCK_FILE),
            self.root.join(FRET_LOCK_FILE),
        )?;
        sync_dir(&self.root)
    }
}

impl UpgradeFs for NativeUpgradeFs<'_> {
    type Stage = NativeStage;

    fn read(&self) -> Result<UpgradeState, UpgradeError> {
        let lock = self.read_lock()?;
        let path = self.import_path(&lock)?;
        let parsed = read_projection_hashes(&lock)?;
        let address = parsed.get(&self.package).ok_or_else(|| {
            UpgradeError::Integrity(format!("{} has no recorded projection", self.package))
        })?;
        let store = self.root.join(STORE);
        directory(&store)?;
        let bytes = read_object(&store, address)?;
        let snapshot: ProjectionSnapshot = serde_json::from_slice(&bytes)?;
        if snapshot.source.package != self.package {
            return Err(UpgradeError::Integrity(
                "snapshot package does not match the lock".into(),
            ));
        }
        let base = snapshot
            .base_files
            .iter()
            .map(|(path, file)| Ok((path.clone(), read_object(&store, &file.sha256)?)))
            .collect::<Result<_, UpgradeError>>()?;
        let files = read_tree(&path)?;
        if self.read_lock()? != lock {
            return Err(UpgradeError::Stale);
        }
        Ok(UpgradeState {
            files,
            lock,
            snapshot: bytes,
            base,
        })
    }

    fn stage(&mut self, replacement: &UpgradeState) -> io::Result<Self::Stage> {
        let destination = self
            .import_path(&replacement.lock)
            .map_err(io::Error::other)?;
        let parent = destination
            .parent()
            .ok_or_else(|| invalid("missing staging parent"))?;
        NativeStage::new(parent)
    }

    fn write(&mut self, stage: &mut Self::Stage, path: &str, bytes: &[u8]) -> io::Result<()> {
        validate_relative_path(path).map_err(io::Error::other)?;
        let mut target = stage.path().to_owned();
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            target.push(part);
            if parts.peek().is_some() {
                ensure_directory(&target)?;
            }
        }
        write_file(&target, bytes)
    }

    fn read_stage(&self, stage: &Self::Stage) -> io::Result<FileTree> {
        read_tree(stage.path())
    }

    fn publish(
        &mut self,
        mut stage: Self::Stage,
        expected: &UpgradeState,
        replacement: &UpgradeState,
    ) -> Result<(), UpgradeError> {
        let _guard = self.lock_workspace()?;
        if &self.read()? != expected {
            return Err(UpgradeError::Stale);
        }
        if self.read_stage(&stage)? != replacement.files {
            return Err(UpgradeError::StageMismatch);
        }
        let destination = self.import_path(&replacement.lock)?;
        if self.import_path(&expected.lock)? == destination {
            return Err(UpgradeError::Integrity(
                "publication must switch import directories".into(),
            ));
        }
        self.write_objects(replacement)?;
        let pending = self.stage_lock(&replacement.lock)?;
        match fs::symlink_metadata(&destination) {
            Ok(_) => {
                if read_tree(&destination)? != replacement.files {
                    return Err(UpgradeError::Stale);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                sync_tree(stage.path())?;
                fs::rename(stage.path(), &destination)?;
                stage.path = None;
                sync_dir(
                    destination
                        .parent()
                        .ok_or_else(|| invalid("missing generation parent"))?,
                )?;
            }
            Err(error) => return Err(error.into()),
        }
        if let Some(precommit) = self.precommit.take() {
            precommit()?;
        }
        if &self.read()? != expected || read_tree(&destination)? != replacement.files {
            return Err(UpgradeError::Stale);
        }
        self.activate_lock(&pending)?;
        Ok(())
    }
}

fn overlaps(left: &str, right: &str) -> bool {
    left == right
        || left
            .strip_prefix(right)
            .is_some_and(|tail| tail.starts_with('/'))
        || right
            .strip_prefix(left)
            .is_some_and(|tail| tail.starts_with('/'))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn alias(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

fn directory(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() && !alias(&metadata) {
        Ok(())
    } else {
        Err(invalid("expected a real upgrade directory"))
    }
}

fn ensure_directory(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => directory(path),
        Err(error) => Err(error),
    }
}

fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || alias(&metadata) {
        return Err(invalid("expected a regular upgrade file"));
    }
    fs::read(path)
}

fn write_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().create_new(true).write(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn read_object(store: &Path, digest: &str) -> Result<Vec<u8>, UpgradeError> {
    if !valid_sha256(digest) {
        return Err(UpgradeError::Integrity("invalid content address".into()));
    }
    let bytes = read_file(&store.join(digest))?;
    if sha256(&bytes) != digest {
        return Err(UpgradeError::Integrity(format!(
            "invalid content at SHA-256 {digest}"
        )));
    }
    Ok(bytes)
}

fn write_object(store: &Path, digest: &str, bytes: &[u8]) -> Result<(), UpgradeError> {
    let path = store.join(digest);
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            if read_object(store, digest)? != bytes {
                return Err(UpgradeError::Integrity(
                    "different bytes at one content address".into(),
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let stage = NativeStage::new(store)?;
            let object = stage.path().join(digest);
            write_file(&object, bytes)?;
            fs::rename(object, path)?;
            sync_dir(store)?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn sync_tree(root: &Path) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            sync_tree(&entry.path())?;
        }
    }
    sync_dir(root)
}

fn read_tree(root: &Path) -> io::Result<FileTree> {
    directory(root)?;
    let mut files = FileTree::new();
    let mut pending = vec![(String::new(), root.to_owned())];
    while let Some((prefix, dir)) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let file_name = entry
                .file_name()
                .into_string()
                .map_err(|_| invalid("non-UTF-8 import path"))?;
            let path = if prefix.is_empty() {
                file_name
            } else {
                format!("{prefix}/{file_name}")
            };
            validate_relative_path(&path).map_err(io::Error::other)?;
            let metadata = entry.path().symlink_metadata()?;
            if alias(&metadata) {
                return Err(invalid("path alias in import directory"));
            }
            if metadata.is_dir() {
                pending.push((path, entry.path()));
            } else {
                files.insert(path, read_file(&entry.path())?);
            }
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_tooling::upgrade::{ProjectionSource, UpgradeReceipt, apply, plan, rollback};
    use std::collections::BTreeMap;
    const PACKAGE: &str = "@vendor/ui";
    const LOCK: &[u8] = br#"{
  "schema_version": 1,
  "packages": { "@vendor/ui": "imports/vendor/ui" },
  "installs": [],
  "host_metadata": { "keep": true }
}"#;
    const BASE: &str = concat!(
        "@fret(1)\r\n",
        "skin PanelSkin {\r\n",
        "    when .hover {\r\n",
        "        color: #fff\r\n",
        "        opacity: 0.5\r\n",
        "    }\r\n",
        "}\r\n",
        "\r\n",
        "export component Panel() {\r\n",
        "    /// The public panel.\r\n",
        "    row &panel(skin: PanelSkin, w: 80px) {\r\n",
        "        text(\"base\") as export part caption: Skin<Typography>\r\n",
        "    }\r\n",
        "}\r\n",
    );

    fn source(version: &str) -> ProjectionSource {
        ProjectionSource {
            package: PACKAGE.into(),
            version: version.into(),
            revision: format!("registry-{version}"),
            entry: "src/panel.fret".into(),
        }
    }

    const MANIFEST: &str = r#"[package]
name = "@vendor/ui"
version = "1.0.0"
role = "library"
[exports]
"." = "src/panel.fret"
"#;

    fn tree(text: &str) -> FileTree {
        BTreeMap::from([
            ("fret.toml".into(), MANIFEST.as_bytes().to_vec()),
            ("src/panel.fret".into(), text.as_bytes().to_vec()),
            ("icons/mark.bin".into(), vec![0xff, 0, 0xfe]),
        ])
    }

    #[test]
    fn native_transaction_switches_import_and_snapshot_then_restores_the_original() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let original = root.join("imports/vendor/ui");
        fs::create_dir_all(original.join("icons")).unwrap();
        fs::create_dir_all(original.join("src")).unwrap();
        fs::create_dir(original.join("empty")).unwrap();
        for (path, bytes) in tree(BASE) {
            fs::write(original.join(path), bytes).unwrap();
        }
        fs::write(root.join("fret-lock.json"), LOCK).unwrap();

        let mut disk = NativeUpgradeFs::new(&root, PACKAGE).unwrap();
        disk.record_install(source("1"), &tree(BASE)).unwrap();
        let local = BASE.replace("80px", "110px");
        fs::write(original.join("src/panel.fret"), &local).unwrap();
        let before = disk.read().unwrap();

        let invalid = BASE.replace("w: 80px", "w: true");
        let invalid = plan(&before, &source("2"), &tree(&invalid)).unwrap();
        assert!(matches!(
            apply(&mut disk, &invalid),
            Err(UpgradeError::Conflicts)
        ));
        assert_eq!(disk.read().unwrap(), before);
        let broken = BASE.replace("opacity: 0.5", "opacity: true");
        let invalid = plan(&before, &source("2"), &tree(&broken)).unwrap();
        assert!(matches!(
            apply(&mut disk, &invalid),
            Err(UpgradeError::Validation { .. })
        ));
        assert_eq!(disk.read().unwrap(), before);
        assert_eq!(fs::read_dir(original.parent().unwrap()).unwrap().count(), 1);

        let upstream = tree(&BASE.replace("opacity: 0.5", "opacity: 0.8"));
        let mut upgrade = plan(&before, &source("2"), &upstream).unwrap();
        let dependency = root.join("dependency.fret");
        fs::write(&dependency, b"original dependency").unwrap();
        upgrade.pin_inputs(sha256(&fs::read(&dependency).unwrap()));
        let mut guarded = NativeUpgradeFs::new(&root, PACKAGE).unwrap();
        guarded.before_activate(|| upgrade.verify_inputs(&sha256(&fs::read(&dependency)?)));
        let stale = fret_tooling::upgrade::apply_checked(&mut guarded, &upgrade, |_, _| {
            fs::write(&dependency, b"changed after staging")?;
            Ok(())
        });
        assert!(matches!(stale, Err(UpgradeError::Stale)));
        assert_eq!(disk.read().unwrap(), before);
        let receipt = apply(&mut disk, &upgrade).unwrap().unwrap();
        let after = disk.read().unwrap();
        let active = root.join(&read_package_mappings(&after.lock).unwrap()[PACKAGE]);
        assert_ne!(original, active);
        assert_eq!(original.parent(), active.parent());
        assert_eq!(
            fs::read(original.join("src/panel.fret")).unwrap(),
            local.as_bytes()
        );
        assert!(original.join("empty").is_dir());
        assert_eq!(
            fs::read(active.join("src/panel.fret")).unwrap(),
            after.files["src/panel.fret"]
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&after.lock).unwrap()["host_metadata"],
            serde_json::json!({ "keep": true })
        );

        let encoded = serde_json::to_vec(&receipt).unwrap();
        let receipt: UpgradeReceipt = serde_json::from_slice(&encoded).unwrap();
        let mut reopened = NativeUpgradeFs::new(&root, PACKAGE).unwrap();
        rollback(&mut reopened, &receipt).unwrap();
        assert_eq!(reopened.read().unwrap(), before);
        assert_eq!(fs::read(root.join("fret-lock.json")).unwrap(), before.lock);
        assert!(original.join("empty").is_dir());
        apply(&mut reopened, &upgrade).unwrap().unwrap();
        assert_eq!(reopened.read().unwrap(), after);
        assert!(plan(&after, &source("2"), &upstream).unwrap().is_empty());
    }
}
