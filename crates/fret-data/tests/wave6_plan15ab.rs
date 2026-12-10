use fret_core::layout::{LayoutPass, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{NodeId, NodeKind, TextureResource, UiTree};
use fret_data::asset::AssetUri;
use fret_data::patch::mount_blueprint;
use fret_data::{DataStore, ResourceStatus, TextureResolution, parse_blueprint};
use fret_render::{Color, DrawCmd, DrawList, TextureId, UvRect};

fn draw(tree: &UiTree, root: NodeId) -> DrawList {
    let mut list = DrawList::new();
    extract_draw_list(
        tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    list
}

#[test]
fn render_target_producers_replace_async_placeholders_without_layout() {
    let document = parse_blueprint(
        r#"@fret(1)
export component Main() {
    frame &preview(w: 40px, h: 20px)
    frame &studio(w: 60px, h: 30px)
}"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let loading = store.key::<Color>("loading");
    assert!(store.set_typed(loading, Color::WHITE));
    let mounted = mount_blueprint(&mut tree, &mut store, document, "Main", None).unwrap();
    let root = mounted.root();
    let nodes = ["preview", "studio"].map(|name| mounted.named_node(name).unwrap());
    let uris = ["rt://preview", "scene://studio"].map(|uri| AssetUri::new(uri).unwrap());
    let placeholder = store.path("loading");
    for (node, uri) in nodes.into_iter().zip(&uris) {
        tree.node_mut(node)
            .unwrap()
            .set_kind(NodeKind::viewport(None, UvRect::FULL, false))
            .unwrap();
        tree.set_texture_asset_resource(
            node,
            Some(uri.as_str()),
            TextureResource {
                resolution: Some(TextureResolution::Loading),
                ..Default::default()
            },
        )
        .unwrap();
        let target = store.path(&format!("$asset::{uri}"));
        store.replace_bindings(
            &tree,
            node,
            [
                ("texture".into(), target, None),
                ("fallback-color".into(), placeholder, None),
            ],
        );
    }
    store.flush(&mut tree);

    let metrics = ViewportMetrics::new([220.0, 100.0]);
    tree.layout(LayoutPass::new(metrics));
    let revision = tree.settled_layout_revision();
    let rects = nodes.map(|node| tree.bounds(node).unwrap());
    for node in nodes {
        assert_eq!(tree.resource_status(node), Some(ResourceStatus::Loading));
    }
    assert!(matches!(draw(&tree, root).commands(), [
        DrawCmd::SdfQuad { fill: Color::WHITE, bounds: preview, .. },
        DrawCmd::SdfQuad { fill: Color::WHITE, bounds: scene, .. },
    ] if [*preview, *scene] == rects));

    std::thread::scope(|scope| {
        let (complete, receive) = std::sync::mpsc::channel();
        scope.spawn(move || complete.send([TextureId(41), TextureId(73)]).unwrap());
        for (uri, texture) in uris.iter().zip(receive.recv().unwrap()) {
            assert_eq!(
                store.set_render_target_resolution(uri, TextureResolution::Ready(texture)),
                Some(true)
            );
        }
    });
    store.flush(&mut tree);
    assert!(!tree.needs_layout(&LayoutPass::new(metrics)));
    assert_eq!(tree.settled_layout_revision(), revision);
    assert_eq!(nodes.map(|node| tree.bounds(node).unwrap()), rects);
    for node in nodes {
        assert_eq!(tree.resource_status(node), Some(ResourceStatus::Ready));
    }
    assert!(matches!(draw(&tree, root).commands(), [
        DrawCmd::ExternalTexture { texture: TextureId(41), bounds: preview, .. },
        DrawCmd::ExternalTexture { texture: TextureId(73), bounds: scene, .. },
    ] if [*preview, *scene] == rects));

    let ready = TextureResolution::Ready(TextureId(81));
    assert_eq!(
        store.set_render_target_resolution(&uris[0], ready),
        Some(true)
    );
    assert_eq!(
        store.set_render_target_resolution(&uris[0], ready),
        Some(false)
    );
    assert_eq!(
        store.set_render_target_resolution(&AssetUri::new("asset://studio").unwrap(), ready),
        None
    );
    store.flush(&mut tree);
    assert!(!tree.needs_layout(&LayoutPass::new(metrics)));
    assert_eq!(tree.settled_layout_revision(), revision);
    assert!(matches!(draw(&tree, root).commands(), [
        DrawCmd::ExternalTexture { texture: TextureId(81), bounds: preview, .. },
        DrawCmd::ExternalTexture { texture: TextureId(73), bounds: scene, .. },
    ] if [*preview, *scene] == rects));
}

#[cfg(feature = "atlas")]
mod atlas {
    use super::*;
    use fret_core::NodeKind;
    use fret_data::asset::{
        AssetBytes, AssetProvider, AssetStatus, LoadOutcome, MemoryAssetProvider, load_blueprint,
    };
    use fret_data::atlas::{
        AtlasCompression, LiveOpsAssetProvider, LiveOpsEntry, LiveOpsManifest, ManifestPatchError,
        ResourceMap,
    };
    use fret_data::hot_reload::{LiveBlueprint, ReloadOutcome};
    use fret_render::{NineSliceInsets, UvRect};

    #[test]
    fn compressed_atlas_regions_and_nine_patch_caps_use_registered_pages() {
        let descriptor = AssetUri::new("asset://ui/atlas.json").unwrap();
        let atlas = ResourceMap::from_tex_packer(
            &descriptor,
            br#"{
            "pages": [
                {"id":0,"width":32,"height":16,"image":"menu.bc7","frames":[
                    {"key":"badge","frame":{"x":3,"y":4,"w":9,"h":8}},
                    {"key":"panel","frame":{"x":16,"y":0,"w":16,"h":16},
                     "nineSlice":{"left":2,"top":3,"right":4,"bottom":5}}
                ]},
                {"id":1,"width":48,"height":24,"image":"glyphs.astc","frames":[
                    {"key":"prompt","frame":{"x":12,"y":6,"w":12,"h":6}}
                ]}
            ]
        }"#,
        )
        .unwrap();
        let uris = [
            "asset://ui/badge",
            "asset://ui/prompt",
            "ninepatch://ui/panel",
        ]
        .map(|uri| AssetUri::new(uri).unwrap());
        let bc7 = atlas
            .compressed_texture(&uris[0], "badge", AtlasCompression::Bc7)
            .unwrap();
        let astc_format = AtlasCompression::Astc { block: [6, 6] };
        let astc = atlas
            .compressed_texture(&uris[1], "prompt", astc_format)
            .unwrap();
        let panel = atlas.nine_patch_texture(&uris[2], "panel").unwrap();
        assert_eq!(bc7.page().image.as_str(), "asset://ui/menu.bc7");
        assert_eq!(bc7.compression(), Some(AtlasCompression::Bc7));
        assert_eq!(astc.page().image.as_str(), "asset://ui/glyphs.astc");
        assert_eq!(astc.compression(), Some(astc_format));
        assert_eq!(panel.page(), bc7.page());
        assert!(
            atlas
                .compressed_texture(&uris[2], "panel", AtlasCompression::Bc7)
                .is_err()
        );
        for block in [[6, 4], [5, 5]] {
            assert!(
                atlas
                    .compressed_texture(&uris[1], "prompt", AtlasCompression::Astc { block })
                    .is_err()
            );
        }
        assert!(atlas.nine_patch_texture(&uris[2], "badge").is_err());

        let document = parse_blueprint(
            r#"@fret(1)
export component Main() {
    frame &badge(w: 20px, h: 20px)
    frame &prompt(w: 30px, h: 20px)
    frame &panel(w: 60px, h: 30px)
}
"#,
        )
        .unwrap();
        let mut store = DataStore::new();
        let placeholder = store.key::<Color>("placeholder");
        assert!(store.set_typed(placeholder, Color::WHITE));
        let mut tree = UiTree::new();
        let mounted = mount_blueprint(&mut tree, &mut store, document, "Main", None).unwrap();
        let root = mounted.root();
        let nodes: [NodeId; 3] = tree.children(root).try_into().unwrap();
        for (node, uri) in nodes.into_iter().zip(&uris) {
            tree.node_mut(node)
                .unwrap()
                .set_kind(NodeKind::Sprite {
                    texture: TextureId(0),
                    uv: UvRect::FULL,
                    nine_slice: None,
                })
                .unwrap();
            tree.set_texture_asset_resource(
                node,
                Some(uri.as_str()),
                TextureResource {
                    resolution: Some(TextureResolution::Loading),
                    ..Default::default()
                },
            )
            .unwrap();
            let target = store.path(&format!("$asset::{uri}"));
            store.replace_bindings(&tree, node, [("texture".into(), target, None)]);
        }
        let badge = nodes[0];
        let target = store.path(&format!("$asset::{}", uris[0]));
        store.replace_bindings(
            &tree,
            badge,
            [
                ("texture".into(), target, None),
                ("fallback-color".into(), placeholder.id(), None),
            ],
        );
        store.flush(&mut tree);
        let occupants = nodes.map(|node| tree.occupant_id(node).unwrap());
        let metrics = ViewportMetrics::new([140.0, 100.0]);
        tree.layout(LayoutPass::new(metrics));
        let revision = tree.settled_layout_revision();
        let loading = TextureResolution::Loading;
        assert!(!astc.bind_region(&mut tree, occupants[0], loading).unwrap());
        let descriptors = [bc7, astc, panel];
        for (descriptor, occupant) in descriptors.iter().zip(occupants) {
            assert!(
                descriptor
                    .bind_region(&mut tree, occupant, loading)
                    .unwrap()
            );
        }
        assert!(matches!(
            draw(&tree, root).commands(),
            [DrawCmd::SdfQuad {
                fill: Color::WHITE,
                ..
            }]
        ));

        let pages = [TextureId(5), TextureId(7), TextureId(5)];
        for (descriptor, page) in descriptors.iter().zip(pages) {
            let ready = TextureResolution::Ready(page);
            assert!(store.set_texture_resolution(descriptor.uri(), ready));
        }
        store.flush(&mut tree);
        assert!(!tree.needs_layout(&LayoutPass::new(metrics)));
        assert_eq!(tree.settled_layout_revision(), revision);
        let list = draw(&tree, root);
        let caps = NineSliceInsets {
            left: 2.0,
            top: 3.0,
            right: 4.0,
            bottom: 5.0,
            inset_scale: 1.0,
        };
        let regions = [
            ([3.0 / 32.0, 0.25, 0.375, 0.75], None),
            ([0.25, 0.25, 0.5, 0.5], None),
            ([0.5, 0.0, 1.0, 1.0], Some(caps)),
        ];
        assert_eq!(list.commands().len(), descriptors.len());
        for ((command, ([u0, v0, u1, v1], caps)), page) in
            list.commands().iter().zip(regions).zip(pages)
        {
            let DrawCmd::Sprite {
                texture, uv, paint, ..
            } = command
            else {
                panic!("expected sprite draw, got {command:?}");
            };
            assert_eq!(*texture, page);
            assert_eq!(*uv, UvRect { u0, v0, u1, v1 });
            let insets = paint.and_then(|id| list.texture_paint(id)?.nine_slice);
            assert_eq!(insets, caps);
        }

        let next_page = TextureResolution::Ready(TextureId(9));
        assert!(store.set_texture_resolution(bc7.uri(), next_page));
        store.flush(&mut tree);
        let old_page = TextureResolution::Ready(TextureId(5));
        assert!(!bc7.bind_region(&mut tree, occupants[0], old_page).unwrap());
        assert!(bc7.bind_region(&mut tree, occupants[0], next_page).unwrap());
        assert!(
            matches!(draw(&tree, root).commands().first(), Some(DrawCmd::Sprite {
                texture: TextureId(9), uv, ..
            }) if *uv == bc7.region().uv)
        );
        assert!(!tree.needs_layout(&LayoutPass::new(metrics)));
    }

    #[derive(Default)]
    struct PatchSource {
        bytes: MemoryAssetProvider,
        reads: Vec<String>,
        pending: Option<&'static str>,
    }

    impl AssetProvider for PatchSource {
        fn supports_scheme(&self, scheme: &str) -> bool {
            scheme == "asset"
        }

        fn fetch(&mut self, uri: &str) -> AssetStatus {
            self.reads.push(uri.into());
            if self.pending == Some(uri) {
                return AssetStatus::Pending;
            }
            self.bytes.fetch(uri)
        }

        fn revision(&self, uri: &str) -> Option<u64> {
            self.bytes.revision(uri)
        }
    }

    fn inventory(assets: &[(&str, &[u8])]) -> LiveOpsManifest {
        LiveOpsManifest::new(
            assets
                .iter()
                .map(|(uri, bytes)| LiveOpsEntry::from_bytes(AssetUri::new(uri).unwrap(), bytes)),
        )
        .unwrap()
    }

    #[test]
    fn live_ops_patches_only_changed_bytes_and_rolls_back_on_a_bad_hash() {
        const UI: &str = "asset://live/ui/main.fret";
        const MESSAGES: &str = "asset://live/i18n/en.ftl";
        const ATLAS: &str = "asset://live/atlas/hud.json";
        const STABLE: &str = "asset://live/unchanged.ftl";
        const REMOVED: &str = "asset://live/atlas/old.bc7";
        const ADDED: &str = "asset://live/atlas/hud.bc7";
        let initial: &[(&str, &[u8])] = &[
            (UI, b"@fret(1)\nexport component Main() { text &heading(\"Before\") }"),
            (MESSAGES, b"title = Before"),
            (ATLAS, br#"{"frames":{"hero":{"frame":{"x":0,"y":0,"w":8,"h":8}}},"meta":{"size":{"w":16,"h":8},"image":"old.bc7"}}"#),
            (STABLE, b"hint = Unchanged"),
            (REMOVED, &[0x40; 128]),
        ];
        let desired: &[(&str, &[u8])] = &[
            (UI, b"@fret(1)\nexport component Main() { text &heading(\"After\") }"),
            (ATLAS, br#"{"frames":{"hero":{"frame":{"x":8,"y":0,"w":8,"h":8}}},"meta":{"size":{"w":16,"h":8},"image":"hud.bc7"}}"#),
            (ADDED, &[0x80; 128]),
            (STABLE, b"hint = Unchanged"),
            (MESSAGES, b"title = After"),
        ];
        let base = inventory(initial);
        let target = inventory(desired);
        let mut live = LiveOpsAssetProvider::default();
        let mut source = PatchSource::default();
        for &(uri, bytes) in initial {
            source.bytes.insert(uri, AssetBytes::Static(bytes)).unwrap();
        }
        live.apply_patch(&live.manifest().diff(&base), &mut source)
            .unwrap();
        let revisions: Vec<_> = initial.iter().map(|(uri, _)| live.revision(uri)).collect();
        let uri = AssetUri::new(UI).unwrap();
        let LoadOutcome::Ready(blueprint) = load_blueprint(&mut live, &uri).unwrap() else {
            panic!("expected the verified blueprint");
        };
        let mut reload = LiveBlueprint::new(uri, &blueprint);
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
        let root = mount.root();
        let heading = tree.children(root)[0];
        assert_eq!(tree.text_content(heading).unwrap().as_str(), "Before");

        let plan = base.diff(&target);
        let changed = [ADDED, ATLAS, MESSAGES, UI];
        assert_eq!(
            plan.changed()
                .map(|entry| entry.uri.as_str())
                .collect::<Vec<_>>(),
            changed
        );
        assert_eq!(
            plan.removed().map(AssetUri::as_str).collect::<Vec<_>>(),
            [REMOVED]
        );
        source = PatchSource::default();
        for &(uri, bytes) in desired.iter().filter(|(uri, _)| *uri != STABLE) {
            source.bytes.insert(uri, AssetBytes::Static(bytes)).unwrap();
        }
        source.pending = Some(UI);
        assert!(
            matches!(live.apply_patch(&plan, &mut source), Err(ManifestPatchError::Pending(uri)) if uri.as_str() == UI)
        );
        assert_eq!(source.reads, changed);
        assert_eq!(live.manifest(), &base);
        assert_eq!(live.revision(ADDED), None);

        source.pending = None;
        source.reads.clear();
        source
            .bytes
            .insert(UI, AssetBytes::Static(b"tampered"))
            .unwrap();
        assert!(
            matches!(live.apply_patch(&plan, &mut source), Err(ManifestPatchError::HashMismatch { uri, .. }) if uri.as_str() == UI)
        );
        assert_eq!(source.reads, changed);
        assert_eq!(live.manifest(), &base);
        assert_eq!(live.revision(ADDED), None);
        for (&(uri, expected_bytes), revision) in initial.iter().zip(revisions.iter().copied()) {
            assert!(
                matches!(live.fetch(uri), AssetStatus::Ready { bytes, rev } if bytes.as_ref() == expected_bytes && Some(rev) == revision)
            );
        }

        source.reads.clear();
        source
            .bytes
            .insert(UI, AssetBytes::Static(desired[0].1))
            .unwrap();
        live.apply_patch(&plan, &mut source).unwrap();
        assert_eq!(source.reads, changed);
        assert_eq!(live.manifest(), &target);
        assert!(matches!(live.fetch(REMOVED), AssetStatus::NotFound));
        assert_eq!(live.revision(STABLE), revisions[3]);
        for &(uri, expected) in desired {
            assert!(
                matches!(live.fetch(uri), AssetStatus::Ready { bytes, .. } if bytes.as_ref() == expected)
            );
        }
        let AssetStatus::Ready { bytes, .. } = live.fetch(ATLAS) else {
            panic!("missing verified atlas")
        };
        let atlas =
            ResourceMap::from_tex_packer(&AssetUri::new(ATLAS).unwrap(), bytes.as_ref()).unwrap();
        assert_eq!(atlas.sprite("hero").unwrap().frame.x, 8);
        assert_eq!(atlas.pages()[0].image.as_str(), ADDED);
        assert_eq!(
            reload
                .reload(&mut live, &mut tree, root, &mut store, &mut mount)
                .unwrap(),
            ReloadOutcome::Applied
        );
        assert_eq!(tree.children(root)[0], heading);
        assert_eq!(tree.text_content(heading).unwrap().as_str(), "After");

        source.reads.clear();
        assert_eq!(
            live.apply_patch(&plan, &mut source),
            Err(ManifestPatchError::StaleBase)
        );
        live.apply_patch(&target.diff(&target), &mut source)
            .unwrap();
        assert!(source.reads.is_empty());
    }

    #[test]
    fn live_ops_manifest_round_trips_and_rejects_duplicates_and_bad_hashes() {
        let manifest = inventory(&[
            ("asset://game/locale/en.ftl", b"abc"),
            ("@game/ui/app.fret", b""),
        ]);
        let encoded = serde_json::to_value(&manifest).unwrap();
        assert_eq!(
            serde_json::from_value::<LiveOpsManifest>(encoded.clone()).unwrap(),
            manifest
        );
        assert_eq!(
            manifest.entries()[1].sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let entry = &encoded["entries"][0];
        let duplicate = serde_json::json!({ "entries": [entry, entry] });
        assert!(serde_json::from_value::<LiveOpsManifest>(duplicate).is_err());
        let mut malformed = encoded;
        malformed["entries"][0]["sha256"] = "g".repeat(64).into();
        assert!(serde_json::from_value::<LiveOpsManifest>(malformed).is_err());
    }
}
