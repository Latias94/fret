use std::io::Cursor;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Instant;

use fret_data::asset::AssetBytes;
use fret_data::atlas::{AtlasPage, AtlasRect};
use fret_host::hot_reload::FsAssetProvider;
use fret_host::session::DeviceErrorState;
use fret_render::{ColorTransfer, MaterialId, TextureId, UiSurface};
use fret_wgpu::renderer::QUAD_SHADER_PRELUDE;
use fret_wgpu::{
    ExternalTextureDesc, FrameStats, MaterialDesc, PassTargetKey, TextureSamplerDesc, UiPassState,
    WgpuUiRenderer, upload_srgb_sprite,
};
use wgpu::naga;

use super::Result;
use super::hud::{Hud, SHADER, read_asset};

const MATERIAL_NAME: &str = "@hud/cooldown";
const GLOW_NAME: &str = "HOT_GLOW";
const GLOW_SELECT: &str = "select(HOT_GLOW, fret_material_payload_vec4(item, 0u).yzw, fret_material_payload_vec4(item, 1u).x > 0.5)";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShaderChange {
    Parameters,
    Pipeline,
}

pub(super) enum PreparedShader {
    Parameters {
        material: MaterialId,
        rgb: [f32; 3],
    },
    Pipeline {
        pipeline: wgpu::RenderPipeline,
        glow: Option<InstanceGlow>,
        source: String,
    },
}

impl PreparedShader {
    pub fn change(&self) -> ShaderChange {
        match self {
            Self::Parameters { .. } => ShaderChange::Parameters,
            Self::Pipeline { .. } => ShaderChange::Pipeline,
        }
    }
}

pub(super) struct InstanceGlow {
    code: String,
    rgb: [f32; 3],
}

pub(super) struct PreparedPage {
    texture: ExternalTextureDesc,
    page: AtlasPage,
    bytes: AssetBytes,
    frame: AtlasRect,
}

pub(super) struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub errors: Arc<DeviceErrorState>,
    renderer: WgpuUiRenderer,
    pass: UiPassState,
    target: PassTargetKey,
    clear: wgpu::Color,
    material_layout: wgpu::PipelineLayout,
    reusable_shader: Option<(MaterialId, String)>,
    shader_source: Option<String>,
    sprite_source: Option<(NonZeroU32, AtlasPage, AssetBytes, AtlasRect)>,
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
        let renderer = WgpuUiRenderer::new(&device, adapter)?;
        let mut pass = renderer.create_pass_state();
        let encoding = if color_format.is_srgb() {
            ColorTransfer::Linear
        } else {
            ColorTransfer::Srgb
        };
        pass.set_target_encoding(encoding);
        pass.set_glyph_display_transfer(ColorTransfer::Srgb);
        let material_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("HUD material layout"),
            bind_group_layouts: &[Some(renderer.material_layout())],
            immediate_size: 0,
        });
        Ok(Self {
            device,
            queue,
            errors: Arc::default(),
            renderer,
            pass,
            target: PassTargetKey::new(color_format),
            clear: clear_color(encoding),
            material_layout,
            reusable_shader: None,
            shader_source: None,
            sprite_source: None,
        })
    }

    pub fn observe_loss(&self, wake: impl Fn() + Send + 'static) {
        let errors = Arc::clone(&self.errors);
        self.device
            .set_device_lost_callback(move |reason, message| {
                errors.report_loss(reason, &message);
                if errors.is_lost() {
                    wake();
                }
            });
        self.device
            .on_uncaptured_error(Arc::new(|error| eprintln!("HUD GPU error ({error})")));
    }

    pub fn rebuild(&self, adapter: &wgpu::Adapter, format: wgpu::TextureFormat) -> Result<Self> {
        let mut gpu = Self::new(adapter, format)?;
        if let Some(source) = &self.shader_source {
            let shader = gpu.prepare_shader_source(source.clone())?;
            gpu.install_shader(shader);
        }
        if let Some((id, page, bytes, frame)) = &self.sprite_source {
            let sprite = gpu.prepare_page(page.clone(), bytes.clone(), *frame)?;
            gpu.install_page(*id, sprite)?;
        }
        Ok(gpu)
    }

    pub fn prepare_shader(&self, assets: &mut FsAssetProvider) -> Result<PreparedShader> {
        let bytes = read_asset(assets, SHADER)?;
        let source = format!(
            "{QUAD_SHADER_PRELUDE}\n{}",
            std::str::from_utf8(bytes.as_ref())?
        );
        self.prepare_shader_source(source)
    }

    fn prepare_shader_source(&self, source: String) -> Result<PreparedShader> {
        let glow = instance_glow(&source);
        if let (Some(glow), Some((material, code))) = (&glow, &self.reusable_shader)
            && *code == glow.code
        {
            return Ok(PreparedShader::Parameters {
                material: *material,
                rgb: glow.rgb,
            });
        }
        let pipeline = self.compile_shader(&source)?;
        Ok(PreparedShader::Pipeline {
            pipeline,
            glow,
            source,
        })
    }

    fn compile_shader(&self, source: &str) -> Result<wgpu::RenderPipeline> {
        let memory = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let internal = self.device.push_error_scope(wgpu::ErrorFilter::Internal);
        let validation = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = self
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(SHADER),
                source: wgpu::ShaderSource::Wgsl(source.into()),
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
                        format: self.target.color_format(),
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

    pub fn install_shader(&mut self, shader: PreparedShader) -> (MaterialId, Option<[f32; 3]>) {
        let (pipeline, glow) = match shader {
            PreparedShader::Parameters { material, rgb } => {
                return (material, Some(rgb));
            }
            PreparedShader::Pipeline {
                pipeline,
                glow,
                source,
            } => {
                self.shader_source = Some(source);
                (pipeline, glow)
            }
        };
        let material = self.renderer.register_material(
            MATERIAL_NAME,
            MaterialDesc {
                pipeline,
                target: self.target,
                shader_clipped: true,
                batchable: true,
                extra_layouts: [None; 3],
            },
        );
        match glow {
            Some(InstanceGlow { code, rgb }) => {
                self.reusable_shader = Some((material, code));
                (material, Some(rgb))
            }
            None => {
                self.reusable_shader = None;
                (material, None)
            }
        }
    }

    pub fn prepare_page(
        &self,
        page: AtlasPage,
        bytes: AssetBytes,
        frame: AtlasRect,
    ) -> Result<PreparedPage> {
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
        // Background-image sampling addresses the entire registered image.
        let stride = width as usize * 4;
        let start = frame.x as usize * 4;
        let end = start + frame.width as usize * 4;
        let region: Vec<_> = pixels
            .chunks_exact(stride)
            .skip(frame.y as usize)
            .take(frame.height as usize)
            .flat_map(|row| &row[start..end])
            .copied()
            .collect();
        let texture = upload_srgb_sprite(
            &self.device,
            &self.queue,
            Some("HUD panel atlas region"),
            [frame.width, frame.height],
            &[&region],
            TextureSamplerDesc::LINEAR,
        )?;
        Ok(PreparedPage {
            texture,
            page,
            bytes,
            frame,
        })
    }

    pub fn install_page(&mut self, id: NonZeroU32, page: PreparedPage) -> Result<()> {
        self.renderer
            .register_external_texture(TextureId(id.get()), page.texture)?;
        self.sprite_source = Some((id, page.page, page.bytes, page.frame));
        Ok(())
    }

    pub fn draw(
        &mut self,
        hud: &mut Hud,
        view: &wgpu::TextureView,
        surface: UiSurface,
        now: Instant,
    ) -> Result<FrameStats> {
        hud.extract(surface, now)?;
        let stats = if hud
            .inspector()
            .is_some_and(fret_devtools::DevTools::wants_batch_trace)
        {
            let (stats, trace) = self.renderer.prepare_with_trace(
                &mut self.pass,
                &self.queue,
                &hud.list,
                self.target,
                surface,
                &hud.text,
            )?;
            hud.set_batch_trace(trace);
            stats
        } else {
            self.renderer.prepare_with_resolver(
                &mut self.pass,
                &self.queue,
                &hud.list,
                self.target,
                surface,
                &hud.text,
            )?
        };
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let size = [view.texture().width(), view.texture().height()];
        self.renderer.prepare_layers(
            &mut self.pass,
            &mut encoder,
            size,
            fret_wgpu::BackdropSource::Clear(self.clear),
        )?;
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(self.clear),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.renderer.render_screen(
                &self.pass,
                &mut fret_wgpu::UiRenderPass::new(&mut pass, size),
            )?;
        }
        self.queue.submit([encoder.finish()]);
        Ok(stats)
    }
}

fn clear_color(encoding: ColorTransfer) -> wgpu::Color {
    let mut rgb = [0.004_f64, 0.009, 0.017];
    if encoding == ColorTransfer::Srgb {
        rgb = rgb.map(|value| 1.055 * value.powf(1.0 / 2.4) - 0.055);
    }
    let [r, g, b] = rgb;
    wgpu::Color { r, g, b, a: 1.0 }
}

#[cfg(test)]
#[test]
fn software_srgb_clear_matches_the_hardware_srgb_display_bytes() {
    let clear = clear_color(ColorTransfer::Srgb);
    assert_eq!(
        [clear.r, clear.g, clear.b].map(|channel| (channel * 255.0).round() as u8),
        [13, 24, 35]
    );
    let clear = clear_color(ColorTransfer::Linear);
    assert_eq!([clear.r, clear.g, clear.b], [0.004, 0.009, 0.017]);
}

fn instance_glow(source: &str) -> Option<InstanceGlow> {
    use naga::valid::{Capabilities, ValidationFlags, Validator};
    use naga::{Expression, Literal, Scalar, TypeInner, VectorSize};

    // The constant must appear only in its declaration and the opt-in expression.
    if !source.contains(GLOW_SELECT) || source.matches(GLOW_NAME).count() != 2 {
        return None;
    }
    let module = naga::front::wgsl::parse_str(source).ok()?;
    let (handle, constant) = module
        .constants
        .iter()
        .find(|(_, c)| c.name.as_deref() == Some(GLOW_NAME))?;
    if !matches!(
        module.types[constant.ty].inner,
        TypeInner::Vector {
            size: VectorSize::Tri,
            scalar: Scalar::F32
        }
    ) {
        return None;
    }
    let components = match &module.global_expressions[constant.init] {
        Expression::Compose { components, .. } => components.as_slice().try_into().ok()?,
        Expression::Splat { value, .. } => [*value; 3],
        _ => return None,
    };
    let [Some(r), Some(g), Some(b)] =
        components.map(|component| match module.global_expressions[component] {
            Expression::Literal(Literal::F32(value)) if value.is_finite() => Some(value),
            _ => None,
        })
    else {
        return None;
    };

    Validator::new(ValidationFlags::all(), Capabilities::default())
        .validate(&module)
        .ok()?;
    let declaration = module.constants.get_span(handle).to_range()?;
    let mut code = source.to_owned();
    code.replace_range(declaration, "");
    Some(InstanceGlow {
        code,
        rgb: [r, g, b],
    })
}
