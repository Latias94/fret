use fret_render::{
    AxisStretchMode, BorderColors, BorderWidths, Color, DamageRegion, DrawCmd, DrawList,
    NineSliceInsets, NineSliceStyle, QuadDecoration, QuadPaint, Rect, SpriteRadialFill, TextureFit,
    TextureId, TexturePaint, TextureSampling, UiSurface, UvRect, font_resolver,
    map_sprite_local_to_uv,
};
use fret_wgpu::{TextureSamplerDesc, UiPassState, WgpuUiRenderer, ortho_projection};

use super::{
    FORMAT, SIDE, SURFACE, TARGET, assert_no_upload, at, external, headless_gpu, projection, put,
    render_pixels, sprite, texture, texture_desc,
};

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const WHITE: [u8; 4] = [255; 4];

#[test]
fn rendering_hooks_match_cpu_and_gpu_at_atlas_edges_and_border_miters() {
    use fret_cpu::{CpuPixelFormat, CpuTarget, CpuTexture, CpuUiRenderer};
    use fret_wgpu::PassTargetKey;

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let target = PassTargetKey::new(wgpu::TextureFormat::Rgba8UnormSrgb);
    let id = TextureId(1);
    let colors = [RED, GREEN, BLUE, WHITE];
    let texels: Vec<u8> = colors.into_iter().chain(colors).flatten().collect();
    let atlas = texture(
        &device,
        4,
        2,
        FORMAT,
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    put(&queue, &atlas, &texels);
    renderer
        .register_external_texture(id, texture_desc(&atlas))
        .unwrap();

    let mut list = DrawList::new();
    let [left, right, top, bottom] = colors.map(|[r, g, b, a]| Color::from_srgb8(r, g, b, a));
    let decoration = list.push_decoration(&QuadDecoration {
        border_colors: Some(BorderColors {
            left,
            right,
            top,
            bottom,
        }),
        ..QuadDecoration::default()
    });
    list.push_quad(
        Rect::new(12.0, 10.0, 104.0, 48.0),
        Color::from_srgb8(20, 24, 32, 255),
        BorderWidths([4.0, 8.0, 10.0, 6.0]),
        1.0,
        QuadPaint {
            decoration: Some(decoration),
            ..QuadPaint::default()
        },
    );
    // Reverse the fractional atlas range. The first and last texels overlap it only partly.
    let uv = UvRect {
        u0: 0.79,
        u1: 0.21,
        ..UvRect::FULL
    };
    let nearest = TexturePaint {
        sampling: TextureSampling::Nearest,
        ..TexturePaint::default()
    };
    for (row, push) in [DrawList::push_sprite, DrawList::push_external_texture_paint]
        .into_iter()
        .enumerate()
    {
        let y = 66.0 + 22.0 * row as f32;
        push(
            &mut list,
            Rect::new(12.0, y, 32.0, 16.0),
            id,
            uv,
            Color::WHITE,
            TexturePaint::default(),
        );
        push(
            &mut list,
            Rect::new(48.0, y, 32.0, 16.0),
            id,
            uv,
            Color::WHITE,
            nearest,
        );
    }
    for bounds in [
        Rect::new(88.0, 66.0, 20.0, 16.0),
        Rect::new(110.0, 66.0, 2.0, 5.0),
    ] {
        list.push_fitted_sprite(
            bounds,
            id,
            UvRect::FULL,
            Color::WHITE,
            nearest,
            TextureFit::ScaleDown,
        );
    }
    let mut state = renderer.create_pass_state();
    renderer
        .prepare(&mut state, &queue, &list, target, SURFACE)
        .unwrap();
    let gpu = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (target, None),
    );

    let mut cpu = CpuUiRenderer::new();
    cpu.register_texture(id, CpuTexture::from_rgba8(4, 2, &texels).unwrap());
    let mut bytes = vec![0; gpu.len() * 4];
    cpu.render(
        &list,
        CpuTarget {
            pixels: &mut bytes,
            width: SIDE,
            height: SIDE,
            stride: SIDE as usize * 4,
            format: CpuPixelFormat::Rgba8Srgb,
            scale_factor: 1.0,
        },
        DamageRegion::FULL,
        &font_resolver(|_| None),
    )
    .unwrap();
    let cpu = bytes.as_chunks::<4>().0;
    let diff: Vec<[u8; 4]> = gpu
        .iter()
        .zip(cpu)
        .map(|(a, b)| std::array::from_fn(|i| a[i].abs_diff(b[i])))
        .collect();
    super::paint_slots::write_parity_artifacts("render-hooks", &gpu, cpu, &diff);

    for ([x, y], color) in [
        ([13, 35], RED),
        ([112, 35], GREEN),
        ([64, 14], BLUE),
        ([64, 55], WHITE),
        ([13, 12], BLUE),
        ([48, 72], WHITE),
        ([79, 72], RED),
        ([48, 94], WHITE),
        ([79, 94], RED),
        ([88, 73], [0; 4]),
        ([96, 73], RED),
        ([110, 68], GREEN),
        ([111, 68], WHITE),
    ] {
        assert_eq!(at(&gpu, x, y), color, "({x}, {y})");
    }
    assert_ne!(at(&gpu, 12, 72), WHITE);
    assert_ne!(at(&gpu, 12, 94), WHITE);
    assert!(
        diff.iter().flatten().all(|&error| error <= 2),
        "largest channel delta {:?}",
        diff.iter().flatten().max()
    );
}

#[test]
fn straight_alpha_srgb_sprite_upload_filters_linear_premultiplied_texels() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let base = [200, 0, 0, 128, 0, 255, 0, 0];
    let mip = [0, 0, 255, 128];
    let texture = TextureId(1);
    let sampler = TextureSamplerDesc {
        mipmap_filter: wgpu::MipmapFilterMode::Linear,
        ..TextureSamplerDesc::LINEAR
    };
    renderer
        .register_external_texture(
            texture,
            fret_wgpu::upload_srgb_sprite(
                &device,
                &queue,
                Some("Straight-alpha fringe fixture"),
                [2, 1],
                &[&base, &mip],
                sampler,
            )
            .unwrap(),
        )
        .unwrap();
    let mut list = DrawList::new();
    list.push_sprite(
        Rect::new(0.0, 0.0, 9.0, 3.0),
        texture,
        UvRect::FULL,
        Color::WHITE,
        Default::default(),
    );
    list.push_sprite(
        Rect::new(0.0, 8.0, 1.0, 1.0),
        texture,
        UvRect::FULL,
        Color::WHITE,
        Default::default(),
    );
    list.push_sprite(
        Rect::new(0.0, 16.0, 2.0, 1.0),
        texture,
        UvRect {
            u1: 1.5,
            ..UvRect::FULL
        },
        Color::WHITE,
        Default::default(),
    );
    let mut state = renderer.create_pass_state();
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!((stats.sprite_instances, stats.draw_calls), (3, 1));
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    let [r, g, b, a] = at(&pixels, 4, 1);
    assert_eq!(
        (g, b, a),
        (0, 0, 64),
        "transparent green leaked: {r}/{g}/{b}/{a}"
    );
    let expected = (Color::from_srgb8(200, 0, 0, 128).r * 64.0).round() as u8;
    assert!(
        r.abs_diff(expected) <= 1,
        "linear-premultiplied midpoint was {r}, expected {expected}"
    );
    assert_eq!(at(&pixels, 8, 1), [0; 4]);
    let [r, g, b, a] = at(&pixels, 0, 8);
    assert_eq!((r, g, a), (0, 0, 128));
    assert!(b.abs_diff(128) <= 1, "linear premultiplied mip was {b}");
    let [r, g, b, a] = at(&pixels, 0, 16);
    assert_eq!(g, 0);
    assert!(
        (20..=26).contains(&r) && (71..=79).contains(&b) && (111..=118).contains(&a),
        "hardware trilinear blend was {r}/{g}/{b}/{a}"
    );
}

#[test]
fn sprite_fit_uses_atlas_region_extent_and_crops_cover_at_the_destination() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let atlas = texture(
        &device,
        12,
        8,
        FORMAT,
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let texels: [[u8; 4]; 96] = std::array::from_fn(|index| match (index % 12, index / 12) {
        (1, 2..=3) => RED,
        (2 | 3 | 5, 2..=3) => GREEN,
        (4, 2..=3) => BLUE,
        (6, 2..=3) => WHITE,
        _ => [255, 0, 255, 255],
    });
    put(&queue, &atlas, bytemuck::cast_slice(&texels));
    let id = TextureId(12);
    renderer
        .register_external_texture(
            id,
            texture_desc(&atlas).with(|desc| desc.sampler = TextureSamplerDesc::default()),
        )
        .unwrap();
    let uv = UvRect {
        u0: 1.0 / 12.0,
        v0: 0.25,
        u1: 7.0 / 12.0,
        v1: 0.5,
    };
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    for (x, fit) in [
        (10.0, TextureFit::Fill),
        (46.0, TextureFit::Contain),
        (82.0, TextureFit::Cover),
    ] {
        list.push_fitted_sprite(
            Rect::new(x, 14.0, 24.0, 24.0),
            id,
            uv,
            Color::WHITE,
            Default::default(),
            fit,
        );
    }
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!((stats.sprite_instances, stats.draw_calls), (3, 1));
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 11, 15), RED);
    assert_eq!(at(&pixels, 32, 36), WHITE);
    assert_eq!(at(&pixels, 47, 21), [0; 4]);
    assert_eq!(at(&pixels, 47, 22), RED);
    assert_eq!(at(&pixels, 68, 29), WHITE);
    assert_eq!(at(&pixels, 68, 30), [0; 4]);
    assert_eq!(at(&pixels, 81, 14), [0; 4]);
    assert_eq!(at(&pixels, 82, 14), GREEN);
    assert_eq!(at(&pixels, 105, 37), BLUE);
    assert_eq!(at(&pixels, 106, 37), [0; 4]);
    assert_no_upload(
        renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap(),
    );

    let replacement = texture(
        &device,
        8,
        8,
        FORMAT,
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    put(&queue, &replacement, bytemuck::cast_slice(&[WHITE; 64]));
    assert!(
        renderer
            .update_external_texture(id, texture_desc(&replacement))
            .unwrap()
    );
    assert_no_upload(
        renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap(),
    );
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 47, 21), WHITE);
}

#[test]
fn hidpi_atlas_keeps_asymmetric_nine_slice_borders_the_same_logical_width() {
    let (adapter, device, queue) = headless_gpu();
    let atlas = texture(
        &device,
        16,
        16,
        FORMAT,
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let texels: [[u8; 4]; 256] = std::array::from_fn(|index| match (index % 16, index / 16) {
        (2..=5, 2..=13) => RED,
        (12..=13, 2..=13) => BLUE,
        (6..=11, 2..=3) => WHITE,
        (6..=11, 10..=13) => [255, 255, 0, 255],
        (6..=11, 4..=9) => GREEN,
        _ => [255, 0, 255, 255],
    });
    put(&queue, &atlas, bytemuck::cast_slice(&texels));
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let id = TextureId(1);
    renderer
        .register_external_texture(
            id,
            texture_desc(&atlas).with(|desc| desc.sampler = TextureSamplerDesc::default()),
        )
        .unwrap();
    let uv = UvRect {
        u0: 2.0 / 16.0,
        v0: 2.0 / 16.0,
        u1: 14.0 / 16.0,
        v1: 14.0 / 16.0,
    };
    let nine_slice = Some(NineSliceInsets {
        left: 4.0,
        right: 2.0,
        top: 2.0,
        bottom: 4.0,
        inset_scale: 2.0,
    });
    let mut list = DrawList::new();
    list.push_sprite(
        Rect::new(8.0, 8.0, 24.0, 16.0),
        id,
        uv,
        Color::WHITE,
        fret_render::TexturePaint {
            nine_slice,
            ..Default::default()
        },
    );

    for scale in [1, 2] {
        let logical_size = (SIDE / scale) as f32;
        let surface = UiSurface::Offscreen {
            width: logical_size,
            height: logical_size,
            scale_factor: scale as f32,
        };
        let stats = renderer
            .prepare(&mut state, &queue, &list, TARGET, surface)
            .unwrap();
        assert_eq!((stats.sprite_instances, stats.draw_calls), (1, 1));
        let pixels = render_pixels(
            &device,
            &queue,
            &renderer,
            &state,
            [ortho_projection(logical_size, logical_size)],
            (TARGET, None),
        );
        let (x, y) = (20 * scale, 16 * scale);
        assert_eq!(at(&pixels, 10 * scale - 1, y), RED);
        assert_eq!(at(&pixels, 10 * scale, y), GREEN);
        assert_eq!(at(&pixels, 31 * scale - 1, y), GREEN);
        assert_eq!(at(&pixels, 31 * scale, y), BLUE);
        assert_eq!(at(&pixels, x, 9 * scale - 1), WHITE);
        assert_eq!(at(&pixels, x, 9 * scale), GREEN);
        assert_eq!(at(&pixels, x, 22 * scale - 1), GREEN);
        assert_eq!(at(&pixels, x, 22 * scale), [255, 255, 0, 255]);
    }
}

#[test]
fn contained_nine_slice_keeps_mip_gradients_at_zero_left_and_top_edges() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let id = TextureId(1);
    let atlas = tiled_texture(&device, &queue, [255, 255, 0, 255]);
    renderer
        .register_external_texture(id, texture_desc(&atlas))
        .unwrap();
    let paint = fret_render::TexturePaint {
        nine_slice: Some(NineSliceInsets {
            left: 0.0,
            right: 2.0,
            top: 0.0,
            bottom: 2.0,
            inset_scale: 2.0,
        }),
        ..Default::default()
    };
    let mut list = DrawList::new();
    for (bounds, u1, v1) in [
        (Rect::new(8.0, 8.0, 8.0, 10.0), 1.0, 0.5),
        (Rect::new(24.0, 8.0, 10.0, 8.0), 0.5, 1.0),
    ] {
        list.push_fitted_sprite(
            bounds,
            id,
            UvRect {
                u1,
                v1,
                ..UvRect::FULL
            },
            Color::WHITE,
            paint,
            TextureFit::Contain,
        );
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
    // The odd fitted edges share derivative quads with fragments in the letterbox.
    for y in 8..18 {
        for x in 8..34 {
            let inside = ((8..16).contains(&x) && (11..15).contains(&y))
                || ((27..31).contains(&x) && (8..16).contains(&y));
            let expected = if inside { [255, 255, 0, 255] } else { [0; 4] };
            assert_eq!(at(&pixels, x, y), expected, "pixel ({x}, {y})");
        }
    }
}

#[test]
fn non_finite_nine_slice_fields_leave_valid_edges_sampling_the_atlas() {
    let (adapter, device, queue) = headless_gpu();
    let atlas = texture(
        &device,
        4,
        1,
        FORMAT,
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    put(
        &queue,
        &atlas,
        bytemuck::cast_slice(&[RED, GREEN, GREEN, BLUE]),
    );
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let texture = TextureId(1);
    renderer
        .register_external_texture(
            texture,
            texture_desc(&atlas).with(|desc| desc.sampler = TextureSamplerDesc::default()),
        )
        .unwrap();
    let mut list = DrawList::new();
    for (y, nine_slice) in [
        (
            8.0,
            NineSliceInsets {
                left: 1.0,
                right: f32::INFINITY,
                top: f32::NAN,
                bottom: f32::NEG_INFINITY,
                inset_scale: f32::NAN,
            },
        ),
        (
            24.0,
            NineSliceInsets {
                left: 1.0,
                ..Default::default()
            },
        ),
        (
            40.0,
            NineSliceInsets {
                left: f32::MAX,
                right: f32::MAX,
                inset_scale: f32::MAX,
                ..Default::default()
            },
        ),
    ] {
        list.push_sprite(
            Rect::new(8.0, y, 16.0, 8.0),
            texture,
            UvRect::FULL,
            Color::WHITE,
            fret_render::TexturePaint {
                nine_slice: Some(nine_slice),
                ..Default::default()
            },
        );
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
    assert_eq!(at(&pixels, 8, 12), RED);
    assert_eq!(at(&pixels, 15, 12), GREEN);
    for x in 8..24 {
        assert_eq!(at(&pixels, x, 12), at(&pixels, x, 28));
    }
    // The edges consume the source while leaving the destination center stretched.
    assert_eq!(at(&pixels, 11, 44), GREEN);
    assert_eq!(at(&pixels, 20, 44), GREEN);
}

#[test]
fn sprite_tiles_and_radial_sweeps_match_cpu_uv_mapping() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let atlas = texture(
        &device,
        8,
        8,
        FORMAT,
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let texels: [[u8; 4]; 64] =
        std::array::from_fn(|index| [(index % 8) as u8 * 32, (index / 8) as u8 * 32, 128, 255]);
    put(&queue, &atlas, bytemuck::cast_slice(&texels));
    let id = TextureId(1);
    renderer
        .register_external_texture(
            id,
            texture_desc(&atlas).with(|desc| desc.sampler = TextureSamplerDesc::default()),
        )
        .unwrap();
    let uv = UvRect {
        u0: 0.125,
        v0: 0.125,
        u1: 0.875,
        v1: 0.875,
    };
    let nine_slice = Some(NineSliceInsets {
        left: 1.0,
        right: 2.0,
        top: 2.0,
        bottom: 1.0,
        inset_scale: 1.0,
    });
    let mut cases = Vec::new();
    use AxisStretchMode::{Stretch, Tile, TileFit};
    for (index, (horizontal_stretch, vertical_stretch, omit_center, nine_slice)) in [
        (Tile, TileFit, false, nine_slice),
        (TileFit, Tile, false, nine_slice),
        (Tile, Stretch, true, nine_slice),
        (Tile, TileFit, false, None),
        (Stretch, Stretch, true, None),
    ]
    .into_iter()
    .enumerate()
    {
        let height = if nine_slice.is_some() { 19.0 } else { 20.0 };
        cases.push((
            Rect::new(4.0 + index as f32 * 24.0, 4.0, 17.0, height),
            uv,
            TextureFit::Fill,
            TexturePaint {
                nine_slice,
                nine_slice_style: NineSliceStyle {
                    horizontal_stretch,
                    vertical_stretch,
                    omit_center,
                },
                ..Default::default()
            },
        ));
    }
    let wide = UvRect {
        v0: 0.25,
        v1: 0.625,
        ..uv
    };
    for (index, (fit, amount, clockwise)) in [
        (TextureFit::Contain, 0.32, true),
        (TextureFit::Cover, 0.32, false),
        (TextureFit::Contain, 0.0, true),
        (TextureFit::Contain, 1.0, false),
    ]
    .into_iter()
    .enumerate()
    {
        cases.push((
            Rect::new(4.0 + index as f32 * 24.0, 32.0, 20.0, 20.0),
            wide,
            fit,
            TexturePaint {
                radial_fill: Some(SpriteRadialFill {
                    amount,
                    start_angle: -0.63,
                    clockwise,
                }),
                ..Default::default()
            },
        ));
    }
    let mut list = DrawList::new();
    for &(bounds, uv, fit, paint) in &cases {
        list.push_fitted_sprite(bounds, id, uv, Color::WHITE, paint, fit);
    }
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!(
        (stats.sprite_instances as usize, stats.draw_calls),
        (cases.len(), 1)
    );
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    for (bounds, uv, fit, paint) in cases {
        for row in bounds.y as u32..(bounds.y + bounds.height) as u32 {
            for column in bounds.x as u32..(bounds.x + bounds.width) as u32 {
                let point = [column as f32 + 0.5, row as f32 + 0.5];
                let expected = map_sprite_local_to_uv(
                    point, bounds, uv, fit, [8.0; 2], paint, false,
                )
                .map_or([0; 4], |sample| {
                    let [x, y] = sample.map(|coord| ((coord * 8.0) as usize).min(7));
                    texels[y * 8 + x]
                });
                assert_eq!(
                    at(&pixels, column, row),
                    expected,
                    "pixel ({column}, {row})"
                );
            }
        }
    }
}

#[test]
fn sprites_and_external_views_repeat_and_blend_mips_without_reuploading_geometry() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let id = TextureId(2);
    let sampler = TextureSamplerDesc {
        address_mode_u: wgpu::AddressMode::Repeat,
        address_mode_v: wgpu::AddressMode::Repeat,
        mipmap_filter: wgpu::MipmapFilterMode::Linear,
        ..Default::default()
    };
    let original = tiled_texture(&device, &queue, BLUE);
    let descriptor = |texture| texture_desc(texture).with(|desc| desc.sampler = sampler);
    renderer
        .register_external_texture(id, descriptor(&original))
        .unwrap();

    let mut list = DrawList::new();
    for (top, use_sprite) in [(0.0, true), (64.0, false)] {
        for (left, size) in [(0.0, 64.0), (80.0, 24.0)] {
            let bounds = Rect::new(left, top, size, size);
            let mut draw = if use_sprite {
                sprite(id.0, bounds, Color::WHITE)
            } else {
                external(id.0, bounds, Color::WHITE)
            };
            match &mut draw {
                DrawCmd::Sprite { uv, .. } | DrawCmd::ExternalTexture { uv, .. } => {
                    *uv = UvRect {
                        u1: 2.0,
                        v1: 2.0,
                        ..UvRect::FULL
                    };
                }
                _ => unreachable!(),
            }
            list.push(draw);
        }
    }
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert!(stats.instance_upload_bytes > 0);
    let capture = |renderer: &WgpuUiRenderer, state: &UiPassState| {
        render_pixels(
            &device,
            &queue,
            renderer,
            state,
            [projection()],
            (TARGET, None),
        )
    };
    let pixels = capture(&renderer, &state);
    for top in [0, 64] {
        for (x, y, expected) in [(4, 4, RED), (20, 4, GREEN), (4, 20, BLUE), (20, 20, WHITE)] {
            assert_eq!(at(&pixels, x, top + y), expected);
            assert_eq!(at(&pixels, x + 32, top + y), expected);
            assert_eq!(at(&pixels, x, top + y + 32), expected);
        }
        // A 16-texel image mapped twice over 24 pixels samples between mip levels 0 and 1.
        let [red, green, blue, alpha] = at(&pixels, 94, top + 2);
        assert_eq!((green, alpha), (0, 255));
        assert!((80..=135).contains(&blue) && red.abs_diff(255 - blue) <= 1);
    }

    let replacement = tiled_texture(&device, &queue, GREEN);
    assert!(
        renderer
            .update_external_texture(id, descriptor(&replacement))
            .unwrap()
    );
    let updated = capture(&renderer, &state);
    for top in [0, 64] {
        let [red, _, blue, alpha] = at(&pixels, 94, top + 2);
        assert_eq!(at(&updated, 94, top + 2), [red, blue, 0, alpha]);
    }

    assert!(
        renderer
            .update_external_texture(
                id,
                descriptor(&replacement).with(|desc| {
                    desc.sampler.address_mode_u = wgpu::AddressMode::ClampToEdge;
                    desc.sampler.mipmap_filter = wgpu::MipmapFilterMode::Nearest;
                })
            )
            .unwrap()
    );
    let clamped = capture(&renderer, &state);
    for top in [0, 64] {
        assert_eq!(at(&clamped, 36, top + 4), GREEN);
        assert_eq!(at(&clamped, 94, top + 2), GREEN);
    }
    assert_no_upload(
        renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap(),
    );
}

fn tiled_texture(device: &wgpu::Device, queue: &wgpu::Queue, mip: [u8; 4]) -> wgpu::Texture {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Repeat and mip filter fixture"),
        size: wgpu::Extent3d {
            width: 16,
            height: 16,
            depth_or_array_layers: 1,
        },
        mip_level_count: 2,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let texels: [[u8; 4]; 256] = std::array::from_fn(|index| match (index % 16, index / 16) {
        (0..=7, 0..=7) => RED,
        (_, 0..=7) => GREEN,
        (0..=7, _) => BLUE,
        _ => WHITE,
    });
    put(queue, &texture, bytemuck::cast_slice(&texels));
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            mip_level: 1,
            ..texture.as_image_copy()
        },
        bytemuck::cast_slice(&[mip; 64]),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(32),
            rows_per_image: None,
        },
        wgpu::Extent3d {
            width: 8,
            height: 8,
            depth_or_array_layers: 1,
        },
    );
    texture
}

#[test]
fn nine_slice_tile_border_seam_keeps_mip0_without_dpdx_spike() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("NineSlice tile seam mip fixture"),
        size: wgpu::Extent3d {
            width: 32,
            height: 32,
            depth_or_array_layers: 1,
        },
        mip_level_count: 4,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let mip0: [[u8; 4]; 32 * 32] = std::array::from_fn(|index| {
        let (x, y) = (index % 32, index / 32);
        if x == 0 || x == 31 || y == 0 || y == 31 {
            GREEN
        } else {
            BLUE
        }
    });
    put(&queue, &texture, bytemuck::cast_slice(&mip0));
    for level in 1..4u32 {
        let side = 32 >> level;
        let fill = vec![RED; (side * side) as usize];
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                mip_level: level,
                ..texture.as_image_copy()
            },
            bytemuck::cast_slice(&fill),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(side * 4),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width: side,
                height: side,
                depth_or_array_layers: 1,
            },
        );
    }

    let id = TextureId(3);
    let sampler = TextureSamplerDesc {
        min_filter: wgpu::FilterMode::Linear,
        mag_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Linear,
        ..Default::default()
    };
    renderer
        .register_external_texture(id, texture_desc(&texture).with(|d| d.sampler = sampler))
        .unwrap();

    let mut list = DrawList::new();
    // 34x34 with 1px borders leaves a 32px center tiling a 30px center (2px truncated wrap right
    // next to the 1px right/bottom borders, straddling a 2x2 fragment quad).
    list.push_fitted_sprite(
        Rect::new(4.0, 4.0, 34.0, 34.0),
        id,
        UvRect::FULL,
        Color::WHITE,
        TexturePaint {
            nine_slice: Some(NineSliceInsets::all(1.0)),
            nine_slice_style: NineSliceStyle {
                horizontal_stretch: AxisStretchMode::Tile,
                vertical_stretch: AxisStretchMode::Tile,
                omit_center: false,
            },
            ..Default::default()
        },
        TextureFit::Fill,
    );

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
    // All 1px borders must stay crisp mip-0 GREEN (zero red bleed from coarse mips).
    assert_eq!(at(&pixels, 4, 20), GREEN);
    assert_eq!(at(&pixels, 37, 20), GREEN);
    assert_eq!(at(&pixels, 20, 4), GREEN);
    assert_eq!(at(&pixels, 20, 37), GREEN);
    assert_eq!(at(&pixels, 20, 20), BLUE);
}
