use fret_core::{
    ActionId, ChangeSource, EventKind, NodeKind, NodeStyle, TreeError, UiAction, UiTree,
    behaviors::{KeyframeError, KeyframeTrack, Layer, LayerKind, MotionProperty},
    layout::{AlignItems, Length, Size, ViewportMetrics, layout_tree},
};
use fret_render::{Color, Corners, NineSliceInsets, TextureId, UvRect};

#[test]
fn typed_edits_keep_unrelated_event_routes_and_invalidate_paint() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let child = tree
        .spawn_child(root, NodeKind::Text("ready".into()), NodeStyle::default())
        .unwrap();
    tree.set_key(child, "label").unwrap();
    assert_eq!(tree.find_by_key(root, "label"), Some(child));
    assert_eq!(tree.find_by_key(child, "absent"), None);

    tree.clear_dirty();
    tree.set_text_color(child, Color::WHITE).unwrap();
    tree.set_opacity(child, 0.5).unwrap();
    tree.set_border(child, 2.0, Color::BLACK).unwrap();
    tree.set_corners(child, Corners::all(3.0)).unwrap();
    let style = tree.style(child).unwrap();
    assert_eq!(
        (
            style.text_color,
            style.opacity,
            style.border_width,
            style.border_color,
            style.corners
        ),
        (Color::WHITE, 0.5, 2.0, Color::BLACK, Corners::all(3.0))
    );
    assert!(tree.has_dirty_visuals());

    let announce = EventKind::Custom("announce".into());
    tree.set_event_actions(
        child,
        &[
            (announce.clone(), ActionId(2)),
            (EventKind::Click, ActionId(1)),
        ],
    );
    assert!(tree.trigger(child, &EventKind::Click, ChangeSource::Programmatic));
    tree.set_click_action(child, None);
    assert!(!tree.trigger(child, &EventKind::Click, ChangeSource::Programmatic));
    assert!(tree.trigger(child, &announce, ChangeSource::Programmatic));
    tree.retain_actions(|action| {
        matches!(
            action,
            UiAction::Trigger {
                action: ActionId(2),
                ..
            }
        )
    });
    assert_eq!(
        tree.take_actions(),
        [UiAction::Trigger {
            source: child,
            action: ActionId(2),
            source_kind: ChangeSource::Programmatic
        }]
    );
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn invalid_metrics_and_changed_open_layer_configs_are_handled_explicitly() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Vw(100.0);
            style.height = Length::Rem(1.0);
        }),
    );
    let mut metrics = ViewportMetrics::new((f32::NAN, -2.0));
    assert_eq!(metrics.size, (0.0, 0.0));
    metrics.root_font_size = f32::INFINITY;
    layout_tree(&mut tree, metrics, |_, _, _, _, _| Size::ZERO);
    assert_eq!(tree.bounds(root).unwrap().width, 0.0);
    assert_eq!(tree.bounds(root).unwrap().height, 16.0);
    let floating = tree.spawn(NodeKind::Box, NodeStyle::default());
    let original = Layer::new(floating, LayerKind::Popover);
    tree.open_layer(root, original).unwrap();
    tree.open_layer(root, original).unwrap();
    let changed = original.with(|layer| layer.dismiss_on_escape = true);
    assert_eq!(tree.open_layer(root, changed), Err(TreeError::InvalidLayer));
    assert_eq!(tree.layers().paint_order().collect::<Vec<_>>(), [original]);
    assert!(tree.remove_subtree(floating));
    assert_eq!(tree.viewport_content_rect(floating), None);
    assert_eq!(tree.viewport_content_rect(root), None);
}

#[test]
fn asymmetric_nine_slice_and_bottom_left_use_canonical_order_and_alignment() {
    let mut tree = UiTree::new();
    let sprite = tree.spawn(
        NodeKind::Sprite {
            texture: TextureId(0),
            uv: UvRect::FULL,
            nine_slice: None,
        },
        NodeStyle::default(),
    );
    assert!(tree.apply_property(sprite, "nine-slice", &[1.0, 2.0, 3.0, 4.0].into()));
    assert!(matches!(
        tree.kind(sprite),
        Some(NodeKind::Sprite {
            nine_slice: Some(NineSliceInsets {
                left: 1.0,
                right: 2.0,
                top: 3.0,
                bottom: 4.0,
                inset_scale: 1.0,
            }),
            ..
        })
    ));
    let _ = tree.apply_property(sprite, "align-items", &"bottom-left".into());
    assert_eq!(tree.style(sprite).unwrap().align_items, AlignItems::END);
}

#[test]
fn timeline_requires_sorted_unique_finite_offsets() {
    let track = |offsets: [f32; 2]| {
        KeyframeTrack::new(
            MotionProperty::Opacity,
            offsets
                .into_iter()
                .map(|offset| (offset, 0.5.into()))
                .collect(),
        )
    };
    for offsets in [
        [1.0, 0.0],
        [0.5, 0.5],
        [0.0, f32::NAN],
        [0.0, f32::INFINITY],
        [-0.1, 0.1],
        [0.0, 1.1],
    ] {
        assert_eq!(track(offsets), Err(KeyframeError::InvalidOffsets));
    }
    assert_eq!(track([0.0, 1.0]).unwrap().frames().len(), 2);
}
