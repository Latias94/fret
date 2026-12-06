use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use super::{
    FileTree, ProjectionSnapshot, ProjectionSource, UpgradeError, UpgradeFs, UpgradeState,
};
use crate::{
    registry_lock::{
        FRET_LOCK_FILE, ProjectionLock, read_package_mappings, valid_sha256, validate_relative_path,
    },
    sha256,
};

const STORE: &str = ".fret-upgrade";
static STAGES: AtomicU64 = AtomicU64::new(0);

/// Native import storage rooted at a workspace. The registry lock is the
/// publication pointer: one rename switches the package directory and snapshot
/// address together. Previous directories remain available as rollback backups.
#[derive(Debug)]
pub struct NativeUpgradeFs {
    root: PathBuf,
    package: String,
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

impl NativeUpgradeFs {
    pub fn new(
        workspace: impl AsRef<Path>,
        package: impl Into<String>,
    ) -> Result<Self, UpgradeError> {
        let root = workspace.as_ref().canonicalize()?;
        directory(&root)?;
        let package = package.into();
        fret_data::asset::PackageRoots::new()
            .insert(&package)
            .map_err(crate::registry_lock::LockReadError::from)?;
        Ok(Self { root, package })
    }

    /// Persist the first install projection. `base` is the exact trusted
    /// projection received from the registry, not a read of customized files.
    pub fn record_install(
        &mut self,
        source: ProjectionSource,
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

    fn lock_workspace(&self) -> io::Result<File> {
        #[cfg(unix)]
        let lock = File::open(&self.root)?;
        #[cfg(not(unix))]
        let lock = {
            let path = self.store()?.join("transaction.lock");
            reject_alias_if_present(&path)?;
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)?
        };
        lock.lock()?;
        Ok(lock)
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
        )
    }
}

impl UpgradeFs for NativeUpgradeFs {
    type Stage = NativeStage;

    fn read(&self) -> Result<UpgradeState, UpgradeError> {
        let lock = self.read_lock()?;
        let path = self.import_path(&lock)?;
        let parsed = ProjectionLock::read(&lock)?;
        let address = parsed
            .install_projections
            .get(&self.package)
            .ok_or_else(|| {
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
                fs::rename(stage.path(), &destination)?;
                stage.path = Some(destination);
                self.activate_lock(&pending)?;
                stage.path = None;
                return Ok(());
            }
            Err(error) => return Err(error.into()),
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

#[cfg(not(unix))]
fn reject_alias_if_present(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if alias(&metadata) => Err(invalid("path alias in upgrade store")),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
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
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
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
