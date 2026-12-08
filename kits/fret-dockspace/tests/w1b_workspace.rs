use std::time::Duration;

use fret_dockspace::{
    PresentedPaneMap, TabSpringLoad, WorkspaceManager, activate_tab,
    dockspace::{
        geometry::LogicalRect,
        host::{LogicalHost, LogicalPaintOutcome, SurfaceMetrics},
        model::{
            DockspaceAxis, DockspaceLayout, DockspaceNode, DockspaceRootLayout,
            DockspaceSurfaceLayout, ItemId, RootId, SurfaceId,
        },
        policy::DockPolicy,
        runtime::{
            DockspaceSession,
            paint::SurfacePresentationResult,
            persistence::{DockspaceDocumentBootstrap, DockspaceDocumentId},
        },
    },
};

const SURFACE: SurfaceId = SurfaceId::new(1);
const INSPECTOR: ItemId = ItemId::new(1);
const OUTLINER: ItemId = ItemId::new(2);
const VIEWPORT: ItemId = ItemId::new(3);

fn make_persistent_host() -> (LogicalHost, ItemId, ItemId, ItemId, ItemId) {
    let mut bootstrap =
        DockspaceDocumentBootstrap::new(DockspaceDocumentId::from_name("w1b-workspace"));
    let inspector = bootstrap.ensure_item("inspector").unwrap();
    let outliner = bootstrap.ensure_item("outliner").unwrap();
    let viewport = bootstrap.ensure_item("viewport").unwrap();
    let timeline = bootstrap.ensure_item("timeline").unwrap();
    let layout = DockspaceLayout::new([DockspaceSurfaceLayout::new(
        SURFACE,
        DockspaceRootLayout::new(
            RootId::new(1),
            DockspaceNode::split(
                DockspaceAxis::Horizontal,
                [
                    (DockspaceNode::tabs([inspector, outliner]), 0.35),
                    (
                        DockspaceNode::split(
                            DockspaceAxis::Vertical,
                            [
                                (DockspaceNode::pane(viewport), 0.7),
                                (DockspaceNode::pane(timeline), 0.3),
                            ],
                        )
                        .unwrap(),
                        0.65,
                    ),
                ],
            )
            .unwrap(),
        ),
    )])
    .unwrap();
    let session =
        DockspaceSession::from_persistent_layout(layout, DockPolicy::default(), bootstrap).unwrap();
    (
        LogicalHost::new(session).unwrap(),
        inspector,
        outliner,
        viewport,
        timeline,
    )
}

fn present(host: &mut LogicalHost) -> PresentedPaneMap {
    let mut metrics = SurfaceMetrics::new(LogicalRect::new(0.0, 0.0, 900.0, 600.0).unwrap())
        .with_default_overflow_controls();
    let (display, token) = match host.paint_display_list(SURFACE, &mut metrics).unwrap() {
        LogicalPaintOutcome::Ready {
            payload,
            presentation,
            ..
        } => (payload, presentation),
        LogicalPaintOutcome::Deferred { reason, .. } => panic!("unexpected deferral: {reason:?}"),
    };
    let outputs = token.into_outputs();
    let artifact = outputs[0].presentation_artifact();
    let session = host.session_mut();
    session
        .report_surface_presentations(outputs, SurfacePresentationResult::Presented)
        .unwrap();
    let _ = session.begin_host_frame().unwrap().commit().unwrap();
    PresentedPaneMap::from_display_list(&display, artifact)
}

#[test]
fn tab_spring_load_switches_unselected_tab_after_dwell_and_fires_once() {
    let layout = DockspaceLayout::new([DockspaceSurfaceLayout::new(
        SURFACE,
        DockspaceRootLayout::new(
            RootId::new(1),
            DockspaceNode::tabs([INSPECTOR, OUTLINER, VIEWPORT]),
        ),
    )])
    .unwrap();
    let mut host = LogicalHost::from_layout(layout, DockPolicy::default()).unwrap();
    let map = present(&mut host);

    let outliner_tab = map
        .tabs()
        .iter()
        .find(|tab| tab.item == OUTLINER)
        .copied()
        .expect("outliner tab header presented");
    assert!(!outliner_tab.selected);
    let center = [
        outliner_tab.bounds.x + outliner_tab.bounds.width * 0.5,
        outliner_tab.bounds.y + outliner_tab.bounds.height * 0.5,
    ];

    let mut spring = TabSpringLoad::new(Duration::from_millis(400));
    // Hovering without an active drag never triggers spring-load.
    assert_eq!(
        spring.update(&map, false, Some(center), Duration::from_millis(500)),
        None
    );
    // Hovering with an active drag fires once after 400ms.
    assert_eq!(
        spring.update(&map, true, Some(center), Duration::from_millis(399)),
        None
    );
    assert_eq!(
        spring.update(&map, true, Some(center), Duration::from_millis(1)),
        Some(OUTLINER)
    );
    // Does not re-fire while staying on the same tab.
    assert_eq!(
        spring.update(&map, true, Some(center), Duration::from_millis(400)),
        None
    );

    assert!(activate_tab(host.session_mut(), OUTLINER).unwrap());
    let updated = present(&mut host);
    assert!(
        updated
            .tabs()
            .iter()
            .any(|tab| tab.item == OUTLINER && tab.selected)
    );
    assert!(updated.placement(OUTLINER).is_some());
}

#[test]
fn workspace_manager_toggles_pane_maximize_and_switches_named_presets() {
    let (mut host, inspector, outliner, viewport, timeline) = make_persistent_host();
    let mut workspace = WorkspaceManager::new();

    // Save "Default" workspace preset.
    workspace
        .save_preset("Default", host.session_mut())
        .unwrap();
    let initial = present(&mut host);
    let viewport_before = initial.placement(viewport).expect("viewport visible");
    assert!(initial.placement(timeline).is_some());
    assert!(initial.placement(inspector).is_some());

    // Maximize viewport pane: hides sibling panes and expands viewport to full surface.
    assert_eq!(
        workspace
            .toggle_maximize(host.session_mut(), SURFACE, viewport)
            .unwrap(),
        Some(viewport)
    );
    assert!(workspace.is_maximized(viewport));
    let zoomed = present(&mut host);
    let viewport_zoomed = zoomed.placement(viewport).expect("maximized viewport");
    assert!(viewport_zoomed.layout_bounds.width > viewport_before.layout_bounds.width);
    assert!(viewport_zoomed.layout_bounds.height > viewport_before.layout_bounds.height);
    assert!(zoomed.placement(timeline).is_none());
    assert!(zoomed.placement(inspector).is_none());

    // Save "FocusViewport" preset while zoomed.
    workspace
        .save_preset("FocusViewport", host.session_mut())
        .unwrap();
    assert_eq!(
        workspace.preset_names().collect::<Vec<_>>(),
        vec!["Default", "FocusViewport"]
    );

    // Toggle maximize off restores sibling visibility & split layout.
    assert_eq!(
        workspace
            .toggle_maximize(host.session_mut(), SURFACE, viewport)
            .unwrap(),
        None
    );
    assert!(!workspace.is_maximized(viewport));
    let restored = present(&mut host);
    assert!(restored.placement(timeline).is_some());
    assert!(restored.placement(inspector).is_some());
    assert!(restored.placement(viewport).is_some());
    let _ = outliner;

    // Switch to saved "FocusViewport" preset, then back to "Default".
    assert!(
        workspace
            .apply_preset("FocusViewport", host.session_mut(), |_, _| true)
            .unwrap()
    );
    let focus_map = present(&mut host);
    assert!(focus_map.placement(viewport).is_some());
    assert!(focus_map.placement(timeline).is_none());

    assert!(
        workspace
            .apply_preset("Default", host.session_mut(), |_, _| true)
            .unwrap()
    );
    let default_map = present(&mut host);
    assert!(default_map.placement(viewport).is_some());
    assert!(default_map.placement(timeline).is_some());
    assert!(default_map.placement(inspector).is_some());
}
