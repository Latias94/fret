use fret_render::ClipBox;

use super::*;

#[test]
fn snapped_padding_clips_match_material_and_cpu_hits_at_pixel_centers() {
    use fret_core::{
        PointerFilter, Transform2d,
        layout::{LayoutPass, Overflow, ViewportMetrics},
    };

    const SCALE: f32 = 1.5;
    let logical = SIDE as f32 / SCALE;
    let screen = UiSurface::ScreenOverlay {
        width: logical,
        height: logical,
        scale_factor: SCALE,
    };
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let material = register_solid_material(
        &device,
        &mut renderer,
        "@test/padding-box",
        TARGET,
        true,
        true,
    );
    let mut tree = UiTree::new();
    let pass_through =
        NodeStyle::default().with(|style| style.pointer_filter = PointerFilter::IgnoreSelf);
    let root = tree.spawn(NodeKind::Box, pass_through.clone());
    let mut text = TextLayoutCache::new();
    tree.layout(LayoutPass::new(ViewportMetrics::new([logical; 2])).for_surface(screen));
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, logical, logical))
        .unwrap();
    let mut children = Vec::new();
    for (bounds, rotation, single_axis) in [
        (Rect::new(4.1, 10.2, 30.9, 30.4), 0.0, false),
        (Rect::new(55.1, 26.2, 17.0, 12.0), 0.47, true),
    ] {
        let clipper = tree
            .spawn_child(
                root,
                NodeKind::Box,
                pass_through.clone().with(|style| {
                    style.clip_children = !single_axis;
                    style.overflow_x = Overflow::Hidden;
                    style.corners = Corners {
                        top_left: 12.0,
                        top_right: 6.0,
                        bottom_right: 8.0,
                        bottom_left: 11.0,
                    };
                    style.border_width_overrides = [Some(1.05), Some(2.2), Some(4.1), Some(1.5)];
                }),
            )
            .unwrap();
        let mut clipper_node = tree.node_mut(clipper).unwrap();
        clipper_node.set_bounds(bounds).unwrap();
        clipper_node
            .set_transform(Transform2d {
                rotation,
                ..Default::default()
            })
            .unwrap();
        let child = tree
            .spawn_child(
                clipper,
                NodeKind::Custom {
                    material,
                    vertex_count: 4,
                },
                NodeStyle::default(),
            )
            .unwrap();
        let mut node = tree.node_mut(child).unwrap();
        node.set_bounds(Rect::new(
            bounds.x - 5.0,
            bounds.y - 8.0,
            bounds.width + 10.0,
            bounds.height + 16.0,
        ))
        .unwrap();
        node.set_material_parameters(Some(bytemuck::bytes_of(&Color::WHITE)))
            .unwrap();
        children.push(child);
    }

    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut text,
        &mut PaintCache::new(),
        SCALE,
        &mut list,
    );
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, screen)
        .unwrap();
    assert_eq!(stats.custom_materials, 2);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [ortho_projection(logical, logical)],
        (TARGET, None),
    );
    let mut coverage = [0; 2];
    for y in 0..SIDE {
        for x in 0..SIDE {
            let point = [(x as f32 + 0.5) / SCALE, (y as f32 + 0.5) / SCALE];
            let hit = tree.hit_test(root, point);
            let pixel = at(&pixels, x, y);
            assert_eq!(
                pixel[3] >= 128,
                hit.is_some(),
                "CPU {hit:?} vs GPU {pixel:?} at {x},{y}"
            );
            if let Some(hit) = hit {
                coverage[usize::from(hit == children[1])] += 1;
            }
        }
    }
    assert!(
        coverage[0] > 1000 && coverage[1] > 500,
        "visible pixels {coverage:?}"
    );
    // The left hairline of the rounded panel consumes two physical pixels after snapping.
    assert_eq!(at(&pixels, 7, 37), [0; 4]);
    assert_eq!(at(&pixels, 8, 37), [255; 4]);
    assert_eq!(at(&pixels, 49, 37), [255; 4]);
    assert_eq!(at(&pixels, 50, 37), [0; 4]);
    // A point beyond the layout box remains hittable on the rotated strip's open axis.
    let below = tree.world_affine(children[1]).unwrap().point([12.75, 24.0]);
    assert_eq!(tree.hit_test(root, below), Some(children[1]));
    println!(
        "{} pixel centers agree, visible clip pixels {coverage:?}",
        SIDE * SIDE
    );
}

#[test]
fn translated_and_deeply_inset_padding_clips_share_the_painted_contour() {
    use fret_core::{
        PointerFilter, Transform2d,
        layout::{LayoutPass, Overflow, ViewportMetrics},
    };
    use fret_render::{BorderWidths, QuadPaint};

    const SCALE: f32 = 1.5;
    let logical = SIDE as f32 / SCALE;
    let surface = UiSurface::ScreenOverlay {
        width: logical,
        height: logical,
        scale_factor: SCALE,
    };
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let material = register_solid_material(
        &device,
        &mut renderer,
        "@test/translated-padding",
        TARGET,
        true,
        true,
    );
    let mut state = renderer.create_pass_state();
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    for (rect, shift, single_axis, border, radius, outside, inside) in [
        (
            Rect::new(2.0, 8.0, 20.0, 20.0),
            1.0_f32 / 3.0,
            true,
            [2.0, 4.0, 0.0, 0.0],
            0.0,
            [6, 20],
            [27, 20],
        ),
        (
            Rect::new(8.0, 8.0, 20.0, 20.0),
            0.0,
            false,
            [16.0, 0.0, 0.0, 0.0],
            10.0,
            [36, 12],
            [36, 24],
        ),
    ] {
        let mut tree = UiTree::new();
        let corners = Corners::all(radius);
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.pointer_filter = PointerFilter::IgnoreSelf;
                style.clip_children = !single_axis;
                style.overflow_x = Overflow::Hidden;
                style.border_width_overrides = border.map(Some);
                style.corners = corners;
            }),
        );
        tree.layout(LayoutPass::new(ViewportMetrics::new([logical; 2])).for_surface(surface));
        let mut node = tree.node_mut(root).unwrap();
        node.set_bounds(rect).unwrap();
        node.set_transform(Transform2d {
            translate: [shift, 0.0],
            ..Default::default()
        })
        .unwrap();
        let child = tree
            .spawn_child(
                root,
                NodeKind::Custom {
                    material,
                    vertex_count: 4,
                },
                NodeStyle::default(),
            )
            .unwrap();
        let mut node = tree.node_mut(child).unwrap();
        node.set_bounds(Rect::new(0.0, 0.0, logical, logical))
            .unwrap();
        node.set_material_parameters(Some(bytemuck::bytes_of(&Color::WHITE)))
            .unwrap();
        extract_draw_list(&tree, root, &mut text, &mut paint, SCALE, &mut list);
        renderer
            .prepare(&mut state, &queue, &list, TARGET, surface)
            .unwrap();
        let render = |renderer: &WgpuUiRenderer, state: &UiPassState| {
            render_pixels(
                &device,
                &queue,
                renderer,
                state,
                [ortho_projection(logical, logical)],
                (TARGET, None),
            )
        };
        let pixels = render(&renderer, &state);
        for ([x, y], accepted) in [(outside, false), (inside, true)] {
            let point = [x, y].map(|p| (p as f32 + 0.5) / SCALE);
            assert_eq!(tree.hit_test(root, point), accepted.then_some(child));
            assert_eq!(at(&pixels, x, y), if accepted { [255; 4] } else { [0; 4] });
        }
        if !single_axis {
            let mut quad = DrawList::new();
            let decoration = quad.push_decoration(&fret_render::QuadDecoration {
                background_clip: fret_render::BackgroundClip::PaddingBox,
                ..Default::default()
            });
            quad.push_quad(
                rect,
                Color::WHITE,
                BorderWidths(border),
                1.0,
                QuadPaint {
                    corners,
                    decoration: Some(decoration),
                    ..Default::default()
                },
            );
            renderer
                .prepare(&mut state, &queue, &quad, TARGET, surface)
                .unwrap();
            let painted = render(&renderer, &state);
            assert_eq!(
                painted, pixels,
                "the asymmetric clip must match the painted padding box"
            );
        }
    }
}

#[test]
fn sharp_inner_border_accepts_a_scissor_only_material() {
    use fret_render::{BorderWidths, ClipShape};

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let material = register_solid_material(
        &device,
        &mut renderer,
        "@test/sharp-inner-border",
        TARGET,
        false,
        true,
    );
    let bounds = Rect::new(8.0, 8.0, 32.0, 32.0);
    let mut list = DrawList::new();
    list.push(DrawCmd::PushClip(ClipShape::padding_box(
        bounds,
        Corners::all(6.0),
        BorderWidths([8.0, 9.0, 0.0, 3.0]),
        [true; 2],
    )));
    solid_material(&mut list, material, bounds, Color::WHITE, 1.0);
    list.push(DrawCmd::PopClip);
    let mut state = renderer.create_pass_state();
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 15, 8), [0; 4]);
    assert_eq!(at(&pixels, 16, 8), [255; 4]);
    assert_eq!(at(&pixels, 30, 36), [255; 4]);
    assert_eq!(at(&pixels, 31, 36), [0; 4]);
    assert_eq!(at(&pixels, 30, 37), [0; 4]);
}

#[test]
fn unscaled_asymmetric_padding_clip_matches_the_painted_edge_alpha() {
    use fret_render::{BorderWidths, QuadPaint};

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let material = register_solid_material(
        &device,
        &mut renderer,
        "@test/unscaled-asymmetric-padding",
        TARGET,
        true,
        true,
    );
    let bounds = Rect::new(8.0, 8.0, 48.0, 40.0);
    let corners = Corners::all(1.0);
    let border = BorderWidths([1.0, 0.0, 0.0, 0.0]);
    let mut list = DrawList::new();
    list.push_quad(
        bounds,
        Color::WHITE,
        border,
        1.0,
        QuadPaint {
            corners,
            ..Default::default()
        },
    );
    let other = bounds.translated([0.0, 48.0]);
    let shape = ClipBox::padding_box(other, corners, border, [true; 2]);
    assert!(shape.resolve(None).outer_boundary().is_none());
    list.push(DrawCmd::PushClip(ClipShape::Box(shape)));
    solid_material(&mut list, material, other, Color::WHITE, 1.0);
    list.push(DrawCmd::PopClip);
    let mut state = renderer.create_pass_state();
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    let outer = at(&pixels, 55, 8)[3];
    let clipped = at(&pixels, 55, 56)[3];
    assert!((201..=203).contains(&outer), "outer edge alpha {outer}");
    assert!(
        clipped.abs_diff(outer) <= 1,
        "clip alpha {clipped}, painted alpha {outer}"
    );
}

#[test]
fn deductions_below_binary16_precision_still_select_the_inset_contour() {
    use fret_render::BorderWidths;

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let k = 2.0_f32.powi(-26);
    let shape = ClipBox::padding_box(
        Rect::new(0.0, 0.0, 16.0 * k, 16.0 * k),
        Corners {
            top_left: 8.0 * k,
            ..Default::default()
        },
        BorderWidths([3.0 * k, 0.0, 0.0, 0.0]),
        [true; 2],
    );
    let contour = shape.resolve(None);
    assert_eq!(contour.insets, [0; 2]);
    assert!(contour.is_elliptical());
    assert!(contour.outer_boundary().is_none());
    let mut transform = IDENTITY;
    transform[0][0] = 4.0 / k;
    transform[1][1] = 4.0 / k;
    let mut list = DrawList::new();
    list.push_transform(transform);
    list.push(DrawCmd::PushClip(ClipShape::Box(shape)));
    list.push(DrawCmd::PopTransform);
    list.push(quad(Rect::new(0.0, 0.0, 64.0, 64.0), Color::WHITE));
    list.push(DrawCmd::PopClip);
    let mut state = renderer.create_pass_state();
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    for ((x, y), inside) in [((13, 17), false), ((24, 17), true)] {
        let point = [x, y].map(|pixel| (pixel as f32 + 0.5) * k / 4.0);
        assert_eq!(contour.contains(point), inside);
        assert_eq!(at(&pixels, x, y)[3] >= 128, inside, "pixel at {x},{y}");
    }
}

#[test]
fn thin_elliptical_padding_radius_survives_axis_scaling() {
    use fret_render::BorderWidths;

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let bounds = Rect::new(8.0, 0.0, 2048.0, 16.0);
    let shape = ClipBox::padding_box(
        bounds,
        Corners {
            top_left: 5.0 + 1.0 / 1024.0,
            ..Default::default()
        },
        BorderWidths([2.0, 0.0, 5.0, 0.0]),
        [true; 2],
    );
    let mut transform = IDENTITY;
    transform[1][1] = 4096.0;
    transform[3][1] = 16.0 - 5.0 * 4096.0;
    let mut list = DrawList::new();
    list.push_transform(transform);
    list.push(DrawCmd::PushClip(ClipShape::Box(shape)));
    list.push(DrawCmd::PopTransform);
    list.push(quad(Rect::new(0.0, 0.0, 32.0, 32.0), Color::WHITE));
    list.push(DrawCmd::PopClip);
    let mut state = renderer.create_pass_state();
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert!(!shape.resolve(None).contains([10.5, 5.0 + 0.5 / 4096.0]));
    assert_eq!(at(&pixels, 10, 16), [0; 4]);
    assert_eq!(at(&pixels, 14, 16), [255; 4]);
    assert_eq!(at(&pixels, 12, 22), [255; 4]);
}

#[test]
fn rounded_padding_clip_matches_the_painted_inner_edge_alpha() {
    use fret_render::{BorderWidths, ClipShape, QuadPaint};

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let material = register_solid_material(
        &device,
        &mut renderer,
        "@test/inner-edge",
        TARGET,
        true,
        true,
    );
    let mut list = DrawList::new();
    let bounds = Rect::new(8.0, 8.0, 24.0, 24.0);
    let corners = Corners::all(2.0);
    let border = BorderWidths::all(1.0);
    let decoration = list.push_decoration(&fret_render::QuadDecoration {
        background_clip: fret_render::BackgroundClip::PaddingBox,
        ..Default::default()
    });
    list.push_quad(
        bounds,
        Color::WHITE,
        border,
        1.0,
        QuadPaint {
            corners,
            decoration: Some(decoration),
            ..QuadPaint::default()
        },
    );
    let other = bounds.translated([40.0, 0.0]);
    list.push(DrawCmd::PushClip(ClipShape::padding_box(
        other, corners, border, [true; 2],
    )));
    solid_material(&mut list, material, other, Color::WHITE, 1.0);
    list.push(DrawCmd::PopClip);
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    let edge = at(&pixels, 9, 9)[3];
    assert!(
        (201..=203).contains(&edge),
        "expected fractional quarter-circle coverage: {edge}"
    );
    for y in 8..32 {
        for x in 8..32 {
            assert!(
                at(&pixels, x, y)[3].abs_diff(at(&pixels, x + 40, y)[3]) <= 1,
                "inner-edge coverage differed at {x},{y}"
            );
        }
    }
}

#[test]
fn shaped_clip_bounds_cull_quads_and_keep_disjoint_draws_batchable() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let white = texture(
        &device,
        1,
        1,
        FORMAT,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    );
    put(&queue, &white, &[255; 4]);
    renderer
        .register_external_texture(TextureId(1), texture_desc(&white))
        .unwrap();

    let rotation = (glam::Mat4::from_translation(glam::vec3(32.0, 16.0, 0.0))
        * glam::Mat4::from_rotation_z(std::f32::consts::FRAC_PI_4))
    .to_cols_array_2d();
    for (matrix, shape) in [
        (
            IDENTITY,
            ClipShape::new(Rect::new(16.0, 16.0, 32.0, 32.0), Corners::all(8.0)),
        ),
        (rotation, ClipShape::rect(Rect::new(0.0, 0.0, 24.0, 24.0))),
    ] {
        let outside = Rect::new(80.0, 16.0, 24.0, 24.0);
        let mut list = DrawList::new();
        list.push_transform(matrix);
        list.push(DrawCmd::PushClip(shape));
        list.push(DrawCmd::PopTransform);
        list.push(sprite(
            1,
            Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32),
            RED,
        ));
        list.push(quad(outside, Color::WHITE));
        list.push(DrawCmd::PopClip);
        list.push(quad(outside, BLUE));
        list.push(sprite(1, outside, GREEN));
        let stats = renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap();
        assert_eq!(
            (
                stats.quad_instances,
                stats.sprite_instances,
                stats.draw_calls
            ),
            (1, 2, 2)
        );
        let pixels = render_pixels(
            &device,
            &queue,
            &renderer,
            &state,
            [projection()],
            (TARGET, None),
        );
        assert_eq!(at(&pixels, 32, 32), [255, 0, 0, 255]);
        assert_eq!(at(&pixels, 88, 24), [0, 255, 0, 255]);
    }
}

#[test]
fn rounded_textures_cull_in_surface_space_and_upload_only_live_clips() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let white = texture(
        &device,
        1,
        1,
        FORMAT,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    );
    put(&queue, &white, &[255; 4]);
    let texture = TextureId(1);
    renderer
        .register_external_texture(texture, texture_desc(&white))
        .unwrap();

    let mut list = DrawList::new();
    let bounds = Rect::new(0.0, 0.0, 14.0, 14.0);
    let corners = Corners::all(5.0);
    list.push(DrawCmd::PushClip(ClipShape::new(
        Rect::new(4.0, 60.0, 50.0, 40.0),
        corners,
    )));
    list.push(sprite(texture.0, bounds, RED));
    list.push(DrawCmd::PopClip);

    let mut clip_transform = IDENTITY;
    clip_transform[3] = [32.0, 8.0, 0.0, 1.0];
    list.push_transform(clip_transform);
    list.push(DrawCmd::PushClip(ClipShape::new(
        Rect::new(4.0, 4.0, 34.0, 46.0),
        corners,
    )));
    list.push(DrawCmd::PopTransform);
    for (x, y, is_external) in [
        (12.0, 18.0, false),
        (40.0, 18.0, false),
        (72.0, 38.0, true),
        (50.0, 38.0, true),
    ] {
        let mut transform = IDENTITY;
        // Local z affects surface x for the inverse clip, but the draw lies on z=0.
        transform[2][0] = 0.5;
        transform[3] = [x, y, 0.0, 1.0];
        list.push_transform(transform);
        if is_external {
            list.push_external_texture(bounds, texture, UvRect::FULL, BLUE, corners);
        } else {
            list.push_sprite(
                bounds,
                texture,
                UvRect::FULL,
                GREEN,
                fret_render::TexturePaint {
                    corners,
                    ..Default::default()
                },
            );
        }
        list.push(DrawCmd::PopTransform);
    }
    list.push(DrawCmd::PopClip);

    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!((stats.sprite_instances, stats.external_textures), (1, 1));
    // Two drawables, their shared parent clip, and each drawable's own corners.
    assert_eq!(stats.instance_upload_bytes, 2 * 64 + 3 * 112);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 47, 25), [0, 255, 0, 255]);
    assert_eq!(at(&pixels, 57, 45), [0, 0, 255, 255]);
    for (x, y) in [(19, 25), (79, 45), (40, 18), (50, 38)] {
        assert_eq!(at(&pixels, x, y), [0; 4]);
    }
}

#[test]
fn rectangular_clip_ancestors_fold_into_the_live_clip_head() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let side = SIDE as f32;
    let shapes = [
        ClipShape::rect(Rect::new(20.0, 0.0, side - 20.0, side)),
        ClipShape::new(Rect::new(16.0, 16.0, 48.0, 48.0), Corners::all(20.0)),
        ClipShape::rect(Rect::new(0.0, 0.0, 52.0, side)),
        ClipShape::rect(Rect::new(0.0, 0.0, side, 56.0)),
    ];
    for shape in shapes {
        list.push(DrawCmd::PushClip(shape));
    }
    list.push(quad(Rect::new(0.0, 0.0, side, side), RED));
    for _ in shapes {
        list.push(DrawCmd::PopClip);
    }
    list.push(quad(Rect::new(88.0, 80.0, 16.0, 16.0), BLUE));

    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!((stats.quad_instances, stats.draw_calls), (2, 1));
    // The cumulative rectangle and the rounded contour are the two live clip records.
    assert_eq!(stats.instance_upload_bytes, 2 * 64 + 2 * 112);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 40, 40), [255, 0, 0, 255]);
    for (x, y) in [(19, 40), (52, 40), (40, 56), (22, 18)] {
        assert_eq!(at(&pixels, x, y), [0; 4], "pixel at {x}, {y}");
    }
    assert_eq!(at(&pixels, 92, 84), [0, 0, 255, 255]);
}

#[test]
fn strictly_contained_quad_skips_the_round_clip_upload() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let clip = ClipShape::new(Rect::new(8.0, 8.0, 72.0, 64.0), Corners::all(8.0));
    let mut list = DrawList::new();
    // The safe inner box starts at x=17 (left edge, radius, and one-pixel margin).
    for (x, expected_bytes) in [(18.0, 64), (17.0, 64 + 112), (4.0, 64 + 112)] {
        list.clear();
        list.push(DrawCmd::PushClip(clip));
        list.push(quad(Rect::new(x, 26.0, 16.0, 12.0), GREEN));
        list.push(DrawCmd::PopClip);
        let stats = renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap();
        assert_eq!(stats.quad_instances, 1);
        assert_eq!(
            stats.instance_upload_bytes, expected_bytes,
            "quad starts at x={x}"
        );
        let pixels = render_pixels(
            &device,
            &queue,
            &renderer,
            &state,
            [projection()],
            (TARGET, None),
        );
        assert_eq!(at(&pixels, x as u32 + 5, 32), [0, 255, 0, 255]);
        assert_eq!(at(&pixels, 6, 32), [0; 4]);
    }
}

#[test]
fn rounded_tree_clips_cover_child_quads_glyphs_sprites_and_external_textures() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let white = texture(
        &device,
        1,
        1,
        FORMAT,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    );
    put(&queue, &white, &[255; 4]);
    let id = TextureId(1);
    renderer
        .register_external_texture(id, texture_desc(&white))
        .unwrap();

    let mut text = TextLayoutCache::new();
    let fonts = text.font_collection_mut();
    let families = fonts.register_fonts(Blob::new(Arc::new(font_test_data::AHEM)), None);
    fonts.set_generic_families(
        GenericFamily::SansSerif,
        families.into_iter().map(|(id, _)| id),
    );
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32)))
        .unwrap();
    let mut panels = Vec::new();
    for (x, y, kind, color) in [
        (8, 8, NodeKind::Box, RED),
        (68, 8, NodeKind::Text("A".into()), Color::WHITE),
        (
            8,
            68,
            NodeKind::Sprite {
                texture: id,
                uv: UvRect::FULL,
                nine_slice: None,
            },
            GREEN,
        ),
        (
            68,
            68,
            NodeKind::viewport(Some(id), UvRect::FULL, false),
            BLUE,
        ),
    ] {
        let panel = tree
            .spawn_child(
                root,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.clip_children = true;
                }),
            )
            .unwrap();
        let background = if matches!(kind, NodeKind::Box) {
            color
        } else {
            Color::TRANSPARENT
        };
        let child = tree
            .spawn_child(
                panel,
                kind,
                NodeStyle::default().with(|style| {
                    style.background = background;
                    style.text_color = color;
                    style.tint = color;
                }),
            )
            .unwrap();
        let bounds = Rect::new(x as f32, y as f32, 48.0, 48.0);
        tree.node_mut(panel)
            .and_then(|mut node| node.set_bounds(bounds))
            .unwrap();
        tree.node_mut(child)
            .and_then(|mut node| node.set_bounds(bounds))
            .unwrap();
        if matches!(tree.kind(child), Some(NodeKind::Text(_))) {
            tree.node_mut(child)
                .and_then(|mut node| {
                    node.set_text_style(Some(TextStyle::default().with(|style| {
                        style.font_size = Length::Px(48.0);
                        style.wrap = false;
                    })))
                })
                .unwrap();
        }
        panels.push((panel, x, y));
    }

    let mut list = DrawList::new();
    for radius in [0.0, 20.0] {
        for &(panel, _, _) in &panels {
            tree.node_mut(panel)
                .and_then(|mut node| {
                    node.edit_style(|style| {
                        style.corners = Corners {
                            top_left: radius,
                            ..Corners::default()
                        };
                    })
                })
                .unwrap();
        }
        extract_draw_list(
            &tree,
            root,
            &mut text,
            &mut PaintCache::new(),
            1.0,
            &mut list,
        );
        let stats = renderer
            .prepare_with_resolver(&mut state, &queue, &list, TARGET, SURFACE, &text)
            .unwrap();
        assert_eq!(
            (
                stats.quad_instances,
                stats.glyph_instances,
                stats.sprite_instances,
                stats.external_textures
            ),
            (1, 1, 1, 1)
        );
        assert_eq!(stats.draw_calls, 4);
        let pixels = render_pixels(
            &device,
            &queue,
            &renderer,
            &state,
            [projection()],
            (TARGET, None),
        );
        for &(_, x, y) in &panels {
            let corner = at(&pixels, x + 1, y + 1);
            let square_corner = at(&pixels, x + 45, y + 2);
            assert_eq!(
                corner[3],
                if radius == 0.0 { 255 } else { 0 },
                "rounded corner of panel at {x}, {y}"
            );
            assert_eq!(square_corner[3], 255, "square corner of panel at {x}, {y}");
            assert_eq!(at(&pixels, x + 24, y + 24)[3], 255);
        }
    }
    assert_no_upload(
        renderer
            .prepare_with_resolver(&mut state, &queue, &list, TARGET, SURFACE, &text)
            .unwrap(),
    );
}

#[test]
fn rounded_sprite_and_external_texture_corners_intersect_parent_clips() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let white = texture(
        &device,
        1,
        1,
        FORMAT,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    );
    put(&queue, &white, &[255; 4]);
    renderer
        .register_external_texture(TextureId(1), texture_desc(&white))
        .unwrap();
    let mut list = DrawList::new();
    for (x, external) in [(8.0, false), (68.0, true)] {
        let bounds = Rect::new(x, 8.0, 48.0, 48.0);
        let corners = Corners {
            top_right: 22.0,
            ..Corners::default()
        };
        let texture = TextureId(1);
        let uv = UvRect::FULL;
        let tint = Color::WHITE;
        list.push(DrawCmd::PushClip(ClipShape::new(
            bounds,
            Corners {
                top_left: 22.0,
                ..Corners::default()
            },
        )));
        if external {
            list.push_external_texture(bounds, texture, uv, tint, corners);
        } else {
            list.push_sprite(
                bounds,
                texture,
                uv,
                tint,
                fret_render::TexturePaint {
                    corners,
                    ..Default::default()
                },
            );
        }
        list.push(DrawCmd::PopClip);
    }
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    for x in [8, 68] {
        assert_eq!(at(&pixels, x + 1, 9), [0; 4]);
        assert_eq!(at(&pixels, x + 46, 9), [0; 4]);
        assert_eq!(at(&pixels, x + 24, 9), [255; 4]);
        assert_eq!(at(&pixels, x + 46, 54), [255; 4]);
    }
}

#[test]
fn oriented_and_projective_clips_keep_their_own_transform_and_one_batch() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let c = std::f32::consts::FRAC_1_SQRT_2;
    let rotation = [
        [c, c, 0.0, 0.0],
        [-c, c, 0.0, 0.0],
        IDENTITY[2],
        [64.0, 32.0, 0.0, 1.0],
    ];
    let projective = [
        [1.0, 0.0, 0.0, 1.0 / 64.0],
        IDENTITY[1],
        IDENTITY[2],
        [16.0, 20.0, 0.0, 1.0],
    ];
    let mut list = DrawList::new();
    let cover = Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32);
    let push_transformed_clip = |list: &mut DrawList, matrix, rect| {
        list.push_transform(matrix);
        list.push(DrawCmd::PushClip(ClipShape::rect(rect)));
        list.push(DrawCmd::PopTransform);
    };
    push_transformed_clip(&mut list, rotation, Rect::new(0.0, 0.0, 32.0, 32.0));
    list.push(DrawCmd::PushClip(ClipShape::new(
        Rect::new(60.0, 25.0, 35.0, 56.0),
        Corners::all(4.0),
    )));
    list.push(quad(cover, RED));
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::PopClip);
    push_transformed_clip(&mut list, projective, Rect::new(16.0, 16.0, 40.0, 40.0));
    list.push(quad(cover, GREEN));
    list.push(DrawCmd::PopClip);
    list.push(quad(Rect::new(116.0, 8.0, 5.0, 5.0), BLUE));
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!((stats.quad_instances, stats.draw_calls), (3, 1));
    assert_eq!(stats.instance_upload_bytes, 3 * 64 + 3 * 112);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 64, 54), [255, 0, 0, 255]);
    assert_eq!(at(&pixels, 75, 34), [0; 4], "inside the rotated AABB");
    assert_eq!(
        at(&pixels, 54, 49),
        [0; 4],
        "outside the nested rounded clip"
    );
    assert!(
        (50..205).contains(&at(&pixels, 71, 39)[3]),
        "rotated edge has partial coverage"
    );
    assert_eq!(at(&pixels, 31, 34), [0, 255, 0, 255]);
    assert_eq!(at(&pixels, 36, 55), [0; 4], "inside the projective AABB");
    assert_eq!(
        at(&pixels, 117, 10),
        [0, 0, 255, 255],
        "after both clip chains are popped"
    );
}
