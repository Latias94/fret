use std::time::Duration;

use fret_core::{
    PointerButton,
    layout::Direction,
    text::{TextLayoutCache, TextStyle},
};
use fret_dockspace::{
    DockChromeState, DockInputController, DockPainter, PanePlacement, PointerClearance,
    SolvedSurface, TabLabelMeasurer, TabSpringLoad, TabTextNodes, WorkspaceManager, activate_tab,
    dockspace::{
        Axis, DefaultMetrics, DockLayout, DockNode, DockPolicy, DockRoot, DockSurface, Dockspace,
        DragModifiers, ItemId, LayoutDirection, LogicalPoint, LogicalRect, RootId, SolvedEdgeDock,
        SolvedFloating, SolvedJunction, SolvedOverlay, SolvedSplitter, SolvedTabs, SurfaceId,
    },
    paint_surface,
};

const SURFACE: SurfaceId = SurfaceId::new(1);
const INSPECTOR: ItemId = ItemId::new(1);
const OUTLINER: ItemId = ItemId::new(2);
const VIEWPORT: ItemId = ItemId::new(3);
const TIMELINE: ItemId = ItemId::new(4);
const CONSOLE: ItemId = ItemId::new(5);
const ASSETS: ItemId = ItemId::new(6);

#[derive(Default)]
struct InvariantPainter {
    panes: usize,
    splitters: usize,
    tabs: usize,
    popups: usize,
}

fn assert_finite_rect(rect: LogicalRect) {
    assert!(
        rect.x().is_finite()
            && rect.y().is_finite()
            && rect.width().is_finite()
            && rect.height().is_finite()
            && rect.width() >= 0.0
            && rect.height() >= 0.0,
        "dockspace emitted invalid rect: {rect:?}"
    );
}

impl DockPainter for InvariantPainter {
    type Error = ();

    fn paint_edge_dock(&mut self, _: SurfaceId, dock: &SolvedEdgeDock) -> Result<(), Self::Error> {
        assert_finite_rect(dock.bounds);
        Ok(())
    }

    fn paint_floating_frame(
        &mut self,
        _: SurfaceId,
        floating: &SolvedFloating,
    ) -> Result<(), Self::Error> {
        if let Some(bounds) = floating.tree.bounds {
            assert_finite_rect(bounds);
        }
        Ok(())
    }

    fn paint_tabs_chrome(
        &mut self,
        _: SurfaceId,
        tabs: &SolvedTabs,
        _: Option<&fret_dockspace::dockspace_chrome::SolvedTabStrip>,
    ) -> Result<(), Self::Error> {
        assert_finite_rect(tabs.bounds);
        self.tabs += 1;
        Ok(())
    }

    fn paint_splitter(
        &mut self,
        _: SurfaceId,
        splitter: &SolvedSplitter,
    ) -> Result<(), Self::Error> {
        assert_finite_rect(splitter.draw_bounds);
        self.splitters += 1;
        Ok(())
    }

    fn paint_junction(
        &mut self,
        _: SurfaceId,
        junction: &SolvedJunction,
    ) -> Result<(), Self::Error> {
        assert_finite_rect(junction.hit_bounds);
        Ok(())
    }

    fn paint_pane(&mut self, placement: PanePlacement) -> Result<(), Self::Error> {
        assert!(
            placement.layout_bounds.x.is_finite()
                && placement.layout_bounds.y.is_finite()
                && placement.layout_bounds.width.is_finite()
                && placement.layout_bounds.height.is_finite()
                && placement.layout_bounds.width >= 0.0
                && placement.layout_bounds.height >= 0.0
        );
        self.panes += 1;
        Ok(())
    }

    fn paint_overlay(&mut self, _: SurfaceId, _: &SolvedOverlay) -> Result<(), Self::Error> {
        Ok(())
    }

    fn paint_popup(
        &mut self,
        _: SurfaceId,
        popup: &fret_dockspace::SolvedOpenPopup,
    ) -> Result<(), Self::Error> {
        assert_finite_rect(popup.menu.bounds);
        self.popups += 1;
        Ok(())
    }
}

fn make_dock() -> Dockspace {
    let layout = DockLayout::new([DockSurface::new(
        SURFACE,
        DockRoot::new(
            RootId::new(1),
            DockNode::split(
                Axis::Horizontal,
                [
                    (DockNode::tabs([INSPECTOR, OUTLINER, ASSETS]), 0.30),
                    (
                        DockNode::split(
                            Axis::Vertical,
                            [
                                (DockNode::pane(VIEWPORT), 0.68),
                                (DockNode::tabs([TIMELINE, CONSOLE]), 0.32),
                            ],
                        )
                        .unwrap(),
                        0.70,
                    ),
                ],
            )
            .unwrap(),
        ),
    )])
    .unwrap();
    Dockspace::from_layout(layout, DockPolicy::default()).unwrap()
}

fn solve(
    dock: &Dockspace,
    chrome: &mut DockChromeState,
    size: (f64, f64),
    dir: LayoutDirection,
) -> SolvedSurface {
    let mut titles = TabTextNodes::new();
    let mut text = TextLayoutCache::new();
    let authored = TextStyle::default();
    let text_dir = match dir {
        LayoutDirection::Ltr => Direction::Ltr,
        LayoutDirection::Rtl => Direction::Rtl,
    };
    let style = authored.resolve(text_dir, None, 13.0);
    let mut measurer = TabLabelMeasurer::new(&mut text, &mut titles, style, 1.0);
    chrome
        .solve(
            dock,
            SURFACE,
            LogicalRect::new(0.0, 0.0, size.0, size.1).unwrap(),
            dir,
            &DefaultMetrics,
            &mut measurer,
        )
        .unwrap()
}

/// Fuzzes `fret-dockspace` across multi-pane split resizes, tab drags, spring-load dwells,
/// native zoom/maximize + preset restoration, LTR/RTL toggling, narrow/degenerate bounds,
/// and `paint_surface` Z-order invariants.
pub(super) fn fuzz_dockspace(stream: &[u8]) {
    let mut dock = make_dock();
    let mut chrome = DockChromeState::new();
    let mut input = DockInputController::new();
    let mut workspace = WorkspaceManager::new();
    let mut spring = TabSpringLoad::new(Duration::from_millis(300));

    workspace.save_preset("default", &dock);
    let mut size = (900.0, 600.0);
    let mut dir = LayoutDirection::Ltr;
    let mut now = Duration::ZERO;
    let all_items = [INSPECTOR, OUTLINER, VIEWPORT, TIMELINE, CONSOLE, ASSETS];

    for chunk in stream.chunks(4).take(24) {
        let op = chunk[0] % 9;
        let a = chunk.get(1).copied().unwrap_or(0);
        let b = chunk.get(2).copied().unwrap_or(0);
        let c = chunk.get(3).copied().unwrap_or(0);
        now += Duration::from_millis(u64::from(c) + 16);

        let surface = solve(&dock, &mut chrome, size, dir);
        match op {
            0 => {
                // Resize surface across narrow mobile-like, normal, and ultra-wide bounds.
                size = match a % 5 {
                    0 => (40.0, 40.0),
                    1 => (180.0, 120.0),
                    2 => (640.0, 480.0),
                    3 => (1280.0, 720.0),
                    _ => (320.0 + f64::from(b) * 4.0, 200.0 + f64::from(c) * 2.0),
                };
            }
            1 => {
                // Toggle LTR/RTL direction.
                dir = if a & 1 == 0 {
                    LayoutDirection::Ltr
                } else {
                    LayoutDirection::Rtl
                };
            }
            2 => {
                // Activate a tab item directly.
                let item = all_items[usize::from(a) % all_items.len()];
                let _ = activate_tab(&mut dock, item);
            }
            3 => {
                // Toggle native zoom/maximize and occasionally restore.
                let item = all_items[usize::from(a) % all_items.len()];
                let _ = workspace.toggle_maximize(&mut dock, SURFACE, item);
                if b & 1 == 1 {
                    let _ = workspace.restore_maximized(&mut dock, SURFACE);
                    assert!(!WorkspaceManager::is_maximized(&dock, SURFACE, item));
                }
            }
            4 => {
                // Drag a solved splitter (if present) and verify pointer_up or cancel releases gesture.
                if let Some(splitter) = surface
                    .layout()
                    .main
                    .as_ref()
                    .and_then(|tree| tree.splitters.first())
                {
                    let start_x = splitter.hit_bounds.x() + splitter.hit_bounds.width() * 0.5;
                    let start_y = splitter.hit_bounds.y() + splitter.hit_bounds.height() * 0.5;
                    if let (Ok(start), Ok(mid), Ok(end)) = (
                        LogicalPoint::new(start_x, start_y),
                        LogicalPoint::new(
                            (start_x + f64::from(a as i8)).clamp(0.0, size.0),
                            (start_y + f64::from(b as i8)).clamp(0.0, size.1),
                        ),
                        LogicalPoint::new(
                            (start_x + f64::from(c as i8)).clamp(0.0, size.0),
                            (start_y - f64::from(a as i8)).clamp(0.0, size.1),
                        ),
                    ) {
                        let _ = input.pointer_down(
                            &mut dock,
                            &mut chrome,
                            &surface,
                            start,
                            PointerButton::Primary,
                            PointerClearance::Unobstructed,
                            &DefaultMetrics,
                        );
                        let _ = input.pointer_move(
                            &mut dock,
                            &mut chrome,
                            &surface,
                            mid,
                            DragModifiers::default(),
                            now,
                            &DefaultMetrics,
                        );
                        if c & 1 == 0 {
                            let _ = input.pointer_up(
                                &mut dock,
                                &mut chrome,
                                &surface,
                                end,
                                PointerButton::Primary,
                                &DefaultMetrics,
                            );
                        } else {
                            let _ = input.cancel(&mut dock, &mut chrome);
                        }
                        assert!(
                            !input.has_active_gesture(&dock),
                            "dock splitter gesture must release after pointer_up/cancel"
                        );
                    }
                }
            }
            5 => {
                // Drag a tab past DRAG_THRESHOLD_PX across the surface, then commit or cancel.
                if let Some(tab) = surface
                    .tabs()
                    .get(usize::from(a) % surface.tabs().len().max(1))
                {
                    let start_x = f64::from(tab.bounds.x + tab.bounds.width * 0.5);
                    let start_y = f64::from(tab.bounds.y + tab.bounds.height * 0.5);
                    let dest_x = (f64::from(b) / 255.0) * size.0;
                    let dest_y = (f64::from(c) / 255.0) * size.1;
                    if let (Ok(start), Ok(dest)) = (
                        LogicalPoint::new(start_x, start_y),
                        LogicalPoint::new(dest_x, dest_y),
                    ) {
                        let _ = input.pointer_down(
                            &mut dock,
                            &mut chrome,
                            &surface,
                            start,
                            PointerButton::Primary,
                            PointerClearance::Unobstructed,
                            &DefaultMetrics,
                        );
                        let _ = input.pointer_move(
                            &mut dock,
                            &mut chrome,
                            &surface,
                            dest,
                            DragModifiers::default(),
                            now,
                            &DefaultMetrics,
                        );
                        if a & 1 == 0 {
                            let _ = input.pointer_up(
                                &mut dock,
                                &mut chrome,
                                &surface,
                                dest,
                                PointerButton::Primary,
                                &DefaultMetrics,
                            );
                        } else {
                            let _ = input.cancel(&mut dock, &mut chrome);
                        }
                        assert!(
                            !input.has_active_gesture(&dock),
                            "dock tab drag must release after pointer_up/cancel"
                        );
                    }
                }
            }
            6 => {
                // Drive tab spring-load hover dwell and activate on trigger.
                if let Some(tab) = surface.tabs().iter().find(|t| !t.selected) {
                    let pt = [
                        tab.bounds.x + tab.bounds.width * 0.5,
                        tab.bounds.y + tab.bounds.height * 0.5,
                    ];
                    let dwell = Duration::from_millis(u64::from(b) * 2);
                    if let Some(item) = spring.update(&surface, true, Some(pt), dwell) {
                        let _ = activate_tab(&mut dock, item);
                    }
                } else {
                    let _ = spring.update(&surface, false, None, Duration::from_millis(50));
                }
            }
            7 => {
                // Save or restore named workspace preset (must cleanly cancel any active gesture first).
                let _ = input.cancel(&mut dock, &mut chrome);
                if a & 1 == 0 {
                    workspace.save_preset("alt", &dock);
                } else {
                    let target = if b & 1 == 0 { "default" } else { "alt" };
                    let _ = workspace.apply_preset(target, &mut dock);
                }
            }
            _ => {
                // Exercise pointer_down under occluded clearance (must route Blocked) & paint invariants.
                if let Ok(pt) = LogicalPoint::new(size.0 * 0.5, size.1 * 0.5) {
                    let (route, _) = input
                        .pointer_down(
                            &mut dock,
                            &mut chrome,
                            &surface,
                            pt,
                            PointerButton::Primary,
                            PointerClearance::Blocked,
                            &DefaultMetrics,
                        )
                        .unwrap();
                    assert_eq!(route, fret_dockspace::PointerRoute::Blocked);
                }
                let mut painter = InvariantPainter::default();
                paint_surface(&surface, &mut painter).unwrap();
            }
        }
    }

    // Final reset to default preset + full solve & paint invariant audit.
    let _ = input.cancel(&mut dock, &mut chrome);
    assert!(workspace.apply_preset("default", &mut dock).unwrap());
    let final_surface = solve(&dock, &mut chrome, (900.0, 600.0), LayoutDirection::Ltr);
    let mut painter = InvariantPainter::default();
    paint_surface(&final_surface, &mut painter).unwrap();
    assert!(painter.panes >= 1);
}
