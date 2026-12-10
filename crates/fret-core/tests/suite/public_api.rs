use fret_core::{
    ActionId, ChangeSource, EventKind, NodeKind, NodeStyle, TreeError, UiAction, UiTree,
    behaviors::{KeyframeError, KeyframeTrack, Layer, LayerKind, MotionProperty},
    layout::{AlignItems, FlexWrap, LayoutPass, Length, ViewportMetrics},
};
use fret_render::{Color, Corners, NineSliceInsets, TextureId, UvRect};

#[test]
fn typed_edits_keep_unrelated_event_routes_and_invalidate_paint() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let child = tree
        .spawn_child(root, NodeKind::Text("ready".into()), NodeStyle::default())
        .unwrap();
    tree.node_mut(child)
        .and_then(|mut node| node.set_key("label"))
        .unwrap();
    assert_eq!(tree.find_by_key(root, "label"), Some(child));
    assert_eq!(tree.find_by_key(child, "absent"), None);

    tree.clear_dirty();
    tree.node_mut(child)
        .and_then(|mut node| node.set_text_color(Color::WHITE))
        .unwrap();
    tree.node_mut(child)
        .and_then(|mut node| node.set_opacity(0.5))
        .unwrap();
    tree.node_mut(child)
        .and_then(|mut node| node.set_border(2.0, Color::BLACK))
        .unwrap();
    tree.node_mut(child)
        .and_then(|mut node| node.set_corners(Corners::all(3.0)))
        .unwrap();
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
    assert!(matches!(
        tree.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger {
            payload: None,
            source,
            action: ActionId(2),
            source_kind: ChangeSource::Programmatic,
            ..
        }] if *source == child
    ));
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
    let mut metrics = ViewportMetrics::new([f32::NAN, -2.0]);
    assert_eq!(metrics.size, [0.0, 0.0]);
    metrics.root_font_size = f32::INFINITY;
    tree.layout(LayoutPass::new(metrics));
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
fn node_edits_reject_invalid_geometry_and_dead_or_incompatible_nodes() {
    use fret_core::{Transform2d, UiValue};
    use fret_render::{MaterialId, Rect};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let child = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(37.0);
                style.height = Length::Px(11.0);
            }),
        )
        .unwrap();
    let viewport = ViewportMetrics::new([90.0, 40.0]);
    tree.layout(LayoutPass::new(viewport));
    let bounds = tree.bounds(child).unwrap();
    let mut node = tree.node_mut(child).unwrap();
    assert_eq!(
        node.set_bounds(Rect::new(0.0, 0.0, f32::NAN, 1.0)),
        Err(TreeError::InvalidGeometry)
    );
    assert_eq!(
        node.set_transform(Transform2d {
            scale: [f32::INFINITY, 1.0],
            ..Default::default()
        }),
        Err(TreeError::InvalidGeometry)
    );
    assert_eq!(
        node.set_viewport_content_size(Some([80.0, 40.0])),
        Err(TreeError::NotViewport)
    );
    assert_eq!(
        node.set_material_parameters(Some(&[1, 2])),
        Err(TreeError::NotCustomMaterial)
    );
    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(!node.apply_property("width", &UiValue::from(Length::Px(invalid))));
    }
    assert_eq!(tree.bounds(child), Some(bounds));
    assert_eq!(tree.style(child).unwrap().width, Length::Px(37.0));
    assert_eq!(tree.transform(child), None);

    let custom = tree.spawn(NodeKind::custom(MaterialId(1)), NodeStyle::default());
    assert_eq!(
        tree.node_mut(custom)
            .unwrap()
            .set_material_parameters(Some(&[0; 65])),
        Err(TreeError::MaterialParametersTooLarge)
    );
    assert!(tree.remove_subtree(child));
    assert!(matches!(tree.node_mut(child), Err(TreeError::MissingNode)));
}

#[test]
fn sensory_feedback_is_opt_in_and_drops_new_cues_when_full() {
    use fret_core::{CueId, CueTrigger, HapticKind, SeatId, input::CueSpec};

    let mut tree = UiTree::new();
    let source = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_cue(
        source,
        CueTrigger::Click,
        Some(CueSpec {
            cue: CueId("click".into()),
            haptic: HapticKind::None,
            param: None,
        }),
    );
    let emit = |tree: &mut UiTree, index: usize| {
        assert!(tree.emit_cue(
            source,
            CueTrigger::Click,
            ChangeSource::Mouse,
            SeatId::PRIMARY,
            [index as f32, 0.0],
        ));
    };
    emit(&mut tree, 0);
    assert!(tree.drain_cues().next().is_none());
    tree.set_cue_capacity(usize::MAX);
    for index in 0..1100 {
        emit(&mut tree, index);
    }
    let queued: Vec<_> = tree
        .drain_cues()
        .map(|cue| cue.screen_pos[0] as usize)
        .collect();
    assert!(queued.into_iter().eq(0..1024));
    emit(&mut tree, 1100);
    assert!(tree.has_input_output());
    tree.set_cue_capacity(0);
    emit(&mut tree, 1101);
    assert!(!tree.has_input_output());
}

#[test]
fn nine_slice_and_flex_properties_use_canonical_order_and_keywords() {
    let mut tree = UiTree::new();
    let sprite = tree.spawn(
        NodeKind::Sprite {
            texture: TextureId(0),
            uv: UvRect::FULL,
            nine_slice: None,
        },
        NodeStyle::default(),
    );
    assert!(
        tree.node_mut(sprite)
            .is_ok_and(|mut node| node.apply_property("nine-slice", &[1.0, 2.0, 3.0, 4.0].into()))
    );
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
    let mut style = NodeStyle::default();
    assert!(style.apply_property("align-items", &"baseline".into()));
    assert_eq!(style.align_items, AlignItems::BASELINE);
    assert!(!style.apply_property("align-items", &"bottom-left".into()));
    assert!(style.apply_property("flex-wrap", &"wrap".into()));
    assert_eq!(style.flex_wrap, FlexWrap::Wrap);
    assert!(style.apply_property("flex-wrap", &"nowrap".into()));
    assert_eq!(style.flex_wrap, FlexWrap::NoWrap);
    assert!(!style.apply_property("flex-wrap", &"no-wrap".into()));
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
