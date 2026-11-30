//! Paint-order backdrop captures and a linear, separable blur using the external texture shader.

use bytemuck::{Pod, Zeroable};
use rustc_hash::FxHashMap;
use wgpu::{LoadOp, TextureUsages as Usage, util::DeviceExt as _};

use super::layers::{LayerPass, PixelRegion, RecordTarget, attachment_extent, attachment_texture};
use super::pipeline::pipeline;
use super::{
    Bounds, ISOLATED_LAYER_TARGET, PassTargetKey, RenderError, TextureSamplerDesc, UiPassState,
    WgpuUiRenderer, ortho_projection,
};

/// The background below the first UI command, in the destination texture format.
/// It must match the initial contents of the destination supplied to the main UI pass.
#[derive(Debug, Clone, Copy)]
pub enum BackdropSource<'a> {
    Clear(wgpu::Color),
    /// An already encoded scene in a single-sampled 2D texture with `COPY_SRC`.
    /// Its extent and format must match the destination attachment.
    Copy(&'a wgpu::Texture),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct BackdropDraw {
    pub(super) sample_bounds: Bounds,
    sigma: f32,
    reductions: u32,
}

impl BackdropDraw {
    pub(super) fn new(bounds: Bounds, radius: f32, scale: f32) -> Self {
        let mut sigma = (0.5 * radius * scale).clamp(0.35, 256.0);
        let mut reductions = 0;
        while sigma > 4.0 {
            reductions += 1;
            sigma *= 0.5;
        }
        let padding = (3.0 * sigma.ceil() + 2.0) * (1 << reductions) as f32 / scale;
        Self {
            sample_bounds: Bounds {
                min: bounds.min.map(|value| value - padding),
                max: bounds.max.map(|value| value + padding),
            },
            sigma,
            reductions,
        }
    }

    fn capture(self, target: RecordTarget, scale: f32) -> CaptureKey {
        let stride = 1 << self.reductions;
        let PixelRegion { origin, size } = target.pixels;
        let offset = std::array::from_fn(|i| {
            let min = (self.sample_bounds.min[i] * scale).floor() as u32;
            (min / stride * stride)
                .saturating_sub(origin[i])
                .min(size[i] - 1)
        });
        let size = std::array::from_fn(|i| {
            let max = (self.sample_bounds.max[i] * scale).ceil() as u32;
            max.saturating_sub(origin[i]).clamp(offset[i] + 1, size[i]) - offset[i]
        });
        CaptureKey {
            region: PixelRegion {
                origin: offset,
                size,
            },
            format: target.key.color_format,
            decode_srgb: target.encoding() == 2,
            sigma: self.sigma,
            reductions: self.reductions,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct FilterParams {
    offset: [f32; 2],
    step: [f32; 2],
    decode_srgb: u32,
    white: f32,
    sigma: f32,
    padding: f32,
}

impl Default for FilterParams {
    fn default() -> Self {
        Self {
            white: 1.0,
            ..Self::zeroed()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CaptureKey {
    region: PixelRegion,
    format: wgpu::TextureFormat,
    decode_srgb: bool,
    sigma: f32,
    reductions: u32,
}

#[derive(Debug)]
struct FilterPass {
    texture: wgpu::Texture,
    binding: wgpu::BindGroup,
}

#[derive(Debug)]
struct Capture {
    key: CaptureKey,
    sharp: wgpu::Texture,
    passes: Vec<FilterPass>,
    composite: wgpu::BindGroup,
}

impl Capture {
    fn new(renderer: &WgpuUiRenderer, key: CaptureKey) -> Self {
        let mut extent = attachment_extent(key.region.size);
        let sharp = attachment_texture(
            renderer,
            "Fret backdrop snapshot",
            key.format,
            extent,
            Usage::COPY_DST | Usage::TEXTURE_BINDING,
        );
        let mut passes: Vec<FilterPass> = Vec::with_capacity(key.reductions as usize + 2);
        for i in 0..key.reductions + 2 {
            if i < key.reductions {
                extent.width = extent.width.div_ceil(2);
                extent.height = extent.height.div_ceil(2);
            }
            let texture = attachment_texture(
                renderer,
                "Fret backdrop filter",
                ISOLATED_LAYER_TARGET.color_format,
                extent,
                Usage::RENDER_ATTACHMENT | Usage::TEXTURE_BINDING,
            );
            let source = passes.last().map_or(&sharp, |pass| &pass.texture);
            let params = FilterParams {
                step: if i == key.reductions + 1 {
                    [0.0, 1.0]
                } else {
                    [1.0, 0.0]
                },
                decode_srgb: u32::from(i == 0 && key.decode_srgb),
                sigma: key.sigma,
                ..Default::default()
            };
            let binding = renderer.filter_binding(source, source, params);
            passes.push(FilterPass { texture, binding });
        }
        let composite = renderer.filter_binding(
            &sharp,
            &passes.last().expect("vertical blur").texture,
            FilterParams {
                offset: key.region.origin.map(|x| x as f32),
                step: [(1 << key.reductions) as f32; 2],
                decode_srgb: u32::from(key.decode_srgb),
                ..Default::default()
            },
        );
        Self {
            key,
            sharp,
            passes,
            composite,
        }
    }

    fn record(
        &self,
        renderer: &WgpuUiRenderer,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::Texture,
    ) {
        let mut copy = source.as_image_copy();
        [copy.origin.x, copy.origin.y] = self.key.region.origin;
        encoder.copy_texture_to_texture(copy, self.sharp.as_image_copy(), self.sharp.size());
        let pipelines = renderer
            .backdrop_pipelines
            .as_ref()
            .expect("backdrop pipelines");
        for (i, pass) in self.passes.iter().enumerate() {
            let pipeline = if i < self.key.reductions as usize {
                &pipelines.reduce
            } else {
                &pipelines.gaussian
            };
            record_filter(encoder, pipeline, &pass.texture, &pass.binding);
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct BackdropState {
    scratch: Option<wgpu::Texture>,
    captures: Vec<Option<Capture>>,
    attachment_size: Option<[u32; 2]>,
}

impl BackdropState {
    pub(super) fn resize(&mut self, count: usize) {
        self.captures.resize_with(count, || None);
        self.invalidate();
    }

    pub(super) fn invalidate(&mut self) {
        self.attachment_size = None;
    }

    pub(super) fn is_prepared_for(&self, attachment_size: [u32; 2]) -> bool {
        self.attachment_size == Some(attachment_size)
    }

    pub(super) fn count(&self) -> usize {
        self.captures.len()
    }

    pub(super) fn binding(&self, index: usize) -> &wgpu::BindGroup {
        &self.captures[index]
            .as_ref()
            .expect("prepared backdrop")
            .composite
    }

    pub(super) fn capture(
        &mut self,
        renderer: &WgpuUiRenderer,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::Texture,
        id: usize,
        draw: BackdropDraw,
        (target, scale): (RecordTarget, f32),
    ) {
        let key = draw.capture(target, scale);
        let slot = &mut self.captures[id];
        if slot.as_ref().is_none_or(|slot| slot.key != key) {
            *slot = Some(Capture::new(renderer, key));
        }
        slot.as_ref()
            .expect("allocated capture")
            .record(renderer, encoder, source);
    }
}

#[derive(Debug)]
pub(super) struct BackdropPipelines {
    layout: wgpu::BindGroupLayout,
    copy: wgpu::RenderPipeline,
    reduce: wgpu::RenderPipeline,
    gaussian: wgpu::RenderPipeline,
    composite: FxHashMap<PassTargetKey, wgpu::RenderPipeline>,
    scene_layer: FxHashMap<PassTargetKey, wgpu::RenderPipeline>,
}

impl BackdropPipelines {
    fn new(renderer: &WgpuUiRenderer) -> Self {
        let device = &renderer.device;
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Fret backdrop texture layout"),
            entries: &[
                texture(0),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                texture(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(size_of::<FilterParams>() as u64),
                    },
                    count: None,
                },
            ],
        });
        let post_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Fret backdrop filter layout"),
            bind_group_layouts: &[None, None, Some(&layout)],
            immediate_size: 0,
        });
        let post = |entry| {
            pipeline(
                device,
                &post_layout,
                renderer.shaders.external_shader(),
                "Fret backdrop filter",
                ISOLATED_LAYER_TARGET,
                "vs_filter",
                (entry, None),
            )
        };
        let (copy, reduce, gaussian) = (
            post("fs_scene_copy"),
            post("fs_reduce"),
            post("fs_gaussian"),
        );
        Self {
            layout,
            copy,
            reduce,
            gaussian,
            composite: FxHashMap::default(),
            scene_layer: FxHashMap::default(),
        }
    }

    pub(super) fn composite(&self, target: PassTargetKey) -> &wgpu::RenderPipeline {
        &self.composite[&target]
    }

    pub(super) fn scene_layer(&self, target: PassTargetKey) -> &wgpu::RenderPipeline {
        &self.scene_layer[&target]
    }
}

impl WgpuUiRenderer {
    pub(super) fn ensure_backdrop_pipelines(&mut self, target: PassTargetKey, has_layers: bool) {
        if self.backdrop_pipelines.is_none() {
            self.backdrop_pipelines = Some(Box::new(BackdropPipelines::new(self)));
        }
        let pipelines = self
            .backdrop_pipelines
            .as_mut()
            .expect("allocated backdrop pipelines");
        for key in std::iter::once(target).chain(has_layers.then_some(ISOLATED_LAYER_TARGET)) {
            pipelines.composite.entry(key).or_insert_with(|| {
                let layout = self
                    .device
                    .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some("Fret backdrop composite layout"),
                        bind_group_layouts: &[
                            Some(&self.uniform_layout),
                            Some(&self.instance_layout),
                            Some(&pipelines.layout),
                        ],
                        immediate_size: 0,
                    });
                pipeline(
                    &self.device,
                    &layout,
                    self.shaders.external_shader(),
                    "Fret backdrop replacement",
                    key,
                    "vs_main",
                    ("fs_backdrop", None),
                )
            });
            if has_layers {
                pipelines
                    .scene_layer
                    .entry(key)
                    .or_insert_with(|| self.shaders.scene_layer(&self.device, key));
            }
        }
    }

    fn filter_binding(
        &self,
        source: &wgpu::Texture,
        filtered: &wgpu::Texture,
        params: FilterParams,
    ) -> wgpu::BindGroup {
        let pipelines = self
            .backdrop_pipelines
            .as_ref()
            .expect("backdrop pipelines");
        let uniforms = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Fret backdrop filter parameters"),
                contents: bytemuck::bytes_of(&params),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Fret backdrop filter inputs"),
            layout: &pipelines.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(
                        &source.create_view(&Default::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(
                        &self.samplers[&TextureSamplerDesc::LINEAR],
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(
                        &filtered.create_view(&Default::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: uniforms.as_entire_binding(),
                },
            ],
        })
    }

    pub(super) fn prepare_root_backdrop(
        &self,
        state: &mut UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        size: [u32; 2],
        source: BackdropSource<'_>,
    ) -> Result<(), RenderError> {
        let frame = state.prepared.as_ref().expect("prepared backdrop");
        let key = frame.signature.target;
        if key.sample_count() != 1
            || key.depth_format.is_some()
            || !key
                .color_format
                .guaranteed_format_features(self.device.features())
                .flags
                .contains(wgpu::TextureFormatFeatureFlags::FILTERABLE)
        {
            return Err(RenderError::UnsupportedBackdropTarget);
        }
        let (width, height) = frame.signature.logical_size;
        let target = RecordTarget::root(state, frame, size, ortho_projection(width, height));
        let extent = attachment_extent(size);
        if let BackdropSource::Copy(texture) = source
            && (texture.dimension() != wgpu::TextureDimension::D2
                || texture.sample_count() != 1
                || texture.size() != extent
                || texture.format() != key.color_format
                || !texture.usage().contains(Usage::COPY_SRC))
        {
            return Err(RenderError::InvalidBackdropSource);
        }
        let scratch = &mut state.backdrop.as_mut().expect("backdrop state").scratch;
        if scratch
            .as_ref()
            .is_none_or(|texture| texture.format() != key.color_format || texture.size() != extent)
        {
            *scratch = Some(attachment_texture(
                self,
                "Fret backdrop capture",
                key.color_format,
                extent,
                Usage::RENDER_ATTACHMENT
                    | Usage::COPY_SRC
                    | Usage::COPY_DST
                    | Usage::TEXTURE_BINDING,
            ));
        }
        let texture = scratch.as_ref().expect("allocated capture").clone();
        let load = match source {
            BackdropSource::Clear(color) => LoadOp::Clear(color),
            BackdropSource::Copy(scene) => {
                encoder.copy_texture_to_texture(
                    scene.as_image_copy(),
                    texture.as_image_copy(),
                    extent,
                );
                LoadOp::Load
            }
        };
        self.record_captures(
            state,
            encoder,
            LayerPass::new(target, texture, load, 0..state.resources.len()),
        );
        state
            .backdrop
            .as_mut()
            .expect("backdrop state")
            .attachment_size = Some(size);
        Ok(())
    }

    pub(super) fn seed_layer(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        parent: &LayerPass,
        child: &LayerPass,
    ) {
        let binding = self.filter_binding(
            &parent.texture,
            &parent.texture,
            FilterParams {
                offset: std::array::from_fn(|i| {
                    (i64::from(child.target.pixels.origin[i])
                        - i64::from(parent.target.pixels.origin[i])) as f32
                }),
                decode_srgb: u32::from(parent.target.encoding() == 2),
                white: parent.target.white_scale(),
                ..Default::default()
            },
        );
        let pipelines = self
            .backdrop_pipelines
            .as_ref()
            .expect("backdrop pipelines");
        record_filter(encoder, &pipelines.copy, &child.texture, &binding);
    }
}

fn record_filter(
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::RenderPipeline,
    output: &wgpu::Texture,
    binding: &wgpu::BindGroup,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("Fret backdrop filter pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &output.create_view(&Default::default()),
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: LoadOp::Clear(wgpu::Color::TRANSPARENT),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(2, binding, &[]);
    pass.draw(0..4, 0..1);
}
