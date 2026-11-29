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
