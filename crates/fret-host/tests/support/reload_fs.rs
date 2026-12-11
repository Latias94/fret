use std::io::Write;

use notify::EventKind;
use notify::event::{CreateKind, DataChange, ModifyKind, RenameMode};

use super::*;

fn injected(root: &Path) -> (FsAssetProvider, Sender<notify::Result<Event>>) {
    let mut assets = FsAssetProvider::with_watcher::<notify::NullWatcher>(root, || {}).unwrap();
    let (send, receive) = mpsc::channel();
    assets.events = receive;
    (assets, send)
}

fn ready(assets: &mut FsAssetProvider, uri: &str, expected: &[u8]) -> u64 {
    let status = assets.fetch(uri);
    let AssetStatus::Ready { bytes, rev } = status else {
        panic!("{uri}: {status:?}");
    };
    assert_eq!(bytes.as_ref(), expected, "{uri}");
    rev
}

#[test]
fn atomic_replacement_refreshes_only_the_reported_asset() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let changed = root.join("atlas.json");
    let sibling = root.join("atlas.png");
    fs::write(&changed, b"old descriptor").unwrap();
    fs::write(&sibling, b"old image").unwrap();
    let (mut assets, send) = injected(&root);
    let revision = ready(&mut assets, "atlas.json", b"old descriptor");
    ready(&mut assets, "atlas.png", b"old image");
    assert!(matches!(
        assets.fetch("unrelated.fret"),
        AssetStatus::NotFound
    ));

    fs::write(&sibling, b"not reported by the watcher").unwrap();
    let mut staged = tempfile::NamedTempFile::new_in(&root).unwrap();
    staged.write_all(b"new descriptor").unwrap();
    let old_name = staged.path().to_owned();
    staged.persist(&changed).unwrap();
    send.send(Ok(Event::new(EventKind::Modify(ModifyKind::Name(
        RenameMode::Both,
    )))
    .add_path(old_name)
    .add_path(changed.clone())))
        .unwrap();
    send.send(Ok(
        Event::new(EventKind::Create(CreateKind::File)).add_path(changed.clone())
    ))
    .unwrap();
    let mut reads = Vec::new();
    let changes = assets.poll_with(
        Instant::now,
        |asset| {
            reads.push(asset.location.as_ref().unwrap().path.clone());
            asset.read()
        },
        false,
    );
    assert!(changes.errors.is_empty());
    assert_eq!(reads, [changed]);
    assert_eq!(changes.changed, [AssetUri::new("atlas.json").unwrap()]);
    assert_eq!(
        ready(&mut assets, "atlas.json", b"new descriptor"),
        revision + 1
    );
    ready(&mut assets, "atlas.png", b"old image");
}

#[test]
fn native_watch_reloads_atomic_saves_with_more_than_300_cached_files() {
    #[cfg(target_os = "macos")]
    assert_eq!(RecommendedWatcher::kind(), notify::WatcherKind::Fsevent);

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for index in 0..321 {
        fs::write(root.join(format!("asset-{index}.fret")), b"old").unwrap();
    }
    let (send, wake) = mpsc::channel();
    let mut assets = FsAssetProvider::with_wakeup(&root, move || {
        let _ = send.send(());
    })
    .unwrap();
    for index in 0..321 {
        ready(&mut assets, &format!("asset-{index}.fret"), b"old");
    }
    #[cfg(target_os = "macos")]
    assert_eq!(assets.watcher.watched_paths().unwrap().len(), 1);

    let untouched = ready(&mut assets, "asset-0.fret", b"old");
    let baseline = ready(&mut assets, "asset-320.fret", b"old");
    for (bytes, increment) in [(b"new".as_slice(), 1), (b"last".as_slice(), 2)] {
        let mut staged = tempfile::NamedTempFile::new_in(&root).unwrap();
        staged.write_all(bytes).unwrap();
        staged.persist(root.join("asset-320.fret")).unwrap();
        wait_for_change(&mut assets, &wake, "asset-320.fret");
        assert_eq!(
            ready(&mut assets, "asset-320.fret", bytes),
            baseline + increment
        );
    }
    assert_eq!(ready(&mut assets, "asset-0.fret", b"old"), untouched);
}

#[cfg(target_os = "macos")]
#[test]
fn directory_watch_publishes_consecutive_atomic_replacements() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("watched");
    fs::create_dir(&root).unwrap();
    let source = root.join("hud.fret");
    fs::write(&source, b"before").unwrap();

    let (send, wake) = mpsc::channel();
    let mut assets = FsAssetProvider::with_watcher::<notify::NullWatcher>(&root, move || {
        let _ = send.send(());
    })
    .unwrap();
    assets.watch_atomic_saves().unwrap();
    let revision = ready(&mut assets, "hud.fret", b"before");
    assert!(assets.poll_changes().changed.is_empty());

    for (bytes, change) in [(b"first".as_slice(), 1), (b"second".as_slice(), 2)] {
        let mut staged = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        staged.write_all(bytes).unwrap();
        staged.persist(&source).unwrap();
        wake.recv_timeout(Duration::from_secs(5)).unwrap();
        let changes = assets.poll_changes();
        assert!(changes.errors.is_empty());
        assert_eq!(changes.changed, [AssetUri::new("hud.fret").unwrap()]);
        assert_eq!(ready(&mut assets, "hud.fret", bytes), revision + change);
    }
    drop(assets);
    assert_eq!(
        wake.recv_timeout(Duration::from_secs(5)),
        Err(RecvTimeoutError::Disconnected)
    );
}

fn wait_for_change(assets: &mut FsAssetProvider, wake: &Receiver<()>, uri: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let changes = assets.poll_changes();
        assert!(changes.errors.is_empty(), "{:?}", changes.errors);
        if changes
            .changed
            .iter()
            .any(|changed| changed.as_str() == uri)
        {
            return;
        }
        wake.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
    }
}

#[test]
fn wake_requests_coalesce_and_rearm_on_poll() {
    let (send, receive) = mpsc::channel();
    let wake = Wake::new(move || send.send(()).unwrap());
    for _ in 0..321 {
        wake.request();
    }
    assert_eq!(receive.try_iter().count(), 1);
    wake.begin_poll();
    wake.request();
    wake.request();
    assert_eq!(receive.try_iter().count(), 1);
}

#[test]
fn events_arriving_during_a_refresh_schedule_another_poll() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let first = root.join("first.fret");
    let second = root.join("second.fret");
    fs::write(&first, b"before").unwrap();
    fs::write(&second, b"before").unwrap();
    let (mut assets, send) = injected(&root);
    let (wake_tx, wake_rx) = mpsc::channel();
    assets.wake = Arc::new(Wake::new(move || wake_tx.send(()).unwrap()));
    let wake = Arc::clone(&assets.wake);
    ready(&mut assets, "first.fret", b"before");
    ready(&mut assets, "second.fret", b"before");
    fs::write(&first, b"after").unwrap();
    fs::write(&second, b"after").unwrap();

    let enqueue = |path: &Path| {
        send.send(Ok(Event::new(EventKind::Any).add_path(path.to_owned())))
            .unwrap();
        wake.request();
    };
    enqueue(&first);
    wake_rx.try_recv().unwrap();
    let changes = assets.poll_with(
        Instant::now,
        |asset| {
            enqueue(&second);
            asset.read()
        },
        false,
    );
    assert_eq!(changes.changed, [AssetUri::new("first.fret").unwrap()]);
    assert_eq!(wake_rx.try_iter().count(), 1);
    assert_eq!(
        assets.poll_changes().changed,
        [AssetUri::new("second.fret").unwrap()]
    );
}

#[test]
fn sharing_violation_uses_bounded_backoff_without_publishing_an_intermediate_error() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("asset.fret");
    let uri = AssetUri::new("asset.fret").unwrap();
    fs::write(&path, b"old").unwrap();
    let (mut assets, send) = injected(&root);
    let rev = ready(&mut assets, uri.as_str(), b"old");
    let attempted = Instant::now();
    let fail = |_: &mut Snapshot| Err(io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION));
    let notify = || {
        send.send(Ok(Event::new(EventKind::Modify(ModifyKind::Data(
            DataChange::Content,
        )))
        .add_path(path.clone())))
            .unwrap()
    };

    notify();
    assert!(
        assets
            .poll_with(|| attempted, fail, true)
            .changed
            .is_empty()
    );
    let first = assets.retries[&uri].deadline;
    assert_eq!(first - attempted, Duration::from_millis(RETRY_DELAYS_MS[0]));
    notify();
    assert!(
        assets
            .poll_with(
                || first - Duration::from_nanos(1),
                |_| panic!("early retry"),
                true
            )
            .changed
            .is_empty()
    );
    assert_eq!(ready(&mut assets, uri.as_str(), b"old"), rev);

    fs::write(&path, b"new").unwrap();
    assert_eq!(
        assets.poll_with(|| first, Snapshot::read, true).changed,
        std::slice::from_ref(&uri)
    );
    assert_eq!(ready(&mut assets, uri.as_str(), b"new"), rev + 1);
    assert!(assets.retries.is_empty());

    notify();
    assert!(assets.poll_with(|| first, fail, true).changed.is_empty());
    let mut previous = first;
    for (index, delay) in RETRY_DELAYS_MS.into_iter().enumerate() {
        let deadline = assets.retries[&uri].deadline;
        assert_eq!(deadline - previous, Duration::from_millis(delay));
        let changes = assets.poll_with(|| deadline, fail, true);
        if index + 1 == RETRY_DELAYS_MS.len() {
            assert_eq!(changes.changed, std::slice::from_ref(&uri));
        } else {
            assert!(changes.changed.is_empty());
            assert_eq!(ready(&mut assets, uri.as_str(), b"new"), rev + 1);
        }
        previous = deadline;
    }
    assert!(matches!(assets.fetch(uri.as_str()), AssetStatus::Error(_)));
    assert_eq!(assets.revision(uri.as_str()), Some(rev + 2));
    assert!(assets.retries.is_empty());
    assert!(
        assets
            .poll_with(
                || previous + Duration::from_secs(1),
                |_| panic!("exhausted retry"),
                true
            )
            .changed
            .is_empty()
    );
}

#[test]
fn retry_deadline_wakes_the_provider_without_another_fs_event() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("asset.fret");
    fs::write(&path, b"old").unwrap();
    let (wake_tx, wake) = mpsc::channel();
    let mut assets = FsAssetProvider::with_watcher::<notify::NullWatcher>(&root, move || {
        let _ = wake_tx.send(());
    })
    .unwrap();
    let (events_tx, events) = mpsc::channel();
    assets.events = events;
    ready(&mut assets, "asset.fret", b"old");
    fs::write(&path, b"new").unwrap();
    events_tx
        .send(Ok(Event::new(EventKind::Any).add_path(path)))
        .unwrap();
    assert!(
        assets
            .poll_with(
                Instant::now,
                |_| Err(io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION)),
                true
            )
            .changed
            .is_empty()
    );
    wake.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        assets.poll_changes().changed,
        [AssetUri::new("asset.fret").unwrap()]
    );
    assert_eq!(ready(&mut assets, "asset.fret", b"new"), 2);
}

#[cfg(windows)]
#[test]
fn an_exclusive_windows_writer_leaves_the_first_fetch_pending() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("locked.fret");
    fs::write(&path, b"old").unwrap();
    let (mut assets, _send) = injected(&root);
    let writer = File::options()
        .write(true)
        .share_mode(0)
        .open(path)
        .unwrap();
    assert!(matches!(assets.fetch("locked.fret"), AssetStatus::Pending));
    assert_eq!(assets.revision("locked.fret"), Some(0));
    let uri = AssetUri::new("locked.fret").unwrap();
    let due = assets.retries[&uri].deadline;
    drop(writer);
    assert_eq!(
        assets.poll_with(|| due, Snapshot::read, true).changed,
        [uri]
    );
    assert_eq!(ready(&mut assets, "locked.fret", b"old"), 1);
}

#[test]
fn reads_reject_size_overflow_and_growth_after_metadata() {
    assert_eq!(bounded_bytes(&b"abcd"[..], 4, 4).unwrap(), b"abcd");
    assert_eq!(
        bounded_bytes(&b"abcde"[..], 4, 4).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        bounded_bytes(&b"abcde"[..], 5, 4).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        bounded_bytes(&b"abcd"[..], 3, 4).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    assert_eq!(
        bounded_bytes(&b"ab"[..], 3, 4).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );

    let dir = tempfile::tempdir().unwrap();
    let huge = dir.path().join("huge.bin");
    File::create(huge)
        .unwrap()
        .set_len(MAX_ASSET_BYTES + 1)
        .unwrap();
    let (mut assets, _) = injected(dir.path());
    let AssetStatus::Error(error) = assets.fetch("huge.bin") else {
        panic!("oversized input must not return bytes");
    };
    assert!(error.contains("limit"));
}

#[cfg(unix)]
#[test]
fn an_open_handle_cannot_publish_bytes_after_its_path_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("asset.fret");
    let other = root.join("replacement.fret");
    fs::write(&path, b"old").unwrap();
    fs::write(&other, b"new").unwrap();
    let expected = fs::symlink_metadata(&path).unwrap();
    let opened = File::open(&path).unwrap();
    fs::rename(&other, &path).unwrap();
    assert_eq!(
        read_opened(&path, &path, &expected, &opened)
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
    let replacement = File::open(&path).unwrap();
    assert_eq!(
        read_opened(&path, &path, &expected, &replacement)
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
    assert_eq!(read_checked(&path, &path, &root).unwrap().as_ref(), b"new");
}

#[cfg(windows)]
#[test]
fn the_opened_windows_asset_pins_its_directory_and_file() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = tempfile::tempdir().unwrap();
    let ancestor = dir.path().canonicalize().unwrap();
    let root = ancestor.join("assets");
    let folder = root.join("folder");
    let path = folder.join("asset.fret");
    fs::create_dir_all(&folder).unwrap();
    fs::write(&path, b"inside").unwrap();

    const FILE_ADD_FILE: u32 = 0x2;
    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_WRITE: u32 = 0x2;
    const FILE_SHARE_DELETE: u32 = 0x4;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let _ancestor_writer = File::options()
        .access_mode(FILE_ADD_FILE)
        .share_mode(FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&ancestor)
        .unwrap();
    let folder_writer = File::options()
        .access_mode(FILE_ADD_FILE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&folder)
        .unwrap();

    let opened = OpenedAsset::open_pinned_path(&root, &path).unwrap();
    assert_eq!(opened._parents.len(), 2);
    drop(folder_writer);
    assert!(fs::rename(&path, folder.join("other.fret")).is_err());
    assert!(fs::rename(&folder, root.join("moved")).is_err());
    drop(opened);
    fs::rename(folder, root.join("moved")).unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn replacing_a_resolved_ancestor_with_a_link_cannot_redirect_the_read() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let inside = root.join("inside");
    let outside = root.join("outside");
    fs::create_dir(&inside).unwrap();
    fs::create_dir(&outside).unwrap();
    let logical = inside.join("asset.fret");
    fs::write(&logical, b"inside").unwrap();
    fs::write(outside.join("asset.fret"), b"outside").unwrap();
    let resolved = logical.canonicalize().unwrap();
    fs::rename(&inside, root.join("original")).unwrap();
    symlink(outside, inside).unwrap();
    assert!(read_checked(&logical, &resolved, &root).is_err());
}

#[cfg(unix)]
#[test]
fn a_dangling_link_tracks_its_target_and_cannot_escape_its_root() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("assets");
    fs::create_dir_all(root.join("links")).unwrap();
    fs::create_dir(root.join("targets")).unwrap();
    let target = root.join("targets/asset.fret");
    symlink("../targets/asset.fret", root.join("links/alias.fret")).unwrap();
    let (mut assets, send) = injected(&root);
    let uri = AssetUri::new("links/alias.fret").unwrap();
    assert!(matches!(assets.fetch(uri.as_str()), AssetStatus::NotFound));

    fs::write(&target, b"inside").unwrap();
    let notify = || {
        send.send(Ok(Event::new(EventKind::Any).add_path(target.clone())))
            .unwrap()
    };
    notify();
    assert_eq!(assets.poll_changes().changed, std::slice::from_ref(&uri));
    ready(&mut assets, uri.as_str(), b"inside");

    let outside = dir.path().join("outside.fret");
    fs::write(&outside, b"outside").unwrap();
    fs::remove_file(&target).unwrap();
    symlink(outside, &target).unwrap();
    notify();
    assert_eq!(assets.poll_changes().changed, std::slice::from_ref(&uri));
    assert!(matches!(assets.fetch(uri.as_str()), AssetStatus::Error(_)));
    fs::remove_file(&target).unwrap();
    fs::write(&target, b"back inside").unwrap();
    notify();
    assert_eq!(assets.poll_changes().changed, std::slice::from_ref(&uri));
    ready(&mut assets, uri.as_str(), b"back inside");
}

#[test]
fn package_mounts_remap_cached_uris_and_watch_external_roots() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("assets");
    let external = dir.path().join("external");
    let other = dir.path().join("other");
    for path in [&root, &external, &other] {
        fs::create_dir(path).unwrap();
    }
    let (send, wake) = mpsc::channel();
    let mut assets = FsAssetProvider::with_wakeup_and_package_policy(
        &root,
        UnmappedPackagePolicy::WorkspaceFallback,
        move || {
            let _ = send.send(());
        },
    )
    .unwrap();
    let uri = "@pkg/main/fragment.fret";
    assert!(matches!(assets.fetch(uri), AssetStatus::NotFound));
    let rev = assets.revision(uri).unwrap();
    fs::write(external.join("fragment.fret"), b"first").unwrap();
    fs::write(other.join("fragment.fret"), b"second").unwrap();
    assert!(assets.mount_package("@pkg/extra/deep", &external).is_err());
    assert!(assets.mount_package("pkg", &external).is_err());
    assets.mount_package("@pkg/main", &external).unwrap();
    assert!(assets.mount_package("@pkg/main/extra", &external).is_err());
    wait_for_change(&mut assets, &wake, uri);
    assert_eq!(ready(&mut assets, uri, b"first"), rev + 1);
    assert!(matches!(
        assets.fetch("fragment.fret"),
        AssetStatus::NotFound
    ));

    assets.mount_package("@pkg/main", &other).unwrap();
    wait_for_change(&mut assets, &wake, uri);
    assert_eq!(ready(&mut assets, uri, b"second"), rev + 2);
    assert!(
        assets
            .mount_package("@pkg/main", other.join("missing"))
            .is_err()
    );
    fs::write(other.join("fragment.fret"), b"changed").unwrap();
    wait_for_change(&mut assets, &wake, uri);
    assert_eq!(ready(&mut assets, uri, b"changed"), rev + 3);
}

#[test]
fn unmapped_packages_are_absent_unless_workspace_fallback_is_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let package = "@dev/widgets";
    let uri = "@dev/widgets/part.fret";
    let sibling = "@dev/other/part.fret";
    for (path, contents) in [(uri, b"workspace".as_slice()), (sibling, b"sibling")] {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    let mounted = root.join("mapped");
    fs::create_dir(&mounted).unwrap();
    fs::write(mounted.join("part.fret"), b"mounted").unwrap();

    let (mut mapped_only, _) = injected(root);
    assert!(matches!(mapped_only.fetch(uri), AssetStatus::NotFound));
    let blocked = mapped_only.package_roots().resolve(uri).unwrap();
    let rev = mapped_only.revision(uri).unwrap();
    assert!(mapped_only.assets[&blocked].watch_paths.is_empty());
    mapped_only.mount_package(package, &mounted).unwrap();
    assert_eq!(mapped_only.poll_changes().changed, [blocked]);
    assert!(ready(&mut mapped_only, uri, b"mounted") > rev);
    assert!(matches!(mapped_only.fetch(sibling), AssetStatus::Error(_)));

    let mut dev = FsAssetProvider::with_wakeup_and_package_policy(
        root,
        UnmappedPackagePolicy::WorkspaceFallback,
        || {},
    )
    .unwrap();
    let rev = ready(&mut dev, uri, b"workspace");
    ready(&mut dev, sibling, b"sibling");
    dev.mount_package(package, &mounted).unwrap();
    assert!(ready(&mut dev, uri, b"mounted") > rev);
    assert!(matches!(dev.fetch(sibling), AssetStatus::Error(_)));
    assert_eq!(dev.revision(sibling), None);
}

#[test]
fn scoped_mount_refreshes_a_cached_package_uri() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("assets");
    let original = root.join("@org/pkg");
    let mounted = dir.path().join("mounted");
    fs::create_dir_all(&original).unwrap();
    fs::create_dir(&mounted).unwrap();
    fs::write(original.join("source.fret"), b"original").unwrap();
    fs::write(mounted.join("source.fret"), b"mounted").unwrap();
    let name = "@org/pkg/source.fret";
    let mut assets = FsAssetProvider::with_watch_config::<notify::NullWatcher>(
        &root,
        UnmappedPackagePolicy::WorkspaceFallback,
        Arc::new(Wake::new(|| {})),
        Config::default(),
    )
    .unwrap();
    let original_uri = assets.package_roots().resolve(name).unwrap();
    let previous = ready(&mut assets, name, b"original");

    assets.mount_package("@org/pkg", &mounted).unwrap();
    assert!(matches!(
        assets.mount_package("@org", &root),
        Err(FsAssetError::Package(PackageRootError::Invalid { .. }))
    ));
    let uri = assets.package_roots().resolve(name).unwrap();
    assert_eq!(uri.package_id(), Some("@org/pkg"));
    assert_eq!(uri.rel_path(), "source.fret");
    assert_eq!(assets.poll_changes().changed, [original_uri]);
    assert!(ready(&mut assets, name, b"mounted") > previous);
    assert!(assets.evict(&uri));
    assert_eq!(assets.revision(name), None);
}

#[test]
fn scoped_fs_overlay_reloads_a_sandboxed_import_with_injected_events() {
    use crate::hot_reload::{LiveBlueprint, ReloadOutcome};
    use fret_core::{NodeKind, NodeStyle, UiTree, text::TextContent};
    use fret_data::{
        BlueprintDraft, DataStore, MountId, SandboxPolicy,
        asset::{
            CompositeAssetProvider, LoadOutcome, MemoryAssetProvider, load_blueprint_with_policy,
        },
    };

    let dir = tempfile::tempdir().unwrap();
    let mounted = dir.path().canonicalize().unwrap().join("mounted");
    let entry = "@org/pkg/parts/panel.fret";
    let denied = "@org/pkg/secret.fret";
    let path = mounted.join("parts/panel.fret");
    let initial = br#"@fret(1)
export const title: String = "before""#;
    let replacement = br#"@fret(1)
export const title: String = "after""#;
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, initial).unwrap();
    fs::write(
        mounted.join("secret.fret"),
        b"@fret(1)\nexport const secret: String = \"hidden\"",
    )
    .unwrap();

    let (mut overlay, send) = injected(dir.path());
    overlay.mount_package("@org/pkg", &mounted).unwrap();
    let mut memory = MemoryAssetProvider::new(overlay.package_roots().clone());
    let root = overlay
        .package_roots()
        .resolve("@org/pkg/main.fret")
        .unwrap();
    memory
        .insert(
            root.as_str(),
            AssetBytes::Static(
                br#"@fret(1)
import { title } from "./parts/panel.fret"

export component Main() { text &label(title) }"#,
            ),
        )
        .unwrap();
    memory
        .insert(
            entry,
            AssetBytes::Static(
                br#"@fret(1)
export const title: String = "fallback""#,
            ),
        )
        .unwrap();
    let mut assets = CompositeAssetProvider::new(overlay, memory).unwrap();
    let namespace = MountId("mod.overlay".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.allow_asset(root.as_str()).allow_asset(entry);
    let LoadOutcome::Ready(blueprint) =
        load_blueprint_with_policy(&mut assets, &root, &policy).unwrap()
    else {
        panic!("expected the initial blueprint");
    };
    let mut live = LiveBlueprint::new(root, &blueprint);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = BlueprintDraft::new(blueprint)
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(surface, mount.root()).unwrap();
    let label = mount.named_node("label").unwrap();
    assert_eq!(
        tree.text_content(label).map(TextContent::as_str),
        Some("before")
    );

    let report_save = || {
        send.send(Ok(Event::new(EventKind::Any).add_path(path.clone())))
            .unwrap();
    };
    fs::write(
        &path,
        br#"@fret(1)
import { secret } from "../secret.fret"

export const title: String = secret"#,
    )
    .unwrap();
    report_save();
    let changes = assets.primary_mut().poll_changes();
    assert!(changes.errors.is_empty());
    assert_eq!(
        changes.changed,
        [assets.package_roots().resolve(entry).unwrap()]
    );
    assert!(live.watches(&changes.changed[0]));
    let error = live
        .reload(&mut assets, &mut tree, surface, &mut store, &mut mount)
        .unwrap_err();
    assert!(error.to_string().contains(denied));
    assert_eq!(assets.primary_mut().revision(denied), None);
    assert_eq!(
        tree.text_content(label).map(TextContent::as_str),
        Some("before")
    );

    fs::write(&path, replacement).unwrap();
    report_save();
    let changes = assets.primary_mut().poll_changes();
    assert!(live.watches(&changes.changed[0]));
    assert_eq!(
        live.reload(&mut assets, &mut tree, surface, &mut store, &mut mount)
            .unwrap(),
        ReloadOutcome::Applied
    );
    assert_eq!(tree.children(mount.root()), [label]);
    assert_eq!(
        tree.text_content(label).map(TextContent::as_str),
        Some("after")
    );
}

#[test]
fn eviction_and_retention_cancel_queued_reads() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (mut assets, send) = injected(&root);
    let stale = AssetUri::new("stale.fret").unwrap();
    let evicted = AssetUri::new("evicted.fret").unwrap();
    let active = AssetUri::new("active.fret").unwrap();
    let [stale_revision, _, active_revision] = [&stale, &evicted, &active].map(|uri| {
        fs::write(root.join(uri.as_str()), b"old").unwrap();
        ready(&mut assets, uri.as_str(), b"old")
    });
    send.send(Ok(Event::new(EventKind::Any)
        .add_path(root.join(stale.as_str()))
        .add_path(root.join(evicted.as_str()))))
        .unwrap();
    let now = Instant::now();
    assets.poll_with(
        || now,
        |_| Err(io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION)),
        true,
    );
    assert_eq!(assets.retries.len(), 2);
    assert!(assets.evict(&evicted));
    assert!(!assets.evict(&evicted));
    assets.retain_active([&active]);
    assert_eq!(assets.revision(evicted.as_str()), None);
    assert_eq!(assets.revision(stale.as_str()), None);
    assert!(assets.retries.is_empty());
    assert!(
        assets
            .poll_with(
                || now + Duration::from_secs(1),
                |_| panic!("evicted retry"),
                true
            )
            .changed
            .is_empty()
    );
    assert_eq!(ready(&mut assets, active.as_str(), b"old"), active_revision);
    assert!(ready(&mut assets, stale.as_str(), b"old") > stale_revision);
}
