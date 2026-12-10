use super::{
    ActiveDrag, Drag, HostApp, HostWindowId, HostedSurface, Mouse, MouseDrag, PointerButton,
    PointerId, SurfaceId, Surfaces, has_active_overlay, native_mouse_event,
};
use crate::session::driver::suspend_surface;
use crate::session::window::SurfaceCoordinates;
use fret_core::text::TextLayoutCache;
use fret_core::{
    NodeId, NodeKind, NodeStyle, UiAction, UiTree,
    behaviors::{KeepLifecycle, Layer, LayerKind},
    input::{DragEffect, DragKindId, DragPayload, DropTarget, DropZone},
    semantics::{SemanticsFlags, SemanticsNode},
};
use fret_render::Rect;
use winit::dpi::PhysicalPosition;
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

#[test]
fn mouse_release_after_cursor_left_does_not_click_at_the_last_in_window_point() {
    let mut ui = surface();
    let root = ui.root;
    let button = ui.tree.spawn(NodeKind::Box, NodeStyle::default());
    ui.tree.append_child(root, button).unwrap();
    set_bounds(&mut ui.tree, button);
    ui.tree
        .set_click_action(button, Some(fret_core::ActionId(1)));
    let mapping = SurfaceCoordinates::new([80, 40], 1.0, 1.0).mapping();
    let cursor = Some(PhysicalPosition::new(2.0, 2.0));
    let pointer = PointerId::Mouse;
    let down = native_mouse_event(
        Mouse::Down(PointerButton::Primary),
        mapping,
        cursor,
        false,
        true,
    )
    .unwrap();
    let _ = ui.tree.dispatch(root, down, Default::default());
    let moved = native_mouse_event(
        Mouse::Move([-1.0, -1.0]),
        mapping,
        Some(PhysicalPosition::new(1.0, 1.0)),
        false,
        true,
    )
    .unwrap();
    let _ = ui.tree.dispatch(root, moved, Default::default());
    assert_eq!(ui.tree.pointer_capture(pointer).unwrap().target, button);
    let _ = ui.tree.dispatch(
        root,
        fret_core::InputEvent::PointerLeave { id: pointer },
        Default::default(),
    );

    let release = native_mouse_event(
        Mouse::Up(PointerButton::Primary),
        mapping,
        Some(PhysicalPosition::new(1.0, 1.0)),
        true,
        true,
    )
    .unwrap();
    let _ = ui.tree.dispatch(root, release, Default::default());
    assert!(ui.tree.pointer_capture(pointer).is_none());
    assert!(ui.tree.pending_actions().is_empty());
}

#[test]
fn captured_native_mouse_keeps_finite_positions_outside_the_client() {
    let mapping = SurfaceCoordinates::new([80, 40], 2.0, 1.0).mapping();
    let cursor = Some(PhysicalPosition::new(-24.0, 54.0));
    let up = Mouse::Up(PointerButton::Primary);
    assert!(matches!(
        native_mouse_event(up, mapping, cursor, true, true),
        Some(fret_core::InputEvent::PointerUp {
            point: [-12.0, 27.0],
            ..
        })
    ));
    assert!(matches!(
        native_mouse_event(Mouse::Move([-3.0, 2.0]), mapping, cursor, true, true),
        Some(fret_core::InputEvent::PointerMove {
            point: [-12.0, 27.0],
            delta: [-3.0, 2.0],
            ..
        })
    ));
    assert!(
        native_mouse_event(
            Mouse::Down(PointerButton::Primary),
            mapping,
            cursor,
            true,
            true
        )
        .is_none()
    );
    assert!(matches!(
        native_mouse_event(up, mapping, cursor, true, false),
        Some(fret_core::InputEvent::PointerUp { point, .. }) if point.iter().all(|axis| axis.is_nan())
    ));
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
    let mut surfaces = Surfaces::from([(ORIGIN, (Box::new(origin), KeepLifecycle::Keep))]);
    mouse.set_modifiers(&mut surfaces, ModifiersState::empty().into(), false);
    assert!(mouse.attach_transfer(CHILD, RECEIVER, &mut receiver, [5.0, 5.0]));
    assert_eq!(receiver.tree.input_modifiers(), Default::default());
    assert_eq!(
        receiver.tree.drag_session().unwrap().payload().effect,
        DragEffect::Copy
    );

    surfaces.insert(RECEIVER, (Box::new(receiver), KeepLifecycle::Keep));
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
fn pane_drag_transfer_clears_origin_hover_and_delivers_drag_end() {
    let mut origin = surface();
    let root = origin.root;
    let pointer = PointerId::Mouse;
    origin
        .tree
        .set_drag_source(root, Some(DragPayload::new(KIND, 42)));
    let _ = origin.tree.dispatch(
        root,
        Mouse::Move([0.0, 0.0]).at(pointer, [5.0, 5.0]),
        Default::default(),
    );
    start(&mut origin);
    let mut surfaces = Surfaces::from([(ORIGIN, (Box::new(origin), KeepLifecycle::Keep))]);
    let attached = ActiveDrag {
        window: HostWindowId::PRIMARY,
        surface: ORIGIN,
        state: Drag::Attached { transferable: true },
    };
    assert!(surfaces[&ORIGIN].0.tree.pointer_hovers(pointer, root));
    let session = attached.detach(&mut surfaces).unwrap();
    let mut mouse = MouseDrag {
        active: Some(ActiveDrag {
            state: Drag::Transfer(session),
            ..attached
        }),
        ..Default::default()
    };
    let mut receiver = surface();
    receiver
        .tree
        .set_drop_target(receiver.root, Some(DropTarget::new(KIND)));
    assert!(mouse.attach_transfer(HostWindowId::PRIMARY, RECEIVER, &mut receiver, [5.0, 5.0]));

    let origin = &mut surfaces.get_mut(&ORIGIN).unwrap().0;
    assert!(
        !origin.tree.pointer_hovers(pointer, root),
        "the previous pane still has mouse hover"
    );
    origin.tree.reconcile_pointer_hover(root);
    assert_eq!(origin.tree.pointer_hit_in(root, pointer), None);
    assert!(!origin.tree.pointer_hovers(pointer, root));

    let _ = receiver.tree.dispatch(
        receiver.root,
        Mouse::Up(PointerButton::Primary).at(pointer, [5.0, 5.0]),
        Default::default(),
    );
    assert!(receiver.tree.drain_actions().any(|action| matches!(action,
        UiAction::DragDrop { target, .. } if target == receiver.root
    )));
    origin.tree.flush_drag_events();
    let completions: Vec<_> = origin
        .tree
        .drain_actions()
        .filter(|action| {
            matches!(
                action,
                UiAction::DragEnd { .. } | UiAction::DragCancel { .. }
            )
        })
        .collect();
    assert!(
        matches!(completions.as_slice(), [UiAction::DragEnd { source, destination, .. }]
        if *source == root && destination.target == receiver.root && destination.is_valid_in(&receiver.tree))
    );
}

#[test]
fn pane_drag_end_and_cancel_sync_window_modifiers_to_active_pane() {
    for complete_drop in [true, false] {
        let mut origin = surface();
        let root = origin.root;
        origin
            .tree
            .set_drag_source(root, Some(DragPayload::new(KIND, 42)));
        let held = super::input_modifiers(ModifiersState::CONTROL.into());
        origin.tree.set_input_modifiers(held);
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
        assert!(mouse.attach_transfer(HostWindowId::PRIMARY, RECEIVER, &mut receiver, [5.0, 5.0]));
        let mut surfaces = Surfaces::from([
            (ORIGIN, (Box::new(origin), KeepLifecycle::Keep)),
            (RECEIVER, (Box::new(receiver), KeepLifecycle::Keep)),
        ]);
        let latest = ModifiersState::empty().into();
        assert_eq!(
            mouse.set_modifiers(&mut surfaces, latest, true),
            Some(HostWindowId::PRIMARY)
        );
        assert_eq!(
            surfaces[&RECEIVER].0.tree.input_modifiers(),
            Default::default()
        );
        assert_eq!(surfaces[&ORIGIN].0.tree.input_modifiers(), held);

        if complete_drop {
            let receiver = &mut surfaces.get_mut(&RECEIVER).unwrap().0;
            let _ = receiver.tree.dispatch(
                receiver.root,
                Mouse::Up(PointerButton::Primary).at(PointerId::Mouse, [5.0, 5.0]),
                Default::default(),
            );
        }
        let active = mouse.take(None).unwrap();
        assert!(
            active
                .cancel(&mut surfaces, Some((ORIGIN, latest)))
                .is_some()
        );
        assert!(surfaces[&RECEIVER].0.tree.drag_session().is_none());
        assert_eq!(
            surfaces[&ORIGIN].0.tree.input_modifiers(),
            Default::default(),
            "active pane has stale modifiers after drag settlement (drop: {complete_drop})"
        );
    }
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
                r#"
                @fret(1)

                action test_cancel() = "test.cancel"
                template Main {
                    box {
                        draggable: true
                        drag-kind: 7
                        drag-handle: 42
                        on drag_cancel => emit test_cancel()
                    }
                }
                "#,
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
            (ORIGIN, (Box::new(origin), KeepLifecycle::Destroy)),
            (RECEIVER, (Box::new(receiver), KeepLifecycle::Keep)),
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
        assert!(closing.cancel(&mut surfaces, None).is_some());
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
            (crate::HostWindowId::PRIMARY, ORIGIN),
            &mut text,
        );
        assert_eq!(app.0, ["cancel", "authored cancellation", "destroy"]);
        assert!(!surfaces.contains_key(&ORIGIN));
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

    let session = tree.take_drag_session().unwrap();
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let mut drag = MouseDrag {
        active: Some(ActiveDrag {
            window: HostWindowId::PRIMARY,
            surface: ORIGIN,
            state: Drag::Transfer(session),
        }),
        ..Default::default()
    };
    assert!(drag.attach_transfer(CHILD, ORIGIN, &mut ui, [50.0, 5.0]));
    assert!(drag.take(Some(HostWindowId::PRIMARY)).is_none());
    assert!(drag.attached_to(CHILD));

    let _ = ui.tree.dispatch(
        root,
        Mouse::Up(button).at(pointer, [50.0, 5.0]),
        Default::default(),
    );
    assert!(matches!(
        ui.tree.drain_actions().find(|action| matches!(action, UiAction::DragDrop { .. })),
        Some(UiAction::DragDrop { source: Some(origin), target: hit, payload, .. })
            if origin == source && hit == target && payload.handles.as_slice() == [42]
    ));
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

#[cfg(feature = "backend-cpu")]
impl crate::session::driver::Driver<()> {
    pub(in crate::session) fn native_drag_across_panes(
        events: &dyn winit::event_loop::ActiveEventLoop,
        proxy: &crate::session::HostEventProxy,
    ) {
        use crate::session::driver::Driver;
        use dockspace::{Axis, DockLayout, DockNode, ItemId};
        use fret_core::{InputEvent, behaviors::PlacementTarget, layout::Length};
        use fret_dockspace::PointerClearance;
        use winit::event::{ElementState, WindowEvent};

        const PRIMARY: HostWindowId = HostWindowId::PRIMARY;
        #[derive(Default)]
        struct App {
            clearance: Vec<(SurfaceId, [f32; 2])>,
            releases: Vec<(SurfaceId, [f32; 2])>,
            drops: Vec<SurfaceId>,
        }
        impl HostApp for App {
            fn pointer_clearance(
                &mut self,
                id: SurfaceId,
                _: &HostedSurface,
                point: [f32; 2],
            ) -> PointerClearance {
                self.clearance.push((id, point));
                PointerClearance::Unobstructed
            }

            fn intercept_input(
                &mut self,
                id: SurfaceId,
                _: &mut HostedSurface,
                event: &InputEvent,
            ) -> bool {
                if let InputEvent::PointerUp { point, .. } = *event {
                    self.releases.push((id, point));
                }
                false
            }

            fn unhandled_action(&mut self, id: SurfaceId, action: UiAction) {
                if let UiAction::DragDrop { payload, .. } = action {
                    assert_eq!(payload.handles.as_slice(), [42]);
                    self.drops.push(id);
                }
            }

            fn on_error(&mut self, window: HostWindowId, error: &str) {
                panic!("{window:?}: {error}");
            }
        }

        let mut origin = surface();
        let mut receiver = surface();
        for ui in [&mut origin, &mut receiver] {
            ui.tree
                .node_mut(ui.root)
                .unwrap()
                .edit_style(|style| {
                    style.width = Length::Percent(100.0);
                    style.height = Length::Percent(100.0);
                })
                .unwrap();
        }
        origin
            .tree
            .set_drag_source(origin.root, Some(DragPayload::new(KIND, 42)));
        receiver
            .tree
            .set_drop_target(receiver.root, Some(DropTarget::new(KIND)));
        let mut session = Driver::<App>::native_test_session(origin);
        assert!(session.add_tab(RECEIVER, receiver, KeepLifecycle::Keep));
        let split = DockNode::equal_split(
            Axis::Horizontal,
            [ORIGIN, RECEIVER].map(|surface| DockNode::pane(ItemId::new(surface.0))),
        )
        .unwrap();
        session.set_dockspace(DockLayout::single(split)).unwrap();
        let mut driver = Driver::open_native_test_window(session, App::default(), events, proxy);
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        let pane_origin = |surface| {
            let bounds = driver
                .session
                .dock
                .as_ref()
                .unwrap()
                .placement(surface)
                .unwrap()
                .layout_bounds;
            [bounds.x, bounds.y]
        };
        let [[ox, oy], [rx, ry]] = [ORIGIN, RECEIVER].map(pane_origin);
        let mapping = driver.session.windows[&PRIMARY].input_mapping();
        let cursor = |point| {
            let [x, y] = mapping.physical_point(point);
            PhysicalPosition::new(f64::from(x), f64::from(y))
        };
        let destination = Some((PRIMARY, cursor([rx + 24.0, ry + 16.0])));
        let ui = &mut driver.session.surfaces.get_mut(&ORIGIN).unwrap().0;
        let modal = ui.tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(60.0);
            }),
        );
        let mut layer = Layer::new(modal, LayerKind::Modal);
        layer.placement_target = Some(PlacementTarget::ViewportCenter);
        ui.tree.open_layer(ui.root, layer).unwrap();
        ui.tree
            .set_drag_source(modal, Some(DragPayload::new(KIND, 42)));
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        let bounds = driver.session.surfaces[&ORIGIN]
            .0
            .tree
            .visual_bounds(modal)
            .unwrap();
        driver.native_test_move(events, [ox + bounds.x + 5.0, oy + bounds.y + 20.0]);
        driver.native_test_button(events, ElementState::Pressed);
        driver.native_test_move(events, [ox + bounds.x + 25.0, oy + bounds.y + 20.0]);
        assert!(driver.session.drag.attached_at(PRIMARY, ORIGIN));
        let drag = driver.session.surfaces[&ORIGIN]
            .0
            .tree
            .drag_session()
            .unwrap();
        assert!(drag.is_live());
        assert_eq!(drag.source(), modal);

        driver.app.clearance.clear();
        driver.route_transfer(events, Mouse::Move([20.0, 0.0]), destination);
        assert!(!driver.session.drag.attached_at(PRIMARY, RECEIVER));
        assert!(
            driver.session.surfaces[&RECEIVER]
                .0
                .tree
                .drag_session()
                .is_none()
        );
        assert!(driver.app.clearance.is_empty());
        assert!(driver.app.drops.is_empty());
        let drag = driver.session.drag.active.as_ref().unwrap();
        assert!(drag.session(&driver.session.surfaces).unwrap().is_live());
        driver.cancel_window_drags(events, PRIMARY);
        driver.native_test_button(events, ElementState::Released);
        assert!(driver.session.drag.active.is_none());

        let ui = &mut driver.session.surfaces.get_mut(&ORIGIN).unwrap().0;
        assert!(ui.tree.close_layer(modal));
        driver.native_test_event(
            events,
            PRIMARY,
            WindowEvent::ModifiersChanged(ModifiersState::CONTROL.into()),
        );
        driver.native_test_move(events, [ox + 5.0, oy + 20.0]);
        driver.native_test_button(events, ElementState::Pressed);
        driver.native_test_move(events, [ox + 25.0, oy + 20.0]);
        assert!(driver.session.drag.attached_at(PRIMARY, ORIGIN));
        let ui = &mut driver.session.surfaces.get_mut(&ORIGIN).unwrap().0;
        ui.tree
            .open_layer(ui.root, Layer::new(modal, LayerKind::Popover))
            .unwrap();
        let ui = &driver.session.surfaces[&ORIGIN].0;
        let drag = ui.tree.drag_session().unwrap();
        assert!(drag.is_live());
        assert_eq!(drag.source(), ui.root);
        assert!(ui.tree.pointer_hovers(PointerId::Mouse, ui.root));

        driver.app.clearance.clear();
        driver.app.releases.clear();
        driver.route_transfer(events, Mouse::Move([20.0, 0.0]), destination);
        assert!(driver.session.drag.attached_at(PRIMARY, RECEIVER));
        assert_eq!(driver.session.windows[&PRIMARY].active, Some(ORIGIN));
        let ui = &driver.session.surfaces[&ORIGIN].0;
        assert!(!ui.tree.pointer_hovers(PointerId::Mouse, ui.root));
        assert_eq!(ui.tree.pointer_hit_in(ui.root, PointerId::Mouse), None);
        let receiver_root = driver.session.surfaces[&RECEIVER].0.root;
        assert_eq!(
            driver.session.surfaces[&RECEIVER]
                .0
                .tree
                .drag_over()
                .map(|(node, _)| node),
            Some(receiver_root)
        );

        driver.native_test_event(
            events,
            PRIMARY,
            WindowEvent::ModifiersChanged(ModifiersState::empty().into()),
        );
        assert!(
            driver.session.surfaces[&ORIGIN]
                .0
                .tree
                .input_modifiers()
                .ctrl
        );
        driver.route_transfer(events, Mouse::Up(PointerButton::Primary), destination);
        assert!(driver.session.drag.active.is_none());
        assert!(
            !driver.session.surfaces[&ORIGIN]
                .0
                .tree
                .input_modifiers()
                .ctrl
        );
        assert_eq!(driver.app.drops, [RECEIVER]);
        assert_eq!(driver.app.clearance.len(), 2);
        assert_eq!(driver.app.releases.len(), 1);
        for &(surface, [x, y]) in driver.app.clearance.iter().chain(&driver.app.releases) {
            assert_eq!(surface, RECEIVER);
            assert!(
                (x - 24.0).abs() < 0.01 && (y - 16.0).abs() < 0.01,
                "{x}, {y}"
            );
        }
    }

    pub(in crate::session) fn native_dock_escape(
        events: &dyn winit::event_loop::ActiveEventLoop,
        proxy: &crate::session::HostEventProxy,
    ) {
        use crate::session::{driver::Driver, key::NativeKey};
        use dockspace::{DockLayout, DockNode, ItemId};
        use fret_core::{ActionId, InputEvent, KeyCode};
        use fret_dockspace::SolvedSurface;
        use winit::event::{ElementState, WindowEvent};
        use winit::keyboard::{Key, NamedKey};

        const CLICK: ActionId = ActionId(7);
        const PRIMARY: HostWindowId = HostWindowId::PRIMARY;

        #[derive(Default)]
        struct App {
            tab_point: Option<[f32; 2]>,
            keys: Vec<ElementState>,
            button_events: Vec<ElementState>,
            clicks: usize,
        }
        impl HostApp for App {
            fn dock_presented(&mut self, _: HostWindowId, frame: &SolvedSurface) {
                self.tab_point = frame
                    .tabs()
                    .iter()
                    .find(|tab| tab.item == Some(ItemId::new(ORIGIN.0)))
                    .map(|tab| [tab.bounds.x + 8.0, tab.bounds.y + tab.bounds.height * 0.5]);
            }

            fn intercept_input(
                &mut self,
                _: SurfaceId,
                _: &mut HostedSurface,
                event: &InputEvent,
            ) -> bool {
                match event {
                    InputEvent::KeyDown { stroke, .. } if stroke.key == KeyCode::Escape => {
                        self.keys.push(ElementState::Pressed)
                    }
                    InputEvent::KeyUp { stroke } if stroke.key == KeyCode::Escape => {
                        self.keys.push(ElementState::Released)
                    }
                    InputEvent::PointerDown { .. } => {
                        self.button_events.push(ElementState::Pressed)
                    }
                    InputEvent::PointerUp { .. } => self.button_events.push(ElementState::Released),
                    _ => {}
                }
                false
            }

            fn unhandled_action(&mut self, id: SurfaceId, action: UiAction) {
                if matches!(action, UiAction::Trigger { action: CLICK, .. }) {
                    assert_eq!(id, ORIGIN);
                    self.clicks += 1;
                }
            }

            fn on_error(&mut self, window: HostWindowId, error: &str) {
                panic!("{window:?}: {error}");
            }
        }

        let mut origin = surface();
        origin
            .tree
            .node_mut(origin.root)
            .unwrap()
            .edit_style(|style| {
                style.width = fret_core::layout::Length::Px(80.0);
                style.height = fret_core::layout::Length::Px(40.0);
            })
            .unwrap();
        origin.tree.set_click_action(origin.root, Some(CLICK));
        let mut session = Driver::<App>::native_test_session(origin);
        assert!(session.add_tab(RECEIVER, surface(), KeepLifecycle::Keep));
        session
            .set_dockspace(DockLayout::single(DockNode::tabs([
                ItemId::new(ORIGIN.0),
                ItemId::new(RECEIVER.0),
            ])))
            .unwrap();
        let mut driver = Driver::open_native_test_window(session, App::default(), events, proxy);
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);
        let tab = driver.app.tab_point.expect("presented tab");
        let pane = driver
            .session
            .dock
            .as_ref()
            .unwrap()
            .placement(ORIGIN)
            .unwrap();
        let body = [pane.layout_bounds.x + 24.0, pane.layout_bounds.y + 20.0];
        driver.native_test_move(events, tab);
        driver.native_test_button(events, ElementState::Pressed);
        driver.native_test_move(events, body);
        let dragging = |driver: &Driver<App>| {
            driver
                .session
                .dock
                .as_ref()
                .unwrap()
                .has_active_manipulation()
        };
        assert!(
            dragging(&driver),
            "native pointer press and move must start a drag"
        );

        let escape = |state, repeat| NativeKey {
            key: &Key::Named(NamedKey::Escape),
            key_without_modifiers: None,
            physical_key: None,
            state,
            repeat,
            text: None,
            modifiers: Default::default(),
            right_alt: false,
            is_synthetic: false,
        };
        driver.route_key(events, PRIMARY, escape(ElementState::Pressed, false));
        assert!(!dragging(&driver));
        driver.route_key(events, PRIMARY, escape(ElementState::Pressed, true));
        driver.route_key(events, PRIMARY, escape(ElementState::Released, false));
        assert!(driver.app.keys.is_empty());
        driver.native_test_event(events, PRIMARY, WindowEvent::RedrawRequested);

        driver.native_test_button(events, ElementState::Released);
        assert!(
            driver.app.button_events.is_empty(),
            "the drag's late release reached the pane"
        );
        driver.native_test_button(events, ElementState::Pressed);
        driver.native_test_button(events, ElementState::Released);
        assert_eq!(
            driver.app.button_events,
            [ElementState::Pressed, ElementState::Released]
        );
        assert_eq!(driver.app.clicks, 1);
        assert!(!dragging(&driver));
        driver.route_key(events, PRIMARY, escape(ElementState::Pressed, false));
        driver.route_key(events, PRIMARY, escape(ElementState::Released, false));
        assert_eq!(
            driver.app.keys,
            [ElementState::Pressed, ElementState::Released]
        );
    }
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
                    (crate::HostWindowId::PRIMARY, active),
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
