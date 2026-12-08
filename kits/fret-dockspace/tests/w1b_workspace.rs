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
        runtime::paint::SurfacePresentationResult,
    },
};

const SURFACE: SurfaceId = SurfaceId::new(1);
const INSPECTOR: ItemId = ItemId::new(1);
const OUTLINER: ItemId = ItemId::new(2);
const VIEWPORT: ItemId = ItemId::new(3);
const TIMELINE: ItemId = ItemId::new(4);

fn make_studio_host() -> LogicalHost {
    let layout = DockspaceLayout::new([DockspaceSurfaceLayout::new(
        SURFACE,
        DockspaceRootLayout::new(
            RootId::new(1),
            DockspaceNode::split(
                DockspaceAxis::Horizontal,
                [
                    (DockspaceNode::tabs([INSPECTOR, OUTLINER]), 0.35),
                    (
                        DockspaceNode::split(
                            DockspaceAxis::Vertical,
                            [
                                (DockspaceNode::pane(VIEWPORT), 0.7),
                                (DockspaceNode::pane(TIMELINE), 0.3),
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
    LogicalHost::from_layout(layout, DockPolicy::default()).unwrap()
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
    let mut host = make_studio_host();
    let mut workspace = WorkspaceManager::new();

    // Save "Default" workspace preset.
    workspace.save_preset("Default", host.session()).unwrap();
    let initial = present(&mut host);
    let viewport_before = initial.placement(VIEWPORT).expect("viewport visible");
    assert!(initial.placement(TIMELINE).is_some());
    assert!(initial.placement(INSPECTOR).is_some());

    // Maximize viewport pane: hides sibling panes and expands viewport to full surface.
    assert_eq!(
        workspace
            .toggle_maximize(host.session_mut(), SURFACE, VIEWPORT)
            .unwrap(),
        Some(VIEWPORT)
    );
    assert!(workspace.is_maximized(VIEWPORT));
    let zoomed = present(&mut host);
    let viewport_zoomed = zoomed.placement(VIEWPORT).expect("maximized viewport");
    assert!(viewport_zoomed.layout_bounds.width > viewport_before.layout_bounds.width);
    assert!(viewport_zoomed.layout_bounds.height > viewport_before.layout_bounds.height);
    assert!(zoomed.placement(TIMELINE).is_none());
    assert!(zoomed.placement(INSPECTOR).is_none());

    // Save "FocusViewport" preset while zoomed.
    workspace
        .save_preset("FocusViewport", host.session())
        .unwrap();
    assert_eq!(
        workspace.preset_names().collect::<Vec<_>>(),
        vec!["Default", "FocusViewport"]
    );

    // Toggle maximize off restores sibling visibility & split layout.
    assert_eq!(
        workspace
            .toggle_maximize(host.session_mut(), SURFACE, VIEWPORT)
            .unwrap(),
        None
    );
    assert!(!workspace.is_maximized(VIEWPORT));
    let restored = present(&mut host);
    assert!(restored.placement(TIMELINE).is_some());
    assert!(restored.placement(INSPECTOR).is_some());
    assert!(restored.placement(VIEWPORT).is_some());

    // Switch to saved "FocusViewport" preset, then back to "Default".
    assert!(
        workspace
            .apply_preset_to_host("FocusViewport", &mut host, DockPolicy::default())
            .unwrap()
    );
    let focus_map = present(&mut host);
    assert!(focus_map.placement(VIEWPORT).is_some());
    assert!(focus_map.placement(TIMELINE).is_none());
    assert!(focus_map.placement(INSPECTOR).is_none());

    assert!(
        workspace
            .apply_preset_to_host("Default", &mut host, DockPolicy::default())
            .unwrap()
    );
    let default_map = present(&mut host);
    assert!(default_map.placement(VIEWPORT).is_some());
    assert!(default_map.placement(TIMELINE).is_some());
    assert!(default_map.placement(INSPECTOR).is_some());
}

#[test]
fn toggle_maximize_rejects_cross_surface_or_unknown_surface_and_preserves_existing_state() {
    let surface_a = SURFACE;
    let surface_b = SurfaceId::new(2);
    let layout = DockspaceLayout::new([
        DockspaceSurfaceLayout::new(
            surface_a,
            DockspaceRootLayout::new(
                RootId::new(1),
                DockspaceNode::split(
                    DockspaceAxis::Horizontal,
                    [
                        (DockspaceNode::pane(INSPECTOR), 0.5),
                        (DockspaceNode::pane(OUTLINER), 0.5),
                    ],
                )
                .unwrap(),
            ),
        ),
        DockspaceSurfaceLayout::new(
            surface_b,
            DockspaceRootLayout::new(RootId::new(2), DockspaceNode::pane(VIEWPORT)),
        ),
    ])
    .unwrap();
    let mut host = LogicalHost::from_layout(layout, DockPolicy::default()).unwrap();
    let mut workspace = WorkspaceManager::new();

    // Cross-surface request (surface A + item on surface B) must be a no-op and hide nothing.
    assert_eq!(
        workspace
            .toggle_maximize(host.session_mut(), surface_a, VIEWPORT)
            .unwrap(),
        None
    );
    assert_eq!(workspace.maximized(), None);
    assert!(!host.session().view().item_is_hidden(INSPECTOR));
    assert!(!host.session().view().item_is_hidden(OUTLINER));

    // Unknown surface must also be rejected cleanly.
    assert_eq!(
        workspace
            .toggle_maximize(host.session_mut(), SurfaceId::new(99), INSPECTOR)
            .unwrap(),
        None
    );
    assert_eq!(workspace.maximized(), None);

    // Valid maximize on surface A.
    assert_eq!(
        workspace
            .toggle_maximize(host.session_mut(), surface_a, INSPECTOR)
            .unwrap(),
        Some(INSPECTOR)
    );
    assert!(host.session().view().item_is_hidden(OUTLINER));

    // Subsequent invalid cross-surface request must NOT restore or lose existing maximized state.
    assert_eq!(
        workspace
            .toggle_maximize(host.session_mut(), surface_a, VIEWPORT)
            .unwrap(),
        None
    );
    assert_eq!(workspace.maximized(), Some((surface_a, INSPECTOR)));
    assert!(host.session().view().item_is_hidden(OUTLINER));
}

#[test]
fn restore_maximized_preserves_state_when_host_frame_fails_and_succeeds_on_retry() {
    let mut host = make_studio_host();
    let mut workspace = WorkspaceManager::new();
    let _ = present(&mut host);

    assert_eq!(
        workspace
            .toggle_maximize(host.session_mut(), SURFACE, VIEWPORT)
            .unwrap(),
        Some(VIEWPORT)
    );

    // Hold a suspended DockspaceUpdate lease so begin_host_frame() fails with update_in_progress.
    let pending_update = host.session_mut().begin_host_frame().unwrap().suspend();

    assert!(
        workspace.restore_maximized(host.session_mut()).is_err(),
        "begin_host_frame must reject while an update lease is active"
    );
    // Saved maximize state MUST remain intact for retry.
    assert_eq!(workspace.maximized(), Some((SURFACE, VIEWPORT)));

    // Release the pending update and retry restore -> succeeds and reveals all hidden siblings.
    drop(pending_update);
    assert!(workspace.restore_maximized(host.session_mut()).unwrap());
    assert_eq!(workspace.maximized(), None);
    let restored = present(&mut host);
    assert!(restored.placement(VIEWPORT).is_some());
    assert!(restored.placement(TIMELINE).is_some());
    assert!(restored.placement(INSPECTOR).is_some());
}
