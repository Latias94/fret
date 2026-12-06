use fret_core::layout::{LayoutDirection, LayoutPass, Length, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list_with_damage};
use fret_core::text::TextLayoutCache;
use fret_core::{
    AtlasRegion, DirtyFlags, NodeId, NodeKind, NodeStyle, ResourceStatus, TextureResolution,
    TextureResource, TreeError, UiTree,
};
use fret_render::{
    Affine2d, AxisStretchMode, ClipBox, ClipShape, Color, Corners, DrawCmd, DrawList,
    NineSliceInsets, NineSliceStyle, Rect, SpriteRadialFill, TextureFit, TextureId, UvRect,
};

const REGION: AtlasRegion = AtlasRegion {
    uv: UvRect {
        u0: 0.25,
        v0: 0.125,
        u1: 0.375,
        v1: 0.5,
    },
    source_size: [12, 8],
    trim_offset: [1, 1],
    visible_size: [6, 4],
    rotated: true,
    nine_slice: Some(NineSliceInsets {
        left: 1.0,
        right: 0.0,
        top: 1.0,
        bottom: 2.0,
        inset_scale: 1.0,
    }),
};

#[derive(Default)]
struct Frame {
    text: TextLayoutCache,
    paint: PaintCache,
    list: DrawList,
}

impl Frame {
    fn extract(&mut self, tree: &UiTree, root: NodeId) {
        extract_draw_list_with_damage(
            tree,
            root,
            &mut self.text,
            &mut self.paint,
            1.0,
            &mut self.list,
        );
    }
}

#[test]
fn atlas_resource_updates_use_the_page_only_when_ready_and_leave_the_kind_intact() {
    let mut tree = UiTree::new();
    let authored = NodeKind::Sprite {
        texture: TextureId(3),
        uv: UvRect::FULL,
        nine_slice: None,
    };
    let sprite = tree.spawn(authored.clone(), NodeStyle::default());
    let bounds = Rect::new(16.0, 24.0, 72.0, 64.0);
    tree.node_mut(sprite).unwrap().set_bounds(bounds).unwrap();
    let region = AtlasRegion {
        uv: UvRect {
            u1: 0.4375,
            v1: 0.375,
            ..REGION.uv
        },
        rotated: false,
        ..REGION
    };
    assert!(tree.set_atlas_region(sprite, Some(region)).unwrap());
    assert_eq!(tree.atlas_region(sprite), Some(&region));

    let resource = TextureResource {
        resolution: Some(TextureResolution::Loading),
        fallback_texture: Some(TextureId(7)),
        fallback_color: Some(Color::WHITE),
    };
    assert!(tree.set_texture_resource(sprite, resource).unwrap());
    let mut frame = Frame::default();
    frame.extract(&tree, sprite);
    assert_eq!(tree.resource_status(sprite), Some(ResourceStatus::Loading));
    assert!(matches!(
        frame.list.commands(),
        [DrawCmd::Sprite { texture: TextureId(7), bounds: drawn, uv: UvRect::FULL, paint: None, .. }]
        if *drawn == bounds
    ));

    let ready = TextureResource {
        resolution: Some(TextureResolution::Ready(TextureId(42))),
        ..resource
    };
    tree.clear_dirty();
    assert!(tree.set_texture_resource(sprite, ready).unwrap());
    assert!(
        tree.dirty_flags(sprite)
            .contains(DirtyFlags::PAINT | DirtyFlags::HIT)
    );
    frame.extract(&tree, sprite);
    let [
        DrawCmd::Sprite {
            bounds: visible,
            texture: TextureId(42),
            uv,
            paint: Some(paint),
            ..
        },
    ] = frame.list.commands()
    else {
        panic!("expected one sprite sampling the resolved atlas page");
    };
    assert_eq!(*visible, Rect::new(22.0, 32.0, 36.0, 32.0));
    assert_eq!(*uv, region.uv);
    assert_eq!(
        frame.list.texture_paint(*paint).unwrap().nine_slice,
        region.nine_slice
    );
    assert!(!frame.paint.damage_region().is_empty());
    assert_eq!(tree.kind(sprite), Some(&authored));

    let moved = AtlasRegion {
        uv: UvRect {
            u0: 0.5,
            u1: 0.6875,
            ..region.uv
        },
        ..region
    };
    tree.clear_dirty();
    assert!(tree.set_atlas_region(sprite, Some(moved)).unwrap());
    assert_eq!(
        tree.dirty_flags(sprite),
        DirtyFlags::PAINT | DirtyFlags::HIT
    );
    frame.extract(&tree, sprite);
    assert!(matches!(
        frame.list.commands(),
        [DrawCmd::Sprite { texture: TextureId(42), uv, .. }] if *uv == moved.uv
    ));
    assert!(!frame.paint.damage_region().is_empty());

    for invalid in [
        AtlasRegion {
            trim_offset: [u32::MAX, 0],
            ..moved
        },
        AtlasRegion {
            uv: UvRect {
                u0: f32::NAN,
                ..moved.uv
            },
            ..moved
        },
    ] {
        assert_eq!(
            tree.set_atlas_region(sprite, Some(invalid)),
            Err(TreeError::InvalidAtlasRegion)
        );
    }
    assert!(!tree.set_atlas_region(sprite, Some(moved)).unwrap());
    assert_eq!(tree.atlas_region(sprite), Some(&moved));
    assert!(tree.set_atlas_region(sprite, None).unwrap());
    frame.extract(&tree, sprite);
    assert!(matches!(
        frame.list.commands(),
        [DrawCmd::Sprite { texture: TextureId(42), bounds: drawn, uv: UvRect::FULL, paint: None, .. }]
        if *drawn == bounds
    ));

    assert!(tree.set_atlas_region(sprite, Some(region)).unwrap());
    tree.set_texture_resource(
        sprite,
        TextureResource {
            resolution: Some(TextureResolution::Error),
            fallback_texture: None,
            ..resource
        },
    )
    .unwrap();
    frame.extract(&tree, sprite);
    assert!(matches!(
        frame.list.commands(),
        [DrawCmd::SdfQuad { fill: Color::WHITE, bounds: drawn, .. }] if *drawn == bounds
    ));
}

#[test]
fn rotated_trim_uses_original_fit_and_mirrors_uv_and_caps_in_the_packed_axis() {
    let mut tree = UiTree::new();
    let sprite = tree.spawn(
        NodeKind::Sprite {
            texture: TextureId(0),
            uv: UvRect::FULL,
            nine_slice: None,
        },
        NodeStyle::default().with(|style| {
            style.width = Length::Px(24.0);
            style.height = Length::Px(24.0);
            style.direction = LayoutDirection::Rtl;
            style.mirror_rtl = true;
        }),
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([24.0; 2])));
    tree.set_atlas_region(sprite, Some(REGION)).unwrap();
    tree.set_texture_resource(
        sprite,
        TextureResource {
            resolution: Some(TextureResolution::Ready(TextureId(21))),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(tree.set_sprite_fit(sprite, TextureFit::Contain));
    let mut frame = Frame::default();
    frame.extract(&tree, sprite);
    let [
        DrawCmd::PushTransform(turn),
        DrawCmd::Sprite {
            bounds,
            texture: TextureId(21),
            uv,
            paint: Some(paint),
            ..
        },
        DrawCmd::PopTransform,
    ] = frame.list.commands()
    else {
        panic!("expected one atlas sprite in a rotation scope");
    };
    assert_eq!(*bounds, Rect::new(0.0, 0.0, 8.0, 12.0));
    assert_eq!(
        frame.list.transform(*turn),
        Some(&Affine2d::from_cols([0.0, -1.0], [1.0, 0.0], [10.0, 14.0]).matrix())
    );
    assert_eq!(
        *uv,
        UvRect {
            v0: REGION.uv.v1,
            v1: REGION.uv.v0,
            ..REGION.uv
        }
    );
    assert_eq!(
        frame.list.texture_paint(*paint).unwrap().nine_slice,
        Some(NineSliceInsets::from_array([1.0, 0.0, 2.0, 1.0]))
    );
    assert_eq!(frame.list.texture_fit(*paint), Some(TextureFit::Fill));
    let sample = tree
        .sprite_point_to_uv(sprite, [10.5, 13.5], [32.0, 16.0], None)
        .unwrap();
    assert!(
        sample
            .into_iter()
            .zip([8.5 / 32.0, 7.5 / 16.0])
            .all(|(actual, expected)| (actual - expected).abs() < 1e-6)
    );
    assert_eq!(
        tree.sprite_point_to_uv(sprite, [5.0, 8.0], [32.0, 16.0], None),
        None
    );

    assert!(tree.set_sprite_fit(sprite, TextureFit::Cover));
    let corners = Corners {
        top_right: 8.0,
        ..Default::default()
    };
    tree.node_mut(sprite).unwrap().set_corners(corners).unwrap();
    let slices = NineSliceStyle {
        horizontal_stretch: AxisStretchMode::TileFit,
        ..Default::default()
    };
    tree.set_nine_slice_style(sprite, slices).unwrap();
    tree.set_sprite_radial_fill(
        sprite,
        Some(SpriteRadialFill {
            amount: 0.25,
            start_angle: 0.0,
            clockwise: true,
        }),
    )
    .unwrap();
    frame.extract(&tree, sprite);
    let [
        DrawCmd::PushClip(ClipShape::Box(clip)),
        DrawCmd::PushTransform(turn),
        DrawCmd::Sprite {
            bounds,
            paint: Some(paint),
            ..
        },
        DrawCmd::PopTransform,
        DrawCmd::PopClip,
    ] = frame.list.commands()
    else {
        panic!("expected cover clip outside the atlas rotation");
    };
    assert_eq!(
        *clip,
        ClipBox::new(Rect::new(0.0, 0.0, 24.0, 24.0), corners)
    );
    assert_eq!(*bounds, Rect::new(0.0, 0.0, 12.0, 18.0));
    assert_eq!(
        frame.list.transform(*turn),
        Some(&Affine2d::from_cols([0.0, -1.0], [1.0, 0.0], [9.0, 15.0]).matrix())
    );
    let paint = frame.list.texture_paint(*paint).unwrap();
    assert_eq!(
        paint.nine_slice_style.vertical_stretch,
        AxisStretchMode::TileFit
    );
    assert_eq!(
        paint.nine_slice_style.horizontal_stretch,
        AxisStretchMode::Stretch
    );
    assert_eq!(
        paint.radial_fill.unwrap().start_angle,
        std::f32::consts::FRAC_PI_2
    );
    let uv_at = |point| tree.sprite_point_to_uv(sprite, point, [32.0, 16.0], None);
    assert!(uv_at([21.0, 6.0]).is_some());
    assert_eq!(uv_at([15.0, 6.0]), None);
    assert_eq!(uv_at([23.0, 4.0]), None);
    assert_eq!(uv_at([25.0, 6.0]), None);

    frame.extract(&tree, sprite);
    let allocations = allocation_counter::measure(|| {
        for _ in 0..8 {
            frame.extract(&tree, sprite);
        }
    });
    assert_eq!(allocations.count_total, 0, "{allocations:?}");
    assert!(frame.paint.damage_region().is_empty());
}
