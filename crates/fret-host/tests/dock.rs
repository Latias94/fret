#![cfg(not(target_arch = "wasm32"))]

use std::time::Duration;

use dockspace::{
    Axis, CloseDecision, CloseOutcome, ClosePolicy, CloseResolution, CloseScope, DockLayout,
    DockNode, DockPolicy, Dockspace, DragModifiers, DragSource, ItemId, LayoutDirection,
    LogicalPoint, LogicalRect, SurfaceId, TabKey,
};
use fret_core::PointerButton;
use fret_core::text::TextLayoutCache;
use fret_dockspace::{
    DockChromeState, DockInputController, PointerClearance, SolvedSurface, StaticMetrics,
    TabLabelMeasurer, TabTextNodes,
};

const PRIMARY: SurfaceId = SurfaceId::new(1);
const DOCUMENT: ItemId = ItemId::new(1);
const OTHER_TAB: ItemId = ItemId::new(2);
const UTILITY: ItemId = ItemId::new(3);

fn split_layout() -> DockLayout {
    DockLayout::single(
        DockNode::equal_split(
            Axis::Horizontal,
            [
                DockNode::tabs([DOCUMENT, OTHER_TAB]),
                DockNode::pane(UTILITY),
            ],
        )
        .unwrap(),
    )
}

fn dockspace_instance() -> Dockspace {
    let policy = DockPolicy {
        allow_contained_floating: true,
        allow_multiview: false,
        close: ClosePolicy::Confirm,
        ..DockPolicy::default()
    };
    Dockspace::from_layout(split_layout(), policy).unwrap()
}

fn solve(dock: &Dockspace, chrome: &mut DockChromeState, tab_width: f64) -> SolvedSurface {
    let bounds = LogicalRect::new(0.0, 0.0, 900.0, 600.0).unwrap();
    let metrics = StaticMetrics::default();
    chrome.strip_config.min_tab_width = tab_width;
    chrome.strip_config.max_tab_width = tab_width;
    let mut text = TextLayoutCache::new();
    let mut titles = TabTextNodes::new();
    let text_style = fret_core::text::TextStyle::default();
    let style = text_style.resolve(fret_core::layout::Direction::Ltr, None, 16.0);
    let mut measurer = TabLabelMeasurer::new(&mut text, &mut titles, style, 1.0);
    chrome
        .solve(
            dock,
            PRIMARY,
            bounds,
            LayoutDirection::Ltr,
            &metrics,
            &mut measurer,
        )
        .unwrap()
}

fn tab_bounds(surface: &SolvedSurface, item: ItemId) -> LogicalRect {
    let tab = surface
        .tabs()
        .iter()
        .find(|tab| tab.item == Some(item))
        .unwrap();
    LogicalRect::new(
        f64::from(tab.bounds.x),
        f64::from(tab.bounds.y),
        f64::from(tab.bounds.width),
        f64::from(tab.bounds.height),
    )
    .unwrap()
}

fn tab_point(surface: &SolvedSurface, item: ItemId) -> LogicalPoint {
    let bounds = tab_bounds(surface, item);
    LogicalPoint::new(bounds.x() + 8.0, bounds.y() + bounds.height() * 0.5).unwrap()
}

fn click(
    dock: &mut Dockspace,
    chrome: &mut DockChromeState,
    input: &mut DockInputController,
    surface: &SolvedSurface,
    point: LogicalPoint,
) {
    let metrics = StaticMetrics::default();
    input
        .pointer_down(
            dock,
            chrome,
            surface,
            point,
            PointerButton::Primary,
            PointerClearance::Unobstructed,
            &metrics,
        )
        .unwrap();
    input
        .pointer_up(
            dock,
            chrome,
            surface,
            point,
            PointerButton::Primary,
            &metrics,
        )
        .unwrap();
}

fn visible_items(surface: &SolvedSurface) -> Vec<ItemId> {
    surface.panes().iter().map(|pane| pane.item).collect()
}

#[test]
fn selected_tab_and_utility_pane_are_visible_then_float_stays_in_the_same_surface() {
    let mut dock = dockspace_instance();
    let mut chrome = DockChromeState::new();
    let initial = solve(&dock, &mut chrome, 80.0);
    assert_eq!(visible_items(&initial), [DOCUMENT, UTILITY]);

    let loc = dock.item_location(OTHER_TAB).unwrap();
    dock.float_source(
        DragSource::Tab {
            tabs: loc.node,
            key: TabKey::Item(OTHER_TAB),
        },
        PRIMARY,
        LogicalRect::new(100.0, 80.0, 320.0, 220.0).unwrap(),
        None,
    )
    .unwrap();

    let floating = solve(&dock, &mut chrome, 80.0);
    assert_eq!(floating.surface(), PRIMARY);
    assert_eq!(floating.layout().contained.len(), 1);
    assert_eq!(visible_items(&floating), [DOCUMENT, UTILITY, OTHER_TAB]);
}

#[test]
fn uncommitted_candidate_solve_leaves_presented_tab_hit_geometry_unchanged() {
    let mut dock = dockspace_instance();
    let mut chrome = DockChromeState::new();
    let mut input = DockInputController::new();
    let initial = solve(&dock, &mut chrome, 75.0);

    // Solve a wider candidate frame without replacing the presented hit-test surface.
    let mut candidate_chrome = DockChromeState::new();
    let candidate = solve(&dock, &mut candidate_chrome, 165.0);
    let committed_point = tab_point(&initial, OTHER_TAB);
    let candidate_bounds = tab_bounds(&candidate, OTHER_TAB);
    let candidate_point = LogicalPoint::new(
        candidate_bounds.x() + candidate_bounds.width() - 32.0,
        candidate_bounds.y() + candidate_bounds.height() * 0.5,
    )
    .unwrap();
    assert!(!tab_bounds(&initial, OTHER_TAB).contains(candidate_point));

    click(
        &mut dock,
        &mut chrome,
        &mut input,
        &initial,
        candidate_point,
    );
    assert!(dock.item_location(DOCUMENT).unwrap().active);
    click(
        &mut dock,
        &mut chrome,
        &mut input,
        &initial,
        committed_point,
    );
    assert!(dock.item_location(OTHER_TAB).unwrap().active);
}

#[test]
fn explicit_cancellation_releases_tab_drag_and_late_release_does_not_select_the_tab() {
    let mut dock = dockspace_instance();
    let mut chrome = DockChromeState::new();
    let mut input = DockInputController::new();
    let metrics = StaticMetrics::default();
    let initial = solve(&dock, &mut chrome, 80.0);
    let point = tab_point(&initial, DOCUMENT);
    let outside = LogicalPoint::new(500.0, 200.0).unwrap();

    input
        .pointer_down(
            &mut dock,
            &mut chrome,
            &initial,
            point,
            PointerButton::Primary,
            PointerClearance::Unobstructed,
            &metrics,
        )
        .unwrap();
    input
        .pointer_move(
            &mut dock,
            &mut chrome,
            &initial,
            outside,
            DragModifiers::default(),
            Duration::from_millis(16),
            &metrics,
        )
        .unwrap();
    assert!(input.has_active_gesture(&dock));
    let dragging = solve(&dock, &mut chrome, 80.0);
    let overlay = dragging.layout().overlay.as_ref().unwrap();
    assert!(overlay.drop_preview.is_some() || overlay.floating_preview.is_some());

    assert!(input.cancel(&mut dock, &mut chrome));
    assert!(!input.has_active_gesture(&dock));
    input
        .pointer_up(
            &mut dock,
            &mut chrome,
            &initial,
            tab_point(&initial, OTHER_TAB),
            PointerButton::Primary,
            &metrics,
        )
        .unwrap();
    let settled = solve(&dock, &mut chrome, 80.0);
    assert!(settled.layout().overlay.is_none());
    assert!(settled.layout().contained.is_empty());
    assert_eq!(visible_items(&settled), [DOCUMENT, UTILITY]);

    click(
        &mut dock,
        &mut chrome,
        &mut input,
        &settled,
        tab_point(&settled, OTHER_TAB),
    );
    assert!(dock.item_location(OTHER_TAB).unwrap().active);
}

#[test]
fn close_plan_veto_preserves_the_visible_item_and_a_fresh_approval_closes_it() {
    let mut dock = dockspace_instance();
    let mut chrome = DockChromeState::new();
    for (decision, expected) in [
        (CloseDecision::Veto, &[DOCUMENT, UTILITY][..]),
        (CloseDecision::Approve, &[OTHER_TAB, UTILITY][..]),
    ] {
        let CloseOutcome::Pending(plan) = dock.request_close(CloseScope::Item(DOCUMENT)).unwrap()
        else {
            panic!("expected pending close plan under Confirm policy");
        };
        let [item] = plan.pending_items.as_slice() else {
            panic!("expected a single close decision")
        };
        assert_eq!(item.item, DOCUMENT);
        let resolution = dock.resolve_close(item.token, decision);
        match decision {
            CloseDecision::Veto => assert!(matches!(resolution, CloseResolution::Cancelled { .. })),
            CloseDecision::Approve => {
                assert!(matches!(resolution, CloseResolution::Completed { .. }))
            }
        }
        assert!(!dock.has_pending_closes());
        let settled = solve(&dock, &mut chrome, 80.0);
        assert_eq!(visible_items(&settled), expected);
    }
}

#[test]
fn middle_click_closes_tab_and_pointer_leave_cancels_pending_middle_press() {
    let policy = DockPolicy {
        allow_contained_floating: true,
        allow_multiview: false,
        close: ClosePolicy::Immediate,
        ..DockPolicy::default()
    };
    let mut dock = Dockspace::from_layout(split_layout(), policy).unwrap();
    let mut chrome = DockChromeState::new();
    let mut input = DockInputController::new();
    let metrics = StaticMetrics::default();
    let initial = solve(&dock, &mut chrome, 80.0);
    let point = tab_point(&initial, OTHER_TAB);

    // Middle press followed by pointer_leave must cancel pending close without removing the tab.
    input
        .pointer_down(
            &mut dock,
            &mut chrome,
            &initial,
            point,
            PointerButton::Middle,
            PointerClearance::Unobstructed,
            &metrics,
        )
        .unwrap();
    input.pointer_leave(PRIMARY);
    input
        .pointer_up(
            &mut dock,
            &mut chrome,
            &initial,
            point,
            PointerButton::Middle,
            &metrics,
        )
        .unwrap();
    assert!(dock.item_location(OTHER_TAB).is_some());

    // A completed middle-click down + up on the same tab closes it immediately.
    input
        .pointer_down(
            &mut dock,
            &mut chrome,
            &initial,
            point,
            PointerButton::Middle,
            PointerClearance::Unobstructed,
            &metrics,
        )
        .unwrap();
    let out = input
        .pointer_up(
            &mut dock,
            &mut chrome,
            &initial,
            point,
            PointerButton::Middle,
            &metrics,
        )
        .unwrap();
    assert!(out.repaint);
    assert!(dock.item_location(OTHER_TAB).is_none());
}
