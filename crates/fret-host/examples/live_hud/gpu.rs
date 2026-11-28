use std::io::Cursor;
use std::time::Instant;

use fret_host::hot_reload::{AtlasPage, FsAssetProvider};
use fret_render::{AlphaMode, ColorTransfer, MaterialId, TextureId, UiSurface};
use fret_wgpu::atlas::FontSource;
use fret_wgpu::renderer::QUAD_SHADER_PRELUDE;
use fret_wgpu::{
    ExternalTextureDesc, FrameStats, MaterialDesc, PassTargetKey, UiPassState, WgpuUiRenderer,
    ortho_projection,
};

use super::Result;
use super::hud::{Hud, SHADER, read_asset};

const MATERIAL_NAME: &str = "@hud/cooldown";

pub(super) struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    renderer: WgpuUiRenderer,
    pass: UiPassState,
    target: PassTargetKey,
    material_layout: wgpu::PipelineLayout,
}

pub(super) fn adapter(
    instance: &wgpu::Instance,
    surface: Option<&wgpu::Surface<'_>>,
) -> Result<wgpu::Adapter> {
    Ok(pollster::block_on(instance.request_adapter(
        &wgpu::RequestAdapterOptions {
            compatible_surface: surface,
            ..Default::default()
        },
    ))?)
}

impl Gpu {
    pub fn new(adapter: &wgpu::Adapter, color_format: wgpu::TextureFormat) -> Result<Self> {
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
        let renderer = WgpuUiRenderer::new(&device);
        let pass = renderer.create_pass_state();
        let material_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("HUD material layout"),
            bind_group_layouts: &renderer.material_layouts().map(Some),
            immediate_size: 0,
        });
        Ok(Self {
            device,
            queue,
            renderer,
            pass,
            target: PassTargetKey {
                color_format,
                depth_format: None,
                sample_count: 1,
            },
            material_layout,
        })
    }

    pub fn compile_shader(&self, assets: &mut FsAssetProvider) -> Result<wgpu::RenderPipeline> {
        let bytes = read_asset(assets, SHADER)?;
        let source = std::str::from_utf8(bytes.as_ref())?;
        let memory = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let internal = self.device.push_error_scope(wgpu::ErrorFilter::Internal);
        let validation = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = self
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(SHADER),
                source: wgpu::ShaderSource::Wgsl(format!("{QUAD_SHADER_PRELUDE}\n{source}").into()),
            });
        let pipeline = self
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(SHADER),
                layout: Some(&self.material_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: self.target.color_format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            });
        let validation = pollster::block_on(validation.pop());
        let internal = pollster::block_on(internal.pop());
        let memory = pollster::block_on(memory.pop());
        if let Some(error) = validation.or(internal).or(memory) {
            return Err(error.into());
        }
        Ok(pipeline)
    }

    pub fn install_shader(&mut self, pipeline: wgpu::RenderPipeline) -> MaterialId {
        self.renderer.register_material(
            MATERIAL_NAME,
            MaterialDesc {
                pipeline,
                target: self.target,
                shader_clipped: true,
                batchable: true,
                extra_layout: None,
            },
        )
    }

    pub fn load_page(
        &self,
        assets: &mut FsAssetProvider,
        page: &AtlasPage,
    ) -> Result<wgpu::TextureView> {
        let bytes = read_asset(assets, page.image.as_str())?;
        let mut decoder = png::Decoder::new(Cursor::new(bytes.as_ref()));
        decoder.set_transformations(
            png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
        );
        let mut reader = decoder.read_info()?;
        let [width, height] = page.size;
        let max = self.device.limits().max_texture_dimension_2d;
        if reader.info().size() != (width, height) || width > max || height > max {
            return Err(format!(
                "{} dimensions must match the atlas page and fit the device",
                page.image
            )
            .into());
        }
        let capacity = reader
            .output_buffer_size()
            .ok_or("atlas pixel buffer is too large")?;
        let mut pixels = vec![0; capacity];
        let info = reader.next_frame(&mut pixels)?;
        if info.color_type != png::ColorType::Rgba || (info.width, info.height) != (width, height) {
            return Err(format!(
                "{} must contain a full-size RGB or RGBA PNG frame",
                page.image
            )
            .into());
        }
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("HUD atlas page"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            texture.as_image_copy(),
            &pixels[..info.buffer_size()],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: None,
            },
            texture.size(),
        );
        Ok(texture.create_view(&Default::default()))
    }

    pub fn install_page(&mut self, id: TextureId, view: wgpu::TextureView) {
        self.renderer.register_external_texture(
            id,
            ExternalTextureDesc {
                view,
                transfer: ColorTransfer::Linear,
                alpha: AlphaMode::Straight,
                filter: wgpu::FilterMode::Linear,
                owner: None,
            },
        );
    }

    pub fn clear_glyphs(&mut self) {
        self.renderer.clear_glyph_atlas();
    }

    pub fn draw(
        &mut self,
        hud: &mut Hud,
        view: &wgpu::TextureView,
        surface: UiSurface,
        now: Instant,
    ) -> Result<FrameStats> {
        hud.extract(surface, now)?;
        let stats = self.renderer.prepare_with_fonts(
            &mut self.pass,
            &self.queue,
            &hud.list,
            self.target,
            surface,
            |id| {
                hud.text.font(id).map(|font| FontSource {
                    data: font.face.data.data(),
                    index: font.face.index,
                    normalized_coords: &font.normalized_coords,
                    embolden: font.synthesis.embolden(),
                    skew_degrees: font.synthesis.skew(),
                })
            },
        )?;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.004,
                            g: 0.009,
                            b: 0.017,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            let (width, height) = surface.logical_size();
            self.renderer
                .render(&self.pass, &mut pass, ortho_projection(width, height));
        }
        self.queue.submit([encoder.finish()]);
        Ok(stats)
    }
}
