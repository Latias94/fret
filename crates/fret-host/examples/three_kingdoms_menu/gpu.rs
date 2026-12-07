//! GPU rendering pipeline for `three_kingdoms_menu`:
//! executes `stage.wgsl` inside Fret's `render_slot` (`STAGE_SLOT`) and composites
//! all crisp declarative `.fret` UI + RGBA sprites in a single render pass.

use std::path::Path;

use fret_render::UiSurface;
use fret_wgpu::{
    BackdropSource, FrameStats, PassTargetKey, TextureSamplerDesc, UiPassState, UiRenderPass,
    WgpuUiRenderer, upload_srgb_sprite,
};

use super::state::{Result, STAGE_SLOT, Showcase, StageUniforms};

const CLEAR: wgpu::Color = wgpu::Color {
    r: 0.05,
    g: 0.03,
    b: 0.06,
    a: 1.0,
};

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct RawStageUniforms {
    resolution_time: [f32; 4],
    transition: [f32; 4],
    impact: [f32; 4],
    accent: [f32; 4],
}

impl From<StageUniforms> for RawStageUniforms {
    fn from(u: StageUniforms) -> Self {
        Self {
            resolution_time: u.resolution_time,
            transition: u.transition,
            impact: u.impact,
            accent: u.accent,
        }
    }
}

pub struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    renderer: WgpuUiRenderer,
    ui: UiPassState,
    target: PassTargetKey,
    stage: StagePipeline,
}

impl Gpu {
    pub fn new(
        adapter: &wgpu::Adapter,
        format: wgpu::TextureFormat,
        app: &Showcase,
    ) -> Result<Self> {
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
        let mut renderer = WgpuUiRenderer::new(&device, adapter)?;
        for sprite in &app.sprites {
            let texture = upload_srgb_sprite(
                &device,
                &queue,
                Some("Three Kingdoms sprite"),
                sprite.size,
                &[&sprite.rgba],
                TextureSamplerDesc::LINEAR,
            )?;
            renderer.register_external_texture(sprite.id, texture)?;
        }
        let ui = renderer.create_pass_state();
        let target = PassTargetKey::new(format);
        let stage = StagePipeline::new(&device, target);
        Ok(Self {
            device,
            queue,
            renderer,
            ui,
            target,
            stage,
        })
    }

    pub fn draw(
        &mut self,
        app: &Showcase,
        view: &wgpu::TextureView,
        surface: UiSurface,
    ) -> Result<FrameStats> {
        let size = [view.texture().width(), view.texture().height()];
        let uniforms: RawStageUniforms = app.stage_uniforms(size).into();
        self.queue
            .write_buffer(&self.stage.uniforms, 0, bytemuck::bytes_of(&uniforms));

        let stats = self.renderer.prepare_with_resolver(
            &mut self.ui,
            &self.queue,
            &app.list,
            self.target,
            surface,
            &app.text,
        )?;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.renderer.prepare_layers(
            &mut self.ui,
            &mut encoder,
            size,
            BackdropSource::Clear(CLEAR),
        )?;
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Three Kingdoms P5R Menu Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(CLEAR),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            let viewport = [0.0, 0.0, size[0] as f32, size[1] as f32];
            self.renderer.render_screen_with_slots(
                &self.ui,
                &mut UiRenderPass::new(&mut pass, size),
                |slot, pass| {
                    if slot.id == STAGE_SLOT {
                        self.stage.record(pass, viewport);
                    }
                },
            )?;
        }
        self.queue.submit([encoder.finish()]);
        Ok(stats)
    }

    /// Headless real-GPU offscreen capture to PNG for automated & visual QA on headless hosts.
    pub fn render_to_png(
        &mut self,
        app: &Showcase,
        size: [u32; 2],
        scale: f32,
        out_path: &Path,
    ) -> Result<()> {
        let format = self.target.color_format();
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Three Kingdoms headless capture"),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let surface = UiSurface::Offscreen {
            width: size[0] as f32 / scale,
            height: size[1] as f32 / scale,
            scale_factor: scale,
        };
        let _ = self.draw(app, &view, surface)?;

        let bytes_per_row = (size[0] * 4).div_ceil(256) * 256;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Three Kingdoms capture readback"),
            size: (bytes_per_row * size[1]) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(size[1]),
                },
            },
            wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit([encoder.finish()]);

        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv()??;

        let mapped = slice.get_mapped_range()?;
        let mut pixels = Vec::with_capacity((size[0] * size[1] * 4) as usize);
        let bgra = matches!(
            format,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
        );
        for row in 0..size[1] as usize {
            let start = row * bytes_per_row as usize;
            let row_bytes = &mapped[start..start + (size[0] as usize * 4)];
            if bgra {
                for px in row_bytes.as_chunks::<4>().0 {
                    pixels.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
                }
            } else {
                pixels.extend_from_slice(row_bytes);
            }
        }
        drop(mapped);
        readback.unmap();

        let file = std::fs::File::create(out_path)?;
        let mut encoder_png = png::Encoder::new(std::io::BufWriter::new(file), size[0], size[1]);
        encoder_png.set_color(png::ColorType::Rgba);
        encoder_png.set_depth(png::BitDepth::Eight);
        let mut writer = encoder_png.write_header()?;
        writer.write_image_data(&pixels)?;
        Ok(())
    }
}

struct StagePipeline {
    pipeline: wgpu::RenderPipeline,
    binding: wgpu::BindGroup,
    uniforms: wgpu::Buffer,
}

impl StagePipeline {
    fn new(device: &wgpu::Device, target: PassTargetKey) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("stage.wgsl"));
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Three Kingdoms Stage Shader"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(target.color_format().into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Three Kingdoms stage uniforms"),
            size: size_of::<RawStageUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Three Kingdoms stage binding"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniforms.as_entire_binding(),
            }],
        });
        Self {
            pipeline,
            binding,
            uniforms,
        }
    }

    fn record<'pass>(&'pass self, pass: &mut wgpu::RenderPass<'pass>, viewport: [f32; 4]) {
        pass.set_viewport(viewport[0], viewport[1], viewport[2], viewport[3], 0.0, 1.0);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.binding, &[]);
        pass.draw(0..3, 0..1);
    }
}
