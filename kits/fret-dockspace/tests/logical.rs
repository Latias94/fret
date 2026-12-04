use std::{convert::Infallible, mem::Discriminant};

use fret_dockspace::{
    DockPainter, FretSurfaceVisitor, PaneCapture, PanePlacement, PointerRoute, PresentedPaneMap,
    dockspace::{
        geometry::{LogicalPoint, LogicalRect},
        host::{
            LogicalHost, LogicalPaintOutcome, LogicalPointerEvent, LogicalPresentationToken,
            PointerClearance, SurfaceDisplayList, SurfaceDisplayStep, SurfaceMetrics,
        },
        model::{
            DockspaceContainedLayout, DockspaceLayout, DockspaceNode, DockspaceRootLayout,
            DockspaceSurfaceLayout, FloatingPresentationId, ItemId, RootId, SurfaceId,
        },
        policy::DockPolicy,
        runtime::{
            HostFrameReport,
            paint::{SurfacePresentationArtifact, SurfacePresentationResult, TabStripControlKind},
            pointer::{
                HostPointerCapture, HostPointerEvent, PointerButton, PointerCancelReason,
                PointerDeviceKind, PointerEventMetadata, PointerId, ScrollDelta, ScrollDeviceId,
                ScrollEvent, ScrollModifiers, ScrollMomentum, ScrollPhase, ScrollSequenceId,
            },
        },
    },
    paint_display_list, pane_hit, raises_contained, route_pointer,
};

const SURFACE: SurfaceId = SurfaceId::new(1);
const MAIN: ItemId = ItemId::new(1);
const FLOAT: ItemId = ItemId::new(20);
const FRONT: ItemId = ItemId::new(21);
const POINTER: PointerId = PointerId::new(42);
const CLEAR: PointerClearance = PointerClearance::Unobstructed;

fn host(with_float: bool) -> LogicalHost {
    host_with_contained(with_float.then(|| {
        DockspaceContainedLayout::new(
            FloatingPresentationId::new(1),
            DockspaceRootLayout::new(RootId::new(2), DockspaceNode::pane(FLOAT)),
            LogicalRect::new(70.0, 65.0, 200.0, 160.0).unwrap(),
        )
    }))
}

fn host_with_contained(
    contained: impl IntoIterator<Item = DockspaceContainedLayout>,
) -> LogicalHost {
    let mut surface = DockspaceSurfaceLayout::new(
        SURFACE,
        DockspaceRootLayout::new(
            RootId::new(1),
            DockspaceNode::tabs((1..=8).map(ItemId::new)),
        ),
    );
    for frame in contained {
        surface = surface.with_contained(frame);
    }
    LogicalHost::from_layout(
        DockspaceLayout::new([surface]).unwrap(),
        DockPolicy::default(),
    )
    .unwrap()
}

fn metrics(width: f64) -> SurfaceMetrics {
    SurfaceMetrics::new(LogicalRect::new(0.0, 0.0, width, 300.0).unwrap())
        .with_default_overflow_controls()
}

fn ready<T>(outcome: LogicalPaintOutcome<T>) -> (T, LogicalPresentationToken) {
    match outcome {
        LogicalPaintOutcome::Ready {
            payload,
            presentation,
            ..
        } => (payload, presentation),
        LogicalPaintOutcome::Deferred { reason, .. } => panic!("unexpected deferral: {reason:?}"),
    }
}

fn settle(
    host: &mut LogicalHost,
    token: LogicalPresentationToken,
    result: SurfacePresentationResult,
) -> (SurfacePresentationArtifact, HostFrameReport) {
    let outputs = token.into_outputs();
    assert_eq!(outputs.len(), 1);
    let artifact = outputs[0].presentation_artifact();
    let session = host.session_mut();
    session
        .report_surface_presentations(outputs, result)
        .unwrap();
    (
        artifact,
        session.begin_host_frame().unwrap().commit().unwrap(),
    )
}

fn present(
    host: &mut LogicalHost,
    metrics: &mut SurfaceMetrics,
) -> (SurfaceDisplayList, PresentedPaneMap) {
    let (display, token) = ready(host.paint_display_list(SURFACE, metrics).unwrap());
    let (artifact, report) = settle(host, token, SurfacePresentationResult::Presented);
    assert!(
        report
            .surface_presentation_commits()
            .iter()
            .any(|commit| commit.presents(artifact))
    );
    let map = PresentedPaneMap::from_display_list(&display, artifact);
    assert!(map.matches(host.session()));
    (display, map)
}

fn center(rect: LogicalRect) -> LogicalPoint {
    LogicalPoint::new(
        rect.x() + rect.width() * 0.5,
        rect.y() + rect.height() * 0.5,
    )
    .unwrap()
}

fn down(point: LogicalPoint) -> LogicalPointerEvent {
    LogicalPointerEvent::pressed(SURFACE, point, PointerButton::Primary, CLEAR)
        .with_pointer(POINTER)
}

fn up(point: LogicalPoint) -> LogicalPointerEvent {
    LogicalPointerEvent::released(SURFACE, point, PointerButton::Primary, CLEAR)
        .with_pointer(POINTER)
}

fn send(host: &mut LogicalHost, map: &PresentedPaneMap, event: LogicalPointerEvent) {
    assert_eq!(
        route_pointer(host.session(), map, event, None),
        PointerRoute::Dock(event)
    );
    host.submit_pointer(event).unwrap();
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Painted {
    Step(Discriminant<SurfaceDisplayStep>),
    Pane(PanePlacement),
    PopupBackdrop,
    Popup,
    Feedback,
    Decoration,
}

#[derive(Debug, Default, PartialEq)]
struct Recorder(Vec<Painted>);

impl DockPainter for Recorder {
    type Error = Infallible;

    fn paint_step(
        &mut self,
        surface: SurfaceId,
        step: &SurfaceDisplayStep,
    ) -> Result<(), Self::Error> {
        assert_eq!(surface, SURFACE);
        self.0.push(match step {
            SurfaceDisplayStep::Pane(_) => panic!("pane bypassed its placement callback"),
            SurfaceDisplayStep::PopupBackdrop(_) => Painted::PopupBackdrop,
            SurfaceDisplayStep::PopupMenu(_) => Painted::Popup,
            SurfaceDisplayStep::InteractionFeedback => Painted::Feedback,
            SurfaceDisplayStep::DragDecoration(_) => Painted::Decoration,
            _ => Painted::Step(std::mem::discriminant(step)),
        });
        Ok(())
    }

    fn paint_pane(&mut self, placement: PanePlacement) -> Result<(), Self::Error> {
        self.0.push(Painted::Pane(placement));
        Ok(())
    }
}

#[test]
fn contained_panes_and_popup_use_the_same_order_in_both_paint_paths() {
    let mut host = host(true);
    let mut metrics = metrics(320.0);
    let (initial, initial_map) = present(&mut host, &mut metrics);
    let menu = initial
        .tab_strip_controls()
        .find(|control| control.kind == TabStripControlKind::TabListMenu)
        .unwrap();
    let point = center(menu.hit_bounds);
    send(&mut host, &initial_map, down(point));
    send(&mut host, &initial_map, up(point));

    let (display, map) = present(&mut host, &mut metrics);
    let mut owned = Recorder::default();
    paint_display_list(&display, &mut owned).unwrap();
    let mut visited = Recorder::default();
    let ((), token) = ready(
        host.paint_with_visitor(
            SURFACE,
            &mut metrics,
            &mut FretSurfaceVisitor::new(SURFACE, &mut visited),
        )
        .unwrap(),
    );
    host.finish_presentation(token, SurfacePresentationResult::Dropped)
        .unwrap();
    assert_eq!(visited, owned);
    let sequence: Vec<_> = owned
        .0
        .iter()
        .copied()
        .filter(|step| !matches!(step, Painted::Step(_)))
        .collect();
    assert_eq!(
        sequence,
        [
            Painted::Pane(map.placement(MAIN).unwrap()),
            Painted::Pane(map.placement(FLOAT).unwrap()),
            Painted::PopupBackdrop,
            Painted::Popup,
            Painted::Feedback,
        ]
    );
    let over_main = down(LogicalPoint::new(20.0, 275.0).unwrap());
    assert_eq!(
        route_pointer(host.session(), &map, over_main, None),
        PointerRoute::Dock(over_main)
    );
    assert!(
        pane_hit(
            host.session(),
            &map,
            over_main.position.unwrap(),
            PointerDeviceKind::Mouse
        )
        .is_none()
    );
    let popup_scroll = LogicalPointerEvent::wheel(
        SURFACE,
        center(display.popup_menus().next().unwrap().viewport),
        ScrollDelta::Lines { x: 0.0, y: 1.0 },
        CLEAR,
    );
    assert_eq!(
        route_pointer(host.session(), &map, popup_scroll, None),
        PointerRoute::Dock(popup_scroll)
    );
}

#[test]
fn committed_panes_keep_routing_after_a_candidate_is_dropped() {
    let mut host = host(true);
    let (display, map) = present(&mut host, &mut metrics(360.0));
    assert_eq!(
        map.panes().iter().map(|pane| pane.item).collect::<Vec<_>>(),
        [MAIN, FLOAT]
    );
    let floating = map.placement(FLOAT).unwrap();
    let point = LogicalPoint::new(120.0, 130.0).unwrap();
    let event = down(point);
    let pane_route = PointerRoute::Pane {
        item: FLOAT,
        local: floating.captured_point([120.0, 130.0]),
    };
    assert_eq!(route_pointer(host.session(), &map, event, None), pane_route);

    let (candidate, token) = ready(
        host.paint_display_list(SURFACE, &mut metrics(180.0))
            .unwrap(),
    );
    assert_ne!(
        candidate.panes().next().unwrap().content_geometry,
        display.panes().next().unwrap().content_geometry
    );
    let (artifact, report) = settle(&mut host, token, SurfacePresentationResult::Dropped);
    assert!(
        report
            .surface_presentation_commits()
            .iter()
            .any(|commit| commit.retires(artifact))
    );
    let dropped = PresentedPaneMap::from_display_list(&candidate, artifact);
    assert!(!dropped.matches(host.session()));
    assert_eq!(
        route_pointer(host.session(), &dropped, event, None),
        PointerRoute::Blocked
    );
    assert_eq!(route_pointer(host.session(), &map, event, None), pane_route);
    assert_eq!(
        route_pointer(
            host.session(),
            &map,
            LogicalPointerEvent {
                clearance: PointerClearance::Blocked,
                ..event
            },
            None
        ),
        PointerRoute::Blocked
    );
    let outside = LogicalPoint::new(355.0, 295.0).unwrap();
    let capture = PaneCapture {
        placement: floating,
        local: floating.captured_point([120.0, 130.0]),
    };
    assert_eq!(
        route_pointer(host.session(), &map, up(outside), Some(capture)),
        PointerRoute::Pane {
            item: FLOAT,
            local: floating.captured_point([355.0, 295.0])
        }
    );

    let title = center(display.contained_frames().next().unwrap().title_drag_bounds);
    let chrome = down(title);
    assert_eq!(
        route_pointer(host.session(), &map, chrome, None),
        PointerRoute::Dock(chrome)
    );
    let wheel = LogicalPointerEvent::wheel(
        SURFACE,
        center(display.tab_bars().next().unwrap().viewport),
        ScrollDelta::Lines { x: 0.0, y: 1.0 },
        CLEAR,
    );
    assert_eq!(
        route_pointer(host.session(), &map, wheel, None),
        PointerRoute::Dock(wheel)
    );

    let (_, newer) = present(&mut host, &mut metrics(360.0));
    assert_eq!(newer.panes(), map.panes());
    assert!(!map.matches(host.session()));
    assert!(pane_hit(host.session(), &map, point, PointerDeviceKind::Mouse).is_none());
    assert_eq!(
        route_pointer(host.session(), &map, event, None),
        PointerRoute::Blocked
    );
    assert_eq!(
        route_pointer(host.session(), &newer, event, None),
        pane_route
    );
}

#[test]
fn captured_pane_uses_its_last_origin_and_point_after_it_is_hidden() {
    let mut host = host(false);
    let mut metrics = metrics(360.0);
    let (_, visible) = present(&mut host, &mut metrics);
    let capture = PaneCapture {
        placement: visible.placement(MAIN).unwrap(),
        local: [12.0, 24.0],
    };
    let mut frame = host.session_mut().begin_host_frame().unwrap();
    frame.set_item_visibility_current(MAIN, false).unwrap();
    frame.commit().unwrap();
    let (_, hidden) = present(&mut host, &mut metrics);
    assert!(hidden.placement(MAIN).is_none());
    assert!(!hidden.is_source_gap(MAIN));

    for event in [
        HostPointerEvent::ButtonReleased(PointerButton::Primary),
        HostPointerEvent::ContactEnded(PointerButton::Primary),
        HostPointerEvent::StreamCancelled(PointerCancelReason::ExplicitCancellation),
    ] {
        let event = LogicalPointerEvent::mouse(SURFACE, None, event, PointerClearance::Blocked)
            .with_pointer(POINTER);
        assert_eq!(
            route_pointer(host.session(), &hidden, event, Some(capture)),
            PointerRoute::Pane {
                item: MAIN,
                local: capture.local
            }
        );
    }
    let point = LogicalPoint::new(20.0, 262.0).unwrap();
    assert_eq!(
        route_pointer(host.session(), &hidden, up(point), Some(capture)),
        PointerRoute::Pane {
            item: MAIN,
            local: capture.placement.captured_point([20.0, 262.0])
        }
    );
    assert_ne!(
        route_pointer(host.session(), &hidden, up(point), None),
        PointerRoute::Pane {
            item: MAIN,
            local: capture.placement.captured_point([20.0, 262.0]),
        }
    );
}

#[test]
fn scroll_reaches_contained_content_and_preserves_dock_gesture_metadata() {
    let mut host = host(true);
    let (display, map) = present(&mut host, &mut metrics(320.0));
    let pane = map.placement(FLOAT).unwrap();
    let body = LogicalPoint::new(135.0, 145.0).unwrap();
    let strip = center(display.tab_bars().next().unwrap().viewport);
    let delta = ScrollDelta::LogicalPoints { x: 3.25, y: -14.0 };
    let sample = ScrollEvent::new(
        ScrollDeviceId::new(74),
        ScrollPhase::Begin {
            sequence: ScrollSequenceId::new(19),
            delta: Some(delta),
        },
        ScrollMomentum::Direct,
        ScrollModifiers::new(true, false, true, false),
    );
    let smooth = |point| {
        LogicalPointerEvent::scroll(SURFACE, Some(point), sample, CLEAR)
            .with_pointer(POINTER)
            .with_metadata(PointerEventMetadata::untimed(PointerDeviceKind::Touch))
    };
    let body_route = PointerRoute::Pane {
        item: FLOAT,
        local: pane.captured_point([135.0, 145.0]),
    };
    assert_eq!(
        route_pointer(
            host.session(),
            &map,
            LogicalPointerEvent::wheel(SURFACE, body, delta, CLEAR),
            None
        ),
        body_route
    );
    assert_eq!(
        route_pointer(host.session(), &map, smooth(body), None),
        body_route
    );
    assert_eq!(
        route_pointer(host.session(), &map, smooth(strip), None),
        PointerRoute::Dock(smooth(strip))
    );

    let title = center(display.contained_frames().next().unwrap().title_drag_bounds);
    assert_eq!(
        route_pointer(host.session(), &map, smooth(title), None),
        PointerRoute::Blocked
    );
}

#[test]
fn exposed_background_pane_gets_the_press_and_can_be_raised_upstream() {
    let mut host = host_with_contained([
        DockspaceContainedLayout::new(
            FloatingPresentationId::new(1),
            DockspaceRootLayout::new(RootId::new(2), DockspaceNode::pane(FLOAT)),
            LogicalRect::new(70.0, 65.0, 200.0, 160.0).unwrap(),
        ),
        DockspaceContainedLayout::new(
            FloatingPresentationId::new(2),
            DockspaceRootLayout::new(RootId::new(3), DockspaceNode::pane(FRONT)),
            LogicalRect::new(145.0, 105.0, 170.0, 150.0).unwrap(),
        ),
    ]);
    let mut metrics = metrics(400.0);
    let (display, map) = present(&mut host, &mut metrics);
    let back = LogicalPoint::new(110.0, 165.0).unwrap();
    let overlap = LogicalPoint::new(195.0, 180.0).unwrap();
    let chrome = center(display.contained_frames().last().unwrap().title_drag_bounds);
    assert!(
        map.placement(FLOAT)
            .unwrap()
            .hit_point([chrome.x() as f32, chrome.y() as f32])
            .is_some()
    );
    assert!(pane_hit(host.session(), &map, chrome, PointerDeviceKind::Mouse).is_none());
    let (hit, local) = pane_hit(host.session(), &map, overlap, PointerDeviceKind::Mouse).unwrap();
    assert_eq!(hit.item, FRONT);
    assert_eq!(local, hit.captured_point([195.0, 180.0]));
    assert!(!raises_contained(host.session(), &map, down(overlap)));
    assert!(!raises_contained(host.session(), &map, down(chrome)));
    assert!(!raises_contained(host.session(), &map, up(back)));
    assert!(!raises_contained(
        host.session(),
        &map,
        LogicalPointerEvent::pressed(SURFACE, back, PointerButton::Secondary, CLEAR)
    ));

    let press = down(back);
    let (hit, local) = pane_hit(host.session(), &map, back, PointerDeviceKind::Mouse).unwrap();
    assert_eq!(hit.item, FLOAT);
    assert_eq!(
        route_pointer(host.session(), &map, press, None),
        PointerRoute::Pane { item: FLOAT, local }
    );
    assert!(raises_contained(host.session(), &map, press));
    let report = host.submit_pointer(press).unwrap();
    assert!(report.repaint_surfaces().contains(&SURFACE));

    let (_, raised) = present(&mut host, &mut metrics);
    assert!(!raises_contained(host.session(), &map, press));
    assert!(!raises_contained(host.session(), &raised, press));
    assert_eq!(
        pane_hit(host.session(), &raised, overlap, PointerDeviceKind::Mouse)
            .unwrap()
            .0
            .item,
        FLOAT
    );
}

#[test]
fn drag_source_gap_skips_content_and_escape_retires_the_exact_pointer() {
    let mut host = host(true);
    let mut metrics = metrics(450.0);
    let (initial, initial_map) = present(&mut host, &mut metrics);
    let grip = center(
        initial
            .tab_bars()
            .next()
            .unwrap()
            .group_grip_bounds
            .unwrap(),
    );
    send(
        &mut host,
        &initial_map,
        down(grip).with_capture(HostPointerCapture::ProviderEndpoint),
    );
    let move_to = LogicalPoint::new(360.0, 200.0).unwrap();
    let moved = LogicalPointerEvent::moved(SURFACE, move_to, CLEAR)
        .with_pointer(POINTER)
        .with_capture(HostPointerCapture::ProviderEndpoint);
    send(&mut host, &initial_map, moved);
    assert!(host.has_active_manipulation(POINTER));
    assert!(!host.has_active_manipulation(PointerId::new(43)));

    let (dragging, drag_map) = present(&mut host, &mut metrics);
    assert!(
        dragging
            .panes()
            .any(|pane| pane.item == MAIN && pane.paint.is_source_gap())
    );
    assert!(drag_map.is_source_gap(MAIN));
    assert!(!drag_map.is_source_gap(FLOAT));
    assert!(drag_map.placement(MAIN).is_none());
    assert!(
        pane_hit(
            host.session(),
            &drag_map,
            LogicalPoint::new(25.0, 260.0).unwrap(),
            PointerDeviceKind::Mouse
        )
        .is_none()
    );
    let mut recorded = Recorder::default();
    paint_display_list(&dragging, &mut recorded).unwrap();
    assert!(recorded.0.contains(&Painted::Decoration));
    assert!(
        recorded
            .0
            .iter()
            .all(|step| !matches!(step, Painted::Pane(pane) if pane.item == MAIN))
    );

    host.cancel_pointer(POINTER, SURFACE, PointerCancelReason::ExplicitCancellation)
        .unwrap();
    assert!(!host.has_active_manipulation(POINTER));
    let (_, restored) = present(&mut host, &mut metrics);
    assert_eq!(restored.panes(), initial_map.panes());
    assert!(!restored.is_source_gap(MAIN));
}
