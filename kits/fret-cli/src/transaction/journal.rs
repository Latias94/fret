use serde::{Deserialize, Serialize};

use super::*;
use crate::files::read_source;

#[derive(Serialize, Deserialize)]
struct Journal {
    version: u32,
    files: Vec<Entry>,
    directories: Vec<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    path: PathBuf,
    parent_identity: Option<(u64, u64)>,
    before: Option<String>,
    after: String,
    backup: Option<PathBuf>,
    stage: PathBuf,
}

pub(super) fn prepare(
    root: &PinnedDirectory,
    items: &[Staged],
    dirs: &[PinnedDirectory],
) -> CliResult<()> {
    let relative =
        |path: &Path| -> CliResult<PathBuf> { Ok(path.strip_prefix(root.path())?.to_owned()) };
    let mut parents = BTreeSet::new();
    let files = items
        .iter()
        .map(|item| -> CliResult<_> {
            verify_parent(root, &item.parent)?;
            if parents.insert(item.parent.path()) {
                sync_dir(item.parent.path())?;
            }
            Ok(Entry {
                path: relative(&item.write.path)?,
                parent_identity: identity(item.parent.path())?,
                before: item.write.before.as_deref().map(fret_tooling::sha256),
                after: fret_tooling::sha256(&item.write.after),
                backup: item
                    .original
                    .as_ref()
                    .map(|file| relative(file.path()))
                    .transpose()?,
                stage: relative(item.replacement.path())?,
            })
        })
        .collect::<CliResult<_>>()?;
    let directories = dirs
        .iter()
        .map(|dir| relative(dir.path()))
        .collect::<CliResult<_>>()?;
    let bytes = serde_json::to_vec(&Journal {
        version: 1,
        files,
        directories,
    })?;
    root.verify()?;
    stage(root.path(), STAGE_PREFIX, &bytes, None)?
        .persist_noclobber(root.path().join(JOURNAL_FILE))?;
    sync_dir(root.path())?;
    Ok(())
}

pub(super) fn recover(root: &PinnedDirectory) -> CliResult<()> {
    let path = root.path().join(JOURNAL_FILE);
    if metadata(&path)?.is_none() {
        return Ok(());
    }
    let journal: Journal = serde_json::from_slice(&read_source(root.path(), &path)?)?;
    if journal.version != 1 {
        return Err("unsupported transaction journal version".into());
    }
    let mut errors = Vec::new();
    for entry in journal.files.iter().rev() {
        if let Err(error) = restore(root, entry) {
            errors.push(error.to_string());
        }
    }
    if !errors.is_empty() {
        return Err(format!(
            "{}: transaction recovery failed: {}",
            path.display(),
            errors.join("; ")
        )
        .into());
    }
    clear(root)?;
    for entry in &journal.files {
        let target = root.path().join(&entry.path);
        if let Some(backup) = &entry.backup
            && let Ok(path) = staged_path(root, &target, backup, BACKUP_PREFIX)
        {
            let _ = fs::remove_file(path);
        }
        if let Ok(path) = staged_path(root, &target, &entry.stage, STAGE_PREFIX) {
            let _ = fs::remove_file(path);
        }
    }
    for directory in journal.directories.iter().rev() {
        let path = root.path().join(directory);
        if verify_target(root, &path).is_ok() {
            let _ = fs::remove_dir(path);
        }
    }
    Ok(())
}

fn restore(root: &PinnedDirectory, entry: &Entry) -> CliResult<()> {
    let path = root.path().join(&entry.path);
    verify_target(root, &path)?;
    let current = if metadata(&path)?.is_some() {
        Some(read_source(root.path(), &path)?)
    } else {
        None
    };
    let digest = current.as_deref().map(fret_tooling::sha256);
    if digest == entry.before {
        return Ok(());
    }
    let parent = pin_parent(root, path.parent().ok_or("expected a recovery directory")?)?;
    if identity(parent.path())? != entry.parent_identity {
        return Err(format!("{}: transaction directory changed", parent.path().display()).into());
    }
    if digest.as_deref() != Some(&entry.after) {
        return Err(format!(
            "{}: file changed after interrupted publication",
            path.display()
        )
        .into());
    }
    let backup = entry
        .backup
        .as_ref()
        .map(|relative| -> CliResult<_> {
            let backup = staged_path(root, &path, relative, BACKUP_PREFIX)?;
            if Some(fret_tooling::sha256(&read_source(root.path(), &backup)?)) != entry.before {
                return Err("invalid transaction backup".into());
            }
            Ok(backup)
        })
        .transpose()?;
    verify_write(root, &parent, &path, current.as_deref())?;
    if let Some(backup) = backup {
        fs::rename(backup, &path)?;
    } else if entry.before.is_none() {
        fs::remove_file(&path)?;
    } else {
        return Err("missing transaction backup".into());
    }
    sync_dir(parent.path())?;
    Ok(())
}

fn staged_path(
    root: &PinnedDirectory,
    target: &Path,
    relative: &Path,
    prefix: &str,
) -> CliResult<PathBuf> {
    let path = root.path().join(relative);
    if path.parent() != target.parent()
        || !path
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().starts_with(prefix.as_bytes()))
    {
        return Err("invalid staged transaction path".into());
    }
    verify_target(root, &path)?;
    Ok(path)
}

pub(super) fn clear(root: &PinnedDirectory) -> CliResult<()> {
    root.verify()?;
    fs::remove_file(root.path().join(JOURNAL_FILE))?;
    sync_dir(root.path())?;
    Ok(())
}

fn identity(path: &Path) -> io::Result<Option<(u64, u64)>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let metadata = path.symlink_metadata()?;
        Ok(Some((metadata.dev(), metadata.ino())))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        Ok(Some((path.symlink_metadata()?.creation_time(), 0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_restores_replaced_files_and_removes_new_files_after_an_interruption() {
        let temp = tempfile::tempdir().unwrap();
        let root = PinnedDirectory::new(temp.path()).unwrap();
        let paths = [
            root.path().join("entry"),
            root.path().join("new"),
            root.path().join("peer"),
        ];
        fs::write(&paths[0], b"entry").unwrap();
        fs::write(&paths[2], b"peer").unwrap();
        let staged = paths
            .iter()
            .map(|path| {
                let before = fs::read(path).ok();
                Staged {
                    write: Write {
                        path: path.clone(),
                        before: before.clone(),
                        after: b"candidate".to_vec(),
                    },
                    parent: root.clone(),
                    version: metadata(path).unwrap(),
                    original: before
                        .as_deref()
                        .map(|bytes| stage(root.path(), BACKUP_PREFIX, bytes, None).unwrap()),
                    replacement: stage(root.path(), STAGE_PREFIX, b"candidate", None).unwrap(),
                }
            })
            .collect::<Vec<_>>();
        {
            let _lock = WorkspaceLock::new(&root).unwrap();
            prepare(&root, &staged, &[]).unwrap();
            for (index, mut file) in staged.into_iter().enumerate() {
                if let Some(backup) = &mut file.original {
                    backup.disable_cleanup(true);
                }
                file.replacement.disable_cleanup(true);
                if index < 2 {
                    file.replacement.persist(&file.write.path).unwrap();
                }
            }
        }
        assert_eq!(fs::read(&paths[0]).unwrap(), b"candidate");
        assert!(paths[1].exists());
        assert_eq!(fs::read(&paths[2]).unwrap(), b"peer");
        super::super::recover(&root).unwrap();
        super::super::recover(&root).unwrap();
        assert_eq!(fs::read(&paths[0]).unwrap(), b"entry");
        assert!(!paths[1].exists());
        assert_eq!(fs::read(&paths[2]).unwrap(), b"peer");
        assert!(!root.path().join(JOURNAL_FILE).exists());
        assert!(!fs::read_dir(root.path()).unwrap().any(|entry| {
            let entry = entry.unwrap();
            entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(b".fret-stage-")
                || entry
                    .file_name()
                    .as_encoded_bytes()
                    .starts_with(b".fret-rollback-backup-")
        }));
    }
}
