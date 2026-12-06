use fret_core::input::{DragKindId, DragPayload, PointerPhase};
use fret_core::paint::{PaintCache, extract_draw_list_with_damage};
use fret_core::text::TextLayoutCache;
use fret_core::{
    DragPreview, InputDeviceId, NodeId, NodeKind, NodeStyle, PhysicalSequenceId, PointerButton,
    PointerId, PointerSequenceKey, SeatId, UiTree,
};
use fret_render::{Affine2d, Color, DamageRegion, DrawCmd, DrawList, Rect};

fn set_bounds(tree: &mut UiTree, node: NodeId, bounds: Rect) {
    tree.node_mut(node).unwrap().set_bounds(bounds).unwrap();
}

fn preview_source(tree: &mut UiTree, root: NodeId, x: f32, fill: Color) -> (NodeId, NodeId) {
    let source = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    set_bounds(tree, source, Rect::new(x, 10.0, 20.0, 20.0));
    let child = tree
        .spawn_child(
            source,
            NodeKind::Box,
            NodeStyle::default().with(|style| style.background = fill),
        )
        .unwrap();
    set_bounds(tree, child, Rect::new(x + 2.0, 12.0, 6.0, 6.0));
    tree.set_drag_source(source, Some(DragPayload::new(DragKindId(1), 42)));
    assert!(tree.set_drag_preview(source, Some(DragPreview::subtree(source))));
    (source, child)
}

fn start_transfer(
    tree: &mut UiTree,
    root: NodeId,
    source: NodeId,
    device: u64,
    down: [f32; 2],
    point: [f32; 2],
) -> PointerSequenceKey {
    let key = PointerSequenceKey {
        device: InputDeviceId(device),
        pointer: PointerId::Touch(5),
        button: PointerButton::Primary,
        sequence: PhysicalSequenceId(7),
    };
    let gesture = tree
        .begin_pointer_sequence(root, SeatId::PRIMARY, key, down, 1)
        .unwrap();
    tree.register_transfer_drag_candidate(gesture, source, 1, 6.0, false)
        .unwrap();
    assert!(tree.seal_pointer_sequence(gesture).is_empty());
    assert!(!tree.advance_pointer_sequence(key, point, 2).is_empty());
    assert!(tree.transfer_drag(key).is_some());
    key
}

fn assert_previews(list: &DrawList, expected: &[(Color, Rect, [f32; 2])]) {
    let [
        DrawCmd::SdfQuad {
            fill: Color::WHITE, ..
        },
        DrawCmd::SdfQuad {
            fill: Color::BLACK, ..
        },
        previews @ ..,
    ] = list.commands()
    else {
        panic!("expected the original children before the previews");
    };
    assert_eq!(previews.len(), expected.len() * 3);
    for (commands, &(color, child_bounds, translation)) in
        previews.as_chunks::<3>().0.iter().zip(expected)
    {
        assert!(
            matches!(
                commands,
                [DrawCmd::PushTransform(transform), DrawCmd::SdfQuad { fill, bounds, .. }, DrawCmd::PopTransform]
                if *fill == color && *bounds == child_bounds
                    && list.transform(*transform) == Some(&Affine2d::translation(translation).matrix())
            ),
            "{commands:?}"
        );
    }
}

fn assert_damage(damage: DamageRegion, changed: &[Rect], unchanged: &[Rect]) {
    assert!(!damage.is_full());
    assert_eq!(damage.iter().len(), changed.len());
    for (actual, &expected) in damage.iter().zip(changed) {
        assert_eq!(actual.intersection(expected), Some(expected));
        assert!(
            unchanged
                .iter()
                .all(|&rect| actual.intersection(rect).is_none())
        );
    }
}

#[test]
fn every_live_subtree_preview_paints_without_fallback_and_tracks_its_own_damage() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    set_bounds(&mut tree, root, Rect::new(0.0, 0.0, 240.0, 130.0));
    let (shared, white) = preview_source(&mut tree, root, 10.0, Color::WHITE);
    let (distinct, black) = preview_source(&mut tree, root, 40.0, Color::BLACK);
    let before = tree.len();
    let first = start_transfer(&mut tree, root, shared, 1, [12.0; 2], [80.0, 10.0]);
    let second = start_transfer(&mut tree, root, shared, 2, [12.0; 2], [120.0, 30.0]);
    let third = start_transfer(&mut tree, root, distinct, 3, [42.0, 12.0], [180.0, 50.0]);
    assert_eq!(tree.len(), before + 3);
    assert_eq!(tree.parent(white), Some(shared));
    assert_eq!(tree.parent(black), Some(distinct));

    let mut text = TextLayoutCache::default();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let extract = |tree: &UiTree, text: &mut _, paint: &mut _, list: &mut _| {
        extract_draw_list_with_damage(tree, root, text, paint, 1.0, list)
    };
    assert_eq!(
        extract(&tree, &mut text, &mut paint, &mut list),
        DamageRegion::FULL
    );
    let white = tree.bounds(white).unwrap();
    let black = tree.bounds(black).unwrap();
    let first_at = [78.0, 8.0];
    let second_at = [118.0, 28.0];
    let third_at = [148.0, 48.0];
    assert_previews(
        &list,
        &[
            (Color::WHITE, white, first_at),
            (Color::WHITE, white, second_at),
            (Color::BLACK, black, third_at),
        ],
    );
    assert!(extract(&tree, &mut text, &mut paint, &mut list).is_empty());
    let allocations = allocation_counter::measure(|| {
        for _ in 0..8 {
            assert!(extract(&tree, &mut text, &mut paint, &mut list).is_empty());
        }
    });
    assert_eq!(allocations.count_total, 0, "{allocations:?}");

    drop(tree.take_transfer_drag(first).unwrap());
    assert!(tree.transfer_drag(second).is_some());
    assert!(tree.transfer_drag(third).is_some());
    let damage = extract(&tree, &mut text, &mut paint, &mut list);
    assert_previews(
        &list,
        &[
            (Color::WHITE, white, second_at),
            (Color::BLACK, black, third_at),
        ],
    );
    let second_bounds = white.translated(second_at);
    let third_bounds = black.translated(third_at);
    assert_damage(
        damage,
        &[white.translated(first_at)],
        &[second_bounds, third_bounds],
    );

    assert!(
        tree.dispatch_transfer_drag(
            root,
            second,
            PointerPhase::Move([0.0, 60.0]),
            [120.0, 90.0],
            Default::default(),
        )
        .consumed
    );
    let mut damage = DamageRegion::EMPTY;
    let allocations = allocation_counter::measure(|| {
        damage = extract(&tree, &mut text, &mut paint, &mut list);
    });
    assert_eq!(allocations.count_total, 0, "{allocations:?}");
    let moved = [118.0, 88.0];
    assert_previews(
        &list,
        &[
            (Color::WHITE, white, moved),
            (Color::BLACK, black, third_at),
        ],
    );
    assert_damage(
        damage,
        &[second_bounds, white.translated(moved)],
        &[third_bounds],
    );
}
