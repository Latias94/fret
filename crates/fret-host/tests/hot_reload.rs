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
    use std::sync::mpsc::{self, Receiver};
    use std::time::{Duration, Instant};

    use fret_data::asset::{AssetProvider, AssetStatus, AssetUri, load_blueprint};
    use fret_host::hot_reload::FsAssetProvider;

    fn wait_for(assets: &mut FsAssetProvider, wake: &Receiver<()>, uri: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let changes = assets.poll_changes();
            assert!(changes.errors.is_empty(), "{:?}", changes.errors);
            if changes
                .changed
                .iter()
                .any(|changed| changed.as_str() == uri)
            {
                break;
            }
            wake.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| panic!("no change notification for {uri}"));
        }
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
        let (send, wake) = mpsc::channel();
        let mut assets = FsAssetProvider::with_wakeup(root, move || {
            let _ = send.send(());
        })
        .unwrap();
        let hud = AssetUri::new("hud.fret").unwrap();
        let colors = "fragments/deeper/colors.fret";
        assert!(load_blueprint(&mut assets, &hud).is_err());
        let missing_rev = assets.revision(colors).unwrap();

        fs::write(root.join(colors), "state \"color\" 1\n").unwrap();
        wait_for(&mut assets, &wake, colors);
        let blueprint = load_blueprint(&mut assets, &hud).unwrap().unwrap();
        assert_eq!(blueprint.dependencies.len(), 3);
        assert_eq!(blueprint.dependencies[2].rev, missing_rev + 1);

        let mut temp = tempfile::NamedTempFile::new_in(&nested).unwrap();
        temp.write_all(b"state \"color\" 2\n").unwrap();
        temp.persist(root.join(colors)).unwrap();
        wait_for(&mut assets, &wake, colors);
        let AssetStatus::Ready { bytes, rev } = assets.fetch(colors) else {
            panic!("missing replaced import");
        };
        assert_eq!(rev, missing_rev + 2);
        assert_eq!(bytes.as_ref(), b"state \"color\" 2\n");

        fs::write(root.join(colors), "state \"color\" 3\n").unwrap();
        wait_for(&mut assets, &wake, colors);
        assert_eq!(assets.revision(colors), Some(missing_rev + 3));

        fs::remove_file(root.join(colors)).unwrap();
        wait_for(&mut assets, &wake, colors);
        assert!(matches!(assets.fetch(colors), AssetStatus::NotFound));
        assert_eq!(assets.revision(colors), Some(missing_rev + 4));
    }

    #[test]
    fn atlas_font_and_shader_share_the_revision_contract() {
        let dir = tempfile::tempdir().unwrap();
        let (send, wake) = mpsc::channel();
        let mut assets = FsAssetProvider::with_wakeup(dir.path(), move || {
            let _ = send.send(());
        })
        .unwrap();
        for uri in ["atlas.json", "page.png", "typeface.otf", "glow.wgsl"] {
            assert!(matches!(assets.fetch(uri), AssetStatus::NotFound));
            let rev = assets.revision(uri).unwrap();
            fs::write(dir.path().join(uri), b"asset bytes").unwrap();
            wait_for(&mut assets, &wake, uri);
            let AssetStatus::Ready { rev: current, .. } = assets.fetch(uri) else {
                panic!("{uri} missing after creation");
            };
            assert_eq!(current, rev + 1);
        }
        assert!(matches!(
            assets.fetch("../atlas.json"),
            AssetStatus::Error(_)
        ));
    }
}
