#![cfg(not(target_arch = "wasm32"))]

use skrifa::MetadataProvider;
use std::{
    num::NonZeroU32,
    sync::mpsc,
    time::{Duration, Instant},
};

use fret_cpu::{CpuPixelFormat, CpuTarget, CpuUiRenderer};
use fret_render::{
    AlphaMode, BlendMode, BorderStyle, ClipPolygon, ClipShape, Color, ColorMatrix, ColorTransfer,
    Corners, DamageRegion, DrawCmd, DrawList, FontScope, FontSource, GlyphKey, GlyphModulation,
    PositionedGlyph, QuadDecoration, QuadPaint, Rect, SurfaceMapping, TextureId, UiSurface, UvRect,
    font_resolver, next_font_namespace,
};
use fret_wgpu::{
    BackdropSource, ExternalTextureDesc, FrameStats, GpuAdmissionResource, PassTargetKey,
    RenderError, SandboxRenderQuota, TextureSamplerDesc, UiPassState, UiRenderPass, WgpuUiRenderer,
    atlas::GlyphAtlasBudget,
};
use wgpu::{TextureFormat, TextureUsages as Usage};

const SDR: TextureFormat = TextureFormat::Rgba8Unorm;
const HDR: TextureFormat = TextureFormat::Rgba16Float;
const TARGET: PassTargetKey = PassTargetKey::new(SDR);
const SIZE: [u32; 2] = [128, 96];
const CLEAR: BackdropSource<'_> = BackdropSource::Clear(wgpu::Color::TRANSPARENT);
const RED: Color = Color::from_linear(1.0, 0.0, 0.0, 1.0);
const BLUE: Color = Color::from_linear(0.0, 0.0, 1.0, 1.0);
const CJK: &[u8] = include_bytes!("fixtures/atlas_cjk.otf");
const EMOJI: &[u8] = font_test_data::CBDT;

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: WgpuUiRenderer,
    pixels: bool,
}

impl Gpu {
    fn new() -> Self {
        let adapter =
            pollster::block_on(wgpu::Instance::default().request_adapter(&Default::default()))
                .unwrap_or_else(|error| {
                    eprintln!(
                        "GPU unavailable ({error}); running resource and command validation on NOOP"
                    );
                    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
                    desc.backends = wgpu::Backends::NOOP;
                    desc.backend_options.noop = wgpu::NoopBackendOptions::enabled();
                    pollster::block_on(
                        wgpu::Instance::new(desc).request_adapter(&Default::default()),
                    )
                    .expect("NOOP adapter")
                });
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        Self {
            renderer: WgpuUiRenderer::new(&device, &adapter).unwrap(),
            device,
            queue,
            pixels: adapter.get_info().backend != wgpu::Backend::Noop,
        }
    }

    fn texture(
        &self,
        [width, height]: [u32; 2],
        format: TextureFormat,
        usage: Usage,
    ) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Plan 15a fixture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    }

    fn encoder(&self) -> wgpu::CommandEncoder {
        self.device.create_command_encoder(&Default::default())
    }

    fn write<T: bytemuck::Pod>(&self, texture: &wgpu::Texture, data: &[T]) {
        self.queue.write_texture(
            texture.as_image_copy(),
            bytemuck::cast_slice(data),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(texture.width() * std::mem::size_of::<T>() as u32),
                rows_per_image: None,
            },
            texture.size(),
        );
    }

    fn record(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        state: &UiPassState,
        output: &wgpu::Texture,
        load: wgpu::LoadOp<wgpu::Color>,
        world: Option<(&wgpu::TextureView, [[f32; 4]; 4])>,
    ) {
        let view = output.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: world.map(|(view, _)| {
                wgpu::RenderPassDepthStencilAttachment {
                    view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.625),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }
            }),
            ..Default::default()
        });
        let mut pass = UiRenderPass::new(&mut pass, [output.width(), output.height()]);
        if let Some((_, projection)) = world {
            self.renderer
                .render_with_projection(state, &mut pass, projection)
                .unwrap();
        } else {
            self.renderer.render_screen(state, &mut pass).unwrap();
        }
    }

    fn submit<T: bytemuck::Pod>(
        &self,
        mut encoder: wgpu::CommandEncoder,
        output: &wgpu::Texture,
    ) -> (wgpu::SubmissionIndex, Option<Vec<T>>) {
        let row = output.width() * std::mem::size_of::<T>() as u32;
        let stride =
            row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let readback = self.pixels.then(|| {
            assert_eq!(
                output.format().block_copy_size(None),
                Some(std::mem::size_of::<T>() as u32)
            );
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Plan 15a pixels"),
                size: u64::from(stride) * u64::from(output.height()),
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                output.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(stride),
                        rows_per_image: None,
                    },
                },
                output.size(),
            );
            buffer
        });
        let submission = self.queue.submit([encoder.finish()]);
        let (send, recv) = mpsc::sync_channel(1);
        if let Some(buffer) = &readback {
            buffer.map_async(wgpu::MapMode::Read, .., move |result| {
                send.send(result).unwrap()
            });
        }
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission.clone()),
                timeout: Some(Duration::from_secs(10)),
            })
            .unwrap();
        let pixels = readback.map(|buffer| {
            recv.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
            buffer
                .get_mapped_range(..)
                .unwrap()
                .chunks_exact(stride as usize)
                .flat_map(|bytes| {
                    bytemuck::cast_slice::<u8, T>(&bytes[..row as usize])
                        .iter()
                        .copied()
                })
                .collect()
        });
        (submission, pixels)
    }
}

fn surface([width, height]: [u32; 2]) -> UiSurface {
    UiSurface::Offscreen {
        width: width as f32,
        height: height as f32,
        scale_factor: 1.0,
    }
}

fn color_target(gpu: &Gpu, size: [u32; 2], format: TextureFormat) -> wgpu::Texture {
    gpu.texture(
        size,
        format,
        Usage::RENDER_ATTACHMENT | Usage::COPY_SRC | Usage::COPY_DST,
    )
}

fn texture_desc(texture: &wgpu::Texture) -> ExternalTextureDesc {
    ExternalTextureDesc::new(
        texture.create_view(&Default::default()),
        ColorTransfer::Linear,
        AlphaMode::Premultiplied,
        TextureSamplerDesc::LINEAR,
    )
}

fn layer(list: &mut DrawList, bounds: Rect) {
    list.push(DrawCmd::PushLayer {
        bounds,
        opacity: 1.0,
        blend_mode: BlendMode::SrcOver,
        color_matrix: None,
    });
}

fn quad(list: &mut DrawList, bounds: Rect, fill: Color) {
    list.push_quad(bounds, fill, Default::default(), 1.0, Default::default());
}

fn blur(list: &mut DrawList, bounds: Rect, radius: f32) {
    list.push(DrawCmd::BackdropBlur {
        bounds,
        corners: Corners::default(),
        radius,
        opacity: 1.0,
        saturation: 1.0,
    });
}

fn no_upload(stats: FrameStats) {
    assert_eq!(
        (stats.instance_upload_bytes, stats.atlas_upload_bytes),
        (0, 0)
    );
}

fn cpu_rgba(list: &DrawList, [width, height]: [u32; 2], scale_factor: f32) -> Vec<u8> {
    let mut rgba = vec![0; (width * height * 4) as usize];
    CpuUiRenderer::new()
        .render(
            list,
            CpuTarget {
                pixels: &mut rgba,
                width,
                height,
                stride: (width * 4) as usize,
                format: CpuPixelFormat::Rgba8Srgb,
                scale_factor,
            },
            DamageRegion::FULL,
            &font_resolver(|_| None),
        )
        .unwrap();
    rgba
}

#[test]
fn dst_in_alpha_bias_is_weighted_by_antialiased_clip_coverage() {
    let mut gpu = Gpu::new();
    let mut state = gpu.renderer.create_pass_state();
    let mut list = DrawList::new();
    let rect = Rect::new(0.0, 0.0, 64.0, 64.0);
    quad(&mut list, rect, Color::WHITE);
    let mut matrix = ColorMatrix::IDENTITY;
    matrix.rows[3][4] = 0.5;
    let matrix = list.push_color_matrix(matrix);
    list.push_clip_polygon(ClipPolygon::new(&[[0.0, 0.0], [64.0, 0.0], [0.0, 64.0]]).unwrap());
    list.push(DrawCmd::PushLayer {
        opacity: 1.0,
        blend_mode: BlendMode::DstIn,
        bounds: rect,
        color_matrix: Some(matrix),
    });
    list.extend_commands([DrawCmd::PopLayer, DrawCmd::PopClip]);

    let cpu = cpu_rgba(&list, SIZE, 1.0);
    let samples = [([20, 20], 128), ([31, 32], 191), ([44, 44], 255)];
    let index = |[x, y]: [u32; 2]| (y * SIZE[0] + x) as usize;
    for (point, alpha) in samples {
        assert!(cpu[4 * index(point) + 3].abs_diff(alpha) <= 1);
    }
    gpu.renderer
        .prepare(&mut state, &gpu.queue, &list, TARGET, surface(SIZE))
        .unwrap();
    let output = color_target(&gpu, SIZE, SDR);
    let mut encoder = gpu.encoder();
    gpu.renderer
        .prepare_layers(&mut state, &mut encoder, SIZE, CLEAR)
        .unwrap();
    gpu.record(
        &mut encoder,
        &state,
        &output,
        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
        None,
    );
    if let Some(pixels) = gpu.submit::<[u8; 4]>(encoder, &output).1 {
        for (point, _) in samples {
            let i = index(point);
            assert!(
                pixels[i][3].abs_diff(cpu[4 * i + 3]) <= 1,
                "{point:?}: {:?}",
                pixels[i]
            );
        }
    }
}

#[test]
fn scaled_dashed_borders_use_the_same_local_pixel_period_as_cpu() {
    const DPR: f32 = 1.25;
    let mut gpu = Gpu::new();
    let mut state = gpu.renderer.create_pass_state();
    let size = [256, 96];
    let surface = UiSurface::Offscreen {
        width: size[0] as f32 / DPR,
        height: size[1] as f32 / DPR,
        scale_factor: DPR,
    };
    let output = color_target(&gpu, size, SDR);
    for (scale_y, expected_peaks) in [(2.0, 31), (1.0, 16)] {
        let mut list = DrawList::new();
        let decoration = list.push_decoration(&QuadDecoration {
            border_style: BorderStyle::Dashed,
            ..Default::default()
        });
        list.push_transform(
            glam::Mat4::from_scale(glam::vec3(2.0, scale_y, 1.0)).to_cols_array_2d(),
        );
        list.push_quad(
            Rect::new(8.0, 8.0, 80.0, 20.0),
            Color::TRANSPARENT,
            fret_render::BorderWidths::all(0.5),
            1.0,
            QuadPaint {
                border_color: Color::WHITE,
                decoration: Some(decoration),
                ..Default::default()
            },
        );
        list.push(DrawCmd::PopTransform);
        let cpu = cpu_rgba(&list, size, DPR);
        let top = (8.0 * scale_y * DPR) as u32;
        let samples = (24..216).map(|x| (top * size[0] + x) as usize);
        let count = |row: &[u8]| {
            row.windows(2)
                .filter(|step| step[0] < 32 && step[1] >= 32)
                .count()
        };
        let cpu_row: Vec<_> = samples.clone().map(|i| cpu[i * 4 + 3]).collect();
        assert_eq!(count(&cpu_row), expected_peaks, "scale_y={scale_y}");

        gpu.renderer
            .prepare(&mut state, &gpu.queue, &list, TARGET, surface)
            .unwrap();
        let mut encoder = gpu.encoder();
        gpu.record(
            &mut encoder,
            &state,
            &output,
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            None,
        );
        if let Some(pixels) = gpu.submit::<[u8; 4]>(encoder, &output).1 {
            let gpu_row: Vec<_> = samples.map(|i| pixels[i][3]).collect();
            assert_eq!(count(&gpu_row), expected_peaks, "scale_y={scale_y}");
            for (cpu, gpu) in cpu_row.into_iter().zip(gpu_row) {
                assert!(
                    cpu.abs_diff(gpu) <= 4,
                    "scale_y={scale_y}, CPU={cpu}, GPU={gpu}"
                );
            }
        }
    }
}

#[test]
fn static_viewport_redraw_and_replacement_keep_ui_geometry() {
    let mut gpu = Gpu::new();
    let mut state = gpu.renderer.create_pass_state();
    let id = TextureId(42);
    let scene = |gpu: &Gpu, size| gpu.texture(size, SDR, Usage::TEXTURE_BINDING | Usage::COPY_DST);
    let mut view = scene(&gpu, [16, 16]);
    gpu.renderer
        .register_external_texture(id, texture_desc(&view))
        .unwrap();
    let mut list = DrawList::new();
    let extract = |list: &mut DrawList, width: u32| {
        list.clear();
        let rect = Rect::new(0.0, 0.0, width as f32, SIZE[1] as f32);
        layer(list, rect);
        list.push_external_texture(rect, id, UvRect::FULL, Color::WHITE, Corners::default());
        quad(list, Rect::new(8.0, 8.0, 12.0, 12.0), Color::WHITE);
        list.push(DrawCmd::PopLayer);
        blur(list, Rect::new(20.0, 50.0, 48.0, 32.0), 12.0);
    };
    let mut size = SIZE;
    extract(&mut list, size[0]);
    for (phase, color) in [
        [255u8, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 0, 255, 255],
    ]
    .into_iter()
    .enumerate()
    {
        if phase == 2 {
            size = [96, 96];
            extract(&mut list, size[0]);
        }
        if phase == 3 {
            view = scene(&gpu, [24, 16]);
            gpu.renderer
                .update_external_texture(id, texture_desc(&view))
                .unwrap();
        }
        let revision = list.revision();
        gpu.write(&view, &vec![color; (view.width() * view.height()) as usize]);
        assert!(gpu.renderer.mark_texture_updated(id));
        let stats = gpu
            .renderer
            .prepare(&mut state, &gpu.queue, &list, TARGET, surface(size))
            .unwrap();
        if phase == 0 || phase == 2 {
            assert!(stats.instance_upload_bytes > 0);
        } else {
            no_upload(stats);
        }
        assert_eq!(list.revision(), revision);
        let output = color_target(&gpu, size, SDR);
        let mut encoder = gpu.encoder();
        let prepass = gpu
            .renderer
            .prepare_layers_cached(&mut state, &mut encoder, size, CLEAR)
            .unwrap();
        let stats = prepass.state().last_stats();
        assert_eq!(stats.layer_pass_count, 2);
        assert_eq!(stats.filter_pass_count, 3);
        assert!(stats.backdrop_copy_bytes > 0);
        assert!(stats.peak_offscreen_attachment_bytes >= u64::from(size[0] * size[1] * 4));
        gpu.record(
            &mut encoder,
            prepass.state(),
            &output,
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            None,
        );
        let (submission, pixels) = gpu.submit::<[u8; 4]>(encoder, &output);
        prepass.submitted(&submission);
        if let Some(pixels) = pixels {
            assert_eq!(
                pixels[(size[0] * 32 + 32) as usize],
                color,
                "scene phase {phase}"
            );
            assert_eq!(pixels[(size[0] * 12 + 12) as usize], [255; 4]);
        }
    }
}

#[test]
fn static_quad_layer_skips_a_real_pass_after_submit_confirmation() {
    let mut gpu = Gpu::new();
    let mut state = gpu.renderer.create_pass_state();
    let mut list = DrawList::new();
    let rect = Rect::new(8.0, 8.0, 32.0, 32.0);
    layer(&mut list, rect);
    quad(&mut list, rect, RED);
    list.push(DrawCmd::PopLayer);
    let output = color_target(&gpu, SIZE, SDR);
    let mut reference = None;
    let mut resident = 0;
    for frame in 0..7 {
        if frame == 5 {
            let DrawCmd::SdfQuad { fill, .. } = &mut list.commands_mut()[1] else {
                unreachable!()
            };
            *fill = BLUE;
        }
        let stats = gpu
            .renderer
            .prepare(&mut state, &gpu.queue, &list, TARGET, surface(SIZE))
            .unwrap();
        if frame != 0 && frame != 5 {
            no_upload(stats);
        }
        let mut encoder = gpu.encoder();
        if frame == 0 {
            gpu.renderer
                .prepare_layers(&mut state, &mut encoder, SIZE, CLEAR)
                .unwrap();
            let baseline = state.last_stats();
            assert_eq!(baseline.layer_pass_count, 1);
            resident = baseline.peak_offscreen_attachment_bytes;
            assert!(resident >= 32 * 32 * 4);
            gpu.record(
                &mut encoder,
                &state,
                &output,
                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                None,
            );
            reference = gpu.submit::<[u8; 4]>(encoder, &output).1;
            continue;
        }
        let prepass = gpu
            .renderer
            .prepare_layers_cached(&mut state, &mut encoder, SIZE, CLEAR)
            .unwrap();
        let stats = prepass.state().last_stats();
        assert_eq!(
            stats.layer_pass_count,
            if frame == 4 || frame == 6 { 0 } else { 1 }
        );
        assert_eq!(stats.peak_offscreen_attachment_bytes, resident);
        assert_eq!((stats.filter_pass_count, stats.backdrop_copy_bytes), (0, 0));
        if frame == 1 {
            drop(prepass);
            drop(encoder);
            continue;
        }
        if frame == 2 {
            let source = gpu.texture([1, 1], SDR, Usage::COPY_SRC);
            let dest = gpu.texture([1, 1], SDR, Usage::COPY_DST);
            encoder.copy_texture_to_texture(
                source.as_image_copy(),
                dest.as_image_copy(),
                source.size(),
            );
            source.destroy();
            assert!(
                pollster::block_on(fret_wgpu::submit_checked(&gpu.device, &gpu.queue, encoder))
                    .is_err()
            );
            prepass.abort();
            continue;
        }
        gpu.record(
            &mut encoder,
            prepass.state(),
            &output,
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            None,
        );
        let (submission, pixels) = gpu.submit::<[u8; 4]>(encoder, &output);
        prepass.submitted(&submission);
        if frame <= 4 {
            assert_eq!(pixels, reference);
        } else if let Some(pixels) = pixels {
            assert_eq!(pixels[(SIZE[0] * 12 + 12) as usize], [0, 0, 255, 255]);
        }
    }
}

#[test]
fn calibrated_hdr_keeps_paper_white_and_blur_rejects_a_glare_impulse() {
    const HALF_LINEAR: u16 = 0x3800;
    const GLARE_25_LINEAR: u16 = 0x4e40;
    const PAPER_WHITE_2_LINEAR: u16 = 0x4000;
    const OPAQUE_HALF_FLOAT: u16 = 0x3c00;

    let mut gpu = Gpu::new();
    let mut state = gpu.renderer.create_pass_state();
    let mapping = SurfaceMapping::new(
        [128.0, 96.0],
        Rect::new(0.0, 0.0, 128.0, 96.0),
        1.0,
        1.0,
        [0.0; 4],
    );
    assert_eq!(
        (mapping.sdr_white_scale(), mapping.hdr_headroom()),
        (1.0, 1.0)
    );
    state.set_surface_calibration(mapping.with_hdr_calibration(2.0, 4.0));
    let scene = gpu.texture(
        SIZE,
        HDR,
        Usage::COPY_SRC | Usage::COPY_DST | Usage::TEXTURE_BINDING,
    );
    let count = (SIZE[0] * SIZE[1]) as usize;
    let mut scene_pixels = vec![[HALF_LINEAR, HALF_LINEAR, HALF_LINEAR, OPAQUE_HALF_FLOAT]; count];
    for y in 46..50 {
        for x in 62..66 {
            scene_pixels[(y * SIZE[0] + x) as usize] = [
                GLARE_25_LINEAR,
                GLARE_25_LINEAR,
                GLARE_25_LINEAR,
                OPAQUE_HALF_FLOAT,
            ];
        }
    }
    gpu.write(&scene, &scene_pixels);
    gpu.renderer
        .register_external_texture(TextureId(3), texture_desc(&scene))
        .unwrap();
    let mut list = DrawList::new();
    quad(&mut list, Rect::new(4.0, 4.0, 16.0, 16.0), Color::WHITE);
    list.push_external_texture(
        Rect::new(8.0, 40.0, 12.0, 16.0),
        TextureId(3),
        UvRect {
            u0: 0.49,
            v0: 0.49,
            u1: 0.51,
            v1: 0.51,
        },
        Color::WHITE,
        Corners::default(),
    );
    blur(&mut list, Rect::new(24.0, 28.0, 80.0, 40.0), 12.0);
    let hdr = TARGET.with_color_format(HDR);
    gpu.renderer
        .prepare(&mut state, &gpu.queue, &list, hdr, surface(SIZE))
        .unwrap();
    let output = color_target(&gpu, SIZE, HDR);
    let mut encoder = gpu.encoder();
    encoder.copy_texture_to_texture(scene.as_image_copy(), output.as_image_copy(), scene.size());
    gpu.renderer
        .prepare_layers(&mut state, &mut encoder, SIZE, BackdropSource::Copy(&scene))
        .unwrap();
    let stats = state.last_stats();
    assert_eq!(stats.filter_pass_count, 3);
    assert!(stats.backdrop_copy_bytes > u64::from(SIZE[0] * SIZE[1] * 8));
    gpu.record(&mut encoder, &state, &output, wgpu::LoadOp::Load, None);
    if let Some(pixels) = gpu.submit::<[u16; 4]>(encoder, &output).1 {
        let at = |x, y| pixels[(SIZE[0] * y + x) as usize];
        assert_eq!(
            at(8, 8),
            [
                PAPER_WHITE_2_LINEAR,
                PAPER_WHITE_2_LINEAR,
                PAPER_WHITE_2_LINEAR,
                OPAQUE_HALF_FLOAT,
            ]
        );
        let emissive = at(12, 48)[0];
        assert!(
            (0x4001..0x4800).contains(&emissive),
            "HDR shoulder {emissive:#x}"
        );
        let frost = at(64, 48)[0];
        assert!(
            (0x3800..0x3c00).contains(&frost),
            "glare survives blur: {frost:#x}"
        );
    }

    gpu.renderer
        .prepare(&mut state, &gpu.queue, &list, TARGET, surface(SIZE))
        .unwrap();
    let output = color_target(&gpu, SIZE, SDR);
    let mut encoder = gpu.encoder();
    gpu.renderer
        .prepare_layers(&mut state, &mut encoder, SIZE, CLEAR)
        .unwrap();
    gpu.record(
        &mut encoder,
        &state,
        &output,
        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
        None,
    );
    if let Some(pixels) = gpu.submit::<[u8; 4]>(encoder, &output).1 {
        assert_eq!(pixels[(SIZE[0] * 8 + 8) as usize], [255; 4]);
        assert_eq!(pixels[(SIZE[0] * 48 + 12) as usize], [255; 4]);
    }
}

#[test]
fn rounded_clip_preserves_coverage_through_an_offscreen_layer() {
    use fret_cpu::{CpuPixelFormat, CpuTarget, CpuUiRenderer};

    let mut gpu = Gpu::new();
    let mut state = gpu.renderer.create_pass_state();
    let work = Rect::new(8.0, 8.0, 40.0, 32.0);
    let shape = ClipShape::new(Rect::new(9.0, 9.0, 36.0, 28.0), Corners::all(8.0));
    let fonts = font_resolver(|_| None);
    let mut list = DrawList::new();
    let mut direct = None;
    for isolated in [false, true] {
        list.clear();
        if isolated {
            layer(&mut list, work);
        }
        list.push(DrawCmd::PushClip(shape));
        quad(&mut list, work, Color::WHITE);
        list.push(DrawCmd::PopClip);
        if isolated {
            list.push(DrawCmd::PopLayer);
        }
        let mut cpu = vec![[0u8; 4]; (SIZE[0] * SIZE[1]) as usize];
        CpuUiRenderer::new()
            .render(
                &list,
                CpuTarget {
                    pixels: bytemuck::cast_slice_mut(&mut cpu),
                    width: SIZE[0],
                    height: SIZE[1],
                    stride: SIZE[0] as usize * 4,
                    format: CpuPixelFormat::Rgba8Srgb,
                    scale_factor: 1.0,
                },
                DamageRegion::FULL,
                &fonts,
            )
            .unwrap();
        let cpu_alpha = cpu.iter().map(|pixel| pixel[3]).collect::<Vec<_>>();
        assert!(cpu_alpha.iter().any(|alpha| (1..255).contains(alpha)));
        gpu.renderer
            .prepare(&mut state, &gpu.queue, &list, TARGET, surface(SIZE))
            .unwrap();
        let output = color_target(&gpu, SIZE, SDR);
        let mut encoder = gpu.encoder();
        gpu.renderer
            .prepare_layers(&mut state, &mut encoder, SIZE, CLEAR)
            .unwrap();
        assert_eq!(state.last_stats().layer_pass_count, u32::from(isolated));
        gpu.record(
            &mut encoder,
            &state,
            &output,
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            None,
        );
        if let Some(pixels) = gpu.submit::<[u8; 4]>(encoder, &output).1 {
            let alpha = pixels.iter().map(|pixel| pixel[3]).collect::<Vec<_>>();
            for (index, (gpu_alpha, cpu_alpha)) in alpha.iter().zip(cpu_alpha).enumerate() {
                assert!(gpu_alpha.abs_diff(cpu_alpha) <= 1, "clip pixel {index}");
            }
            if isolated {
                assert_eq!(Some(&alpha), direct.as_ref());
            } else {
                direct = Some(alpha);
            }
        }
    }
}

fn font(data: &'static [u8]) -> FontSource<'static> {
    FontSource {
        data,
        index: 0,
        normalized_coords: &[],
        embolden: false,
        skew_degrees: None,
    }
}

fn glyph(font_id: u32, glyph_id: u16, px: u16, [x, y]: [f32; 2]) -> PositionedGlyph {
    assert_ne!(glyph_id, 0);
    PositionedGlyph {
        key: GlyphKey {
            font_id,
            glyph_id,
            size_px_q4: px * 16,
        },
        x,
        y,
    }
}

#[test]
fn transformed_glyph_reuses_a_distance_field_and_obeys_reverse_z() {
    let mut gpu = Gpu::new();
    let mut state = gpu.renderer.create_pass_state();
    let mut list = DrawList::new();
    let font_data = ttf_noto_sans::REGULAR;
    let fonts = font_resolver(|_| Some(font(font_data)));
    let id = skrifa::FontRef::from_index(font_data, 0)
        .unwrap()
        .charmap()
        .map('A')
        .unwrap_or_default()
        .to_u32() as u16;
    for (step, scale) in [1.0, 1.25, 1.75].into_iter().enumerate() {
        list.clear();
        list.push_transform(
            glam::Mat4::from_scale_rotation_translation(
                glam::Vec3::splat(scale),
                glam::Quat::from_rotation_z(0.19),
                glam::vec3(32.0, 6.0, 0.0),
            )
            .to_cols_array_2d(),
        );
        list.push_glyph_run(&[glyph(0, id, 27, [8.0, 32.0])], Color::WHITE);
        list.push(DrawCmd::PopTransform);
        let stats = gpu
            .renderer
            .prepare_with_resolver(&mut state, &gpu.queue, &list, TARGET, surface(SIZE), &fonts)
            .unwrap();
        assert_eq!(stats.glyph_instances, 1);
        assert_eq!(stats.atlas_rasterizations, u32::from(step == 0));
        assert_eq!(stats.atlas_upload_bytes == 0, step != 0);
        let output = color_target(&gpu, SIZE, SDR);
        let mut encoder = gpu.encoder();
        gpu.record(
            &mut encoder,
            &state,
            &output,
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            None,
        );
        if let Some(pixels) = gpu.submit::<[u8; 4]>(encoder, &output).1 {
            assert!(pixels.iter().filter(|pixel| pixel[3] > 240).count() >= 32);
            assert!(pixels.iter().any(|pixel| (16..240).contains(&pixel[3])));
        }
    }

    list.clear();
    list.push_glyph_run(&[glyph(0, id, 32, [48.0, 50.0])], Color::WHITE);
    let depth = TextureFormat::Depth32Float;
    let depth_view = gpu
        .texture(SIZE, depth, Usage::RENDER_ATTACHMENT)
        .create_view(&Default::default());
    let depth_target = TARGET
        .with_depth_format(depth)
        .with_depth_compare(wgpu::CompareFunction::GreaterEqual);
    for z in [0.8, 0.4] {
        let world = UiSurface::WorldSpace3D {
            width: SIZE[0] as f32,
            height: SIZE[1] as f32,
            pixels_per_unit: 64.0,
            raster_scale: 1.0,
            model_matrix: glam::Mat4::from_translation(glam::vec3(0.0, 0.0, z)).to_cols_array_2d(),
        };
        let stats = gpu
            .renderer
            .prepare_with_resolver(&mut state, &gpu.queue, &list, depth_target, world, &fonts)
            .unwrap();
        assert_eq!(stats.glyph_instances, 1);
        assert_eq!(stats.atlas_upload_bytes, 0);
        let output = color_target(&gpu, SIZE, SDR);
        let mut encoder = gpu.encoder();
        gpu.record(
            &mut encoder,
            &state,
            &output,
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            Some((&depth_view, glam::Mat4::IDENTITY.to_cols_array_2d())),
        );
        if let Some(pixels) = gpu.submit::<[u8; 4]>(encoder, &output).1 {
            assert_eq!(pixels.iter().any(|pixel| pixel[3] > 230), z > 0.625);
        }
    }
}

#[test]
fn rare_cjk_scroll_defers_new_rasters_without_evicting_host_glyphs() {
    let mut gpu = Gpu::new();
    let mut host = gpu.renderer.create_pass_state();
    let mut quota = SandboxRenderQuota::default();
    quota.glyph_atlas = GlyphAtlasBudget {
        max_pages: 3,
        max_bytes: 6 * 1024 * 1024,
    };
    quota.max_new_glyphs_per_frame = NonZeroU32::new(8).unwrap();
    quota.max_glyph_evictions_per_frame = 1;
    let mut restricted = gpu.renderer.create_sandbox_pass_state(quota);
    let mut host_list = DrawList::new();
    let cjk = skrifa::FontRef::from_index(CJK, 0).unwrap().charmap();
    let emoji = skrifa::FontRef::from_index(EMOJI, 0)
        .unwrap()
        .charmap()
        .map('😀')
        .unwrap_or_default()
        .to_u32() as u16;
    let fonts = font_resolver(|id| match id {
        0 => Some(font(CJK)),
        1 => Some(font(EMOJI)),
        _ => None,
    });
    let common = glyph(
        0,
        cjk.map('中').unwrap_or_default().to_u32() as u16,
        23,
        [8.0, 30.0],
    );
    let host_scope = FontScope::new(next_font_namespace(), 0);
    host_list.set_font_scope(host_scope);
    assert_eq!(
        gpu.renderer
            .prewarm_glyphs(
                &gpu.queue,
                host_scope,
                (surface(SIZE), glam::Mat4::IDENTITY.to_cols_array_2d()),
                [common],
                &fonts
            )
            .unwrap(),
        1
    );
    host_list.push_glyph_run(&[common], Color::WHITE);
    let initial = gpu
        .renderer
        .prepare_with_resolver(
            &mut host,
            &gpu.queue,
            &host_list,
            TARGET,
            surface(SIZE),
            &fonts,
        )
        .unwrap();
    assert_eq!(
        (initial.glyph_instances, initial.atlas_upload_bytes),
        (1, 0)
    );
    let host_pages = gpu.renderer.glyph_atlas_page_count();
    let mods_size = [352, 264];
    let mods_output = color_target(&gpu, mods_size, SDR);
    let mut list = DrawList::new();
    let mut evictions = 0;
    let mut peak_prepare = Duration::ZERO;
    for frame in 0..56 {
        list.clear();
        let glyphs = (0..11)
            .map(|index| {
                let ch = char::from_u32(0x5120 + (frame * 8 + 10 - index) as u32).unwrap();
                glyph(
                    0,
                    cjk.map(ch).unwrap_or_default().to_u32() as u16,
                    70,
                    [(index % 4 * 88 + 6) as f32, (index / 4 * 88 + 74) as f32],
                )
            })
            .chain([glyph(1, emoji, 70, [270.0, 250.0])])
            .collect::<Vec<_>>();
        list.push_glyph_run(&glyphs, Color::WHITE);
        for attempt in 0..2 {
            let start = Instant::now();
            let stats = gpu
                .renderer
                .prepare_with_resolver(
                    &mut restricted,
                    &gpu.queue,
                    &list,
                    TARGET,
                    surface(mods_size),
                    &fonts,
                )
                .unwrap();
            peak_prepare = peak_prepare.max(start.elapsed());
            evictions += stats.glyph_evictions;
            assert!(stats.glyph_evictions <= 1);
            assert!(stats.atlas_rasterizations <= 8);
            if attempt == 0 {
                assert!(stats.deferred_glyph_rasters > 0 || stats.glyph_instances == 12);
                if frame > 0 {
                    assert!(stats.glyph_instances >= 4, "scroll frame {frame}");
                }
            } else {
                assert_eq!(stats.deferred_glyph_rasters, 0, "scroll frame {frame}");
                assert_eq!(stats.glyph_instances, 12, "scroll frame {frame}");
            }
            let mut encoder = gpu.encoder();
            gpu.record(
                &mut encoder,
                &restricted,
                &mods_output,
                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                None,
            );
            if let Some(pixels) = gpu.submit::<[u8; 4]>(encoder, &mods_output).1 {
                let lit = |cell: usize| {
                    let y = cell / 4 * 88;
                    let x = cell % 4 * 88;
                    (y..y + 88).any(|row| {
                        pixels[row * 352 + x..row * 352 + x + 88]
                            .iter()
                            .any(|[r, g, b, a]| {
                                *a >= 32 && (cell != 11 || r.abs_diff(*g).max(g.abs_diff(*b)) >= 16)
                            })
                    })
                };
                if frame > 0 {
                    assert!(
                        (8..12).all(lit),
                        "visible overlap disappeared at {frame}:{attempt}"
                    );
                }
                if attempt == 1 {
                    assert!((0..12).all(lit));
                }
            }
        }
        let stats = gpu
            .renderer
            .prepare(&mut host, &gpu.queue, &host_list, TARGET, surface(SIZE))
            .unwrap();
        no_upload(stats);
        assert_eq!((stats.glyph_instances, stats.glyph_evictions), (1, 0));
        assert_eq!(gpu.renderer.glyph_atlas_page_count(), host_pages);
    }
    assert!(evictions > 0, "fixture did not recycle a restricted page");
    eprintln!("CJK/emoji scroll peak preparation: {peak_prepare:?}; page evictions: {evictions}");
}

#[test]
fn static_text_finishes_after_a_clipped_cold_bitmap_uses_the_first_raster() {
    let mut gpu = Gpu::new();
    gpu.renderer
        .set_max_new_glyphs_per_frame(NonZeroU32::new(1).unwrap());
    let mut state = gpu.renderer.create_pass_state();
    let mut list = DrawList::new();
    let emoji = skrifa::FontRef::from_index(EMOJI, 0)
        .unwrap()
        .charmap()
        .map('😀')
        .unwrap_or_default()
        .to_u32() as u16;
    let ahem = font_test_data::AHEM;
    let chars = skrifa::FontRef::from_index(ahem, 0).unwrap().charmap();
    let fonts = font_resolver(|id| match id {
        0 => Some(font(EMOJI)),
        1 => Some(font(ahem)),
        _ => None,
    });
    let cold_bitmap = glyph(0, emoji, 32, [200.0, 48.0]);
    list.push_glyph_run(&[cold_bitmap], Color::WHITE);
    list.push_glyph_run(
        &[
            glyph(
                1,
                chars.map('A').unwrap_or_default().to_u32() as u16,
                24,
                [8.0, 48.0],
            ),
            glyph(
                1,
                chars.map('B').unwrap_or_default().to_u32() as u16,
                24,
                [48.0, 48.0],
            ),
        ],
        Color::WHITE,
    );

    for (glyphs, deferred) in [(0, true), (1, true), (2, false)] {
        let stats = gpu
            .renderer
            .prepare_with_resolver(&mut state, &gpu.queue, &list, TARGET, surface(SIZE), &fonts)
            .unwrap();
        assert_eq!(
            (stats.atlas_rasterizations, stats.glyph_instances),
            (1, glyphs)
        );
        assert_eq!(stats.deferred_glyph_rasters != 0, deferred);
        assert_eq!(state.has_deferred_glyphs(), deferred);
        if deferred {
            // A dock may recompose the same paint into a new revision on every redraw.
            let _ = list.commands_mut();
        }
    }
    let output = color_target(&gpu, SIZE, SDR);
    let mut encoder = gpu.encoder();
    gpu.record(
        &mut encoder,
        &state,
        &output,
        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
        None,
    );
    if let Some(pixels) = gpu.submit::<[u8; 4]>(encoder, &output).1 {
        for x in [20, 60] {
            assert_eq!(pixels[40 * SIZE[0] as usize + x], [255; 4]);
        }
    }
    let stats = gpu
        .renderer
        .prepare_with_resolver(&mut state, &gpu.queue, &list, TARGET, surface(SIZE), &fonts)
        .unwrap();
    assert_eq!(
        (stats.glyph_instances, stats.deferred_glyph_rasters),
        (2, 0)
    );
    no_upload(stats);

    list.glyphs_mut()[0].x = 88.0;
    let stats = gpu
        .renderer
        .prepare_with_resolver(&mut state, &gpu.queue, &list, TARGET, surface(SIZE), &fonts)
        .unwrap();
    assert_eq!((stats.glyph_instances, stats.atlas_rasterizations), (3, 1));
    assert!(!state.has_deferred_glyphs());
}

#[test]
fn rotation_keeps_color_glyphs_at_their_projected_raster_density() {
    let mut gpu = Gpu::new();
    let mut state = gpu.renderer.create_pass_state();
    let output = color_target(&gpu, SIZE, SDR);
    let emoji = skrifa::FontRef::from_index(EMOJI, 0)
        .unwrap()
        .charmap()
        .map('😀')
        .unwrap_or_default()
        .to_u32() as u16;
    // The COLR v0 base glyph has eight palette layers.
    for (face, glyph_id) in [(font_test_data::COLRV0V1, 168), (EMOJI, emoji)] {
        let glyph = glyph(0, glyph_id, 128, [4.0, 86.0]);
        let fonts = font_resolver(|_| Some(font(face)));
        let mut upright = DrawList::new();
        upright.push_glyph_run(&[glyph], Color::WHITE);
        let upright = gpu
            .renderer
            .prepare_with_resolver(
                &mut state,
                &gpu.queue,
                &upright,
                TARGET,
                surface(SIZE),
                &fonts,
            )
            .unwrap();
        assert_eq!(upright.glyph_instances, 1);
        assert!(upright.atlas_upload_bytes > 8192);

        let mut list = DrawList::new();
        let pivot = glam::Mat4::from_translation(glam::vec3(glyph.x, glyph.y, 0.0));
        list.push_transform(
            (pivot * glam::Mat4::from_rotation_z(-0.3) * pivot.inverse()).to_cols_array_2d(),
        );
        list.push_glyph_run(&[glyph], Color::WHITE);
        list.push(DrawCmd::PopTransform);
        let rotated = gpu
            .renderer
            .prepare_with_resolver(&mut state, &gpu.queue, &list, TARGET, surface(SIZE), &fonts)
            .unwrap();
        assert_eq!(rotated.glyph_instances, 1);
        assert_eq!(rotated.atlas_upload_bytes, upright.atlas_upload_bytes);
        let mut encoder = gpu.encoder();
        gpu.record(
            &mut encoder,
            &state,
            &output,
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            None,
        );
        if let Some(pixels) = gpu.submit::<[u8; 4]>(encoder, &output).1 {
            assert!(
                pixels
                    .iter()
                    .any(|[r, g, b, a]| { *a > 128 && r.abs_diff(*g).max(g.abs_diff(*b)) > 32 })
            );
        }
    }
}

#[test]
fn sandbox_rejects_excessive_fill_and_filter_work_before_encoding() {
    let mut gpu = Gpu::new();
    let mut limits = SandboxRenderQuota::default();
    limits.max_pixel_flux = 128 * 96 * 4;
    limits.max_offscreen_passes = 0;
    limits.max_filter_passes = 2;
    let mut state = gpu.renderer.create_sandbox_pass_state(limits);
    let mut list = DrawList::new();
    let rect = Rect::new(0.0, 0.0, 128.0, 96.0);
    quad(&mut list, rect, RED);
    let good = gpu
        .renderer
        .prepare(&mut state, &gpu.queue, &list, TARGET, surface(SIZE))
        .unwrap();
    for _ in 0..5 {
        quad(&mut list, rect, Color::WHITE.modulate_alpha(0.5));
    }
    assert!(matches!(
        gpu.renderer
            .prepare(&mut state, &gpu.queue, &list, TARGET, surface(SIZE)),
        Err(RenderError::GpuAdmissionExceeded {
            resource: GpuAdmissionResource::SandboxPixelFlux,
            ..
        })
    ));
    list.clear();
    layer(&mut list, rect);
    quad(&mut list, rect, RED);
    list.push(DrawCmd::PopLayer);
    assert!(matches!(
        gpu.renderer
            .prepare(&mut state, &gpu.queue, &list, TARGET, surface(SIZE)),
        Err(RenderError::GpuAdmissionExceeded {
            resource: GpuAdmissionResource::SandboxOffscreenPasses,
            ..
        })
    ));
    list.clear();
    blur(&mut list, rect, 12.0);
    assert!(matches!(
        gpu.renderer
            .prepare(&mut state, &gpu.queue, &list, TARGET, surface(SIZE)),
        Err(RenderError::GpuAdmissionExceeded {
            resource: GpuAdmissionResource::SandboxFilterPasses,
            ..
        })
    ));
    assert_eq!(state.last_stats(), good);
    let output = color_target(&gpu, SIZE, SDR);
    let mut encoder = gpu.encoder();
    assert!(matches!(
        gpu.renderer
            .prepare_layers(&mut state, &mut encoder, [SIZE[0] * 2, SIZE[1]], CLEAR,),
        Err(RenderError::SandboxProjection)
    ));
    gpu.record(
        &mut encoder,
        &state,
        &output,
        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
        None,
    );
    if let Some(pixels) = gpu.submit::<[u8; 4]>(encoder, &output).1 {
        assert_eq!(pixels[0], [255, 0, 0, 255]);
    }
}

#[test]
fn batched_per_glyph_modulation_renders_distinct_colors_in_one_draw_cmd() {
    let mut gpu = Gpu::new();
    let mut state = gpu.renderer.create_pass_state();
    let mut list = DrawList::new();
    let font_data = font_test_data::AHEM;
    let fonts = font_resolver(|_| Some(font(font_data)));
    let id = skrifa::FontRef::from_index(font_data, 0)
        .unwrap()
        .charmap()
        .map('A')
        .unwrap_or_default()
        .to_u32() as u16;
    let glyphs = [
        glyph(0, id, 24, [8.0, 48.0]),
        glyph(0, id, 24, [48.0, 48.0]),
        glyph(0, id, 24, [88.0, 48.0]),
    ];
    let source = list.append_modulated_glyphs_at(&glyphs, [0.0, 0.0], |index| match index {
        0 => (
            [0.0, 0.0],
            GlyphModulation {
                color_scale: [1.0, 0.0, 0.0, 1.0],
            },
        ),
        1 => (
            [0.0, 0.0],
            GlyphModulation {
                color_scale: [0.0, 0.0, 1.0, 1.0],
            },
        ),
        _ => (
            [0.0, 0.0],
            GlyphModulation {
                color_scale: [1.0, 1.0, 1.0, 0.0],
            },
        ),
    });
    list.push(DrawCmd::GlyphRun {
        source,
        color: Color::WHITE,
        offset: [0.0, 0.0],
        stroke_width: 0.0,
        tint_color_glyphs: false,
    });
    assert_eq!(list.commands().len(), 1);
    let stats = gpu
        .renderer
        .prepare_with_resolver(&mut state, &gpu.queue, &list, TARGET, surface(SIZE), &fonts)
        .unwrap();
    assert_eq!(stats.glyph_instances, 2);
    let output = color_target(&gpu, SIZE, SDR);
    let mut encoder = gpu.encoder();
    gpu.record(
        &mut encoder,
        &state,
        &output,
        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
        None,
    );
    if let Some(pixels) = gpu.submit::<[u8; 4]>(encoder, &output).1 {
        let sample = |x: u32, y: u32| pixels[(y * SIZE[0] + x) as usize];
        let red = sample(20, 40);
        let blue = sample(60, 40);
        let hidden = sample(100, 40);
        assert!(red[0] > 200 && red[2] < 10 && red[3] > 200, "red={red:?}");
        assert!(
            blue[2] > 200 && blue[0] < 10 && blue[3] > 200,
            "blue={blue:?}"
        );
        assert_eq!(hidden, [0, 0, 0, 0], "hidden={hidden:?}");
    }
}

#[test]
fn transparent_text_never_resolves_its_font_when_other_text_is_modulated() {
    let mut gpu = Gpu::new();
    let mut state = gpu.renderer.create_pass_state();
    let mut list = DrawList::new();
    let data = font_test_data::AHEM;
    let id = skrifa::FontRef::from_index(data, 0)
        .unwrap()
        .charmap()
        .map('A')
        .unwrap_or_default()
        .to_u32() as u16;
    let missing_lookups = std::cell::Cell::new(0);
    let fonts = font_resolver(|id| {
        if id == 0 {
            Some(font(data))
        } else {
            missing_lookups.set(missing_lookups.get() + 1);
            None
        }
    });
    list.push_glyph_run(&[glyph(1, id, 24, [8.0, 48.0])], Color::TRANSPARENT);
    let unmodulated = gpu.renderer.prepare_with_resolver(
        &mut state,
        &gpu.queue,
        &list,
        TARGET,
        surface(SIZE),
        &fonts,
    );
    let source =
        list.append_modulated_glyphs_at(&[glyph(0, id, 24, [48.0, 48.0])], [0.0; 2], |_| {
            (
                [0.0; 2],
                GlyphModulation {
                    color_scale: [0.5, 1.0, 1.0, 1.0],
                },
            )
        });
    list.push(DrawCmd::GlyphRun {
        source,
        color: Color::WHITE,
        offset: [0.0; 2],
        stroke_width: 0.0,
        tint_color_glyphs: false,
    });
    let modulated = gpu.renderer.prepare_with_resolver(
        &mut state,
        &gpu.queue,
        &list,
        TARGET,
        surface(SIZE),
        &fonts,
    );
    assert_eq!(unmodulated.unwrap().glyph_instances, 0);
    assert_eq!(modulated.unwrap().glyph_instances, 1);
    assert_eq!(missing_lookups.get(), 0);
}
