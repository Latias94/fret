use std::collections::HashMap;

use fret_host::dock::{
    BindingChange, CloseDecision, CloseOutcome, DockEdge, DockPlacement, Dockspace, HostWindowId,
    MonitorBounds, PointerClearance, PointerPassthrough, PointerPassthroughAck,
    PresentationOutcome, PresentationReceipt, SavedPaneLayout, SavedWindowLayout,
    SavedWorkspaceLayout, SplitAxis, SplitBranch, SurfaceId, WORKSPACE_LAYOUT_SCHEMA_VERSION,
    WindowGeometry, WindowMode, WorkspaceLayout, WorkspaceLayoutError,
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
    assert_eq!(dock.active_surface(ROOT), None);
    assert!(dock.begin_retirement(ROOT).is_none());
    let target = dock
        .destination_window(ROOT, PointerClearance::Unobstructed)
        .unwrap();
    assert_eq!(target, HostWindowId::PRIMARY);
    assert_eq!(
        dock.destination_window(ROOT, PointerClearance::Blocked),
        None
    );
    let passthrough = dock.set_pointer_passthrough(CHILD, true).unwrap();
    assert!(dock.acknowledge_pointer_passthrough(passthrough, PointerPassthroughAck::Applied));
    assert_eq!(
        dock.destination_window_through(CHILD, ROOT, PointerClearance::Unobstructed),
        Some(ROOT)
    );
    open_tabs(&mut dock, target, &[MAIN]);
    assert_eq!(dock.active_surface(ROOT), Some(MAIN));
    assert_eq!(dock.window(MAIN), Some(ROOT));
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
        [MAIN, TAB_B, TAB_A]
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
    assert_eq!(rejected.surfaces(), [TAB_B, TAB_A]);
    assert!(dock.request_close(CHILD).is_none());
    assert_eq!(
        dock.destination(TAB_A, PointerClearance::Unobstructed),
        Some(CHILD)
    );
    assert_eq!(
        dock.resolve_close(&rejected, CloseDecision::Cancel),
        Some(CloseOutcome::Rejected)
    );
    assert!(dock.is_admitted(CHILD));
    assert_eq!(dock.surfaces(CHILD).collect::<Vec<_>>(), [TAB_B, TAB_A]);

    let approved = dock.request_close(CHILD).unwrap();
    assert_ne!(rejected, approved);
    assert_eq!(dock.resolve_close(&rejected, CloseDecision::Allow), None);
    assert_eq!(
        dock.resolve_close(&approved, CloseDecision::Allow),
        Some(CloseOutcome::Approved(vec![TAB_B, TAB_A]))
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
        dock.resolve_close(&source_close, CloseDecision::Cancel),
        Some(CloseOutcome::Rejected)
    );

    let source_close = dock.request_close(ROOT).unwrap();
    let ticket = dock.begin_presentation(MAIN, CHILD).unwrap();
    assert!(dock.request_close(ROOT).is_none());
    assert!(dock.request_close(CHILD).is_none());
    assert_eq!(
        dock.resolve_close(&source_close, CloseDecision::Allow),
        None
    );
    assert_eq!(
        dock.resolve_close(&target_close, CloseDecision::Allow),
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
        dock.resolve_close(&close, CloseDecision::Cancel),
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
    assert_eq!(dock.resolve_close(&plan, CloseDecision::Allow), None);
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
                dock.resolve_close(&plan, CloseDecision::Allow),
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

#[test]
fn tab_order_is_independent_of_mru_and_mru_recovers_after_transfer_or_detach() {
    let mut dock = dockspace();
    open_tabs(&mut dock, ROOT, &[TAB_C, TAB_A, TAB_B]);
    assert_eq!(dock.active_surface(ROOT), Some(TAB_C));
    assert!(!dock.activate(CHILD, MAIN));
    assert!(dock.activate(ROOT, TAB_B));
    assert!(dock.activate(ROOT, TAB_A));
    assert!(dock.activate(ROOT, TAB_C));
    assert_eq!(
        dock.surfaces(ROOT).collect::<Vec<_>>(),
        [MAIN, TAB_C, TAB_A, TAB_B]
    );
    assert_eq!(
        dock.surfaces_by_recency(ROOT).collect::<Vec<_>>(),
        [TAB_C, TAB_A, TAB_B, MAIN]
    );

    let moved = dock.begin_presentation(TAB_C, CHILD).unwrap();
    assert_eq!(dock.detach_surface(TAB_C), None);
    assert_eq!(dock.active_surface(ROOT), Some(TAB_C));
    assert!(
        dock.acknowledge(moved, PresentationReceipt::Presented(CHILD))
            .is_some()
    );
    assert_eq!(dock.active_surface(ROOT), Some(TAB_A));
    assert_eq!(
        dock.surfaces(ROOT).collect::<Vec<_>>(),
        [MAIN, TAB_A, TAB_B]
    );

    let close = dock.request_close(ROOT).unwrap();
    assert_eq!(dock.detach_surface(TAB_A), Some(ROOT));
    assert_eq!(dock.active_surface(ROOT), Some(TAB_B));
    assert_eq!(dock.window(TAB_A), None);
    assert_eq!(dock.resolve_close(&close, CloseDecision::Allow), None);
    assert_eq!(dock.detach_surface(TAB_A), None);
}

#[test]
fn any_participant_can_cancel_an_entire_reservation_without_touching_other_tickets() {
    const TARGET: HostWindowId = HostWindowId(4);
    const INDEPENDENT: HostWindowId = HostWindowId(5);
    const NEW: SurfaceId = SurfaceId(5);
    for participant in [ROOT, CHILD, TARGET] {
        let mut dock = dockspace();
        open_tabs(&mut dock, CHILD, &[TAB_A]);
        open_tabs(&mut dock, OTHER, &[TAB_B]);
        let cancelled = dock
            .begin_presentations(&[MAIN, TAB_C, TAB_A], TARGET)
            .unwrap();
        let independent = dock.begin_presentation(TAB_B, INDEPENDENT).unwrap();
        assert_eq!(dock.cancel_presentation(participant), Some(cancelled));
        assert_eq!(cancelled.target(), TARGET);
        assert_eq!(dock.cancel_presentation(participant), None);
        assert_eq!(dock.window(MAIN), Some(ROOT));
        assert_eq!(dock.window(TAB_A), Some(CHILD));
        assert_eq!(dock.window(TAB_C), None);
        assert!(!dock.is_admitted(TARGET));
        assert_eq!(dock.request_close(ROOT).unwrap().surfaces(), [MAIN]);
        assert_eq!(dock.request_close(CHILD).unwrap().surfaces(), [TAB_A]);
        assert!(dock.request_close(OTHER).is_none());

        let retry = dock.begin_presentation(TAB_C, TARGET).unwrap();
        assert_eq!(
            dock.acknowledge(cancelled, PresentationReceipt::Presented(TARGET)),
            None
        );
        assert_eq!(
            dock.acknowledge(cancelled, PresentationReceipt::Dropped(TARGET)),
            None
        );
        assert!(dock.begin_presentation(NEW, TARGET).is_none());
        assert!(
            dock.acknowledge(independent, PresentationReceipt::Presented(INDEPENDENT))
                .is_some()
        );
        assert!(
            dock.acknowledge(retry, PresentationReceipt::Presented(TARGET))
                .is_some()
        );
        assert_eq!(dock.window(TAB_B), Some(INDEPENDENT));
        assert_eq!(dock.window(TAB_C), Some(TARGET));
    }
}

fn tabs(surfaces: &[SurfaceId], active: SurfaceId) -> WorkspaceLayout {
    WorkspaceLayout::Tabs {
        surfaces: surfaces.to_vec(),
        active: Some(active),
    }
}

#[test]
fn placement_changes_only_commit_on_presentation_and_prune_empty_panes() {
    let mut dock = dockspace();
    open_tabs(&mut dock, CHILD, &[TAB_B, TAB_A]);
    let split = DockPlacement::Split {
        anchor: MAIN,
        edge: DockEdge::Right,
        ratio: 0.25,
    };
    let dropped = dock
        .begin_presentations_at(&[TAB_B, TAB_A], ROOT, split)
        .unwrap();
    assert_eq!(dock.layout(ROOT), Some(&tabs(&[MAIN], MAIN)));
    assert_eq!(dock.window(TAB_B), Some(CHILD));
    assert_eq!(
        dock.acknowledge(dropped, PresentationReceipt::Dropped(ROOT)),
        Some(PresentationOutcome::Dropped)
    );
    assert_eq!(dock.layout(ROOT), Some(&tabs(&[MAIN], MAIN)));

    let frame = dock
        .begin_presentations_at(&[TAB_B, TAB_A], ROOT, split)
        .unwrap();
    assert!(
        dock.acknowledge(frame, PresentationReceipt::Presented(ROOT))
            .is_some()
    );
    assert_eq!(
        dock.layout(ROOT),
        Some(&WorkspaceLayout::Split {
            axis: SplitAxis::Horizontal,
            ratio: 0.75,
            first: Box::new(tabs(&[MAIN], MAIN)),
            second: Box::new(tabs(&[TAB_B, TAB_A], TAB_B)),
        })
    );

    let reorder = dock
        .begin_presentation_at(TAB_A, ROOT, DockPlacement::Before(TAB_B))
        .unwrap();
    assert_eq!(
        dock.acknowledge(reorder, PresentationReceipt::Presented(ROOT)),
        Some(PresentationOutcome::Presented {
            first_live: false,
            bindings: vec![],
        })
    );
    assert_eq!(
        dock.surfaces(ROOT).collect::<Vec<_>>(),
        [MAIN, TAB_A, TAB_B]
    );
    assert_eq!(dock.active_surface(ROOT), Some(TAB_A));
    open_tabs(&mut dock, ROOT, &[TAB_C]);
    let nested = dock
        .begin_presentation_at(
            TAB_C,
            ROOT,
            DockPlacement::Split {
                anchor: TAB_A,
                edge: DockEdge::Top,
                ratio: 0.25,
            },
        )
        .unwrap();
    assert!(
        dock.acknowledge(nested, PresentationReceipt::Presented(ROOT))
            .is_some()
    );

    let expected = WorkspaceLayout::Split {
        axis: SplitAxis::Horizontal,
        ratio: 0.75,
        first: Box::new(tabs(&[MAIN], MAIN)),
        second: Box::new(WorkspaceLayout::Split {
            axis: SplitAxis::Vertical,
            ratio: 0.25,
            first: Box::new(tabs(&[TAB_C], TAB_C)),
            second: Box::new(tabs(&[TAB_A, TAB_B], TAB_A)),
        }),
    };
    assert_eq!(dock.layout(ROOT), Some(&expected));

    assert_eq!(dock.detach_surface(TAB_A), Some(ROOT));
    assert_eq!(dock.detach_surface(TAB_C), Some(ROOT));
    assert_eq!(dock.active_surface(ROOT), Some(TAB_B));
    assert_eq!(
        dock.layout(ROOT),
        Some(&WorkspaceLayout::Split {
            axis: SplitAxis::Horizontal,
            ratio: 0.75,
            first: Box::new(tabs(&[MAIN], MAIN)),
            second: Box::new(tabs(&[TAB_B], TAB_B)),
        })
    );
    assert_eq!(dock.detach_surface(MAIN), Some(ROOT));
    assert_eq!(dock.layout(ROOT), Some(&tabs(&[TAB_B], TAB_B)));
}

#[test]
fn placement_rejects_invalid_anchors_and_unrepresentable_ratios_without_reserving() {
    let mut dock = dockspace();
    open_tabs(&mut dock, CHILD, &[TAB_A]);
    let close = dock.request_close(ROOT).unwrap();
    assert!(
        dock.begin_presentation_at(TAB_B, ROOT, DockPlacement::After(TAB_A))
            .is_none()
    );
    assert!(
        dock.begin_presentation_at(MAIN, ROOT, DockPlacement::Before(MAIN))
            .is_none()
    );
    assert!(
        dock.begin_presentation_at(TAB_B, OTHER, DockPlacement::Before(MAIN))
            .is_none()
    );
    for ratio in [0.0, 1.0, f32::INFINITY, f32::NAN, f32::MIN_POSITIVE] {
        assert!(
            dock.begin_presentation_at(
                TAB_B,
                ROOT,
                DockPlacement::Split {
                    anchor: MAIN,
                    edge: DockEdge::Bottom,
                    ratio,
                },
            )
            .is_none()
        );
    }
    assert_eq!(
        dock.resolve_close(&close, CloseDecision::Cancel),
        Some(CloseOutcome::Rejected)
    );

    let frame = dock
        .begin_presentation_at(TAB_B, ROOT, DockPlacement::After(MAIN))
        .unwrap();
    assert!(
        dock.acknowledge(frame, PresentationReceipt::Presented(ROOT))
            .is_some()
    );
    assert_eq!(dock.layout(ROOT), Some(&tabs(&[MAIN, TAB_B], TAB_B)));
}

#[test]
fn split_ratio_edits_clamp_the_addressed_split() {
    let mut dock = dockspace();
    for (surface, anchor, edge) in [
        (TAB_A, MAIN, DockEdge::Right),
        (TAB_B, TAB_A, DockEdge::Top),
    ] {
        let ticket = dock
            .begin_presentation_at(
                surface,
                ROOT,
                DockPlacement::Split {
                    anchor,
                    edge,
                    ratio: 0.25,
                },
            )
            .unwrap();
        assert!(
            dock.acknowledge(ticket, PresentationReceipt::Presented(ROOT))
                .is_some()
        );
    }

    assert!(dock.set_split_ratio(ROOT, &[], -1.0));
    assert!(dock.set_split_ratio(ROOT, &[SplitBranch::Second], 2.0));
    assert!(!dock.set_split_ratio(ROOT, &[SplitBranch::First], 0.5));
    assert!(!dock.set_split_ratio(ROOT, &[], f32::NAN));
    assert!(!dock.set_split_ratio(OTHER, &[], 0.5));

    let pending = dock.begin_presentation(TAB_C, ROOT).unwrap();
    assert!(!dock.set_split_ratio(ROOT, &[], 0.5));
    assert_eq!(dock.cancel_presentation(ROOT), Some(pending));
    assert_eq!(
        dock.layout(ROOT),
        Some(&WorkspaceLayout::Split {
            axis: SplitAxis::Horizontal,
            ratio: 0.05,
            first: Box::new(tabs(&[MAIN], MAIN)),
            second: Box::new(WorkspaceLayout::Split {
                axis: SplitAxis::Vertical,
                ratio: 0.95,
                first: Box::new(tabs(&[TAB_B], TAB_B)),
                second: Box::new(tabs(&[TAB_A], TAB_A)),
            }),
        })
    );
}

#[test]
fn cold_start_prunes_missing_panels_and_recovers_active_tabs() {
    let saved: SavedWorkspaceLayout = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "windows": [
            {"mode": "windowed", "size": [1200, 800], "active": "old-active", "layout": {
                "kind": "split", "axis": "horizontal", "ratio": 0.625,
                "first": {"kind": "split", "axis": "vertical", "ratio": 0.5,
                    "first": {"kind": "tabs", "panels": ["old-tree"], "active": "old-tree"},
                    "second": {"kind": "tabs", "panels": ["editor", "layers"], "active": "layers"}
                },
                "second": {"kind": "split", "axis": "vertical", "ratio": 0.25,
                    "first": {"kind": "tabs", "panels": ["preview", "old-active", "inspector"],
                        "active": "old-active"},
                    "second": {"kind": "tabs", "panels": ["old-notes"]}
                }
            }},
            {"mode": "maximized", "size": [700, 500], "layout": {
                "kind": "tabs", "panels": ["old-files", "inspector-alias"]
            }},
            {"mode": "windowed", "size": [640, 400], "layout": {
                "kind": "tabs", "panels": ["console", "editor"]
            }}
        ]
    }))
    .unwrap();
    let editor = SurfaceId(31);
    let layers = SurfaceId(32);
    let preview = SurfaceId(33);
    let inspector = SurfaceId(34);
    let console = SurfaceId(35);
    let panels = HashMap::from([
        ("editor", editor),
        ("layers", layers),
        ("preview", preview),
        ("inspector", inspector),
        ("inspector-alias", inspector),
        ("console", console),
    ]);
    let mut dock = Dockspace::default();
    let windows = dock
        .restore(&saved, |key| panels.get(key).copied(), &[])
        .unwrap();

    assert_eq!(
        windows.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [ROOT, CHILD]
    );
    assert_eq!(dock.window(console), Some(CHILD));
    assert_eq!(dock.surfaces(CHILD).collect::<Vec<_>>(), [console]);
    assert!(dock.is_admitted(ROOT));
    assert!(!dock.is_admitted(OTHER));
    assert_eq!(
        dock.layout(ROOT),
        Some(&WorkspaceLayout::Split {
            axis: SplitAxis::Horizontal,
            ratio: 0.625,
            first: Box::new(tabs(&[editor, layers], layers)),
            second: Box::new(tabs(&[preview, inspector], preview)),
        })
    );
    assert_eq!(dock.active_surface(ROOT), Some(preview));
    assert_eq!(dock.active_surface(CHILD), Some(console));
    assert_eq!(dock.detach_surface(preview), Some(ROOT));
    assert_eq!(dock.active_surface(ROOT), Some(layers));
    assert_eq!(dock.detach_surface(inspector), Some(ROOT));
    assert_eq!(dock.layout(ROOT), Some(&tabs(&[editor, layers], layers)));
    assert_eq!(
        dock.restore(&saved, |_| panic!("already started"), &[]),
        Err(WorkspaceLayoutError::AlreadyStarted)
    );

    let mut empty = Dockspace::default();
    let windows = empty.restore(&saved, |_| None, &[]).unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].0, ROOT);
    assert!(empty.is_admitted(ROOT));
    assert_eq!(empty.layout(ROOT), Some(&WorkspaceLayout::default()));
    open_tabs(&mut empty, ROOT, &[MAIN]);
    assert_eq!(empty.active_surface(ROOT), Some(MAIN));
}

#[test]
fn cold_start_fits_windows_into_the_nearest_or_primary_monitor() {
    let saved = SavedWorkspaceLayout {
        schema_version: WORKSPACE_LAYOUT_SCHEMA_VERSION,
        windows: [
            ("editor", [2200, 900], Some([-2250, 780])),
            ("preview", [800, 420], Some([2350, 1330])),
            ("console", [600, 300], None),
        ]
        .into_iter()
        .map(|(panel, size, position)| SavedWindowLayout {
            layout: SavedPaneLayout::Tabs {
                panels: vec![panel.to_owned()],
                active: None,
            },
            active: None,
            geometry: WindowGeometry {
                mode: WindowMode::Windowed,
                size,
                position,
            },
        })
        .collect(),
    };
    let monitors = [
        MonitorBounds {
            position: [-1920, -120],
            size: [1920, 1080],
            scale_factor: 1.5,
            primary: false,
        },
        MonitorBounds {
            position: [0, 0],
            size: [2560, 1440],
            scale_factor: 2.0,
            primary: true,
        },
    ];
    let panels = HashMap::from([("editor", MAIN), ("preview", TAB_A), ("console", TAB_B)]);
    let mut dock = Dockspace::default();
    let windows = dock
        .restore(&saved, |key| panels.get(key).copied(), &monitors)
        .unwrap();

    assert_eq!(
        windows
            .iter()
            .map(|(id, geometry)| (*id, geometry.size, geometry.position))
            .collect::<Vec<_>>(),
        [
            (ROOT, [1280, 720], Some([-1920, -120])),
            (CHILD, [800, 420], Some([960, 600])),
            (OTHER, [600, 300], Some([680, 420])),
        ]
    );
}
