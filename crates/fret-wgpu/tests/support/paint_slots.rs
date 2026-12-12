use fret_cpu::{CpuPixelFormat, CpuTarget, CpuTexture, CpuUiRenderer};
use fret_render::{
    BgImageRomTemplate, Color, Corners, DamageRegion, DrawList, GradientRomTemplate, PaintInkRef,
    PaintTemplateId, PaintThemeContextId, QuadPaint, Rect, TextureId, font_resolver,
};
use fret_wgpu::{PassTargetKey, WgpuUiRenderer};

use super::{
    SIDE, SURFACE, at, headless_gpu, projection, put, render_pixels, texture, texture_desc,
};

#[test]
fn straight_alpha_background_image_filters_without_transparent_color_bleed() {
    let (adapter, device, queue) = headless_gpu();
    let mut gpu = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = gpu.create_pass_state();
    let mut cpu = CpuUiRenderer::new();
    let target = PassTargetKey::new(wgpu::TextureFormat::Rgba8UnormSrgb);
    let source = texture(
        &device,
        2,
        1,
        target.color_format(),
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let texels = [255, 0, 0, 255, 0, 0, 255, 0];
    let asset = TextureId(23);
    put(&queue, &source, &texels);
    gpu.register_external_texture(asset, texture_desc(&source))
        .unwrap();
    cpu.register_texture(asset, CpuTexture::from_rgba8(2, 1, &texels).unwrap());

    let mut list = DrawList::new();
    list.push_quad(
        Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32),
        Color::BLACK,
        Default::default(),
        1.0,
        QuadPaint::default(),
    );
    let template = BgImageRomTemplate {
        asset_id: asset.0,
        tint: PaintInkRef(0),
        fit: 0,
        repeat: 0,
        sampling: 0,
        flags: 0,
        slice_insets: [0.0; 4],
    };
    let row = list
        .paint_payloads_mut()
        .resolve_bg_image(
            PaintTemplateId(0),
            PaintThemeContextId(0),
            &template,
            |_, _| [1.0; 4],
        )
        .unwrap();
    assert!(list.push_bg_image(
        Rect::new(10.0, 10.0, 101.0, 20.0),
        row,
        Corners::default(),
        1.0,
        false
    ));

    gpu.prepare(&mut state, &queue, &list, target, SURFACE)
        .unwrap();
    let gpu_pixels = render_pixels(
        &device,
        &queue,
        &gpu,
        &state,
        [projection()],
        (target, None),
    );
    let mut cpu_bytes = vec![0; (SIDE * SIDE * 4) as usize];
    cpu.render(
        &list,
        CpuTarget {
            pixels: &mut cpu_bytes,
            width: SIDE,
            height: SIDE,
            stride: (SIDE * 4) as usize,
            format: CpuPixelFormat::Rgba8Srgb,
            scale_factor: 1.0,
        },
        DamageRegion::FULL,
        &font_resolver(|_| None),
    )
    .unwrap();
    let cpu_pixels = cpu_bytes.as_chunks::<4>().0;
    for pixels in [cpu_pixels, gpu_pixels.as_slice()] {
        assert_eq!(at(pixels, 15, 20), [255, 0, 0, 255]);
        assert_eq!(at(pixels, 105, 20), [0, 0, 0, 255]);
        let [red, green, blue, alpha] = at(pixels, 60, 20);
        assert_eq!([green, blue, alpha], [0, 0, 255]);
        assert!((186..=189).contains(&red), "red at the midpoint: {red}");
        assert!(pixels.iter().all(|texel| texel[2] == 0));
    }
    for (&actual, &expected) in gpu_pixels.iter().zip(cpu_pixels) {
        assert!(
            actual
                .into_iter()
                .zip(expected)
                .all(|(a, b)| a.abs_diff(b) <= 2),
            "GPU {actual:?}, CPU {expected:?}"
        );
    }
}

#[test]
fn indexed_paint_has_cpu_gpu_pixel_parity() {
    let (adapter, device, queue) = headless_gpu();
    let mut gpu = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = gpu.create_pass_state();
    let mut cpu = CpuUiRenderer::new();
    let target = PassTargetKey::new(wgpu::TextureFormat::Rgba8UnormSrgb);
    let source = texture(
        &device,
        8,
        4,
        target.color_format(),
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let texels: Vec<_> = (0..4)
        .flat_map(|y| (0..8).flat_map(move |x| [x * 32, y * 64, 255 - x * 24, 255]))
        .collect();
    put(&queue, &source, &texels);
    let texture_id = TextureId(23);
    gpu.register_external_texture(texture_id, texture_desc(&source))
        .unwrap();
    cpu.register_texture(texture_id, CpuTexture::from_rgba8(8, 4, &texels).unwrap());

    let mut list = DrawList::new();
    list.push_quad(
        Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32),
        Color::from_linear(0.04, 0.07, 0.1, 1.0),
        Default::default(),
        1.0,
        Default::default(),
    );
    for kind in 0..=2 {
        let template_id = PaintTemplateId(u32::from(kind));
        let spec = GradientRomTemplate {
            kind,
            flags: 1,
            stop_count: 3,
            angle_or_from_rad: 0.8,
            center: [0.40, 0.55],
            stops_ink: std::array::from_fn(|index| PaintInkRef(index as u32)),
            stops_pos: [0.0, 0.6, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        };
        for context in 0..=1 {
            let row = list
                .paint_payloads_mut()
                .resolve_gradient(
                    template_id,
                    PaintThemeContextId(context),
                    &spec,
                    |theme, ink| match (theme.0, ink.0) {
                        (0, 0) => [1.0, 0.05, 0.3, 0.7],
                        (0, 1) => [0.05, 0.8, 0.1, 1.0],
                        (1, 0) => [0.1, 0.7, 0.9, 0.7],
                        (1, 1) => [0.95, 0.7, 0.05, 1.0],
                        _ => [0.1, 0.05, 0.95, 0.3],
                    },
                )
                .unwrap();
            list.push_gradient_quad(
                Rect::new(
                    4.0 + f32::from(kind) * 41.0,
                    4.0 + f32::from(context) * 42.0,
                    36.0,
                    36.0,
                ),
                row,
                Default::default(),
                1.0,
                QuadPaint::default(),
            );
        }
    }
    for mode in 0..=3 {
        let template = BgImageRomTemplate {
            asset_id: texture_id.0,
            tint: PaintInkRef(0),
            fit: mode,
            repeat: mode,
            sampling: mode & 1,
            flags: 0,
            slice_insets: [2.0, 3.0, 1.0, 5.0],
        };
        let row = list
            .paint_payloads_mut()
            .resolve_bg_image(
                PaintTemplateId(u32::from(mode)),
                PaintThemeContextId(1),
                &template,
                |_, _| [0.8, 0.5, 1.0, 0.8],
            )
            .unwrap();
        assert!(list.push_bg_image(
            Rect::new(4.0 + f32::from(mode) * 30.0, 92.0, 26.0, 28.0),
            row,
            Corners::default(),
            0.75,
            mode & 1 == 1,
        ));
    }

    gpu.prepare(&mut state, &queue, &list, target, SURFACE)
        .unwrap();
    let gpu_pixels = render_pixels(
        &device,
        &queue,
        &gpu,
        &state,
        [projection()],
        (target, None),
    );
    let mut cpu_bytes = vec![0; (SIDE * SIDE * 4) as usize];
    cpu.render(
        &list,
        CpuTarget {
            pixels: &mut cpu_bytes,
            width: SIDE,
            height: SIDE,
            stride: (SIDE * 4) as usize,
            format: CpuPixelFormat::Rgba8Srgb,
            scale_factor: 1.0,
        },
        DamageRegion::FULL,
        &font_resolver(|_| None),
    )
    .unwrap();
    let cpu_pixels = cpu_bytes.as_chunks::<4>().0;
    let mut differences = Vec::with_capacity(gpu_pixels.len());
    for (&actual, &expected) in gpu_pixels.iter().zip(cpu_pixels) {
        differences.push(std::array::from_fn::<_, 4, _>(|i| {
            actual[i].abs_diff(expected[i])
        }));
    }
    write_parity_artifacts("paint-slots", &gpu_pixels, cpu_pixels, &differences);
    assert_ne!(at(&gpu_pixels, 12, 12), at(&gpu_pixels, 12, 54));
    // The contained image's top and bottom edges fall exactly on pixel centers.
    for y in [99, 112] {
        for x in 34..60 {
            assert!(at(&differences, x, y).into_iter().all(|delta| delta <= 2));
        }
    }
    let differing = differences
        .iter()
        .filter(|pixel| pixel.iter().any(|&channel| channel > 2))
        .count();
    assert!(
        differing <= 16,
        "{differing} pixels differ by more than two channel values"
    );
}

pub(super) fn write_parity_artifacts(
    name: &str,
    gpu: &[[u8; 4]],
    cpu: &[[u8; 4]],
    diff: &[[u8; 4]],
) {
    let Some(directory) = std::env::var_os("FRET_GOLDEN_ARTIFACT_DIR") else {
        return;
    };
    let directory = std::path::Path::new(&directory);
    std::fs::create_dir_all(directory).unwrap();
    for (label, pixels) in [("metal", gpu), ("cpu", cpu), ("diff", diff)] {
        let file = std::fs::File::create(directory.join(format!("{name}-{label}.png"))).unwrap();
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), SIDE, SIDE);
        encoder.set_color(png::ColorType::Rgba);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(bytemuck::cast_slice(pixels))
            .unwrap();
    }
}
