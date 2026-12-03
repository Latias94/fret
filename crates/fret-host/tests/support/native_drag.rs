use super::{
    ActiveDrag, Drag, FloatingDropHit, HostApp, HostWindowId, HostedSurface, Mouse, MouseDrag,
    PointerButton, PointerId, SurfaceId, Surfaces, has_active_overlay,
};
use crate::dock::{Dockspace, PresentationOutcome, PresentationReceipt};
use crate::session::driver::suspend_surface;
use fret_core::text::TextLayoutCache;
use fret_core::{
    NodeId, NodeKind, NodeStyle, UiAction, UiTree,
    behaviors::{KeepLifecycle, Layer, LayerKind},
    input::{DragEffect, DragKindId, DragPayload, DragSession, DropTarget, DropZone},
    semantics::{SemanticsFlags, SemanticsNode},
};
use fret_render::Rect;
use winit::keyboard::ModifiersState;

const CHILD: HostWindowId = HostWindowId(2);
const ORIGIN: SurfaceId = SurfaceId::ROOT;
const RECEIVER: SurfaceId = SurfaceId(2);
const KIND: DragKindId = DragKindId(7);

fn surface() -> HostedSurface {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    set_bounds(&mut tree, root);
    HostedSurface::new(tree, Default::default(), Default::default(), root)
}

fn set_bounds(tree: &mut UiTree, node: NodeId) {
    tree.node_mut(node)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 80.0, 40.0))
        .unwrap();
}

fn start(ui: &mut HostedSurface) {
    for (event, point) in [
        (Mouse::Down(PointerButton::Primary), [5.0, 5.0]),
        (Mouse::Move([20.0, 0.0]), [25.0, 5.0]),
    ] {
        let _ = ui.controls.dispatch(
            &mut ui.tree,
            &mut ui.store,
            ui.root,
            event.at(PointerId::Mouse, point),
            Default::default(),
        );
    }
    assert!(ui.tree.drag_session().is_some());
}

fn floating_session() -> (HostedSurface, DragSession) {
    let mut origin = surface();
    origin.set_dock_drag_handle(origin.root, ORIGIN);
    start(&mut origin);
    let session = origin.tree.take_drag_session().unwrap();
    (origin, session)
}

#[test]
fn cross_window_drag_forwards_native_modifier_changes_to_live_session() {
    let mut origin = surface();
    let mut receiver = surface();
    origin
        .tree
        .set_drag_source(origin.root, Some(DragPayload::new(KIND, 42)));
    receiver
        .tree
        .set_drop_target(receiver.root, Some(DropTarget::new(KIND)));
    origin
        .tree
        .set_input_modifiers(super::input_modifiers(ModifiersState::CONTROL.into()));
    start(&mut origin);
    let mut mouse = MouseDrag {
        active: Some(ActiveDrag {
            window: HostWindowId::PRIMARY,
            surface: ORIGIN,
            state: Drag::Transfer(origin.tree.take_drag_session().unwrap()),
        }),
        ..Default::default()
    };
    let mut surfaces = Surfaces::from([(ORIGIN, (origin, KeepLifecycle::Keep))]);
    mouse.set_modifiers(&mut surfaces, ModifiersState::empty().into(), false);
    assert!(mouse.attach_transfer(CHILD, RECEIVER, &mut receiver, [5.0, 5.0]));
    assert_eq!(receiver.tree.input_modifiers(), Default::default());
    assert_eq!(
        receiver.tree.drag_session().unwrap().payload().effect,
        DragEffect::Copy
    );

    surfaces.insert(RECEIVER, (receiver, KeepLifecycle::Keep));
    for (state, focused, expected) in [
        (
            ModifiersState::CONTROL | ModifiersState::ALT,
            true,
            DragEffect::Link,
        ),
        (ModifiersState::empty(), false, DragEffect::Link),
        (ModifiersState::ALT, true, DragEffect::Copy),
        (ModifiersState::empty(), true, DragEffect::Move),
    ] {
        let owner = mouse.set_modifiers(&mut surfaces, state.into(), focused);
        assert_eq!(owner, focused.then_some(CHILD));
        assert_eq!(
            surfaces[&RECEIVER]
                .0
                .tree
                .drag_session()
                .unwrap()
                .payload()
                .effect,
            expected
        );
    }

    let receiver = &mut surfaces.get_mut(&RECEIVER).unwrap().0;
    mouse.active.as_mut().unwrap().state =
        Drag::Transfer(receiver.tree.take_drag_session().unwrap());
    mouse.set_modifiers(
        &mut surfaces,
        (ModifiersState::CONTROL | ModifiersState::ALT).into(),
        true,
    );
    let receiver = &mut surfaces.get_mut(&RECEIVER).unwrap().0;
    assert!(mouse.attach_transfer(CHILD, RECEIVER, receiver, [5.0, 5.0]));
    let response = receiver.controls.dispatch(
        &mut receiver.tree,
        &mut receiver.store,
        receiver.root,
        Mouse::Up(PointerButton::Primary).at(PointerId::Mouse, [5.0, 5.0]),
        Default::default(),
    );
    assert!(response.consumed);
    assert!(receiver.tree.drain_actions().any(|action| matches!(action,
        UiAction::DragDrop { target, payload, .. }
            if target == receiver.root && payload.effect == DragEffect::Link
    )));
    let origin = &mut surfaces.get_mut(&ORIGIN).unwrap().0;
    assert!(origin.tree.drain_actions().any(|action| matches!(action,
        UiAction::DragEnd { payload, .. } if payload.effect == DragEffect::Link
    )));
}

#[test]
fn closing_drag_origin_flushes_cancel_before_destroying_the_surface() {
    use fret_data::{DataStore, parse_blueprint, patch::mount_blueprint};

    #[derive(Default)]
    struct App(Vec<&'static str>);
    impl HostApp for App {
        fn unhandled_action(&mut self, id: SurfaceId, action: UiAction) {
            assert_eq!(id, ORIGIN);
            match action {
                UiAction::DragCancel { .. } => self.0.push("cancel"),
                UiAction::Trigger { .. } => self.0.push("authored cancellation"),
                _ => panic!("unexpected action: {action:?}"),
            }
        }

        fn on_surface_destroyed(&mut self, id: SurfaceId, _: &mut HostedSurface) {
            assert_eq!(id, ORIGIN);
            self.0.push("destroy");
        }
    }

    for attached in [false, true] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mount = mount_blueprint(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"template Main {
                box draggable=#true drag-kind=7 drag-handle=42 on-drag-cancel="test.cancel";
            }"#,
            )
            .unwrap(),
            "Main",
            None,
        )
        .unwrap();
        let root = mount.root();
        let source = tree.children(root)[0];
        set_bounds(&mut tree, source);
        let mut origin = HostedSurface::new(tree, store, Default::default(), root);
        start(&mut origin);
        let mut mouse = MouseDrag {
            active: Some(ActiveDrag {
                window: HostWindowId::PRIMARY,
                surface: ORIGIN,
                state: Drag::Transfer(origin.tree.take_drag_session().unwrap()),
            }),
            ..Default::default()
        };
        let mut receiver = surface();
        receiver
            .tree
            .set_drop_target(receiver.root, Some(DropTarget::new(KIND)));
        if attached {
            assert!(mouse.attach_transfer(CHILD, RECEIVER, &mut receiver, [5.0, 5.0]));
            let response = receiver.controls.dispatch(
                &mut receiver.tree,
                &mut receiver.store,
                receiver.root,
                Mouse::Move([2.0, 0.0]).at(PointerId::Mouse, [7.0, 5.0]),
                Default::default(),
            );
            assert!(response.consumed);
            assert_eq!(
                receiver.tree.drag_over(),
                Some((receiver.root, DropZone::Inside))
            );
        }
        let mut surfaces = Surfaces::from([
            (ORIGIN, (origin, KeepLifecycle::Destroy)),
            (RECEIVER, (receiver, KeepLifecycle::Keep)),
        ]);
        let closing = mouse.take_for_surface(&surfaces, ORIGIN).unwrap();
        assert_eq!(
            closing.window,
            if attached {
                CHILD
            } else {
                HostWindowId::PRIMARY
            }
        );
        assert!(closing.cancel(&mut surfaces).is_some());
        assert!(mouse.active.is_none());
        assert!(surfaces[&RECEIVER].0.tree.drag_session().is_none());
        assert!(surfaces[&RECEIVER].0.tree.drag_over().is_none());
        assert!(surfaces[&ORIGIN].0.tree.has_pending_drag_events());

        let mut app = App::default();
        let mut text = TextLayoutCache::new();
        suspend_surface(
            &mut app,
            &mut Default::default(),
            &mut surfaces,
            (crate::dock::HostWindowId::PRIMARY, ORIGIN),
            &mut text,
        );
        assert_eq!(app.0, ["cancel", "authored cancellation", "destroy"]);
        assert!(!surfaces.contains_key(&ORIGIN));
    }
}

#[test]
fn expired_floating_drag_is_rejected_before_staging_a_presentation() {
    let (mut origin, session) = floating_session();
    let mut mouse = MouseDrag {
        active: Some(ActiveDrag {
            window: CHILD,
            surface: ORIGIN,
            state: Drag::Floating(session),
        }),
        ..Default::default()
    };
    origin.tree.set_drag_source(origin.root, None);
    assert!(mouse.take_live_floating(CHILD).is_none());
    assert!(mouse.active.is_none());
    assert!(matches!(
        origin.tree.drain_actions().next(),
        Some(UiAction::DragCancel { .. })
    ));
}

#[test]
fn floating_drag_preview_and_release_share_dock_guides_and_recheck_clearance() {
    use crate::dock::{
        DockEdge, DockPlacement, DockRect, DropTarget, PointerClearance, PointerPassthroughAck,
        WorkspaceLayout,
    };

    let primary = HostWindowId::PRIMARY;
    let right_panel = SurfaceId(3);
    let container = DockRect::new([0.0; 2], [800.0, 600.0]);
    for (point, expected, obstructed) in [
        ([200.0, 300.0], DropTarget::CenterTab, false),
        ([360.0, 300.0], DropTarget::Split(DockEdge::Right), false),
        ([20.0, 300.0], DropTarget::OuterEdge(DockEdge::Left), false),
        ([200.0, 300.0], DropTarget::CenterTab, true),
    ] {
        let (origin, session) = floating_session();
        let mut surfaces = Surfaces::from([
            (ORIGIN, (origin, KeepLifecycle::Keep)),
            (RECEIVER, (surface(), KeepLifecycle::Keep)),
            (right_panel, (surface(), KeepLifecycle::Keep)),
        ]);
        let mut mouse = MouseDrag {
            active: Some(ActiveDrag {
                window: CHILD,
                surface: ORIGIN,
                state: Drag::Floating(session),
            }),
            ..Default::default()
        };
        let mut dock = Dockspace::default();
        assert!(dock.register(RECEIVER, primary));
        let split = dock
            .begin_presentation_at(
                right_panel,
                primary,
                DockPlacement::Split {
                    anchor: RECEIVER,
                    edge: DockEdge::Right,
                    ratio: 0.5,
                },
            )
            .unwrap();
        dock.acknowledge(split, PresentationReceipt::Presented(primary))
            .unwrap();
        let tear_out = dock.begin_presentation(ORIGIN, CHILD).unwrap();
        dock.acknowledge(tear_out, PresentationReceipt::Presented(CHILD))
            .unwrap();
        assert!(dock.begin_drag(ORIGIN));
        let effect = dock.set_pointer_passthrough(CHILD, true).unwrap();
        assert!(dock.acknowledge_pointer_passthrough(effect, PointerPassthroughAck::Applied));

        let hit = |dock: &Dockspace, point| {
            FloatingDropHit::new(
                dock,
                primary,
                container,
                point,
                container,
                PointerClearance::Unobstructed,
                Some(right_panel),
            )
            .unwrap()
        };
        let first_preview = hit(&dock, [200.0, 300.0]).hover(&mut dock).unwrap();
        let first = *dock.drag_session().unwrap().ghost();
        assert_eq!(first_preview.target, DropTarget::CenterTab);
        assert!(first.visible);
        let mut hit = hit(&dock, point);
        let preview = hit.hover(&mut dock).unwrap();
        let ghost = dock.drag_session().unwrap().ghost();
        assert_eq!(ghost.generation, first.generation);
        assert_eq!(ghost.target, Some(expected));
        assert_eq!(preview.target, expected);
        assert_eq!(Some(preview.bounds), ghost.bounds);
        assert_eq!(preview.pane, hit.viewport.pane);
        assert_eq!(dock.window(ORIGIN), Some(CHILD));
        if obstructed {
            hit.clearance = PointerClearance::Obstructed;
        }
        let ticket = mouse.stage_floating_drop(&mut dock, &mut surfaces, CHILD, ORIGIN, hit);
        assert!(dock.drag_session().is_none());
        assert_eq!(dock.window(ORIGIN), Some(CHILD));
        if obstructed {
            assert!(ticket.is_none());
            assert!(mouse.docking.is_empty());
            continue;
        }
        let ticket = ticket.unwrap();
        assert!(matches!(
            mouse.settle_dock(&mut dock, ticket, true),
            Some((PresentationOutcome::Presented { .. }, _))
        ));
        let layout = dock.layout(primary).unwrap();
        let WorkspaceLayout::Split { first, second, .. } = layout else {
            panic!("existing split must survive")
        };
        let panes = |layout: &WorkspaceLayout| layout.surfaces().collect::<Vec<_>>();
        match expected {
            DropTarget::CenterTab => {
                assert!(
                    matches!(first.as_ref(), WorkspaceLayout::Tabs { surfaces, active: Some(ORIGIN) } if surfaces == &[RECEIVER, ORIGIN])
                );
                assert_eq!(panes(second), [right_panel]);
            }
            DropTarget::Split(_) => {
                assert!(matches!(first.as_ref(), WorkspaceLayout::Split { .. }));
                assert_eq!(panes(first), [RECEIVER, ORIGIN]);
                assert_eq!(panes(second), [right_panel]);
            }
            DropTarget::OuterEdge(_) => {
                assert_eq!(panes(first), [ORIGIN]);
                assert_eq!(panes(second), [RECEIVER, right_panel]);
            }
            DropTarget::Float => unreachable!(),
        }
    }
}

#[test]
fn floating_drag_that_expires_after_staging_leaves_committed_dock_unchanged() {
    use fret_core::semantics::SemanticsFlags;

    for (source_expires, target_expires) in [(false, false), (true, false), (false, true)] {
        let (mut origin, session) = floating_session();
        let mut receiver = surface();
        let mut dock = Dockspace::default();
        let primary = HostWindowId::PRIMARY;
        assert!(dock.register(RECEIVER, primary));
        let first = dock.begin_presentation(ORIGIN, CHILD).unwrap();
        assert!(
            dock.acknowledge(first, PresentationReceipt::Presented(CHILD))
                .is_some()
        );
        let ticket = dock.begin_presentation(ORIGIN, primary).unwrap();
        let destination = receiver
            .tree
            .capture_drop_destination(receiver.root, receiver.root, DropZone::Inside)
            .unwrap();
        let mut mouse = MouseDrag::default();
        mouse.docking.insert(ticket, (session, destination));
        if source_expires {
            origin
                .tree
                .node_mut(origin.root)
                .unwrap()
                .set_semantics(Some(
                    SemanticsNode::default().with(|spec| spec.flags = SemanticsFlags::DISABLED),
                ))
                .unwrap();
        }
        if target_expires {
            receiver.tree.rotate_semantic_ids(receiver.root);
        }
        let expired = source_expires || target_expires;
        assert_eq!(mouse.expired_dock(ticket), expired);
        let (presented, handoffs) = mouse.settle_dock(&mut dock, ticket, true).unwrap();
        assert!(mouse.docking.is_empty());
        assert_eq!(
            dock.window(ORIGIN),
            Some(if expired { CHILD } else { primary })
        );
        if expired {
            assert_eq!(presented, PresentationOutcome::Dropped);
            assert!(handoffs.is_empty());
            assert_eq!(dock.surfaces(primary).collect::<Vec<_>>(), [RECEIVER]);
            assert_eq!(dock.active_surface(CHILD), Some(ORIGIN));
            assert!(matches!(
                origin.tree.drain_actions().next(),
                Some(UiAction::DragCancel { .. })
            ));
            assert!(dock.begin_presentation(ORIGIN, primary).is_some());
        } else {
            assert!(matches!(presented, PresentationOutcome::Presented { .. }));
            assert_eq!(handoffs[0].surface, ORIGIN);
            assert!(matches!(
                origin.tree.drain_actions().next(),
                Some(UiAction::DragEnd { .. })
            ));
        }
    }
}

#[test]
fn ordinary_drag_can_drop_on_the_same_tree_after_moving_windows() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 100.0, 40.0)))
        .unwrap();
    let source = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(source)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 30.0, 40.0)))
        .unwrap();
    tree.node_mut(target)
        .and_then(|mut node| node.set_bounds(Rect::new(40.0, 0.0, 30.0, 40.0)))
        .unwrap();
    tree.append_child(root, source).unwrap();
    tree.append_child(root, target).unwrap();
    let kind = DragKindId(7);
    tree.set_drag_source(source, Some(DragPayload::new(kind, 42)));
    tree.set_drop_target(
        target,
        Some(DropTarget {
            accepts: [kind].into_iter().collect(),
            zones: Default::default(),
            allow_ui_descendant: false,
        }),
    );
    let button = PointerButton::Primary;
    let pointer = PointerId::Mouse;
    let _ = tree.dispatch(
        root,
        Mouse::Down(button).at(pointer, [5.0, 5.0]),
        Default::default(),
    );
    let _ = tree.dispatch(
        root,
        Mouse::Move([45.0, 0.0]).at(pointer, [50.0, 5.0]),
        Default::default(),
    );
    assert!(tree.drag_session().is_some());

    let mut drag = MouseDrag {
        active: Some(ActiveDrag {
            window: HostWindowId::PRIMARY,
            surface: ORIGIN,
            state: Drag::Attached { transferable: true },
        }),
        ..Default::default()
    };
    assert!(drag.rebind(HostWindowId::PRIMARY, CHILD, ORIGIN));
    assert!(drag.take(Some(HostWindowId::PRIMARY)).is_none());
    assert!(drag.attached_to(CHILD));

    let _ = tree.dispatch(
        root,
        Mouse::Up(button).at(pointer, [50.0, 5.0]),
        Default::default(),
    );
    assert!(matches!(
        tree.drain_actions().next(),
        Some(UiAction::DragDrop { source: Some(origin), target: hit, payload, .. })
            if origin == source && hit == target && payload.handles.as_slice() == [42]
    ));
}

#[test]
fn floating_drag_stays_with_its_native_passthrough_window() {
    let surface = SurfaceId(3);
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 80.0, 40.0)))
        .unwrap();
    tree.set_drag_source(root, Some(DragPayload::new(DragKindId::DOCK, surface.0)));
    let _ = tree.dispatch(
        root,
        Mouse::Down(PointerButton::Primary).at(PointerId::Mouse, [5.0, 5.0]),
        Default::default(),
    );
    let _ = tree.dispatch(
        root,
        Mouse::Move([20.0, 0.0]).at(PointerId::Mouse, [25.0, 5.0]),
        Default::default(),
    );
    let session = tree.take_drag_session().unwrap();
    let mut drag = MouseDrag {
        active: Some(ActiveDrag {
            window: CHILD,
            surface,
            state: Drag::Floating(session),
        }),
        ..Default::default()
    };
    assert!(!drag.rebind(CHILD, HostWindowId::PRIMARY, surface));
    assert!(
        matches!(drag.take(Some(CHILD)), Some(ActiveDrag { window: CHILD, surface: id, state: Drag::Floating(_) }) if id == surface)
    );
}

#[test]
fn only_available_overlays_on_the_destination_surface_block_a_native_drag() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let other = tree.spawn(NodeKind::Box, NodeStyle::default());
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let menu = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(other, Layer::new(menu, LayerKind::Menu))
        .unwrap();
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    assert!(!has_active_overlay(&ui));

    let layer = Layer::new(modal, LayerKind::Modal);
    ui.tree.open_layer(root, layer).unwrap();
    assert!(has_active_overlay(&ui));
    let _ = ui.tree.close_layer(modal);

    for (node, flags) in [
        (modal, SemanticsFlags::DISABLED),
        (root, SemanticsFlags::HIDDEN),
    ] {
        ui.tree
            .node_mut(node)
            .and_then(|mut node| {
                node.set_semantics(Some(
                    SemanticsNode::default().with(|semantics| semantics.flags = flags),
                ))
            })
            .unwrap();
        ui.tree.open_layer(root, layer).unwrap();
        assert!(ui.tree.layers().contains(modal));
        assert!(!has_active_overlay(&ui));
        ui.tree
            .node_mut(node)
            .and_then(|mut node| node.set_semantics(None))
            .unwrap();
        assert!(has_active_overlay(&ui));
        let _ = ui.tree.close_layer(modal);
    }
}

#[test]
fn raw_release_only_survives_for_the_drag_it_ended() {
    let mut drag = MouseDrag::default();
    drag.note_release();
    drag.active = Some(ActiveDrag {
        window: HostWindowId::PRIMARY,
        surface: ORIGIN,
        state: Drag::Attached { transferable: true },
    });
    assert!(!drag.released);

    drag.note_release();
    assert!(drag.released);
    assert!(drag.take(Some(CHILD)).is_none());
    assert!(drag.released);
    assert!(drag.take(None).is_some());
    assert!(!drag.released);
}

#[test]
fn first_frame_and_tab_switch_route_pointer_lock_to_the_presented_surface() {
    use super::{InputResponse, drain_actions, finish_presentation};
    use crate::ClipboardService;
    use fret_core::input::PointerCapture;

    #[derive(Default)]
    struct App(Vec<SurfaceId>);
    impl HostApp for App {
        fn on_actions(
            &mut self,
            id: SurfaceId,
            _: &mut HostedSurface,
            _: Option<&fret_core::InputEvent>,
            response: &mut InputResponse,
            _: &mut ClipboardService,
            _: &mut TextLayoutCache,
        ) -> Vec<super::HostCommand> {
            assert_eq!(response.pointer_lock, Some(true));
            self.0.push(id);
            Vec::new()
        }
    }
    struct Window {
        active: Option<SurfaceId>,
        locked: bool,
        tabs: [HostedSurface; 2],
        clipboard: ClipboardService,
        app: App,
    }
    let mut window = Window {
        active: None,
        locked: false,
        tabs: std::array::from_fn(|_| {
            let mut tree = UiTree::new();
            let root = tree.spawn(NodeKind::Box, NodeStyle::default());
            assert!(tree.capture_pointer(PointerCapture {
                id: PointerId::Mouse,
                button: PointerButton::Primary,
                target: root,
                pointer_lock: true,
                cancel_on_escape: true
            }));
            HostedSurface::new(tree, Default::default(), Default::default(), root)
        }),
        clipboard: ClipboardService::default(),
        app: App::default(),
    };
    let mut text = TextLayoutCache::new();
    for surface in [SurfaceId(0), SurfaceId(1)] {
        finish_presentation(
            &mut window,
            |window| {
                // Switching the native tab resets its cursor grab and suspends the old surface.
                window.locked = false;
                if let Some(old) = window.active.replace(surface) {
                    window.tabs[old.0 as usize].suspend();
                }
                true
            },
            |window| {
                window.tabs[window.active?.0 as usize]
                    .tree
                    .take_pointer_lock_request()
            },
            |window, mut response| {
                let active = window.active.unwrap();
                drain_actions(
                    &mut window.app,
                    &mut window.clipboard,
                    (crate::dock::HostWindowId::PRIMARY, active),
                    &mut window.tabs[active.0 as usize],
                    None,
                    &mut response,
                    &mut text,
                );
                window.locked = response.pointer_lock.unwrap();
            },
        );
        assert!(window.locked);
        assert_eq!(window.app.0.last(), Some(&surface));
        assert!(
            window.tabs[surface.0 as usize]
                .tree
                .take_pointer_lock_request()
                .is_none()
        );
    }
    assert_eq!(window.app.0, [SurfaceId(0), SurfaceId(1)]);
}
