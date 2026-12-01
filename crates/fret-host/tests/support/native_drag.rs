use super::{
    Drag, HostWindowId, HostedSurface, Mouse, MouseDrag, PointerButton, PointerId, SurfaceId,
    has_active_overlay,
};
use fret_core::{
    NodeKind, NodeStyle, UiAction, UiTree,
    behaviors::{Layer, LayerKind},
    input::{DragKindId, DragPayload, DropTarget},
    semantics::{SemanticsFlags, SemanticsNode},
};
use fret_render::Rect;

const CHILD: HostWindowId = HostWindowId(2);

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
    tree.set_drag_source(
        source,
        Some(DragPayload {
            kind,
            handle: 42,
            text: None,
        }),
    );
    tree.set_drop_target(
        target,
        Some(DropTarget {
            accepts: [kind].into_iter().collect(),
            zones: Default::default(),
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
        active: Some((HostWindowId::PRIMARY, Drag::Attached { transferable: true })),
        ..Default::default()
    };
    drag.rebind(HostWindowId::PRIMARY, CHILD);
    assert!(drag.take(Some(HostWindowId::PRIMARY)).is_none());
    assert!(matches!(drag.active, Some((CHILD, Drag::Attached { .. }))));

    let _ = tree.dispatch(
        root,
        Mouse::Up(button).at(pointer, [50.0, 5.0]),
        Default::default(),
    );
    assert!(matches!(
        tree.drain_actions().next(),
        Some(UiAction::DragDrop { source: Some(origin), target: hit, payload, .. })
            if origin == source && hit == target && payload.handle == 42
    ));
}

#[test]
fn floating_drag_stays_with_its_native_passthrough_window() {
    let surface = SurfaceId(3);
    let mut drag = MouseDrag {
        active: Some((CHILD, Drag::Floating(surface))),
        ..Default::default()
    };
    drag.rebind(CHILD, HostWindowId::PRIMARY);
    assert!(matches!(drag.take(Some(CHILD)), Some((CHILD, Drag::Floating(id))) if id == surface));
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
    drag.active = Some((HostWindowId::PRIMARY, Drag::Attached { transferable: true }));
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
    use super::{HostApp, InputResponse, drain_actions, finish_presentation};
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
    for surface in [SurfaceId(0), SurfaceId(1)] {
        finish_presentation(
            &mut window,
            |window| {
                // Switching the native tab resets its cursor grab and suspends the old surface.
                window.locked = false;
                if let Some(old) = window.active.replace(surface) {
                    window.tabs[old.0 as usize].suspend();
                }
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
                    active,
                    &mut window.tabs[active.0 as usize],
                    None,
                    &mut response,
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
