use std::collections::HashMap;
use std::fs;
use std::io;
#[cfg(target_os = "macos")]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use fret_data::asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri};
use notify::event::{AccessKind, AccessMode, EventKind, ModifyKind};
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
    resolved: Option<ResolvedAsset>,
    rev: u64,
    status: AssetStatus,
}

#[derive(Debug)]
struct ResolvedAsset {
    path: PathBuf,
    #[cfg(target_os = "macos")]
    watched_inode: Option<(u64, u64)>,
}

impl Snapshot {
    fn refresh(
        &mut self,
        root: &Path,
        #[cfg(target_os = "macos")] ensure_watch: impl FnOnce(&Path, (u64, u64), bool) -> bool,
    ) -> bool {
        let status = match self.read(
            root,
            #[cfg(target_os = "macos")]
            ensure_watch,
        ) {
            Ok((resolved, bytes)) => {
                self.resolved = Some(resolved);
                AssetStatus::Ready {
                    bytes,
                    rev: self.rev + 1,
                }
            }
            Err(status) => {
                self.resolved = None;
                status
            }
        };
        self.update(status)
    }

    fn read(
        &self,
        root: &Path,
        #[cfg(target_os = "macos")] ensure_watch: impl FnOnce(&Path, (u64, u64), bool) -> bool,
    ) -> Result<(ResolvedAsset, AssetBytes), AssetStatus> {
        let path = self.path.canonicalize().map_err(read_error)?;
        if !path.starts_with(root) {
            return Err(AssetStatus::Error(
                "asset resolves outside the watched directory".into(),
            ));
        }
        let meta = fs::metadata(&path).map_err(read_error)?;
        if !meta.is_file() {
            return Err(AssetStatus::Error("expected a regular file".into()));
        }

        #[cfg(target_os = "macos")]
        let watched_inode = {
            let inode = (meta.dev(), meta.ino());
            let stale = self.resolved.as_ref().is_none_or(|previous| {
                previous.path != path || previous.watched_inode != Some(inode)
            });
            ensure_watch(&path, inode, stale).then_some(inode)
        };
        let bytes = fs::read(&path).map_err(read_error)?;
        Ok((
            ResolvedAsset {
                path,
                #[cfg(target_os = "macos")]
                watched_inode,
            },
            AssetBytes::Shared(bytes.into()),
        ))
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

#[cfg(target_os = "macos")]
fn watch_file(
    watcher: &mut RecommendedWatcher,
    path: &Path,
    errors: &mut Vec<notify::Error>,
) -> bool {
    // kqueue reopens a registered filename and replaces its old descriptor.
    match watcher.watch(path, RecursiveMode::NonRecursive) {
        Ok(()) => true,
        Err(error) => {
            errors.push(error.add_path(path.to_owned()));
            false
        }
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
    #[cfg(target_os = "macos")]
    watch_errors: Vec<notify::Error>,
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
            #[cfg(target_os = "macos")]
            watch_errors: Vec::new(),
        })
    }

    /// Coalesces pending events, publishing a revision only for changed contents or status.
    pub fn poll_changes(&mut self) -> AssetChanges {
        let mut changes = AssetChanges::default();
        #[cfg(target_os = "macos")]
        changes.errors.append(&mut self.watch_errors);
        let mut paths = Vec::new();
        let mut rescan = false;
        let mut retry_unresolved = false;
        #[cfg(target_os = "macos")]
        let mut invalidated = Vec::new();
        for event in self.events.try_iter() {
            match event {
                Ok(event) => {
                    rescan |= event.need_rescan() || event.paths.is_empty();
                    let removed_or_renamed = matches!(
                        event.kind,
                        EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
                    );
                    let structural =
                        removed_or_renamed || matches!(event.kind, EventKind::Create(_));
                    // A dangling symlink may become valid when another directory changes.
                    retry_unresolved |= structural
                        || matches!(
                            event.kind,
                            EventKind::Modify(ModifyKind::Any | ModifyKind::Metadata(_))
                        );
                    #[cfg(target_os = "macos")]
                    for path in &event.paths {
                        // notify may report only one child from a coalesced directory write.
                        if structural && let Some(parent) = path.parent() {
                            paths.push(parent.to_owned());
                        }
                        if removed_or_renamed || event.kind == EventKind::Modify(ModifyKind::Any) {
                            invalidated.push(path.clone());
                        }
                        if !retry_unresolved
                            && matches!(event.kind, EventKind::Modify(ModifyKind::Data(_)))
                        {
                            retry_unresolved = path.is_dir();
                        }
                    }
                    paths.extend(event.paths);
                }
                Err(error) => {
                    rescan = true;
                    changes.errors.push(error);
                }
            }
        }
        if !rescan && paths.is_empty() {
            return changes;
        }
        #[cfg(target_os = "macos")]
        let mut rewatched = HashMap::new();
        for (uri, asset) in &mut self.assets {
            let affected = rescan
                || (retry_unresolved && asset.resolved.is_none())
                || paths.iter().any(|path| {
                    asset.path.starts_with(path)
                        || asset
                            .resolved
                            .as_ref()
                            .is_some_and(|resolved| resolved.path.starts_with(path))
                });
            if !affected {
                continue;
            }
            if asset.refresh(
                &self.root,
                #[cfg(target_os = "macos")]
                |path, inode, stale| {
                    let refresh_watch =
                        stale || rescan || invalidated.iter().any(|p| path.starts_with(p));
                    if refresh_watch && rewatched.get(path) != Some(&inode) {
                        if !watch_file(&mut self._watcher, path, &mut changes.errors) {
                            return false;
                        }
                        rewatched.insert(path.to_owned(), inode);
                    }
                    true
                },
            ) {
                changes.changed.push(uri.clone());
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
                // A Windows verbatim root needs native separators in every component.
                let mut path = self.root.clone();
                path.extend(uri.as_str().split('/'));
                let mut asset = Snapshot {
                    path,
                    resolved: None,
                    rev: 0,
                    status: AssetStatus::Pending,
                };
                asset.refresh(
                    &self.root,
                    #[cfg(target_os = "macos")]
                    |path, _, _| watch_file(&mut self._watcher, path, &mut self.watch_errors),
                );
                asset
            })
            .status
            .clone()
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        self.assets.get(&AssetUri::new(uri).ok()?).map(|a| a.rev)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn a_child_create_event_also_refreshes_ready_siblings() {
        use notify::event::CreateKind;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let descriptor = root.join("atlas.json");
        fs::write(&descriptor, b"old descriptor").unwrap();
        let mut assets = FsAssetProvider::new(&root).unwrap();
        assert!(matches!(
            assets.fetch("atlas.json"),
            AssetStatus::Ready { .. }
        ));
        assert!(matches!(assets.fetch("atlas.png"), AssetStatus::NotFound));
        let (send, events) = mpsc::channel();
        assets.events = events;

        fs::write(&descriptor, b"new descriptor").unwrap();
        let image = root.join("atlas.png");
        fs::write(&image, b"new image").unwrap();
        send.send(Ok(
            Event::new(EventKind::Create(CreateKind::File)).add_path(image)
        ))
        .unwrap();
        let mut changes = assets.poll_changes();
        assert!(changes.errors.is_empty());
        changes.changed.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        assert_eq!(
            changes
                .changed
                .iter()
                .map(AssetUri::as_str)
                .collect::<Vec<_>>(),
            ["atlas.json", "atlas.png"]
        );
    }

    #[test]
    fn failed_snapshot_refresh_discards_the_resolved_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("assets");
        fs::create_dir(&root).unwrap();
        let target = root.join("asset.fret");
        let outside = dir.path().join("outside.fret");
        fs::write(&outside, b"outside").unwrap();
        let mut snapshot = Snapshot {
            path: target.clone(),
            resolved: None,
            rev: 0,
            status: AssetStatus::Pending,
        };
        let refresh = |snapshot: &mut Snapshot| {
            snapshot.refresh(
                &root,
                #[cfg(target_os = "macos")]
                |_, _, _| true,
            );
        };

        fs::write(&target, b"inside").unwrap();
        refresh(&mut snapshot);
        assert!(snapshot.resolved.is_some());
        fs::remove_file(&target).unwrap();
        refresh(&mut snapshot);
        assert!(matches!(snapshot.status, AssetStatus::NotFound));
        assert!(snapshot.resolved.is_none());

        fs::write(&target, b"inside").unwrap();
        refresh(&mut snapshot);
        assert!(snapshot.resolved.is_some());
        fs::remove_file(&target).unwrap();
        fs::create_dir(&target).unwrap();
        refresh(&mut snapshot);
        assert!(matches!(snapshot.status, AssetStatus::Error(_)));
        assert!(snapshot.resolved.is_none());

        fs::remove_dir(&target).unwrap();
        fs::write(&target, b"inside").unwrap();
        refresh(&mut snapshot);
        assert!(snapshot.resolved.is_some());
        fs::remove_file(&target).unwrap();
        symlink(&outside, &target).unwrap();
        refresh(&mut snapshot);
        assert!(matches!(snapshot.status, AssetStatus::Error(_)));
        assert!(snapshot.resolved.is_none());
    }
}
