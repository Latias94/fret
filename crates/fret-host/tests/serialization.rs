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
    use dockspace::geometry::LogicalRect;
    use dockspace::host::{LogicalHost, LogicalPaintOutcome, SurfaceMetrics};
    use dockspace::model::{
        DockspaceAxis, DockspaceLayout, DockspaceNode, DockspaceRootLayout, DockspaceSurfaceLayout,
        RootId, SurfaceId,
    };
    use dockspace::policy::DockPolicy;
    use dockspace::runtime::persistence::{
        DockspaceDocumentBootstrap, DockspaceDocumentId, DockspacePersistenceErrorKind,
    };
    use dockspace::runtime::{DockspaceSession, paint::SurfacePresentationResult};

    const PRIMARY: SurfaceId = SurfaceId::new(1);

    #[test]
    fn document_json_restores_selected_tabs_and_contained_panes_by_external_key() {
        let document = DockspaceDocumentId::from_name("fret-host-test-workspace");
        let mut bootstrap = DockspaceDocumentBootstrap::new(document);
        let editor = bootstrap.ensure_item("editor").unwrap();
        let preview = bootstrap.ensure_item("preview").unwrap();
        let inspector = bootstrap.ensure_item("inspector").unwrap();
        let output = bootstrap.ensure_item("output").unwrap();
        let layout = DockspaceLayout::new([DockspaceSurfaceLayout::new(
            PRIMARY,
            DockspaceRootLayout::new(
                RootId::new(1),
                DockspaceNode::split(
                    DockspaceAxis::Horizontal,
                    [
                        (
                            DockspaceNode::tabs_with_selection([editor, preview], Some(preview))
                                .unwrap(),
                            3.0,
                        ),
                        (DockspaceNode::tabs([inspector, output]), 1.0),
                    ],
                )
                .unwrap(),
            ),
        )])
        .unwrap();
        let mut policy = DockPolicy::default();
        policy.set_allow_contained_floating(true);
        let session =
            DockspaceSession::from_persistent_layout(layout, policy.clone(), bootstrap).unwrap();
        let mut host = LogicalHost::new(session).unwrap();
        let mut metrics = SurfaceMetrics::new(LogicalRect::new(0.0, 0.0, 900.0, 600.0).unwrap());
        let LogicalPaintOutcome::Ready { presentation, .. } =
            host.paint_display_list(PRIMARY, &mut metrics).unwrap()
        else {
            panic!("initial logical workspace should be paintable")
        };
        host.finish_presentation(presentation, SurfacePresentationResult::Presented)
            .unwrap();
        let mut frame = host.session_mut().begin_host_frame().unwrap();
        frame.float_item_current(output, PRIMARY).unwrap();
        frame.commit().unwrap();
        let json = host.session_mut().save_document_json().unwrap();

        let recognized = |id, key: &str| {
            id == document && matches!(key, "editor" | "preview" | "inspector" | "output")
        };
        let restored = DockspaceSession::from_document_json(&json, policy, recognized).unwrap();
        for (key, item) in [
            ("editor", editor),
            ("preview", preview),
            ("inspector", inspector),
            ("output", output),
        ] {
            assert_eq!(restored.item_id_for_external_key(key), Some(item));
            assert_eq!(restored.external_key_for_item(item), Some(key));
        }
        assert_eq!(restored.next_document_generation(), Some(1));

        let mut restored = LogicalHost::new(restored).unwrap();
        let LogicalPaintOutcome::Ready {
            payload,
            presentation,
            ..
        } = restored.paint_display_list(PRIMARY, &mut metrics).unwrap()
        else {
            panic!("restored logical workspace should be paintable")
        };
        assert_eq!(
            payload.panes().map(|pane| pane.item).collect::<Vec<_>>(),
            [preview, inspector, output]
        );
        assert_eq!(payload.contained_frames().count(), 1);
        assert_eq!(payload.splitters().count(), 1);
        restored
            .finish_presentation(presentation, SurfacePresentationResult::Presented)
            .unwrap();
    }

    #[test]
    fn future_workspace_version_is_a_typed_restore_error() {
        let future = format!("[{}, {{}}]", u32::MAX);
        let error = DockspaceSession::from_document_json(
            future.as_bytes(),
            DockPolicy::default(),
            |_, _| panic!("unsupported documents should be rejected before key recognition"),
        )
        .expect_err("future documents must be rejected");
        assert_eq!(
            error.kind(),
            DockspacePersistenceErrorKind::UnsupportedVersion
        );
    }
}
