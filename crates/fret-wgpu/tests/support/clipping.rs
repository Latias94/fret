use super::*;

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
    renderer.register_external_texture(TextureId(1), texture_desc(&white));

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
    renderer.register_external_texture(texture, texture_desc(&white));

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
                    nine_slice: None,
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
    renderer.register_external_texture(id, texture_desc(&white));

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
            NodeKind::Viewport {
                texture: id,
                uv: UvRect::FULL,
                interactive: false,
            },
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
    renderer.register_external_texture(TextureId(1), texture_desc(&white));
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
                    nine_slice: None,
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
