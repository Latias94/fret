use fret_core::{
    InputResponse, NodeId, NodeKind, NodeStyle, PointerId, UiTree, input::PointerPhase,
    layout::Length,
};
use fret_render::Rect;

pub(super) fn child(tree: &mut UiTree, parent: NodeId, bounds: Rect) -> NodeId {
    let id = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.node_mut(id)
        .and_then(|mut node| node.set_bounds(bounds))
        .unwrap();
    tree.append_child(parent, id).unwrap();
    id
}

pub(super) fn fixed(width: f32, height: f32) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.width = Length::Px(width);
        style.height = Length::Px(height);
        style.flex_shrink = 0.0;
    })
}

pub(super) fn mouse(
    tree: &mut UiTree,
    root: NodeId,
    phase: PointerPhase,
    point: [f32; 2],
) -> InputResponse {
    tree.dispatch(root, phase.at(PointerId::Mouse, point), Default::default())
}
