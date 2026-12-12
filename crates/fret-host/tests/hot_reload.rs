#[cfg(not(target_arch = "wasm32"))]
mod native {
    #[cfg(feature = "hot-reload")]
    use std::{
        fs,
        io::Write,
        path::Path,
        sync::mpsc::{self, Receiver},
        time::{Duration, Instant},
    };

    use fret_core::{
        InputEvent, NodeKind, NodeStyle, UiTree, layout::ViewportMetrics, text::TextLayoutCache,
    };
    use fret_data::DataStore;
    use fret_data::asset::{
        AssetBytes, AssetProvider, AssetStatus, AssetUri, LoadOutcome, MemoryAssetProvider,
        load_blueprint,
    };
    use fret_data::{frame::SurfaceFrameInput, patch::mount_blueprint};
    #[cfg(feature = "hot-reload")]
    use fret_host::hot_reload::FsAssetProvider;
    use fret_host::{
        hot_reload::{LiveBlueprint, ReloadError, ReloadOutcome},
        session::HostedSurface,
    };
    use fret_render::DrawCmd;

    #[cfg(feature = "hot-reload")]
    fn watched(root: &Path) -> (FsAssetProvider, Receiver<()>) {
        let (send, wake) = mpsc::channel();
        let assets = FsAssetProvider::with_wakeup(root, move || {
            let _ = send.send(());
        })
        .unwrap();
        (assets, wake)
    }

    #[cfg(feature = "hot-reload")]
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

    #[cfg(feature = "hot-reload")]
    fn ready_bytes(assets: &mut FsAssetProvider, uri: &str, expected: &[u8]) -> u64 {
        let status = assets.fetch(uri);
        let AssetStatus::Ready { bytes, rev } = status else {
            panic!("{uri}: {status:?}");
        };
        assert_eq!(bytes.as_ref(), expected, "{uri}");
        rev
    }

    #[test]
    fn reload_forwards_provider_schemes_for_sources_and_relative_imports() {
        let root_uri = AssetUri::new("catalog://ui/main.fret").unwrap();
        let labels = AssetUri::new("catalog://ui/parts/labels.fret").unwrap();
        let mut assets = MemoryAssetProvider::default();
        assets
            .insert(
                root_uri.as_str(),
                AssetBytes::Static(
                    br#"@fret(1)
import "./parts/labels.fret" as labels

export component Main() {
    col &content { labels::Status() }
}
"#,
                ),
            )
            .unwrap();
        assets
            .insert(
                labels.as_str(),
                AssetBytes::Static(
                    br#"@fret(1)
export component Status() { text &status("Before") }"#,
                ),
            )
            .unwrap();
        let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &root_uri).unwrap() else {
            panic!("expected a mounted source");
        };
        let mut watcher = LiveBlueprint::new(root_uri, &blueprint);
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
        let root = mount.root();
        let content = mount.named_node("content").unwrap();
        let status = tree.children(content)[0];
        assets
            .insert(
                labels.as_str(),
                AssetBytes::Static(
                    br#"@fret(1)
export component Status() { text &status("After") }"#,
                ),
            )
            .unwrap();

        assert!(watcher.watches(&labels));
        assert_eq!(
            watcher
                .reload(&mut assets, &mut tree, root, &mut store, &mut mount)
                .unwrap(),
            ReloadOutcome::Applied
        );
        assert_eq!(tree.children(content), [status]);
        assert_eq!(tree.text_content(status).unwrap().as_str(), "After");
    }

    #[cfg(feature = "hot-reload")]
    #[test]
    fn recursive_watcher_recovers_a_missing_transitive_import_and_tracks_atomic_saves() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let nested = root.join("fragments/deeper");
        fs::create_dir_all(&nested).unwrap();
        fs::write(
            root.join("hud.fret"),
            r#"@fret(1)
import { Panel } from "./fragments/panel.fret"

export component Hud() { Panel() }"#,
        )
        .unwrap();
        fs::write(
            root.join("fragments/panel.fret"),
            r#"@fret(1)
import { color } from "./deeper/colors.fret"

export component Panel() { text(f"Color {color}") }"#,
        )
        .unwrap();
        let (mut assets, wake) = watched(root);
        let hud = AssetUri::new("hud.fret").unwrap();
        let colors = "fragments/deeper/colors.fret";
        assert!(load_blueprint(&mut assets, &hud).is_err());
        let missing_rev = assets.revision(colors).unwrap();

        fs::write(
            root.join(colors),
            r#"@fret(1)
export const color: Int = 1"#,
        )
        .unwrap();
        wait_for(&mut assets, &wake, &[colors]);
        let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &hud).unwrap() else {
            panic!("the missing import should now be ready");
        };
        assert_eq!(blueprint.dependencies.len(), 3);
        assert_eq!(blueprint.dependencies[2].rev, missing_rev + 1);

        let mut temp = tempfile::NamedTempFile::new_in(&nested).unwrap();
        let saved = b"@fret(1)\nexport const color: Int = 2\n";
        temp.write_all(saved).unwrap();
        temp.persist(root.join(colors)).unwrap();
        wait_for(&mut assets, &wake, &[colors]);
        assert_eq!(ready_bytes(&mut assets, colors, saved), missing_rev + 2);

        fs::write(
            root.join(colors),
            r#"@fret(1)
export const color: Int = 3"#,
        )
        .unwrap();
        wait_for(&mut assets, &wake, &[colors]);
        assert_eq!(assets.revision(colors), Some(missing_rev + 3));

        fs::remove_file(root.join(colors)).unwrap();
        wait_for(&mut assets, &wake, &[colors]);
        assert!(matches!(assets.fetch(colors), AssetStatus::NotFound));
        assert_eq!(assets.revision(colors), Some(missing_rev + 4));
    }

    #[cfg(feature = "hot-reload")]
    #[test]
    fn released_assets_leave_the_snapshot_cache_and_can_be_fetched_again() {
        let dir = tempfile::tempdir().unwrap();
        let (mut assets, wake) = watched(dir.path());
        let removed = AssetUri::new("removed.fret").unwrap();
        let retained = "retained.fret";
        fs::write(dir.path().join(removed.as_str()), b"previous").unwrap();
        fs::write(dir.path().join(retained), b"previous").unwrap();
        let AssetStatus::Ready {
            bytes,
            rev: released_rev,
        } = assets.fetch(removed.as_str())
        else {
            panic!("expected cached bytes");
        };
        let rev = ready_bytes(&mut assets, retained, b"previous");

        assets.release(&removed);
        assets.release(&removed);
        assert_eq!(assets.revision(removed.as_str()), None);
        assert_eq!(bytes.as_ref(), b"previous");
        fs::write(dir.path().join(removed.as_str()), b"updated").unwrap();
        fs::write(dir.path().join(retained), b"updated").unwrap();
        wait_for(&mut assets, &wake, &[retained]);
        assert_eq!(assets.revision(removed.as_str()), None);
        assert_eq!(ready_bytes(&mut assets, retained, b"updated"), rev + 1);
        assert!(ready_bytes(&mut assets, removed.as_str(), b"updated") > released_rev);
    }

    #[test]
    fn imported_chinese_errors_repaint_and_clear_the_banner_without_resetting_the_mount() {
        use std::{collections::HashMap, sync::Arc};

        #[derive(Default)]
        struct SavedAssets(HashMap<String, (u64, Arc<[u8]>)>);

        impl SavedAssets {
            fn save(&mut self, uri: &str, source: &str) {
                self.0.insert(
                    uri.to_owned(),
                    (
                        self.revision(uri).unwrap_or(0) + 1,
                        Arc::from(source.as_bytes()),
                    ),
                );
            }
        }

        impl AssetProvider for SavedAssets {
            fn fetch(&mut self, uri: &str) -> AssetStatus {
                self.0
                    .get(uri)
                    .map_or(AssetStatus::NotFound, |(rev, bytes)| AssetStatus::Ready {
                        bytes: AssetBytes::Shared(Arc::clone(bytes)),
                        rev: *rev,
                    })
            }

            fn revision(&self, uri: &str) -> Option<u64> {
                self.0.get(uri).map(|(rev, _)| *rev)
            }
        }

        let root_uri = AssetUri::new("app.fret").unwrap();
        let original = AssetUri::new("panels/original.fret").unwrap();
        let imported = "panels/labels.fret";
        let uri = AssetUri::new(imported).unwrap();
        let root_source = r#"@fret(1)

import "./panels/original.fret" as labels

export component Main() {
    state draft: String = "original"

    col &content {
        text_input &entry(value <=> draft, w: 120dp, h: 30dp)
        labels::Status()
    }
}
"#;
        let mut assets = SavedAssets::default();
        assets.save(root_uri.as_str(), root_source);
        assets.save(
            original.as_str(),
            r#"@fret(1)
export component Status() { text &status("Before") }"#,
        );
        let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &root_uri).unwrap() else {
            panic!("expected ready blueprint");
        };
        let mut live = LiveBlueprint::new(root_uri.clone(), &blueprint);
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
        let main = mount.root();
        let content = mount.named_node("content").unwrap();
        let [editor, status]: [_; 2] = tree.children(content).try_into().unwrap();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.append_child(surface, main).unwrap();
        let mut ui = HostedSurface::new(tree, store, Default::default(), surface);
        let mut text = TextLayoutCache::new();
        assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
        let input = SurfaceFrameInput::new(surface, ViewportMetrics::new([500.0, 240.0]), 1.0, 0.0);
        ui.step(input, &mut text, [&mut mount]).unwrap();
        assert!(ui.tree.set_focus_in(surface, editor));
        let _ = ui.tree.dispatch(
            surface,
            InputEvent::ImePreedit {
                text: "未保存".into(),
                selection_utf16: None,
            },
            Default::default(),
        );
        ui.step(input, &mut text, [&mut mount]).unwrap();
        let draft = ui.tree.text_edit(editor).unwrap().draft().to_owned();
        assert!(draft.contains("未保存"));
        let marked = ui.tree.marked_range_utf16(editor).unwrap();
        let original_glyph_count = ui.draw_list().glyphs().len();
        let original_node_count = ui.tree.len();
        let editor_bounds = ui.tree.bounds(editor).unwrap();
        let point = [editor_bounds.x + 2.0, editor_bounds.y + 2.0];
        let initial_hit = ui.tree.hit_test(surface, point);
        assert_eq!(initial_hit, Some(editor));

        let saves = [
            (
                "@fret(1)\r\nstate first: String = \"第一版\" 180ms",
                2,
                29,
                "expected",
            ),
            (
                "@fret(1)\n// 另一次\u{2028}插入一行\nstate second: String = \"第二次修订\" 90ms",
                3,
                32,
                "expected",
            ),
            (
                r#"
@fret(1)

export component Status() {
    text &status("第一")
}

export component Status() {
    text &status("重复")
}
"#,
                8,
                1,
                "duplicate",
            ),
            (
                r#"
// 重复标识
@fret(1)

export component Status() {
    col {
        text &status("第一")
        text &status("重复")
    }
}
"#,
                8,
                14,
                "duplicate sibling handle",
            ),
        ];
        assert!(!live.watches(&uri));
        let mut diagnostics = Vec::new();
        let mut banner = None;
        for (index, (source, line, column, message)) in saves.into_iter().enumerate() {
            assets.save(imported, source);
            let changed = if index == 0 {
                assets.save(
                    root_uri.as_str(),
                    &root_source.replace("original.fret", "labels.fret"),
                );
                &root_uri
            } else {
                &uri
            };
            assert!(live.watches(changed));
            let ReloadError::Blueprint(error) = live
                .reload(
                    &mut assets,
                    &mut ui.tree,
                    surface,
                    &mut ui.store,
                    &mut mount,
                )
                .unwrap_err()
            else {
                panic!("expected an imported-source error");
            };
            let diagnostic = error
                .diagnostics
                .first()
                .expect("expected a source diagnostic");
            assert!(diagnostic.message.contains(message), "{diagnostic}");
            let snippet = source.lines().nth(line - 1).unwrap();
            assert_eq!(
                diagnostic.location().to_string(),
                format!("{imported}:{line}:{column}")
            );
            assert_eq!(diagnostic.snippet, snippet);
            assert_eq!(diagnostic.source().uri(), Some(&uri));
            assert_eq!(diagnostic.source().revision(), assets.revision(imported));
            assert_eq!(diagnostic.source().bytes(), source.as_bytes());
            assert!(std::ptr::eq(
                diagnostic.source(),
                live.banner_diagnostic().unwrap().source(),
            ));
            assert!(live.watched_uris().any(|watched| watched == &uri));
            assert!(live.watches(&original));
            diagnostics.push(diagnostic.clone());

            assert!(ui.step(input, &mut text, [&mut mount]).unwrap().repainted);
            let layer = ui.tree.surface_layers(surface).next().unwrap();
            assert_eq!(*banner.get_or_insert(layer.root), layer.root);
            let NodeKind::Text(text) = ui.tree.kind(layer.root).unwrap() else {
                panic!("expected a visible text banner");
            };
            assert!(text.contains(&format!("{imported}:{line}:{column}:")));
            assert!(text.contains(&diagnostic.message));
            assert!(text.contains(snippet));
            let fill = ui.tree.style(layer.root).unwrap().background;
            assert!(ui.draw_list().commands().iter().any(|cmd| {
                matches!(cmd, DrawCmd::SdfQuad { bounds, fill: color, .. } if *color == fill && bounds.width > 0.0 && bounds.height > 0.0)
            }));
            assert!(ui.draw_list().glyphs().len() > original_glyph_count);
            assert_eq!(ui.tree.hit_test(surface, point), initial_hit);
            assert_eq!(ui.tree.children(surface), [main]);
            assert_eq!(ui.tree.children(content), [editor, status]);
            assert_eq!(ui.tree.text_content(status).unwrap().as_str(), "Before");
            assert_eq!(ui.tree.focused(), Some(editor));
            assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), draft);
            assert_eq!(ui.tree.marked_range_utf16(editor), Some(marked));
        }

        assets.save(
            imported,
            r#"@fret(1)
export component Status() { text &status("After") }"#,
        );
        assert_eq!(
            live.reload(
                &mut assets,
                &mut ui.tree,
                surface,
                &mut ui.store,
                &mut mount
            )
            .unwrap(),
            ReloadOutcome::Applied,
        );
        assert!(ui.step(input, &mut text, [&mut mount]).unwrap().repainted);
        assert!(ui.tree.surface_layers(surface).next().is_none());
        assert!(live.banner_diagnostic().is_none());
        assert!(!live.watches(&original));
        assert!(ui.tree.kind(banner.unwrap()).is_none());
        assert!(ui.draw_list().glyphs().len() <= original_glyph_count);
        assert_eq!(ui.tree.len(), original_node_count);
        assert_eq!(mount.root(), main);
        assert_eq!(ui.tree.children(content), [editor, status]);
        assert_eq!(ui.tree.text_content(status).unwrap().as_str(), "After");
        assert_eq!(ui.tree.focused(), Some(editor));
        assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), draft);
        assert_eq!(ui.tree.marked_range_utf16(editor), Some(marked));
        assert_ne!(
            diagnostics[0].source().revision(),
            diagnostics[1].source().revision()
        );
        for (diagnostic, (source, line, column, _)) in diagnostics.iter().zip(saves) {
            assert_eq!(diagnostic.source().bytes(), source.as_bytes());
            let summary = diagnostic.to_string();
            assert!(summary.contains(&format!("{imported}:{line}:{column}:")));
            assert!(summary.contains(diagnostic.snippet.as_str()));
        }
    }

    #[cfg(feature = "hot-reload")]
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

    #[cfg(all(feature = "hot-reload", windows))]
    #[test]
    fn nested_package_asset_reloads_under_a_verbatim_windows_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        assert!(root.as_os_str().to_string_lossy().starts_with(r"\\?\"));
        let nested = root.join("@hud").join("ui").join("themes");
        fs::create_dir_all(&nested).unwrap();
        let path = nested.join("colors.fret");
        let uri = "@hud/ui/themes/colors.fret";
        fs::write(&path, b"original").unwrap();
        let (send, wake) = mpsc::channel();
        let mut assets = FsAssetProvider::with_wakeup_and_package_policy(
            &root,
            fret_host::hot_reload::UnmappedPackagePolicy::WorkspaceFallback,
            move || {
                let _ = send.send(());
            },
        )
        .unwrap();
        let rev = ready_bytes(&mut assets, uri, b"original");

        fs::write(&path, b"updated!").unwrap();
        wait_for(&mut assets, &wake, &[uri]);
        assert_eq!(ready_bytes(&mut assets, uri, b"updated!"), rev + 1);
    }

    #[cfg(all(feature = "hot-reload", target_os = "macos"))]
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

    #[cfg(all(feature = "hot-reload", target_os = "macos"))]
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
