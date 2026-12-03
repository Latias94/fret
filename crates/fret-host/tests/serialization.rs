use std::collections::HashMap;

use fret_host::dock::{
    DockEdge, DockPlacement, Dockspace, HostWindowId, PresentationReceipt, SavedWorkspaceLayout,
    SplitAxis, SurfaceId, WORKSPACE_LAYOUT_SCHEMA_VERSION, WindowGeometry, WindowMode,
    WorkspaceLayout, WorkspaceLayoutError,
};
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

#[test]
fn workspace_json_restores_committed_splits_tabs_and_window_geometry_with_fresh_ids() {
    let primary = HostWindowId::PRIMARY;
    let preview_window = HostWindowId(11);
    let output_window = HostWindowId(23);
    let editor = SurfaceId(10);
    let scene = SurfaceId(12);
    let inspector = SurfaceId(15);
    let preview = SurfaceId(21);
    let output = SurfaceId(42);

    let mut dock = Dockspace::default();
    assert!(dock.register(editor, primary));
    let split = dock
        .begin_presentations_at(
            &[scene, inspector],
            primary,
            DockPlacement::Split {
                anchor: editor,
                edge: DockEdge::Right,
                ratio: 0.25,
            },
        )
        .unwrap();
    assert!(
        dock.acknowledge(split, PresentationReceipt::Presented(primary))
            .is_some()
    );
    assert!(dock.set_split_ratio(primary, &[], 0.625));
    assert!(dock.activate(primary, inspector));
    for (surface, window) in [(output, output_window), (preview, preview_window)] {
        let ticket = dock.begin_presentation(surface, window).unwrap();
        assert!(
            dock.acknowledge(ticket, PresentationReceipt::Presented(window))
                .is_some()
        );
    }
    let _pending = dock
        .begin_presentation(inspector, HostWindowId(99))
        .unwrap();

    let panels = HashMap::from([
        (editor, "editor"),
        (scene, "scene"),
        (inspector, "inspector"),
        (preview, "preview"),
        (output, "output"),
    ]);
    let geometry = HashMap::from([
        (
            primary,
            WindowGeometry {
                mode: WindowMode::Windowed,
                size: [1280, 720],
                position: Some([-1000, 60]),
            },
        ),
        (
            preview_window,
            WindowGeometry {
                mode: WindowMode::Maximized,
                size: [800, 600],
                position: None,
            },
        ),
        (
            output_window,
            WindowGeometry {
                mode: WindowMode::Fullscreen,
                size: [1920, 1080],
                position: Some([1900, 0]),
            },
        ),
    ]);
    let saved = dock.snapshot(
        |surface| panels.get(&surface).copied(),
        |window| geometry[&window],
    );
    let json = serde_json::to_string(&saved).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json).unwrap(),
        serde_json::json!({
            "schema_version": WORKSPACE_LAYOUT_SCHEMA_VERSION,
            "windows": [
                {"mode": "windowed", "size": [1280, 720], "position": [-1000, 60], "active": "inspector", "layout": {
                    "kind": "split", "axis": "horizontal", "ratio": 0.625,
                    "first": {"kind": "tabs", "panels": ["editor"], "active": "editor"},
                    "second": {"kind": "tabs", "panels": ["scene", "inspector"], "active": "inspector"}
                }},
                {"mode": "maximized", "size": [800, 600], "active": "preview", "layout": {
                    "kind": "tabs", "panels": ["preview"], "active": "preview"
                }},
                {"mode": "fullscreen", "size": [1920, 1080], "position": [1900, 0], "active": "output", "layout": {
                    "kind": "tabs", "panels": ["output"], "active": "output"
                }}
            ]
        })
    );

    let decoded = serde_json::from_str(&json).unwrap();
    let panels = HashMap::from([
        ("editor", SurfaceId(110)),
        ("scene", SurfaceId(112)),
        ("inspector", SurfaceId(115)),
        ("preview", SurfaceId(121)),
        ("output", SurfaceId(142)),
    ]);
    let mut restored = Dockspace::default();
    let windows = restored
        .restore(&decoded, |key| panels.get(key).copied(), &[])
        .unwrap();
    assert_eq!(
        windows,
        [
            (primary, geometry[&primary]),
            (HostWindowId(2), geometry[&preview_window]),
            (HostWindowId(3), geometry[&output_window]),
        ]
    );
    assert_eq!(
        restored.layout(primary),
        Some(&WorkspaceLayout::Split {
            axis: SplitAxis::Horizontal,
            ratio: 0.625,
            first: Box::new(WorkspaceLayout::Tabs {
                surfaces: vec![panels["editor"]],
                active: Some(panels["editor"])
            }),
            second: Box::new(WorkspaceLayout::Tabs {
                surfaces: vec![panels["scene"], panels["inspector"]],
                active: Some(panels["inspector"])
            }),
        })
    );
    assert_eq!(restored.active_surface(primary), Some(panels["inspector"]));
    assert_eq!(restored.window(panels["preview"]), Some(HostWindowId(2)));
    assert_eq!(restored.window(panels["output"]), Some(HostWindowId(3)));
    assert_eq!(restored.window(inspector), None);
    assert!(!restored.is_admitted(preview_window));
    assert!(!restored.is_admitted(output_window));
}

#[test]
fn future_workspace_version_is_a_typed_restore_error() {
    let version = WORKSPACE_LAYOUT_SCHEMA_VERSION + 1;
    let future: SavedWorkspaceLayout = serde_json::from_value(serde_json::json!({
        "schema_version": version, "windows": []
    }))
    .unwrap();
    let mut dock = Dockspace::default();
    assert_eq!(
        dock.restore(&future, |_| None, &[]),
        Err(WorkspaceLayoutError::UnsupportedVersion {
            found: version,
            supported: WORKSPACE_LAYOUT_SCHEMA_VERSION,
        })
    );
    assert!(dock.register(SurfaceId::ROOT, HostWindowId::PRIMARY));
}
