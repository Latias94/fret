#![cfg(not(target_arch = "wasm32"))]

use dockspace::close::CloseDecision;
use dockspace::geometry::{LogicalPoint, LogicalRect};
use dockspace::host::{
    DEFAULT_MOUSE_POINTER, LogicalHost, LogicalPaintOutcome, LogicalPointerEvent,
    LogicalPresentationToken, PointerClearance, SurfaceDisplayList, SurfaceMetrics,
};
use dockspace::model::{DockspaceAxis, DockspaceLayout, DockspaceNode, ItemId, SurfaceId};
use dockspace::policy::DockPolicy;
use dockspace::runtime::paint::{SurfacePaintDisposition, SurfacePresentationResult};
use dockspace::runtime::pointer::{PointerButton, PointerCancelReason};

const PRIMARY: SurfaceId = SurfaceId::new(1);
const DOCUMENT: ItemId = ItemId::new(1);
const OTHER_TAB: ItemId = ItemId::new(2);
const UTILITY: ItemId = ItemId::new(3);

fn split_layout() -> DockspaceLayout {
    DockspaceLayout::single(
        DockspaceNode::equal_split(
            DockspaceAxis::Horizontal,
            [
                DockspaceNode::tabs([DOCUMENT, OTHER_TAB]),
                DockspaceNode::pane(UTILITY),
            ],
        )
        .unwrap(),
    )
    .unwrap()
}

fn host() -> LogicalHost {
    let mut policy = DockPolicy::default();
    policy.set_allow_contained_floating(true);
    LogicalHost::from_layout(split_layout(), policy).unwrap()
}

fn paint(host: &mut LogicalHost, tab_width: f64) -> (SurfaceDisplayList, LogicalPresentationToken) {
    let metrics = SurfaceMetrics::new(LogicalRect::new(0.0, 0.0, 900.0, 600.0).unwrap());
    match host
        .paint_display_list_with(PRIMARY, metrics.with_tab_width(|_| tab_width))
        .unwrap()
    {
        LogicalPaintOutcome::Ready {
            payload,
            presentation,
            ..
        } => (payload, presentation),
        LogicalPaintOutcome::Deferred { .. } => panic!("logical dock frame unexpectedly deferred"),
    }
}

fn tab_bounds(list: &SurfaceDisplayList, item: ItemId) -> LogicalRect {
    list.tabs()
        .find(|tab| tab.item == Some(item))
        .unwrap()
        .visible_bounds
}

fn tab_point(list: &SurfaceDisplayList, item: ItemId) -> LogicalPoint {
    let bounds = tab_bounds(list, item);
    LogicalPoint::new(bounds.x() + 8.0, bounds.y() + bounds.height() * 0.5).unwrap()
}

fn click(host: &mut LogicalHost, point: LogicalPoint) {
    host.submit_pointer_batch([
        LogicalPointerEvent::pressed(
            PRIMARY,
            point,
            PointerButton::Primary,
            PointerClearance::Unobstructed,
        ),
        LogicalPointerEvent::released(
            PRIMARY,
            point,
            PointerButton::Primary,
            PointerClearance::Unobstructed,
        ),
    ])
    .unwrap();
}

fn visible_items(list: &SurfaceDisplayList) -> Vec<ItemId> {
    list.panes()
        .filter(|pane| pane.paint == SurfacePaintDisposition::Visible)
        .map(|pane| pane.item)
        .collect()
}

#[test]
fn selected_tab_and_utility_pane_are_visible_then_float_stays_in_the_same_surface() {
    let mut host = host();
    let (initial, token) = paint(&mut host, 80.0);
    assert_eq!(visible_items(&initial), [DOCUMENT, UTILITY]);
    host.finish_presentation(token, SurfacePresentationResult::Presented)
        .unwrap();

    let mut frame = host.session_mut().begin_host_frame().unwrap();
    frame.float_item_current(OTHER_TAB, PRIMARY).unwrap();
    frame.commit().unwrap();

    let (floating, token) = paint(&mut host, 80.0);
    assert_eq!(floating.surface(), PRIMARY);
    assert_eq!(floating.contained_frames().count(), 1);
    assert_eq!(visible_items(&floating), [DOCUMENT, UTILITY, OTHER_TAB]);
    host.finish_presentation(token, SurfacePresentationResult::Presented)
        .unwrap();
}

#[test]
fn dropping_a_candidate_keeps_the_last_presented_tab_hit_geometry() {
    let mut host = host();
    let (initial, token) = paint(&mut host, 75.0);
    host.finish_presentation(token, SurfacePresentationResult::Presented)
        .unwrap();

    let (candidate, token) = paint(&mut host, 165.0);
    let committed_point = tab_point(&initial, OTHER_TAB);
    let candidate_bounds = tab_bounds(&candidate, OTHER_TAB);
    let candidate_point = LogicalPoint::new(
        candidate_bounds.x() + candidate_bounds.width() - 32.0,
        candidate_bounds.y() + candidate_bounds.height() * 0.5,
    )
    .unwrap();
    assert!(!tab_bounds(&initial, OTHER_TAB).contains(candidate_point));
    host.finish_presentation(token, SurfacePresentationResult::Dropped)
        .unwrap();

    click(&mut host, candidate_point);
    assert!(host.view().item(DOCUMENT).unwrap().is_active());
    click(&mut host, committed_point);
    assert!(host.view().item(OTHER_TAB).unwrap().is_active());
}

#[test]
fn explicit_cancellation_releases_tab_drag_and_late_release_does_not_select_the_tab() {
    let mut host = host();
    let (initial, token) = paint(&mut host, 80.0);
    host.finish_presentation(token, SurfacePresentationResult::Presented)
        .unwrap();
    let point = tab_point(&initial, DOCUMENT);
    let outside = LogicalPoint::new(500.0, 200.0).unwrap();
    let press = LogicalPointerEvent::pressed(
        PRIMARY,
        point,
        PointerButton::Primary,
        PointerClearance::Unobstructed,
    );
    let movement = LogicalPointerEvent::moved(PRIMARY, outside, PointerClearance::Unobstructed);
    host.submit_pointer_batch([press, movement]).unwrap();
    assert!(host.has_active_manipulation(DEFAULT_MOUSE_POINTER));
    let (dragging, token) = paint(&mut host, 80.0);
    assert!(dragging.drag_preview().is_some());
    host.finish_presentation(token, SurfacePresentationResult::Presented)
        .unwrap();

    host.cancel_pointer(
        DEFAULT_MOUSE_POINTER,
        PRIMARY,
        PointerCancelReason::ExplicitCancellation,
    )
    .unwrap();
    assert!(!host.has_active_manipulation(DEFAULT_MOUSE_POINTER));
    host.submit_pointer(LogicalPointerEvent::released(
        PRIMARY,
        tab_point(&initial, OTHER_TAB),
        PointerButton::Primary,
        PointerClearance::Unobstructed,
    ))
    .unwrap();
    let (settled, token) = paint(&mut host, 80.0);
    assert!(settled.drag_preview().is_none());
    assert_eq!(settled.contained_frames().count(), 0);
    assert_eq!(visible_items(&settled), [DOCUMENT, UTILITY]);
    host.finish_presentation(token, SurfacePresentationResult::Presented)
        .unwrap();
    click(&mut host, tab_point(&settled, OTHER_TAB));
    assert!(host.view().item(OTHER_TAB).unwrap().is_active());
}

#[test]
fn close_plan_veto_preserves_the_visible_item_and_a_fresh_approval_closes_it() {
    let mut host = host();
    for (decision, expected) in [
        (CloseDecision::Veto, &[DOCUMENT, UTILITY][..]),
        (CloseDecision::Allow, &[OTHER_TAB, UTILITY][..]),
    ] {
        let session = host.session_mut();
        let mut frame = session.begin_host_frame().unwrap();
        frame.request_close_item_current(DOCUMENT).unwrap();
        frame.commit().unwrap();
        let plan = session.pending_content_close_plans().next().unwrap();
        let [item] = plan.items() else {
            panic!("expected a single close decision")
        };
        assert_eq!(item.item(), DOCUMENT);
        let mut frame = session.begin_host_frame().unwrap();
        frame
            .resolve_close(plan.request(), item.token(), decision)
            .unwrap();
        frame.commit().unwrap();
        assert_eq!(session.pending_content_close_plans().count(), 0);
        let (list, token) = paint(&mut host, 80.0);
        assert_eq!(visible_items(&list), expected);
        host.finish_presentation(token, SurfacePresentationResult::Presented)
            .unwrap();
    }
}
