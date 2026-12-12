//! Paint-order backdrop captures and a linear, separable blur using the external texture shader.

use std::sync::{Arc, Mutex, PoisonError};

use bytemuck::{Pod, Zeroable};
use fret_render::{BlendMode, MaterialId};
use rustc_hash::FxHashMap;
use wgpu::{LoadOp, TextureUsages as Usage};

use super::admission::AttachmentBudget;
use super::layers::{
    LayerPass, PixelRegion, RecordTarget, attachment_extent, attachment_texture, texture_bytes,
};
use super::pipeline::{LayerBlendPipelines, pipeline};
use super::record::{CaptureSlots, screen_projection};
use super::{
    Bounds, Geometry, Material, PassTargetKey, Pipeline, RenderError, ResourceRevisions,
    TextureSamplerDesc, UiPassState, WgpuUiRenderer, bucket_extent,
};
use crate::StagingRing;

const FILTER_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
pub(super) const ROOT_CAPTURE_USAGE: Usage = Usage::RENDER_ATTACHMENT
    .union(Usage::COPY_SRC)
    .union(Usage::COPY_DST)
    .union(Usage::TEXTURE_BINDING);

/// The background below the first UI command, in the destination texture format.
/// It must match the initial contents of the destination supplied to the main UI pass.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum BackdropSource<'a> {
    /// The color used to clear the destination attachment.
    Clear(wgpu::Color),
    /// Resolved scene color in a single-sampled 2D texture with `COPY_SRC`.
    /// Its extent and stored color encoding must match the destination attachment. The
    /// underlying texture format can differ by an sRGB suffix when rendering through a view.
    Copy(&'a wgpu::Texture),
}

impl PassTargetKey {
    /// The single-sample, depthless target used for root backdrop prefix replay.
    pub fn backdrop_prefix(self) -> Self {
        Self::new(self.color_format()).with_cull_mode(self.cull_mode())
    }
}

pub(super) struct CaptureUploads<'a> {
    pub(super) queue: Option<wgpu::Queue>,
    pub(super) ring: Option<&'a mut StagingRing>,
}

impl CaptureUploads<'_> {
    fn write(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        buffer: &wgpu::Buffer,
        bytes: &[u8],
    ) -> Result<bool, RenderError> {
        if let Some(ring) = &mut self.ring {
            ring.copy_buffer(encoder, buffer, 0, bytes)?;
            Ok(true)
        } else if let Some(queue) = &self.queue {
            queue.write_buffer(buffer, 0, bytes);
            Ok(false)
        } else {
            Err(RenderError::RingUploadRequired)
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct BackdropDraw {
    pub(super) sample_bounds: Bounds,
    pub(super) scope: u32,
    sigma: f32,
    reductions: u32,
    saturation: f32,
}

impl BackdropDraw {
    pub(super) fn new(bounds: Bounds, radius: f32, scale: f32, saturation: f32) -> Self {
        let mut sigma = (0.5 * radius * scale).clamp(0.35, 256.0);
        let mut reductions = 0;
        while sigma > 4.0 {
            reductions += 1;
            sigma *= 0.5;
        }
        let padding = (3.0 * sigma.ceil() + 2.0) * (1 << reductions) as f32 / scale;
        Self {
            scope: 0,
            sample_bounds: Bounds {
                min: bounds.min.map(|value| value - padding),
                max: bounds.max.map(|value| value + padding),
            },
            sigma,
            reductions,
            saturation: if saturation.is_finite() {
                saturation.max(0.0)
            } else {
                1.0
            },
        }
    }

    fn capture(self, target: RecordTarget, scale: f32) -> CaptureKey {
        CaptureKey {
            region: self.capture_region(target.pixels, scale),
            format: target.key.color_format(),
            decode_srgb: target.encoding() == 2,
            white: target.white_scale(),
            sigma: self.sigma,
            reductions: self.reductions,
            saturation: self.saturation,
        }
    }

    fn capture_region(self, pixels: PixelRegion, scale: f32) -> PixelRegion {
        let stride = 1 << self.reductions;
        let PixelRegion { origin, size } = pixels;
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
        PixelRegion {
            origin: offset,
            size,
        }
    }

    pub(super) fn reserve(
        self,
        budget: &mut AttachmentBudget,
        retained: Option<&BackdropState>,
        id: usize,
        pixels: PixelRegion,
        scale: f32,
    ) -> Result<(), RenderError> {
        let size = self.capture_region(pixels, scale).size;
        super::GpuAdmissionResource::AttachmentDimension
            .check(u64::from(size[0].max(size[1])), budget.max_dimension)?;
        let mut extent = capture_extent(size, retained, id, budget.max_dimension);
        budget.reserve([extent.width, extent.height], 1)?;
        for _ in 0..self.reductions {
            extent = reduced_extent(extent);
            budget.reserve([extent.width, extent.height], 1)?;
        }
        budget.reserve([extent.width, extent.height], 2)
    }

    pub(super) fn filter_work(
        self,
        pixels: PixelRegion,
        scale: f32,
        composite_samples: u64,
        (retained, id, limit): (Option<&BackdropState>, usize, u32),
    ) -> (u64, u64) {
        let mut size = self.capture_region(pixels, scale).size;
        let area = |[width, height]: [u32; 2]| u64::from(width) * u64::from(height);
        let mut backing = capture_extent(size, retained, id, limit);
        let mut work = area(size).saturating_mul(2 + composite_samples);
        for _ in 0..self.reductions {
            size = size.map(|side| side.div_ceil(2));
            backing = reduced_extent(backing);
            work = work.saturating_add(area([backing.width, backing.height]) + area(size) * 5);
        }
        let reads_writes = 2 * (3.0 * self.sigma).ceil() as u64 + 2;
        work = work.saturating_add(
            2 * (area([backing.width, backing.height]) + area(size) * reads_writes),
        );
        (u64::from(self.reductions) + 2, work)
    }
}

fn capture_extent(
    size: [u32; 2],
    retained: Option<&BackdropState>,
    id: usize,
    limit: u32,
) -> wgpu::Extent3d {
    let previous = retained
        .and_then(|state| state.captures.get(id))
        .and_then(Option::as_ref)
        .map(|capture| capture.sharp.size());
    bucket_extent(size, previous, limit)
}

fn reduced_extent(mut extent: wgpu::Extent3d) -> wgpu::Extent3d {
    extent.width = extent.width.div_ceil(2);
    extent.height = extent.height.div_ceil(2);
    extent
}

#[cfg(test)]
#[test]
fn fractional_offscreen_bounds_keep_their_subpixel_backdrop_padding() {
    let visible = Bounds {
        min: [14.25, 8.75],
        max: [46.25, 30.25],
    };
    let scale = 1.5;
    let draw = BackdropDraw::new(visible, 4.0, scale, 1.0);
    assert_eq!((draw.sigma, draw.reductions), (3.0, 0));
    for axis in 0..2 {
        let before = (visible.min[axis] - draw.sample_bounds.min[axis]) * scale;
        let after = (draw.sample_bounds.max[axis] - visible.max[axis]) * scale;
        assert!((before - 11.0).abs() < 1e-5 && (after - 11.0).abs() < 1e-5);
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
struct FilterParams {
    offset: [f32; 2],
    step: [f32; 2],
    decode_srgb: u32,
    white: f32,
    sigma: f32,
    saturation: f32,
    extent: [u32; 2],
}

impl Default for FilterParams {
    fn default() -> Self {
        Self {
            white: 1.0,
            saturation: 1.0,
            ..Self::zeroed()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CaptureKey {
    region: PixelRegion,
    format: wgpu::TextureFormat,
    decode_srgb: bool,
    white: f32,
    sigma: f32,
    reductions: u32,
    saturation: f32,
}

#[derive(Debug)]
pub(super) struct FilterBinding {
    pub(super) group: wgpu::BindGroup,
    pub(super) pin: Arc<()>,
    uniform: wgpu::Buffer,
    params: FilterParams,
    valid: bool,
    pending: bool,
}

#[derive(Debug)]
struct FilterBindings {
    source: wgpu::TextureView,
    filtered: wgpu::TextureView,
    slots: Vec<FilterBinding>,
    current: usize,
}

impl FilterBindings {
    fn new(source: &wgpu::TextureView, filtered: &wgpu::TextureView) -> Self {
        Self {
            source: source.clone(),
            filtered: filtered.clone(),
            slots: Vec::new(),
            current: 0,
        }
    }

    fn current(&self) -> &FilterBinding {
        &self.slots[self.current]
    }

    fn update(
        &mut self,
        renderer: &WgpuUiRenderer,
        (encoder, uploads): (&mut wgpu::CommandEncoder, &mut CaptureUploads<'_>),
        params: FilterParams,
    ) -> Result<&FilterBinding, RenderError> {
        self.current = if let Some(index) = self
            .slots
            .iter()
            .position(|slot| slot.valid && slot.params == params)
        {
            index
        } else {
            // Queue writes precede the submitted commands. Recorded draws keep their slots
            // pinned until completion, and draws with identical parameters can share a slot.
            let index = if let Some(index) = self
                .slots
                .iter()
                .position(|slot| Arc::strong_count(&slot.pin) == 1)
            {
                index
            } else {
                self.slots
                    .push(renderer.filter_binding(&self.source, &self.filtered, params));
                self.slots.len() - 1
            };
            let slot = &mut self.slots[index];
            slot.valid = false;
            slot.pending = uploads.write(encoder, &slot.uniform, bytemuck::bytes_of(&params))?;
            slot.params = params;
            slot.valid = true;
            index
        };
        Ok(self.current())
    }

    fn resolve_uploads(&mut self, submitted: bool) {
        for slot in &mut self.slots {
            if std::mem::take(&mut slot.pending) {
                slot.valid = submitted;
            }
        }
    }
}

#[derive(Debug)]
struct FilterPass {
    view: wgpu::TextureView,
    bindings: FilterBindings,
}

#[derive(Debug)]
struct Capture {
    sharp: wgpu::Texture,
    passes: Vec<FilterPass>,
    composite: FilterBindings,
}

impl Capture {
    fn new(renderer: &WgpuUiRenderer, key: CaptureKey, mut extent: wgpu::Extent3d) -> Self {
        let sharp = attachment_texture(
            renderer,
            "Fret backdrop snapshot",
            key.format,
            extent,
            Usage::COPY_DST | Usage::TEXTURE_BINDING,
        );
        let sharp_view = sharp.create_view(&Default::default());
        let mut passes: Vec<FilterPass> = Vec::with_capacity(key.reductions as usize + 2);
        for index in 0..key.reductions + 2 {
            if index < key.reductions {
                extent = reduced_extent(extent);
            }
            let view = attachment_texture(
                renderer,
                "Fret backdrop filter",
                FILTER_FORMAT,
                extent,
                Usage::RENDER_ATTACHMENT | Usage::TEXTURE_BINDING,
            )
            .create_view(&Default::default());
            let source = passes.last().map_or(&sharp_view, |pass| &pass.view);
            let bindings = FilterBindings::new(source, source);
            passes.push(FilterPass { view, bindings });
        }
        let composite =
            FilterBindings::new(&sharp_view, &passes.last().expect("vertical blur").view);
        Self {
            sharp,
            passes,
            composite,
        }
    }

    fn record(
        &mut self,
        renderer: &WgpuUiRenderer,
        encoder: &mut wgpu::CommandEncoder,
        (source, uploads): (&wgpu::Texture, &mut CaptureUploads<'_>),
        key: CaptureKey,
        pins: &mut Vec<Arc<()>>,
    ) -> Result<(), RenderError> {
        let mut copy = source.as_image_copy();
        [copy.origin.x, copy.origin.y] = key.region.origin;
        encoder.copy_texture_to_texture(
            copy,
            self.sharp.as_image_copy(),
            attachment_extent(key.region.size),
        );
        let pipelines = renderer
            .backdrop_pipelines
            .as_ref()
            .expect("backdrop pipelines");
        let mut extent = key.region.size;
        for (index, pass) in self.passes.iter_mut().enumerate() {
            let binding = pass.bindings.update(
                renderer,
                (encoder, uploads),
                FilterParams {
                    step: if index == key.reductions as usize + 1 {
                        [0.0, 1.0]
                    } else {
                        [1.0, 0.0]
                    },
                    decode_srgb: u32::from(index == 0 && key.decode_srgb),
                    white: key.white,
                    sigma: key.sigma,
                    extent,
                    ..FilterParams::default()
                },
            )?;
            let pipeline = if index < key.reductions as usize {
                extent = extent.map(|side| side.div_ceil(2));
                &pipelines.reduce
            } else {
                &pipelines.gaussian
            };
            record_filter(encoder, pipeline, &pass.view, binding, extent, pins);
        }
        self.composite.update(
            renderer,
            (encoder, uploads),
            FilterParams {
                offset: key.region.origin.map(|value| value as f32),
                step: [(1 << key.reductions) as f32; 2],
                decode_srgb: u32::from(key.decode_srgb),
                white: key.white,
                saturation: key.saturation,
                extent: key.region.size,
                ..FilterParams::default()
            },
        )?;
        Ok(())
    }
}

#[derive(Debug)]
struct Seed {
    bindings: FilterBindings,
    used: bool,
}

#[derive(Debug, Default)]
pub(super) struct BackdropState {
    reads_root: bool,
    scratch: Option<wgpu::TextureView>,
    prefix_pin: Option<Arc<()>>,
    pub(super) prefix_materials: FxHashMap<usize, Arc<Material>>,
    seeds: FxHashMap<usize, Seed>,
    captures: Vec<Option<Capture>>,
    active_count: usize,
    prepass_pins: Vec<Arc<()>>,
    recycled_pins: Arc<Mutex<Vec<Arc<()>>>>,
    parents: Vec<(LayerPass, usize)>,
    prepared_region: Option<([u32; 2], [u32; 4])>,
}

impl BackdropState {
    pub(super) fn reads_root(&self) -> bool {
        self.reads_root
    }

    pub(super) fn resolve_uploads(&mut self, submitted: bool) {
        for capture in self.captures.iter_mut().flatten() {
            for pass in &mut capture.passes {
                pass.bindings.resolve_uploads(submitted);
            }
            capture.composite.resolve_uploads(submitted);
        }
        for seed in self.seeds.values_mut() {
            seed.bindings.resolve_uploads(submitted);
        }
    }

    pub(super) fn prepare_prefix(
        &mut self,
        renderer: &mut WgpuUiRenderer,
        geometry: &Geometry,
        revisions: &mut ResourceRevisions,
        main: PassTargetKey,
    ) -> Result<(), RenderError> {
        self.prefix_materials.clear();
        // Only root draws before a reader of the root scene replay into this attachment.
        let batches = &geometry.batcher.batches;
        let last_reader = batches.iter().rposition(|batch| {
            batch.key.scope == 0
                && match batch.key.pipeline {
                    Pipeline::Backdrop(_) => true,
                    Pipeline::Layer(id) => {
                        let layer = &geometry.layers.draws[id as usize];
                        layer.pixels.is_some() && layer.uses_parent_scene()
                    }
                    _ => false,
                }
        });
        self.reads_root = last_reader.is_some();
        let key = main.backdrop_prefix();
        let end = last_reader.unwrap_or(0);
        let prefix = batches[..end].iter().enumerate().filter(|(_, batch)| {
            batch.key.scope == 0
                && match batch.key.pipeline {
                    Pipeline::Layer(id) => geometry.layers.draws[id as usize].pixels.is_some(),
                    _ => true,
                }
        });
        if key == main || prefix.clone().next().is_none() {
            self.prefix_pin = None;
            return Ok(());
        }
        if let Some(depth) = main.depth_stencil()
            && !super::target::supports_backdrop_depth_stencil(depth)
        {
            return Err(RenderError::UnsupportedBackdropDepthStencil);
        }
        self.prefix_pin = Some(Arc::clone(renderer.pipeline_owners.entry(key).or_default()));
        renderer
            .pipelines
            .entry(key)
            .or_insert_with(|| renderer.shaders.pipelines(&renderer.device, key));
        for (index, batch) in prefix {
            match batch.key.pipeline {
                Pipeline::Layer(id) => {
                    let layer = &geometry.layers.draws[id as usize];
                    if !layer.uses_parent_scene()
                        && (layer.blend_mode != BlendMode::SrcOver || layer.is_filtered())
                    {
                        renderer.ensure_layer_blend(key, layer.blend_mode, layer.is_filtered());
                    }
                }
                Pipeline::Custom(id) => {
                    let id = MaterialId(id);
                    let material = renderer
                        .materials
                        .get(&(id, key))
                        .ok_or(RenderError::MissingMaterial(id))?;
                    let original = &renderer.materials[&(id, main)];
                    if original.shader_clipped != material.shader_clipped
                        || original.batchable != material.batchable
                    {
                        return Err(RenderError::IncompatibleBackdropMaterial(id));
                    }
                    let groups = material
                        .extra_groups
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    if let Some(missing) = material
                        .extra_layouts
                        .iter()
                        .zip(groups.iter())
                        .position(|(layout, group)| layout.is_some() && group.is_none())
                    {
                        return Err(RenderError::MissingMaterialBindGroup(
                            id,
                            missing as u32 + 1,
                        ));
                    }
                    revisions.materials.insert((id, key, material.revision));
                    self.prefix_materials.insert(index, Arc::clone(material));
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn resize(&mut self, slots: usize, active: usize) {
        self.captures.resize_with(slots, || None);
        self.active_count = active;
        self.invalidate();
    }

    pub(super) fn invalidate(&mut self) {
        self.prepared_region = None;
    }

    pub(super) fn validate_root_capture(
        &self,
        renderer: &WgpuUiRenderer,
        target: PassTargetKey,
        size: [u32; 2],
        source: BackdropSource<'_>,
    ) -> Result<(), RenderError> {
        if self.reads_root {
            renderer.validate_backdrop_target(target)?;
            if let BackdropSource::Copy(texture) = source
                && (texture.dimension() != wgpu::TextureDimension::D2
                    || texture.sample_count() != 1
                    || texture.size() != attachment_extent(size)
                    || texture.format().remove_srgb_suffix()
                        != target.color_format().remove_srgb_suffix()
                    || !texture.usage().contains(Usage::COPY_SRC))
            {
                return Err(RenderError::InvalidBackdropSource);
            }
        }
        Ok(())
    }

    pub(super) fn check_prepared_for(
        &self,
        size: [u32; 2],
        scissor: [u32; 4],
    ) -> Result<(), RenderError> {
        match self.prepared_region {
            Some((prepared_size, prepared_scissor)) if prepared_size == size => {
                if prepared_scissor != scissor {
                    return Err(RenderError::BackdropScissorMismatch);
                }
                Ok(())
            }
            _ => Err(RenderError::LayersNotPrepared),
        }
    }

    pub(super) fn count(&self) -> usize {
        self.active_count
    }

    pub(super) fn attachment_bytes(&self) -> u64 {
        self.scratch
            .as_ref()
            .map_or(0, |view| texture_bytes(view.texture()))
            + self
                .captures
                .iter()
                .flatten()
                .map(|capture| {
                    texture_bytes(&capture.sharp)
                        + capture
                            .passes
                            .iter()
                            .map(|pass| texture_bytes(pass.view.texture()))
                            .sum::<u64>()
                })
                .sum::<u64>()
    }

    pub(super) fn binding(&self, index: usize) -> &FilterBinding {
        self.captures[index]
            .as_ref()
            .expect("prepared backdrop")
            .composite
            .current()
    }

    pub(super) fn capture(
        &mut self,
        renderer: &WgpuUiRenderer,
        encoder: &mut wgpu::CommandEncoder,
        source: (&wgpu::Texture, &mut CaptureUploads<'_>),
        id: usize,
        draw: BackdropDraw,
        (target, scale, max_dimension): (RecordTarget, f32, u32),
    ) -> Result<([u32; 2], u32), RenderError> {
        let key = draw.capture(target, scale);
        let bucket = capture_extent(key.region.size, Some(self), id, max_dimension);
        let slot = &mut self.captures[id];
        if slot.as_ref().is_none_or(|slot| {
            slot.sharp.format() != key.format
                || slot.sharp.size() != bucket
                || slot.passes.len() != key.reductions as usize + 2
        }) {
            *slot = Some(Capture::new(renderer, key, bucket));
        }
        slot.as_mut()
            .ok_or(RenderError::LayersNotPrepared)?
            .record(renderer, encoder, source, key, &mut self.prepass_pins)?;
        Ok((key.region.size, key.reductions + 2))
    }

    pub(super) fn seed(
        &mut self,
        renderer: &WgpuUiRenderer,
        encoder: &mut wgpu::CommandEncoder,
        (id, uploads): (usize, &mut CaptureUploads<'_>),
        parent: &LayerPass,
        child: &LayerPass,
    ) -> Result<(), RenderError> {
        let bindings = || FilterBindings::new(parent.view(), parent.view());
        let seed = self.seeds.entry(id).or_insert_with(|| Seed {
            bindings: bindings(),
            used: false,
        });
        if &seed.bindings.source != parent.view() {
            seed.bindings = bindings();
        }
        seed.used = true;
        let binding = seed.bindings.update(
            renderer,
            (encoder, uploads),
            FilterParams {
                offset: std::array::from_fn(|i| {
                    (i64::from(child.target.pixels.origin[i])
                        - i64::from(parent.target.pixels.origin[i])) as f32
                }),
                decode_srgb: u32::from(parent.target.encoding() == 2),
                white: parent.target.white_scale(),
                extent: parent.target.pixels.size,
                ..FilterParams::default()
            },
        )?;
        let pipelines = renderer
            .backdrop_pipelines
            .as_ref()
            .expect("backdrop pipelines");
        record_filter(
            encoder,
            &pipelines.copy,
            child.view(),
            binding,
            child.target.pixels.size,
            &mut self.prepass_pins,
        );
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct BackdropPipelines {
    layout: wgpu::BindGroupLayout,
    scene_textures: wgpu::BindGroupLayout,
    scene_mask_textures: wgpu::BindGroupLayout,
    copy: wgpu::RenderPipeline,
    reduce: wgpu::RenderPipeline,
    gaussian: wgpu::RenderPipeline,
    composite: FxHashMap<PassTargetKey, LayerBlendPipelines>,
    coverage: Option<wgpu::RenderPipeline>,
    pub(super) filtered_scene_coverage: Option<wgpu::RenderPipeline>,
    scene_dst_in: [Option<LayerBlendPipelines>; 2],
    scene_layer: FxHashMap<(PassTargetKey, bool), LayerBlendPipelines>,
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
        let sampler = wgpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Fret backdrop texture layout"),
            entries: &[
                texture(0),
                sampler,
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
            bind_group_layouts: &[None, Some(&layout)],
            immediate_size: 0,
        });
        let scene_textures = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Fret scene-backed layer textures"),
            entries: &[texture(0), texture(2), texture(4)],
        });
        let scene_mask_textures =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("Fret scene-backed mask textures"),
                entries: &[texture(0), sampler, texture(4)],
            });
        let post = |entry| {
            pipeline(
                device,
                &post_layout,
                renderer.shaders.external_shader(),
                "Fret backdrop filter",
                PassTargetKey::new(FILTER_FORMAT),
                "vs_filter",
                (entry, None, false),
            )
        };
        let (copy, reduce, gaussian) = (
            post("fs_scene_copy"),
            post("fs_reduce"),
            post("fs_gaussian"),
        );
        Self {
            layout,
            scene_textures,
            scene_mask_textures,
            copy,
            reduce,
            gaussian,
            composite: FxHashMap::default(),
            coverage: None,
            filtered_scene_coverage: None,
            scene_dst_in: [None, None],
            scene_layer: FxHashMap::default(),
        }
    }

    pub(super) fn retain_targets(&mut self, mut retain: impl FnMut(&PassTargetKey) -> bool) {
        self.composite.retain(|key, _| retain(key));
        self.scene_layer.retain(|(key, _), _| retain(key));
    }

    pub(super) fn composite(&self, target: PassTargetKey) -> &LayerBlendPipelines {
        &self.composite[&target]
    }

    pub(super) fn coverage(&self) -> &wgpu::RenderPipeline {
        self.coverage.as_ref().expect("backdrop coverage pipeline")
    }

    pub(super) fn scene_dst_in(&self, filtered: bool) -> &LayerBlendPipelines {
        self.scene_dst_in[usize::from(filtered)]
            .as_ref()
            .expect("scene-backed DstIn pipeline")
    }

    pub(super) fn scene_layer(
        &self,
        target: PassTargetKey,
        filtered: bool,
    ) -> &LayerBlendPipelines {
        &self.scene_layer[&(target, filtered)]
    }
}

impl WgpuUiRenderer {
    pub(super) fn ensure_backdrop_pipelines(
        &mut self,
        target: PassTargetKey,
        captures_in_layer: bool,
        scene_layers: [bool; 2],
        scene_masks: [bool; 2],
        filtered_scene_coverage: bool,
    ) {
        if self.backdrop_pipelines.is_none() {
            self.backdrop_pipelines = Some(Box::new(BackdropPipelines::new(self)));
        }
        let layer_target = self.isolated_layer_target();
        let pipelines = self
            .backdrop_pipelines
            .as_mut()
            .expect("allocated backdrop pipelines");
        if scene_layers.contains(&true) && pipelines.coverage.is_none() {
            let isolated = layer_target.expect("isolated backdrop target");
            let layout = self
                .device
                .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("Fret backdrop coverage layout"),
                    bind_group_layouts: &[Some(&self.frame_layout)],
                    immediate_size: 0,
                });
            pipelines.coverage = Some(pipeline(
                &self.device,
                &layout,
                self.shaders.external_shader(),
                "Fret backdrop coverage",
                isolated,
                "vs_main",
                (
                    "fs_backdrop_coverage",
                    Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    false,
                ),
            ));
        }
        let scene_layout = || {
            self.device
                .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("Fret scene-backed layer layout"),
                    bind_group_layouts: &[
                        Some(&self.frame_layout),
                        Some(&pipelines.scene_textures),
                    ],
                    immediate_size: 0,
                })
        };
        if filtered_scene_coverage && pipelines.filtered_scene_coverage.is_none() {
            pipelines.filtered_scene_coverage = Some(pipeline(
                &self.device,
                &scene_layout(),
                self.shaders.external_shader(),
                "Fret scene-backed filtered layer coverage",
                layer_target.expect("isolated backdrop target"),
                "vs_main",
                (
                    "fs_scene_mask",
                    Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    true,
                ),
            ));
        }
        for (variant, needed) in scene_masks.into_iter().enumerate() {
            if !needed || pipelines.scene_dst_in[variant].is_some() {
                continue;
            }
            let isolated = layer_target.expect("isolated mask target");
            let filtered = variant != 0;
            let mask_layout = self
                .device
                .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("Fret scene-backed mask layout"),
                    bind_group_layouts: &[
                        Some(&self.frame_layout),
                        Some(&pipelines.scene_mask_textures),
                    ],
                    immediate_size: 0,
                });
            let dst_in = wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Zero,
                dst_factor: wgpu::BlendFactor::SrcAlpha,
                operation: wgpu::BlendOperation::Add,
            };
            let additive = wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            };
            pipelines.scene_dst_in[variant] = Some(LayerBlendPipelines {
                first: pipeline(
                    &self.device,
                    &mask_layout,
                    self.shaders.external_shader(),
                    "Fret scene-backed DstIn mask",
                    isolated,
                    "vs_main",
                    (
                        "fs_dst_in",
                        Some(wgpu::BlendState {
                            color: dst_in,
                            alpha: dst_in,
                        }),
                        filtered,
                    ),
                ),
                second: Some(pipeline(
                    &self.device,
                    &mask_layout,
                    self.shaders.external_shader(),
                    "Fret scene-backed DstIn underlay",
                    isolated,
                    "vs_main",
                    (
                        "fs_scene_dst_in_underlay",
                        Some(wgpu::BlendState {
                            color: additive,
                            alpha: additive,
                        }),
                        filtered,
                    ),
                )),
            });
        }
        for key in [target, target.backdrop_prefix()]
            .into_iter()
            .chain(layer_target.filter(|_| captures_in_layer || scene_layers.contains(&true)))
        {
            pipelines.composite.entry(key).or_insert_with(|| {
                let layout = self
                    .device
                    .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some("Fret backdrop composite layout"),
                        bind_group_layouts: &[Some(&self.frame_layout), Some(&pipelines.layout)],
                        immediate_size: 0,
                    });
                let make = |key, fragment, blend| {
                    pipeline(
                        &self.device,
                        &layout,
                        self.shaders.external_shader(),
                        "Fret backdrop replacement",
                        key,
                        "vs_main",
                        (fragment, blend, false),
                    )
                };
                if key.sample_count() == 1 {
                    LayerBlendPipelines {
                        first: make(key, "fs_backdrop", None),
                        second: None,
                    }
                } else {
                    let blend = |src_factor, dst_factor| {
                        let component = wgpu::BlendComponent {
                            src_factor,
                            dst_factor,
                            operation: wgpu::BlendOperation::Add,
                        };
                        Some(wgpu::BlendState {
                            color: component,
                            alpha: component,
                        })
                    };
                    // Attenuate the destination's live samples before adding filtered scene color.
                    LayerBlendPipelines {
                        first: make(
                            key.with_read_only_depth_stencil(),
                            "fs_backdrop_coverage",
                            blend(wgpu::BlendFactor::Zero, wgpu::BlendFactor::OneMinusSrcAlpha),
                        ),
                        second: Some(make(
                            key,
                            "fs_backdrop_source",
                            blend(wgpu::BlendFactor::One, wgpu::BlendFactor::One),
                        )),
                    }
                }
            });
            for (variant, needed) in scene_layers.into_iter().enumerate() {
                if !needed {
                    continue;
                }
                let filtered = variant != 0;
                pipelines
                    .scene_layer
                    .entry((key, filtered))
                    .or_insert_with(|| {
                        self.shaders
                            .scene_layer(&self.device, &scene_layout(), key, filtered)
                    });
            }
        }
    }

    pub(super) fn scene_layer_binding(&self, views: [&wgpu::TextureView; 3]) -> wgpu::BindGroup {
        let pipelines = self
            .backdrop_pipelines
            .as_ref()
            .expect("backdrop pipelines");
        let entries = std::array::from_fn::<_, 3, _>(|i| wgpu::BindGroupEntry {
            binding: i as u32 * 2,
            resource: wgpu::BindingResource::TextureView(views[i]),
        });
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Fret scene-backed layer textures"),
            layout: &pipelines.scene_textures,
            entries: &entries,
        })
    }

    pub(super) fn scene_mask_binding(
        &self,
        mask: &wgpu::TextureView,
        underlay: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        let pipelines = self
            .backdrop_pipelines
            .as_ref()
            .expect("backdrop pipelines");
        let sampler = &self.samplers[&TextureSamplerDesc::LINEAR];
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Fret scene-backed mask textures"),
            layout: &pipelines.scene_mask_textures,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(mask),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(underlay),
                },
            ],
        })
    }

    fn filter_binding(
        &self,
        source: &wgpu::TextureView,
        filtered: &wgpu::TextureView,
        params: FilterParams,
    ) -> FilterBinding {
        let pipelines = self
            .backdrop_pipelines
            .as_ref()
            .expect("backdrop pipelines");
        let uniform = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fret backdrop filter parameters"),
            size: size_of::<FilterParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Fret backdrop filter inputs"),
            layout: &pipelines.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(source),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(
                        &self.samplers[&TextureSamplerDesc::LINEAR],
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(filtered),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: uniform.as_entire_binding(),
                },
            ],
        });
        FilterBinding {
            group,
            pin: Arc::new(()),
            uniform,
            params,
            valid: false,
            pending: false,
        }
    }

    pub(super) fn prepare_root_backdrop(
        &self,
        state: &mut UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        (size, scissor): ([u32; 2], [u32; 4]),
        source: BackdropSource<'_>,
        uploads: &mut CaptureUploads<'_>,
        slots: Option<&mut CaptureSlots<'_>>,
    ) -> Result<(), RenderError> {
        let frame = state.prepared.as_ref().expect("prepared backdrop");
        let projection = screen_projection(frame.signature.logical_size, frame.signature.target);
        let mut target = RecordTarget::root(state, frame, size, projection);
        target.key = frame.signature.target.backdrop_prefix();
        target.backdrop_prefix = true;
        target.scissor = scissor;
        let backdrop = state.backdrop.as_mut().expect("backdrop state");
        {
            let mut recycled = backdrop
                .recycled_pins
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if recycled.capacity() > backdrop.prepass_pins.capacity() {
                std::mem::swap(&mut *recycled, &mut backdrop.prepass_pins);
            }
        }
        let (view, load) = if backdrop.reads_root {
            let (view, load) =
                self.capture_root_scene(encoder, &mut backdrop.scratch, target, source);
            if matches!(source, BackdropSource::Copy(_)) {
                state.last_stats.backdrop_copy(view.texture(), size);
            }
            (Some(view), load)
        } else {
            backdrop.scratch = None;
            (None, LoadOp::Clear(wgpu::Color::TRANSPARENT))
        };
        let mut parents = std::mem::take(&mut backdrop.parents);
        let result = self.record_captures(
            state,
            encoder,
            LayerPass::new(target, view, load, 0..state.resources.len()),
            &mut parents,
            (uploads, slots),
        );
        let backdrop = state.backdrop.as_mut().expect("backdrop state");
        parents.clear();
        backdrop.parents = parents;
        if !backdrop.prepass_pins.is_empty() {
            let mut pins = std::mem::take(&mut backdrop.prepass_pins);
            let recycled = Arc::clone(&backdrop.recycled_pins);
            // A partial capture can still have encoded filters that use these parameters.
            encoder.on_submitted_work_done(move || {
                pins.clear();
                let mut recycled = recycled.lock().unwrap_or_else(PoisonError::into_inner);
                if pins.capacity() > recycled.capacity() {
                    *recycled = pins;
                }
            });
        }
        let incomplete = result.is_err();
        backdrop
            .seeds
            .retain(|_, seed| std::mem::take(&mut seed.used) || incomplete);
        result?;
        backdrop.prepared_region = Some((size, scissor));
        Ok(())
    }

    fn capture_root_scene(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        scratch: &mut Option<wgpu::TextureView>,
        target: RecordTarget,
        source: BackdropSource<'_>,
    ) -> (wgpu::TextureView, LoadOp<wgpu::Color>) {
        let format = target.key.color_format();
        let extent = attachment_extent(target.pixels.size);
        if scratch
            .as_ref()
            .is_none_or(|view| view.texture().format() != format || view.texture().size() != extent)
        {
            *scratch = Some(
                attachment_texture(
                    self,
                    "Fret backdrop capture",
                    format,
                    extent,
                    ROOT_CAPTURE_USAGE,
                )
                .create_view(&Default::default()),
            );
        }
        let view = scratch.as_ref().expect("allocated capture").clone();
        let load = match source {
            BackdropSource::Clear(color) => LoadOp::Clear(color),
            BackdropSource::Copy(scene) => {
                encoder.copy_texture_to_texture(
                    scene.as_image_copy(),
                    view.texture().as_image_copy(),
                    extent,
                );
                LoadOp::Load
            }
        };
        (view, load)
    }
}

fn record_filter(
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::RenderPipeline,
    output: &wgpu::TextureView,
    binding: &FilterBinding,
    [width, height]: [u32; 2],
    pins: &mut Vec<Arc<()>>,
) {
    pins.push(Arc::clone(&binding.pin));
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("Fret backdrop filter pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: output,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: LoadOp::Clear(wgpu::Color::TRANSPARENT),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    });
    pass.set_scissor_rect(0, 0, width, height);
    pass.set_pipeline(pipeline);
    pass.set_bind_group(1, &binding.group, &[]);
    pass.draw(0..4, 0..1);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
