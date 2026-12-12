#![cfg(not(target_arch = "wasm32"))]

#[path = "support/atlas_pages.rs"]
mod atlas_pages;
#[path = "../../fret-canvas/src/lib.rs"]
pub mod canvas;
#[path = "support/clipping.rs"]
mod clipping;
#[path = "support/feathered_wires.rs"]
mod feathered_wires;
#[path = "support/glyph_effects.rs"]
mod glyph_effects;
#[path = "support/glyph_weight.rs"]
mod glyph_weight;
#[path = "support/layers.rs"]
mod layers;
#[path = "support/paint_slots.rs"]
mod paint_slots;
#[path = "support/production_ratchets.rs"]
mod production_ratchets;
#[path = "support/projective_clipping.rs"]
mod projective_clipping;
#[path = "support/quad_compositing.rs"]
mod quad_compositing;
#[path = "support/quad_style.rs"]
mod quad_style;
#[path = "support/render_slots.rs"]
mod render_slots;
#[path = "support/screen_polish.rs"]
mod screen_polish;
#[path = "support/sprite_sampling.rs"]
mod sprite_sampling;
#[path = "support/staging_ring.rs"]
mod staging_ring;
#[path = "support/vector_icon.rs"]
mod vector_icon;

use fret_render::{FontSource, font_resolver};
use skrifa::MetadataProvider;
use std::sync::Arc;

use bytemuck::Pod;
use fret_core::{
    NodeId, NodeKind, NodeStyle, UiTree,
    layout::Length,
    paint::{PaintCache, extract_draw_list},
    text::{Blob, GenericFamily, TextLayoutCache, TextStyle},
};
use fret_render::{
    BoxShadow, ClipShape, Color, Corners, DrawCmd, DrawList, GlyphKey, MaterialId, NineSliceInsets,
    PositionedGlyph, QuadDecoration, Rect, TextureId, UiSurface, UvRect, next_font_namespace,
};
use fret_wgpu::{
    AlphaMode, BatchBreakReason, ColorTransfer, ExternalTextureDesc, FrameStats, GammaParams,
    MaterialDesc, PassTargetKey, RenderError, UiPassState, WgpuUiRenderer, ortho_projection,
    renderer::{InstanceUpload, QUAD_SHADER_PRELUDE},
};

type Matrix = [[f32; 4]; 4];
const IDENTITY: Matrix = glam::Mat4::IDENTITY.to_cols_array_2d();

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const TARGET: PassTargetKey = PassTargetKey::new(FORMAT);
const WORLD_TARGET: PassTargetKey =
    PassTargetKey::new(FORMAT).with_depth_format(wgpu::TextureFormat::Depth32Float);
const SIDE: u32 = 128;
const SURFACE: UiSurface = UiSurface::Offscreen {
    width: SIDE as f32,
    height: SIDE as f32,
    scale_factor: 1.0,
};
const RED: Color = Color::from_linear(1.0, 0.0, 0.0, 1.0);
const GREEN: Color = Color::from_linear(0.0, 1.0, 0.0, 1.0);
const BLUE: Color = Color::from_linear(0.0, 0.0, 1.0, 1.0);

fn texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    sampled_texture(device, width, height, format, usage, 1)
}

fn sampled_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
    sample_count: u32,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

fn put(queue: &wgpu::Queue, texture: &wgpu::Texture, bytes: &[u8]) {
    queue.write_texture(
        texture.as_image_copy(),
        bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(texture.width() * 4),
            rows_per_image: None,
        },
        texture.size(),
    );
}

fn render_pixels(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &WgpuUiRenderer,
    state: &UiPassState,
    projections: impl IntoIterator<Item = Matrix>,
    (target, depth): (PassTargetKey, Option<f32>),
) -> Vec<[u8; 4]> {
    let mut encoder = device.create_command_encoder(&Default::default());
    let readback = record_pixels(device, &mut encoder, target, depth, |pass| {
        let mut ui_pass = fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]);
        for projection in projections {
            renderer
                .render_with_projection(state, &mut ui_pass, projection)
                .unwrap();
        }
    });
    let submission = queue.submit([encoder.finish()]);
    read_pixels(device, submission, &readback)
}

fn record_pixels(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    key: PassTargetKey,
    depth: Option<f32>,
    record: impl FnOnce(&mut wgpu::RenderPass<'_>),
) -> wgpu::Buffer {
    record_pixels_from_scene(device, encoder, key, depth, None, record)
}

fn record_pixels_from_scene(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    key: PassTargetKey,
    depth: Option<f32>,
    scene: Option<&wgpu::Texture>,
    record: impl FnOnce(&mut wgpu::RenderPass<'_>),
) -> wgpu::Buffer {
    let target = texture(
        device,
        SIDE,
        SIDE,
        key.color_format(),
        wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST,
    );
    let load = if let Some(scene) = scene {
        assert_eq!(key.sample_count(), 1);
        encoder.copy_texture_to_texture(
            scene.as_image_copy(),
            target.as_image_copy(),
            target.size(),
        );
        wgpu::LoadOp::Load
    } else {
        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
    };
    let view = target.create_view(&Default::default());
    let msaa = (key.sample_count() > 1).then(|| {
        sampled_texture(
            device,
            SIDE,
            SIDE,
            key.color_format(),
            wgpu::TextureUsages::RENDER_ATTACHMENT,
            key.sample_count(),
        )
        .create_view(&Default::default())
    });
    let depth_view = key.depth_format().map(|format| {
        sampled_texture(
            device,
            SIDE,
            SIDE,
            format,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
            key.sample_count(),
        )
        .create_view(&Default::default())
    });
    let row_bytes = SIDE * key.color_format().block_copy_size(None).unwrap();
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(SIDE * row_bytes),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: msaa.as_ref().unwrap_or(&view),
                depth_slice: None,
                resolve_target: msaa.as_ref().map(|_| &view),
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: depth_view.as_ref().map(|view| {
                wgpu::RenderPassDepthStencilAttachment {
                    view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(depth.unwrap_or(1.0)),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: key
                        .depth_format()
                        .filter(|format| format.has_stencil_aspect())
                        .map(|_| wgpu::Operations {
                            load: wgpu::LoadOp::Clear(0),
                            store: wgpu::StoreOp::Discard,
                        }),
                }
            }),
            ..Default::default()
        });
        record(&mut pass);
    }
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row_bytes),
                rows_per_image: None,
            },
        },
        target.size(),
    );
    readback
}

fn read_pixels<T: Pod>(
    device: &wgpu::Device,
    submission: wgpu::SubmissionIndex,
    readback: &wgpu::Buffer,
) -> Vec<T> {
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    readback.map_async(wgpu::MapMode::Read, .., move |result| {
        send.send(result).unwrap()
    });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: None,
        })
        .unwrap();
    receive.recv().unwrap().unwrap();
    bytemuck::cast_slice(&readback.get_mapped_range(..).unwrap()).to_vec()
}

fn at(pixels: &[[u8; 4]], x: u32, y: u32) -> [u8; 4] {
    pixels[(x + y * SIDE) as usize]
}

#[test]
fn cpu_matches_hardware_srgb_on_decorated_cards_and_text() {
    use fret_cpu::{CpuPixelFormat, CpuTarget, CpuUiRenderer};
    use fret_render::{BorderWidths, ClipPolygon, DamageRegion, QuadPaint};

    let instance = primary_gpu_instance();
    let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
        eprintln!("Skipping software-renderer parity: no hardware GPU adapter");
        return;
    };
    if adapter.get_info().device_type == wgpu::DeviceType::Cpu {
        eprintln!("Skipping software-renderer parity: no hardware GPU adapter");
        return;
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let key = PassTargetKey::new(wgpu::TextureFormat::Rgba8UnormSrgb);
    let mut gpu = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = gpu.create_pass_state();
    let mut list = DrawList::new();
    list.push(quad(
        Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32),
        Color::from_srgb8(33, 43, 55, 255),
    ));
    let shadow = list.push_decoration(&QuadDecoration {
        shadows: [
            BoxShadow {
                offset: [1.0, 3.0],
                blur: 2.0,
                spread: 1.0,
                color: Color::BLACK.modulate_alpha(0.5),
                inset: false,
            },
            BoxShadow {
                offset: [0.0, 2.0],
                color: Color::BLACK.modulate_alpha(0.22),
                inset: true,
                ..Default::default()
            },
        ]
        .into_iter()
        .collect(),
        ..Default::default()
    });
    list.push_quad(
        Rect::new(10.0, 12.0, 107.0, 88.0),
        Color::from_srgb8(218, 226, 233, 255),
        BorderWidths::all(2.0),
        1.0,
        QuadPaint {
            border_color: Color::from_srgb8(145, 174, 196, 255),
            corners: Corners::all(9.0),
            decoration: Some(shadow),
        },
    );
    list.push_clip_polygon(
        ClipPolygon::new(&[[16.0, 61.0], [109.0, 61.0], [109.0, 91.0], [28.0, 91.0]]).unwrap(),
    );
    list.push_quad(
        Rect::new(16.0, 62.0, 92.0, 30.0),
        Color::from_srgb8(92, 152, 200, 255),
        BorderWidths::all(1.0),
        0.85,
        QuadPaint {
            border_color: Color::from_srgb8(66, 103, 150, 255),
            corners: Corners::all(5.0),
            decoration: None,
        },
    );
    list.push(DrawCmd::PopClip);
    let font = ttf_noto_sans::REGULAR;
    let face = skrifa::FontRef::from_index(font, 0).unwrap();
    let chars = face.charmap();
    let glyphs = std::array::from_fn::<_, 4, _>(|i| PositionedGlyph {
        key: GlyphKey {
            font_id: 1,
            glyph_id: chars
                .map(['F', 'r', 'e', 't'][i])
                .unwrap_or_default()
                .to_u32() as u16,
            size_px_q4: 19 * 16,
        },
        x: [23.25, 35.25, 43.5, 55.0][i],
        y: 49.0,
    });
    let fonts = font_resolver(|_| {
        Some(FontSource {
            data: font,
            index: 0,
            normalized_coords: &[],
            embolden: false,
            skew_degrees: None,
        })
    });
    list.push_glyph_run(&glyphs, Color::from_srgb8(38, 68, 99, 255));
    gpu.prepare_with_resolver(&mut state, &queue, &list, key, SURFACE, &fonts)
        .unwrap();
    let mut encoder = device.create_command_encoder(&Default::default());
    gpu.prepare_layers(
        &mut state,
        &mut encoder,
        [SIDE; 2],
        fret_wgpu::BackdropSource::Clear(wgpu::Color::TRANSPARENT),
    )
    .unwrap();
    let readback = record_pixels(&device, &mut encoder, key, None, |pass| {
        gpu.render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
            .unwrap();
    });
    let gpu_pixels: Vec<u8> = read_pixels(&device, queue.submit([encoder.finish()]), &readback);

    let mut cpus = vec![0; gpu_pixels.len()];
    let cpu = CpuUiRenderer::new()
        .render(
            &list,
            CpuTarget {
                pixels: &mut cpus,
                width: SIDE,
                height: SIDE,
                stride: (SIDE * 4) as usize,
                format: CpuPixelFormat::Rgba8Srgb,
                scale_factor: 1.0,
            },
            DamageRegion::FULL,
            &fonts,
        )
        .unwrap();
    assert_eq!(cpu.pixels_touched, (SIDE * SIDE) as usize);
    let mut max = 0;
    let mut outside = 0;
    for (a, b) in cpus
        .as_chunks::<4>()
        .0
        .iter()
        .zip(gpu_pixels.as_chunks::<4>().0)
    {
        let delta = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        max = max.max(delta);
        outside += usize::from(delta > 3);
    }
    assert!(
        max <= 8 && outside <= (SIDE * SIDE / 200) as usize,
        "largest sRGB error {max}, pixels with error above 3: {outside}"
    );
}

fn spawn_bounded_child(
    tree: &mut UiTree,
    parent: NodeId,
    kind: NodeKind,
    bounds: Rect,
    style: NodeStyle,
) -> NodeId {
    let id = tree.spawn_child(parent, kind, style).unwrap();
    tree.node_mut(id).unwrap().set_bounds(bounds).unwrap();
    id
}

fn quad(bounds: Rect, fill: Color) -> DrawCmd {
    DrawCmd::SdfQuad {
        bounds,
        fill,
        border_width: Default::default(),
        paint: None,
        opacity: 1.0,
    }
}

fn add_shadow(list: &mut DrawList, blur: f32, inset: bool) -> fret_render::QuadDecorationId {
    list.push_decoration(&QuadDecoration {
        shadows: [BoxShadow {
            blur,
            inset,
            color: Color::BLACK.modulate_alpha(0.5),
            ..Default::default()
        }]
        .into_iter()
        .collect(),
        ..Default::default()
    })
}

fn static_panel(fill: Color) -> DrawList {
    let mut list = DrawList::with_capacity(1_000, 0);
    for i in 0..1_000 {
        let x = (i % 40) as f32 * 2.0;
        let y = (i / 40) as f32 * 2.0;
        list.push(quad(Rect::new(x, y, 2.0, 2.0), fill));
    }
    list
}

fn assert_no_upload(stats: FrameStats) {
    assert_eq!(
        (stats.instance_upload_bytes, stats.atlas_upload_bytes),
        (0, 0)
    );
}

fn headless_gpu() -> (wgpu::Adapter, wgpu::Device, wgpu::Queue) {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle().with_env());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .expect("headless GPU adapter");
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))
        .expect("headless GPU device");
    (adapter, device, queue)
}

fn primary_gpu_instance() -> wgpu::Instance {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = if cfg!(target_os = "macos") {
        wgpu::Backends::METAL
    } else {
        wgpu::Backends::PRIMARY
    };
    wgpu::Instance::new(descriptor)
}

fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    target: PassTargetKey,
    topology: wgpu::PrimitiveTopology,
    blend: wgpu::BlendState,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            topology,
            ..Default::default()
        },
        depth_stencil: target.depth_stencil(),
        multisample: wgpu::MultisampleState {
            count: target.sample_count(),
            ..Default::default()
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: target.color_format(),
                blend: Some(blend),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn register_solid_material(
    device: &wgpu::Device,
    renderer: &mut WgpuUiRenderer,
    name: &str,
    target: PassTargetKey,
    shader_clipped: bool,
    batchable: bool,
) -> MaterialId {
    let clip = if shader_clipped {
        "fret_clip_coverage(input, item.clip)"
    } else {
        "1.0"
    };
    let source = r"
            @vertex fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> FretVertex {
                return fret_quad_vertex(vertex, instance, 0.0);
            }
            @fragment fn fs_main(input: FretVertex) -> @location(0) vec4<f32> {
                    let item = fret_instances[input.instance];
                    let clip = CLIP;
                    let color = fret_material_payload_vec4(item, 0u);
                    return fret_target_color(fret_premultiply(vec4<f32>(color.rgb, color.a * fret_material_opacity(item) * clip)));
                }".replace("CLIP", clip);
    register_quad_material(
        device,
        renderer,
        name,
        target,
        shader_clipped,
        batchable,
        &source,
    )
}

fn register_quad_material(
    device: &wgpu::Device,
    renderer: &mut WgpuUiRenderer,
    name: &str,
    target: PassTargetKey,
    shader_clipped: bool,
    batchable: bool,
    source: &str,
) -> MaterialId {
    let layouts = [Some(renderer.material_layout())];
    let material_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(name),
        bind_group_layouts: &layouts,
        immediate_size: 0,
    });
    let material_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(name),
        source: wgpu::ShaderSource::Wgsl(format!("{QUAD_SHADER_PRELUDE}\n{source}").into()),
    });
    renderer.register_material(
        name,
        MaterialDesc {
            target,
            pipeline: pipeline(
                device,
                &material_layout,
                &material_shader,
                target,
                wgpu::PrimitiveTopology::TriangleStrip,
                wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
            ),
            shader_clipped,
            batchable,
            extra_layouts: [None; 3],
        },
    )
}

fn solid_material(
    list: &mut DrawList,
    material: MaterialId,
    bounds: Rect,
    color: Color,
    opacity: f32,
) {
    list.push_material(bounds, material, bytemuck::bytes_of(&color), opacity, 4);
}

fn texture_desc(texture: &wgpu::Texture) -> ExternalTextureDesc {
    ExternalTextureDesc::from_texture(
        texture.clone(),
        ColorTransfer::Linear,
        AlphaMode::Straight,
        fret_wgpu::TextureSamplerDesc::LINEAR,
    )
}

fn external(id: u32, bounds: Rect, tint: Color) -> DrawCmd {
    DrawCmd::ExternalTexture {
        bounds,
        texture: TextureId(id),
        uv: UvRect::FULL,
        tint,
        paint: None,
    }
}

fn sprite(id: u32, bounds: Rect, tint: Color) -> DrawCmd {
    DrawCmd::Sprite {
        bounds,
        texture: TextureId(id),
        uv: UvRect::FULL,
        tint,
        paint: None,
    }
}

fn projection() -> Matrix {
    ortho_projection(SIDE as f32, SIDE as f32)
}

fn regular_font(data: &[u8]) -> FontSource<'_> {
    FontSource {
        data,
        index: 0,
        normalized_coords: &[],
        embolden: false,
        skew_degrees: None,
    }
}

fn positioned_glyph(data: &[u8], character: char, size: u16, x: f32, y: f32) -> PositionedGlyph {
    let face = skrifa::FontRef::from_index(data, 0).unwrap();
    PositionedGlyph {
        key: GlyphKey {
            font_id: 0,
            glyph_id: face.charmap().map(character).unwrap_or_default().to_u32() as u16,
            size_px_q4: size * 16,
        },
        x,
        y,
    }
}

#[test]
fn reverse_z_world_panel_compares_against_scene_depth() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let reverse = WORLD_TARGET.with_depth_compare(wgpu::CompareFunction::GreaterEqual);
    let world = UiSurface::WorldSpace3D {
        width: 128.0,
        height: 128.0,
        pixels_per_unit: 64.0,
        raster_scale: 1.0,
        model_matrix: glam::Mat4::from_translation(glam::vec3(0.0, 0.0, 0.75)).to_cols_array_2d(),
    };
    let mut list = DrawList::new();
    list.push(quad(Rect::new(0.0, 0.0, 64.0, 128.0), GREEN));
    let mut farther = IDENTITY;
    farther[3][2] = -32.0;
    list.push_transform(farther);
    list.push(quad(Rect::new(64.0, 0.0, 64.0, 128.0), RED));
    list.push(DrawCmd::PopTransform);

    for (target, depth, left, right) in [
        (WORLD_TARGET, 0.5, [0; 4], [255, 0, 0, 255]),
        (reverse, 0.5, [0, 255, 0, 255], [0; 4]),
        (reverse, 0.75, [0, 255, 0, 255], [0; 4]),
    ] {
        renderer
            .prepare(&mut state, &queue, &list, target, world)
            .unwrap();
        let pixels = render_pixels(
            &device,
            &queue,
            &renderer,
            &state,
            [IDENTITY],
            (target, Some(depth)),
        );
        assert_eq!(at(&pixels, 32, 64), left);
        assert_eq!(at(&pixels, 96, 64), right);
    }
}

#[test]
fn reverse_z_screen_hud_stays_in_front_of_depth_and_cull_mode_is_part_of_the_key() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    list.push(quad(Rect::new(8.0, 8.0, 16.0, 16.0), GREEN));
    list.push_transform(
        glam::Mat4::from_translation(glam::vec3(24.0, 0.0, 100.0)).to_cols_array_2d(),
    );
    list.push(quad(Rect::new(8.0, 8.0, 16.0, 16.0), GREEN));
    list.push(DrawCmd::PopTransform);
    for (compare, depth) in [
        (wgpu::CompareFunction::Less, 0.1),
        (wgpu::CompareFunction::LessEqual, 0.1),
        (wgpu::CompareFunction::Greater, 0.9),
        (wgpu::CompareFunction::GreaterEqual, 0.9),
    ] {
        let target = WORLD_TARGET.with_depth_compare(compare);
        let mut draw = |target| {
            renderer
                .prepare(&mut state, &queue, &list, target, SURFACE)
                .unwrap();
            let mut encoder = device.create_command_encoder(&Default::default());
            let readback = record_pixels(&device, &mut encoder, target, Some(depth), |pass| {
                renderer
                    .render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
                    .unwrap();
            });
            let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
            [at(&pixels, 12, 12), at(&pixels, 36, 12)]
        };
        assert_eq!(draw(target), [[0, 255, 0, 255]; 2]);
        assert_eq!(
            draw(target.with_cull_mode(Some(wgpu::Face::Back))),
            [[0, 255, 0, 255]; 2]
        );
        assert_eq!(
            draw(target.with_cull_mode(Some(wgpu::Face::Front))),
            [[0; 4]; 2]
        );
    }
}

#[test]
fn right_handed_world_panels_have_positive_z_front_faces() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    list.push(quad(Rect::new(0.0, 0.0, 128.0, 128.0), GREEN));
    let camera = glam::camera::rh::proj::directx::orthographic(-1.0, 1.0, -1.0, 1.0, 0.1, 10.0);
    for (orientation, front) in [(0.0, true), (std::f32::consts::PI, false)] {
        let model = glam::Mat4::from_translation(glam::vec3(0.0, 0.0, -2.0))
            * glam::Mat4::from_rotation_y(orientation);
        let world = UiSurface::WorldSpace3D {
            width: 128.0,
            height: 128.0,
            pixels_per_unit: 64.0,
            raster_scale: 1.0,
            model_matrix: model.to_cols_array_2d(),
        };
        for (face, culled) in [(wgpu::Face::Front, front), (wgpu::Face::Back, !front)] {
            let target = WORLD_TARGET.with_cull_mode(Some(face));
            renderer
                .prepare(&mut state, &queue, &list, target, world)
                .unwrap();
            let pixels = render_pixels(
                &device,
                &queue,
                &renderer,
                &state,
                [camera.to_cols_array_2d()],
                (target, Some(1.0)),
            );
            assert_eq!(
                at(&pixels, 64, 64),
                if culled { [0; 4] } else { [0, 255, 0, 255] }
            );
        }
    }
}

#[test]
fn depth_writes_and_stencil_reference_are_applied_by_builtin_pipelines() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut front = renderer.create_pass_state();
    let mut behind = renderer.create_pass_state();
    let reverse = WORLD_TARGET.with_depth_compare(wgpu::CompareFunction::Greater);
    let bounds = Rect::new(8.0, 8.0, 16.0, 16.0);
    let mut green = DrawList::new();
    green.push(quad(bounds, GREEN));
    let mut red = DrawList::new();
    red.push(quad(bounds, RED));
    renderer
        .prepare(&mut behind, &queue, &red, reverse, SURFACE)
        .unwrap();
    let projected = |z| {
        let mut matrix = projection();
        matrix[3][2] = z;
        matrix
    };
    for (write, expected) in [(false, [255, 0, 0, 255]), (true, [0, 255, 0, 255])] {
        renderer
            .prepare(
                &mut front,
                &queue,
                &green,
                reverse.with_depth_write(write),
                SURFACE,
            )
            .unwrap();
        let mut encoder = device.create_command_encoder(&Default::default());
        let readback = record_pixels(&device, &mut encoder, reverse, Some(0.25), |pass| {
            let mut ui = fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]);
            renderer
                .render_with_projection(&front, &mut ui, projected(0.75))
                .unwrap();
            renderer
                .render_with_projection(&behind, &mut ui, projected(0.5))
                .unwrap();
        });
        let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
        assert_eq!(at(&pixels, 12, 12), expected);
    }

    let face = wgpu::StencilFaceState {
        compare: wgpu::CompareFunction::Equal,
        ..wgpu::StencilFaceState::IGNORE
    };
    let stencil = wgpu::StencilState {
        front: face,
        back: wgpu::StencilFaceState {
            compare: wgpu::CompareFunction::NotEqual,
            ..face
        },
        read_mask: 0xff,
        write_mask: 0,
    };
    assert!(matches!(
        renderer.validate_target(reverse.with_stencil(stencil.clone())),
        Err(RenderError::InvalidDepthStencil)
    ));
    let target = TARGET
        .with_depth_format(wgpu::TextureFormat::Depth24PlusStencil8)
        .with_stencil(stencil);
    renderer
        .prepare(&mut front, &queue, &green, target, SURFACE)
        .unwrap();
    for (reference, expected) in [(0, [0, 255, 0, 255]), (1, [0; 4])] {
        let mut encoder = device.create_command_encoder(&Default::default());
        let pixels = record_pixels(&device, &mut encoder, target, Some(1.0), |pass| {
            pass.set_stencil_reference(reference);
            renderer
                .render_screen(&front, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
                .unwrap();
        });
        let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &pixels);
        assert_eq!(at(&pixels, 12, 12), expected);
    }
}

#[test]
fn two_pass_blends_apply_depth_and_stencil_writes_on_the_source_draw() {
    use fret_render::BlendMode;
    use wgpu::{CompareFunction as Compare, StencilOperation as Op};

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut base = renderer.create_pass_state();
    let mut isolated = renderer.create_pass_state();
    let mut counter = renderer.create_pass_state();
    let bounds = Rect::new(8.0, 8.0, 24.0, 24.0);
    let target = TARGET.with_depth_format(wgpu::TextureFormat::Depth24PlusStencil8);
    let stencil = |pass_op| {
        let face = wgpu::StencilFaceState {
            compare: Compare::Equal,
            pass_op,
            ..wgpu::StencilFaceState::IGNORE
        };
        wgpu::StencilState {
            front: face,
            back: face,
            read_mask: 0xff,
            write_mask: 0xff,
        }
    };
    let projected = |z| {
        let mut matrix = projection();
        matrix[3][2] = z;
        matrix
    };
    let mut list = DrawList::new();
    list.push(quad(bounds, Color::from_linear(0.25, 0.25, 0.25, 1.0)));
    renderer
        .prepare(&mut base, &queue, &list, target, SURFACE)
        .unwrap();
    list.clear();
    list.push(quad(Rect::new(16.0, 8.0, 16.0, 24.0), GREEN));
    renderer
        .prepare(
            &mut counter,
            &queue,
            &list,
            target
                .with_depth_compare(Compare::Always)
                .with_stencil(stencil(Op::Keep)),
            SURFACE,
        )
        .unwrap();

    for (compare, clear_depth) in [(Compare::Less, 1.0), (Compare::Greater, 0.0)] {
        for (mode, value) in [(BlendMode::Screen, 159_u8), (BlendMode::Multiply, 32)] {
            let blend_target = target
                .with_depth_compare(compare)
                .with_depth_write(true)
                .with_stencil(stencil(Op::IncrementClamp));
            list.clear();
            list.push(DrawCmd::PushLayer {
                opacity: 1.0,
                blend_mode: mode,
                bounds,
                color_matrix: None,
            });
            list.push(quad(bounds, Color::from_linear(0.5, 0.5, 0.5, 1.0)));
            list.push(DrawCmd::PopLayer);
            renderer
                .prepare(&mut isolated, &queue, &list, blend_target, SURFACE)
                .unwrap();
            let mut encoder = device.create_command_encoder(&Default::default());
            renderer
                .prepare_layers(
                    &mut isolated,
                    &mut encoder,
                    [SIDE; 2],
                    fret_wgpu::BackdropSource::Clear(wgpu::Color::TRANSPARENT),
                )
                .unwrap();
            let readback =
                record_pixels(&device, &mut encoder, target, Some(clear_depth), |pass| {
                    pass.set_stencil_reference(0);
                    {
                        let mut ui = fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]);
                        renderer
                            .render_with_projection(&base, &mut ui, projected(0.0))
                            .unwrap();
                        renderer
                            .render_with_projection(&isolated, &mut ui, projected(0.5))
                            .unwrap();
                    }
                    pass.set_stencil_reference(1);
                    renderer
                        .render_screen(&counter, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
                        .unwrap();
                });
            let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
            let pixel = at(&pixels, 12, 12);
            assert!(
                pixel[..3].iter().all(|v| v.abs_diff(value) <= 1),
                "{compare:?} {mode:?}: {pixel:?}"
            );
            assert_eq!(pixel[3], 255);
            assert_eq!(
                at(&pixels, 20, 12),
                [0, 255, 0, 255],
                "stencil must advance once"
            );
        }
    }
}

#[test]
fn enlarged_bucketed_layer_remains_opaque_at_its_content_edges() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let bounds = Rect::new(0.0, 0.0, 17.0, 17.0);
    let mut list = DrawList::new();
    list.push(DrawCmd::PushLayer {
        opacity: 1.0,
        blend_mode: fret_render::BlendMode::SrcOver,
        bounds,
        color_matrix: None,
    });
    list.push(quad(bounds, GREEN));
    list.push(DrawCmd::PopLayer);
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer
        .prepare_layers(
            &mut state,
            &mut encoder,
            [SIDE; 2],
            fret_wgpu::BackdropSource::Clear(wgpu::Color::TRANSPARENT),
        )
        .unwrap();
    let _ = queue.submit([encoder.finish()]);
    let camera = glam::Mat4::from_cols_array_2d(&projection())
        * glam::Mat4::from_scale(glam::vec3(3.0, 3.0, 1.0));
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [camera.to_cols_array_2d()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 50, 25), [0, 255, 0, 255]);
    assert_eq!(at(&pixels, 25, 50), [0, 255, 0, 255]);
    assert_eq!(at(&pixels, 51, 51), [0; 4]);
}

#[test]
fn pruning_pipeline_targets_keeps_live_passes_and_recreates_evicted_formats() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut live = renderer.create_pass_state();
    let mut old = renderer.create_pass_state();
    let list = static_panel(GREEN);
    let old_target = TARGET.with_color_format(wgpu::TextureFormat::Bgra8UnormSrgb);
    renderer
        .prepare(&mut live, &queue, &list, TARGET, SURFACE)
        .unwrap();
    renderer
        .prepare(&mut old, &queue, &list, old_target, SURFACE)
        .unwrap();
    assert_eq!(renderer.prune_unused_pipelines(), 0);
    drop(old);
    assert_eq!(renderer.prune_unused_pipelines(), 1);
    assert_eq!(renderer.prune_unused_pipelines(), 0);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &live,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 8, 8), [0, 255, 0, 255]);
    assert_no_upload(
        renderer
            .prepare(&mut live, &queue, &list, TARGET, SURFACE)
            .unwrap(),
    );
    let mut replacement = renderer.create_pass_state();
    renderer
        .prepare(&mut replacement, &queue, &list, old_target, SURFACE)
        .unwrap();
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &replacement,
        [projection()],
        (old_target, None),
    );
    assert_eq!(at(&pixels, 8, 8), [0, 255, 0, 255]);
}

#[test]
fn clipped_ui_and_backdrop_layers_preserve_engine_scissor_and_blend_state() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let material = register_solid_material(
        &device,
        &mut renderer,
        "@test/scissor-owner",
        TARGET,
        false,
        true,
    );
    let mut state = renderer.create_pass_state();
    let full = Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32);
    let mut list = DrawList::new();
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        4.0, 4.0, 20.0, 20.0,
    ))));
    solid_material(&mut list, material, full, GREEN, 1.0);
    list.push(DrawCmd::PopClip);
    let glass = Rect::new(30.0, 16.0, 8.0, 8.0);
    list.push(DrawCmd::PushLayer {
        opacity: 0.5,
        blend_mode: fret_render::BlendMode::SrcOver,
        bounds: glass,
        color_matrix: None,
    });
    list.push(DrawCmd::BackdropBlur {
        bounds: glass,
        corners: Corners::default(),
        radius: 4.0,
        opacity: 1.0,
        saturation: 1.0,
    });
    list.push(DrawCmd::PopLayer);
    renderer
        .prepare(
            &mut state,
            &queue,
            &list,
            TARGET,
            UiSurface::ScreenOverlay {
                width: full.width,
                height: full.height,
                scale_factor: 1.0,
            },
        )
        .unwrap();
    assert_eq!((state.layer_count(), state.backdrop_count()), (1, 1));

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(
            r"
            @vertex fn vs_main(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4<f32> {
                let uv = vec2<f32>(f32((vertex << 1u) & 2u), f32(vertex & 2u));
                return vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);
            }
            @fragment fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
                if position.y < 24.0 { discard; }
                return vec4<f32>(1.0, 0.0, 0.0, 1.0);
            }
        "
            .into(),
        ),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor::default());
    let next = pipeline(
        &device,
        &layout,
        &shader,
        TARGET,
        wgpu::PrimitiveTopology::TriangleList,
        wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Constant,
                ..wgpu::BlendComponent::REPLACE
            },
            alpha: wgpu::BlendComponent::REPLACE,
        },
    );
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer
        .prepare_layers_with_viewport(
            &mut state,
            &mut encoder,
            [SIDE; 2],
            [0.0, 0.0, SIDE as f32, SIDE as f32, 0.0, 1.0],
            [16, 16, 32, 32],
            fret_wgpu::BackdropSource::Clear(wgpu::Color::TRANSPARENT),
        )
        .unwrap();
    let pixels = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        pass.set_scissor_rect(16, 16, 32, 32);
        pass.set_blend_constant(wgpu::Color {
            r: 0.25,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        });
        {
            let mut ui =
                fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]).with_scissor([16, 16, 32, 32]);
            renderer.render_screen(&state, &mut ui).unwrap();
        }
        pass.set_pipeline(&next);
        pass.draw(0..3, 0..1);
    });
    let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &pixels);
    assert_eq!(at(&pixels, 20, 20), [0, 255, 0, 255]);
    assert_eq!(at(&pixels, 8, 20), [0; 4]);
    assert_eq!(at(&pixels, 40, 32), [64, 0, 0, 255]);
    assert_eq!(at(&pixels, 64, 32), [0; 4]);
}

#[test]
fn nonzero_origin_backdrop_uses_a_separate_target() {
    use fret_wgpu::{BackdropSource, UiRenderPass};

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let size = [64, 64];
    let origin = wgpu::Origin3d { x: 32, y: 24, z: 0 };
    let viewport = [origin.x as f32, origin.y as f32, 64.0, 64.0, 0.0, 1.0];
    let scissor = [origin.x, origin.y, size[0], size[1]];
    let copy = wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST;
    let scene = texture(&device, SIDE, SIDE, FORMAT, copy);
    let red = [255, 0, 0, 255];
    let blue = [0, 0, 255, 255];
    let row = [[red; SIDE as usize / 2], [blue; SIDE as usize / 2]].concat();
    put(&queue, &scene, &row.repeat(SIDE as usize).concat());

    let mut list = DrawList::new();
    list.push(DrawCmd::BackdropBlur {
        bounds: Rect::new(20.0, 16.0, 24.0, 32.0),
        corners: Corners::default(),
        radius: 6.0,
        opacity: 1.0,
        saturation: 1.0,
    });
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let mut encoder = device.create_command_encoder(&Default::default());
    let source = BackdropSource::Copy(&scene);
    assert!(matches!(
        renderer.prepare_layers_with_viewport(
            &mut state,
            &mut encoder,
            [SIDE; 2],
            viewport,
            scissor,
            source
        ),
        Err(RenderError::UnsupportedBackdropViewport)
    ));
    renderer
        .prepare_layers(&mut state, &mut encoder, [SIDE; 2], source)
        .unwrap();
    let rejected =
        record_pixels_from_scene(&device, &mut encoder, TARGET, None, Some(&scene), |pass| {
            assert!(matches!(
                renderer.render_with_projection(
                    &state,
                    &mut UiRenderPass::new(pass, [SIDE; 2]),
                    ortho_projection(64.0, 64.0)
                ),
                Err(RenderError::UnsupportedBackdropProjection)
            ));
            assert!(matches!(
                renderer.render_screen(
                    &state,
                    &mut UiRenderPass::new(pass, [SIDE; 2]).with_scissor(scissor)
                ),
                Err(RenderError::BackdropScissorMismatch)
            ));
            pass.set_viewport(viewport[0], viewport[1], viewport[2], viewport[3], 0.0, 1.0);
            pass.set_scissor_rect(scissor[0], scissor[1], scissor[2], scissor[3]);
            let mut pass = UiRenderPass::new(pass, [SIDE; 2])
                .with_viewport(viewport)
                .with_scissor(scissor);
            assert!(matches!(
                renderer.render_screen(&state, &mut pass),
                Err(RenderError::UnsupportedBackdropViewport)
            ));
        });

    let surface = UiSurface::Offscreen {
        width: 64.0,
        height: 64.0,
        scale_factor: 1.0,
    };
    renderer
        .prepare(&mut state, &queue, &list, TARGET, surface)
        .unwrap();
    let pane = texture(
        &device,
        size[0],
        size[1],
        FORMAT,
        copy | wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    let scene_region = wgpu::TexelCopyTextureInfo {
        origin,
        ..scene.as_image_copy()
    };
    record_backdrop_pane(
        &mut renderer,
        &mut state,
        &mut encoder,
        scene_region,
        &pane,
        wgpu::LoadOp::Load,
    );
    let composited =
        record_pixels_from_scene(&device, &mut encoder, TARGET, None, Some(&scene), |_| {});
    let submission = queue.submit([encoder.finish()]);
    let rejected = read_pixels(&device, submission.clone(), &rejected);
    let composited = read_pixels(&device, submission, &composited);
    assert_eq!(at(&rejected, 63, 56), red);
    assert_eq!(at(&rejected, 64, 56), blue);
    let [r, g, b, a] = at(&composited, 64, 56);
    assert!((32..224).contains(&r) && (32..224).contains(&b));
    assert_eq!((g, a), (0, 255));
    assert_eq!(at(&composited, 40, 56), red);
    assert_eq!(at(&composited, 88, 56), blue);
    assert_eq!(at(&composited, 64, 23), blue);
}

fn record_backdrop_pane(
    renderer: &mut WgpuUiRenderer,
    state: &mut UiPassState,
    encoder: &mut wgpu::CommandEncoder,
    scene_region: wgpu::TexelCopyTextureInfo<'_>,
    pane: &wgpu::Texture,
    load: wgpu::LoadOp<wgpu::Color>,
) {
    use fret_wgpu::{BackdropSource, UiRenderPass};

    encoder.copy_texture_to_texture(scene_region, pane.as_image_copy(), pane.size());
    let size = [pane.width(), pane.height()];
    renderer
        .prepare_layers(state, encoder, size, BackdropSource::Copy(pane))
        .unwrap();
    let view = pane.create_view(&Default::default());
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
        ..Default::default()
    });
    renderer
        .render_screen(state, &mut UiRenderPass::new(&mut pass, size))
        .unwrap();
    drop(pass);
    encoder.copy_texture_to_texture(pane.as_image_copy(), scene_region, pane.size());
}

#[test]
fn backdrop_blur_clamps_at_the_sub_viewport_attachment_edge() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let [width, height] = [64, 64];
    let origin = wgpu::Origin3d { x: 32, y: 24, z: 0 };
    let copy = wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST;
    let scene = texture(&device, SIDE, SIDE, FORMAT, copy);
    let pane = texture(
        &device,
        width,
        height,
        FORMAT,
        copy | wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    let red = [255, 0, 0, 255];
    let blue = [0, 0, 255, 255];
    let mut scene_pixels = vec![red; (SIDE * SIDE) as usize];
    for y in origin.y..origin.y + height {
        let start = (y * SIDE + origin.x) as usize;
        scene_pixels[start..start + width as usize].fill(blue);
    }
    put(&queue, &scene, bytemuck::cast_slice(&scene_pixels));

    let mut list = DrawList::new();
    list.push(DrawCmd::BackdropBlur {
        bounds: Rect::new(0.0, 0.0, 24.0, 24.0),
        corners: Corners::default(),
        radius: 6.0,
        opacity: 1.0,
        saturation: 1.0,
    });
    let surface = UiSurface::Offscreen {
        width: width as f32,
        height: height as f32,
        scale_factor: 1.0,
    };
    renderer
        .prepare(&mut state, &queue, &list, TARGET, surface)
        .unwrap();
    assert_eq!(state.backdrop_count(), 1);
    let mut encoder = device.create_command_encoder(&Default::default());
    let scene_region = wgpu::TexelCopyTextureInfo {
        origin,
        ..scene.as_image_copy()
    };
    // Clear after capture so a transparent out-of-bounds sample cannot blend into the scene.
    record_backdrop_pane(
        &mut renderer,
        &mut state,
        &mut encoder,
        scene_region,
        &pane,
        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
    );
    let pixels =
        record_pixels_from_scene(&device, &mut encoder, TARGET, None, Some(&scene), |_| {});
    let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &pixels);
    for (x, y) in [(0, 0), (0, 12), (12, 0), (12, 12)] {
        assert_eq!(
            at(&pixels, origin.x + x, origin.y + y),
            blue,
            "glass pixel ({x}, {y})"
        );
    }
    assert_eq!(at(&pixels, origin.x - 1, origin.y + 12), red);
    assert_eq!(at(&pixels, origin.x + 12, origin.y - 1), red);
    assert_eq!(at(&pixels, origin.x + 30, origin.y + 12), [0; 4]);
}

#[test]
fn world_raster_scale_changes_atlas_sampling_without_resizing_the_panel() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let font = font_test_data::AHEM;
    let mut previous = None;
    for raster_scale in [1, 2] {
        let mut list = DrawList::new();
        list.push_glyph_run(
            &[positioned_glyph(font, 'A', 16 * raster_scale, 12.0, 40.0)],
            Color::WHITE,
        );
        let surface = UiSurface::WorldSpace3D {
            width: SIDE as f32,
            height: SIDE as f32,
            pixels_per_unit: SIDE as f32 / 2.0,
            raster_scale: f32::from(raster_scale),
            model_matrix: IDENTITY,
        };
        let stats = renderer
            .prepare_with_resolver(
                &mut state,
                &queue,
                &list,
                TARGET,
                surface,
                &font_resolver(|_| Some(regular_font(font))),
            )
            .unwrap();
        assert_eq!(stats.glyph_instances, 1);
        if let Some(first) = previous {
            assert!(stats.atlas_upload_bytes > first * 3);
        }
        previous = Some(stats.atlas_upload_bytes);
        let pixels = render_pixels(
            &device,
            &queue,
            &renderer,
            &state,
            [IDENTITY],
            (TARGET, None),
        );
        assert_eq!(at(&pixels, 18, 34), [255; 4]);
        assert_eq!(at(&pixels, 32, 34), [0; 4]);
    }
}

#[test]
fn prepare_reuses_pixels_on_view_replacement_and_uploads_after_list_changes() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
    let green = texture(&device, 1, 1, FORMAT, usage);
    let blue = texture(&device, 1, 1, FORMAT, usage);
    put(&queue, &green, &[0, 255, 0, 255]);
    put(&queue, &blue, &[0, 0, 255, 255]);
    let id = TextureId(1);
    renderer
        .register_external_texture(id, texture_desc(&green))
        .unwrap();

    let font = font_test_data::AHEM;
    let namespace = next_font_namespace();
    let bounds = Rect::new(4.0, 4.0, 16.0, 16.0);
    let draw = |color| {
        let mut list = DrawList::new();
        list.set_font_scope(fret_render::FontScope::new(namespace, 0));
        list.push(quad(bounds, color));
        list.push(external(1, Rect::new(24.0, 4.0, 16.0, 16.0), Color::WHITE));
        list.push_glyph_run(&[positioned_glyph(font, 'A', 16, 44.0, 20.0)], Color::WHITE);
        list
    };
    let list = draw(RED);
    let mut unrelated = draw(BLUE);
    assert_eq!(list.revision(), unrelated.revision());
    let pixels = |renderer: &WgpuUiRenderer, state: &UiPassState| {
        render_pixels(
            &device,
            &queue,
            renderer,
            state,
            [projection()],
            (TARGET, None),
        )
    };
    let first = renderer
        .prepare_with_resolver(
            &mut state,
            &queue,
            &list,
            TARGET,
            SURFACE,
            &font_resolver(|_| Some(regular_font(font))),
        )
        .unwrap();
    assert!(first.instance_upload_bytes > 0);
    assert!(first.atlas_upload_bytes > 0);
    assert_eq!(first.atlas_rasterizations, 1);
    let initial = pixels(&renderer, &state);
    assert_eq!(at(&initial, 8, 8), [255, 0, 0, 255]);
    assert_eq!(at(&initial, 28, 8), [0, 255, 0, 255]);

    let depthless = TARGET.with_depth_compare(wgpu::CompareFunction::GreaterEqual);
    let hit = renderer
        .prepare(&mut state, &queue, &list, depthless, SURFACE)
        .unwrap();
    assert_eq!(
        hit,
        first.with(|stats| {
            stats.instance_upload_bytes = 0;
            stats.atlas_rasterizations = 0;
            stats.atlas_upload_bytes = 0;
        })
    );
    assert_eq!(state.last_stats(), hit);
    assert_eq!(pixels(&renderer, &state), initial);

    let stats = renderer
        .prepare(&mut state, &queue, &unrelated, TARGET, SURFACE)
        .unwrap();
    assert_eq!(stats.instance_upload_bytes, first.instance_upload_bytes);
    assert_eq!(at(&pixels(&renderer, &state), 8, 8), [0, 0, 255, 255]);

    unrelated.commands_mut()[0] = quad(bounds, GREEN);
    let stats = renderer
        .prepare(&mut state, &queue, &unrelated, TARGET, SURFACE)
        .unwrap();
    assert_eq!(stats.instance_upload_bytes, first.instance_upload_bytes);
    assert_eq!(at(&pixels(&renderer, &state), 8, 8), [0, 255, 0, 255]);

    assert!(
        renderer
            .update_external_texture(id, texture_desc(&blue))
            .unwrap()
    );
    let stats = renderer
        .prepare(&mut state, &queue, &unrelated, TARGET, SURFACE)
        .unwrap();
    assert_no_upload(stats);
    assert_eq!(at(&pixels(&renderer, &state), 28, 8), [0, 0, 255, 255]);

    assert!(renderer.unregister_external_texture(id));
    for _ in 0..2 {
        assert!(matches!(
            renderer.prepare(&mut state, &queue, &unrelated, TARGET, SURFACE),
            Err(RenderError::MissingTexture(missing)) if missing == id
        ));
        assert_eq!(state.last_stats(), FrameStats::default());
    }
}

#[test]
fn static_panel_ignores_other_surfaces_texture_updates_and_removal() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut panel = renderer.create_pass_state();
    let mut viewport = renderer.create_pass_state();
    let list = static_panel(RED);
    let id = TextureId(17);
    let usage = wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING;
    let green = texture(&device, 1, 1, FORMAT, usage);
    let blue = texture(&device, 1, 1, FORMAT, usage);
    put(&queue, &green, &[0, 255, 0, 255]);
    put(&queue, &blue, &[0, 0, 255, 255]);
    renderer
        .register_external_texture(id, texture_desc(&green))
        .unwrap();
    let mut view = DrawList::new();
    view.push(external(
        id.0,
        Rect::new(4.0, 4.0, 16.0, 16.0),
        Color::WHITE,
    ));
    let first = renderer
        .prepare(&mut panel, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!(first.quad_instances, 1_000);
    assert!(first.instance_upload_bytes > 0);
    assert!(
        renderer
            .prepare(&mut viewport, &queue, &view, TARGET, SURFACE)
            .unwrap()
            .instance_upload_bytes
            > 0
    );
    let pixels = |renderer: &WgpuUiRenderer, state: &UiPassState| {
        render_pixels(
            &device,
            &queue,
            renderer,
            state,
            [projection()],
            (TARGET, None),
        )
    };
    assert_eq!(at(&pixels(&renderer, &viewport), 8, 8), [0, 255, 0, 255]);
    let initial = pixels(&renderer, &panel);
    assert_eq!(at(&initial, 8, 8), [255, 0, 0, 255]);

    assert!(
        renderer
            .update_external_texture(id, texture_desc(&blue))
            .unwrap()
    );
    assert_no_upload(
        renderer
            .prepare(&mut panel, &queue, &list, TARGET, SURFACE)
            .unwrap(),
    );
    assert_no_upload(
        renderer
            .prepare(&mut viewport, &queue, &view, TARGET, SURFACE)
            .unwrap(),
    );
    assert_eq!(at(&pixels(&renderer, &viewport), 8, 8), [0, 0, 255, 255]);
    assert!(
        renderer
            .update_external_texture(
                id,
                texture_desc(&blue).with(|desc| desc.alpha = AlphaMode::Premultiplied)
            )
            .unwrap()
    );
    assert_no_upload(
        renderer
            .prepare(&mut panel, &queue, &list, TARGET, SURFACE)
            .unwrap(),
    );
    assert!(
        renderer
            .prepare(&mut viewport, &queue, &view, TARGET, SURFACE)
            .unwrap()
            .instance_upload_bytes
            > 0
    );
    assert!(renderer.unregister_external_texture(id));
    assert_no_upload(
        renderer
            .prepare(&mut panel, &queue, &list, TARGET, SURFACE)
            .unwrap(),
    );
    assert!(
        matches!(renderer.prepare(&mut viewport, &queue, &view, TARGET, SURFACE), Err(RenderError::MissingTexture(missing)) if missing == id)
    );
    assert_eq!(pixels(&renderer, &panel), initial);
}

#[test]
fn world_panel_reuses_geometry_when_its_model_matrix_moves() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut panel = renderer.create_pass_state();
    let list = static_panel(GREEN);
    let surface = |matrix: glam::Mat4| UiSurface::WorldSpace3D {
        width: SIDE as f32,
        height: SIDE as f32,
        pixels_per_unit: SIDE as f32 / 2.0,
        raster_scale: 1.0,
        model_matrix: matrix.to_cols_array_2d(),
    };
    let first = renderer
        .prepare(
            &mut panel,
            &queue,
            &list,
            WORLD_TARGET,
            surface(glam::Mat4::IDENTITY),
        )
        .unwrap();
    assert_eq!(first.quad_instances, 1_000);
    assert!(first.instance_upload_bytes > 0);
    let pixels = |renderer: &WgpuUiRenderer, state: &UiPassState| {
        render_pixels(
            &device,
            &queue,
            renderer,
            state,
            [IDENTITY],
            (WORLD_TARGET, None),
        )
    };
    let initial = pixels(&renderer, &panel);
    assert_eq!(at(&initial, 8, 8), [0, 255, 0, 255]);
    assert_eq!(at(&initial, 101, 101), [0; 4]);
    let transform = glam::Mat4::from_translation(glam::vec3(0.1, -0.1, 0.0))
        * glam::Mat4::from_rotation_z(std::f32::consts::PI);
    assert_no_upload(
        renderer
            .prepare(&mut panel, &queue, &list, WORLD_TARGET, surface(transform))
            .unwrap(),
    );
    let moved = pixels(&renderer, &panel);
    assert_eq!(at(&moved, 8, 8), [0; 4]);
    assert_eq!(at(&moved, 101, 101), [0, 255, 0, 255]);
}

#[test]
fn uniform_only_settings_reuse_geometry_and_change_rendered_pixels() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    renderer.set_gamma(GammaParams::default());
    let mut state = renderer.create_pass_state();
    let target = PassTargetKey::new(wgpu::TextureFormat::Rgba16Float);
    let mut list = static_panel(Color::from_linear(0.25, 0.25, 0.25, 1.0));
    let font = ttf_noto_sans::REGULAR;
    list.push_glyph_run(&[positioned_glyph(font, 'S', 22, 90.0, 42.0)], Color::WHITE);
    let prepare = |renderer: &mut WgpuUiRenderer, state: &mut UiPassState, surface| {
        renderer
            .prepare_with_resolver(
                state,
                &queue,
                &list,
                target,
                surface,
                &font_resolver(|_| Some(regular_font(font))),
            )
            .unwrap()
    };
    let capture = |renderer: &WgpuUiRenderer, state: &UiPassState| -> Vec<[u16; 4]> {
        let mut encoder = device.create_command_encoder(&Default::default());
        let recorded = record_pixels(&device, &mut encoder, target, None, |pass| {
            renderer
                .render_with_projection(
                    state,
                    &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]),
                    projection(),
                )
                .unwrap();
        });
        read_pixels(&device, queue.submit([encoder.finish()]), &recorded)
    };
    let first = prepare(&mut renderer, &mut state, SURFACE);
    assert_eq!((first.quad_instances, first.glyph_instances), (1_000, 1));
    assert!(first.instance_upload_bytes > 0 && first.atlas_upload_bytes > 0);
    let original = capture(&renderer, &state);
    let gamma = GammaParams::from_gamma_and_contrast(1.8, 0.1);
    renderer.set_gamma(gamma);
    let calibrated = capture(&renderer, &state);
    assert!(
        calibrated
            .iter()
            .zip(&original)
            .any(|(after, before)| after[3] > before[3])
    );
    assert_no_upload(prepare(&mut renderer, &mut state, SURFACE));
    renderer.set_gamma(GammaParams::default());
    assert_eq!(capture(&renderer, &state), original);
    renderer.set_gamma(gamma);
    assert_eq!(capture(&renderer, &state), calibrated);
    state.set_hdr_white_scale(2.0);
    assert_no_upload(prepare(&mut renderer, &mut state, SURFACE));
    let brighter = capture(&renderer, &state);
    assert_eq!(brighter[0], [0x3800, 0x3800, 0x3800, 0x3c00]);
    assert_eq!(original[0], [0x3400, 0x3400, 0x3400, 0x3c00]);
    state.set_target_encoding(ColorTransfer::Srgb);
    assert_no_upload(prepare(&mut renderer, &mut state, SURFACE));
    assert!(capture(&renderer, &state)[0][0] > brighter[0][0]);
    let resized = UiSurface::Offscreen {
        width: 96.0,
        height: 96.0,
        scale_factor: 1.0,
    };
    assert_eq!(
        prepare(&mut renderer, &mut state, resized).instance_upload_bytes,
        first.instance_upload_bytes
    );
    assert_no_upload(prepare(&mut renderer, &mut state, resized));
}

#[test]
fn only_submitted_staging_uploads_can_be_drawn_or_reused() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut belt = wgpu::util::StagingBelt::new(device.clone(), 1024);
    let bounds = Rect::new(4.0, 4.0, 16.0, 16.0);
    for unresolved_font in [false, true] {
        let mut state = renderer.create_pass_state();
        let mut list = DrawList::new();
        list.push(quad(bounds, GREEN));
        let initial = renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap();
        assert!(initial.instance_upload_bytes > 0);
        queue.submit([]);

        list.clear();
        list.push(quad(bounds, RED));
        if unresolved_font {
            list.push_glyph_run(
                &[positioned_glyph(font_test_data::AHEM, 'A', 16, 256.0, 24.0)],
                Color::WHITE,
            );
        }
        for submit in [false, true] {
            {
                let mut encoder = device.create_command_encoder(&Default::default());
                let frame = renderer
                    .prepare_with_staging(
                        &mut state,
                        &list,
                        TARGET,
                        SURFACE,
                        &font_resolver(|_| None),
                        InstanceUpload {
                            queue: &queue,
                            encoder: &mut encoder,
                            belt: &mut belt,
                        },
                    )
                    .unwrap();
                assert_eq!(
                    frame.stats().instance_upload_bytes,
                    initial.instance_upload_bytes
                );
                belt.finish();
                if submit {
                    frame.submitted(&queue.submit([encoder.finish()]));
                    belt.recall();
                }
            }

            let mut encoder = device.create_command_encoder(&Default::default());
            let readback = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
                let mut ui_pass = fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]);
                if submit {
                    renderer
                        .render_with_projection(&state, &mut ui_pass, projection())
                        .unwrap();
                } else {
                    assert!(matches!(
                        renderer.render_screen(&state, &mut ui_pass),
                        Err(RenderError::StagingUploadNotSubmitted)
                    ));
                    assert!(matches!(
                        renderer.render_with_projection(&state, &mut ui_pass, projection()),
                        Err(RenderError::StagingUploadNotSubmitted)
                    ));
                }
            });
            let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
            let expected = if submit { [255, 0, 0, 255] } else { [0; 4] };
            assert_eq!(at(&pixels, 8, 8), expected);
        }
        let retry = renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap();
        assert_eq!(retry.instance_upload_bytes > 0, unresolved_font);
        if !unresolved_font {
            {
                let mut unused_encoder = device.create_command_encoder(&Default::default());
                let warm = renderer
                    .prepare_with_staging(
                        &mut state,
                        &list,
                        TARGET,
                        SURFACE,
                        &font_resolver(|_| None),
                        InstanceUpload {
                            queue: &queue,
                            encoder: &mut unused_encoder,
                            belt: &mut belt,
                        },
                    )
                    .unwrap();
                assert_no_upload(warm.stats());
            }
            let pixels = render_pixels(
                &device,
                &queue,
                &renderer,
                &state,
                [projection()],
                (TARGET, None),
            );
            assert_eq!(at(&pixels, 8, 8), [255, 0, 0, 255]);
        }
    }
}

#[test]
fn screen_render_uses_prepared_logical_extent_and_rejects_world_space() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let (width, height) = SURFACE.logical_size();
    list.push(quad(
        Rect::new(width * 0.25, height * 0.25, width * 0.25, height * 0.25),
        RED,
    ));
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let mut encoder = device.create_command_encoder(&Default::default());
    let readback = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        renderer
            .render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
            .unwrap()
    });
    let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);
    assert_eq!(
        at(&pixels, (width * 0.375) as u32, (height * 0.375) as u32),
        [255, 0, 0, 255]
    );
    assert_eq!(at(&pixels, 0, 0), [0; 4]);

    let world = UiSurface::WorldSpace3D {
        width,
        height,
        pixels_per_unit: 1.0,
        raster_scale: 1.0,
        model_matrix: IDENTITY,
    };
    renderer
        .prepare(&mut state, &queue, &list, TARGET, world)
        .unwrap();
    let mut encoder = device.create_command_encoder(&Default::default());
    let _ = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        assert!(matches!(
            renderer.render_screen(&state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2])),
            Err(RenderError::ProjectionRequired)
        ));
    });
}

#[test]
fn shared_atlas_and_independent_state_render_srgb_msaa_and_hdr_in_one_submission() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut screen = renderer.create_pass_state();
    let mut msaa = renderer.create_pass_state();
    let mut hdr = renderer.create_pass_state();
    let screen_target = TARGET.with_color_format(wgpu::TextureFormat::Bgra8UnormSrgb);
    let msaa_target = PassTargetKey::new(FORMAT)
        .with_depth_format(wgpu::TextureFormat::Depth24Plus)
        .with_sample_count(4, &renderer)
        .unwrap();
    let hdr_target = TARGET.with_color_format(wgpu::TextureFormat::Rgba16Float);
    hdr.set_hdr_white_scale(2.0);
    let glyph = positioned_glyph(font_test_data::AHEM, 'A', 16, 8.0, 80.0);
    let mut list = DrawList::new();
    list.push(quad(
        Rect::new(8.0, 8.0, 24.0, 24.0),
        Color::from_linear(0.25, 0.0, 0.0, 1.0),
    ));
    list.push_glyph_run(&[glyph], BLUE);
    let first = renderer
        .prepare_with_resolver(
            &mut screen,
            &queue,
            &list,
            screen_target,
            SURFACE,
            &font_resolver(|_| Some(regular_font(font_test_data::AHEM))),
        )
        .unwrap();
    list.clear();
    list.push(quad(Rect::new(48.0, 8.0, 24.0, 24.0), GREEN));
    list.push_glyph_run_at(&[glyph], RED, (48.0, 0.0));
    let second = renderer
        .prepare(&mut msaa, &queue, &list, msaa_target, SURFACE)
        .unwrap();
    list.clear();
    list.push(quad(
        Rect::new(88.0, 8.0, 24.0, 24.0),
        Color::from_linear(0.75, 0.25, 0.5, 0.5),
    ));
    let third = renderer
        .prepare(&mut hdr, &queue, &list, hdr_target, SURFACE)
        .unwrap();
    assert_eq!(renderer.glyph_atlas_page_count(), 1);
    assert_eq!(
        (first.draw_calls, second.draw_calls, third.draw_calls),
        (2, 2, 1)
    );
    assert_eq!(first.instance_upload_bytes, 64 + 32 + 48);
    assert_eq!(second.instance_upload_bytes, first.instance_upload_bytes);
    assert!(first.atlas_upload_bytes > 0);
    assert_eq!(second.atlas_upload_bytes, 0);
    assert_eq!(screen.last_stats(), first);

    let mut encoder = device.create_command_encoder(&Default::default());
    let a = record_pixels(&device, &mut encoder, screen_target, None, |pass| {
        renderer
            .render_with_projection(
                &screen,
                &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]),
                projection(),
            )
            .unwrap()
    });
    let b = record_pixels(&device, &mut encoder, msaa_target, Some(1.0), |pass| {
        renderer
            .render_with_projection(
                &msaa,
                &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]),
                projection(),
            )
            .unwrap()
    });
    let c = record_pixels(&device, &mut encoder, hdr_target, None, |pass| {
        renderer
            .render_with_projection(
                &hdr,
                &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]),
                projection(),
            )
            .unwrap()
    });
    let submission = queue.submit([encoder.finish()]);
    let a = read_pixels(&device, submission.clone(), &a);
    let b = read_pixels(&device, submission.clone(), &b);
    let c: Vec<[u16; 4]> = read_pixels(&device, submission, &c);
    let [blue, green, red, alpha] = at(&a, 20, 20);
    assert_eq!((blue, green, alpha), (0, 0, 255));
    assert!(red.abs_diff(137) <= 1, "sRGB output: {red}");
    assert_eq!(at(&a, 60, 20), [0; 4]);
    assert_eq!(at(&a, 15, 74), [255, 0, 0, 255]);
    assert_eq!(at(&b, 20, 20), [0; 4]);
    assert_eq!(at(&b, 60, 20), [0, 255, 0, 255]);
    assert_eq!(at(&b, 63, 74), [255, 0, 0, 255]);
    assert_eq!(
        c[(100 + 20 * SIDE) as usize],
        [0x3a00, 0x3400, 0x3800, 0x3800]
    );
}

#[test]
fn glide_uses_both_resident_coverage_glyphs_with_one_cold_raster_available() {
    use fret_core::behaviors::{Curve, MotionProperty, TransitionSpec};
    use fret_render::SnapMode;
    use std::num::NonZeroU32;

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 128.0, 128.0))
        .unwrap();
    let text_node = spawn_bounded_child(
        &mut tree,
        root,
        NodeKind::Text("AB".into()),
        Rect::new(12.0, 12.0, 48.0, 32.0),
        NodeStyle::default().with(|style| style.text_color = Color::WHITE),
    );
    tree.node_mut(text_node)
        .unwrap()
        .set_text_style(Some(
            TextStyle::default().with(|style| style.font_size = Length::Px(14.0)),
        ))
        .unwrap();
    assert!(tree.set_screen_pixel_grid(root, 1.0, [0.0; 2]));
    let mut text = TextLayoutCache::new();
    assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut list);
    let baseline = renderer
        .prepare_with_resolver(&mut state, &queue, &list, TARGET, SURFACE, &text)
        .unwrap();
    assert_eq!(
        (baseline.glyph_instances, baseline.atlas_rasterizations),
        (2, 2)
    );
    renderer.set_max_new_glyphs_per_frame(NonZeroU32::MIN);
    tree.set_transitions(
        root,
        &[(
            MotionProperty::TranslateX,
            TransitionSpec {
                duration: 1.0,
                curve: Curve::Linear,
            },
        )],
    );
    assert!(
        tree.node_mut(root)
            .unwrap()
            .apply_property("translate-x", &3.0_f64.into())
    );
    assert!(tree.tick_animations(0.5));
    extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut list);
    assert!(list.commands().iter().any(|cmd| matches!(*cmd, DrawCmd::PushTransform(id) if list.transform_snap(id) == Some(SnapMode::Preserve))));
    let stats = renderer
        .prepare_with_resolver(&mut state, &queue, &list, TARGET, SURFACE, &text)
        .unwrap();
    assert_eq!(
        (
            stats.glyph_instances,
            stats.atlas_rasterizations,
            stats.deferred_glyph_rasters
        ),
        (2, 0, 0)
    );
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert!((14..23).any(|x| (12..42).any(|y| at(&pixels, x, y)[3] > 128)));
    assert!((24..35).any(|x| (12..42).any(|y| at(&pixels, x, y)[3] > 128)));
}

#[test]
fn shared_atlas_isolates_font_namespaces_and_revisions() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut a = renderer.create_pass_state();
    let mut b = renderer.create_pass_state();
    let mut text_a = TextLayoutCache::new();
    let mut text_b = TextLayoutCache::new();
    let mut list_a = DrawList::new();
    let mut list_b = DrawList::new();
    let noto = Blob::new(Arc::new(ttf_noto_sans::REGULAR));
    let register = |text: &mut TextLayoutCache, font| {
        let fonts = text.font_collection_mut();
        fonts.clear();
        let families = fonts.register_fonts(font, None);
        assert!(!families.is_empty());
        fonts.set_generic_families(
            GenericFamily::SansSerif,
            families.into_iter().map(|(id, _)| id),
        );
    };
    register(&mut text_a, Blob::new(Arc::new(font_test_data::AHEM)));
    register(&mut text_b, noto.clone());
    let style = TextStyle::default().with(|style| {
        style.font_size = Length::Px(40.0);
    });
    let label = || {
        let mut tree = UiTree::new();
        let node = tree.spawn(
            NodeKind::Text("!".into()),
            NodeStyle::default().with(|style| {
                style.text_color = Color::WHITE;
            }),
        );
        tree.node_mut(node)
            .and_then(|mut node| node.set_text_style(Some(style.clone())))
            .unwrap();
        (tree, node)
    };
    let (mut tree_a, label_a) = label();
    let (mut tree_b, label_b) = label();
    let extract = |tree: &mut UiTree, node, text: &mut TextLayoutCache, list: &mut DrawList| {
        let bounds = Rect::new(8.0, 16.0, 96.0, 96.0);
        tree.node_mut(node)
            .and_then(|mut node| node.set_bounds(bounds))
            .unwrap();
        extract_draw_list(tree, node, text, &mut PaintCache::new(), 1.0, list);
        // Align the pen so the two fonts also collide in the same subpixel bin.
        let glyph = list.glyphs()[0];
        tree.node_mut(node)
            .and_then(|mut node| {
                node.set_bounds(bounds.translated([8.0 - glyph.x, 64.0 - glyph.y]))
            })
            .unwrap();
        extract_draw_list(tree, node, text, &mut PaintCache::new(), 1.0, list);
    };
    extract(&mut tree_a, label_a, &mut text_a, &mut list_a);
    extract(&mut tree_b, label_b, &mut text_b, &mut list_b);
    assert_eq!(list_a.glyphs(), list_b.glyphs());
    assert_eq!(list_a.glyphs().len(), 1);
    let local_key = list_a.glyphs()[0].key;
    assert_eq!(local_key.font_id, 0);

    let prepare = |renderer: &mut WgpuUiRenderer,
                   state: &mut UiPassState,
                   list: &DrawList,
                   text: &TextLayoutCache| {
        renderer
            .prepare_with_resolver(state, &queue, list, TARGET, SURFACE, text)
            .unwrap()
    };
    let render = |renderer: &WgpuUiRenderer, state: &UiPassState| {
        render_pixels(
            &device,
            &queue,
            renderer,
            state,
            [projection()],
            (TARGET, None),
        )
    };
    let first = prepare(&mut renderer, &mut a, &list_a, &text_a);
    let second = prepare(&mut renderer, &mut b, &list_b, &text_b);
    let ahem_pixels = render(&renderer, &a);
    let noto_pixels = render(&renderer, &b);
    assert_eq!((first.glyph_instances, second.glyph_instances), (1, 1));
    assert_eq!(at(&ahem_pixels, 20, 40), [255; 4]);
    assert_eq!(at(&noto_pixels, 20, 40), [0; 4]);
    assert!(noto_pixels.iter().any(|pixel| pixel[3] > 200));
    assert!(second.atlas_upload_bytes > 0);

    let revision = text_a.font_db_rev();
    register(&mut text_a, noto.clone());
    assert!(text_a.font_db_rev() > revision);
    extract(&mut tree_a, label_a, &mut text_a, &mut list_a);
    let replacement = list_a.glyphs()[0];
    assert_eq!(replacement.key.glyph_id, local_key.glyph_id);
    assert!(prepare(&mut renderer, &mut a, &list_a, &text_a).atlas_upload_bytes > 0);
    assert_eq!(render(&renderer, &a), noto_pixels);

    // Re-registering the same blob keeps its local ID and requires a new atlas entry.
    register(&mut text_a, noto);
    extract(&mut tree_a, label_a, &mut text_a, &mut list_a);
    assert_eq!(list_a.glyphs(), [replacement]);
    assert!(prepare(&mut renderer, &mut a, &list_a, &text_a).atlas_upload_bytes > 0);
    assert_eq!(render(&renderer, &a), noto_pixels);
    let unchanged = renderer
        .prepare(&mut b, &queue, &list_b, TARGET, SURFACE)
        .unwrap();
    assert_eq!(
        (
            unchanged.instance_upload_bytes,
            unchanged.atlas_upload_bytes
        ),
        (0, 0)
    );
    assert_eq!(render(&renderer, &b), noto_pixels);
}

#[test]
fn manual_font_scope_revision_rebuilds_the_same_local_font_and_glyph() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let ahem = font_test_data::AHEM;
    let noto = ttf_noto_sans::REGULAR;
    let glyph = positioned_glyph(ahem, '!', 40, 8.0, 64.0);
    assert_eq!(glyph, positioned_glyph(noto, '!', 40, 8.0, 64.0));
    assert_eq!(glyph.key.font_id, 0);
    let namespace = next_font_namespace();
    let mut list = DrawList::new();
    list.set_font_scope(fret_render::FontScope::new(namespace, 1));
    assert_ne!(namespace, TextLayoutCache::new().font_namespace());
    list.push_glyph_run(&[glyph], Color::WHITE);
    let capture =
        |renderer: &mut WgpuUiRenderer, state: &mut UiPassState, list: &DrawList, font: &[u8]| {
            let stats = renderer
                .prepare_with_resolver(
                    state,
                    &queue,
                    list,
                    TARGET,
                    SURFACE,
                    &font_resolver(|_| Some(regular_font(font))),
                )
                .unwrap();
            assert_eq!(stats.glyph_instances, 1);
            assert!(stats.atlas_upload_bytes > 0);
            render_pixels(
                &device,
                &queue,
                renderer,
                state,
                [projection()],
                (TARGET, None),
            )
        };
    let before = capture(&mut renderer, &mut state, &list, ahem);
    let fingerprint = list.fingerprint();
    list.set_font_scope(fret_render::FontScope::new(namespace, 2));
    assert_eq!(list.fingerprint(), fingerprint);
    let after = capture(&mut renderer, &mut state, &list, noto);
    assert_eq!(at(&before, 20, 40), [255; 4]);
    assert_eq!(at(&after, 20, 40), [0; 4]);
    assert!(after.iter().any(|pixel| pixel[3] > 200));
    assert_no_upload(
        renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap(),
    );
}

#[test]
fn atlas_grows_past_the_old_page_cap_and_keeps_prepared_and_recorded_tiles() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut a = renderer.create_pass_state();
    let mut b = renderer.create_pass_state();
    let mut probe = renderer.create_pass_state();
    let font = font_test_data::AHEM;
    let glyph = positioned_glyph(font, 'A', 512, 8.0, 240.0);
    let namespace = next_font_namespace();
    let run = |font_id, color| {
        let mut list = DrawList::new();
        list.set_font_scope(fret_render::FontScope::new(namespace, 0));
        let key = GlyphKey {
            font_id,
            ..glyph.key
        };
        list.push_glyph_run(&[PositionedGlyph { key, ..glyph }], color);
        list
    };
    let initial = run(0, Color::WHITE);
    let final_run = run(40, RED);
    let resolve = font_resolver(|_| Some(regular_font(font)));
    let prepare = |renderer: &mut WgpuUiRenderer, state: &mut UiPassState, list: &DrawList| {
        renderer
            .prepare_with_resolver(state, &queue, list, TARGET, SURFACE, &resolve)
            .unwrap()
    };
    let mut panel = renderer.create_pass_state();
    let panel_list = static_panel(GREEN);
    assert!(
        renderer
            .prepare(&mut panel, &queue, &panel_list, TARGET, SURFACE)
            .unwrap()
            .instance_upload_bytes
            > 0
    );
    prepare(&mut renderer, &mut a, &initial);
    let pressure: Vec<_> = (1..40)
        .map(|font_id| {
            let mut state = renderer.create_pass_state();
            assert_eq!(
                prepare(&mut renderer, &mut state, &run(font_id, RED)).glyph_instances,
                1
            );
            state
        })
        .collect();
    assert!(renderer.glyph_atlas_page_count() > 8);
    assert_eq!(
        prepare(&mut renderer, &mut b, &final_run).glyph_instances,
        1
    );
    assert_no_upload(
        renderer
            .prepare(&mut a, &queue, &initial, TARGET, SURFACE)
            .unwrap(),
    );

    drop(pressure);
    assert!(renderer.reclaim_unused_glyph_pages() >= 8);
    assert_eq!(renderer.glyph_atlas_page_count(), 2);
    assert_no_upload(
        renderer
            .prepare(&mut b, &queue, &final_run, TARGET, SURFACE)
            .unwrap(),
    );

    let mut encoder = device.create_command_encoder(&Default::default());
    let pixels = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        renderer
            .render_with_projection(
                &a,
                &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]),
                projection(),
            )
            .unwrap();
    });
    drop(a);
    assert_eq!(
        renderer.reclaim_unused_glyph_pages(),
        0,
        "recording still pins the tile"
    );
    let submission = queue.submit([encoder.finish()]);
    let pixels = read_pixels(&device, submission, &pixels);
    assert_eq!(at(&pixels, 32, 32), [255; 4]);
    assert_eq!(at(&pixels, 4, 32), [0; 4]);
    assert_no_upload(
        renderer
            .prepare(&mut panel, &queue, &panel_list, TARGET, SURFACE)
            .unwrap(),
    );
    assert_eq!(renderer.glyph_atlas_page_count(), 1);
    assert!(matches!(
        renderer.prepare(&mut probe, &queue, &initial, TARGET, SURFACE),
        Err(RenderError::MissingFont(0))
    ));
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &b,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 32, 32), [255, 0, 0, 255]);
}

#[test]
fn glyph_atlas_quantizes_only_x_and_reuses_masks_across_physical_baseline_rows() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let font = font_test_data::AHEM;
    let base = positioned_glyph(font, 'A', 16, 12.0, 24.0);
    let mut list = DrawList::new();
    for bin in 0..4 {
        let mut first: Option<Vec<[u8; 4]>> = None;
        for dy in [0.0, 0.25, 0.49, 0.75, 1.0] {
            list.clear();
            list.push_glyph_run(
                &[PositionedGlyph {
                    x: base.x + bin as f32 * 0.25,
                    y: base.y + dy,
                    ..base
                }],
                Color::WHITE,
            );
            let stats = renderer
                .prepare_with_resolver(
                    &mut state,
                    &queue,
                    &list,
                    TARGET,
                    SURFACE,
                    &font_resolver(|_| Some(regular_font(font))),
                )
                .unwrap();
            let pixels = render_pixels(
                &device,
                &queue,
                &renderer,
                &state,
                [projection()],
                (TARGET, None),
            );
            if let Some(first) = &first {
                assert_eq!(stats.atlas_upload_bytes, 0);
                if dy < 0.5 {
                    assert_eq!(&pixels, first);
                } else {
                    for y in 1..100 {
                        assert_eq!(at(&pixels, 16, y), at(first, 16, y - 1));
                    }
                }
            } else {
                assert!(stats.atlas_upload_bytes > 0);
                first = Some(pixels);
            }
        }
    }
}

#[test]
fn right_angle_nested_clips_intersect_without_splitting_quads() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let parent = Rect::new(42.0, 26.0, 38.0, 34.0);
    let rotate = [
        [0.0, 1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [80.0, 10.0, 0.0, 1.0],
    ];
    list.push(DrawCmd::PushClip(ClipShape::rect(parent)));
    list.push_transform(rotate);
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        12.0, 20.0, 16.0, 24.0,
    ))));
    list.push(quad(Rect::new(0.0, 0.0, 70.0, 60.0), RED));
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        35.0, 10.0, 8.0, 12.0,
    ))));
    list.push(quad(Rect::new(0.0, 0.0, 70.0, 60.0), GREEN));
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::PopTransform);
    list.push(DrawCmd::PopClip);
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!(stats.quad_instances, 2);
    assert_eq!(stats.clip_changes, 6);
    assert_eq!(stats.draw_calls, 1);
    assert_eq!(stats.batch_breaks, Default::default());
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 50, 30), [255, 0, 0, 255]);
    assert_eq!(at(&pixels, 38, 30), [0; 4]);
    assert_eq!(at(&pixels, 50, 24), [0; 4]);
    assert_eq!(at(&pixels, 62, 30), [0; 4]);
    assert_eq!(at(&pixels, 66, 49), [0, 255, 0, 255]);
    assert_eq!(at(&pixels, 66, 54), [0; 4]);
}

#[test]
fn zoomed_glyphs_use_the_explicit_high_resolution_tile_and_reuse_the_zoom_bin() {
    use std::cell::Cell;

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let font = ttf_noto_sans::REGULAR;
    let glyph = positioned_glyph(font, 'O', 16, 8.0, 40.0);
    let zoom = |scale| {
        let mut transform = IDENTITY;
        transform[0][0] = scale;
        transform[1][1] = scale;
        transform
    };
    let mut list = DrawList::new();
    list.push_transform(zoom(2.0));
    list.push_glyph_run(&[glyph], Color::WHITE);
    list.push(DrawCmd::PopTransform);
    list.push_glyph_run(&[positioned_glyph(font, 'O', 32, 80.0, 80.0)], Color::WHITE);
    let misses = Cell::new(0);
    let stats = renderer
        .prepare_with_resolver(
            &mut state,
            &queue,
            &list,
            TARGET,
            SURFACE,
            &font_resolver(|_| {
                misses.set(misses.get() + 1);
                Some(regular_font(font))
            }),
        )
        .unwrap();
    assert_eq!(stats.glyph_instances, 2);
    assert_eq!(stats.draw_calls, 2);
    assert_eq!(
        stats.batch_breaks.count(BatchBreakReason::TransformChange),
        1
    );
    assert_eq!(misses.get(), 1);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    let mut covered = 0;
    for y in 48..84 {
        for x in 0..64 {
            let a = at(&pixels, x, y)[3];
            let b = at(&pixels, x + 64, y)[3];
            assert!(
                a.abs_diff(b) <= 1,
                "glyph sample at ({x}, {y}): {a} versus {b}"
            );
            covered += u32::from(a > 0);
        }
    }
    assert!(covered > 100);

    let DrawCmd::PushTransform(transform) = list.commands()[0] else {
        unreachable!()
    };
    *list.transform_mut(transform).unwrap() = zoom(2.12);
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!(stats.glyph_instances, 2);
    assert_eq!(stats.atlas_upload_bytes, 0);

    *list.transform_mut(transform).unwrap() = zoom(2.30);
    let stats = renderer
        .prepare_with_resolver(
            &mut state,
            &queue,
            &list,
            TARGET,
            SURFACE,
            &font_resolver(|_| Some(regular_font(font))),
        )
        .unwrap();
    assert_eq!(stats.glyph_instances, 2);
    assert!(stats.atlas_upload_bytes > 0);
}

#[test]
fn huge_glyphs_share_a_bounded_raster_without_shrinking_the_draw() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let font = font_test_data::AHEM;
    let glyph = positioned_glyph(font, 'A', 16, 0.0, 0.0);
    let mut zoom = IDENTITY;
    zoom[0][0] = 1024.0;
    zoom[1][1] = 1024.0;
    zoom[3][0] = 16.0;
    let mut list = DrawList::new();
    list.push_transform(zoom);
    list.push_glyph_run(&[glyph], Color::WHITE);
    list.push(DrawCmd::PopTransform);
    let stats = renderer
        .prepare_with_resolver(
            &mut state,
            &queue,
            &list,
            TARGET,
            SURFACE,
            &font_resolver(|_| Some(regular_font(font))),
        )
        .unwrap();
    assert_eq!(stats.glyph_instances, 1);
    assert!((1..=1024 * 1024).contains(&stats.atlas_upload_bytes));
    assert_eq!(renderer.glyph_atlas_page_count(), 1);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 4, 64), [0; 4]);
    assert!(at(&pixels, 32, 64)[3] > 150);
    assert_eq!(at(&pixels, 120, 64), [255; 4]);

    list.clear();
    let mut large_font = glyph;
    large_font.key.size_px_q4 = u16::MAX;
    large_font.x = 16.0;
    list.push_glyph_run(&[large_font], Color::WHITE);
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!((stats.glyph_instances, stats.atlas_upload_bytes), (1, 0));
}

#[test]
fn one_atlas_page_packs_four_maximum_size_square_glyphs() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let font = font_test_data::AHEM;
    let glyphs = ['A', 'B', 'C', 'D'].map(|ch| positioned_glyph(font, ch, 512, 8.0, 100.0));
    let mut list = DrawList::new();
    list.push_glyph_run(&glyphs, Color::WHITE);
    let stats = renderer
        .prepare_with_resolver(
            &mut state,
            &queue,
            &list,
            TARGET,
            SURFACE,
            &font_resolver(|_| Some(regular_font(font))),
        )
        .unwrap();
    assert_eq!(stats.glyph_instances, 4);
    assert_eq!(renderer.glyph_atlas_page_count(), 1);
}

#[test]
fn glyph_culling_skips_uncached_work_and_keeps_ink_crossing_the_clip() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let font = font_test_data::AHEM;
    let glyph = positioned_glyph(font, 'A', 16, 8.0, 30.0);
    let mut list = DrawList::new();
    let mut shift = IDENTITY;
    shift[3][0] = 112.0;
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        0.0, 0.0, 32.0, 24.0,
    ))));
    list.push_transform(shift);
    list.push_glyph_run(&[glyph], Color::WHITE);
    list.push(DrawCmd::PopTransform);
    list.push(DrawCmd::PopClip);
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!((stats.glyph_instances, stats.atlas_upload_bytes), (0, 0));
    assert_eq!(renderer.glyph_atlas_page_count(), 0);

    list.glyphs_mut()[0] = positioned_glyph(font, ' ', 16, 8.0, 30.0);
    renderer
        .prepare_with_resolver(
            &mut state,
            &queue,
            &list,
            TARGET,
            SURFACE,
            &font_resolver(|_| Some(regular_font(font))),
        )
        .unwrap();
    let DrawCmd::PushTransform(transform) = list.commands()[1] else {
        unreachable!()
    };
    *list.transform_mut(transform).unwrap() = IDENTITY;
    // A rasterized space would have populated the empty-variant cache.
    assert!(matches!(
        renderer.prepare(&mut state, &queue, &list, TARGET, SURFACE),
        Err(RenderError::MissingFont(0))
    ));
    list.glyphs_mut()[0] = glyph;
    let stats = renderer
        .prepare_with_resolver(
            &mut state,
            &queue,
            &list,
            TARGET,
            SURFACE,
            &font_resolver(|_| Some(regular_font(font))),
        )
        .unwrap();
    assert_eq!(stats.glyph_instances, 1);
    assert!(stats.atlas_upload_bytes > 0);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 16, 20), [255; 4]);
    assert_eq!(at(&pixels, 16, 25), [0; 4]);
}

#[test]
fn a_wide_skewed_glyph_overhangs_the_clip_after_raster_downscaling() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let font = font_test_data::AHEM;
    let mut list = DrawList::new();
    let zoom = glam::Mat4::from_scale(glam::vec3(4.0, 4.0, 1.0)).to_cols_array_2d();
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        0.0, 0.0, 32.0, 128.0,
    ))));
    list.push_transform(zoom);
    list.push_glyph_run(
        &[positioned_glyph(font, 'A', 16, 130.0, 16.0)],
        Color::WHITE,
    );
    list.push(DrawCmd::PopTransform);
    list.push(DrawCmd::PopClip);
    let unresolved = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!(unresolved.glyph_instances, 0);
    let stats = renderer
        .prepare_with_resolver(
            &mut state,
            &queue,
            &list,
            TARGET,
            SURFACE,
            &font_resolver(|_| {
                Some(FontSource {
                    skew_degrees: Some(-85.0),
                    ..regular_font(font)
                })
            }),
        )
        .unwrap();
    assert_eq!(stats.glyph_instances, 1);
    assert!((1..=1024 * 64).contains(&stats.atlas_upload_bytes));
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert!(at(&pixels, 16, 16)[3] > 200);
    assert_eq!(at(&pixels, 34, 16), [0; 4]);
    assert_eq!(at(&pixels, 16, 48), [0; 4]);

    renderer.clear_glyph_atlas();
    assert_eq!(renderer.glyph_atlas_page_count(), 0);
    assert_eq!(
        render_pixels(
            &device,
            &queue,
            &renderer,
            &state,
            [projection()],
            (TARGET, None)
        ),
        pixels,
    );
    let rebound = renderer
        .prepare_with_resolver(
            &mut state,
            &queue,
            &list,
            TARGET,
            SURFACE,
            &font_resolver(|_| Some(regular_font(font))),
        )
        .unwrap();
    assert_eq!(rebound.glyph_instances, 0);
}

#[test]
fn empty_glyph_variants_reuse_recent_misses_without_growing_the_atlas() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let font = font_test_data::AHEM;
    let mut space = positioned_glyph(font, ' ', 16, 8.0, 24.0);
    let mut list = DrawList::new();
    list.push_glyph_run(&[space], Color::WHITE);
    let resolve = font_resolver(|_| Some(regular_font(font)));
    renderer
        .prepare_with_resolver(&mut state, &queue, &list, TARGET, SURFACE, &resolve)
        .unwrap();
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let mut batch = DrawList::new();
    // Both lists resolve local font ID zero to the same immutable database.
    batch.set_font_scope(fret_render::FontScope::new(list.font_scope().namespace, 0));
    let spaces: Vec<_> = (257..=1280)
        .map(|size_px_q4| {
            space.key.size_px_q4 = size_px_q4;
            space
        })
        .collect();
    batch.push_glyph_run(&spaces, Color::WHITE);
    let stats = renderer
        .prepare_with_resolver(&mut state, &queue, &batch, TARGET, SURFACE, &resolve)
        .unwrap();
    assert_eq!((stats.glyph_instances, stats.atlas_upload_bytes), (0, 0));
    assert_eq!(renderer.glyph_atlas_page_count(), 0);
    list.glyphs_mut()[0].key.size_px_q4 = 256;
    assert!(matches!(
        renderer.prepare(&mut state, &queue, &list, TARGET, SURFACE),
        Err(RenderError::MissingFont(0))
    ));
    list.clear();
    list.push_glyph_run(&[space], Color::WHITE);
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
}

#[test]
fn clearing_the_atlas_revalidates_invisible_glyphs_but_reuses_quad_only_instances() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut with_space = renderer.create_pass_state();
    let mut quad_only = renderer.create_pass_state();
    let font = font_test_data::AHEM;
    let mut text = DrawList::new();
    text.push_glyph_run(&[positioned_glyph(font, ' ', 16, 8.0, 24.0)], Color::WHITE);
    let quads = static_panel(GREEN);
    let stats = renderer
        .prepare_with_resolver(
            &mut with_space,
            &queue,
            &text,
            TARGET,
            SURFACE,
            &font_resolver(|_| Some(regular_font(font))),
        )
        .unwrap();
    assert_eq!(stats.glyph_instances, 0);
    assert_eq!(renderer.glyph_atlas_page_count(), 0);
    assert_no_upload(
        renderer
            .prepare(&mut with_space, &queue, &text, TARGET, SURFACE)
            .unwrap(),
    );
    let first = renderer
        .prepare(&mut quad_only, &queue, &quads, TARGET, SURFACE)
        .unwrap();
    assert!(first.instance_upload_bytes > 0);
    queue.submit([]);

    renderer.clear_glyph_atlas();
    assert_no_upload(
        renderer
            .prepare(&mut quad_only, &queue, &quads, TARGET, SURFACE)
            .unwrap(),
    );
    assert!(matches!(
        renderer.prepare(&mut with_space, &queue, &text, TARGET, SURFACE),
        Err(RenderError::MissingFont(0))
    ));
}

#[test]
fn culled_sprites_and_external_textures_are_revalidated_after_registry_changes() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let image = texture(&device, 1, 1, FORMAT, wgpu::TextureUsages::TEXTURE_BINDING);
    let offscreen = Rect::new(256.0, 256.0, 8.0, 8.0);
    for draw in [sprite, external] {
        let id = TextureId(7);
        renderer
            .register_external_texture(id, texture_desc(&image))
            .unwrap();
        let mut state = renderer.create_pass_state();
        let mut list = DrawList::new();
        list.push(quad(Rect::new(4.0, 4.0, 8.0, 8.0), GREEN));
        list.push(draw(id.0, offscreen, Color::WHITE));
        let stats = renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap();
        assert_eq!(
            (
                stats.draw_calls,
                stats.sprite_instances,
                stats.external_textures
            ),
            (1, 0, 0)
        );
        assert_no_upload(
            renderer
                .prepare(&mut state, &queue, &list, TARGET, SURFACE)
                .unwrap(),
        );
        assert!(
            renderer
                .update_external_texture(
                    id,
                    texture_desc(&image).with(|desc| desc.alpha = AlphaMode::Premultiplied)
                )
                .unwrap()
        );
        let updated = renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap();
        assert_eq!(updated.instance_upload_bytes, stats.instance_upload_bytes);
        assert!(renderer.unregister_external_texture(id));
        assert!(
            matches!(renderer.prepare(&mut state, &queue, &list, TARGET, SURFACE), Err(RenderError::MissingTexture(missing)) if missing == id)
        );
        queue.submit([]);
    }
}

#[test]
fn culled_materials_are_revalidated_when_unregistered_or_incompatible_with_the_pass() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let surface = UiSurface::WorldSpace3D {
        width: 128.0,
        height: 128.0,
        pixels_per_unit: 40.0,
        raster_scale: 1.0,
        model_matrix: IDENTITY,
    };
    let name = "@test/culled";
    let material = register_solid_material(&device, &mut renderer, name, WORLD_TARGET, true, true);
    let mut list = DrawList::new();
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::default())));
    solid_material(
        &mut list,
        material,
        Rect::new(4.0, 4.0, 8.0, 8.0),
        GREEN,
        1.0,
    );
    list.push(DrawCmd::PopClip);
    let stats = renderer
        .prepare(&mut state, &queue, &list, WORLD_TARGET, surface)
        .unwrap();
    assert_eq!((stats.draw_calls, stats.custom_materials), (0, 0));
    assert!(renderer.unregister_material(material));
    assert!(
        matches!(renderer.prepare(&mut state, &queue, &list, WORLD_TARGET, surface), Err(RenderError::MissingMaterial(id)) if id == material)
    );

    assert_eq!(renderer.material_id(name), None);
    let replacement =
        register_solid_material(&device, &mut renderer, name, WORLD_TARGET, true, true);
    assert_ne!(replacement, material);
    assert!(
        matches!(renderer.prepare(&mut state, &queue, &list, WORLD_TARGET, surface), Err(RenderError::MissingMaterial(id)) if id == material)
    );
    if let DrawCmd::CustomMaterial { material, .. } = &mut list.commands_mut()[1] {
        *material = replacement;
    }
    assert_no_upload(
        renderer
            .prepare(&mut state, &queue, &list, WORLD_TARGET, surface)
            .unwrap(),
    );
    let material = replacement;
    assert_eq!(
        register_solid_material(&device, &mut renderer, name, WORLD_TARGET, false, true),
        material
    );
    assert!(
        matches!(renderer.prepare(&mut state, &queue, &list, WORLD_TARGET, surface), Err(RenderError::WorldMaterialRequiresShaderClip(id)) if id == material)
    );

    list.clear();
    list.push_material(Rect::new(4.0, 4.0, 8.0, 8.0), material, &[], 1.0, 0);
    assert!(
        matches!(renderer.prepare(&mut state, &queue, &list, WORLD_TARGET, surface), Err(RenderError::WorldMaterialRequiresShaderClip(id)) if id == material)
    );
}

#[test]
fn target_encoding_is_per_state_and_preserves_premultiplied_alpha() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut linear = renderer.create_pass_state();
    let mut software = renderer.create_pass_state();
    let mut hardware = renderer.create_pass_state();
    software.set_target_encoding(ColorTransfer::Srgb);
    hardware.set_target_encoding(ColorTransfer::Srgb);
    let target = TARGET.with_color_format(wgpu::TextureFormat::Bgra8Unorm);
    let srgb_target = target.with_color_format(target.color_format().add_srgb_suffix());

    let color = Color::from_linear(0.25, 0.25, 0.25, 0.5);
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
    let font = font_test_data::AHEM;
    let mut list = DrawList::new();
    list.push(quad(Rect::new(0.0, 0.0, 16.0, 16.0), color));
    list.push(external(1, Rect::new(20.0, 0.0, 16.0, 16.0), color));
    list.push(sprite(1, Rect::new(40.0, 0.0, 16.0, 16.0), color));
    list.push_glyph_run(&[positioned_glyph(font, 'A', 16, 60.0, 12.0)], color);
    list.push(quad(
        Rect::new(80.0, 0.0, 16.0, 16.0),
        Color::from_linear(0.25, 0.001, 0.0, 1.0),
    ));
    renderer
        .prepare_with_resolver(
            &mut linear,
            &queue,
            &list,
            target,
            SURFACE,
            &font_resolver(|_| Some(regular_font(font))),
        )
        .unwrap();
    renderer
        .prepare(&mut software, &queue, &list, target, SURFACE)
        .unwrap();
    renderer
        .prepare(&mut hardware, &queue, &list, srgb_target, SURFACE)
        .unwrap();

    let mut encoder = device.create_command_encoder(&Default::default());
    let recorded = [
        (&linear, target),
        (&software, target),
        (&hardware, srgb_target),
    ]
    .map(|(state, target)| {
        record_pixels(&device, &mut encoder, target, None, |pass| {
            renderer
                .render_with_projection(
                    state,
                    &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]),
                    projection(),
                )
                .unwrap()
        })
    });
    let submission = queue.submit([encoder.finish()]);
    for (buffer, (gray, opaque)) in recorded.iter().zip([
        (32, [0, 0, 64, 255]),
        (68, [0, 3, 137, 255]),
        (99, [0, 3, 137, 255]),
    ]) {
        let pixels = read_pixels(&device, submission.clone(), buffer);
        for x in [8, 28, 48, 68] {
            let [b, g, r, a] = at(&pixels, x, 8);
            assert!(a.abs_diff(128) <= 1);
            assert!([b, g, r].into_iter().all(|c| c.abs_diff(gray) <= 1));
        }
        assert!(
            at(&pixels, 88, 8)
                .into_iter()
                .zip(opaque)
                .all(|(a, b)| a.abs_diff(b) <= 1)
        );
    }
}

#[test]
fn hud_glow_encodes_color_and_keeps_the_dark_tick_regions_transparent() {
    let examples = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    // Showcase shaders are distributed with the repository checkout.
    if !examples.is_dir() {
        return;
    }
    let shader = std::fs::read_to_string(examples.join("hud_glow.wgsl")).unwrap();
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let material = register_quad_material(
        &device,
        &mut renderer,
        "@test/hud-glow",
        TARGET,
        true,
        true,
        &shader,
    );
    let mut list = DrawList::new();
    solid_material(
        &mut list,
        material,
        Rect::new(16.0, 16.0, 64.0, 64.0),
        Color::TRANSPARENT,
        1.0,
    );
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let linear = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    state.set_target_encoding(ColorTransfer::Srgb);
    let encoded = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&linear, 48, 48), [5, 17, 24, 242]);
    let [r, g, b, a] = at(&encoded, 48, 48);
    assert_eq!(a, 242);
    assert!(r.abs_diff(37) <= 1 && g.abs_diff(71) <= 1 && b.abs_diff(85) <= 1);
    assert!(at(&encoded, 74, 47)[3] > 40);
    assert_eq!(at(&encoded, 73, 54), [0; 4]);
}

#[test]
fn invalid_quad_bounds_and_shadow_parameters_do_not_corrupt_the_frame() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    for bounds in [
        Rect::new(f32::NAN, 0.0, 127.0, 127.0),
        Rect::new(0.0, f32::NAN, 127.0, 127.0),
        Rect::new(0.0, 0.0, f32::NAN, 127.0),
        Rect::new(0.0, 0.0, 127.0, f32::NAN),
    ] {
        list.push(quad(bounds, RED));
    }
    let shadow = |list: &mut DrawList, x, y, blur, opacity, fill| {
        let decoration = add_shadow(list, blur, false);
        list.push_quad(
            Rect::new(x, y, 20.0, 20.0),
            fill,
            fret_render::BorderWidths::default(),
            opacity,
            fret_render::QuadPaint {
                border_color: Color::TRANSPARENT,
                corners: Corners::all(2.0),
                decoration: Some(decoration),
            },
        )
    };
    for (x, blur) in [
        (12.0, f32::NAN),
        (44.0, f32::INFINITY),
        (76.0, f32::NEG_INFINITY),
    ] {
        shadow(&mut list, x, 12.0, blur, 1.0, BLUE);
    }
    for (x, opacity) in [(12.0, 1.0), (44.0, 4.0), (76.0, -1.0), (104.0, f32::NAN)] {
        shadow(&mut list, x, 68.0, 3.0, opacity, Color::TRANSPARENT);
    }
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!(stats.quad_instances, 7);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    for x in [12, 44, 76] {
        assert_eq!(at(&pixels, x + 10, 22), [0, 0, 255, 255]);
        assert_eq!(at(&pixels, x - 2, 22), [0; 4]);
    }
    assert!((110..=128).contains(&at(&pixels, 22, 78)[3]));
    assert_eq!(at(&pixels, 54, 78), at(&pixels, 22, 78));
    assert_eq!(at(&pixels, 86, 78), [0; 4]);
    assert_eq!(at(&pixels, 114, 78), [0; 4]);
}

#[test]
fn fractional_dpi_scissor_stays_within_the_attachment_and_skips_empty_draws() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let material =
        register_solid_material(&device, &mut renderer, "@test/scissor", TARGET, false, true);
    let logical = 103.0;
    let surface = UiSurface::Offscreen {
        width: logical,
        height: logical,
        scale_factor: 1.25,
    };
    let full = Rect::new(0.0, 0.0, logical, logical);
    let mut list = DrawList::new();
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        84.0, 84.0, 19.0, 19.0,
    ))));
    solid_material(&mut list, material, full, GREEN, 1.0);
    list.push(DrawCmd::PopClip);
    list.push(quad(Rect::new(8.0, 8.0, 16.0, 16.0), Color::WHITE));
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        102.5, 0.0, 0.5, logical,
    ))));
    solid_material(&mut list, material, full, Color::WHITE, 1.0);
    list.push(DrawCmd::PopClip);

    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, surface)
        .unwrap();
    let matrices = [ortho_projection(logical, logical)];
    let pixels = render_pixels(&device, &queue, &renderer, &state, matrices, (TARGET, None));
    assert_eq!(at(&pixels, SIDE - 1, SIDE - 1), [0, 255, 0, 255]);
    assert_eq!(at(&pixels, SIDE - 1, 16), [0; 4]);
    assert_eq!(at(&pixels, 16, 16), [255; 4]);
    // The last material fits the estimated extent, but recording clamps it away when the
    // actual attachment is one pixel smaller. Prepared statistics count candidate batches.
    assert_eq!(stats.custom_materials, 2);
    assert_eq!(stats.draw_calls, 3);
    assert_eq!(
        stats.batch_breaks.count(BatchBreakReason::HardwareScissor),
        2
    );
}

#[test]
fn retained_frame_keeps_each_projection_in_one_submit() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let side = SIDE as f32;
    let surface = UiSurface::Offscreen {
        width: side,
        height: side,
        scale_factor: 1.0,
    };
    let mut list = DrawList::new();
    list.push(quad(Rect::new(8.0, 8.0, 8.0, 8.0), Color::WHITE));
    renderer
        .prepare(&mut state, &queue, &list, TARGET, surface)
        .unwrap();
    let translated = |x: u32| {
        let mut matrix = ortho_projection(side, side);
        matrix[3][0] += 2.0 * x as f32 / side;
        matrix
    };

    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [translated(0), translated(32)],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 12, 12), [255; 4]);
    assert_eq!(at(&pixels, 44, 12), [255; 4]);
    for offset in [0, 4, 8, 12] {
        let pixels = render_pixels(
            &device,
            &queue,
            &renderer,
            &state,
            [translated(offset)],
            (TARGET, None),
        );
        assert_eq!(at(&pixels, 12 + offset, 12), [255; 4]);
        assert_eq!(at(&pixels, 44, 12), [0; 4]);
    }

    let offsets = [0, 16, 32, 48, 64, 80];
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        offsets.map(translated),
        (TARGET, None),
    );
    for offset in offsets {
        assert_eq!(at(&pixels, 12 + offset, 12), [255; 4]);
    }
}

#[test]
fn offscreen_primitives_sample_clip_and_blend_with_perspective_depth() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    renderer.set_gamma(GammaParams::from_gamma_and_contrast(1.8, 0.1));
    let surface = UiSurface::Offscreen {
        width: SIDE as f32,
        height: SIDE as f32,
        scale_factor: 1.0,
    };
    let projection = ortho_projection(SIDE as f32, SIDE as f32);
    let red = Color::from_linear(1.0, 0.0, 0.0, 1.0);
    let green = Color::from_linear(0.0, 1.0, 0.0, 1.0);
    let blue = Color::from_linear(0.0, 0.0, 1.0, 1.0);
    let usage = wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING;
    let sprite = texture(&device, 6, 6, FORMAT, usage);
    let sprite_bytes: [[u8; 4]; 36] = std::array::from_fn(|i| match (i % 6, i / 6) {
        (0..=1, _) => [255, 0, 0, 255],
        (4..=5, _) => [0, 0, 255, 255],
        (_, 0..=1) => [255, 255, 0, 255],
        (_, 4..=5) => [0, 255, 255, 255],
        _ => [0, 255, 0, 255],
    });
    put(&queue, &sprite, bytemuck::cast_slice(&sprite_bytes));
    renderer
        .register_external_texture(TextureId(1), texture_desc(&sprite))
        .unwrap();
    let external = texture(&device, 1, 1, FORMAT, usage);
    put(&queue, &external, &[255, 0, 255, 255]);
    renderer
        .register_external_texture(TextureId(2), texture_desc(&external))
        .unwrap();
    let material =
        register_solid_material(&device, &mut renderer, "@test/solid", TARGET, true, true);

    let mut list = DrawList::default();
    let drop_decoration = add_shadow(&mut list, 3.0, false);
    let inset_decoration = add_shadow(&mut list, 3.0, true);
    list.push_quad(
        Rect::new(8.0, 8.0, 24.0, 24.0),
        red,
        fret_render::BorderWidths([3.0, 1.0, 2.0, 4.0]),
        1.0,
        fret_render::QuadPaint {
            border_color: green,
            corners: Corners::all(6.0),
            decoration: Some(drop_decoration),
        },
    );
    list.push_quad(
        Rect::new(44.0, 8.0, 24.0, 24.0),
        Color::WHITE,
        fret_render::BorderWidths::default(),
        1.0,
        fret_render::QuadPaint {
            border_color: Color::TRANSPARENT,
            corners: Corners::all(4.0),
            decoration: Some(inset_decoration),
        },
    );
    let drop_shadow = |list: &mut DrawList, x, opacity| {
        list.push_quad(
            Rect::new(x, 8.0, 24.0, 24.0),
            Color::TRANSPARENT,
            fret_render::BorderWidths::default(),
            opacity,
            fret_render::QuadPaint {
                border_color: Color::TRANSPARENT,
                corners: Corners::all(4.0),
                decoration: Some(drop_decoration),
            },
        )
    };
    drop_shadow(&mut list, 84.0, 1.0);
    drop_shadow(&mut list, 84.0, 0.5);
    list.push_sprite(
        Rect::new(8.0, 44.0, 32.0, 24.0),
        TextureId(1),
        UvRect::FULL,
        Color::WHITE,
        fret_render::TexturePaint {
            nine_slice: Some(NineSliceInsets::all(2.0)),
            ..Default::default()
        },
    );
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        52.0, 46.0, 18.0, 18.0,
    ))));
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        55.0, 50.0, 20.0, 10.0,
    ))));
    list.push_external_texture(
        Rect::new(48.0, 44.0, 26.0, 24.0),
        TextureId(2),
        UvRect::FULL,
        Color::WHITE,
        Corners::default(),
    );
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::PopClip);
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        87.0, 44.0, 8.0, 10.0,
    ))));
    solid_material(
        &mut list,
        material,
        Rect::new(82.0, 44.0, 20.0, 24.0),
        green,
        1.0,
    );
    list.push(DrawCmd::PopClip);
    let ahem = skrifa::FontRef::from_index(font_test_data::AHEM, 0).unwrap();
    list.push_glyph_run(
        &[PositionedGlyph {
            key: GlyphKey {
                font_id: 0,
                glyph_id: ahem.charmap().map('A').unwrap_or_default().to_u32() as u16,
                size_px_q4: 256,
            },
            x: 8.0,
            y: 100.0,
        }],
        blue,
    );
    list.push_glyph_run(
        &[PositionedGlyph {
            key: GlyphKey {
                font_id: 1,
                glyph_id: 2,
                size_px_q4: 256,
            },
            x: 40.0,
            y: 100.0,
        }],
        Color::WHITE,
    );
    let noto = skrifa::FontRef::from_index(ttf_noto_sans::REGULAR, 0).unwrap();
    list.push_glyph_run(
        &[PositionedGlyph {
            key: GlyphKey {
                font_id: 2,
                glyph_id: noto.charmap().map('O').unwrap_or_default().to_u32() as u16,
                size_px_q4: 384,
            },
            x: 68.0,
            y: 100.0,
        }],
        Color::WHITE,
    );
    let mut shift = IDENTITY;
    shift[3][0] = -10.0;
    list.push_transform(shift);
    list.push(quad(Rect::new(110.0, 82.0, 12.0, 12.0), red));
    list.push(DrawCmd::PopTransform);
    let stats = renderer
        .prepare_with_resolver(
            &mut state,
            &queue,
            &list,
            TARGET,
            surface,
            &font_resolver(|id| {
                [
                    font_test_data::AHEM,
                    font_test_data::CBDT,
                    ttf_noto_sans::REGULAR,
                ]
                .get(id as usize)
                .map(|&data| FontSource {
                    data,
                    index: 0,
                    normalized_coords: &[],
                    embolden: false,
                    skew_degrees: None,
                })
            }),
        )
        .unwrap();
    assert_eq!(stats.glyph_instances, 3);
    assert_eq!(stats.sprite_instances, 1);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 20, 20), [255, 0, 0, 255]);
    assert_eq!(at(&pixels, 9, 20), [0, 255, 0, 255]);
    assert_eq!(at(&pixels, 30, 20), [255, 0, 0, 255]);
    assert!(at(&pixels, 8, 8)[1] < 20, "rounded corner");
    assert!(
        (1..100).contains(&at(&pixels, 6, 20)[3]),
        "drop shadow outside rect"
    );
    assert!(
        at(&pixels, 44, 20)[0] < at(&pixels, 56, 20)[0],
        "inset edge is darker"
    );
    assert!(
        (152..=161).contains(&at(&pixels, 96, 20)[3]),
        "full and half-opacity shadows composite under transparent fills"
    );
    assert_eq!(at(&pixels, 8, 53), [255, 0, 0, 255]);
    assert_eq!(at(&pixels, 20, 53), [0, 255, 0, 255]);
    assert_eq!(at(&pixels, 39, 53), [0, 0, 255, 255]);
    assert_eq!(at(&pixels, 20, 44), [255, 255, 0, 255]);
    assert_eq!(at(&pixels, 56, 53), [255, 0, 255, 255]);
    assert_eq!(at(&pixels, 71, 53), [0; 4]);
    assert_eq!(at(&pixels, 54, 53), [0; 4]);
    assert_eq!(at(&pixels, 88, 48), [0, 255, 0, 255]);
    assert_eq!(at(&pixels, 86, 48), [0; 4]);
    assert_eq!(at(&pixels, 15, 94), [0, 0, 255, 255]);
    assert!(
        (85..102).any(|y| (40..60).any(|x| {
            let [red, green, blue, alpha] = at(&pixels, x, y);
            alpha > 0 && (red != green || green != blue)
        })),
        "RGBA glyph retains its color"
    );
    assert!((82..101).any(|y| (68..88).any(|x| at(&pixels, x, y)[3] > 200)));
    assert_eq!(
        at(&pixels, 78, 91),
        [0; 4],
        "zero mask coverage in the glyph interior"
    );
    assert_eq!(at(&pixels, 104, 87), [255, 0, 0, 255]);
    assert_eq!(at(&pixels, 114, 87), [0; 4]);

    put(&queue, &external, &[0, 255, 255, 255]);
    renderer
        .prepare(&mut state, &queue, &list, TARGET, surface)
        .unwrap();
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 56, 53), [0, 255, 255, 255]);

    list.clear();
    list.push(quad(Rect::new(0.0, 0.0, 64.0, 64.0), red));
    let mut away = IDENTITY;
    away[3][2] = -16.0;
    list.push_transform(away);
    list.push(quad(Rect::new(0.0, 0.0, 64.0, 64.0), blue));
    list.push(DrawCmd::PopTransform);
    let world = UiSurface::WorldSpace3D {
        width: 64.0,
        height: 64.0,
        pixels_per_unit: 32.0,
        raster_scale: 1.0,
        model_matrix: glam::Mat4::from_translation(glam::vec3(0.0, 0.0, -3.0)).to_cols_array_2d(),
    };
    renderer
        .prepare(&mut state, &queue, &list, WORLD_TARGET, world)
        .unwrap();
    let perspective =
        glam::camera::rh::proj::directx::perspective(60_f32.to_radians(), 1.0, 0.1, 10.0)
            .to_cols_array_2d();
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [perspective],
        (WORLD_TARGET, Some(1.0)),
    );
    assert_eq!(
        at(&pixels, 64, 64),
        [0, 0, 255, 255],
        "near UI never writes depth"
    );
    assert_eq!(
        at(&pixels, 28, 64),
        [255, 0, 0, 255],
        "near quad is wider in perspective"
    );
    assert_eq!(at(&pixels, 5, 64), [0; 4]);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [perspective],
        (WORLD_TARGET, Some(0.5)),
    );
    assert_eq!(
        at(&pixels, 64, 64),
        [0; 4],
        "existing scene depth occludes the world panel"
    );
}

#[test]
fn texture_descriptors_mix_alpha_transfer_and_filter_in_one_pass() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let usage = wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING;
    let mut list = DrawList::new();
    let tint = Color::from_linear(0.5, 1.0, 1.0, 0.5);
    let cases = [
        (
            FORMAT,
            ColorTransfer::Linear,
            AlphaMode::Straight,
            [128, 64, 0, 128],
            tint,
        ),
        (
            FORMAT,
            ColorTransfer::Linear,
            AlphaMode::Premultiplied,
            [64, 32, 0, 128],
            tint,
        ),
        (
            FORMAT,
            ColorTransfer::Srgb,
            AlphaMode::Straight,
            [128, 0, 0, 128],
            Color::WHITE,
        ),
        (
            FORMAT,
            ColorTransfer::Srgb,
            AlphaMode::Premultiplied,
            [64, 0, 0, 128],
            Color::WHITE,
        ),
        (
            wgpu::TextureFormat::Rgba8UnormSrgb,
            ColorTransfer::Linear,
            AlphaMode::Straight,
            [128, 0, 0, 128],
            Color::WHITE,
        ),
    ];
    for (i, (format, transfer, alpha, bytes, tint)) in cases.into_iter().enumerate() {
        let id = i as u32;
        let image = texture(&device, 1, 1, format, usage);
        put(&queue, &image, &bytes);
        renderer
            .register_external_texture(
                TextureId(id),
                texture_desc(&image).with(|desc| {
                    desc.transfer = transfer;
                    desc.alpha = alpha;
                }),
            )
            .unwrap();
        list.push(external(
            id,
            Rect::new(20.0 * i as f32, 0.0, 16.0, 16.0),
            tint,
        ));
    }
    list.push(sprite(1, Rect::new(100.0, 0.0, 16.0, 16.0), tint));
    let gradient = texture(&device, 2, 1, FORMAT, usage);
    put(&queue, &gradient, &[255, 0, 0, 255, 0, 255, 0, 255]);
    for (id, sampler, x) in [
        (5, fret_wgpu::TextureSamplerDesc::default(), 0.0),
        (6, fret_wgpu::TextureSamplerDesc::LINEAR, 40.0),
    ] {
        renderer
            .register_external_texture(
                TextureId(id),
                texture_desc(&gradient).with(|desc| desc.sampler = sampler),
            )
            .unwrap();
        list.push(external(id, Rect::new(x, 32.0, 32.0, 16.0), Color::WHITE));
    }
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!(renderer.external_texture_count(), 7);
    assert_eq!(
        (
            stats.external_textures,
            stats.sprite_instances,
            stats.draw_calls
        ),
        (7, 1, 8)
    );
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    for x in [8, 28, 108] {
        assert_eq!(at(&pixels, x, 8), [16, 16, 0, 64]);
    }
    for x in [48, 68, 88] {
        let [red, green, blue, alpha] = at(&pixels, x, 8);
        assert!(red.abs_diff(28) <= 1);
        assert_eq!((green, blue, alpha), (0, 0, 128));
    }
    assert_eq!(at(&pixels, 15, 40), [255, 0, 0, 255]);
    let [red, green, blue, alpha] = at(&pixels, 55, 40);
    assert!((130..=140).contains(&red) && (115..=125).contains(&green));
    assert_eq!((blue, alpha), (0, 255));
}

#[test]
fn premultiplied_srgb_samples_clamp_overshoot_and_discard_zero_alpha_rgb() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let usage = wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING;
    let mut list = DrawList::new();
    for (id, x, bytes) in [(0, 0.0, [240, 32, 0, 64]), (1, 24.0, [255, 100, 20, 0])] {
        let image = texture(&device, 1, 1, FORMAT, usage);
        put(&queue, &image, &bytes);
        renderer
            .register_external_texture(
                TextureId(id),
                texture_desc(&image).with(|desc| {
                    desc.transfer = ColorTransfer::Srgb;
                    desc.alpha = AlphaMode::Premultiplied;
                }),
            )
            .unwrap();
        let bounds = Rect::new(x, 0.0, 16.0, 16.0);
        list.push(external(id, bounds, Color::WHITE));
        list.push(sprite(id, Rect::new(x, 24.0, 16.0, 16.0), Color::WHITE));
    }
    list.push(quad(Rect::new(48.0, 0.0, 16.0, 16.0), BLUE));
    list.push(external(1, Rect::new(48.0, 0.0, 16.0, 16.0), Color::WHITE));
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
    for y in [8, 32] {
        assert_eq!(at(&pixels, 8, y), [64, 14, 0, 64]);
        assert_eq!(at(&pixels, 32, y), [0; 4]);
    }
    assert_eq!(at(&pixels, 56, 8), [0, 0, 255, 255]);
}

#[test]
fn texture_view_update_reuses_geometry_and_leases_follow_the_recorded_pass() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let usage = wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING;
    let red = texture(&device, 1, 1, FORMAT, usage);
    let green = texture(&device, 1, 1, FORMAT, usage);
    put(&queue, &red, &[255, 0, 0, 255]);
    put(&queue, &green, &[0, 255, 0, 255]);
    let owner = Arc::new(());
    let red_lease = Arc::downgrade(&owner);
    let id = TextureId(1);
    assert!(
        !renderer
            .update_external_texture(id, texture_desc(&red))
            .unwrap()
    );
    renderer
        .register_external_texture(id, texture_desc(&red).with_owner(owner))
        .unwrap();
    let mut list = DrawList::new();
    list.push(external(1, Rect::new(4.0, 4.0, 16.0, 16.0), Color::WHITE));
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();

    let mut encoder = device.create_command_encoder(&Default::default());
    let before = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        renderer
            .render_with_projection(
                &state,
                &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]),
                projection(),
            )
            .unwrap()
    });
    assert!(
        renderer
            .update_external_texture(id, texture_desc(&green))
            .unwrap()
    );
    assert_eq!(renderer.external_texture_count(), 1);
    assert!(red_lease.upgrade().is_some());
    let after = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        renderer
            .render_with_projection(
                &state,
                &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]),
                projection(),
            )
            .unwrap()
    });
    assert_eq!(state.last_stats(), stats);
    let submission = queue.submit([encoder.finish()]);
    let before = read_pixels(&device, submission.clone(), &before);
    let after = read_pixels(&device, submission, &after);
    assert_eq!(at(&before, 8, 8), [255, 0, 0, 255]);
    assert_eq!(at(&after, 8, 8), [0, 255, 0, 255]);
    assert!(red_lease.upgrade().is_none());

    let owner = Arc::new(());
    let discarded_lease = Arc::downgrade(&owner);
    assert!(
        renderer
            .update_external_texture(id, texture_desc(&red).with_owner(owner))
            .unwrap()
    );
    let mut encoder = device.create_command_encoder(&Default::default());
    record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        renderer
            .render_with_projection(
                &state,
                &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]),
                projection(),
            )
            .unwrap()
    });
    assert!(
        renderer
            .update_external_texture(id, texture_desc(&green))
            .unwrap()
    );
    assert!(discarded_lease.upgrade().is_some());
    drop(encoder.finish());
    assert!(discarded_lease.upgrade().is_none());
    assert!(renderer.unregister_external_texture(id));
    assert_eq!(renderer.external_texture_count(), 0);
    assert!(
        matches!(renderer.prepare(&mut state, &queue, &list, TARGET, SURFACE), Err(RenderError::MissingTexture(missing)) if missing == id)
    );
}

#[test]
fn texture_mode_changes_keep_previous_and_new_prepared_descriptors_coherent() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut older = renderer.create_pass_state();
    let mut newer = renderer.create_pass_state();
    let usage = wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING;
    let first = texture(&device, 1, 1, FORMAT, usage);
    let second = texture(&device, 1, 1, FORMAT, usage);
    put(&queue, &first, &[128, 0, 0, 128]);
    put(&queue, &second, &[0, 64, 0, 128]);
    let id = TextureId(1);
    renderer
        .register_external_texture(id, texture_desc(&first))
        .unwrap();
    let mut list = DrawList::new();
    list.push(external(1, Rect::new(4.0, 4.0, 16.0, 16.0), Color::WHITE));
    renderer
        .prepare(&mut older, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert!(
        renderer
            .update_external_texture(
                id,
                texture_desc(&second).with(|desc| {
                    desc.transfer = ColorTransfer::Srgb;
                    desc.alpha = AlphaMode::Premultiplied;
                })
            )
            .unwrap()
    );
    renderer
        .prepare(&mut newer, &queue, &list, TARGET, SURFACE)
        .unwrap();
    let mut encoder = device.create_command_encoder(&Default::default());
    let old = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        renderer
            .render_with_projection(
                &older,
                &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]),
                projection(),
            )
            .unwrap()
    });
    let new = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        renderer
            .render_with_projection(
                &newer,
                &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]),
                projection(),
            )
            .unwrap()
    });
    let submission = queue.submit([encoder.finish()]);
    let old = read_pixels(&device, submission.clone(), &old);
    let new = read_pixels(&device, submission, &new);
    assert_eq!(at(&old, 8, 8), [64, 0, 0, 128]);
    let [red, green, blue, alpha] = at(&new, 8, 8);
    assert!(green.abs_diff(28) <= 1);
    assert_eq!((red, blue, alpha), (0, 0, 128));
}

#[test]
fn rejected_external_texture_replacements_preserve_pixels_sampler_and_lease() {
    use std::sync::Mutex;
    use wgpu::TextureUsages as Usage;

    let (adapter, device, queue) = headless_gpu();
    let uncaptured = Arc::new(Mutex::new(Vec::new()));
    let errors = Arc::clone(&uncaptured);
    device.on_uncaptured_error(Arc::new(move |error| errors.lock().unwrap().push(error)));
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let id = TextureId(1);
    let original = texture(
        &device,
        2,
        1,
        FORMAT,
        Usage::COPY_DST | Usage::TEXTURE_BINDING,
    );
    let red = [255, 0, 0, 255];
    let blue = [0, 0, 255, 255];
    put(&queue, &original, &[red, blue].concat());
    let owner = Arc::new(());
    let lease = Arc::downgrade(&owner);
    renderer
        .register_external_texture(
            id,
            texture_desc(&original)
                .with(|desc| desc.sampler = fret_wgpu::TextureSamplerDesc::default())
                .with_owner(owner),
        )
        .unwrap();
    let mut list = DrawList::new();
    list.push(external(
        id.0,
        Rect::new(0.0, 0.0, 64.0, 16.0),
        Color::WHITE,
    ));
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();

    let array = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: 2,
            height: 2,
            depth_or_array_layers: 2,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: Usage::TEXTURE_BINDING | Usage::RENDER_ATTACHMENT,
        view_formats: &[FORMAT.add_srgb_suffix()],
    });
    let view = |descriptor, transfer| {
        ExternalTextureDesc::from_texture_view(
            &array,
            &wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2),
                array_layer_count: Some(1),
                ..descriptor
            },
            transfer,
            AlphaMode::Straight,
            fret_wgpu::TextureSamplerDesc::LINEAR,
        )
    };
    let render_only = view(
        wgpu::TextureViewDescriptor {
            usage: Some(Usage::RENDER_ATTACHMENT),
            ..Default::default()
        },
        ColorTransfer::Linear,
    );
    let srgb_view = view(
        wgpu::TextureViewDescriptor {
            format: Some(FORMAT.add_srgb_suffix()),
            ..Default::default()
        },
        ColorTransfer::Linear,
    );
    let invalid_mip = view(
        wgpu::TextureViewDescriptor {
            base_mip_level: 1,
            mip_level_count: Some(1),
            ..Default::default()
        },
        ColorTransfer::Linear,
    );
    let unpermitted_format = ExternalTextureDesc::from_texture_view(
        &original,
        &wgpu::TextureViewDescriptor {
            format: Some(FORMAT.add_srgb_suffix()),
            ..Default::default()
        },
        ColorTransfer::Linear,
        AlphaMode::Straight,
        fret_wgpu::TextureSamplerDesc::LINEAR,
    );
    assert!(uncaptured.lock().unwrap().is_empty());
    let missing_usage = texture(&device, 1, 1, FORMAT, Usage::RENDER_ATTACHMENT);
    let multisample = sampled_texture(&device, 1, 1, FORMAT, Usage::RENDER_ATTACHMENT, 4);
    let integer = texture(
        &device,
        1,
        1,
        wgpu::TextureFormat::Rgba8Uint,
        Usage::TEXTURE_BINDING,
    );
    let destroyed = texture(&device, 1, 1, FORMAT, Usage::TEXTURE_BINDING);
    let destroyed_view = ExternalTextureDesc::new(
        destroyed.create_view(&Default::default()),
        ColorTransfer::Linear,
        AlphaMode::Straight,
        fret_wgpu::TextureSamplerDesc::LINEAR,
    );
    destroyed.destroy();

    let attempted_owner = Arc::new(());
    let attempted_lease = Arc::downgrade(&attempted_owner);
    assert!(matches!(
        renderer.register_external_texture(id, texture_desc(&array).with_owner(attempted_owner)),
        Err(RenderError::ExternalTextureBinding { id: rejected, .. }) if rejected == id
    ));
    assert!(attempted_lease.upgrade().is_none());
    for desc in [
        render_only,
        texture_desc(&integer),
        destroyed_view,
        invalid_mip,
        unpermitted_format,
    ] {
        assert!(matches!(
            renderer.update_external_texture(id, desc),
            Err(RenderError::ExternalTextureBinding { id: rejected, .. }) if rejected == id
        ));
    }
    for desc in [
        texture_desc(&missing_usage),
        texture_desc(&multisample),
        srgb_view
            .clone()
            .with(|desc| desc.transfer = ColorTransfer::Srgb),
    ] {
        assert!(matches!(
            renderer.update_external_texture(id, desc),
            Err(RenderError::InvalidExternalTexture { id: rejected, .. }) if rejected == id
        ));
    }
    assert_eq!(renderer.external_texture_count(), 1);
    assert!(lease.upgrade().is_some());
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
    assert_eq!(at(&pixels, 31, 8), red);
    assert_eq!(at(&pixels, 32, 8), blue);
    assert!(lease.upgrade().is_some());
    assert!(renderer.update_external_texture(id, srgb_view).unwrap());
    assert!(lease.upgrade().is_none());
    assert!(uncaptured.lock().unwrap().is_empty(), "{uncaptured:?}");
}

#[test]
fn external_texture_registration_rejects_views_from_another_device() {
    let instance = wgpu::Instance::default();
    let request_adapter =
        || pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let adapter = request_adapter();
    let (device, _queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let foreign_adapter = request_adapter();
    let (foreign_device, _foreign_queue) =
        pollster::block_on(foreign_adapter.request_device(&Default::default())).unwrap();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let foreign = texture(
        &foreign_device,
        1,
        1,
        FORMAT,
        wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let id = TextureId(1);
    assert!(matches!(
        renderer.register_external_texture(id, texture_desc(&foreign)),
        Err(RenderError::ExternalTextureBinding { id: rejected, .. }) if rejected == id
    ));
    assert_eq!(renderer.external_texture_count(), 0);
}

#[test]
fn texture_transaction_reuses_instances_and_isolates_producer_views() {
    use wgpu::TextureUsages as Usage;

    let instance = primary_gpu_instance();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut committed = renderer.create_pass_state();
    let mut candidate = renderer.create_pass_state();
    let id = TextureId(1);
    let mut list = DrawList::new();
    list.push(external(
        id.0,
        Rect::new(0.0, 0.0, 16.0, 16.0),
        Color::WHITE,
    ));
    list.push(sprite(id.0, Rect::new(24.0, 0.0, 16.0, 16.0), Color::WHITE));

    let initial = texture(
        &device,
        1,
        1,
        FORMAT,
        Usage::COPY_DST | Usage::TEXTURE_BINDING,
    );
    let mut previous = [255, 0, 0, 255];
    put(&queue, &initial, &previous);
    renderer
        .register_external_texture(id, texture_desc(&initial))
        .unwrap();
    for state in [&mut committed, &mut candidate] {
        let stats = renderer
            .prepare(state, &queue, &list, TARGET, SURFACE)
            .unwrap();
        assert!(stats.instance_upload_bytes > 0);
    }

    let record =
        |encoder: &mut wgpu::CommandEncoder, renderer: &WgpuUiRenderer, state: &UiPassState| {
            record_pixels(&device, encoder, TARGET, None, |pass| {
                renderer
                    .render_screen(state, &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2]))
                    .unwrap();
            })
        };
    for (clear, expected) in [
        (wgpu::Color::GREEN, [0, 255, 0, 255]),
        (wgpu::Color::BLUE, [0, 0, 255, 255]),
    ] {
        let producer = texture(
            &device,
            1,
            1,
            FORMAT,
            Usage::RENDER_ATTACHMENT | Usage::TEXTURE_BINDING,
        );
        let view = producer.create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&Default::default());
        drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        }));
        let mut transaction = renderer.texture_transaction();
        transaction
            .stage(id, Some(texture_desc(&producer)))
            .unwrap();
        assert_no_upload(
            transaction
                .prepare(&mut candidate, &queue, &list, TARGET, SURFACE)
                .unwrap(),
        );
        let old_pixels = record(&mut encoder, &transaction, &committed);
        let new_pixels = record(&mut encoder, &transaction, &candidate);
        let submission = queue.submit([encoder.finish()]);
        transaction.submitted(&submission).unwrap();

        let old_pixels = read_pixels(&device, submission.clone(), &old_pixels);
        let new_pixels = read_pixels(&device, submission, &new_pixels);
        for x in [8, 32] {
            assert_eq!(at(&old_pixels, x, 8), previous);
            assert_eq!(at(&new_pixels, x, 8), expected);
        }
        assert_no_upload(
            renderer
                .prepare(&mut candidate, &queue, &list, TARGET, SURFACE)
                .unwrap(),
        );
        let published = render_pixels(
            &device,
            &queue,
            &renderer,
            &committed,
            [projection()],
            (TARGET, None),
        );
        for x in [8, 32] {
            assert_eq!(at(&published, x, 8), expected);
        }
        previous = expected;
    }

    let staged = texture(&device, 1, 1, FORMAT, Usage::TEXTURE_BINDING);
    {
        let mut transaction = renderer.texture_transaction();
        transaction.stage(id, Some(texture_desc(&staged))).unwrap();
        assert_no_upload(
            transaction
                .prepare(&mut candidate, &queue, &list, TARGET, SURFACE)
                .unwrap(),
        );
        transaction.stage(id, None).unwrap();
    }
    let mut encoder = device.create_command_encoder(&Default::default());
    let _ = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
        assert!(matches!(
            renderer.render_screen(
                &candidate,
                &mut fret_wgpu::UiRenderPass::new(pass, [SIDE; 2])
            ),
            Err(RenderError::InvalidatedTextureCandidate)
        ));
    });
    let old_pixels = record(&mut encoder, &renderer, &committed);
    assert_no_upload(
        renderer
            .prepare(&mut candidate, &queue, &list, TARGET, SURFACE)
            .unwrap(),
    );
    let restored = record(&mut encoder, &renderer, &candidate);
    let submission = queue.submit([encoder.finish()]);
    let old_pixels = read_pixels(&device, submission.clone(), &old_pixels);
    let restored = read_pixels(&device, submission, &restored);
    for x in [8, 32] {
        assert_eq!(at(&old_pixels, x, 8), previous);
        assert_eq!(at(&restored, x, 8), previous);
    }
}

#[test]
fn texture_transaction_rolls_back_all_candidates_after_a_staging_error() {
    use wgpu::TextureUsages as Usage;

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut staged = renderer.create_pass_state();
    let mut list = DrawList::new();
    for (id, x, color) in [(1, 0.0, [255, 0, 0, 255]), (2, 24.0, [0, 0, 255, 255])] {
        let image = texture(
            &device,
            1,
            1,
            FORMAT,
            Usage::TEXTURE_BINDING | Usage::COPY_DST,
        );
        put(&queue, &image, &color);
        renderer
            .register_external_texture(TextureId(id), texture_desc(&image))
            .unwrap();
        list.push(external(id, Rect::new(x, 0.0, 16.0, 16.0), Color::WHITE));
    }
    renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();

    let candidate = texture(&device, 1, 1, FORMAT, Usage::TEXTURE_BINDING);
    let invalid = ExternalTextureDesc::from_texture_view(
        &candidate,
        &wgpu::TextureViewDescriptor {
            base_mip_level: 1,
            mip_level_count: Some(1),
            ..Default::default()
        },
        ColorTransfer::Linear,
        AlphaMode::Straight,
        fret_wgpu::TextureSamplerDesc::LINEAR,
    );
    let owner = Arc::new(());
    let lease = Arc::downgrade(&owner);
    let unrelated_submission = queue.submit([]);
    let mut transaction = renderer.texture_transaction();
    transaction
        .stage(
            TextureId(1),
            Some(texture_desc(&candidate).with_owner(owner)),
        )
        .unwrap();
    transaction
        .prepare(&mut staged, &queue, &list, TARGET, SURFACE)
        .unwrap();
    transaction.stage(TextureId(2), None).unwrap();
    transaction
        .stage(TextureId(3), Some(texture_desc(&candidate)))
        .unwrap();
    assert!(matches!(
        transaction.stage(TextureId(1), Some(invalid)),
        Err(RenderError::ExternalTextureBinding {
            id: TextureId(1),
            ..
        })
    ));
    assert!(lease.upgrade().is_none());
    assert_eq!(transaction.external_texture_count(), 2);
    let mut encoder = device.create_command_encoder(&Default::default());
    assert!(matches!(
        transaction.prepare_layers(
            &mut staged,
            &mut encoder,
            [SIDE; 2],
            fret_wgpu::BackdropSource::Clear(wgpu::Color::BLACK),
        ),
        Err(RenderError::InvalidatedTextureCandidate)
    ));
    assert!(matches!(
        transaction.stage(TextureId(3), None),
        Err(RenderError::TextureTransactionAborted)
    ));
    assert!(matches!(
        transaction.submitted(&unrelated_submission),
        Err(RenderError::TextureTransactionAborted)
    ));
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
    assert_eq!(at(&pixels, 8, 8), [255, 0, 0, 255]);
    assert_eq!(at(&pixels, 32, 8), [0, 0, 255, 255]);
}

#[test]
fn a_hundred_shader_clipped_material_quads_share_one_draw_and_apply_opacity() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let material =
        register_solid_material(&device, &mut renderer, "@test/batch", TARGET, true, true);
    let world = register_solid_material(
        &device,
        &mut renderer,
        "@test/batch",
        WORLD_TARGET,
        true,
        true,
    );
    assert_eq!(material, world);
    let mut list = DrawList::new();
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        0.0, 0.0, 100.0, 12.0,
    ))));
    for i in 0..100 {
        if i == 10 {
            list.push(DrawCmd::PopClip);
        }
        let bounds = Rect::new(
            4.0 + (i % 10) as f32 * 10.0,
            8.0 + (i / 10) as f32 * 10.0,
            6.0,
            6.0,
        );
        solid_material(
            &mut list,
            material,
            bounds,
            if i < 10 { RED } else { BLUE },
            0.5,
        );
    }
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!(stats.custom_materials, 100);
    assert_eq!(stats.draw_calls, 1);
    assert_eq!(stats.batch_breaks, Default::default());
    assert_eq!(stats.clip_changes, 2);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 96, 13), [0; 4]);
    // A half-intensity UNORM channel can round to 127 or 128 across backends.
    for (x, y, channel) in [(6, 10, 0), (6, 20, 2), (96, 100, 2)] {
        let mut pixel = at(&pixels, x, y);
        assert!(pixel[channel].abs_diff(128) <= 1);
        assert!(pixel[3].abs_diff(128) <= 1);
        pixel[channel] = 0;
        pixel[3] = 0;
        assert_eq!(pixel, [0; 4]);
    }

    let depthless = TARGET.with_depth_compare(wgpu::CompareFunction::GreaterEqual);
    assert_eq!(
        register_solid_material(
            &device,
            &mut renderer,
            "@test/batch",
            depthless,
            true,
            false
        ),
        material,
    );
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!(stats.draw_calls, 100);

    renderer
        .prepare(&mut state, &queue, &list, WORLD_TARGET, SURFACE)
        .unwrap();
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (WORLD_TARGET, Some(1.0)),
    );
    let [r, g, b, a] = at(&pixels, 6, 10);
    assert_eq!([g, b], [0; 2]);
    assert!(r.abs_diff(128) <= 1 && a.abs_diff(128) <= 1);
}

#[test]
fn vertex_pulled_particles_use_three_material_groups_and_keep_paint_order() {
    use wgpu::util::DeviceExt;

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let extra = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let gain_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let frame = renderer.material_layout();
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(frame), Some(&extra), Some(&extra), Some(&gain_layout)],
        immediate_size: 0,
    });
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(format!("{QUAD_SHADER_PRELUDE}{}", r"
            @group(1) @binding(0) var<storage, read> positions: array<vec2<f32>>;
            @group(2) @binding(0) var<storage, read> offsets: array<vec2<f32>>;
            @group(3) @binding(0) var<uniform> gain: f32;
            @vertex fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> FretVertex {
                let point = fret_instances[instance].bounds.xy + positions[vertex] + offsets[0];
                return fret_vertex(point, vec2<f32>(0.0), instance);
            }
            @fragment fn fs_main(input: FretVertex) -> @location(0) vec4<f32> {
                let item = fret_instances[input.instance];
                let clip = fret_clip_coverage(input, item.clip);
                if fret_material_payload_len(item) != 16u { return vec4<f32>(0.0); }
                let alpha = gain * fret_material_opacity(item) * clip;
                return vec4<f32>(fret_material_payload_vec4(item, 0u).rgb * alpha, alpha);
            }
        ").into()),
    });
    let register = |renderer: &mut WgpuUiRenderer, target| {
        renderer.register_material(
            "@test/particles",
            MaterialDesc {
                target,
                pipeline: pipeline(
                    &device,
                    &layout,
                    &module,
                    target,
                    wgpu::PrimitiveTopology::TriangleList,
                    wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::One,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent::OVER,
                    },
                ),
                shader_clipped: true,
                batchable: true,
                extra_layouts: [Some(&extra), Some(&extra), Some(&gain_layout)],
            },
        )
    };
    let mut panel = renderer.create_pass_state();
    let panel_list = static_panel(RED);
    let panel_stats = |renderer: &mut WgpuUiRenderer, panel: &mut UiPassState| {
        renderer
            .prepare(panel, &queue, &panel_list, TARGET, SURFACE)
            .unwrap()
    };
    let first = panel_stats(&mut renderer, &mut panel);
    assert_eq!(first.quad_instances, 1_000);
    assert!(first.instance_upload_bytes > 0);
    let material = register(&mut renderer, TARGET);
    assert_no_upload(panel_stats(&mut renderer, &mut panel));
    let points: [[f32; 2]; 6] = [
        [0.0, 0.0],
        [24.0, 0.0],
        [0.0, 24.0],
        [0.0, 24.0],
        [24.0, 0.0],
        [24.0, 24.0],
    ];
    let group = |points: [[f32; 2]; 6]| {
        let vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&points),
            usage: wgpu::BufferUsages::STORAGE,
        });
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &extra,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: vertices.as_entire_binding(),
            }],
        })
    };
    let bounds = Rect::new(8.0, 8.0, 24.0, 24.0);
    let particles = |list: &mut DrawList| {
        list.push_material(bounds, material, bytemuck::bytes_of(&GREEN), 0.5, 6)
    };
    let mut list = DrawList::new();
    particles(&mut list);
    assert!(
        matches!(renderer.prepare(&mut state, &queue, &list, TARGET, SURFACE), Err(RenderError::MissingMaterialBindGroup(id, 1)) if id == material)
    );
    assert!(renderer.set_material_bind_group(material, TARGET, 1, group(points)));
    for missing in [2, 3] {
        assert!(matches!(
            renderer.prepare(&mut state, &queue, &list, TARGET, SURFACE),
            Err(RenderError::MissingMaterialBindGroup(id, index)) if id == material && index == missing
        ));
        if missing == 2 {
            // Translate the authored vertex positions back onto the tested pixel bounds.
            assert!(renderer.set_material_bind_group(material, TARGET, 2, group([[0.0, 0.0]; 6])));
        }
    }
    let gain = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: None,
        contents: bytemuck::bytes_of(&1.0_f32),
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
    });
    let gain_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &gain_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: gain.as_entire_binding(),
        }],
    });
    assert!(renderer.set_material_bind_group(material, TARGET, 3, gain_group));
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!((stats.custom_materials, stats.draw_calls), (1, 1));

    list.clear();
    list.push(quad(bounds, Color::from_linear(0.25, 0.0, 0.0, 1.0)));
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        8.0, 8.0, 24.0, 20.0,
    ))));
    particles(&mut list);
    list.push(DrawCmd::PopClip);
    list.push(quad(Rect::new(8.0, 8.0, 8.0, 8.0), BLUE));
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!((stats.custom_materials, stats.draw_calls), (1, 3));
    assert_eq!(stats.batch_breaks.count(BatchBreakReason::Barrier), 2);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 12, 12), [0, 0, 255, 255]);
    let [r, g, b, a] = at(&pixels, 26, 24);
    assert_eq!([r, b, a], [64, 0, 255]);
    assert!(g.abs_diff(128) <= 1);
    assert_eq!(at(&pixels, 26, 29), [64, 0, 0, 255]);
    assert_eq!(at(&pixels, 34, 24), [0; 4]);

    assert_eq!(register(&mut renderer, WORLD_TARGET), material);
    assert_no_upload(
        renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap(),
    );
    assert!(renderer.set_material_bind_group(
        material,
        TARGET,
        1,
        group(points.map(|[x, y]| [x * 0.5, y]))
    ));
    queue.write_buffer(&gain, 0, bytemuck::bytes_of(&0.5_f32));
    assert_no_upload(panel_stats(&mut renderer, &mut panel));
    assert_no_upload(
        renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap(),
    );
    let narrowed = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&narrowed, 26, 24), [64, 0, 0, 255]);
    assert_eq!(at(&narrowed, 16, 24), [64, 64, 0, 255]);
    assert_eq!(register(&mut renderer, TARGET), material);
    assert_no_upload(panel_stats(&mut renderer, &mut panel));
    assert!(
        renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap()
            .instance_upload_bytes
            > 0
    );
    assert!(renderer.unregister_material(material));
    assert_no_upload(panel_stats(&mut renderer, &mut panel));
    assert!(
        matches!(renderer.prepare(&mut state, &queue, &list, TARGET, SURFACE), Err(RenderError::MissingMaterial(id)) if id == material)
    );
    assert_eq!(
        at(
            &render_pixels(
                &device,
                &queue,
                &renderer,
                &panel,
                [projection()],
                (TARGET, None)
            ),
            8,
            8
        ),
        [255, 0, 0, 255]
    );
}

#[test]
fn trace_attributes_each_emitted_draw_boundary_and_preserves_overlap_order() {
    use BatchBreakReason::*;

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let image = texture(
        &device,
        1,
        1,
        FORMAT,
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    put(&queue, &image, &[255, 255, 255, 255]);
    for id in [1, 2] {
        renderer
            .register_external_texture(TextureId(id), texture_desc(&image))
            .unwrap();
    }
    assert_eq!(renderer.material_id("@test/breaks"), None);
    let material =
        register_solid_material(&device, &mut renderer, "@test/breaks", TARGET, false, true);
    assert_eq!(renderer.material_id("@test/breaks"), Some(material));
    let at_x = |x| Rect::new(x, 4.0, 8.0, 8.0);
    let mut list = DrawList::new();
    list.push(quad(at_x(4.0), BLUE));
    list.push(sprite(1, at_x(24.0), RED));
    list.push(quad(at_x(24.0), GREEN));
    list.push(sprite(2, at_x(48.0), RED));
    let mut transform = IDENTITY;
    transform[3][0] = 5.0;
    list.push_transform(transform);
    list.push(quad(at_x(60.0), BLUE));
    list.push(DrawCmd::PopTransform);
    list.push(external(1, at_x(76.0), RED));
    list.push(quad(at_x(88.0), GREEN));
    list.push(DrawCmd::PushClip(ClipShape::rect(at_x(100.0))));
    solid_material(
        &mut list,
        material,
        Rect::new(100.0, 4.0, 16.0, 8.0),
        BLUE,
        1.0,
    );
    list.push(DrawCmd::PopClip);

    let (stats, trace) = renderer
        .prepare_with_trace(
            &mut state,
            &queue,
            &list,
            TARGET,
            SURFACE,
            &font_resolver(|_| None),
        )
        .unwrap();
    let trace: Vec<_> = trace.collect();
    assert_eq!(stats.draw_calls, 7);
    assert_eq!(
        [
            PipelineKind,
            TextureOrAtlasPage,
            OverlapOrder,
            TransformChange,
            Barrier,
            HardwareScissor
        ]
        .map(|reason| stats.batch_breaks.count(reason)),
        [2, 1, 1, 1, 0, 1],
    );
    assert!(stats.instance_upload_bytes > 0);
    let expected = [
        (2, PipelineKind),
        (3, TextureOrAtlasPage),
        (4, PipelineKind),
        (5, HardwareScissor),
        (6, TransformChange),
        (7, OverlapOrder),
    ];
    assert_eq!(
        trace
            .iter()
            .map(|entry| (entry.instance_start, entry.reason))
            .collect::<Vec<_>>(),
        expected
    );
    assert!(
        trace
            .iter()
            .any(|entry| entry.reason == HardwareScissor && entry.bounds == at_x(100.0))
    );
    assert!(
        trace.iter().any(|entry| entry.reason == TransformChange
            && entry.bounds == Rect::new(63.5, 2.5, 11.0, 11.0))
    );
    let reused = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!(
        reused,
        stats.with(|stats| {
            stats.instance_upload_bytes = 0;
            stats.atlas_upload_bytes = 0;
        })
    );
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&pixels, 28, 8), [0, 255, 0, 255]);
    assert_eq!(at(&pixels, 69, 8), [0, 0, 255, 255]);
    assert_eq!(at(&pixels, 104, 8), [0, 0, 255, 255]);
    assert_eq!(at(&pixels, 112, 8), [0; 4]);
}

#[test]
fn sample_count_builder_uses_enabled_device_and_formats() {
    use wgpu::{DownlevelFlags, Features, TextureFormatFeatureFlags as Flags};

    let instance = wgpu::Instance::default();
    let extension = Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES;
    for required_features in [Features::empty(), extension] {
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        if !adapter.features().contains(required_features) {
            continue;
        }
        let (device, _queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                required_features,
                ..Default::default()
            }))
            .unwrap();
        let renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let native = device.features().contains(extension)
            || !adapter
                .get_downlevel_capabilities()
                .flags
                .contains(DownlevelFlags::WEBGPU_TEXTURE_FORMAT_SUPPORT);
        let supported = |format: wgpu::TextureFormat| {
            let actual = adapter.get_texture_format_features(format).flags;
            if native {
                actual
            } else {
                actual & format.guaranteed_format_features(device.features()).flags
            }
        };
        for count in [1, 2, 4, 8] {
            let works = |flags: Flags| flags.sample_count_supported(count);
            assert_eq!(
                TARGET.with_sample_count(count, &renderer).is_ok(),
                works(supported(FORMAT))
            );
            assert_eq!(
                WORLD_TARGET.with_sample_count(count, &renderer).is_ok(),
                works(supported(FORMAT)) && works(supported(wgpu::TextureFormat::Depth32Float))
            );
        }
    }
}

#[test]
fn depth_stencil_format_requires_the_enabled_device_feature() {
    let (adapter, device, queue) = headless_gpu();
    let format = wgpu::TextureFormat::Depth32FloatStencil8;
    let target = TARGET.with_depth_format(format);
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    assert!(matches!(
        renderer.prepare(&mut state, &queue, &static_panel(GREEN), target, SURFACE),
        Err(RenderError::InvalidDepthStencil)
    ));

    if adapter.features().contains(format.required_features()) {
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: format.required_features(),
            ..Default::default()
        }))
        .unwrap();
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let mut state = renderer.create_pass_state();
        renderer
            .prepare(&mut state, &queue, &static_panel(GREEN), target, SURFACE)
            .unwrap();
    }
}
