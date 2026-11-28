use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use fret_data::asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri};
use notify::event::{AccessKind, AccessMode, EventKind};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use thiserror::Error;

/// Failure to open or watch an asset directory.
#[derive(Debug, Error)]
pub enum FsAssetError {
    #[error("asset directory `{path}`: {source}")]
    Root { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Watch(#[from] notify::Error),
}

/// Changes to fetched assets and any filesystem watcher errors seen during this poll.
#[derive(Debug, Default)]
pub struct AssetChanges {
    pub changed: Vec<AssetUri>,
    pub errors: Vec<notify::Error>,
}

#[derive(Debug)]
struct Snapshot {
    path: PathBuf,
    resolved: Option<PathBuf>,
    rev: u64,
    status: AssetStatus,
}

impl Snapshot {
    fn refresh(&mut self, root: &Path) -> bool {
        let resolved = match self.path.canonicalize() {
            Ok(resolved) => resolved,
            Err(error) => return self.update(read_error(error)),
        };
        if !resolved.starts_with(root) {
            return self.update(AssetStatus::Error(
                "asset resolves outside the watched directory".into(),
            ));
        }
        let status = match fs::metadata(&resolved) {
            Ok(meta) if meta.is_file() => match fs::read(&resolved) {
                Ok(bytes) => AssetStatus::Ready {
                    bytes: AssetBytes::Shared(bytes.into()),
                    rev: self.rev + 1,
                },
                Err(error) => read_error(error),
            },
            Ok(_) => AssetStatus::Error("expected a regular file".into()),
            Err(error) => read_error(error),
        };
        self.resolved = Some(resolved);
        self.update(status)
    }

    fn update(&mut self, next: AssetStatus) -> bool {
        let unchanged = match (&self.status, &next) {
            (AssetStatus::Ready { bytes: a, .. }, AssetStatus::Ready { bytes: b, .. }) => {
                a.as_ref() == b.as_ref()
            }
            (AssetStatus::Error(a), AssetStatus::Error(b)) => a == b,
            (AssetStatus::NotFound, AssetStatus::NotFound) => true,
            _ => false,
        };
        if unchanged {
            return false;
        }
        self.rev += 1;
        self.status = next;
        true
    }
}

fn read_error(error: io::Error) -> AssetStatus {
    if error.kind() == io::ErrorKind::NotFound {
        AssetStatus::NotFound
    } else {
        AssetStatus::Error(error.to_string().into())
    }
}

/// Synchronously serves assets from a recursively watched directory.
///
/// Package URIs map to directories named `@package` under `root`. `fetch` caches the
/// first snapshot, including failures, so a missing import can become ready on a later
/// poll. Call [`Self::poll_changes`] to advance snapshots and revisions.
#[derive(Debug)]
pub struct FsAssetProvider {
    _watcher: RecommendedWatcher,
    root: PathBuf,
    events: Receiver<notify::Result<Event>>,
    assets: HashMap<AssetUri, Snapshot>,
}

impl FsAssetProvider {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, FsAssetError> {
        Self::with_wakeup(root, || {})
    }

    /// Invokes `wake` on the watcher thread when new events are ready for the host to poll.
    pub fn with_wakeup(
        root: impl AsRef<Path>,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, FsAssetError> {
        let root = root.as_ref();
        let root = root.canonicalize().map_err(|source| FsAssetError::Root {
            path: root.to_owned(),
            source,
        })?;
        if !root.is_dir() {
            return Err(FsAssetError::Root {
                path: root,
                source: io::ErrorKind::NotADirectory.into(),
            });
        }
        let (send, events) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
            let ignored = result.as_ref().is_ok_and(|event| {
                !event.need_rescan()
                    && matches!(event.kind, EventKind::Access(kind)
                        if kind != AccessKind::Close(AccessMode::Write))
            });
            if !ignored && send.send(result).is_ok() {
                wake();
            }
        })?;
        watcher.watch(&root, RecursiveMode::Recursive)?;
        Ok(Self {
            _watcher: watcher,
            root,
            events,
            assets: HashMap::new(),
        })
    }

    /// Coalesces pending events, publishing a revision only for changed contents or status.
    pub fn poll_changes(&mut self) -> AssetChanges {
        let mut changes = AssetChanges::default();
        let mut paths = Vec::new();
        let mut rescan = false;
        #[cfg(target_os = "macos")]
        let mut rewatch = Vec::new();
        for event in self.events.try_iter() {
            match event {
                Ok(event) => {
                    rescan |= event.need_rescan() || event.paths.is_empty();
                    #[cfg(target_os = "macos")]
                    if matches!(
                        event.kind,
                        EventKind::Remove(_)
                            | EventKind::Modify(notify::event::ModifyKind::Name(_))
                    ) {
                        rewatch.extend(event.paths.iter().cloned());
                    }
                    paths.extend(event.paths);
                }
                Err(error) => {
                    rescan = true;
                    changes.errors.push(error);
                }
            }
        }
        if rescan || !paths.is_empty() {
            for (uri, asset) in &mut self.assets {
                let affected = rescan
                    || paths.iter().any(|path| {
                        asset.path.starts_with(path)
                            || asset.resolved.as_ref().is_some_and(|p| p.starts_with(path))
                    });
                if !affected {
                    continue;
                }
                // An atomic save can replace the inode that kqueue was watching.
                #[cfg(target_os = "macos")]
                if rewatch.contains(&asset.path)
                    && let Ok(path) = asset.path.canonicalize()
                    && path.starts_with(&self.root)
                    && path.is_file()
                    && let Err(error) = self._watcher.watch(&path, RecursiveMode::NonRecursive)
                {
                    changes.errors.push(error);
                }
                if asset.refresh(&self.root) {
                    changes.changed.push(uri.clone());
                }
            }
        }
        changes
    }
}

impl AssetProvider for FsAssetProvider {
    fn fetch(&mut self, uri: &str) -> AssetStatus {
        let uri = match AssetUri::new(uri) {
            Ok(uri) => uri,
            Err(error) => return AssetStatus::Error(error.to_string().into()),
        };
        self.assets
            .entry(uri)
            .or_insert_with_key(|uri| {
                let mut asset = Snapshot {
                    path: self.root.join(uri.as_str()),
                    resolved: None,
                    rev: 0,
                    status: AssetStatus::Pending,
                };
                asset.refresh(&self.root);
                asset
            })
            .status
            .clone()
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        self.assets.get(&AssetUri::new(uri).ok()?).map(|a| a.rev)
    }
}
