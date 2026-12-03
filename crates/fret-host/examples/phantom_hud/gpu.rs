//! Caller-owned GPU resources. The main pass executes the world draw at Fret's slot.

use fret_render::UiSurface;
use fret_wgpu::{
    BackdropSource, FrameStats, PassTargetKey, TextureSamplerDesc, UiPassState, UiRenderPass,
    WgpuUiRenderer, upload_srgb_sprite,
};
use wgpu::util::DeviceExt;

use super::{
    hud::{Hud, Result, SLOT},
    mesh::{self, Vertex},
};

const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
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
    backdrop: Option<wgpu::Texture>,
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
        let target = PassTargetKey::new(format)
            .with_depth_format(DEPTH)
            .with_depth_compare(wgpu::CompareFunction::GreaterEqual);
        let arena = Arena::new(&device, target);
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
        hud: &Hud,
        view: &wgpu::TextureView,
        surface: UiSurface,
    ) -> Result<FrameStats> {
        let size = [view.texture().width(), view.texture().height()];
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
                backdrop: None,
            });
        }
        let attachments = self
            .attachments
            .as_mut()
            .ok_or("missing render attachments")?;
        let slot = hud
            .tree
            .visual_bounds(hud.arena)
            .ok_or("arena slot is missing")?;
        let scale = surface.scale_factor();
        let [x, y, width, height] = [slot.x, slot.y, slot.width, slot.height].map(|n| n * scale);
        let viewport = [
            x,
            y,
            width.min(size[0] as f32 - x),
            height.min(size[1] as f32 - y),
        ];
        let (sin, cos) = hud.yaw.sin_cos();
        self.queue.write_buffer(
            &self.arena.camera,
            0,
            bytemuck::bytes_of(&[cos, sin, width / height, 0.0]),
        );
        let stats = self.renderer.prepare_with_resolver(
            &mut self.ui,
            &self.queue,
            &hud.list,
            self.target,
            surface,
            &hud.text,
        )?;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let source = if hud.cutin_active() {
            // Fret's backdrop prepass replays its own prefix and skips slots. Seed it with
            // the same world color so the cut-in frosts the arena underneath its mask.
            let texture = attachments.backdrop.get_or_insert_with(|| {
                self.device.create_texture(&descriptor(
                    "Vault backdrop source",
                    self.target.color_format(),
                    wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                ))
            });
            let view = texture.create_view(&Default::default());
            self.arena.record(
                &mut begin(&mut encoder, &view, &attachments.depth),
                viewport,
            );
            BackdropSource::Copy(texture)
        } else {
            BackdropSource::Clear(CLEAR)
        };
        self.renderer
            .prepare_layers(&mut self.ui, &mut encoder, size, source)?;
        {
            let mut pass = begin(&mut encoder, view, &attachments.depth);
            self.renderer.render_screen_with_slots(
                &self.ui,
                &mut UiRenderPass::new(&mut pass, size),
                |slot, pass| {
                    if slot.id == SLOT {
                        self.arena.record(pass, viewport);
                    }
                },
            )?;
        }
        self.queue.submit([encoder.finish()]);
        Ok(stats)
    }
}

fn begin<'encoder>(
    encoder: &'encoder mut wgpu::CommandEncoder,
    color: &wgpu::TextureView,
    depth: &wgpu::TextureView,
) -> wgpu::RenderPass<'encoder> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("Cinder Vault"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: color,
            resolve_target: None,
            depth_slice: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(CLEAR),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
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
