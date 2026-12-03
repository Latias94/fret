use fret_dock::{
    ActiveDocumentPane, CloseDecision, CloseOutcome, DockEdge, DockPlacement, DockRect, Dockspace,
    DropTarget, DropViewport, FloatingPane, HandoffPolicy, HostWindowId, MonitorBounds, PaneHit,
    PointerClearance, PointerPassthroughAck, PresentationOutcome, PresentationReceipt,
    PresentationTicket, SavedWorkspaceLayout, SplitAxis, SurfaceId, SurfaceMoveReceipt,
    SurfaceRole, WORKSPACE_LAYOUT_SCHEMA_VERSION, WindowGeometry, WindowMode, WorkspaceLayout,
    resolve_drop_target,
};

const PRIMARY: HostWindowId = HostWindowId::PRIMARY;
const NATIVE: HostWindowId = HostWindowId(2);
const DOC: SurfaceId = SurfaceId::ROOT;
const SECOND: SurfaceId = SurfaceId(2);
const TOOL: SurfaceId = SurfaceId(3);
const EXTRA: SurfaceId = SurfaceId(4);
const CLEAR: PointerClearance = PointerClearance::Unobstructed;
const CONTAINER: DockRect = DockRect::new([0.0, 0.0], [800.0, 600.0]);
const PANE: DockRect = DockRect::new([200.0, 150.0], [400.0, 300.0]);
const FLOAT: DockRect = DockRect::new([400.0, 250.0], [250.0, 200.0]);

fn dockspace() -> Dockspace {
    let mut dock = Dockspace::default();
    assert!(dock.register(DOC, PRIMARY));
    dock
}

fn viewport(window: HostWindowId, anchor: Option<SurfaceId>) -> DropViewport {
    DropViewport {
        window,
        container: CONTAINER,
        pane: anchor.map(|anchor| PaneHit {
            anchor,
            bounds: PANE,
        }),
        floating_bounds: FLOAT,
    }
}

fn present(dock: &mut Dockspace, ticket: PresentationTicket) -> Vec<SurfaceMoveReceipt> {
    let (outcome, handoffs) = dock
        .acknowledge_with_handoffs(ticket, PresentationReceipt::Presented(ticket.target()))
        .unwrap();
    assert!(matches!(outcome, PresentationOutcome::Presented { .. }));
    handoffs
}

fn place(dock: &mut Dockspace, surface: SurfaceId, window: HostWindowId, placement: DockPlacement) {
    let ticket = dock
        .begin_presentation_at(surface, window, placement)
        .unwrap();
    present(dock, ticket);
}

fn float(bounds: DockRect) -> DockPlacement {
    DockPlacement::ContainedFloating {
        bounds,
        container: CONTAINER,
    }
}

fn floats(dock: &Dockspace, window: HostWindowId) -> &[FloatingPane] {
    let Some(WorkspaceLayout::ContainedFloating { floating, .. }) = dock.layout(window) else {
        panic!("expected contained floating panes");
    };
    floating
}

#[test]
fn l01_center_merge_appends_to_the_hit_pane_and_selects_the_incoming_tab() {
    let mut dock = dockspace();
    place(&mut dock, SECOND, PRIMARY, DockPlacement::Tab);
    place(
        &mut dock,
        TOOL,
        PRIMARY,
        DockPlacement::Split {
            anchor: DOC,
            edge: DockEdge::Right,
            ratio: 0.5,
        },
    );
    place(&mut dock, EXTRA, NATIVE, DockPlacement::Tab);
    assert!(dock.begin_drag(EXTRA));
    let hit = viewport(PRIMARY, Some(DOC));
    let ghost = dock.hover_drag([400.0, 300.0], hit, CLEAR).unwrap();
    assert_eq!(ghost.target, Some(DropTarget::CenterTab));
    assert_eq!(ghost.bounds, Some(PANE));
    let ticket = dock.drop_drag([400.0, 300.0], hit, CLEAR).unwrap();
    assert_eq!(dock.active_surface(PRIMARY), Some(TOOL));
    assert_eq!(dock.window(EXTRA), Some(NATIVE));
    present(&mut dock, ticket);
    assert_eq!(
        dock.active_pane(PRIMARY),
        Some(&WorkspaceLayout::Tabs {
            surfaces: vec![DOC, SECOND, EXTRA],
            active: Some(EXTRA),
        })
    );
    assert_eq!(
        dock.surfaces(PRIMARY).collect::<Vec<_>>(),
        [DOC, SECOND, EXTRA, TOOL]
    );
}

#[test]
fn l02_guides_apply_all_inner_splits_and_split_the_docked_root_at_each_outer_edge() {
    use DockEdge::{Bottom, Left, Right, Top};

    for (edge, inner, outer, axis, before) in [
        (
            Left,
            [210.0, 300.0],
            [15.0, 300.0],
            SplitAxis::Horizontal,
            true,
        ),
        (
            Right,
            [590.0, 300.0],
            [785.0, 300.0],
            SplitAxis::Horizontal,
            false,
        ),
        (
            Top,
            [400.0, 160.0],
            [400.0, 15.0],
            SplitAxis::Vertical,
            true,
        ),
        (
            Bottom,
            [400.0, 440.0],
            [400.0, 585.0],
            SplitAxis::Vertical,
            false,
        ),
    ] {
        let mut dock = dockspace();
        let hit = viewport(PRIMARY, Some(DOC));
        place(&mut dock, SECOND, NATIVE, DockPlacement::Tab);
        assert!(dock.begin_drag(SECOND));
        assert_eq!(
            dock.hover_drag(inner, hit, CLEAR).unwrap().target,
            Some(DropTarget::Split(edge))
        );
        let ticket = dock.drop_drag(inner, hit, CLEAR).unwrap();
        present(&mut dock, ticket);
        let inner_layout = dock.layout(PRIMARY).unwrap().clone();
        let WorkspaceLayout::Split {
            axis: actual_axis,
            ratio,
            ..
        } = inner_layout
        else {
            panic!("expected inner split");
        };
        assert_eq!((actual_axis, ratio), (axis, 0.5));
        assert_eq!(
            dock.surfaces(PRIMARY).next(),
            Some(if before { SECOND } else { DOC })
        );

        place(&mut dock, TOOL, NATIVE, DockPlacement::Tab);
        assert!(dock.begin_drag(TOOL));
        assert_eq!(
            dock.hover_drag(outer, hit, CLEAR).unwrap().target,
            Some(DropTarget::OuterEdge(edge))
        );
        let ticket = dock.drop_drag(outer, hit, CLEAR).unwrap();
        present(&mut dock, ticket);
        let Some(WorkspaceLayout::Split {
            axis: actual_axis,
            ratio,
            first,
            second,
        }) = dock.layout(PRIMARY)
        else {
            panic!("expected outer split");
        };
        let (inserted, retained, expected_ratio) = if before {
            (first, second, 0.25)
        } else {
            (second, first, 0.75)
        };
        assert_eq!((*actual_axis, *ratio), (axis, expected_ratio));
        assert_eq!(retained.as_ref(), &inner_layout);
        assert_eq!(inserted.surfaces().collect::<Vec<_>>(), [TOOL]);
    }

    let resolve =
        |point, pane, previous| resolve_drop_target(point, CONTAINER, pane, CLEAR, previous);
    let left = Some(DropTarget::Split(Left));
    let center = Some(DropTarget::CenterTab);
    let outer = Some(DropTarget::OuterEdge(Left));
    assert_eq!(resolve([298.0, 300.0], Some(PANE), center), center);
    assert_eq!(resolve([302.0, 300.0], Some(PANE), left), left);
    assert_eq!(resolve([280.0, 300.0], Some(PANE), center), left);
    assert_eq!(resolve([320.0, 300.0], Some(PANE), left), center);
    assert_eq!(resolve([79.0, 300.0], Some(CONTAINER), left), left);
    assert_eq!(resolve([81.0, 300.0], Some(CONTAINER), outer), outer);
    assert_eq!(resolve([40.0, 300.0], Some(CONTAINER), left), outer);
    assert_eq!(resolve([120.0, 300.0], Some(CONTAINER), outer), left);
    assert_eq!(resolve([f32::NAN, 300.0], Some(PANE), center), None);
}

#[test]
fn l03_contained_panes_move_resize_raise_and_dock_back() {
    let mut dock = dockspace();
    place(&mut dock, TOOL, PRIMARY, DockPlacement::Tab);
    assert!(dock.begin_drag(TOOL));
    let vacant = viewport(PRIMARY, None);
    let preview = dock.hover_drag([400.0, 300.0], vacant, CLEAR).unwrap();
    assert_eq!(preview.target, Some(DropTarget::Float));
    assert_eq!(preview.bounds, Some(FLOAT));
    let ticket = dock.drop_drag([400.0, 300.0], vacant, CLEAR).unwrap();
    present(&mut dock, ticket);
    place(&mut dock, EXTRA, PRIMARY, float(FLOAT));

    let moved = DockRect::new([550.0, 0.0], FLOAT.size);
    assert_eq!(
        dock.set_contained_bounds(TOOL, DockRect::new([770.0, -30.0], FLOAT.size), CONTAINER),
        Some(moved)
    );
    let resized = DockRect::new([0.0, 0.0], [800.0, 400.0]);
    assert_eq!(
        dock.set_contained_bounds(TOOL, DockRect::new(moved.origin, [990.0, 400.0]), CONTAINER),
        Some(resized)
    );
    assert_eq!(
        dock.set_contained_bounds(TOOL, DockRect::new([0.0; 2], [0.0, 1.0]), CONTAINER),
        None
    );
    assert_eq!(floats(&dock, PRIMARY)[0].bounds, resized);
    assert!(dock.raise_contained(TOOL));
    assert_eq!(
        floats(&dock, PRIMARY)[1].layout.surfaces().next(),
        Some(TOOL)
    );
    assert_eq!(dock.active_surface(PRIMARY), Some(EXTRA));

    place(
        &mut dock,
        TOOL,
        PRIMARY,
        DockPlacement::Split {
            anchor: DOC,
            edge: DockEdge::Bottom,
            ratio: 0.25,
        },
    );
    assert_eq!(floats(&dock, PRIMARY).len(), 1);
    place(
        &mut dock,
        EXTRA,
        PRIMARY,
        DockPlacement::CenterTab { anchor: TOOL },
    );
    assert!(matches!(
        dock.layout(PRIMARY),
        Some(WorkspaceLayout::Split {
            axis: SplitAxis::Vertical,
            ..
        })
    ));
    assert_eq!(
        dock.active_pane(PRIMARY)
            .unwrap()
            .surfaces()
            .collect::<Vec<_>>(),
        [TOOL, EXTRA]
    );
}

#[test]
fn l04_native_tear_out_and_dock_back_wait_for_exact_receipts() {
    let mut dock = dockspace();
    place(&mut dock, SECOND, PRIMARY, float(FLOAT));
    assert!(dock.begin_drag(SECOND));
    let tear_out = dock.tear_out_drag(NATIVE).unwrap();
    assert!(!dock.is_admitted(NATIVE));
    assert_eq!(dock.window(SECOND), Some(PRIMARY));
    assert_eq!(
        dock.acknowledge(tear_out, PresentationReceipt::Presented(PRIMARY)),
        None
    );
    present(&mut dock, tear_out);
    assert!(dock.is_admitted(NATIVE));
    assert_eq!(dock.window(SECOND), Some(NATIVE));
    assert_eq!(dock.pending_handoffs(tear_out).next(), None);

    let hit = viewport(PRIMARY, Some(DOC));
    let enable = dock.set_pointer_passthrough(NATIVE, true).unwrap();
    assert!(dock.begin_drag(SECOND));
    assert!(!dock.hover_drag([400.0, 300.0], hit, CLEAR).unwrap().visible);
    assert!(dock.acknowledge_pointer_passthrough(enable, PointerPassthroughAck::Applied));
    assert!(dock.hover_drag([400.0, 300.0], hit, CLEAR).unwrap().visible);
    let back = dock.drop_drag([400.0, 300.0], hit, CLEAR).unwrap();
    assert_eq!(dock.window(SECOND), Some(NATIVE));
    assert!(dock.begin_retirement(NATIVE).is_none());
    present(&mut dock, back);
    assert_eq!(dock.window(SECOND), Some(PRIMARY));
    assert_eq!(dock.surfaces(NATIVE).next(), None);
}

#[test]
fn resize_clamps_committed_floats_and_pending_placement_without_releasing_the_ticket() {
    let mut dock = dockspace();
    place(&mut dock, TOOL, PRIMARY, float(FLOAT));
    let ticket = dock
        .begin_presentation_at(EXTRA, PRIMARY, float(FLOAT))
        .unwrap();
    let smaller = DockRect::new([0.0, 0.0], [300.0, 180.0]);
    let expected = DockRect::new([50.0, 0.0], [250.0, 180.0]);

    assert!(dock.clamp_contained(PRIMARY, smaller));
    assert_eq!(floats(&dock, PRIMARY)[0].bounds, expected);
    assert_eq!(dock.window(EXTRA), None);
    assert!(dock.begin_presentation(SECOND, PRIMARY).is_none());

    present(&mut dock, ticket);
    assert_eq!(dock.window(EXTRA), Some(PRIMARY));
    assert_eq!(
        floats(&dock, PRIMARY)
            .iter()
            .map(|pane| pane.bounds)
            .collect::<Vec<_>>(),
        [expected, expected]
    );
}

#[test]
fn l05_escape_occlusion_and_rejected_frames_preserve_the_committed_layout() {
    let mut dock = dockspace();
    place(&mut dock, TOOL, NATIVE, DockPlacement::Tab);
    let before = snapshot(&dock);
    let hit = viewport(PRIMARY, Some(DOC));
    let center = [400.0, 300.0];

    assert!(dock.begin_drag(TOOL));
    let first = *dock.hover_drag(center, hit, CLEAR).unwrap();
    let second = *dock.hover_drag([210.0, 300.0], hit, CLEAR).unwrap();
    assert_eq!(first.generation, second.generation);
    assert_ne!(first.bounds, second.bounds);
    for clearance in [PointerClearance::Obstructed, PointerClearance::Unknown] {
        let hidden = dock.hover_drag(center, hit, clearance).unwrap();
        assert_eq!(hidden.generation, first.generation);
        assert!(!hidden.visible);
        assert_eq!((hidden.target, hidden.bounds), (None, None));
    }
    assert!(dock.hover_drag(center, hit, CLEAR).unwrap().visible);
    assert!(dock.cancel_drag());
    assert!(dock.drag_session().is_none());
    assert_eq!(snapshot(&dock), before);

    assert!(dock.begin_drag(TOOL));
    assert!(dock.hover_drag(center, hit, CLEAR).unwrap().visible);
    assert!(
        dock.drop_drag(center, hit, PointerClearance::Obstructed)
            .is_none()
    );
    assert!(dock.drag_session().is_none());
    assert_eq!(snapshot(&dock), before);

    assert!(dock.begin_drag(TOOL));
    let rejected = dock.drop_drag(center, hit, CLEAR).unwrap();
    assert_eq!(
        dock.acknowledge_with_handoffs(rejected, PresentationReceipt::Dropped(PRIMARY)),
        Some((PresentationOutcome::Dropped, vec![]))
    );
    assert!(dock.drag_session().is_none());
    assert_eq!(dock.window(TOOL), Some(NATIVE));
    assert_eq!(snapshot(&dock), before);
    assert!(dock.begin_drag(TOOL));
}

#[test]
fn l06_deferred_close_captures_contained_tabs_and_retirement_waits_for_native_ack() {
    let mut dock = dockspace();
    place(&mut dock, TOOL, NATIVE, float(FLOAT));
    assert!(dock.begin_retirement(NATIVE).is_none());
    let plan = dock.request_close(NATIVE).unwrap();
    assert_eq!(plan.surfaces(), [TOOL]);
    assert_eq!(dock.resolve_close(&plan, CloseDecision::Defer), None);
    assert!(dock.request_close(NATIVE).is_none());
    assert_eq!(
        dock.resolve_close(&plan, CloseDecision::Cancel),
        Some(CloseOutcome::Rejected)
    );
    assert_eq!(dock.window(TOOL), Some(NATIVE));
    assert!(dock.begin_drag(TOOL));

    let approval = dock.request_close(NATIVE).unwrap();
    let effect = dock.set_pointer_passthrough(NATIVE, true).unwrap();
    assert_eq!(dock.resolve_close(&plan, CloseDecision::Allow), None);
    assert_eq!(
        dock.resolve_close(&approval, CloseDecision::Allow),
        Some(CloseOutcome::Approved(vec![TOOL]))
    );
    assert!(dock.drag_session().is_none());
    assert_eq!(dock.window(TOOL), None);
    assert!(dock.begin_retirement(NATIVE).is_none());
    assert!(dock.acknowledge_pointer_passthrough(effect, PointerPassthroughAck::Applied));
    let retirement = dock.begin_retirement(NATIVE).unwrap();
    assert!(dock.acknowledge_retirement(retirement));
    assert!(dock.layout(NATIVE).is_none());
    assert!(!dock.acknowledge_retirement(retirement));
}

fn key(surface: SurfaceId) -> Option<&'static str> {
    match surface {
        DOC => Some("document"),
        SECOND => Some("second"),
        TOOL => Some("tool"),
        EXTRA => Some("extra"),
        _ => None,
    }
}

fn snapshot(dock: &Dockspace) -> SavedWorkspaceLayout {
    dock.snapshot(key, |window| WindowGeometry {
        mode: WindowMode::Windowed,
        size: [800, 600],
        position: Some(if window == PRIMARY {
            [0, 0]
        } else {
            [3000, 2000]
        }),
    })
}

#[test]
fn l07_versioned_layout_round_trips_and_recovers_from_a_disconnected_monitor() {
    let mut dock = dockspace();
    place(
        &mut dock,
        SECOND,
        PRIMARY,
        DockPlacement::OuterEdge {
            edge: DockEdge::Left,
            ratio: 0.25,
        },
    );
    place(&mut dock, TOOL, PRIMARY, float(FLOAT));
    place(&mut dock, EXTRA, NATIVE, float(FLOAT));
    let saved = snapshot(&dock);
    assert_eq!(saved.schema_version, WORKSPACE_LAYOUT_SCHEMA_VERSION);
    let encoded = serde_json::to_string(&saved).unwrap();
    let decoded: SavedWorkspaceLayout = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, saved);

    let resolve = |name: &str| {
        [DOC, SECOND, TOOL, EXTRA]
            .into_iter()
            .find(|&surface| key(surface) == Some(name))
    };
    let mut restored = Dockspace::default();
    restored.restore(&decoded, resolve, &[]).unwrap();
    assert_eq!(restored.layout(PRIMARY), dock.layout(PRIMARY));
    assert_eq!(restored.layout(NATIVE), dock.layout(NATIVE));
    assert_eq!(snapshot(&restored), saved);

    let monitor = MonitorBounds {
        position: [0, 0],
        size: [1280, 960],
        scale_factor: 2.0,
        primary: true,
    };
    let mut recovered = Dockspace::default();
    let windows = recovered.restore(&decoded, resolve, &[monitor]).unwrap();
    assert_eq!(
        windows[1],
        (
            NATIVE,
            WindowGeometry {
                mode: WindowMode::Windowed,
                size: [640, 480],
                position: Some([0, 0])
            }
        )
    );
    assert_eq!(
        floats(&recovered, NATIVE)[0].bounds,
        DockRect::new([390.0, 250.0], FLOAT.size)
    );
    assert_eq!(recovered.window(EXTRA), Some(NATIVE));
}

#[test]
fn l08_document_context_and_retained_edit_state_follow_exact_handoffs() {
    let mut dock = dockspace();
    place(&mut dock, SECOND, PRIMARY, DockPlacement::Tab);
    place(&mut dock, TOOL, PRIMARY, DockPlacement::Tab);
    assert!(dock.set_surface_role(TOOL, SurfaceRole::Utility));
    let context = |window, surface| Some(ActiveDocumentPane { window, surface });
    assert_eq!(dock.active_document_context(), context(PRIMARY, SECOND));
    place(&mut dock, TOOL, NATIVE, DockPlacement::Tab);
    assert!(dock.activate(NATIVE, TOOL));
    assert_eq!(dock.active_document_context(), context(PRIMARY, SECOND));

    let mut retained =
        std::collections::HashMap::from([(SECOND, (72.0, "draft", 8, "編集中", PRIMARY))]);
    let ticket = dock
        .begin_presentation_at(SECOND, PRIMARY, float(FLOAT))
        .unwrap();
    let within = SurfaceMoveReceipt {
        surface: SECOND,
        source: PRIMARY,
        target: PRIMARY,
        policy: HandoffPolicy::KeepComposition,
    };
    assert_eq!(present(&mut dock, ticket), [within]);
    assert_eq!(
        retained[&within.surface],
        (72.0, "draft", 8, "編集中", PRIMARY)
    );

    let ticket = dock.begin_presentation(SECOND, NATIVE).unwrap();
    let across = SurfaceMoveReceipt {
        surface: SECOND,
        source: PRIMARY,
        target: NATIVE,
        policy: HandoffPolicy::TransferComposition,
    };
    assert_eq!(dock.pending_handoffs(ticket).collect::<Vec<_>>(), [across]);
    assert_eq!(dock.active_document_context(), context(PRIMARY, SECOND));
    for receipt in present(&mut dock, ticket) {
        assert_eq!(receipt, across);
        if receipt.policy == HandoffPolicy::TransferComposition {
            retained.get_mut(&receipt.surface).unwrap().4 = receipt.target;
        }
    }
    assert_eq!(retained[&SECOND], (72.0, "draft", 8, "編集中", NATIVE));
    assert!(dock.activate(NATIVE, TOOL));
    assert_eq!(dock.active_document_context(), context(NATIVE, SECOND));
    assert_eq!(dock.detach_surface(SECOND), Some(NATIVE));
    assert_eq!(dock.active_document_context(), context(PRIMARY, DOC));
}
