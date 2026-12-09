//! Caller-owned GPU resources. Resolve the arena once and composite it at Fret's slot.

use fret_render::{AlphaMode, Color, ColorTransfer, DrawCmd, TextureId, UiSurface, UvRect};
use fret_wgpu::{
    BackdropSource, ExternalTextureDesc, FrameStats, PassTargetKey, TextureSamplerDesc,
    UiPassState, UiRenderPass, WgpuUiRenderer, upload_srgb_sprite,
};
use wgpu::util::DeviceExt;

use super::{
    hud::{Hud, Result, SLOT},
    mesh::{self, Vertex},
};

const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const ARENA_TEXTURE: TextureId = TextureId(86);
const CLEAR: wgpu::Color = wgpu::Color {
    r: 0.023,
    g: 0.009,
    b: 0.030,
    a: 1.0,
};

pub struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    renderer: WgpuUiRenderer,
    ui: UiPassState,
    target: PassTargetKey,
    arena: Arena,
    attachments: Option<Attachments>,
}

struct Attachments {
    size: [u32; 2],
    depth: wgpu::TextureView,
    scene: wgpu::TextureView,
}

impl Gpu {
    pub fn new(adapter: &wgpu::Adapter, format: wgpu::TextureFormat, hud: &Hud) -> Result<Self> {
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
        let mut renderer = WgpuUiRenderer::new(&device, adapter)?;
        for sprite in &hud.sprites {
            let texture = upload_srgb_sprite(
                &device,
                &queue,
                Some("Phantom sprite"),
                sprite.size,
                &[&sprite.rgba],
                TextureSamplerDesc::LINEAR,
            )?;
            renderer.register_external_texture(sprite.id, texture)?;
        }
        let ui = renderer.create_pass_state();
        let target = PassTargetKey::new(format);
        let arena = Arena::new(
            &device,
            target
                .with_depth_format(DEPTH)
                .with_depth_compare(wgpu::CompareFunction::GreaterEqual),
        );
        Ok(Self {
            device,
            queue,
            renderer,
            ui,
            target,
            arena,
            attachments: None,
        })
    }

    pub fn draw(
        &mut self,
        hud: &mut Hud,
        view: &wgpu::TextureView,
        surface: UiSurface,
    ) -> Result<FrameStats> {
        let slot = hud
            .list
            .commands()
            .iter()
            .position(|cmd| matches!(cmd, DrawCmd::RenderSlot { id: SLOT, .. }))
            .ok_or("arena slot is missing")?;
        let bounds = hud
            .tree
            .visual_bounds(hud.arena)
            .ok_or("arena bounds are missing")?;
        let limit = self.device.limits().max_texture_dimension_2d;
        let size = [bounds.width, bounds.height]
            .map(|side| ((side * surface.scale_factor()).round() as u32).clamp(1, limit));
        let extent = wgpu::Extent3d {
            width: size[0],
            height: size[1],
            depth_or_array_layers: 1,
        };
        let descriptor = |label, format, usage| wgpu::TextureDescriptor {
            label: Some(label),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        };
        if self
            .attachments
            .as_ref()
            .is_none_or(|target| target.size != size)
        {
            let scene = self
                .device
                .create_texture(&descriptor(
                    "Vault scene color",
                    self.target.color_format(),
                    wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                ))
                .create_view(&Default::default());
            self.renderer.register_external_texture(
                ARENA_TEXTURE,
                ExternalTextureDesc::new(
                    scene.clone(),
                    ColorTransfer::Linear,
                    AlphaMode::Premultiplied,
                    TextureSamplerDesc::LINEAR,
                ),
            )?;
            self.attachments = Some(Attachments {
                size,
                depth: self
                    .device
                    .create_texture(&descriptor(
                        "Vault reverse Z",
                        DEPTH,
                        wgpu::TextureUsages::RENDER_ATTACHMENT,
                    ))
                    .create_view(&Default::default()),
                scene,
            });
        }
        let attachments = self
            .attachments
            .as_ref()
            .ok_or("missing render attachments")?;
        let [width, height] = size.map(|side| side as f32);
        let (sin, cos) = hud.yaw.sin_cos();
        self.queue.write_buffer(
            &self.arena.camera,
            0,
            bytemuck::bytes_of(&[cos, sin, width / height, 0.0]),
        );
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.arena.record(
            &mut begin(
                &mut encoder,
                &attachments.scene,
                Some(&attachments.depth),
                wgpu::Color::TRANSPARENT,
            ),
            [0.0, 0.0, width, height],
        );
        self.renderer.mark_texture_updated(ARENA_TEXTURE);
        self.record_ui(hud, view, surface, slot, &mut encoder)?;
        self.queue.submit([encoder.finish()]);
        Ok(self.ui.last_stats())
    }

    fn record_ui(
        &mut self,
        hud: &mut Hud,
        view: &wgpu::TextureView,
        surface: UiSurface,
        slot: usize,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<()> {
        let original = hud.list.commands()[slot].clone();
        let DrawCmd::RenderSlot { bounds, .. } = original else {
            return Err("invalid arena slot".into());
        };
        // Both the backdrop prefix and the final pass see the same scene at the authored slot.
        hud.list.commands_mut()[slot] = DrawCmd::ExternalTexture {
            bounds,
            texture: ARENA_TEXTURE,
            uv: UvRect::FULL,
            tint: Color::WHITE,
            paint: None,
        };
        let prepared = self.renderer.prepare_with_resolver(
            &mut self.ui,
            &self.queue,
            &hud.list,
            self.target,
            surface,
            &hud.text,
        );
        hud.list.commands_mut()[slot] = original;
        prepared?;
        let size = [view.texture().width(), view.texture().height()];
        self.renderer
            .prepare_layers(&mut self.ui, encoder, size, BackdropSource::Clear(CLEAR))?;
        let mut pass = begin(encoder, view, None, CLEAR);
        self.renderer
            .render_screen(&self.ui, &mut UiRenderPass::new(&mut pass, size))?;
        Ok(())
    }
}

fn begin<'encoder>(
    encoder: &'encoder mut wgpu::CommandEncoder,
    color: &wgpu::TextureView,
    depth: Option<&wgpu::TextureView>,
    clear: wgpu::Color,
) -> wgpu::RenderPass<'encoder> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("Cinder Vault"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: color,
            resolve_target: None,
            depth_slice: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(clear),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: depth.map(|depth| wgpu::RenderPassDepthStencilAttachment {
            view: depth,
            stencil_ops: None,
            depth_ops: Some(wgpu::Operations {
                load: wgpu::LoadOp::Clear(0.0),
                store: wgpu::StoreOp::Discard,
            }),
        }),
        ..Default::default()
    })
}

struct Arena {
    pipeline: wgpu::RenderPipeline,
    binding: wgpu::BindGroup,
    camera: wgpu::Buffer,
    vertices: wgpu::Buffer,
    vertex_count: u32,
}

impl Arena {
    fn new(device: &wgpu::Device, target: PassTargetKey) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("arena.wgsl"));
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Vault faceted mesh"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader, entry_point: Some("vs_main"), compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<Vertex>() as u64, step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x4],
                })],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: target.with_depth_write(true).depth_stencil(),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader, entry_point: Some("fs_main"), compilation_options: Default::default(),
                targets: &[Some(target.color_format().into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let camera = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Vault orbit camera"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: camera.as_entire_binding(),
            }],
        });
        let mesh = mesh::arena();
        let vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Vault world geometry"),
            contents: bytemuck::cast_slice(&mesh),
            usage: wgpu::BufferUsages::VERTEX,
        });
        Self {
            pipeline,
            binding,
            camera,
            vertices,
            vertex_count: mesh.len() as u32,
        }
    }

    fn record(&self, pass: &mut wgpu::RenderPass<'_>, [x, y, width, height]: [f32; 4]) {
        pass.set_viewport(x, y, width, height, 0.0, 1.0);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.binding, &[]);
        pass.set_vertex_buffer(0, self.vertices.slice(..));
        pass.draw(0..self.vertex_count, 0..1);
    }
}

#[cfg(test)]
#[test]
fn glass_samples_the_scene_in_authored_order() -> Result<()> {
    use fret_render::Rect;
    use fret_wgpu::Rgba8Readback;

    let adapter =
        pollster::block_on(wgpu::Instance::default().request_adapter(&Default::default()))
            .unwrap_or_else(|_| {
                let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
                desc.backends = wgpu::Backends::NOOP;
                desc.backend_options.noop = wgpu::NoopBackendOptions::enabled();
                pollster::block_on(wgpu::Instance::new(desc).request_adapter(&Default::default()))
                    .unwrap()
            });
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut hud = Hud::new()?;
    let mut gpu = Gpu::new(&adapter, format, &hud)?;
    let texture = |side, usage| {
        gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: side,
                height: side,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };
    let scene = texture(
        1,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    );
    gpu.queue.write_texture(
        scene.as_image_copy(),
        &[255, 0, 0, 255],
        Default::default(),
        scene.size(),
    );
    gpu.renderer.register_external_texture(
        ARENA_TEXTURE,
        ExternalTextureDesc::new(
            scene.create_view(&Default::default()),
            ColorTransfer::Linear,
            AlphaMode::Premultiplied,
            TextureSamplerDesc::LINEAR,
        ),
    )?;
    let green = Color::from_linear(0.0, 1.0, 0.0, 1.0);
    let blue = Color::from_linear(0.0, 0.0, 1.0, 1.0);
    let bounds = Rect::new(0.0, 0.0, 64.0, 64.0);
    hud.list
        .push_quad(bounds, green, Default::default(), 1.0, Default::default());
    let slot = DrawCmd::RenderSlot { id: SLOT, bounds };
    hud.list.push(slot.clone());
    hud.list.push(DrawCmd::BackdropBlur {
        bounds: Rect::new(16.0, 16.0, 32.0, 32.0),
        corners: Default::default(),
        radius: 4.0,
        opacity: 1.0,
        saturation: 1.0,
    });
    hud.list.push_quad(
        Rect::new(38.0, 18.0, 6.0, 6.0),
        blue,
        Default::default(),
        1.0,
        Default::default(),
    );

    let output = texture(
        64,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let surface = UiSurface::Offscreen {
        width: 64.0,
        height: 64.0,
        scale_factor: 1.0,
    };
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    gpu.record_ui(
        &mut hud,
        &output.create_view(&Default::default()),
        surface,
        1,
        &mut encoder,
    )?;
    assert_eq!(hud.list.commands()[1], slot);
    let stats = gpu.ui.last_stats();
    assert_eq!((stats.external_textures, stats.filter_pass_count), (1, 2));
    assert!(stats.backdrop_copy_bytes > 0);
    if adapter.get_info().backend == wgpu::Backend::Noop {
        gpu.queue.submit([encoder.finish()]);
    } else {
        let pixels = Rgba8Readback::new([64; 2], &gpu.device.limits())?.read(
            &gpu.device,
            &gpu.queue,
            encoder,
            &output,
        )?;
        let at = |x: usize, y: usize| &pixels[4 * (y * 64 + x)..][..4];
        assert_eq!(at(10, 10), [255, 0, 0, 255]);
        assert!(
            at(24, 24)[0] >= 254 && at(24, 24)[1] <= 1,
            "{:?}",
            at(24, 24)
        );
        assert_eq!(at(41, 21), [0, 0, 255, 255]);
    }
    Ok(())
}
