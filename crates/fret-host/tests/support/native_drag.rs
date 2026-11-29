use super::{Drag, HostWindowId, Mouse, MouseDrag, PRIMARY, PointerButton, PointerId, SurfaceId};
use fret_core::{
    NodeKind, NodeStyle, UiAction, UiTree,
    input::{DragKindId, DragPayload, DropTarget},
};
use fret_render::Rect;

const CHILD: HostWindowId = HostWindowId(2);

#[test]
fn ordinary_drag_can_drop_on_the_same_tree_after_moving_windows() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_bounds(root, Rect::new(0.0, 0.0, 100.0, 40.0));
    let source = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_bounds(source, Rect::new(0.0, 0.0, 30.0, 40.0));
    tree.set_bounds(target, Rect::new(40.0, 0.0, 30.0, 40.0));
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
            vertical_zones: false,
        }),
    );
    let button = PointerButton::Primary;
    let pointer = PointerId::Mouse;
    tree.dispatch_input(root, Mouse::Down(button).at(pointer, [5.0, 5.0]));
    tree.dispatch_input(root, Mouse::Move([45.0, 0.0]).at(pointer, [50.0, 5.0]));
    assert!(tree.drag_session().is_some());

    let mut drag = MouseDrag {
        active: Some((PRIMARY, Drag::Attached { transferable: true })),
        ..Default::default()
    };
    drag.rebind(PRIMARY, CHILD);
    assert!(drag.take(Some(PRIMARY)).is_none());
    assert!(matches!(drag.active, Some((CHILD, Drag::Attached { .. }))));

    tree.dispatch_input(root, Mouse::Up(button).at(pointer, [50.0, 5.0]));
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
    drag.rebind(CHILD, PRIMARY);
    assert!(matches!(drag.take(Some(CHILD)), Some((CHILD, Drag::Floating(id))) if id == surface));
}

#[test]
fn raw_release_only_survives_for_the_drag_it_ended() {
    let mut drag = MouseDrag::default();
    drag.note_release();
    drag.active = Some((PRIMARY, Drag::Attached { transferable: true }));
    assert!(!drag.released);

    drag.note_release();
    assert!(drag.released);
    assert!(drag.take(Some(CHILD)).is_none());
    assert!(drag.released);
    assert!(drag.take(None).is_some());
    assert!(!drag.released);
}
