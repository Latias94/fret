use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Write as _},
    path::{Component, Path, PathBuf},
};

use tempfile::{Builder, NamedTempFile, PersistError};

use crate::{CliResult, files::PinnedDirectory};

const BACKUP_PREFIX: &str = ".fret-rollback-backup-";

pub(super) struct Write {
    pub path: PathBuf,
    pub before: Option<Vec<u8>>,
    pub after: Vec<u8>,
}

/// Resolves a user path relative to a pinned canonical workspace, including missing suffixes.
pub(super) fn workspace_path(root: &Path, path: &Path) -> CliResult<PathBuf> {
    if root.canonicalize()? != root {
        return Err("workspace root changed".into());
    }
    let relative = if path.is_absolute() {
        path.strip_prefix(root)
            .map_err(|_| format!("{}: outside workspace", path.display()))?
    } else {
        path
    };
    let mut current = root.to_owned();
    for component in relative.components() {
        let name = match component {
            Component::Normal(name) => name,
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(
                    format!("{}: parent path traversal is forbidden", path.display()).into(),
                );
            }
            Component::Prefix(_) | Component::RootDir => {
                return Err(format!("{}: unexpected path prefix", path.display()).into());
            }
        };
        let bytes = name.as_encoded_bytes();
        if bytes.contains(&b':') || bytes.starts_with(b"\\") {
            return Err(format!("{}: unexpected path prefix", path.display()).into());
        }
        current.push(name);
        if !current.starts_with(root) {
            return Err(format!("{}: outside workspace", path.display()).into());
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if is_path_alias(&metadata) => {
                let target = current.canonicalize()?;
                if !target.starts_with(root) {
                    return Err(format!("{}: symlink escapes workspace", current.display()).into());
                }
                current = target;
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(current)
}

fn is_path_alias(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & REPARSE_POINT != 0 {
            return true;
        }
    }
    metadata.is_symlink()
}

pub(super) fn publish(root: &Path, writes: Vec<Write>) -> CliResult<()> {
    publish_checked(&PinnedDirectory::new(root)?, writes, || Ok(()), || Ok(()))
}

/// Stages new files and rollback bytes on the destination filesystems before publishing.
pub(super) fn publish_checked(
    root: &PinnedDirectory,
    writes: Vec<Write>,
    before_publish: impl FnOnce() -> CliResult<()>,
    after_publish: impl FnOnce() -> CliResult<()>,
) -> CliResult<()> {
    root.verify()?;
    let _lock = WorkspaceLock::new(root)?;
    let mut paths = BTreeSet::new();
    for write in &writes {
        verify_target(root, &write.path)?;
        if !paths.insert(&write.path) {
            return Err(format!("duplicate output path {}", write.path.display()).into());
        }
    }
    let mut dirs = Vec::new();
    let result = publish_staged(root, writes, before_publish, after_publish, &mut dirs);
    if result.is_err() {
        for dir in dirs.into_iter().rev() {
            if root.verify().is_ok() && dir.verify().is_ok() {
                let _ = fs::remove_dir(dir.path());
            }
        }
    }
    result
}

struct WorkspaceLock {
    _file: File,
    #[cfg(not(unix))]
    root: PinnedDirectory,
}

impl WorkspaceLock {
    fn new(root: &PinnedDirectory) -> CliResult<Self> {
        root.verify()?;
        #[cfg(unix)]
        {
            let file = File::open(root.path())?;
            if !root.matches(&file.metadata()?) {
                return Err("workspace root changed while opening the lock".into());
            }
            file.lock()?;
            root.verify()?;
            Ok(Self { _file: file })
        }
        #[cfg(not(unix))]
        {
            let path = root.path().join(".fret-transaction.lock");
            let file = File::options().write(true).create_new(true).open(&path)?;
            let lock = Self {
                _file: file,
                root: root.clone(),
            };
            root.verify()?;
            Ok(lock)
        }
    }
}

#[cfg(not(unix))]
impl Drop for WorkspaceLock {
    fn drop(&mut self) {
        // The default Windows share mode allows removing the file while the handle is open.
        if self.root.verify().is_ok() {
            let _ = fs::remove_file(self.root.path().join(".fret-transaction.lock"));
        }
    }
}

struct Staged {
    write: Write,
    parent: PinnedDirectory,
    replacement: NamedTempFile,
    original: Option<NamedTempFile>,
}

fn publish_staged(
    root: &PinnedDirectory,
    writes: Vec<Write>,
    before_publish: impl FnOnce() -> CliResult<()>,
    after_publish: impl FnOnce() -> CliResult<()>,
    dirs: &mut Vec<PinnedDirectory>,
) -> CliResult<()> {
    let mut staged = Vec::new();
    for write in writes {
        let path = &write.path;
        verify_target(root, path)?;
        verify_baseline(root.path(), path, write.before.as_deref())?;
        let parent = path.parent().ok_or("expected a file path")?;
        create_dirs(root, parent, dirs)?;
        let directory = pin_parent(root, parent)?;
        let permissions = fs::metadata(path).ok().map(|meta| meta.permissions());
        verify_parent(root, &directory)?;
        let replacement = stage(parent, ".fret-stage-", &write.after, permissions.clone())?;
        let original = write
            .before
            .as_deref()
            .map(|bytes| -> CliResult<_> {
                verify_parent(root, &directory)?;
                Ok(stage(parent, BACKUP_PREFIX, bytes, permissions)?)
            })
            .transpose()?;
        staged.push(Staged {
            write,
            parent: directory,
            replacement,
            original,
        });
    }
    root.verify()?;
    before_publish()?;
    let mut installed = Vec::new();
    for Staged {
        write,
        parent,
        replacement,
        original,
    } in staged
    {
        let path = &write.path;
        let result = verify_write(root, &parent, path, write.before.as_deref()).and_then(|()| {
            if write.before.is_some() {
                replacement.persist(path)?;
            } else {
                replacement.persist_noclobber(path)?;
            }
            Ok(())
        });
        if let Err(error) = result {
            return Err(publication_failed(
                root,
                installed,
                &format!("{}: {error}", path.display()),
            ));
        }
        installed.push((write, parent, original));
    }
    if let Err(error) = root
        .verify()
        .map_err(Into::into)
        .and_then(|()| after_publish())
        .and_then(|()| root.verify().map_err(Into::into))
    {
        return Err(publication_failed(root, installed, &error.to_string()));
    }
    Ok(())
}

type Installed = (Write, PinnedDirectory, Option<NamedTempFile>);

fn publication_failed(
    root: &PinnedDirectory,
    installed: Vec<Installed>,
    error: &str,
) -> Box<dyn std::error::Error> {
    rollback(root, installed)
        .map_or_else(
            |rollback| format!("{error}; rollback failed: {rollback}"),
            |()| format!("{error}; transaction rolled back"),
        )
        .into()
}

fn rollback(root: &PinnedDirectory, installed: Vec<Installed>) -> CliResult<()> {
    let mut errors = Vec::new();
    for (write, parent, backup) in installed.into_iter().rev() {
        let path = &write.path;
        let verified = verify_write(root, &parent, path, Some(&write.after));
        let preserve =
            |error: &str, original| recover_backup(root, &parent, &write, error, original);
        let result = match (verified, backup) {
            (Ok(()), Some(original)) => original
                .persist(path)
                .map(|_| ())
                .map_err(|error| preserve(&error.error.to_string(), error.file)),
            (Ok(()), None) => fs::remove_file(path).map_err(|error| error.to_string()),
            (Err(error), Some(original)) => Err(preserve(&error.to_string(), original)),
            (Err(error), None) => Err(error.to_string()),
        };
        if let Err(error) = result {
            errors.push(format!("{}: {error}", path.display()));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; ").into())
    }
}

fn recover_backup(
    root: &PinnedDirectory,
    parent: &PinnedDirectory,
    write: &Write,
    error: &str,
    mut original: NamedTempFile,
) -> String {
    if parent.verify().is_ok() {
        return keep_backup(error, original);
    }
    // The staged name can no longer be resolved safely. Keep those bytes and make
    // a recoverable copy under the verified workspace root if it is still reachable.
    original.disable_cleanup(true);
    let copy = || -> CliResult<NamedTempFile> {
        let bytes = write.before.as_deref().ok_or("missing rollback bytes")?;
        let permissions = original.as_file().metadata()?.permissions();
        root.verify()?;
        Ok(stage(root.path(), BACKUP_PREFIX, bytes, Some(permissions))?)
    };
    match copy() {
        Ok(backup) => keep_backup(error, backup),
        Err(copy_error) => format!(
            "{error}; backup kept with cleanup disabled (last known path: {}); recovery copy failed: {copy_error}",
            original.path().display(),
        ),
    }
}

fn keep_backup(error: &str, original: NamedTempFile) -> String {
    match original.keep() {
        Ok((_, path)) => format!("{error}; recovery file: {}", path.display()),
        Err(PersistError {
            error: keep,
            mut file,
        }) => {
            file.disable_cleanup(true);
            format!(
                "{error}; recovery file: {} (could not finalize: {keep})",
                file.path().display()
            )
        }
    }
}

fn verify_write(
    root: &PinnedDirectory,
    parent: &PinnedDirectory,
    path: &Path,
    before: Option<&[u8]>,
) -> CliResult<()> {
    verify_target(root, path)?;
    verify_baseline(root.path(), path, before)?;
    // The baseline read can span several syscalls. Recheck immediately before the write.
    verify_target(root, path)?;
    verify_parent(root, parent)
}

fn verify_target(root: &PinnedDirectory, path: &Path) -> CliResult<()> {
    root.verify()?;
    if !path.is_absolute() || path == root.path() || workspace_path(root.path(), path)? != path {
        return Err(format!(
            "{}: expected a canonical file inside workspace",
            path.display()
        )
        .into());
    }
    Ok(())
}

fn pin_parent(root: &PinnedDirectory, parent: &Path) -> CliResult<PinnedDirectory> {
    let directory = PinnedDirectory::new(parent)?;
    if directory.path() != parent || !parent.starts_with(root.path()) {
        return Err("output directory changed".into());
    }
    verify_parent(root, &directory)?;
    Ok(directory)
}

fn verify_parent(root: &PinnedDirectory, parent: &PinnedDirectory) -> CliResult<()> {
    parent.verify()?;
    root.verify()?;
    Ok(())
}

fn verify_baseline(root: &Path, path: &Path, bytes: Option<&[u8]>) -> CliResult<()> {
    let current = match crate::files::read_source(root, path) {
        Ok(current) => Some(current),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if current.as_deref() != bytes {
        return Err(format!("{}: file changed before publication", path.display()).into());
    }
    Ok(())
}

fn create_dirs(
    root: &PinnedDirectory,
    parent: &Path,
    created: &mut Vec<PinnedDirectory>,
) -> CliResult<()> {
    root.verify()?;
    if parent == root.path() {
        return Ok(());
    }
    if workspace_path(root.path(), parent)? != parent {
        return Err("output directory changed".into());
    }
    if !parent.exists() {
        let ancestor = parent.parent().ok_or("expected a workspace directory")?;
        create_dirs(root, ancestor, created)?;
        pin_parent(root, ancestor)?;
        fs::create_dir(parent)?;
        created.push(pin_parent(root, parent)?);
    }
    Ok(())
}

fn stage(
    parent: &Path,
    prefix: &str,
    bytes: &[u8],
    permissions: Option<fs::Permissions>,
) -> io::Result<NamedTempFile> {
    let mut file = Builder::new().prefix(prefix).tempfile_in(parent)?;
    file.write_all(bytes)?;
    if let Some(permissions) = permissions {
        file.as_file().set_permissions(permissions)?;
    }
    file.as_file().sync_all()?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publication_failure_rolls_back_all_prior_outputs() {
        let temp = tempfile::tempdir().unwrap();
        let root = PinnedDirectory::new(temp.path()).unwrap();
        let one = root.path().join("one");
        let two = root.path().join("two");
        let three = root.path().join("nested/three");
        fs::write(&one, b"original").unwrap();
        let writes = vec![
            Write {
                path: one.clone(),
                before: Some(b"original".to_vec()),
                after: b"changed".to_vec(),
            },
            Write {
                path: three.clone(),
                before: None,
                after: b"new".to_vec(),
            },
            Write {
                path: two.clone(),
                before: None,
                after: b"lost race".to_vec(),
            },
        ];
        let error = publish_checked(
            &root,
            writes,
            || {
                fs::write(&two, b"external")?;
                Ok(())
            },
            || panic!("an incomplete publication must not reach the post-check"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("rolled back"));
        assert_eq!(fs::read(one).unwrap(), b"original");
        assert_eq!(fs::read(two).unwrap(), b"external");
        assert!(!three.exists());
        assert!(!root.path().join("nested").exists());
    }

    #[test]
    fn workspace_paths_accept_only_scoped_components() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        assert_eq!(
            workspace_path(&root, Path::new("./sub/entry.fret")).unwrap(),
            root.join("sub/entry.fret")
        );
        for name in [
            "sub/../entry.fret",
            "sub/Z:entry.fret",
            "Z:entry.fret",
            "\\entry.fret",
        ] {
            assert!(workspace_path(&root, Path::new(name)).is_err(), "{name:?}");
        }
        assert!(workspace_path(&root, &root.with_extension("other").join("entry.fret")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn workspace_lock_rejects_a_replaced_directory_at_the_same_path() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("workspace");
        fs::create_dir(&path).unwrap();
        let root = PinnedDirectory::new(&path).unwrap();
        fs::rename(&path, temp.path().join("prior")).unwrap();
        fs::create_dir(path).unwrap();
        assert!(WorkspaceLock::new(&root).is_err());
        assert!(publish_checked(&root, Vec::new(), || Ok(()), || Ok(())).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn publication_rejects_a_rebound_output_parent() {
        let temp = tempfile::tempdir().unwrap();
        let root = PinnedDirectory::new(temp.path()).unwrap();
        let parent = root.path().join("nested");
        let other = root.path().join("other");
        fs::create_dir(&parent).unwrap();
        fs::create_dir(&other).unwrap();
        let write = || {
            vec![Write {
                path: parent.join("example"),
                before: None,
                after: b"new".to_vec(),
            }]
        };
        let replace_parent = || -> CliResult<()> {
            fs::rename(&parent, root.path().join("prior"))?;
            std::os::unix::fs::symlink(&other, &parent)?;
            Ok(())
        };
        assert!(publish_checked(&root, write(), replace_parent, || Ok(())).is_err());
        assert!(publish_checked(&root, write(), || Ok(()), || Ok(())).is_err());
        assert!(fs::read_dir(other).unwrap().next().is_none());
    }

    #[test]
    fn failed_restore_keeps_the_original_bytes_at_the_reported_path() {
        let temp = tempfile::tempdir().unwrap();
        let root = PinnedDirectory::new(temp.path()).unwrap();
        let path = root.path().join("entry");
        fs::write(&path, b"original").unwrap();
        let error = publish_checked(
            &root,
            vec![Write {
                path: path.clone(),
                before: Some(b"original".to_vec()),
                after: b"published".to_vec(),
            }],
            || Ok(()),
            || {
                assert_eq!(fs::read(&path)?, b"published");
                fs::write(&path, b"external edit")?;
                Err("post-publish check failed".into())
            },
        )
        .unwrap_err()
        .to_string();
        assert_eq!(fs::read(&path).unwrap(), b"external edit");
        let (message, backup) = error.split_once("recovery file: ").unwrap();
        assert!(
            message.contains("post-publish check failed") && message.contains("rollback failed")
        );
        let backup = Path::new(backup);
        assert_eq!(backup.parent(), path.parent());
        assert_eq!(fs::read(backup).unwrap(), b"original");
    }

    #[cfg(unix)]
    #[test]
    fn failed_restore_after_parent_moves_copies_recovery_bytes_to_the_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let root = PinnedDirectory::new(temp.path()).unwrap();
        let parent = root.path().join("nested");
        fs::create_dir(&parent).unwrap();
        let path = parent.join("entry");
        fs::write(&path, b"original").unwrap();
        let error = publish_checked(
            &root,
            vec![Write {
                path,
                before: Some(b"original".to_vec()),
                after: b"published".to_vec(),
            }],
            || Ok(()),
            || {
                fs::rename(&parent, root.path().join("moved"))?;
                Err("post-publish check failed".into())
            },
        )
        .unwrap_err()
        .to_string();
        let (_, backup) = error.split_once("recovery file: ").unwrap();
        let backup = Path::new(backup);
        assert_eq!(backup.parent(), Some(root.path()));
        assert_eq!(fs::read(backup).unwrap(), b"original");
        assert_eq!(
            fs::read(root.path().join("moved/entry")).unwrap(),
            b"published"
        );
    }
}
