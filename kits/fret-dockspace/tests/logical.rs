use std::{convert::Infallible, time::Duration};

use fret_core::{
    PointerButton,
    layout::Direction,
    text::{TextLayoutCache, TextStyle},
};
use fret_dockspace::{
    DockChromeState, DockInputController, DockPainter, PanePlacement, PointerClearance,
    PointerRoute, SolvedOpenPopup, SolvedSurface, TabLabelMeasurer, TabTextNodes,
    dockspace::{
        DefaultMetrics, DockLayout, DockNode, DockPolicy, DockRoot, DockSurface, Dockspace,
        DragModifiers, FloatingId, FloatingSpec, ItemId, LayoutDirection, LogicalPoint,
        LogicalRect, RootId, SolvedFloating, SolvedOverlay, SolvedTabs, SurfaceId,
    },
    dockspace_chrome::SolvedTabStrip,
    paint_surface,
};

const SURFACE: SurfaceId = SurfaceId::new(1);
const MAIN: ItemId = ItemId::new(1);
const FLOAT: ItemId = ItemId::new(20);
const FRONT: ItemId = ItemId::new(21);
const CLEAR: PointerClearance = PointerClearance::Unobstructed;

fn make_dock(contained: impl IntoIterator<Item = FloatingSpec>) -> Dockspace {
    let mut surface = DockSurface::new(
        SURFACE,
        DockRoot::new(RootId::new(1), DockNode::tabs((1..=8).map(ItemId::new))),
    );
    for frame in contained {
        surface = surface.with_floating(frame);
    }
    Dockspace::from_layout(DockLayout::new([surface]).unwrap(), DockPolicy::default()).unwrap()
}

fn solve(
    dock: &Dockspace,
    chrome: &mut DockChromeState,
    titles: &mut TabTextNodes,
    text: &mut TextLayoutCache,
    width: f64,
) -> SolvedSurface {
    let authored = TextStyle::default();
    let style = authored.resolve(Direction::Ltr, None, 13.0);
    let mut measurer = TabLabelMeasurer::new(text, titles, style, 1.0);
    chrome
        .solve(
            dock,
            SURFACE,
            LogicalRect::new(0.0, 0.0, width, 300.0).unwrap(),
            LayoutDirection::Ltr,
            &DefaultMetrics,
            &mut measurer,
        )
        .unwrap()
}

fn center(rect: LogicalRect) -> LogicalPoint {
    LogicalPoint::new(
        rect.x() + rect.width() * 0.5,
        rect.y() + rect.height() * 0.5,
    )
    .unwrap()
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PaintOp {
    Tabs,
    Pane(ItemId),
    Floating(FloatingId),
    Overlay,
    Popup,
}

#[derive(Debug, Default)]
struct Recorder(Vec<PaintOp>);

impl DockPainter for Recorder {
    type Error = Infallible;

    fn paint_floating_frame(
        &mut self,
        _: SurfaceId,
        floating: &SolvedFloating,
    ) -> Result<(), Self::Error> {
        self.0.push(PaintOp::Floating(floating.id));
        Ok(())
    }

    fn paint_tabs_chrome(
        &mut self,
        _: SurfaceId,
        _: &SolvedTabs,
        _: Option<&SolvedTabStrip>,
    ) -> Result<(), Self::Error> {
        self.0.push(PaintOp::Tabs);
        Ok(())
    }

    fn paint_pane(&mut self, placement: PanePlacement) -> Result<(), Self::Error> {
        self.0.push(PaintOp::Pane(placement.item));
        Ok(())
    }

    fn paint_overlay(&mut self, _: SurfaceId, _: &SolvedOverlay) -> Result<(), Self::Error> {
        self.0.push(PaintOp::Overlay);
        Ok(())
    }

    fn paint_popup(&mut self, _: SurfaceId, _: &SolvedOpenPopup) -> Result<(), Self::Error> {
        self.0.push(PaintOp::Popup);
        Ok(())
    }
}

#[test]
fn contained_panes_and_overflow_popup_paint_in_back_to_front_order_and_occlude_hits() {
    let fl_id = FloatingId::new(1);
    let mut dock = make_dock([FloatingSpec::new(
        fl_id,
        DockRoot::new(RootId::new(2), DockNode::pane(FLOAT)),
        LogicalRect::new(70.0, 65.0, 200.0, 160.0).unwrap(),
    )]);
    let mut chrome = DockChromeState::new();
    let mut input = DockInputController::new();
    let mut titles = TabTextNodes::new();
    let mut text = TextLayoutCache::new();
    for id in 1..=8 {
        titles.set_title(ItemId::new(id), format!("Long Tab Title {id}"));
    }

    let initial = solve(&dock, &mut chrome, &mut titles, &mut text, 320.0);
    let menu_btn = initial
        .strips()
        .values()
        .find_map(|s| s.overflow_menu)
        .expect("narrow tab bar should expose overflow menu button");
    let (route, outcome) = input
        .pointer_down(
            &mut dock,
            &mut chrome,
            &initial,
            center(menu_btn),
            PointerButton::Primary,
            CLEAR,
            &DefaultMetrics,
        )
        .unwrap();
    assert_eq!(route, PointerRoute::Dock);
    assert!(outcome.repaint);

    let with_popup = solve(&dock, &mut chrome, &mut titles, &mut text, 320.0);
    assert!(with_popup.popup().is_some());

    // Paint order: main tabs -> main pane -> floating frame -> floating pane -> popup last.
    let mut recorder = Recorder::default();
    paint_surface(&with_popup, &mut recorder).unwrap();
    assert_eq!(
        recorder.0,
        vec![
            PaintOp::Tabs,
            PaintOp::Pane(MAIN),
            PaintOp::Floating(fl_id),
            PaintOp::Pane(FLOAT),
            PaintOp::Popup,
        ]
    );

    // While popup is open, clicking backdrop blocks pane hits and dismisses popup.
    let float_pane = with_popup.placement(FLOAT).unwrap();
    let outside_popup = LogicalPoint::new(
        f64::from(float_pane.layout_bounds.x + 12.0),
        f64::from(float_pane.layout_bounds.y + float_pane.layout_bounds.height - 12.0),
    )
    .unwrap();
    assert!(with_popup.pane_hit(outside_popup).is_none());
    let (route, outcome) = input
        .pointer_down(
            &mut dock,
            &mut chrome,
            &with_popup,
            outside_popup,
            PointerButton::Primary,
            CLEAR,
            &DefaultMetrics,
        )
        .unwrap();
    assert_eq!(route, PointerRoute::Blocked);
    assert!(outcome.repaint);
    assert!(!chrome.has_open_popup());
}

#[test]
fn clicking_background_contained_pane_raises_its_frame_while_delivering_the_press() {
    let back_id = FloatingId::new(1);
    let front_id = FloatingId::new(2);
    let mut dock = make_dock([
        FloatingSpec::new(
            back_id,
            DockRoot::new(RootId::new(2), DockNode::pane(FLOAT)),
            LogicalRect::new(40.0, 60.0, 220.0, 160.0).unwrap(),
        ),
        FloatingSpec::new(
            front_id,
            DockRoot::new(RootId::new(3), DockNode::pane(FRONT)),
            LogicalRect::new(150.0, 90.0, 200.0, 150.0).unwrap(),
        ),
    ]);
    let mut chrome = DockChromeState::new();
    let mut input = DockInputController::new();
    let mut titles = TabTextNodes::new();
    let mut text = TextLayoutCache::new();

    let solved = solve(&dock, &mut chrome, &mut titles, &mut text, 500.0);
    assert_eq!(solved.background_floating_for(FLOAT), Some(back_id));
    assert_eq!(solved.background_floating_for(FRONT), None);

    let exposed_back = LogicalPoint::new(60.0, 120.0).unwrap();
    let (route, outcome) = input
        .pointer_down(
            &mut dock,
            &mut chrome,
            &solved,
            exposed_back,
            PointerButton::Primary,
            CLEAR,
            &DefaultMetrics,
        )
        .unwrap();
    assert!(matches!(
        route,
        PointerRoute::Pane {
            item,
            raise_floating: Some(fid),
            ..
        } if item == FLOAT && fid == back_id
    ));
    assert!(outcome.repaint);

    let after = solve(&dock, &mut chrome, &mut titles, &mut text, 500.0);
    assert_eq!(after.background_floating_for(FLOAT), None);
    assert_eq!(after.background_floating_for(FRONT), Some(front_id));
}

#[test]
fn tab_drag_shows_overlay_and_cancel_restores_layout() {
    let mut dock = make_dock([]);
    let mut chrome = DockChromeState::new();
    let mut input = DockInputController::new();
    let mut titles = TabTextNodes::new();
    let mut text = TextLayoutCache::new();
    let initial = solve(&dock, &mut chrome, &mut titles, &mut text, 640.0);
    let tab = initial
        .tabs()
        .iter()
        .find(|t| t.item == Some(MAIN))
        .copied()
        .unwrap();
    let start = LogicalPoint::new(
        f64::from(tab.bounds.x + 12.0),
        f64::from(tab.bounds.y + tab.bounds.height * 0.5),
    )
    .unwrap();
    let (route, _) = input
        .pointer_down(
            &mut dock,
            &mut chrome,
            &initial,
            start,
            PointerButton::Primary,
            CLEAR,
            &DefaultMetrics,
        )
        .unwrap();
    assert_eq!(route, PointerRoute::Dock);

    let moved = LogicalPoint::new(320.0, 180.0).unwrap();
    let move_out = input
        .pointer_move(
            &mut dock,
            &mut chrome,
            &initial,
            moved,
            DragModifiers::default(),
            Duration::from_millis(50),
            &DefaultMetrics,
        )
        .unwrap();
    assert!(move_out.repaint);
    assert!(dock.is_dragging());

    let dragging = solve(&dock, &mut chrome, &mut titles, &mut text, 640.0);
    assert!(dragging.layout().overlay.is_some());

    assert!(input.cancel(&mut dock, &mut chrome));
    assert!(!dock.is_dragging());
    let settled = solve(&dock, &mut chrome, &mut titles, &mut text, 640.0);
    assert!(settled.layout().overlay.is_none());
    assert!(settled.layout().contained.is_empty());
}

#[test]
fn middle_click_closes_tab_respecting_close_policy_and_draining_effects() {
    use fret_dockspace::dockspace::{CloseOutcome, ClosePolicy, DockEffect, ItemPolicyRule};

    let mut policy = DockPolicy::default();
    policy.item_rules.insert(
        ItemId::new(2),
        ItemPolicyRule {
            close: Some(ClosePolicy::Disabled),
            ..Default::default()
        },
    );
    let surface = DockSurface::new(
        SURFACE,
        DockRoot::new(
            RootId::new(1),
            DockNode::tabs([ItemId::new(1), ItemId::new(2), ItemId::new(3)]),
        ),
    );
    let mut dock = Dockspace::from_layout(DockLayout::new([surface]).unwrap(), policy).unwrap();
    let mut chrome = DockChromeState::new();
    let mut input = DockInputController::new();
    let mut titles = TabTextNodes::new();
    let mut text = TextLayoutCache::new();

    // Middle-click a tab with ClosePolicy::Disabled -> Vetoed, tab stays open.
    let solved = solve(&dock, &mut chrome, &mut titles, &mut text, 640.0);
    let disabled_tab = solved
        .tabs()
        .iter()
        .find(|t| t.item == Some(ItemId::new(2)))
        .copied()
        .unwrap();
    let (route, outcome) = input
        .pointer_down(
            &mut dock,
            &mut chrome,
            &solved,
            LogicalPoint::new(
                f64::from(disabled_tab.bounds.x + disabled_tab.bounds.width * 0.5),
                f64::from(disabled_tab.bounds.y + disabled_tab.bounds.height * 0.5),
            )
            .unwrap(),
            PointerButton::Middle,
            CLEAR,
            &DefaultMetrics,
        )
        .unwrap();
    assert_eq!(route, PointerRoute::Dock);
    assert_eq!(outcome.close_outcome, Some(CloseOutcome::Vetoed));
    assert!(!outcome.repaint);
    assert!(dock.item_location(ItemId::new(2)).is_some());

    // Middle-click a closable active tab -> closes immediately and drains FocusItem/effects outbox.
    let closable_tab = solved
        .tabs()
        .iter()
        .find(|t| t.item == Some(ItemId::new(1)))
        .copied()
        .unwrap();
    let (route, outcome) = input
        .pointer_down(
            &mut dock,
            &mut chrome,
            &solved,
            LogicalPoint::new(
                f64::from(closable_tab.bounds.x + closable_tab.bounds.width * 0.5),
                f64::from(closable_tab.bounds.y + closable_tab.bounds.height * 0.5),
            )
            .unwrap(),
            PointerButton::Middle,
            CLEAR,
            &DefaultMetrics,
        )
        .unwrap();
    assert_eq!(route, PointerRoute::Dock);
    assert!(matches!(
        outcome.close_outcome,
        Some(CloseOutcome::Closed { .. })
    ));
    assert!(outcome.repaint);
    assert!(dock.item_location(ItemId::new(1)).is_none());
    let leftover: Vec<DockEffect> = dock.drain_effects();
    assert!(
        leftover.is_empty(),
        "middle-click tab close must drain DockEffect outbox, found {leftover:?}"
    );
}

#[test]
fn secondary_click_on_popup_backdrop_dismisses_overflow_popup() {
    let mut dock = make_dock([]);
    let mut chrome = DockChromeState::new();
    let mut input = DockInputController::new();
    let mut titles = TabTextNodes::new();
    let mut text = TextLayoutCache::new();
    for id in 1..=8 {
        titles.set_title(ItemId::new(id), format!("Long Tab Title {id}"));
    }

    let initial = solve(&dock, &mut chrome, &mut titles, &mut text, 320.0);
    let menu_btn = initial
        .strips()
        .values()
        .find_map(|s| s.overflow_menu)
        .unwrap();
    let _ = input
        .pointer_down(
            &mut dock,
            &mut chrome,
            &initial,
            center(menu_btn),
            PointerButton::Primary,
            CLEAR,
            &DefaultMetrics,
        )
        .unwrap();
    let with_popup = solve(&dock, &mut chrome, &mut titles, &mut text, 320.0);
    assert!(with_popup.popup().is_some());

    let outside = LogicalPoint::new(20.0, 260.0).unwrap();
    let (route, outcome) = input
        .pointer_down(
            &mut dock,
            &mut chrome,
            &with_popup,
            outside,
            PointerButton::Secondary,
            CLEAR,
            &DefaultMetrics,
        )
        .unwrap();
    assert_eq!(route, PointerRoute::Blocked);
    assert!(outcome.repaint);
    assert!(!chrome.has_open_popup());
}

#[test]
fn removed_floating_drag_failure_clears_active_button() {
    use fret_dockspace::dockspace::CloseScope;

    let fl_id = FloatingId::new(1);
    let surface = DockSurface::new(SURFACE, DockRoot::new(RootId::new(1), DockNode::pane(MAIN)))
        .with_floating(FloatingSpec::new(
            fl_id,
            DockRoot::new(RootId::new(2), DockNode::pane(FLOAT)),
            LogicalRect::new(40.0, 50.0, 200.0, 140.0).unwrap(),
        ));
    let mut dock =
        Dockspace::from_layout(DockLayout::new([surface]).unwrap(), DockPolicy::default()).unwrap();
    let mut chrome = DockChromeState::new();
    let mut input = DockInputController::new();
    let mut titles = TabTextNodes::new();
    let mut text = TextLayoutCache::new();

    let solved = solve(&dock, &mut chrome, &mut titles, &mut text, 500.0);
    let title_center = center(solved.layout().contained[0].title_bounds);
    let (route, _) = input
        .pointer_down(
            &mut dock,
            &mut chrome,
            &solved,
            title_center,
            PointerButton::Primary,
            CLEAR,
            &DefaultMetrics,
        )
        .unwrap();
    assert_eq!(route, PointerRoute::Dock);
    assert!(input.has_active_gesture(&dock));

    // Close the floating pane before drag threshold is crossed so both begin_drag and
    // begin_floating_move fail; active_button must be cleared cleanly.
    let _ = dock.request_close(CloseScope::Item(FLOAT)).unwrap();
    let moved = LogicalPoint::new(title_center.x() + 20.0, title_center.y() + 20.0).unwrap();
    let _ = input
        .pointer_move(
            &mut dock,
            &mut chrome,
            &solved,
            moved,
            DragModifiers::default(),
            Duration::from_millis(50),
            &DefaultMetrics,
        )
        .unwrap();
    assert!(!input.has_active_gesture(&dock));
    let up = input
        .pointer_up(
            &mut dock,
            &mut chrome,
            &solved,
            moved,
            PointerButton::Primary,
            &DefaultMetrics,
        )
        .unwrap();
    assert!(!up.repaint);
}
