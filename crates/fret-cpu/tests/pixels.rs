use fret_cpu::{
    BackdropPolicy, CpuFrameStats, CpuMaterialHook, CpuMaterialSample, CpuPixelFormat,
    CpuRenderError, CpuSampler, CpuTarget, CpuTexture, CpuTextureFilter, CpuUiRenderer,
};
use fret_render::{
    Affine2d, AxisStretchMode, BlendMode, BorderWidths, ClipPolygon, ClipShape, Color, ColorMatrix,
    Corners, DamageRegion, DrawCmd, DrawList, MaterialId, NineSliceInsets, NineSliceStyle,
    QuadDecoration, QuadPaint, Rect, SpriteRadialFill, TextureFit, TextureId, TexturePaint, UvRect,
    font_resolver,
};

const RED: Color = Color::from_linear(1.0, 0.0, 0.0, 1.0);
const GREEN: Color = Color::from_linear(0.0, 1.0, 0.0, 1.0);
const BLUE: Color = Color::from_linear(0.0, 0.0, 1.0, 1.0);

fn quad(list: &mut DrawList, bounds: Rect, color: Color) {
    list.push_quad(
        bounds,
        color,
        BorderWidths::default(),
        1.0,
        Default::default(),
    );
}

fn blank(size: [u32; 2]) -> Vec<u8> {
    vec![0; (size[0] * size[1] * 4) as usize]
}

fn render(
    renderer: &mut CpuUiRenderer,
    list: &DrawList,
    pixels: &mut [u8],
    [width, height]: [u32; 2],
    damage: DamageRegion,
) -> CpuFrameStats {
    renderer
        .render(
            list,
            CpuTarget {
                pixels,
                width,
                height,
                stride: (width * 4) as usize,
                format: CpuPixelFormat::Rgba8Srgb,
                scale_factor: 1.0,
            },
            damage,
            &font_resolver(|_| None),
        )
        .unwrap()
}

fn pixel(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    pixels.as_chunks::<4>().0[(y * width + x) as usize]
}

#[test]
fn focus_ring_escapes_the_clip_only_if_its_quad_is_visible() {
    let mut list = DrawList::new();
    let decoration = list.push_decoration(&QuadDecoration {
        ring_width: 2.25,
        ring_offset: 1.0,
        ring_color: BLUE,
        ..Default::default()
    });
    let focus = |list: &mut DrawList, rect| {
        list.push_quad(
            rect,
            GREEN,
            BorderWidths::default(),
            1.0,
            QuadPaint {
                decoration: Some(decoration),
                ..Default::default()
            },
        );
    };

    let panel = Rect::new(20.0, 8.0, 10.0, 14.0);
    list.push(DrawCmd::PushClip(ClipShape::rect(panel)));
    list.push(DrawCmd::PushClip(ClipShape::new(panel, Corners::all(2.0))));
    focus(&mut list, Rect::new(16.0, 10.0, 12.0, 10.0));
    // The outer rectangular clip ends where this quad begins, inside the rounded clip's AA bounds.
    focus(&mut list, Rect::new(30.0, 10.0, 8.0, 10.0));
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::PopClip);

    list.push(DrawCmd::PushClip(ClipShape::new(
        Rect::new(8.0, 27.0, 10.0, 10.0),
        Corners::all(2.0),
    )));
    // The caster touches the rounded clip's one-pixel AA bounds without overlapping.
    focus(&mut list, Rect::new(19.0, 27.0, 10.0, 10.0));
    list.push(DrawCmd::PopClip);

    let size = [48, 44];
    let mut pixels = blank(size);
    render(
        &mut CpuUiRenderer::new(),
        &list,
        &mut pixels,
        size,
        DamageRegion::FULL,
    );
    assert_eq!(pixel(&pixels, size[0], 13, 15), [0, 0, 255, 255]);
    assert_eq!(pixel(&pixels, size[0], 12, 15), [0; 4]);
    assert_eq!(pixel(&pixels, size[0], 19, 15), [0; 4]);
    assert_eq!(pixel(&pixels, size[0], 20, 15), [0, 255, 0, 255]);
    assert_eq!(pixel(&pixels, size[0], 39, 15), [0; 4]);
    assert_eq!(pixel(&pixels, size[0], 17, 32), [0; 4]);
    assert_eq!(pixel(&pixels, size[0], 31, 32), [0; 4]);
}

#[test]
fn fractional_damage_writes_each_pixel_once_and_preserves_bgra_padding() {
    let mut list = DrawList::new();
    quad(&mut list, Rect::new(0.0, 0.0, 5.0, 5.0), RED);
    let mut renderer = CpuUiRenderer::new();
    let mut damage = DamageRegion::from(Rect::new(1.2, 1.2, 2.0, 1.2));
    damage.add(Rect::new(3.3, 2.1, 1.5, 2.3));
    let mut pixels = [49; 120];
    let stats = renderer
        .render(
            &list,
            CpuTarget {
                pixels: &mut pixels,
                width: 5,
                height: 5,
                stride: 24,
                format: CpuPixelFormat::Bgra8Srgb,
                scale_factor: 1.0,
            },
            damage,
            &font_resolver(|_| None),
        )
        .unwrap();
    assert_eq!(stats.pixels_touched, 11);
    for (y, row) in pixels.as_chunks::<24>().0.iter().enumerate() {
        for (x, pixel) in row.as_chunks::<4>().0.iter().enumerate() {
            let expected = if ((1..4).contains(&x) && (1..3).contains(&y))
                || ((3..5).contains(&x) && (2..5).contains(&y))
            {
                [0, 0, 255, 255]
            } else {
                [49; 4]
            };
            assert_eq!(*pixel, expected, "({x}, {y})");
        }
    }
}

#[test]
fn nine_slice_stretch_tile_tile_fit_and_omit_center_sample_the_atlas() {
    let mut renderer = CpuUiRenderer::new();
    let colors = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255; 4],
        [255, 0, 0, 255],
    ];
    let texels: Vec<_> = colors
        .into_iter()
        .flatten()
        .cycle()
        .take(5 * 5 * 4)
        .collect();
    let texture = CpuTexture::from_rgba8(5, 5, &texels)
        .unwrap()
        .with_sampler(CpuSampler {
            filter: CpuTextureFilter::Nearest,
            ..Default::default()
        });
    renderer.register_texture(TextureId(1), texture);
    let size = [48, 10];
    let mut list = DrawList::new();
    for (i, mode) in [
        AxisStretchMode::Stretch,
        AxisStretchMode::Tile,
        AxisStretchMode::TileFit,
        AxisStretchMode::Tile,
    ]
    .into_iter()
    .enumerate()
    {
        list.push_sprite(
            Rect::new(i as f32 * 12.0, 0.0, 12.0, 10.0),
            TextureId(1),
            UvRect::FULL,
            Color::WHITE,
            TexturePaint {
                nine_slice: Some(NineSliceInsets::all(1.0)),
                nine_slice_style: NineSliceStyle {
                    horizontal_stretch: mode,
                    vertical_stretch: mode,
                    omit_center: i == 3,
                },
                ..Default::default()
            },
        );
    }
    let mut pixels = blank(size);
    render(&mut renderer, &list, &mut pixels, size, DamageRegion::FULL);
    for (sprite, expected) in [
        [colors[1], colors[2]],
        [colors[3]; 2],
        [colors[3], colors[2]],
        [[0; 4]; 2],
    ]
    .into_iter()
    .enumerate()
    {
        let x = sprite as u32 * 12;
        assert_eq!(pixel(&pixels, size[0], x + 3, 4), expected[0]);
        assert_eq!(pixel(&pixels, size[0], x + 6, 4), expected[1]);
        assert_eq!(pixel(&pixels, size[0], x, 4), colors[0]);
    }
}

#[test]
fn texture_fit_and_radial_fill_restrict_the_sampled_area() {
    let mut renderer = CpuUiRenderer::new();
    let colors = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255; 4],
    ];
    let texels: Vec<_> = colors.into_iter().flatten().collect();
    renderer.register_texture(
        TextureId(1),
        CpuTexture::from_rgba8(4, 1, &texels)
            .unwrap()
            .with_sampler(CpuSampler {
                filter: CpuTextureFilter::Nearest,
                ..Default::default()
            }),
    );
    let mut list = DrawList::new();
    for (i, fit) in [TextureFit::Fill, TextureFit::Contain, TextureFit::Cover]
        .into_iter()
        .enumerate()
    {
        list.push_fitted_sprite(
            Rect::new(4.0 * i as f32, 0.0, 4.0, 4.0),
            TextureId(1),
            UvRect::FULL,
            Color::WHITE,
            TexturePaint::default(),
            fit,
        );
    }
    list.push_sprite(
        Rect::new(0.0, 4.0, 8.0, 8.0),
        TextureId(1),
        UvRect::FULL,
        Color::WHITE,
        TexturePaint {
            radial_fill: Some(SpriteRadialFill {
                amount: 0.25,
                start_angle: 0.0,
                clockwise: true,
            }),
            ..Default::default()
        },
    );
    let size = [12, 12];
    let mut pixels = blank(size);
    render(&mut renderer, &list, &mut pixels, size, DamageRegion::FULL);
    assert_eq!(pixel(&pixels, size[0], 0, 0), colors[0]);
    assert_eq!(pixel(&pixels, size[0], 4, 0), [0; 4]);
    assert_eq!(pixel(&pixels, size[0], 4, 1), colors[0]);
    assert_eq!(pixel(&pixels, size[0], 8, 0), colors[1]);
    assert_eq!(pixel(&pixels, size[0], 11, 0), colors[2]);
    assert_eq!(pixel(&pixels, size[0], 6, 5), colors[3]);
    assert_eq!(pixel(&pixels, size[0], 1, 5), [0; 4]);
    assert_eq!(pixel(&pixels, size[0], 6, 10), [0; 4]);
}

#[test]
fn transformed_polygon_uses_its_push_space_and_antialiases_the_edge() {
    let mut list = DrawList::new();
    list.push_transform(Affine2d::translation([3.25, 2.0]).matrix());
    let triangle = ClipPolygon::new(&[[0.0, 0.0], [6.0, 0.0], [0.0, 6.0]]).unwrap();
    list.push_clip_polygon(triangle);
    list.push_transform(Affine2d::translation([1.0, 0.0]).matrix());
    quad(&mut list, Rect::new(-10.0, -10.0, 24.0, 24.0), Color::WHITE);
    list.extend_commands([
        DrawCmd::PopTransform,
        DrawCmd::PopClip,
        DrawCmd::PopTransform,
    ]);
    let size = [12, 12];
    let mut pixels = blank(size);
    render(
        &mut CpuUiRenderer::new(),
        &list,
        &mut pixels,
        size,
        DamageRegion::FULL,
    );
    assert_eq!(pixel(&pixels, size[0], 4, 3), [255; 4]);
    assert_eq!(pixel(&pixels, size[0], 8, 6), [0; 4]);
    assert_eq!(pixel(&pixels, size[0], 5, 5), [255, 255, 255, 173]);
}

#[test]
fn isolation_filters_and_fades_overlapping_draws_once_and_masks_the_destination() {
    let mut list = DrawList::new();
    let bounds = Rect::new(0.0, 0.0, 16.0, 12.0);
    quad(&mut list, bounds, Color::BLACK);
    let matrix = list.push_color_matrix(ColorMatrix::brightness(0.5));
    list.push(DrawCmd::PushLayer {
        opacity: 0.5,
        blend_mode: BlendMode::SrcOver,
        bounds,
        color_matrix: Some(matrix),
    });
    quad(&mut list, Rect::new(0.0, 0.0, 8.0, 12.0), Color::WHITE);
    quad(&mut list, Rect::new(4.0, 0.0, 6.0, 12.0), Color::WHITE);
    list.push(DrawCmd::PopLayer);
    list.push(DrawCmd::PushLayer {
        opacity: 1.0,
        blend_mode: BlendMode::DstIn,
        bounds: Rect::new(7.0, 0.0, 8.0, 12.0),
        color_matrix: None,
    });
    quad(
        &mut list,
        Rect::new(7.0, 0.0, 2.0, 12.0),
        RED.modulate_alpha(0.5),
    );
    list.push(DrawCmd::PopLayer);
    let size = [16, 12];
    let mut pixels = blank(size);
    render(
        &mut CpuUiRenderer::new(),
        &list,
        &mut pixels,
        size,
        DamageRegion::FULL,
    );
    assert_eq!(pixel(&pixels, size[0], 2, 5), [137, 137, 137, 255]);
    assert_eq!(pixel(&pixels, size[0], 5, 5), [137, 137, 137, 255]);
    assert_eq!(pixel(&pixels, size[0], 8, 5), [137, 137, 137, 128]);
    assert_eq!(pixel(&pixels, size[0], 10, 5), [0; 4]);
    assert_eq!(pixel(&pixels, size[0], 15, 5), [0, 0, 0, 255]);
}

#[test]
fn nested_destination_mask_clears_its_parent_outside_the_mask_bounds() {
    let size = [16, 12];
    let bounds = Rect::new(0.0, 0.0, 16.0, 12.0);
    let mask = Rect::new(7.0, 0.0, 2.0, 12.0);
    let mut list = DrawList::new();
    quad(&mut list, bounds, Color::BLACK);
    list.push(DrawCmd::PushLayer {
        opacity: 1.0,
        blend_mode: BlendMode::SrcOver,
        bounds,
        color_matrix: None,
    });
    quad(&mut list, bounds, Color::WHITE);
    list.push(DrawCmd::PushLayer {
        opacity: 1.0,
        blend_mode: BlendMode::DstIn,
        bounds: mask,
        color_matrix: None,
    });
    quad(&mut list, mask, Color::WHITE);
    list.extend_commands([DrawCmd::PopLayer, DrawCmd::PopLayer]);

    let mut pixels = blank(size);
    render(
        &mut CpuUiRenderer::new(),
        &list,
        &mut pixels,
        size,
        DamageRegion::FULL,
    );
    assert_eq!(pixel(&pixels, size[0], 5, 5), [0, 0, 0, 255]);
    assert_eq!(pixel(&pixels, size[0], 8, 5), [255; 4]);
    assert_eq!(pixel(&pixels, size[0], 15, 5), [0, 0, 0, 255]);
}

fn glass(list: &mut DrawList, bounds: Rect, radius: f32) {
    list.push(DrawCmd::BackdropBlur {
        bounds,
        corners: Default::default(),
        radius,
        opacity: 1.0,
        saturation: 1.0,
    });
}

#[test]
fn backdrop_reads_earlier_draws_and_fallback_composites_only_its_tint() {
    let size = [32, 16];
    let mut list = DrawList::new();
    quad(&mut list, Rect::new(0.0, 0.0, 16.0, 16.0), Color::BLACK);
    quad(&mut list, Rect::new(16.0, 0.0, 16.0, 16.0), Color::WHITE);
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        0.0, 4.0, 32.0, 8.0,
    ))));
    glass(&mut list, Rect::new(0.0, 0.0, 32.0, 16.0), 2.0);
    list.push(DrawCmd::PopClip);
    let mut pixels = blank(size);
    let mut renderer = CpuUiRenderer::new();
    render(&mut renderer, &list, &mut pixels, size, DamageRegion::FULL);
    assert_eq!(pixel(&pixels, size[0], 15, 8), [170, 170, 170, 255]);
    assert_eq!(pixel(&pixels, size[0], 16, 8), [203, 203, 203, 255]);
    assert_eq!(pixel(&pixels, size[0], 15, 2), [0, 0, 0, 255]);
    renderer.set_backdrop_policy(BackdropPolicy::TintedFallback { tint: GREEN });
    render(&mut renderer, &list, &mut pixels, size, DamageRegion::FULL);
    assert_eq!(pixel(&pixels, size[0], 15, 8), [0, 255, 0, 255]);
    assert_eq!(pixel(&pixels, size[0], 15, 2), [0, 0, 0, 255]);
}

#[test]
fn backdrop_and_layer_replay_are_identical_in_dirty_tiles_and_native_bands() {
    let size = [720, 384];
    let bounds = Rect::new(0.0, 0.0, 720.0, 384.0);
    let mut list = DrawList::new();
    quad(&mut list, bounds, Color::WHITE);
    quad(&mut list, Rect::new(0.0, 0.0, 306.0, 192.0), BLUE);
    list.push(DrawCmd::PushLayer {
        opacity: 0.75,
        blend_mode: BlendMode::SrcOver,
        bounds,
        color_matrix: None,
    });
    glass(&mut list, Rect::new(250.0, 20.0, 180.0, 320.0), 7.0);
    glass(&mut list, Rect::new(300.0, 30.0, 90.0, 250.0), 5.0);
    list.push(DrawCmd::PopLayer);
    let mut serial = CpuUiRenderer::new();
    let mut initial = blank(size);
    render(&mut serial, &list, &mut initial, size, DamageRegion::FULL);
    let mut banded = CpuUiRenderer::new();
    banded.set_threads(4);
    let mut bands = blank(size);
    let stats = render(&mut banded, &list, &mut bands, size, DamageRegion::FULL);
    assert_eq!(stats.pixels_touched, (size[0] * size[1]) as usize);
    assert_eq!(bands, initial);

    let tile = Rect::new(295.0, 185.0, 40.0, 17.0);
    let mut incremental = vec![13; initial.len()];
    let stats = render(
        &mut serial,
        &list,
        &mut incremental,
        size,
        DamageRegion::from(tile),
    );
    assert_eq!(stats.pixels_touched, 40 * 17);
    for y in 0..size[1] {
        for x in 0..size[0] {
            let expected = if (295..335).contains(&x) && (185..202).contains(&y) {
                pixel(&initial, size[0], x, y)
            } else {
                [13; 4]
            };
            assert_eq!(pixel(&incremental, size[0], x, y), expected, "({x}, {y})");
        }
    }
}

struct BlueMaterial;

impl CpuMaterialHook for BlueMaterial {
    fn supports(&self, material: MaterialId) -> bool {
        material == MaterialId(7)
    }

    fn sample(&self, sample: CpuMaterialSample<'_>) -> Color {
        assert_eq!(sample.payload, [20]);
        BLUE
    }
}

#[test]
fn unsupported_resources_are_counted_and_a_material_can_supply_cpu_samples() {
    let size = [8, 8];
    let bounds = Rect::new(0.0, 0.0, 8.0, 8.0);
    let mut list = DrawList::new();
    list.push(DrawCmd::RenderSlot { id: 1, bounds });
    list.push_material(bounds, MaterialId(8), &[], 1.0, 4);
    list.push_material(bounds, MaterialId(7), &[20], 0.5, 4);
    list.push_sprite(
        bounds,
        TextureId(7),
        UvRect::FULL,
        Color::WHITE,
        Default::default(),
    );
    let mut projective = Affine2d::IDENTITY.matrix();
    projective[0][3] = 0.01;
    list.push_transform(projective);
    quad(&mut list, bounds, Color::WHITE);
    list.push(DrawCmd::PopTransform);
    let mut pixels = blank(size);
    let mut renderer = CpuUiRenderer::new();
    renderer.set_material_hook(Some(Box::new(BlueMaterial)));
    let stats = render(&mut renderer, &list, &mut pixels, size, DamageRegion::FULL);
    assert_eq!(stats.commands_drawn, 1);
    assert_eq!(stats.unsupported_slots, 1);
    assert_eq!(stats.unsupported_materials, 1);
    assert_eq!(stats.unsupported_transforms, 1);
    assert_eq!(stats.missing_textures, 1);
    assert_eq!(pixel(&pixels, size[0], 5, 5), [0, 0, 255, 128]);
}

#[test]
fn malformed_scope_does_not_modify_the_target() {
    let mut list = DrawList::new();
    quad(&mut list, Rect::new(0.0, 0.0, 2.0, 2.0), Color::WHITE);
    list.push(DrawCmd::PopLayer);
    let mut pixels = [93; 16];
    let error = CpuUiRenderer::new().render(
        &list,
        CpuTarget {
            pixels: &mut pixels,
            width: 2,
            height: 2,
            stride: 8,
            format: CpuPixelFormat::Rgba8Srgb,
            scale_factor: 1.0,
        },
        DamageRegion::FULL,
        &font_resolver(|_| None),
    );
    assert_eq!(error, Err(CpuRenderError::InvalidDrawList));
    assert_eq!(pixels, [93; 16]);
}
