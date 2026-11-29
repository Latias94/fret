use fret_host::dock::{
    BindingChange, CloseDecision, CloseOutcome, Dockspace, HostWindowId, PointerClearance,
    PointerPassthrough, PointerPassthroughAck, PresentationOutcome, PresentationReceipt, SurfaceId,
};

const ROOT: HostWindowId = HostWindowId(1);
const CHILD: HostWindowId = HostWindowId(2);
const OTHER: HostWindowId = HostWindowId(3);
const MAIN: SurfaceId = SurfaceId(1);
const TAB_A: SurfaceId = SurfaceId(2);
const TAB_B: SurfaceId = SurfaceId(3);
const TAB_C: SurfaceId = SurfaceId(4);

fn dockspace() -> Dockspace {
    let mut dock = Dockspace::default();
    assert!(dock.register(MAIN, ROOT));
    dock
}

fn open_tabs(dock: &mut Dockspace, window: HostWindowId, tabs: &[SurfaceId]) {
    let ticket = dock.begin_presentations(tabs, window).unwrap();
    assert!(matches!(
        dock.acknowledge(ticket, PresentationReceipt::Presented(window)),
        Some(PresentationOutcome::Presented { .. })
    ));
}

#[test]
fn first_live_moves_the_surface_only_after_its_exact_presentation() {
    let mut dock = dockspace();
    assert!(!dock.register(TAB_A, CHILD));
    let ticket = dock.begin_presentation(MAIN, CHILD).unwrap();
    assert_eq!(ticket.target(), CHILD);
    assert_eq!(dock.window(MAIN), Some(ROOT));
    assert_eq!(
        dock.destination(MAIN, PointerClearance::Unobstructed),
        Some(ROOT)
    );
    assert!(dock.is_admitted(ROOT));
    assert!(!dock.is_admitted(CHILD));
    assert_eq!(dock.surfaces(CHILD).next(), None);
    assert!(dock.request_close(CHILD).is_none());

    assert_eq!(
        dock.acknowledge(ticket, PresentationReceipt::Presented(ROOT)),
        None
    );
    assert_eq!(
        dock.acknowledge(ticket, PresentationReceipt::Dropped(OTHER)),
        None
    );
    assert_eq!(dock.window(MAIN), Some(ROOT));
    assert!(!dock.is_admitted(CHILD));

    assert_eq!(
        dock.acknowledge(ticket, PresentationReceipt::Presented(CHILD)),
        Some(PresentationOutcome::Presented {
            first_live: true,
            bindings: vec![BindingChange {
                surface: MAIN,
                source: Some(ROOT),
            }],
        })
    );
    assert!(dock.is_admitted(CHILD));
    assert_eq!(
        dock.destination(MAIN, PointerClearance::Unobstructed),
        Some(CHILD)
    );
    assert_eq!(dock.surfaces(ROOT).next(), None);
    assert_eq!(
        dock.acknowledge(ticket, PresentationReceipt::Dropped(CHILD)),
        None
    );
}

#[test]
fn dropped_first_frame_releases_reservations_without_exposing_the_child() {
    let mut dock = dockspace();
    let dropped = dock.begin_presentations(&[MAIN, TAB_A], CHILD).unwrap();
    assert!(dock.begin_presentation(MAIN, OTHER).is_none());
    assert!(dock.begin_presentation(TAB_A, OTHER).is_none());
    assert!(dock.begin_presentation(TAB_B, CHILD).is_none());
    assert_eq!(dock.window(TAB_A), None);
    assert_eq!(
        dock.acknowledge(dropped, PresentationReceipt::Dropped(CHILD)),
        Some(PresentationOutcome::Dropped)
    );
    assert_eq!(dock.window(MAIN), Some(ROOT));
    assert_eq!(dock.window(TAB_A), None);
    assert!(!dock.is_admitted(CHILD));
    assert_eq!(dock.surfaces(CHILD).next(), None);
    assert_eq!(
        dock.destination(TAB_A, PointerClearance::Unobstructed),
        None
    );

    let retry = dock.begin_presentations(&[MAIN, TAB_A], CHILD).unwrap();
    assert_ne!(dropped, retry);
    assert_eq!(
        dock.acknowledge(dropped, PresentationReceipt::Presented(CHILD)),
        None
    );
    assert!(!dock.is_admitted(CHILD));
    assert_eq!(dock.window(MAIN), Some(ROOT));
    assert!(matches!(
        dock.acknowledge(retry, PresentationReceipt::Presented(CHILD)),
        Some(PresentationOutcome::Presented {
            first_live: true,
            ..
        })
    ));
    assert_eq!(dock.surfaces(CHILD).collect::<Vec<_>>(), [MAIN, TAB_A]);
}

#[test]
fn dock_back_commits_a_group_and_preserves_tabs_in_both_windows() {
    let mut dock = dockspace();
    open_tabs(&mut dock, CHILD, &[TAB_A, TAB_B, TAB_C]);
    let ticket = dock.begin_presentations(&[TAB_B, TAB_A], ROOT).unwrap();
    assert_eq!(dock.surfaces(ROOT).collect::<Vec<_>>(), [MAIN]);
    assert_eq!(
        dock.surfaces(CHILD).collect::<Vec<_>>(),
        [TAB_A, TAB_B, TAB_C]
    );
    assert_eq!(
        dock.destination(TAB_B, PointerClearance::Unobstructed),
        Some(CHILD)
    );

    assert_eq!(
        dock.acknowledge(ticket, PresentationReceipt::Presented(ROOT)),
        Some(PresentationOutcome::Presented {
            first_live: false,
            bindings: vec![
                BindingChange {
                    surface: TAB_B,
                    source: Some(CHILD),
                },
                BindingChange {
                    surface: TAB_A,
                    source: Some(CHILD),
                },
            ],
        })
    );
    assert_eq!(
        dock.surfaces(ROOT).collect::<Vec<_>>(),
        [MAIN, TAB_A, TAB_B]
    );
    assert_eq!(dock.surfaces(CHILD).collect::<Vec<_>>(), [TAB_C]);
    assert_eq!(dock.window(TAB_A), Some(ROOT));
    assert_eq!(dock.window(TAB_C), Some(CHILD));
    assert!(dock.begin_retirement(CHILD).is_none());
}

#[test]
fn close_defers_the_whole_roster_and_rejection_leaves_each_tab_live() {
    let mut dock = dockspace();
    open_tabs(&mut dock, CHILD, &[TAB_B, TAB_A]);
    let rejected = dock.request_close(CHILD).unwrap();
    assert_eq!(rejected.window(), CHILD);
    assert_eq!(rejected.surfaces(), [TAB_A, TAB_B]);
    assert!(dock.request_close(CHILD).is_none());
    assert_eq!(
        dock.destination(TAB_A, PointerClearance::Unobstructed),
        Some(CHILD)
    );
    assert_eq!(
        dock.resolve_close(&rejected, CloseDecision::Reject),
        Some(CloseOutcome::Rejected)
    );
    assert!(dock.is_admitted(CHILD));
    assert_eq!(dock.surfaces(CHILD).collect::<Vec<_>>(), [TAB_A, TAB_B]);

    let approved = dock.request_close(CHILD).unwrap();
    assert_ne!(rejected, approved);
    assert_eq!(dock.resolve_close(&rejected, CloseDecision::Approve), None);
    assert_eq!(
        dock.resolve_close(&approved, CloseDecision::Approve),
        Some(CloseOutcome::Approved(vec![TAB_A, TAB_B]))
    );
    assert!(!dock.is_admitted(CHILD));
    assert_eq!(dock.window(TAB_A), None);
    assert_eq!(dock.window(TAB_B), None);
    assert_eq!(dock.window(MAIN), Some(ROOT));
    assert!(dock.begin_presentation(TAB_C, CHILD).is_none());
    assert!(dock.begin_retirement(CHILD).is_some());
}

#[test]
fn only_a_valid_move_invalidates_close_plans_for_its_participants() {
    let mut dock = dockspace();
    open_tabs(&mut dock, CHILD, &[TAB_A]);
    let source_close = dock.request_close(ROOT).unwrap();
    let target_close = dock.request_close(CHILD).unwrap();

    assert!(dock.begin_presentations(&[], CHILD).is_none());
    assert!(dock.begin_presentations(&[MAIN, MAIN], CHILD).is_none());
    assert!(dock.begin_presentations(&[MAIN, TAB_A], CHILD).is_none());
    assert_eq!(
        dock.resolve_close(&source_close, CloseDecision::Reject),
        Some(CloseOutcome::Rejected)
    );

    let source_close = dock.request_close(ROOT).unwrap();
    let ticket = dock.begin_presentation(MAIN, CHILD).unwrap();
    assert!(dock.request_close(ROOT).is_none());
    assert!(dock.request_close(CHILD).is_none());
    assert_eq!(
        dock.resolve_close(&source_close, CloseDecision::Approve),
        None
    );
    assert_eq!(
        dock.resolve_close(&target_close, CloseDecision::Approve),
        None
    );
    assert_eq!(
        dock.acknowledge(ticket, PresentationReceipt::Dropped(CHILD)),
        Some(PresentationOutcome::Dropped)
    );
    assert_eq!(dock.request_close(ROOT).unwrap().surfaces(), [MAIN]);
    assert_eq!(dock.request_close(CHILD).unwrap().surfaces(), [TAB_A]);
}

#[test]
fn pointer_routes_require_clearance_and_a_confirmed_hit_test_state() {
    let mut dock = dockspace();
    open_tabs(&mut dock, CHILD, &[TAB_A]);
    assert_eq!(dock.destination(MAIN, PointerClearance::Blocked), None);
    assert_eq!(dock.destination(MAIN, PointerClearance::Unknown), None);
    assert_eq!(
        dock.pointer_passthrough(ROOT),
        Some(PointerPassthrough::Disabled)
    );

    let enable = dock.set_pointer_passthrough(ROOT, true).unwrap();
    assert_eq!(enable.window(), ROOT);
    assert!(enable.enabled());
    assert_eq!(
        dock.pointer_passthrough(ROOT),
        Some(PointerPassthrough::Pending(enable))
    );
    assert_eq!(dock.destination(MAIN, PointerClearance::Unobstructed), None);
    assert!(dock.set_pointer_passthrough(ROOT, false).is_none());
    assert!(dock.acknowledge_pointer_passthrough(enable, PointerPassthroughAck::Failed));
    assert_eq!(
        dock.pointer_passthrough(ROOT),
        Some(PointerPassthrough::Unknown)
    );
    assert_eq!(dock.destination(MAIN, PointerClearance::Unobstructed), None);
    assert_eq!(
        dock.destination_through(ROOT, TAB_A, PointerClearance::Unobstructed),
        None
    );

    let retry = dock.set_pointer_passthrough(ROOT, true).unwrap();
    assert!(!dock.acknowledge_pointer_passthrough(enable, PointerPassthroughAck::Applied));
    assert!(dock.acknowledge_pointer_passthrough(retry, PointerPassthroughAck::Applied));
    assert_eq!(
        dock.pointer_passthrough(ROOT),
        Some(PointerPassthrough::Enabled)
    );
    assert_eq!(dock.destination(MAIN, PointerClearance::Unobstructed), None);
    assert_eq!(
        dock.destination_through(ROOT, TAB_A, PointerClearance::Unobstructed),
        Some(CHILD)
    );
    assert_eq!(
        dock.destination_through(ROOT, TAB_A, PointerClearance::Blocked),
        None
    );

    let disable = dock.set_pointer_passthrough(ROOT, false).unwrap();
    assert!(!disable.enabled());
    assert!(dock.acknowledge_pointer_passthrough(disable, PointerPassthroughAck::Failed));
    assert_eq!(
        dock.pointer_passthrough(ROOT),
        Some(PointerPassthrough::Unknown)
    );
    assert_eq!(dock.destination(MAIN, PointerClearance::Unobstructed), None);
    assert_eq!(
        dock.destination_through(ROOT, TAB_A, PointerClearance::Unobstructed),
        None
    );

    let retry = dock.set_pointer_passthrough(ROOT, false).unwrap();
    assert!(dock.acknowledge_pointer_passthrough(retry, PointerPassthroughAck::Applied));
    assert_eq!(
        dock.destination(MAIN, PointerClearance::Unobstructed),
        Some(ROOT)
    );
}

#[test]
fn retirement_waits_for_the_dropped_frame_and_native_effect_to_settle() {
    let mut dock = dockspace();
    let frame = dock.begin_presentation(MAIN, CHILD).unwrap();
    let effect = dock.set_pointer_passthrough(CHILD, true).unwrap();
    assert!(dock.begin_retirement(ROOT).is_none());
    assert!(dock.begin_retirement(CHILD).is_none());
    assert_eq!(
        dock.acknowledge(frame, PresentationReceipt::Dropped(CHILD)),
        Some(PresentationOutcome::Dropped)
    );
    assert!(dock.begin_retirement(CHILD).is_none());

    assert!(dock.acknowledge_pointer_passthrough(effect, PointerPassthroughAck::Failed));
    let drain = dock.begin_retirement(CHILD).unwrap();
    assert_eq!(drain.window(), CHILD);
    assert!(dock.pointer_passthrough(CHILD).is_some());
    assert!(dock.begin_retirement(CHILD).is_none());
    assert!(dock.begin_presentation(MAIN, CHILD).is_none());
    assert!(!dock.acknowledge_pointer_passthrough(effect, PointerPassthroughAck::Applied));
    assert_eq!(
        dock.acknowledge(frame, PresentationReceipt::Presented(CHILD)),
        None
    );

    assert!(dock.acknowledge_retirement(drain));
    assert_eq!(dock.pointer_passthrough(CHILD), None);
    assert!(!dock.acknowledge_retirement(drain));
    assert_eq!(dock.window(MAIN), Some(ROOT));
}

#[test]
fn an_empty_live_window_waits_for_its_close_plan_before_retirement() {
    let mut dock = dockspace();
    open_tabs(&mut dock, CHILD, &[TAB_A]);
    open_tabs(&mut dock, ROOT, &[TAB_A]);
    assert!(dock.is_admitted(CHILD));
    assert!(dock.begin_retirement(ROOT).is_none());
    let close = dock.request_close(CHILD).unwrap();
    assert!(close.surfaces().is_empty());
    assert!(dock.begin_retirement(CHILD).is_none());
    assert_eq!(
        dock.resolve_close(&close, CloseDecision::Reject),
        Some(CloseOutcome::Rejected)
    );
    let drain = dock.begin_retirement(CHILD).unwrap();
    assert!(!dock.is_admitted(CHILD));
    assert!(dock.acknowledge_retirement(drain));
    assert_eq!(dock.window(TAB_A), Some(ROOT));
}

#[test]
fn shutdown_detaches_all_tabs_and_invalidates_deferred_close_after_presentation_settles() {
    let mut dock = dockspace();
    open_tabs(&mut dock, CHILD, &[TAB_A, TAB_B]);
    let pending = dock.begin_presentation(TAB_A, ROOT).unwrap();
    assert_eq!(dock.quiesce(CHILD), None);
    assert_eq!(dock.quiesce(ROOT), None);
    assert_eq!(dock.window(TAB_A), Some(CHILD));
    assert_eq!(
        dock.acknowledge(pending, PresentationReceipt::Dropped(ROOT)),
        Some(PresentationOutcome::Dropped)
    );

    let plan = dock.request_close(CHILD).unwrap();
    let effect = dock.set_pointer_passthrough(CHILD, true).unwrap();
    assert_eq!(dock.quiesce(CHILD), Some(vec![TAB_A, TAB_B]));
    assert_eq!(dock.resolve_close(&plan, CloseDecision::Approve), None);
    assert_eq!(dock.window(TAB_A), None);
    assert_eq!(dock.window(TAB_B), None);
    assert_eq!(dock.window(MAIN), Some(ROOT));
    assert!(!dock.is_admitted(CHILD));
    assert!(dock.begin_presentation(TAB_C, CHILD).is_none());
    assert!(dock.begin_retirement(CHILD).is_none());
    assert!(dock.acknowledge_pointer_passthrough(effect, PointerPassthroughAck::Applied));
    let drain = dock.begin_retirement(CHILD).unwrap();
    assert_eq!(dock.quiesce(CHILD), None);
    assert!(dock.acknowledge_retirement(drain));
}

#[test]
fn tickets_from_another_session_cannot_settle_the_same_window_and_surface_ids() {
    let mut first = dockspace();
    let mut second = dockspace();
    let foreign = first.begin_presentation(TAB_A, CHILD).unwrap();
    let local = second.begin_presentation(TAB_A, CHILD).unwrap();
    assert_ne!(foreign, local);
    assert_eq!(
        second.acknowledge(foreign, PresentationReceipt::Presented(CHILD)),
        None
    );
    assert!(!second.is_admitted(CHILD));
    assert_eq!(
        second.acknowledge(local, PresentationReceipt::Dropped(CHILD)),
        Some(PresentationOutcome::Dropped)
    );
    assert_eq!(second.window(TAB_A), None);
}

#[test]
fn floating_drag_can_restore_hit_testing_after_close_or_dock() {
    for close in [false, true] {
        let mut dock = dockspace();
        open_tabs(&mut dock, CHILD, &[TAB_A, TAB_B]);
        let enable = dock.set_pointer_passthrough(CHILD, true).unwrap();
        assert!(dock.acknowledge_pointer_passthrough(enable, PointerPassthroughAck::Applied));
        if close {
            let plan = dock.request_close(CHILD).unwrap();
            assert!(matches!(
                dock.resolve_close(&plan, CloseDecision::Approve),
                Some(CloseOutcome::Approved(_))
            ));
        } else {
            let frame = dock.begin_presentation(TAB_A, ROOT).unwrap();
            assert!(
                dock.acknowledge(frame, PresentationReceipt::Presented(ROOT))
                    .is_some()
            );
        }
        let disable = dock.set_pointer_passthrough(CHILD, false).unwrap();
        assert!(dock.acknowledge_pointer_passthrough(disable, PointerPassthroughAck::Applied));
        assert_eq!(
            dock.pointer_passthrough(CHILD),
            Some(PointerPassthrough::Disabled)
        );
        if close {
            let retired = dock.begin_retirement(CHILD).unwrap();
            assert!(dock.acknowledge_retirement(retired));
        } else {
            assert!(dock.is_admitted(CHILD));
            assert_eq!(dock.window(TAB_B), Some(CHILD));
            assert_eq!(
                dock.destination(TAB_B, PointerClearance::Unobstructed),
                Some(CHILD)
            );
        }
    }
}
