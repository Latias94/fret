use fret_data::asset::AssetUri;
use fret_host::hot_reload::ResourceMap;
use fret_render::{NineSliceInsets, TextureId, UvRect};

#[test]
fn tex_packer_hash_uses_each_pages_dimensions_for_region_and_insets() {
    let descriptor = AssetUri::new("@hud/atlases/ui.json").unwrap();
    let map = ResourceMap::from_tex_packer(
        &descriptor,
        br#"{
            "frames": {
                "panel": {
                    "frame": {"x": 32, "y": 8, "w": 16, "h": 16},
                    "page": 3, "pageSize": {"w": 64, "h": 32},
                    "nineSlice": {"left": 2, "top": 3, "right": 4, "bottom": 5}
                },
                "badge": {"frame": {"x": 0, "y": 0, "w": 8, "h": 8},
                          "page": 1, "pageSize": {"w": 8, "h": 8}}
            }
        }"#,
        TextureId(7),
    )
    .unwrap();

    assert_eq!(map.pages()[1].image.as_str(), "@hud/atlases/ui_3.png");
    assert_eq!(map.pages()[1].size, [64, 32]);
    let panel = map.sprite("panel").unwrap();
    assert_eq!(panel.texture, TextureId(8));
    assert_eq!(
        panel.uv,
        UvRect {
            u0: 0.5,
            v0: 0.25,
            u1: 0.75,
            v1: 0.75,
        },
    );
    assert_eq!(
        panel.nine_slice,
        Some(NineSliceInsets {
            left: 2.0,
            top: 3.0,
            right: 4.0,
            bottom: 5.0,
            inset_scale: 1.0,
        })
    );
    let badge = map.sprite("badge").unwrap();
    assert_eq!(badge.texture, TextureId(7));
    assert_eq!(badge.uv, UvRect::FULL);
    assert_eq!(badge.nine_slice, None);
}

#[test]
fn tex_packer_array_rejects_regions_the_sprite_renderer_cannot_represent() {
    let descriptor = AssetUri::new("ui/panels.json").unwrap();
    let parse = |frame| {
        let json = format!(
            r#"{{"pages":[{{"id":0,"width":32,"height":32,"frames":[
                {{"key":"panel","frame":{frame}}}
            ]}}]}}"#
        );
        ResourceMap::from_tex_packer(&descriptor, json.as_bytes(), TextureId(1))
    };
    let map = parse(r#"{"x":0,"y":0,"w":32,"h":32}"#).unwrap();
    assert_eq!(map.pages()[0].image.as_str(), "ui/panels.png");
    assert_eq!(map.sprite("panel").unwrap().uv, UvRect::FULL);
    for frame in [
        r#"{"x":31,"y":0,"w":2,"h":32}"#,
        r#"{"x":4294967295,"y":0,"w":2,"h":32}"#,
        r#"{"x":0,"y":0,"w":32,"h":32},"rotated":true"#,
        r#"{"x":0,"y":0,"w":32,"h":32},"trimmed":true"#,
        r#"{"x":0,"y":0,"w":32,"h":32},"nineSlice":{"left":16,"right":16,"top":2,"bottom":2}"#,
    ] {
        assert!(parse(frame).is_err(), "accepted {frame}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::fs;
    use std::io::Write;
    use std::path::Path;
    use std::sync::mpsc::{self, Receiver};
    use std::time::{Duration, Instant};

    use fret_data::asset::{AssetProvider, AssetStatus, AssetUri, load_blueprint};
    use fret_host::hot_reload::FsAssetProvider;

    fn watched(root: &Path) -> (FsAssetProvider, Receiver<()>) {
        let (send, wake) = mpsc::channel();
        let assets = FsAssetProvider::with_wakeup(root, move || {
            let _ = send.send(());
        })
        .unwrap();
        (assets, wake)
    }

    fn wait_for(assets: &mut FsAssetProvider, wake: &Receiver<()>, uris: &[&str]) {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut pending = uris.to_vec();
        loop {
            let changes = assets.poll_changes();
            assert!(changes.errors.is_empty(), "{:?}", changes.errors);
            pending.retain(|uri| {
                !changes
                    .changed
                    .iter()
                    .any(|changed| changed.as_str() == *uri)
            });
            if pending.is_empty() {
                return;
            }
            wake.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| panic!("no change notification for {pending:?}"));
        }
    }

    fn ready_bytes(assets: &mut FsAssetProvider, uri: &str, expected: &[u8]) -> u64 {
        let status = assets.fetch(uri);
        let AssetStatus::Ready { bytes, rev } = status else {
            panic!("{uri}: {status:?}");
        };
        assert_eq!(bytes.as_ref(), expected, "{uri}");
        rev
    }

    #[test]
    fn recursive_watcher_recovers_a_missing_transitive_import_and_tracks_atomic_saves() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let nested = root.join("fragments/deeper");
        fs::create_dir_all(&nested).unwrap();
        fs::write(root.join("hud.fret"), "import \"fragments/panel.fret\"\n").unwrap();
        fs::write(
            root.join("fragments/panel.fret"),
            "import \"deeper/colors.fret\"\n",
        )
        .unwrap();
        let (mut assets, wake) = watched(root);
        let hud = AssetUri::new("hud.fret").unwrap();
        let colors = "fragments/deeper/colors.fret";
        assert!(load_blueprint(&mut assets, &hud).is_err());
        let missing_rev = assets.revision(colors).unwrap();

        fs::write(root.join(colors), "state \"color\" 1\n").unwrap();
        wait_for(&mut assets, &wake, &[colors]);
        let blueprint = load_blueprint(&mut assets, &hud).unwrap().unwrap();
        assert_eq!(blueprint.dependencies.len(), 3);
        assert_eq!(blueprint.dependencies[2].rev, missing_rev + 1);

        let mut temp = tempfile::NamedTempFile::new_in(&nested).unwrap();
        temp.write_all(b"state \"color\" 2\n").unwrap();
        temp.persist(root.join(colors)).unwrap();
        wait_for(&mut assets, &wake, &[colors]);
        assert_eq!(
            ready_bytes(&mut assets, colors, b"state \"color\" 2\n"),
            missing_rev + 2
        );

        fs::write(root.join(colors), "state \"color\" 3\n").unwrap();
        wait_for(&mut assets, &wake, &[colors]);
        assert_eq!(assets.revision(colors), Some(missing_rev + 3));

        fs::remove_file(root.join(colors)).unwrap();
        wait_for(&mut assets, &wake, &[colors]);
        assert!(matches!(assets.fetch(colors), AssetStatus::NotFound));
        assert_eq!(assets.revision(colors), Some(missing_rev + 4));
    }

    #[test]
    fn atlas_font_and_shader_share_the_revision_contract() {
        let dir = tempfile::tempdir().unwrap();
        let (mut assets, wake) = watched(dir.path());
        for uri in ["atlas.json", "page.png", "typeface.otf", "glow.wgsl"] {
            assert!(matches!(assets.fetch(uri), AssetStatus::NotFound));
            let rev = assets.revision(uri).unwrap();
            fs::write(dir.path().join(uri), b"asset bytes").unwrap();
            wait_for(&mut assets, &wake, &[uri]);
            assert_eq!(ready_bytes(&mut assets, uri, b"asset bytes"), rev + 1);
        }
        assert!(matches!(
            assets.fetch("../atlas.json"),
            AssetStatus::Error(_)
        ));
    }

    #[cfg(windows)]
    #[test]
    fn nested_package_asset_reloads_under_a_verbatim_windows_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        assert!(root.as_os_str().to_string_lossy().starts_with(r"\\?\"));
        let nested = root.join("@hud").join("themes");
        fs::create_dir_all(&nested).unwrap();
        let path = nested.join("colors.fret");
        let uri = "@hud/themes/colors.fret";
        fs::write(&path, b"original").unwrap();
        let (mut assets, wake) = watched(&root);
        let rev = ready_bytes(&mut assets, uri, b"original");

        fs::write(&path, b"updated!").unwrap();
        wait_for(&mut assets, &wake, &[uri]);
        assert_eq!(ready_bytes(&mut assets, uri, b"updated!"), rev + 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn kqueue_refreshes_sibling_assets_from_one_directory_event() {
        use std::cell::Cell;
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("assets");
        let atlas = root.join("atlases");
        fs::create_dir_all(&atlas).unwrap();
        let alias = "atlases/active.fret";
        let new_target = root.join("new.fret");
        let staged_link = dir.path().join("active.fret");
        fs::write(root.join("old.fret"), b"previous").unwrap();
        fs::write(&new_target, b"before").unwrap();
        symlink("../old.fret", root.join(alias)).unwrap();
        symlink("../new.fret", &staged_link).unwrap();
        let (send, wake) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        let pause_once = Cell::new(true);
        let mut assets = FsAssetProvider::with_wakeup(&root, move || {
            let _ = send.send(());
            if pause_once.replace(false) {
                let _ = paused.recv();
            }
        })
        .unwrap();
        let descriptor = "atlases/atlas.json";
        let image = "atlases/atlas.png";
        for uri in [descriptor, image] {
            assert!(matches!(assets.fetch(uri), AssetStatus::NotFound));
        }
        let alias_rev = ready_bytes(&mut assets, alias, b"previous");

        // Hold the watcher while both creations and the alias swap coalesce in the directory.
        fs::write(&new_target, b"after!").unwrap();
        wake.recv_timeout(Duration::from_secs(5)).unwrap();
        fs::write(atlas.join("atlas.json"), b"descriptor").unwrap();
        fs::write(atlas.join("atlas.png"), b"image").unwrap();
        fs::rename(&staged_link, root.join(alias)).unwrap();
        resume.send(()).unwrap();
        wait_for(&mut assets, &wake, &[descriptor, image, alias]);
        assert_eq!(ready_bytes(&mut assets, alias, b"after!"), alias_rev + 1);
        let descriptor_rev = ready_bytes(&mut assets, descriptor, b"descriptor");
        let image_rev = ready_bytes(&mut assets, image, b"image");

        fs::write(atlas.join("atlas.json"), b"next descriptor").unwrap();
        fs::write(atlas.join("atlas.png"), b"next image").unwrap();
        wait_for(&mut assets, &wake, &[descriptor, image]);
        assert_eq!(
            ready_bytes(&mut assets, descriptor, b"next descriptor"),
            descriptor_rev + 1
        );
        assert_eq!(
            ready_bytes(&mut assets, image, b"next image"),
            image_rev + 1
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn kqueue_renews_the_resolved_watch_for_a_replaced_symlink_target() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("assets");
        fs::create_dir_all(root.join("links")).unwrap();
        fs::create_dir(root.join("targets")).unwrap();
        let target = root.join("targets/original.fret");
        let uri = "links/current.fret";
        fs::write(&target, b"original").unwrap();
        symlink("../targets/original.fret", root.join(uri)).unwrap();
        let (mut assets, wake) = watched(&root);
        let rev = ready_bytes(&mut assets, uri, b"original");

        let staging = dir.path().join("staging");
        fs::write(&staging, b"original").unwrap();
        fs::rename(&staging, &target).unwrap();
        wake.recv_timeout(Duration::from_secs(5)).unwrap();
        let changes = assets.poll_changes();
        assert!(changes.errors.is_empty(), "{:?}", changes.errors);
        assert!(changes.changed.is_empty(), "{:?}", changes.changed);
        assert_eq!(ready_bytes(&mut assets, uri, b"original"), rev);

        // In-place writes must arrive on the replacement inode without another rename.
        for (offset, bytes) in [(1, b"edited!"), (2, b"revised")] {
            fs::write(&target, bytes).unwrap();
            wait_for(&mut assets, &wake, &[uri]);
            assert_eq!(ready_bytes(&mut assets, uri, bytes), rev + offset);
        }

        fs::rename(&target, &staging).unwrap();
        wait_for(&mut assets, &wake, &[uri]);
        assert!(matches!(assets.fetch(uri), AssetStatus::NotFound));
        assert_eq!(assets.revision(uri), Some(rev + 3));
        fs::rename(&staging, &target).unwrap();
        wait_for(&mut assets, &wake, &[uri]);
        assert_eq!(ready_bytes(&mut assets, uri, b"revised"), rev + 4);
        fs::write(&target, b"restored").unwrap();
        wait_for(&mut assets, &wake, &[uri]);
        assert_eq!(ready_bytes(&mut assets, uri, b"restored"), rev + 5);

        let outside = dir.path().join("outside.fret");
        fs::write(&outside, b"outside").unwrap();
        symlink(&outside, &staging).unwrap();
        fs::rename(&staging, root.join(uri)).unwrap();
        wait_for(&mut assets, &wake, &[uri]);
        assert!(matches!(assets.fetch(uri), AssetStatus::Error(_)));
        assert_eq!(assets.revision(uri), Some(rev + 6));

        let replacement = root.join("targets/replacement.fret");
        fs::write(&replacement, b"replacement").unwrap();
        symlink("../targets/replacement.fret", &staging).unwrap();
        fs::rename(&staging, root.join(uri)).unwrap();
        wait_for(&mut assets, &wake, &[uri]);
        assert_eq!(ready_bytes(&mut assets, uri, b"replacement"), rev + 7);
        fs::write(&replacement, b"new target edit").unwrap();
        wait_for(&mut assets, &wake, &[uri]);
        assert_eq!(ready_bytes(&mut assets, uri, b"new target edit"), rev + 8);
    }
}
