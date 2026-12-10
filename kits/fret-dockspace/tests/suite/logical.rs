use std::{convert::Infallible, time::Duration};

use fret_core::{
    InputDeviceId, PointerButton, PointerId,
    layout::Direction,
    text::{TextLayoutCache, TextStyle},
};
use fret_dockspace::{
    DockChromeState, DockInputController, DockPainter, DockPointerButton, PanePlacement,
    PointerClearance, PointerRoute, SolvedOpenPopup, SolvedSurface, SurfaceHit, TabLabelMeasurer,
    TabSpringLoad, TabTextNodes,
    dockspace::{
        Axis, DefaultMetrics, DockLayout, DockNode, DockPolicy, DockRoot, DockSurface, Dockspace,
        DragModifiers, FloatingId, FloatingSpec, ItemId, LayoutDirection, LogicalPoint,
        LogicalRect, RootId, SolvedFloating, SolvedOverlay, SolvedTabs, SurfaceId, TabKey,
    },
    dockspace_chrome::{SolvedTabStrip, TabStripHit},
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

#[test]
fn activated_clipped_tab_is_revealed_with_new_geometry_and_manual_scroll_persists() {
    let mut dock = make_dock([]);
    let mut chrome = DockChromeState::new();
    let mut input = DockInputController::new();
    let mut titles = TabTextNodes::new();
    let mut text = TextLayoutCache::new();
    let target = ItemId::new(8);
    let key = TabKey::Item(target);

    let initial = solve(&dock, &mut chrome, &mut titles, &mut text, 500.0);
    let tabs_node = initial.layout().all_tabs().next().unwrap().node;
    let old_strip = initial.strip(tabs_node).unwrap();
    assert!(old_strip.hidden_tabs.contains(&key));
    assert!(initial.placement(MAIN).is_some());
    assert!(initial.placement(target).is_none());

    dock.set_item_visibility(target, true).unwrap();
    assert!(dock.activate_item(target).unwrap());
    let activated = solve(&dock, &mut chrome, &mut titles, &mut text, 320.0);
    let strip = activated.strip(tabs_node).unwrap();
    assert!(strip.scroll_offset > old_strip.max_scroll_offset);
    assert_eq!(strip.scroll_offset, strip.max_scroll_offset);
    let tab = strip.tabs.iter().find(|tab| tab.key == key).unwrap();
    assert!(tab.selected);
    assert_eq!(tab.visible_bounds, tab.full_bounds);
    let tab_center = center(tab.visible_bounds);
    assert_eq!(
        activated
            .tab_at([tab_center.x() as f32, tab_center.y() as f32])
            .unwrap()
            .key,
        key
    );
    assert!(activated.placement(target).is_some());

    let (route, scroll) = input
        .pointer_down(
            &mut dock,
            &mut chrome,
            &activated,
            center(strip.scroll_backward.unwrap()),
            PointerButton::Primary,
            CLEAR,
            &DefaultMetrics,
        )
        .unwrap();
    assert_eq!(route, PointerRoute::Blocked);
    assert!(scroll.repaint);
    let scrolled = solve(&dock, &mut chrome, &mut titles, &mut text, 320.0);
    let scrolled_strip = scrolled.strip(tabs_node).unwrap();
    assert!(scrolled_strip.scroll_offset < strip.scroll_offset);
    let tab = scrolled_strip.tabs.iter().find(|tab| tab.key == key);
    assert!(tab.is_none_or(|tab| tab.visible_bounds.width() < tab.full_bounds.width()));
    assert!(scrolled.placement(target).is_some());

    let redrawn = solve(&dock, &mut chrome, &mut titles, &mut text, 320.0);
    assert_eq!(redrawn.strip(tabs_node), Some(scrolled_strip));
    assert!(redrawn.placement(target).is_some());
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
fn clicking_background_floating_title_focuses_its_selected_tab_without_dragging() {
    let back_id = FloatingId::new(1);
    let front_id = FloatingId::new(2);
    let inactive_tab = ItemId::new(22);
    let bounds = LogicalRect::new(40.0, 60.0, 220.0, 160.0).unwrap();
    let mut dock = make_dock([
        FloatingSpec::new(
            back_id,
            DockRoot::new(
                RootId::new(2),
                DockNode::tabs([inactive_tab, FLOAT]).with_selected(1),
            ),
            bounds,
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
    let title = center(solved.layout().contained[0].title_bounds);

    let (route, down) = input
        .pointer_down(
            &mut dock,
            &mut chrome,
            &solved,
            title,
            PointerButton::Primary,
            CLEAR,
            &DefaultMetrics,
        )
        .unwrap();
    assert_eq!(route, PointerRoute::Dock);
    assert!(down.repaint && down.manipulating);
    assert!(input.has_active_gesture(&dock));
    assert!(!dock.has_active_gesture());
    let up = input
        .pointer_up(
            &mut dock,
            &mut chrome,
            &solved,
            title,
            PointerButton::Primary,
            &DefaultMetrics,
        )
        .unwrap();
    assert_eq!(down.focus_item, Some(FLOAT));
    assert_eq!(up.focus_item, None);
    assert!(!input.has_active_gesture(&dock));
    assert_eq!(dock.contained_floatings(SURFACE), [front_id, back_id]);
    assert_eq!(dock.floating_bounds(SURFACE, back_id), Some(bounds));
    let front = solve(&dock, &mut chrome, &mut titles, &mut text, 500.0);
    let (_, down) = input
        .pointer_down(
            &mut dock,
            &mut chrome,
            &front,
            title,
            PointerButton::Primary,
            CLEAR,
            &DefaultMetrics,
        )
        .unwrap();
    assert_eq!(down.focus_item, Some(FLOAT));
    assert!(down.repaint);
}

#[test]
fn only_the_splitter_press_is_admitted_to_the_host_continuation_set() {
    for scroll_first in [true, false] {
        for cancel_second in [true, false] {
            let split = DockNode::split(
                Axis::Horizontal,
                [
                    (DockNode::tabs((1..=8).map(ItemId::new)), 0.5),
                    (DockNode::pane(FLOAT), 0.5),
                ],
            )
            .unwrap();
            let layout = DockLayout::new([DockSurface::new(
                SURFACE,
                DockRoot::new(RootId::new(1), split),
            )])
            .unwrap();
            let mut dock = Dockspace::from_layout(layout, DockPolicy::default()).unwrap();
            let mut chrome = DockChromeState::new();
            let mut input = DockInputController::new();
            let mut titles = TabTextNodes::new();
            let mut text = TextLayoutCache::new();
            for id in 1..=8 {
                titles.set_title(ItemId::new(id), format!("Long Tab Title {id}"));
            }
            let frame = solve(&dock, &mut chrome, &mut titles, &mut text, 640.0);
            let splitter = frame.layout().all_splitters().next().unwrap();
            let start = center(splitter.hit_bounds);
            let resized = LogicalPoint::new(start.x() + 60.0, start.y()).unwrap();
            let released = LogicalPoint::new(start.x() + 96.0, start.y()).unwrap();
            let scroll = center(
                frame
                    .strips()
                    .values()
                    .find_map(|s| s.scroll_forward)
                    .unwrap(),
            );
            let down = |input: &mut DockInputController,
                        dock: &mut Dockspace,
                        chrome: &mut DockChromeState,
                        point| {
                input
                    .pointer_down(
                        dock,
                        chrome,
                        &frame,
                        point,
                        PointerButton::Primary,
                        CLEAR,
                        &DefaultMetrics,
                    )
                    .unwrap()
            };
            let move_to = |input: &mut DockInputController,
                           dock: &mut Dockspace,
                           chrome: &mut DockChromeState,
                           point| {
                input
                    .pointer_move(
                        dock,
                        chrome,
                        &frame,
                        point,
                        DragModifiers::default(),
                        Duration::ZERO,
                        &DefaultMetrics,
                    )
                    .unwrap()
            };

            let mut second = scroll_first.then(|| down(&mut input, &mut dock, &mut chrome, scroll));
            let (route, owner) = down(&mut input, &mut dock, &mut chrome, start);
            assert_eq!(route, PointerRoute::Dock);
            assert!(owner.manipulating);
            assert!(move_to(&mut input, &mut dock, &mut chrome, resized).repaint);
            let (route, other) = second
                .take()
                .unwrap_or_else(|| down(&mut input, &mut dock, &mut chrome, scroll));
            // The host records a continuation only for a primary down routed to Dock.
            if route == PointerRoute::Dock {
                move_to(&mut input, &mut dock, &mut chrome, scroll);
                if cancel_second {
                    input.cancel(&mut dock, &mut chrome);
                } else {
                    input
                        .pointer_up(
                            &mut dock,
                            &mut chrome,
                            &frame,
                            scroll,
                            PointerButton::Primary,
                            &DefaultMetrics,
                        )
                        .unwrap();
                }
            }
            assert!(dock.is_resizing(), "the competing press ended the resize");
            assert_eq!(route, PointerRoute::Blocked);
            assert_eq!(other.repaint, scroll_first);
            assert!(!other.manipulating);
            assert!(
                input
                    .pointer_up(
                        &mut dock,
                        &mut chrome,
                        &frame,
                        released,
                        PointerButton::Primary,
                        &DefaultMetrics
                    )
                    .unwrap()
                    .repaint
            );
            assert!(!input.has_active_gesture(&dock));
            assert!(
                !input
                    .pointer_up(
                        &mut dock,
                        &mut chrome,
                        &frame,
                        released,
                        PointerButton::Primary,
                        &DefaultMetrics
                    )
                    .unwrap()
                    .repaint
            );
            let settled = solve(&dock, &mut chrome, &mut titles, &mut text, 640.0);
            let settled_splitter = settled.layout().all_splitters().next().unwrap();
            assert!(
                (settled_splitter.draw_bounds.x() - splitter.draw_bounds.x() - 96.0).abs() < 0.01
            );
        }
    }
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

    let (route, outcome) = input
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
    assert_eq!(route, PointerRoute::Blocked);
    assert!(!outcome.manipulating);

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

    let solved = solve(&dock, &mut chrome, &mut titles, &mut text, 640.0);
    let mut click = |id| {
        let point = tab_center(&solved, id);
        let (route, press) = input
            .pointer_down(
                &mut dock,
                &mut chrome,
                &solved,
                point,
                PointerButton::Middle,
                CLEAR,
                &DefaultMetrics,
            )
            .unwrap();
        assert_eq!(route, PointerRoute::Dock);
        assert_eq!(press.close_outcome, None);
        assert!(!press.repaint);
        assert!(dock.item_location(id).is_some());
        input
            .pointer_up(
                &mut dock,
                &mut chrome,
                &solved,
                point,
                PointerButton::Middle,
                &DefaultMetrics,
            )
            .unwrap()
    };
    let outcome = click(ItemId::new(2));
    assert_eq!(outcome.close_outcome, Some(CloseOutcome::Vetoed));
    assert!(!outcome.repaint);
    let outcome = click(ItemId::new(1));
    assert!(matches!(
        outcome.close_outcome,
        Some(CloseOutcome::Closed { .. })
    ));
    assert!(outcome.repaint);
    assert!(dock.item_location(ItemId::new(1)).is_none());
    assert!(dock.item_location(ItemId::new(2)).is_some());
    let leftover: Vec<DockEffect> = dock.drain_effects();
    assert!(
        leftover.is_empty(),
        "middle-click tab close must drain DockEffect outbox, found {leftover:?}"
    );
}

fn tab_center(surface: &SolvedSurface, item: ItemId) -> LogicalPoint {
    let bounds = surface
        .tabs()
        .iter()
        .find(|tab| tab.item == Some(item))
        .unwrap()
        .bounds;
    LogicalPoint::new(
        f64::from(bounds.x + bounds.width * 0.5),
        f64::from(bounds.y + bounds.height * 0.5),
    )
    .unwrap()
}

#[test]
fn middle_press_cannot_close_after_a_different_release_leave_or_cancel() {
    let mut dock = make_dock([]);
    let mut chrome = DockChromeState::new();
    let mut input = DockInputController::new();
    let solved = solve(
        &dock,
        &mut chrome,
        &mut TabTextNodes::new(),
        &mut TextLayoutCache::new(),
        640.0,
    );
    let tab = tab_center(&solved, MAIN);
    let other = tab_center(&solved, ItemId::new(2));
    let outside = LogicalPoint::new(40.0, 120.0).unwrap();
    for (release, leave, cancel) in [
        (outside, false, false),
        (other, false, false),
        (tab, true, false),
        (tab, false, true),
    ] {
        let (route, pressed) = input
            .pointer_down(
                &mut dock,
                &mut chrome,
                &solved,
                tab,
                PointerButton::Middle,
                CLEAR,
                &DefaultMetrics,
            )
            .unwrap();
        assert_eq!(route, PointerRoute::Dock);
        assert_eq!(pressed.close_outcome, None);
        input
            .pointer_move(
                &mut dock,
                &mut chrome,
                &solved,
                release,
                DragModifiers::default(),
                Duration::ZERO,
                &DefaultMetrics,
            )
            .unwrap();
        if leave {
            input.pointer_leave(SURFACE);
        }
        if cancel {
            assert!(input.cancel(&mut dock, &mut chrome));
        }
        for point in [release, tab] {
            let outcome = input
                .pointer_up(
                    &mut dock,
                    &mut chrome,
                    &solved,
                    point,
                    PointerButton::Middle,
                    &DefaultMetrics,
                )
                .unwrap();
            assert_eq!(outcome.close_outcome, None);
        }
        assert!(dock.item_location(MAIN).is_some());
        assert!(dock.item_location(ItemId::new(2)).is_some());
    }
}

#[test]
fn middle_button_close_cannot_mix_pointer_ids_or_devices() {
    let mut dock = make_dock([]);
    let mut chrome = DockChromeState::new();
    let mut input = DockInputController::new();
    let solved = solve(
        &dock,
        &mut chrome,
        &mut TabTextNodes::new(),
        &mut TextLayoutCache::new(),
        640.0,
    );
    let tab = tab_center(&solved, MAIN);
    let chrome_point = center(
        solved
            .strips()
            .values()
            .find_map(|strip| strip.trailing_space.or(strip.overflow_menu))
            .unwrap(),
    );
    assert!(matches!(
        solved.hit_test(chrome_point),
        Some(SurfaceHit::TabStrip {
            hit: TabStripHit::EmptySpace | TabStripHit::OverflowMenu,
            ..
        })
    ));
    for (point, expected) in [
        (chrome_point, PointerRoute::Dock),
        (tab, PointerRoute::Blocked),
    ] {
        assert_eq!(
            input
                .pointer_down(
                    &mut dock,
                    &mut chrome,
                    &solved,
                    point,
                    PointerButton::Middle,
                    CLEAR,
                    &DefaultMetrics
                )
                .unwrap()
                .0,
            expected,
        );
    }
    let release = input
        .pointer_up(
            &mut dock,
            &mut chrome,
            &solved,
            tab,
            PointerButton::Middle,
            &DefaultMetrics,
        )
        .unwrap();
    assert_eq!(release.close_outcome, None);
    let edge = DockPointerButton {
        device: InputDeviceId(1),
        pointer: PointerId::Mouse,
        button: PointerButton::Middle,
    };
    let press = |input: &mut DockInputController,
                 dock: &mut Dockspace,
                 chrome: &mut DockChromeState,
                 edge| {
        input
            .pointer_down(dock, chrome, &solved, tab, edge, CLEAR, &DefaultMetrics)
            .unwrap()
            .0
    };
    assert_eq!(
        press(&mut input, &mut dock, &mut chrome, edge),
        PointerRoute::Dock
    );
    for other in [
        DockPointerButton {
            device: InputDeviceId(2),
            ..edge
        },
        DockPointerButton {
            pointer: PointerId::Touch(1),
            ..edge
        },
    ] {
        assert_eq!(
            press(&mut input, &mut dock, &mut chrome, other),
            PointerRoute::Blocked
        );
        input.pointer_leave_for(SURFACE, other.device, other.pointer);
        let release = input
            .pointer_up(&mut dock, &mut chrome, &solved, tab, other, &DefaultMetrics)
            .unwrap();
        assert_eq!(release.close_outcome, None);
        assert!(dock.item_location(MAIN).is_some());
    }
    let release = input
        .pointer_up(&mut dock, &mut chrome, &solved, tab, edge, &DefaultMetrics)
        .unwrap();
    assert!(release.close_outcome.is_some());
    assert!(dock.item_location(MAIN).is_none());
}

#[test]
fn tab_drag_uses_release_position_instead_of_the_last_motion_candidate() {
    let mut dock = make_dock([]);
    let mut chrome = DockChromeState::new();
    let mut input = DockInputController::new();
    let mut titles = TabTextNodes::new();
    let mut text = TextLayoutCache::new();
    let solved = solve(&dock, &mut chrome, &mut titles, &mut text, 640.0);
    let sibling = ItemId::new(2);
    let source = tab_center(&solved, MAIN);
    let target = solved
        .tabs()
        .iter()
        .find(|tab| tab.item == Some(sibling))
        .unwrap();
    let target = LogicalPoint::new(
        f64::from(target.bounds.x + target.bounds.width * 0.75),
        f64::from(target.bounds.y + target.bounds.height * 0.5),
    )
    .unwrap();
    input
        .pointer_down(
            &mut dock,
            &mut chrome,
            &solved,
            source,
            PointerButton::Primary,
            CLEAR,
            &DefaultMetrics,
        )
        .unwrap();
    input
        .pointer_move(
            &mut dock,
            &mut chrome,
            &solved,
            LogicalPoint::new(8.0, 140.0).unwrap(),
            DragModifiers::default(),
            Duration::from_millis(50),
            &DefaultMetrics,
        )
        .unwrap();
    assert!(dock.is_dragging());
    let result = input
        .pointer_up(
            &mut dock,
            &mut chrome,
            &solved,
            target,
            PointerButton::Primary,
            &DefaultMetrics,
        )
        .unwrap();
    assert!(result.repaint);
    let actual = solve(&dock, &mut chrome, &mut titles, &mut text, 640.0);
    let first = actual
        .tabs()
        .iter()
        .find(|tab| tab.item == Some(MAIN))
        .unwrap();
    let second = actual
        .tabs()
        .iter()
        .find(|tab| tab.item == Some(sibling))
        .unwrap();
    assert_eq!(first.tabs_node, second.tabs_node);
    assert!(first.bounds.x > second.bounds.x);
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
    let tab = initial
        .tabs()
        .iter()
        .find(|tab| tab.item.is_some() && !tab.selected)
        .unwrap();
    let point = [
        tab.bounds.x + tab.bounds.width * 0.5,
        tab.bounds.y + tab.bounds.height * 0.5,
    ];
    let dwell = Duration::from_millis(180);
    let mut spring = TabSpringLoad::new(dwell);
    assert_eq!(spring.update(&initial, true, Some(point), dwell / 2), None);
    assert_eq!(spring.update(&with_popup, true, Some(point), dwell), None);
    assert_eq!(spring.update(&initial, true, Some(point), dwell / 2), None);
    assert_eq!(
        spring.update(&initial, true, Some(point), dwell / 2),
        tab.item
    );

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
