use fret_core::{
    ClipPath, InputEvent, NodeId, NodeKind, NodeStyle, PointerFilter, PointerId, Transform2d,
    UiTree, UiValue,
    behaviors::{Animation, AnimationFill, Curve, KeyframeTrack, MotionProperty, TransitionSpec},
    layout::{LayoutDirection, Length},
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_render::{
    AlphaHitMask, BlendMode, ClipShape, Color, DrawCmd, DrawList, Homography2d, Isolation, Rect,
    TextureFit, TextureId, UvRect,
};

fn set_rect(tree: &mut UiTree, id: NodeId, rect: Rect) {
    tree.node_mut(id).unwrap().set_bounds(rect).unwrap();
}

fn draw(tree: &UiTree, root: NodeId) -> DrawList {
    let mut list = DrawList::default();
    extract_draw_list(
        tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(list.is_balanced());
    list
}

fn close(actual: [f32; 2], expected: [f32; 2]) {
    for (actual, expected) in actual.into_iter().zip(expected) {
        assert!((actual - expected).abs() < 0.0001, "{actual} vs {expected}");
    }
}

#[test]
fn matrix_and_hit_use_the_same_tilted_plane_with_both_skews() {
    let transform = Transform2d {
        translate: [3.0, -4.0],
        scale: [1.2, 0.8],
        rotation: 0.23,
        skew: [0.25, -0.14],
        rotate_x: 0.43,
        rotate_y: -0.65,
        translate_z: 15.0,
        perspective: 130.0,
        origin: [0.35, 0.6],
    };
    let rect = Rect::new(35.0, 30.0, 80.0, 50.0);
    let expected = |[x, y]: [f32; 2]| {
        let px = rect.x + rect.width * transform.origin[0];
        let py = rect.y + rect.height * transform.origin[1];
        let dx = (x - px) * transform.scale[0];
        let dy = (y - py) * transform.scale[1];
        let sx = dx + transform.skew[0].tan() * dy;
        let sy = dy + transform.skew[1].tan() * dx;
        let (sin, cos) = transform.rotation.sin_cos();
        let rx = sx * cos - sy * sin;
        let ry = sx * sin + sy * cos;
        let (sin_y, cos_y) = transform.rotate_y.sin_cos();
        let (sin_x, cos_x) = transform.rotate_x.sin_cos();
        let x = rx * cos_y + transform.translate[0];
        let y = ry * cos_x + rx * sin_y * sin_x + transform.translate[1];
        let z = ry * sin_x - rx * sin_y * cos_x + transform.translate_z;
        let w = 1.0 - z / transform.perspective;
        [px + x / w, py + y / w]
    };

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.pointer_filter = PointerFilter::IgnoreSelf),
    );
    let panel = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| style.background = Color::WHITE),
        )
        .unwrap();
    set_rect(&mut tree, root, Rect::new(0.0, 0.0, 180.0, 150.0));
    set_rect(&mut tree, panel, rect);
    tree.node_mut(panel)
        .unwrap()
        .set_transform(transform)
        .unwrap();
    let list = draw(&tree, root);
    let [
        DrawCmd::PushTransform(matrix),
        DrawCmd::SdfQuad { .. },
        DrawCmd::PopTransform,
    ] = list.commands()
    else {
        panic!("unexpected paint order {:?}", list.commands())
    };
    let mapping = Homography2d::from_mat4_z0(*list.transform(*matrix).unwrap());
    let corners = [[35.0, 30.0], [115.0, 30.0], [115.0, 80.0], [35.0, 80.0]];
    for point in corners {
        close(mapping.point(point).unwrap(), expected(point));
    }
    for point in [[36.0, 31.0], [114.0, 79.0], [75.0, 55.0]] {
        let surface = expected(point);
        close(tree.layout_point(panel, surface).unwrap(), point);
        assert_eq!(tree.hit_test(root, surface), Some(panel));
    }
    for point in [[34.0, 42.0], [116.0, 66.0], [47.0, 28.0], [79.0, 81.0]] {
        assert_eq!(tree.hit_test(root, expected(point)), None);
    }
    let projected = corners.map(expected);
    let [left, top] = std::array::from_fn(|axis| {
        projected
            .iter()
            .map(|point| point[axis])
            .fold(f32::INFINITY, f32::min)
    });
    let [right, bottom] = std::array::from_fn(|axis| {
        projected
            .iter()
            .map(|point| point[axis])
            .fold(f32::NEG_INFINITY, f32::max)
    });
    let bounds = tree.visual_bounds(panel).unwrap();
    close([bounds.x, bounds.y], [left, top]);
    close([bounds.width, bounds.height], [right - left, bottom - top]);
    assert_eq!(tree.hit_test(root, [bounds.x + 0.2, bounds.y + 0.2]), None);
    assert!(tree.world_affine(panel).is_none());
}

#[test]
fn parent_perspective_projects_child_depth_without_changing_its_own_plane() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| s.pointer_filter = PointerFilter::IgnoreSelf),
    );
    let panel = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let rect = Rect::new(60.0, 60.0, 20.0, 20.0);
    set_rect(&mut tree, root, Rect::new(0.0, 0.0, 200.0, 200.0));
    set_rect(&mut tree, panel, rect);
    tree.node_mut(root)
        .unwrap()
        .set_transform(Transform2d {
            perspective: 100.0,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(tree.visual_bounds(root), tree.bounds(root));
    tree.node_mut(panel)
        .unwrap()
        .set_transform(Transform2d {
            translate_z: 50.0,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        tree.visual_bounds(panel),
        Some(Rect::new(20.0, 20.0, 40.0, 40.0))
    );
    assert_eq!(tree.hit_test(root, [30.0, 30.0]), Some(panel));
    assert_eq!(tree.hit_test(root, [65.0, 65.0]), None);

    for depth in [100.0, 101.0] {
        tree.node_mut(panel)
            .unwrap()
            .set_transform(Transform2d {
                translate_z: depth,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(tree.visual_bounds(panel), None);
        assert_eq!(tree.hit_test(root, [70.0, 70.0]), None);
        assert_eq!(tree.layout_point(panel, [70.0, 70.0]), None);
    }
}

#[test]
fn skew_keyframes_and_rotate_y_spring_update_geometry_together() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    set_rect(&mut tree, root, Rect::new(0.0, 0.0, 100.0, 60.0));
    tree.set_animation(
        root,
        Some(Animation {
            fill: AnimationFill::Forwards,
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::SkewX,
                    vec![
                        (0.0, UiValue::F64(0.0)),
                        (1.0, UiValue::Str("30deg".into())),
                    ],
                )
                .unwrap(),
            ],
            ..Default::default()
        }),
    );
    assert!(tree.tick_animations(0.5));
    let shear = tree.transform(root).unwrap();
    assert!(shear.is_affine());
    close([shear.skew[0], shear.skew[1]], [15_f32.to_radians(), 0.0]);
    assert!(tree.world_affine(root).unwrap().to_cols_array()[2] > 0.25);

    tree.set_transitions(
        root,
        &[(
            MotionProperty::RotateY,
            TransitionSpec {
                duration: 1.0,
                curve: Curve::Spring {
                    response: 0.35,
                    damping: 0.9,
                },
            },
        )],
    );
    let _ = tree
        .node_mut(root)
        .unwrap()
        .apply_property("rotate-y", &UiValue::Str("45deg".into()));
    assert!(tree.tick_animations(0.125));
    let mid = tree.transform(root).unwrap();
    assert!(mid.rotate_y > 0.0 && mid.rotate_y < 45_f32.to_radians());
    assert!(tree.world_affine(root).is_none());
    for _ in 0..240 {
        if !tree.tick_animations(1.0 / 60.0) {
            break;
        }
    }
    let end = tree.transform(root).unwrap();
    close(
        [end.skew[0], end.rotate_y],
        [30_f32.to_radians(), 45_f32.to_radians()],
    );
}

#[test]
fn polygon_clips_the_node_and_raised_children_in_the_painted_plane() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| s.pointer_filter = PointerFilter::IgnoreSelf),
    );
    let clip = "polygon(20px 0%, 100% 0%, 80% 100%, 0% 100%)";
    let panel = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|s| {
                s.background = Color::WHITE;
                s.clip_path = ClipPath::parse(clip).unwrap();
            }),
        )
        .unwrap();
    let child = tree
        .spawn_child(
            panel,
            NodeKind::Box,
            NodeStyle::default().with(|s| s.background = Color::BLACK),
        )
        .unwrap();
    let rect = Rect::new(30.0, 40.0, 100.0, 60.0);
    set_rect(&mut tree, root, Rect::new(0.0, 0.0, 180.0, 160.0));
    set_rect(&mut tree, panel, rect);
    set_rect(&mut tree, child, rect);
    tree.node_mut(panel)
        .unwrap()
        .set_transform(Transform2d {
            rotate_x: -0.35,
            skew: [0.2, 0.1],
            perspective: 250.0,
            ..Default::default()
        })
        .unwrap();
    tree.node_mut(child)
        .unwrap()
        .set_transform(Transform2d {
            translate_z: 12.0,
            ..Default::default()
        })
        .unwrap();
    let list = draw(&tree, root);
    let [
        DrawCmd::PushTransform(_),
        DrawCmd::PushClip(shape @ ClipShape::Polygon(_)),
        DrawCmd::SdfQuad { .. },
        DrawCmd::PushTransform(_),
        DrawCmd::SdfQuad { .. },
        DrawCmd::PopTransform,
        DrawCmd::PopClip,
        DrawCmd::PopTransform,
    ] = list.commands()
    else {
        panic!("unexpected paint order {:?}", list.commands())
    };
    let contour = list.resolve_clip(*shape, None).unwrap();
    let mapping = tree.world_homography(panel).unwrap();
    let surface = |[x, y]: [f32; 2]| mapping.point([x - rect.x, y - rect.y]).unwrap();
    assert!(contour.contains([80.0, 70.0]));
    assert!(!contour.contains([31.0, 42.0]));
    assert_eq!(tree.hit_test(root, surface([80.0, 70.0])), Some(child));
    assert_eq!(
        tree.inspect_hit_test(root, surface([31.0, 42.0])),
        Some(root)
    );
    assert_eq!(tree.hit_test(root, surface([31.0, 42.0])), None);

    assert!(
        tree.node_mut(panel)
            .unwrap()
            .apply_property("clip-path", &UiValue::Str("none".into()))
    );
    assert!(
        !draw(&tree, root)
            .commands()
            .iter()
            .any(|cmd| matches!(cmd, DrawCmd::PushClip(ClipShape::Polygon(_))))
    );
    assert!(tree.hit_test(root, surface([31.0, 42.0])).is_some());
}

#[test]
fn slot_order_and_empty_destination_mask_are_retained() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let backdrop = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|s| s.background = Color::WHITE),
        )
        .unwrap();
    let slot = tree
        .spawn_child(root, NodeKind::RenderSlot { id: 41 }, NodeStyle::default())
        .unwrap();
    let isolated = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|s| {
                s.isolation = Isolation::Isolate;
                s.background = Color::BLACK;
            }),
        )
        .unwrap();
    let mask = tree
        .spawn_child(
            isolated,
            NodeKind::Box,
            NodeStyle::default().with(|s| {
                s.blend_mode = BlendMode::DstIn;
                s.opacity = 0.0;
            }),
        )
        .unwrap();
    let rect = Rect::new(10.0, 10.0, 50.0, 50.0);
    set_rect(&mut tree, root, Rect::new(0.0, 0.0, 100.0, 100.0));
    for id in [backdrop, slot, isolated, mask] {
        set_rect(&mut tree, id, rect);
    }
    assert!(matches!(draw(&tree, root).commands(), [
        DrawCmd::SdfQuad { fill: Color::WHITE, .. },
        DrawCmd::RenderSlot { id: 41, bounds },
        DrawCmd::PushLayer { blend_mode: BlendMode::SrcOver, .. },
        DrawCmd::SdfQuad { fill: Color::BLACK, .. },
        DrawCmd::PushLayer { blend_mode: BlendMode::DstIn, opacity: 0.0, .. },
        DrawCmd::PopLayer, DrawCmd::PopLayer,
    ] if *bounds == rect));
}

#[test]
fn viewport_fit_crops_uv_and_uses_the_same_interactive_region() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::viewport(Some(TextureId(1)), UvRect::FULL, true),
        NodeStyle::default(),
    );
    let rect = Rect::new(0.0, 0.0, 100.0, 100.0);
    set_rect(&mut tree, root, rect);
    tree.node_mut(root)
        .unwrap()
        .set_viewport_content_size(Some([200.0, 100.0]))
        .unwrap();
    let cases = [
        (
            TextureFit::Contain,
            Rect::new(0.0, 25.0, 100.0, 50.0),
            None,
            0.0,
            1.0,
        ),
        (
            TextureFit::Cover,
            Rect::new(-50.0, 0.0, 200.0, 100.0),
            Some([0.35, 0.1]),
            0.25,
            0.75,
        ),
        (TextureFit::Fill, rect, Some([0.2, 0.1]), 0.0, 1.0),
    ];
    for (fit, fitted, expected_uv, u0, u1) in cases {
        assert_eq!(
            tree.set_viewport_fit(root, fit).unwrap(),
            fit != TextureFit::Contain
        );
        assert_eq!(tree.viewport_content_rect(root), Some(fitted));
        let uv = tree.viewport_point_to_uv(root, [20.0, 10.0]);
        if let Some(expected_uv) = expected_uv {
            close(uv.unwrap(), expected_uv);
        } else {
            assert_eq!(uv, None);
        }
        let input = tree.dispatch(
            root,
            InputEvent::PointerMove {
                id: PointerId::Mouse,
                point: [20.0, 10.0],
                delta: [0.0; 2],
            },
            Default::default(),
        );
        assert_eq!(
            input.viewport_hit,
            expected_uv.map(|_| (root, [20.0 - fitted.x, 10.0 - fitted.y]))
        );
        assert!(
            matches!(draw(&tree, root).commands(), [DrawCmd::ExternalTexture { bounds, uv, .. }]
            if Some(*bounds) == rect.intersection(fitted) && uv.u0 == u0 && uv.u1 == u1)
        );
    }
    assert_eq!(tree.viewport_point_to_uv(root, [-1.0, 1.0]), None);
}

#[test]
fn alpha_hit_filter_uses_node_local_atlas_coordinates_and_rtl() {
    let mut tree = UiTree::new();
    let sprite = tree.spawn(
        NodeKind::Sprite {
            texture: TextureId(1),
            uv: UvRect::FULL,
            nine_slice: None,
        },
        NodeStyle::default().with(|style| {
            style.width = Length::Px(40.0);
            style.height = Length::Px(20.0);
            style.mirror_rtl = true;
            style.direction = LayoutDirection::Rtl;
        }),
    );
    tree.layout(fret_core::layout::LayoutPass::new(
        fret_core::layout::ViewportMetrics::new([40.0, 20.0]),
    ));
    let rect = tree.bounds(sprite).unwrap();
    assert_eq!([rect.width, rect.height], [40.0, 20.0]);
    let mask = AlphaHitMask::from_alpha8(2, 1, &[0, 255], 128).unwrap();
    let hit = |id, point| {
        tree.sprite_point_to_uv(id, point, [2.0, 1.0], None)
            .is_some_and(|uv| mask.hit_uv(uv))
    };
    let mid = rect.y + rect.height * 0.5;
    assert_eq!(
        tree.hit_test_with(sprite, [rect.x + rect.width * 0.25, mid], Some(&hit)),
        Some(sprite)
    );
    assert_eq!(
        tree.hit_test_with(sprite, [rect.x + rect.width * 0.75, mid], Some(&hit)),
        None
    );
}
