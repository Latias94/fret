use std::time::Duration;

use fret_core::{
    layout::Direction,
    text::{TextLayoutCache, TextStyle},
};
use fret_dockspace::{
    DockChromeState, SolvedSurface, TabLabelMeasurer, TabSpringLoad, TabTextNodes,
    WorkspaceManager, activate_tab,
    dockspace::{
        Axis, DefaultMetrics, DockLayout, DockNode, DockPolicy, DockRoot, DockSurface, Dockspace,
        ItemId, LayoutDirection, LogicalRect, RootId, SurfaceId,
    },
};

const SURFACE: SurfaceId = SurfaceId::new(1);
const INSPECTOR: ItemId = ItemId::new(1);
const OUTLINER: ItemId = ItemId::new(2);
const VIEWPORT: ItemId = ItemId::new(3);
const TIMELINE: ItemId = ItemId::new(4);

fn make_studio_dock() -> Dockspace {
    let layout = DockLayout::new([DockSurface::new(
        SURFACE,
        DockRoot::new(
            RootId::new(1),
            DockNode::split(
                Axis::Horizontal,
                [
                    (DockNode::tabs([INSPECTOR, OUTLINER]), 0.35),
                    (
                        DockNode::split(
                            Axis::Vertical,
                            [
                                (DockNode::pane(VIEWPORT), 0.7),
                                (DockNode::pane(TIMELINE), 0.3),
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
    Dockspace::from_layout(layout, DockPolicy::default()).unwrap()
}

fn solve(dock: &Dockspace, chrome: &mut DockChromeState) -> SolvedSurface {
    let mut titles = TabTextNodes::new();
    let mut text = TextLayoutCache::new();
    let authored = TextStyle::default();
    let style = authored.resolve(Direction::Ltr, None, 13.0);
    let mut measurer = TabLabelMeasurer::new(&mut text, &mut titles, style, 1.0);
    chrome
        .solve(
            dock,
            SURFACE,
            LogicalRect::new(0.0, 0.0, 900.0, 600.0).unwrap(),
            LayoutDirection::Ltr,
            &DefaultMetrics,
            &mut measurer,
        )
        .unwrap()
}

#[test]
fn tab_spring_load_switches_unselected_tab_after_dwell_and_fires_once() {
    let layout = DockLayout::new([DockSurface::new(
        SURFACE,
        DockRoot::new(
            RootId::new(1),
            DockNode::tabs([INSPECTOR, OUTLINER, VIEWPORT]),
        ),
    )])
    .unwrap();
    let mut dock = Dockspace::from_layout(layout, DockPolicy::default()).unwrap();
    let mut chrome = DockChromeState::new();
    let surface = solve(&dock, &mut chrome);

    let outliner_tab = surface
        .tabs()
        .iter()
        .find(|tab| tab.item == Some(OUTLINER))
        .copied()
        .expect("outliner tab header solved");
    assert!(!outliner_tab.selected);
    let center = [
        outliner_tab.bounds.x + outliner_tab.bounds.width * 0.5,
        outliner_tab.bounds.y + outliner_tab.bounds.height * 0.5,
    ];

    let mut spring = TabSpringLoad::new(Duration::from_millis(400));
    assert_eq!(
        spring.update(&surface, false, Some(center), Duration::from_millis(500)),
        None
    );
    assert_eq!(
        spring.update(&surface, true, Some(center), Duration::from_millis(399)),
        None
    );
    assert_eq!(
        spring.update(&surface, true, Some(center), Duration::from_millis(1)),
        Some(OUTLINER)
    );
    assert_eq!(
        spring.update(&surface, true, Some(center), Duration::from_millis(400)),
        None
    );

    assert!(activate_tab(&mut dock, OUTLINER).unwrap());
    let updated = solve(&dock, &mut chrome);
    assert!(
        updated
            .tabs()
            .iter()
            .any(|tab| tab.item == Some(OUTLINER) && tab.selected)
    );
    assert!(updated.placement(OUTLINER).is_some());
}

#[test]
fn workspace_manager_uses_native_zoom_and_switches_named_presets() {
    let mut dock = make_studio_dock();
    let mut chrome = DockChromeState::new();
    let mut workspace = WorkspaceManager::new();

    workspace.save_preset("Default", &dock);
    let initial = solve(&dock, &mut chrome);
    let viewport_before = initial.placement(VIEWPORT).expect("viewport visible");
    assert!(initial.placement(TIMELINE).is_some());
    assert!(initial.placement(INSPECTOR).is_some());

    // Maximize viewport via native ZoomTarget: expands to full surface without mutating item visibility.
    assert!(
        workspace
            .toggle_maximize(&mut dock, SURFACE, VIEWPORT)
            .unwrap()
            .is_some()
    );
    assert!(WorkspaceManager::is_maximized(&dock, SURFACE, VIEWPORT));
    let zoomed = solve(&dock, &mut chrome);
    let viewport_zoomed = zoomed.placement(VIEWPORT).expect("maximized viewport");
    assert!(viewport_zoomed.layout_bounds.width > viewport_before.layout_bounds.width);
    assert!(viewport_zoomed.layout_bounds.height > viewport_before.layout_bounds.height);
    assert!(zoomed.placement(TIMELINE).is_none());
    assert!(zoomed.placement(INSPECTOR).is_none());

    // Toggle maximize off restores split layout.
    assert_eq!(
        workspace
            .toggle_maximize(&mut dock, SURFACE, VIEWPORT)
            .unwrap(),
        None
    );
    assert!(!WorkspaceManager::is_maximized(&dock, SURFACE, VIEWPORT));
    let restored = solve(&dock, &mut chrome);
    assert!(restored.placement(TIMELINE).is_some());
    assert!(restored.placement(INSPECTOR).is_some());
    assert!(restored.placement(VIEWPORT).is_some());

    // Save a custom single-viewport preset and switch between presets via reset_layout.
    workspace.insert_preset(
        "FocusViewport",
        DockLayout::new([DockSurface::new(
            SURFACE,
            DockRoot::new(RootId::new(1), DockNode::pane(VIEWPORT)),
        )])
        .unwrap(),
    );
    assert_eq!(
        workspace.preset_names().collect::<Vec<_>>(),
        vec!["Default", "FocusViewport"]
    );
    assert!(workspace.apply_preset("FocusViewport", &mut dock).unwrap());
    let focus_map = solve(&dock, &mut chrome);
    assert!(focus_map.placement(VIEWPORT).is_some());
    assert!(focus_map.placement(TIMELINE).is_none());

    assert!(workspace.apply_preset("Default", &mut dock).unwrap());
    let default_map = solve(&dock, &mut chrome);
    assert!(default_map.placement(VIEWPORT).is_some());
    assert!(default_map.placement(TIMELINE).is_some());
    assert!(default_map.placement(INSPECTOR).is_some());
}

#[test]
fn toggle_maximize_rejects_cross_surface_or_unknown_surface_without_affecting_existing_zoom() {
    let surface_a = SURFACE;
    let surface_b = SurfaceId::new(2);
    let layout = DockLayout::new([
        DockSurface::new(
            surface_a,
            DockRoot::new(
                RootId::new(1),
                DockNode::split(
                    Axis::Horizontal,
                    [
                        (DockNode::pane(INSPECTOR), 0.5),
                        (DockNode::pane(OUTLINER), 0.5),
                    ],
                )
                .unwrap(),
            ),
        ),
        DockSurface::new(
            surface_b,
            DockRoot::new(RootId::new(2), DockNode::pane(VIEWPORT)),
        ),
    ])
    .unwrap();
    let mut dock = Dockspace::from_layout(layout, DockPolicy::default()).unwrap();
    let mut workspace = WorkspaceManager::new();

    assert_eq!(
        workspace
            .toggle_maximize(&mut dock, surface_a, VIEWPORT)
            .unwrap(),
        None
    );
    assert_eq!(dock.zoomed(surface_a), None);

    assert_eq!(
        workspace
            .toggle_maximize(&mut dock, SurfaceId::new(99), INSPECTOR)
            .unwrap(),
        None
    );
    assert_eq!(dock.zoomed(surface_a), None);

    assert!(
        workspace
            .toggle_maximize(&mut dock, surface_a, INSPECTOR)
            .unwrap()
            .is_some()
    );
    assert!(WorkspaceManager::is_maximized(&dock, surface_a, INSPECTOR));

    // Invalid target on surface A must preserve the existing zoom on INSPECTOR.
    assert_eq!(
        workspace
            .toggle_maximize(&mut dock, surface_a, VIEWPORT)
            .unwrap(),
        None
    );
    assert!(WorkspaceManager::is_maximized(&dock, surface_a, INSPECTOR));
}
