use allocation_counter::measure;
use fret_core::{
    DirtyFlags, NodeId, NodeKind, NodeStyle, UiTree, UiValue,
    behaviors::{
        Animation, Curve, KeyframeTrack, MaterialParam, MotionProperty, SpringState, TransitionSpec,
    },
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_render::{DrawCmd, DrawList, MaterialId, Rect};

fn channel(payload: &[u8], offset: usize) -> f32 {
    f32::from_le_bytes(payload[offset..offset + 4].try_into().unwrap())
}

fn payload(tree: &UiTree, id: NodeId) -> Vec<u8> {
    let mut list = DrawList::new();
    extract_draw_list(
        tree,
        id,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    let [DrawCmd::CustomMaterial { payload, .. }] = list.commands() else {
        panic!("expected one custom material draw");
    };
    list.material_payload(*payload).unwrap().to_vec()
}

fn payload_animation() -> Animation {
    let float = |offset| {
        KeyframeTrack::new(
            MotionProperty::MaterialParam(MaterialParam::float(offset).unwrap()),
            vec![(0.0, UiValue::F64(1.0)), (1.0, UiValue::F64(9.0))],
        )
        .unwrap()
    };
    Animation {
        tracks: vec![
            float(0),
            float(4),
            KeyframeTrack::new(
                MotionProperty::MaterialParam(MaterialParam::vec4(32).unwrap()),
                vec![
                    (0.0, UiValue::Vec4([2.0; 4])),
                    (1.0, UiValue::Vec4([6.0; 4])),
                ],
            )
            .unwrap(),
        ],
        ..Animation::default()
    }
}

#[test]
fn material_animation_restores_exact_raw_bytes_and_length() {
    for cancel in [true, false] {
        let mut tree = UiTree::new();
        let id = tree.spawn(NodeKind::custom(MaterialId(1)), NodeStyle::default());
        let mut node = tree.node_mut(id).unwrap();
        node.set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0)).unwrap();
        // Includes a NaN bit pattern and a partial float slot.
        let base = [0x00, 0x00, 0xc0, 0x7f, 0xab, 0xcd, 0xef];
        node.set_material_parameters(Some(&base)).unwrap();
        tree.set_animation(id, Some(payload_animation()));

        assert!(tree.tick_animations(0.25));
        let animated = payload(&tree, id);
        assert_eq!(animated.len(), 48);
        assert_eq!(channel(&animated, 0), 3.0);
        assert_eq!(channel(&animated, 32), 3.0);
        if cancel {
            tree.set_animation(id, None);
        } else {
            assert!(tree.tick_animations(0.75));
        }
        assert_eq!(payload(&tree, id), base);
    }
}

#[test]
fn material_animation_keeps_updates_to_its_underlying_payload() {
    let mut tree = UiTree::new();
    let id = tree.spawn(NodeKind::custom(MaterialId(1)), NodeStyle::default());
    let mut node = tree.node_mut(id).unwrap();
    node.set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0)).unwrap();
    tree.set_animation(id, Some(payload_animation()));
    assert!(tree.tick_animations(0.25));

    let mut base = [0; 11];
    base[8..].copy_from_slice(&[0xda, 0xab, 0xca]);
    tree.node_mut(id)
        .unwrap()
        .set_material_parameters(Some(&base))
        .unwrap();
    assert!(!tree.set_material_parameter(
        id,
        MaterialParam::float(0).unwrap(),
        &UiValue::F64(12.0)
    ));
    assert!(tree.set_material_parameter(
        id,
        MaterialParam::float(24).unwrap(),
        &UiValue::F64(18.0)
    ));
    let animated = payload(&tree, id);
    assert_eq!(animated.len(), 48);
    assert_eq!(channel(&animated, 0), 3.0);
    assert_eq!(&animated[8..11], &base[8..]);
    assert_eq!(channel(&animated, 24), 18.0);
    tree.set_animation(id, None);
    let mut expected = [0; 28];
    expected[..11].copy_from_slice(&base);
    expected[0..4].copy_from_slice(&12.0_f32.to_le_bytes());
    expected[24..28].copy_from_slice(&18.0_f32.to_le_bytes());
    assert_eq!(payload(&tree, id), expected);

    tree.set_animation(id, Some(payload_animation()));
    tree.node_mut(id)
        .unwrap()
        .set_material_parameters(None)
        .unwrap();
    assert_eq!(payload(&tree, id).len(), 48);
    assert!(tree.tick_animations(1.0));
    assert!(payload(&tree, id).is_empty());
}

#[test]
fn canceling_keyframes_reveals_the_live_underlying_material_transition() {
    let mut tree = UiTree::new();
    let id = tree.spawn(NodeKind::custom(MaterialId(1)), NodeStyle::default());
    tree.node_mut(id)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0))
        .unwrap();
    let param = MaterialParam::float(0).unwrap();
    tree.set_transitions(
        id,
        &[(
            MotionProperty::MaterialParam(param),
            TransitionSpec {
                duration: 1.0,
                curve: Curve::Linear,
            },
        )],
    );
    assert!(tree.set_material_parameter(id, param, &UiValue::F64(8.0)));
    tree.set_animation(id, Some(payload_animation()));
    assert!(tree.tick_animations(0.25));
    assert_eq!(channel(&payload(&tree, id), 0), 3.0);
    tree.set_animation(id, None);
    assert_eq!(payload(&tree, id), 2.0_f32.to_le_bytes());
    assert!(tree.tick_animations(0.75));
    assert_eq!(payload(&tree, id), 8.0_f32.to_le_bytes());
}

#[test]
fn material_ticks_and_paint_allocate_zero_with_float_vec4_and_spring_tracks() {
    let mut tree = UiTree::new();
    let id = tree.spawn(NodeKind::custom(MaterialId(1)), NodeStyle::default());
    let timed = MaterialParam::float(0).unwrap();
    let spring = MaterialParam::vec4(16).unwrap();
    let keyframed_float = MaterialParam::float(4).unwrap();
    let keyframed_vec = MaterialParam::vec4(32).unwrap();
    let mut raw = [0; 64];
    raw[8..12].copy_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
    let mut node = tree.node_mut(id).unwrap();
    node.set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0)).unwrap();
    node.set_material_parameters(Some(&raw)).unwrap();

    let (response, damping) = (0.6, 0.5);
    tree.set_transitions(
        id,
        &[
            (
                MotionProperty::MaterialParam(timed),
                TransitionSpec {
                    duration: 1.0,
                    curve: Curve::Linear,
                },
            ),
            (
                MotionProperty::MaterialParam(spring),
                TransitionSpec {
                    duration: 1.0,
                    curve: Curve::Spring { response, damping },
                },
            ),
        ],
    );
    assert!(tree.set_material_parameter(id, timed, &UiValue::F64(8.0)));
    let spring_target = [1.0, 2.0, 3.0, 4.0];
    assert!(tree.set_material_parameter(id, spring, &UiValue::Vec4(spring_target)));
    tree.set_animation(
        id,
        Some(Animation {
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::MaterialParam(keyframed_float),
                    vec![(0.0, UiValue::F64(4.0)), (1.0, UiValue::F64(8.0))],
                )
                .unwrap(),
                KeyframeTrack::new(
                    MotionProperty::MaterialParam(keyframed_vec),
                    vec![
                        (0.0, UiValue::Vec4([4.0, 8.0, 12.0, 16.0])),
                        (1.0, UiValue::Vec4([8.0, 12.0, 16.0, 20.0])),
                    ],
                )
                .unwrap(),
            ],
            ..Animation::default()
        }),
    );

    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, id, &mut text, &mut paint, 1.0, &mut list);
    tree.clear_dirty();
    let measured = measure(|| {
        for _ in 0..8 {
            assert!(tree.tick_animations(0.03125));
            assert_eq!(tree.dirty_flags(id), DirtyFlags::PAINT);
            extract_draw_list(&tree, id, &mut text, &mut paint, 1.0, &mut list);
            tree.clear_dirty();
        }
    });
    assert_eq!(measured.count_total, 0, "{measured:?}");
    let [DrawCmd::CustomMaterial { payload, .. }] = list.commands() else {
        panic!("expected one custom material draw");
    };
    let payload = list.material_payload(*payload).unwrap();
    assert_eq!(channel(payload, 0), 2.0);
    assert_eq!(channel(payload, 4), 5.0);
    assert_eq!(&payload[8..12], &raw[8..12]);
    assert_eq!(
        [32, 36, 40, 44].map(|offset| channel(payload, offset)),
        [5.0, 9.0, 13.0, 17.0]
    );
    for (index, target) in spring_target.into_iter().enumerate() {
        let mut state = SpringState::new(0.0, target);
        state.advance(0.25, response, damping);
        assert!((channel(payload, 16 + index * 4) - state.pos).abs() < 0.0001);
    }
}

#[test]
fn a_new_material_track_allocates_storage_before_its_first_tick() {
    let mut tree = UiTree::new();
    let id = tree.spawn(NodeKind::custom(MaterialId(1)), NodeStyle::default());
    let param = MaterialParam::vec4(16).unwrap();
    let property = MotionProperty::MaterialParam(param);
    tree.set_transitions(
        id,
        &[(
            property,
            TransitionSpec {
                duration: 1.0,
                curve: Curve::Linear,
            },
        )],
    );
    assert!(tree.set_material_parameter(id, param, &UiValue::Vec4([1.0; 4])));
    assert_eq!(
        measure(|| {
            assert!(tree.tick_animations(0.5));
        })
        .count_total,
        0
    );

    let next = tree.spawn(NodeKind::custom(MaterialId(1)), NodeStyle::default());
    tree.set_animation(
        next,
        Some(Animation {
            delay: 0.25,
            tracks: vec![
                KeyframeTrack::new(
                    property,
                    vec![
                        (0.0, UiValue::Vec4([1.0; 4])),
                        (1.0, UiValue::Vec4([2.0; 4])),
                    ],
                )
                .unwrap(),
            ],
            ..Animation::default()
        }),
    );
    assert_eq!(
        measure(|| {
            assert!(tree.tick_animations(0.5));
        })
        .count_total,
        0
    );
}

#[test]
fn material_fields_require_aligned_offsets_and_finite_values_of_the_declared_type() {
    assert!(MaterialParam::float(2).is_none());
    assert!(MaterialParam::float(64).is_none());
    assert!(MaterialParam::vec4(4).is_none());
    assert!(MaterialParam::vec4(64).is_none());
    let mut tree = UiTree::new();
    let id = tree.spawn(NodeKind::custom(MaterialId(1)), NodeStyle::default());
    let plain = tree.spawn(NodeKind::Box, NodeStyle::default());
    let param = MaterialParam::vec4(48).unwrap();
    tree.clear_dirty();
    assert!(!tree.set_material_parameter(id, param, &UiValue::F64(2.0)));
    assert!(!tree.set_material_parameter(id, param, &UiValue::Vec4([1.0, 2.0, 3.0, f32::NAN])));
    assert!(!tree.set_material_parameter(plain, param, &UiValue::Vec4([1.0; 4])));
    assert!(tree.dirty_flags(id).is_empty());
    assert!(tree.dirty_flags(plain).is_empty());
}
