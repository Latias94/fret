use crate::records;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Debug;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use fret_data::asset::{
    AssetBytes, AssetProvider, AssetStatus, AssetUri, PackageRootError, PackageRoots,
};
use notify::{Config, Event, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};
use thiserror::Error;

#[cfg(target_os = "macos")]
#[path = "atomic_save.rs"]
mod atomic_save;

const MAX_ASSET_BYTES: u64 = 64 * 1024 * 1024;
const MAX_LINK_HOPS: usize = 40;
const RETRY_DELAYS_MS: [u64; 5] = [16, 32, 64, 128, 256];
const ERROR_SHARING_VIOLATION: i32 = 32;

records! {
    /// Failure to open or watch an asset directory.
    #[derive(Debug, Error)]
    #[non_exhaustive]
    pub enum FsAssetError {
        #[error("asset directory `{path}`: {source}")]
        Root { path: PathBuf, source: io::Error },
        #[error(transparent)]
        Package(#[from] PackageRootError),
        #[error("asset retry timer: {0}")]
        RetryTimer(io::Error),
        #[error(transparent)]
        Watch(#[from] notify::Error),
    }

    /// Changes to fetched assets and any filesystem watcher errors seen during this poll.
    #[derive(Debug, Default)]
    pub struct AssetChanges {
        pub changed: Vec<AssetUri>,
        pub errors: Vec<notify::Error>,
    }
}

struct Wake {
    queued: AtomicBool,
    call: Mutex<Box<dyn Fn() + Send>>,
}

impl Wake {
    fn new(call: impl Fn() + Send + 'static) -> Self {
        Self {
            queued: AtomicBool::new(false),
            call: Mutex::new(Box::new(call)),
        }
    }

    fn request(&self) {
        if !self.queued.swap(true, Ordering::AcqRel) {
            self.call.lock().unwrap_or_else(|error| error.into_inner())();
        }
    }

    fn begin_poll(&self) {
        self.queued.store(false, Ordering::Release);
    }
}

impl std::fmt::Debug for Wake {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Wake").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug)]
struct Retry {
    deadline: Instant,
    attempts: usize,
}

impl Retry {
    fn next(previous: Option<Self>, now: Instant) -> Option<Self> {
        let attempts = previous.map_or(0, |retry| retry.attempts + 1);
        let delay = *RETRY_DELAYS_MS.get(attempts)?;
        Some(Self {
            deadline: now + Duration::from_millis(delay),
            attempts,
        })
    }
}

#[derive(Debug)]
struct RetryTimer {
    schedule: Option<Sender<Option<Instant>>>,
    armed: Option<Instant>,
    thread: Option<JoinHandle<()>>,
}

impl RetryTimer {
    fn new(wake: Arc<Wake>) -> io::Result<Self> {
        let (schedule, updates) = mpsc::channel::<Option<Instant>>();
        let thread = thread::Builder::new()
            .name("fret-asset-retry".into())
            .spawn(move || {
                let mut deadline: Option<Instant> = None;
                loop {
                    deadline = match deadline {
                        Some(at) => match updates
                            .recv_timeout(at.saturating_duration_since(Instant::now()))
                        {
                            Ok(next) => next,
                            Err(RecvTimeoutError::Timeout) => {
                                wake.request();
                                None
                            }
                            Err(RecvTimeoutError::Disconnected) => break,
                        },
                        None => match updates.recv() {
                            Ok(next) => next,
                            Err(_) => break,
                        },
                    };
                }
            })?;
        Ok(Self {
            schedule: Some(schedule),
            armed: None,
            thread: Some(thread),
        })
    }

    fn arm(&mut self, deadline: Option<Instant>) {
        if self.armed != deadline {
            self.armed = deadline;
            if let Some(schedule) = &self.schedule {
                let _ = schedule.send(deadline);
            }
        }
    }
}

impl Drop for RetryTimer {
    fn drop(&mut self) {
        drop(self.schedule.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Debug)]
struct Location {
    path: PathBuf,
    root: PathBuf,
}

impl Location {
    fn new(root: PathBuf, uri: &AssetUri) -> Self {
        Self {
            path: root.join(uri.rel_path()),
            root,
        }
    }
}

#[derive(Debug)]
struct Snapshot {
    location: Option<Location>,
    watch_paths: Vec<PathBuf>,
    rev: u64,
    status: AssetStatus,
}

impl Snapshot {
    fn read(&mut self) -> io::Result<AssetBytes> {
        self.watch_paths.clear();
        let Some(Location { root, path }) = &self.location else {
            return Err(io::ErrorKind::NotFound.into());
        };
        let resolved = path.canonicalize().and_then(|canonical| {
            if !canonical.starts_with(root) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "asset resolves outside its asset directory",
                ));
            }
            Ok(canonical)
        });
        self.watch_paths.push(watch_key(path));
        match &resolved {
            Ok(canonical) if canonical != path => {
                self.watch_paths.push(watch_key(canonical));
                track_links(root, path, &mut self.watch_paths);
            }
            Err(_) => {
                track_links(root, path, &mut self.watch_paths);
            }
            _ => {}
        }
        read_checked(path, &resolved?, root)
    }

    fn update(&mut self, next: AssetStatus) -> bool {
        let unchanged = match (&self.status, &next) {
            (AssetStatus::Ready { bytes: old, .. }, AssetStatus::Ready { bytes: new, .. }) => {
                old.as_ref() == new.as_ref()
            }
            (AssetStatus::Error(old), AssetStatus::Error(new)) => old == new,
            (AssetStatus::Pending, AssetStatus::Pending)
            | (AssetStatus::NotFound, AssetStatus::NotFound) => true,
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

fn track_links(root: &Path, path: &Path, watch_paths: &mut Vec<PathBuf>) {
    let mut path = path.to_owned();
    for _ in 0..MAX_LINK_HOPS {
        let Some((link, destination)) = path
            .ancestors()
            .take_while(|ancestor| *ancestor != root)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .find_map(|prefix| prefix.read_link().ok().map(|dest| (prefix, dest)))
        else {
            break;
        };
        let Some(parent) = link.parent() else { break };
        let mut target = parent.join(destination);
        if let Ok(suffix) = path.strip_prefix(link)
            && !suffix.as_os_str().is_empty()
        {
            target.push(suffix);
        }
        let mut normalized = PathBuf::new();
        for component in target.components() {
            if component == Component::ParentDir {
                normalized.pop();
            } else {
                normalized.push(component);
            }
        }
        if !normalized.starts_with(root) || normalized == path {
            break;
        }
        let key = watch_key(&normalized);
        if !watch_paths.contains(&key) {
            watch_paths.push(key);
        }
        path = normalized;
    }
}

fn watch_key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        path.to_str().map_or_else(
            || path.as_os_str().to_ascii_lowercase().into(),
            |path| path.to_lowercase().into(),
        )
    }
    #[cfg(not(windows))]
    path.to_owned()
}

fn changed_during_read() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "asset changed during read")
}

fn not_regular() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "expected a regular asset file")
}

fn bounded_bytes(mut reader: impl Read, len: u64, limit: u64) -> io::Result<Vec<u8>> {
    let too_large = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("asset exceeds the {limit}-byte limit"),
        )
    };
    if len > limit {
        return Err(too_large());
    }
    let mut bytes = vec![0; usize::try_from(len).map_err(|_| too_large())?];
    reader.read_exact(&mut bytes).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            changed_during_read()
        } else {
            error
        }
    })?;
    if reader.read(&mut [0])? != 0 {
        return Err(if len == limit {
            too_large()
        } else {
            changed_during_read()
        });
    }
    Ok(bytes)
}

struct OpenedAsset {
    file: File,
    #[cfg(windows)]
    _parents: Vec<File>,
}

impl OpenedAsset {
    #[cfg(windows)]
    fn open_pinned_path(root: &Path, path: &Path) -> io::Result<Self> {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_SHARE_WRITE: u32 = 0x2;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        const FILE_ATTRIBUTE_DEVICE: u32 = 0x40;

        let parent = path
            .parent()
            .filter(|parent| parent.starts_with(root))
            .ok_or_else(changed_during_read)?;
        let ancestors: Vec<_> = parent
            .ancestors()
            .take_while(|parent| parent.starts_with(root))
            .collect();
        let mut parents = Vec::with_capacity(ancestors.len());
        for parent in ancestors.into_iter().rev() {
            let directory = File::options()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(parent)?;
            let metadata = directory.metadata()?;
            if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            {
                return Err(changed_during_read());
            }
            parents.push(directory);
        }
        let file = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let attributes = file.metadata()?.file_attributes();
        if attributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DEVICE) != 0 {
            return Err(not_regular());
        }
        Ok(Self {
            file,
            _parents: parents,
        })
    }

    #[cfg(not(windows))]
    fn open(path: &Path) -> io::Result<Self> {
        let mut options = File::options();
        options.read(true);
        #[cfg(target_vendor = "apple")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            const O_NOFOLLOW_ANY: i32 = 0x2000_0000;
            const O_NONBLOCK: i32 = 0x4;
            options.custom_flags(O_NOFOLLOW_ANY | O_NONBLOCK);
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            use std::os::unix::fs::OpenOptionsExt;
            const O_NONBLOCK: i32 = if cfg!(any(target_arch = "mips", target_arch = "mips64")) {
                0x80
            } else if cfg!(target_arch = "sparc64") {
                0x4000
            } else {
                0x800
            };
            options.custom_flags(O_NONBLOCK);
        }
        Ok(Self {
            file: options.open(path)?,
        })
    }
}

fn read_checked(logical: &Path, path: &Path, _root: &Path) -> io::Result<AssetBytes> {
    #[cfg(windows)]
    let opened = OpenedAsset::open_pinned_path(_root, path)?;
    let expected = fs::symlink_metadata(path)?;
    if !expected.is_file() {
        return Err(not_regular());
    }
    #[cfg(not(windows))]
    let opened = OpenedAsset::open(path)?;
    read_opened(logical, path, &expected, &opened.file)
}

fn read_opened(
    logical: &Path,
    path: &Path,
    expected: &fs::Metadata,
    file: &File,
) -> io::Result<AssetBytes> {
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(not_regular());
    }
    verify_opened_path(logical, path, file, &before)?;
    if !same_file_version(expected, &before) {
        return Err(changed_during_read());
    }
    let bytes = bounded_bytes(file, before.len(), MAX_ASSET_BYTES)?;
    let after = file.metadata()?;
    verify_opened_path(logical, path, file, &after)?;
    if !same_file_version(&before, &after) {
        return Err(changed_during_read());
    }
    Ok(AssetBytes::Shared(bytes.into()))
}

fn verify_opened_path(
    logical: &Path,
    path: &Path,
    _file: &File,
    metadata: &fs::Metadata,
) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        let descriptor = Path::new("/proc/self/fd").join(_file.as_raw_fd().to_string());
        if descriptor.read_link()? != path {
            return Err(changed_during_read());
        }
    }
    if logical.canonicalize()? != path || !same_file_version(metadata, &fs::symlink_metadata(path)?)
    {
        return Err(changed_during_read());
    }
    Ok(())
}

fn same_file_version(expected: &fs::Metadata, actual: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let identity = |metadata: &fs::Metadata| {
            (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            )
        };
        if identity(expected) != identity(actual) {
            return false;
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if expected.creation_time() != actual.creation_time() {
            return false;
        }
    }
    actual.is_file()
        && expected.len() == actual.len()
        && expected.modified().ok() == actual.modified().ok()
}

fn directory(path: &Path) -> Result<PathBuf, FsAssetError> {
    let canonical = path.canonicalize().map_err(|source| FsAssetError::Root {
        path: path.to_owned(),
        source,
    })?;
    if !canonical.is_dir() {
        return Err(FsAssetError::Root {
            path: canonical,
            source: io::ErrorKind::NotADirectory.into(),
        });
    }
    Ok(canonical)
}

fn refresh_snapshot(
    asset: &mut Snapshot,
    result: io::Result<AssetBytes>,
    previous_retry: Option<Retry>,
    now: Instant,
    windows: bool,
) -> (bool, Option<Retry>) {
    let status = match result {
        Ok(bytes) => AssetStatus::Ready {
            bytes,
            rev: asset.rev + 1,
        },
        Err(error) => {
            let retryable = error.kind() == io::ErrorKind::Interrupted
                || (windows && error.raw_os_error() == Some(ERROR_SHARING_VIOLATION));
            if retryable && let Some(retry) = Retry::next(previous_retry, now) {
                return (false, Some(retry));
            }
            if error.kind() == io::ErrorKind::NotFound {
                AssetStatus::NotFound
            } else {
                AssetStatus::Error(error.to_string().into())
            }
        }
    };
    (asset.update(status), None)
}

/// Filesystem lookup for package URIs without an explicit mount.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UnmappedPackagePolicy {
    /// Treat unmapped packages as absent from this provider.
    #[default]
    Reject,
    /// Look under the workspace root for packages in scopes with no registered mounts.
    WorkspaceFallback,
}

/// Synchronously serves assets from recursively watched directories.
///
/// Package URIs use explicit mounts by default. Polling publishes a revision only when a cached
/// asset's bytes or status change. Retriable reads preserve the last good snapshot until they
/// succeed or exhaust retries.
/// Fetching an evicted URI starts a newer revision so pinned source snapshots remain distinct.
/// Each file is limited to 64 MiB. Linux uses `/proc/self/fd` to verify the opened file path.
#[derive(Debug)]
pub struct FsAssetProvider {
    watcher: Box<dyn AssetWatcher>,
    root: PathBuf,
    package_roots: PackageRoots,
    packages: HashMap<String, PathBuf>,
    unmapped_packages: UnmappedPackagePolicy,
    #[cfg(target_os = "macos")]
    atomic_save: Option<atomic_save::AtomicSaveWatch>,
    events: Receiver<notify::Result<Event>>,
    wake: Arc<Wake>,
    timer: RetryTimer,
    retries: HashMap<AssetUri, Retry>,
    assets: HashMap<AssetUri, Snapshot>,
    // Seed new cache entries above every published revision, including evicted entries.
    revision_watermark: u64,
    changed: BTreeSet<AssetUri>,
    watch_errors: Vec<notify::Error>,
}

trait AssetWatcher: Watcher + Send + Debug {}
impl<W: Watcher + Send + Debug> AssetWatcher for W {}

impl FsAssetProvider {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, FsAssetError> {
        Self::with_wakeup(root, || {})
    }

    /// Invokes `wake` when a poll is needed. The callback may run on a background thread.
    /// Call [`Self::poll_changes`] to consume the wake and rearm notifications.
    /// On macOS, failure to start the native event stream uses a polling watcher.
    pub fn with_wakeup(
        root: impl AsRef<Path>,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, FsAssetError> {
        Self::with_wakeup_and_package_policy(root, UnmappedPackagePolicy::Reject, wake)
    }

    /// Watches a workspace with an early wake for atomic saves in its root directory.
    /// On macOS a directory notification can arrive before the recursive event stream.
    pub fn with_atomic_save_wakeup(
        root: impl AsRef<Path>,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, FsAssetError> {
        let assets = Self::with_wakeup(root, wake)?;
        #[cfg(target_os = "macos")]
        let assets = {
            let mut assets = assets;
            assets.watch_atomic_saves()?;
            assets
        };
        Ok(assets)
    }

    #[cfg(target_os = "macos")]
    fn watch_atomic_saves(&mut self) -> Result<(), FsAssetError> {
        let wake = Arc::clone(&self.wake);
        self.atomic_save = Some(
            atomic_save::AtomicSaveWatch::new(&self.root, move || wake.request())
                .map_err(notify::Error::io)?,
        );
        Ok(())
    }

    /// Opens a watched workspace with an explicit policy for unmapped packages.
    pub fn with_wakeup_and_package_policy(
        root: impl AsRef<Path>,
        unmapped_packages: UnmappedPackagePolicy,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, FsAssetError> {
        let root = root.as_ref();
        let wake = Arc::new(Wake::new(wake));
        #[cfg(target_os = "macos")]
        {
            match Self::with_watch_config::<RecommendedWatcher>(
                root,
                unmapped_packages,
                Arc::clone(&wake),
                Config::default(),
            ) {
                Err(FsAssetError::Watch(error))
                    if matches!(error.kind, notify::ErrorKind::WatchStartFailed) =>
                {
                    let config = Config::default()
                        .with_poll_interval(Duration::from_millis(500))
                        .with_compare_contents(true);
                    Self::with_watch_config::<notify::PollWatcher>(
                        root,
                        unmapped_packages,
                        wake,
                        config,
                    )
                }
                result => result,
            }
        }
        #[cfg(not(target_os = "macos"))]
        Self::with_watch_config::<RecommendedWatcher>(
            root,
            unmapped_packages,
            wake,
            Config::default(),
        )
    }

    #[cfg(test)]
    fn with_watcher<W: AssetWatcher + 'static>(
        root: &Path,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, FsAssetError> {
        Self::with_watch_config::<W>(
            root,
            UnmappedPackagePolicy::Reject,
            Arc::new(Wake::new(wake)),
            Config::default(),
        )
    }

    fn with_watch_config<W: AssetWatcher + 'static>(
        root: &Path,
        unmapped_packages: UnmappedPackagePolicy,
        wake: Arc<Wake>,
        config: Config,
    ) -> Result<Self, FsAssetError> {
        let root = directory(root)?;
        let watcher_wake = Arc::clone(&wake);
        let (send, events) = mpsc::channel();
        let config = config
            .with_follow_symlinks(false)
            .with_event_kinds(EventKindMask::CORE | EventKindMask::ACCESS_CLOSE);
        let mut watcher = W::new(
            move |result: notify::Result<Event>| {
                if send.send(result).is_ok() {
                    watcher_wake.request();
                }
            },
            config,
        )?;
        watcher.watch(&root, RecursiveMode::Recursive)?;
        let timer = RetryTimer::new(Arc::clone(&wake)).map_err(FsAssetError::RetryTimer)?;
        Ok(Self {
            watcher: Box::new(watcher),
            root,
            package_roots: PackageRoots::new(),
            packages: HashMap::new(),
            unmapped_packages,
            #[cfg(target_os = "macos")]
            atomic_save: None,
            events,
            wake,
            timer,
            retries: HashMap::new(),
            assets: HashMap::new(),
            revision_watermark: 0,
            changed: BTreeSet::new(),
            watch_errors: Vec::new(),
        })
    }

    /// Maps `@org/pkg/...` to an existing directory and watches it if necessary.
    /// Previously fetched URIs in the package are refreshed and reported on the next poll.
    pub fn mount_package(
        &mut self,
        package: &str,
        path: impl AsRef<Path>,
    ) -> Result<(), FsAssetError> {
        let mut package_roots = self.package_roots.clone();
        package_roots.insert(package)?;
        let root = directory(path.as_ref())?;
        if self.packages.get(package) == Some(&root) {
            return Ok(());
        }
        if !root.starts_with(&self.root) && !self.packages.values().any(|path| *path == root) {
            self.watcher.watch(&root, RecursiveMode::Recursive)?;
        }
        if package_roots != self.package_roots {
            self.invalidate_changed_boundaries(&package_roots);
            self.package_roots = package_roots;
        }
        if let Some(old) = self.packages.insert(package.to_owned(), root.clone())
            && !old.starts_with(&self.root)
            && !self.packages.values().any(|path| *path == old)
            && let Err(error) = self.watcher.unwatch(&old)
        {
            self.watch_errors.push(error);
        }
        let now = Instant::now();
        for (uri, asset) in &mut self.assets {
            if uri.package_id() == Some(package) {
                asset.location = Some(Location::new(root.clone(), uri));
                self.retries.remove(uri);
                let result = asset.read();
                let (changed, retry) = refresh_snapshot(asset, result, None, now, cfg!(windows));
                if let Some(retry) = retry {
                    self.retries.insert(uri.clone(), retry);
                }
                if changed || (retry.is_some() && asset.update(AssetStatus::Pending)) {
                    self.revision_watermark = self.revision_watermark.max(asset.rev);
                    self.changed.insert(uri.clone());
                }
            }
        }
        self.arm_timer();
        if !self.changed.is_empty() || !self.watch_errors.is_empty() {
            self.wake.request();
        }
        Ok(())
    }

    fn invalidate_changed_boundaries(&mut self, roots: &PackageRoots) {
        // Registering a scoped package can invalidate unresolved package names.
        // Notify consumers of the old URI so they reload against the new boundary.
        self.assets.retain(|uri, _| {
            if roots
                .resolve(uri.as_str())
                .is_ok_and(|resolved| resolved == *uri)
            {
                return true;
            }
            self.retries.remove(uri);
            self.changed.insert(uri.clone());
            false
        });
    }

    /// Drops a cached snapshot and cancels any pending refresh for the URI.
    pub fn evict(&mut self, uri: &AssetUri) -> bool {
        self.changed.remove(uri);
        if self.retries.remove(uri).is_some() {
            self.arm_timer();
        }
        self.assets.remove(uri).is_some()
    }

    /// Keeps only cached snapshots referenced by the given active URIs.
    pub fn retain_active<'uri>(&mut self, active: impl IntoIterator<Item = &'uri AssetUri>) {
        let active: HashSet<&AssetUri> = active.into_iter().collect();
        self.assets.retain(|uri, _| active.contains(uri));
        self.changed.retain(|uri| active.contains(uri));
        self.retries.retain(|uri, _| active.contains(uri));
        self.arm_timer();
    }

    fn arm_timer(&mut self) {
        self.timer
            .arm(self.retries.values().map(|retry| retry.deadline).min());
    }

    /// Coalesces pending events, refreshing only affected snapshots and retries that are due.
    pub fn poll_changes(&mut self) -> AssetChanges {
        self.poll_with(Instant::now, Snapshot::read, cfg!(windows))
    }

    fn poll_with(
        &mut self,
        now: impl FnOnce() -> Instant,
        mut read: impl FnMut(&mut Snapshot) -> io::Result<AssetBytes>,
        windows: bool,
    ) -> AssetChanges {
        self.wake.begin_poll();
        let mut errors = std::mem::take(&mut self.watch_errors);
        let mut paths = HashSet::new();
        let mut rescan = false;
        #[cfg(target_os = "macos")]
        if let Some(watch) = &self.atomic_save
            && watch.take_changed()
        {
            paths.insert(self.root.clone());
        }
        for event in self.events.try_iter() {
            match event {
                Ok(event) => {
                    rescan |= event.paths.is_empty();
                    paths.extend(event.paths.iter().map(|path| watch_key(path)));
                }
                Err(error) => {
                    rescan = true;
                    errors.push(error);
                }
            }
        }
        let now = now();
        if rescan || !paths.is_empty() || self.retries.values().any(|retry| retry.deadline <= now) {
            for (uri, asset) in &mut self.assets {
                let retry = self.retries.get(uri).copied();
                let affected = retry.map_or_else(
                    || {
                        rescan
                            || asset.watch_paths.iter().any(|path| {
                                path.ancestors().any(|ancestor| paths.contains(ancestor))
                            })
                    },
                    |retry| retry.deadline <= now,
                );
                if !affected || asset.location.is_none() {
                    continue;
                }
                let result = read(asset);
                let (changed, next) = refresh_snapshot(asset, result, retry, now, windows);
                if let Some(next) = next {
                    self.retries.insert(uri.clone(), next);
                } else if retry.is_some() {
                    self.retries.remove(uri);
                }
                if changed {
                    self.revision_watermark = self.revision_watermark.max(asset.rev);
                    self.changed.insert(uri.clone());
                }
            }
        }
        self.arm_timer();
        AssetChanges {
            changed: std::mem::take(&mut self.changed).into_iter().collect(),
            errors,
        }
    }
}

impl AssetProvider for FsAssetProvider {
    fn package_roots(&self) -> &PackageRoots {
        &self.package_roots
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        let uri = match self.package_roots.resolve(uri) {
            Ok(uri) => uri,
            Err(error) => return AssetStatus::Error(error.to_string().into()),
        };
        if let Some(asset) = self.assets.get(&uri) {
            return asset.status.clone();
        }
        let root = match uri.package_id() {
            Some(package) => match self.packages.get(package) {
                Some(root) => Some(root.clone()),
                None if self.unmapped_packages == UnmappedPackagePolicy::WorkspaceFallback => {
                    Some(self.root.join(package))
                }
                None => None,
            },
            None => Some(self.root.clone()),
        };
        let mut asset = Snapshot {
            location: root.map(|root| Location::new(root, &uri)),
            watch_paths: Vec::new(),
            rev: self.revision_watermark,
            status: AssetStatus::Pending,
        };
        let result = asset.read();
        let (_, retry) = refresh_snapshot(&mut asset, result, None, Instant::now(), cfg!(windows));
        if let Some(retry) = retry {
            self.retries.insert(uri.clone(), retry);
            self.arm_timer();
        }
        let status = asset.status.clone();
        self.revision_watermark = self.revision_watermark.max(asset.rev);
        self.assets.insert(uri, asset);
        status
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        self.assets
            .get(&self.package_roots.resolve(uri).ok()?)
            .map(|asset| asset.rev)
    }

    fn release(&mut self, uri: &AssetUri) {
        self.evict(uri);
    }
}

#[cfg(test)]
#[path = "../../tests/support/reload_fs.rs"]
mod tests;
