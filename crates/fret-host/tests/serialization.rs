use fret_render::{Corners, MaterialId, NineSliceInsets, Rect, UvRect};

#[test]
fn render_values_round_trip_with_named_geometry_and_material_identity() {
    let source = serde_json::json!({
        "material": 7,
        "bounds": {"x": -1.5, "y": 4.0, "width": 25.0, "height": 32.0},
        "corners": {"top_left": 1.0, "top_right": 2.0, "bottom_right": 3.0, "bottom_left": 4.0},
        "slices": {"left": 2.0, "right": 3.0, "top": 4.0, "bottom": 5.0, "inset_scale": 2.0},
        "uv": {"u0": 0.25, "v0": 0.0, "u1": 0.75, "v1": 1.0},
    });
    let material: MaterialId = serde_json::from_value(source["material"].clone()).unwrap();
    let bounds: Rect = serde_json::from_value(source["bounds"].clone()).unwrap();
    let corners: Corners = serde_json::from_value(source["corners"].clone()).unwrap();
    let slices: NineSliceInsets = serde_json::from_value(source["slices"].clone()).unwrap();
    let uv: UvRect = serde_json::from_value(source["uv"].clone()).unwrap();
    assert_eq!(material, MaterialId(7));
    assert_eq!(bounds, Rect::new(-1.5, 4.0, 25.0, 32.0));
    assert_eq!(corners.bottom_right, 3.0);
    assert_eq!(
        [slices.left, slices.right, slices.top, slices.bottom],
        [2.0, 3.0, 4.0, 5.0]
    );
    assert_eq!(slices.inset_scale, 2.0);
    assert_eq!([uv.u0, uv.v0, uv.u1, uv.v1], [0.25, 0.0, 0.75, 1.0]);
    assert_eq!(
        serde_json::json!({"material": material, "bounds": bounds, "corners": corners, "slices": slices, "uv": uv}),
        source
    );
}

#[cfg(not(target_arch = "wasm32"))]
mod docking {
    use dockspace::{
        Axis, DefaultMetrics, DockDocument, DockError, DockLayout, DockNode, DockPolicy, DockRoot,
        DockSurface, Dockspace, DragSource, ExternalKey, ItemKeyMap, LayoutDirection, LogicalRect,
        PersistenceError, RootId, SurfaceId, TabKey, UnknownKeyPolicy,
    };

    const PRIMARY: SurfaceId = SurfaceId::new(1);

    #[test]
    fn document_json_restores_selected_tabs_and_contained_panes_by_external_key() {
        let mut keys = ItemKeyMap::new();
        let editor = keys.ensure_item("editor");
        let preview = keys.ensure_item("preview");
        let inspector = keys.ensure_item("inspector");
        let output = keys.ensure_item("output");
        let layout = DockLayout::new([DockSurface::new(
            PRIMARY,
            DockRoot::new(
                RootId::new(1),
                DockNode::split(
                    Axis::Horizontal,
                    [
                        (DockNode::tabs([editor, preview]).with_selected(1), 3.0),
                        (DockNode::tabs([inspector, output]), 1.0),
                    ],
                )
                .unwrap(),
            ),
        )])
        .unwrap();
        let policy = DockPolicy {
            allow_contained_floating: true,
            allow_multiview: false,
            ..DockPolicy::default()
        };
        let mut dock = Dockspace::from_layout(layout, policy.clone()).unwrap();
        let bounds = LogicalRect::new(0.0, 0.0, 900.0, 600.0).unwrap();
        let loc = dock.item_location(output).unwrap();
        dock.float_source(
            DragSource::Tab {
                tabs: loc.node,
                key: TabKey::Item(output),
            },
            PRIMARY,
            LogicalRect::new(120.0, 80.0, 320.0, 220.0).unwrap(),
            None,
        )
        .unwrap();
        let json = dock
            .save_document(&keys, Some(1))
            .unwrap()
            .to_json_pretty()
            .unwrap();

        let doc = DockDocument::from_json(&json).unwrap();
        assert_eq!(doc.app_version, Some(1));
        let mut restored_keys = ItemKeyMap::new();
        let (restored_layout, report) = doc
            .into_layout_with_policy(&mut restored_keys, UnknownKeyPolicy::KeepVisible, |key| {
                matches!(key.as_str(), "editor" | "preview" | "inspector" | "output")
            })
            .unwrap();
        assert!(report.unknown_keys.is_empty());
        let restored_editor = restored_keys.id_of(&ExternalKey::from("editor")).unwrap();
        let restored_preview = restored_keys.id_of(&ExternalKey::from("preview")).unwrap();
        let restored_inspector = restored_keys
            .id_of(&ExternalKey::from("inspector"))
            .unwrap();
        let restored_output = restored_keys.id_of(&ExternalKey::from("output")).unwrap();
        for (name, id) in [
            ("editor", restored_editor),
            ("preview", restored_preview),
            ("inspector", restored_inspector),
            ("output", restored_output),
        ] {
            assert_eq!(
                restored_keys.key_of(id).map(ExternalKey::as_str),
                Some(name)
            );
        }

        let restored = Dockspace::from_layout(restored_layout, policy).unwrap();
        let solved = restored
            .solve(PRIMARY, bounds, LayoutDirection::Ltr, &DefaultMetrics)
            .unwrap();
        assert_eq!(
            solved.all_panes().map(|pane| pane.item).collect::<Vec<_>>(),
            [restored_preview, restored_inspector, restored_output]
        );
        assert_eq!(solved.contained.len(), 1);
        assert_eq!(solved.all_splitters().count(), 1);
    }

    #[test]
    fn future_workspace_version_is_rejected_before_key_recognition() {
        let future = format!(r#"{{"schema_version":{},"surfaces":[]}}"#, u32::MAX);
        let doc = DockDocument::from_json(&future).unwrap();
        let mut keys = ItemKeyMap::new();
        let error = doc
            .into_layout(&mut keys, |_| {
                panic!("unsupported documents should be rejected before key recognition")
            })
            .expect_err("future documents must be rejected");
        assert!(
            matches!(
                error,
                DockError::Persistence(PersistenceError::UnsupportedVersion {
                    found: u32::MAX,
                    ..
                })
            ),
            "expected schema version persistence error, got {error:?}"
        );
    }
}
