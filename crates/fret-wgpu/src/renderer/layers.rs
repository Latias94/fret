//! Compile paint scopes into texture-backed groups and record their dependency-ordered pre-pass.

use std::ops::Range;

use fret_render::{BlendMode, Color as UiColor, ColorTransfer, Rect, UvRect};
use wgpu::{Color, LoadOp, TextureUsages as Usage};

use super::instances::{ImageInstance, unit_opacity};
use super::{
    BackdropSource, BatchKey, BatchResources, Bounds, ClipState, Geometry, IDENTITY, Matrix,
    PassTargetKey, Pipeline, PreparedPass, RenderError, TextureSamplerDesc, UiPassState,
    WgpuUiRenderer, mul, ortho_projection, texture_binding,
};
use crate::{UiRenderPass, batch::Batch};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PixelRegion {
    pub(super) origin: [u32; 2],
    pub(super) size: [u32; 2],
}

impl PixelRegion {
    pub(super) fn attachment(size: [u32; 2]) -> Self {
        Self {
            origin: [0; 2],
            size,
        }
    }

    fn crop(bounds: Bounds, frame: &PreparedPass) -> Option<Self> {
        let scale = f64::from(frame.signature.scale);
        let [x, y] = std::array::from_fn(|i| {
            ((f64::from(bounds.min[i]) * scale).floor() as u32).min(frame.pixel_extent[i])
        });
        let [right, bottom] = std::array::from_fn(|i| {
            ((f64::from(bounds.max[i]) * scale).ceil() as u32).min(frame.pixel_extent[i])
        });
        (right > x && bottom > y).then(|| Self {
            origin: [x, y],
            size: [right - x, bottom - y],
        })
    }

    fn logical(self, scale: f32) -> Rect {
        let [x, y] = self.origin.map(|value| value as f32 / scale);
        let [width, height] = self.size.map(|value| value as f32 / scale);
        Rect::new(x, y, width, height)
    }

    pub(super) fn scissor(self, [x, y, width, height]: [u32; 4]) -> Option<[u32; 4]> {
        let [ox, oy] = self.origin;
        let [w, h] = self.size;
        let left = x.saturating_sub(ox).min(w);
        let top = y.saturating_sub(oy).min(h);
        let right = x.saturating_add(width).saturating_sub(ox).min(w);
        let bottom = y.saturating_add(height).saturating_sub(oy).min(h);
        (right > left && bottom > top).then(|| [left, top, right - left, bottom - top])
    }
}

/// Attachment-dependent state for recording root and isolated ranges of the same instance stream.
#[derive(Clone, Copy)]
pub(super) struct RecordTarget {
    pub(super) key: PassTargetKey,
    pub(super) view_proj: Matrix,
    pub(super) pixels: PixelRegion,
    pub(super) hdr_white_scale: f32,
    pub(super) target_encoding: ColorTransfer,
    pub(super) is_layer: bool,
    pub(super) coverage_only: bool,
}

impl RecordTarget {
    pub(super) fn root(
        state: &UiPassState,
        frame: &PreparedPass,
        size: [u32; 2],
        projection: Matrix,
    ) -> Self {
        Self {
            key: frame.signature.target,
            view_proj: frame
                .world_from_pixels()
                .map_or(projection, |world| mul(projection, world)),
            pixels: PixelRegion::attachment(size),
            hdr_white_scale: state.hdr_white_scale,
            target_encoding: state.target_encoding,
            is_layer: false,
            coverage_only: false,
        }
    }

    fn layer(key: PassTargetKey, pixels: PixelRegion, scale: f32) -> Self {
        let rect = pixels.logical(scale);
        let mut translation = IDENTITY;
        translation[3] = [-rect.x, -rect.y, 0.0, 1.0];
        let mut projection = ortho_projection(rect.width, rect.height);
        projection[2] = [0.0; 4];
        Self {
            key,
            view_proj: mul(projection, translation),
            pixels,
            hdr_white_scale: 1.0,
            target_encoding: ColorTransfer::Linear,
            is_layer: true,
            coverage_only: false,
        }
    }

    pub(super) fn encoding(self) -> u32 {
        if self.key.color_format().is_srgb() {
            1
        } else if self.target_encoding == ColorTransfer::Srgb {
            2
        } else {
            0
        }
    }

    pub(super) fn white_scale(self) -> f32 {
        if matches!(
            self.key.color_format(),
            wgpu::TextureFormat::Rgba16Float
                | wgpu::TextureFormat::Rgba32Float
                | wgpu::TextureFormat::Rgb10a2Unorm
        ) {
            self.hdr_white_scale
        } else {
            1.0
        }
    }
}

#[derive(Debug)]
pub(super) struct LayerDraw {
    parent: u32,
    depths: [usize; 2],
    instance: usize,
    end_instance: usize,
    bounds: Option<Bounds>,
    has_content: bool,
    pub(super) opacity: f32,
    backing: Option<wgpu::Extent3d>,
    has_backdrop: bool,
    needs_parent_scene: bool,
    pub(super) blend_mode: BlendMode,
    pub(super) pixels: Option<PixelRegion>,
    pub(super) batches: Range<usize>,
}

impl LayerDraw {
    pub(super) fn uses_parent_scene(&self) -> bool {
        self.needs_parent_scene
    }
}

#[derive(Debug, Default)]
pub(super) struct LayerGeometry {
    scope: u32,
    hidden_depths: Vec<[usize; 2]>,
    // Open layers awaiting their first drawable form a suffix of draws.
    pending_start: Option<usize>,
    pub(super) active_count: usize,
    pub(super) draws: Vec<LayerDraw>,
}

impl LayerGeometry {
    pub(super) fn clear(&mut self) {
        self.scope = 0;
        self.hidden_depths.clear();
        self.pending_start = None;
        self.active_count = 0;
        self.draws.clear();
    }

    pub(super) fn count(&self) -> usize {
        self.draws.len()
    }

    pub(super) fn scope(&self) -> u32 {
        self.scope
    }

    fn current(&self) -> Option<usize> {
        self.scope.checked_sub(1).map(|index| index as usize)
    }

    pub(super) fn is_hidden(&self) -> bool {
        !self.hidden_depths.is_empty()
    }

    pub(super) fn depths(&self) -> Option<[usize; 2]> {
        self.hidden_depths
            .last()
            .copied()
            .or_else(|| self.current().map(|index| self.draws[index].depths))
    }

    pub(super) fn include(&mut self, visible: Bounds) {
        if let Some(index) = self.current() {
            let layer = &mut self.draws[index];
            layer.has_content = true;
            layer.bounds = Some(layer.bounds.map_or(visible, |prior| prior.union(visible)));
        }
    }

    pub(super) fn include_backdrop(&mut self, sample_bounds: Bounds) {
        if let Some(index) = self.current() {
            let layer = &mut self.draws[index];
            layer.has_backdrop = true;
            layer.needs_parent_scene = layer.blend_mode == BlendMode::SrcOver;
            self.include(sample_bounds);
        }
    }

    pub(super) fn bind_batches(&mut self, id: u32, index: usize, batches: &[Batch]) -> &LayerDraw {
        let layer = &mut self.draws[id as usize];
        debug_assert_eq!(batches[index].start as usize, layer.instance);
        // Each scope is a segment boundary. Sorting within a scope keeps its instance range.
        layer.batches =
            index + 1..batches.partition_point(|b| (b.start as usize) < layer.end_instance);
        layer
    }
}

impl Geometry {
    pub(super) fn push_layer(
        &mut self,
        opacity: f32,
        blend_mode: BlendMode,
        bounds: Rect,
        clip: ClipState,
        transform: usize,
    ) {
        let depths = [self.clips.len(), self.transform_stack.len()];
        let opacity = unit_opacity(opacity);
        if self.layers.is_hidden() || opacity == 0.0 {
            self.layers.hidden_depths.push(depths);
            return;
        }
        let bounds = self.clipped_bounds(Bounds::from_rect(bounds), clip, transform);
        let index = self.layers.count();
        self.layers.pending_start.get_or_insert(index);
        self.layers.draws.push(LayerDraw {
            parent: self.layers.scope,
            depths,
            instance: 0,
            end_instance: 0,
            bounds,
            has_content: false,
            opacity,
            backing: None,
            has_backdrop: false,
            needs_parent_scene: false,
            blend_mode,
            pixels: None,
            batches: 0..0,
        });
        self.layers.scope = index as u32 + 1;
    }

    pub(super) fn emit_pending_layer_composites(&mut self) {
        let Some(start) = self.layers.pending_start.take() else {
            return;
        };
        let bounds = Rect::default();
        // Emit each enclosing barrier before the first drawable in its layer.
        for index in start..self.layers.count() {
            let layer = &mut self.layers.draws[index];
            layer.instance = self.instances.len();
            let mut key = BatchKey::quad(Pipeline::Layer(index as u32), 0);
            key.scope = layer.parent;
            self.batcher.push(key, Bounds::from_rect(bounds));
            // The children already apply inherited clips. The composite uses the viewport clip.
            self.instances.push(&ImageInstance::new(
                bounds,
                UiColor::WHITE.modulate_alpha(layer.opacity),
                UvRect::FULL,
                0,
                ImageInstance::ISOLATED_LAYER_FLAGS,
            ));
        }
    }

    pub(super) fn pop_layer(
        &mut self,
        frame: &PreparedPass,
        previous: Option<&LayerState>,
    ) -> Result<(), RenderError> {
        if self.layers.depths() != Some([self.clips.len(), self.transform_stack.len()]) {
            return Err(RenderError::UnbalancedDrawList);
        }
        if self.layers.hidden_depths.pop().is_some() {
            return Ok(());
        }
        let index = self
            .layers
            .current()
            .ok_or(RenderError::UnbalancedDrawList)?;
        self.layers.scope = self.layers.draws[index].parent;
        if let Some(start) = self.layers.pending_start {
            debug_assert_eq!(index + 1, self.layers.draws.len());
            self.layers.draws.pop();
            if index == start {
                self.layers.pending_start = None;
            }
            return Ok(());
        }
        let layer = &mut self.layers.draws[index];
        layer.end_instance = self.instances.len();
        if !layer.has_content {
            return Ok(());
        }
        layer.pixels = layer
            .bounds
            .and_then(|bounds| PixelRegion::crop(bounds, frame));
        if let Some(pixels) = layer.pixels {
            self.layers.active_count += 1;
            let rect = pixels.logical(frame.signature.scale);
            let previous = previous
                .and_then(|layers| layers.textures.get(index))
                .and_then(Option::as_ref)
                .map(|texture| texture.view.texture().size());
            let backing = bucket_extent(pixels.size, previous, frame.max_texture_dimension);
            layer.backing = Some(backing);
            self.instances.set_bounds(layer.instance, rect);
            self.instances.set_image_uv(
                layer.instance,
                UvRect {
                    u1: pixels.size[0] as f32 / backing.width as f32,
                    v1: pixels.size[1] as f32 / backing.height as f32,
                    ..UvRect::FULL
                },
            );
            let has_backdrop = layer.has_backdrop;
            let reads_parent = layer.uses_parent_scene();
            if let Some(parent) = self.layers.current() {
                let parent = &mut self.layers.draws[parent];
                parent.has_backdrop |= has_backdrop;
                parent.needs_parent_scene |=
                    reads_parent && parent.blend_mode == BlendMode::SrcOver;
            }
            self.layers.include(Bounds::from_rect(rect));
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct LayerTexture {
    pub(super) view: wgpu::TextureView,
    pub(super) binding: wgpu::BindGroup,
    pub(super) coverage: Option<LayerCoverage>,
}

#[derive(Debug)]
pub(super) struct LayerCoverage {
    view: wgpu::TextureView,
    seed: wgpu::TextureView,
    pub(super) binding: wgpu::BindGroup,
}

#[derive(Debug, Default)]
pub(super) struct LayerState {
    pub(super) textures: Vec<Option<LayerTexture>>,
    pub(super) ready: bool,
}

impl LayerState {
    pub(super) fn resize(&mut self, count: usize) {
        self.textures.resize_with(count, || None);
        self.ready = false;
    }
}

impl WgpuUiRenderer {
    /// Records isolated-layer and optional backdrop pre-passes before the main UI pass.
    /// Supply the main attachment's physical size and submit the pre-pass and UI in order.
    /// `source` supplies the preceding scene when any backdrop is visible. With no visible
    /// isolated scopes or backdrop captures, this returns without encoding or allocating resources.
    /// Root custom materials replayed into a backdrop capture also need a pipeline for the
    /// single-sampled, depthless scene color target with the main target's cull mode.
    pub fn prepare_layers(
        &self,
        state: &mut UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        attachment_size: [u32; 2],
        source: BackdropSource<'_>,
    ) -> Result<(), RenderError> {
        self.check_recording_state(state)?;
        if state.layers.is_none() && state.backdrop.is_none() {
            return Ok(());
        }
        if let Some(layers) = &mut state.layers {
            layers.ready = false;
        }
        if let Some(backdrop) = &mut state.backdrop {
            backdrop.invalidate();
        }
        let Some(frame) = &state.prepared else {
            return Ok(());
        };
        self.validate_attachment_size(attachment_size)?;
        let scale = frame.signature.scale;
        let layer_target = self.isolated_layer_target();
        let layer_count = state
            .layers
            .as_ref()
            .map_or(0, |layers| layers.textures.len());
        for index in (0..layer_count).rev() {
            let layer = &state.geometry.layers.draws[index];
            let cache = &mut state.layers.as_mut().expect("layer state").textures[index];
            let Some(pixels) = layer.pixels else {
                *cache = None;
                continue;
            };
            let layer_target = layer_target.ok_or(RenderError::UnsupportedLayerTarget)?;
            self.validate_attachment_size(pixels.size)?;
            let extent = layer.backing.expect("visible layer backing");
            if cache.as_ref().is_none_or(|old| {
                old.view.texture().size() != extent
                    || old.coverage.is_some() != layer.uses_parent_scene()
            }) {
                let texture = attachment_texture(
                    self,
                    "Fret isolated layer",
                    layer_target.color_format(),
                    extent,
                    Usage::RENDER_ATTACHMENT | Usage::TEXTURE_BINDING | Usage::COPY_SRC,
                );
                let view = texture.create_view(&Default::default());
                let bind = |view: &wgpu::TextureView| {
                    texture_binding(
                        &self.device,
                        &self.textures_layout,
                        &self.samplers[&TextureSamplerDesc::LINEAR],
                        view,
                    )
                };
                let coverage = layer.uses_parent_scene().then(|| {
                    let view = attachment_texture(
                        self,
                        "Fret scene-backed layer coverage",
                        layer_target.color_format(),
                        extent,
                        Usage::RENDER_ATTACHMENT | Usage::TEXTURE_BINDING,
                    )
                    .create_view(&Default::default());
                    let seed = attachment_texture(
                        self,
                        "Fret scene-backed layer underlay",
                        layer_target.color_format(),
                        extent,
                        Usage::COPY_DST | Usage::TEXTURE_BINDING,
                    )
                    .create_view(&Default::default());
                    LayerCoverage {
                        binding: bind(&view),
                        view,
                        seed,
                    }
                });
                let binding = match &coverage {
                    Some(mask) => self.scene_layer_binding([&view, &mask.view, &mask.seed]),
                    None => bind(&view),
                };
                *cache = Some(LayerTexture {
                    view,
                    binding,
                    coverage,
                });
            }
            if !layer.has_backdrop {
                let view = cache
                    .as_ref()
                    .expect("allocated isolated layer")
                    .view
                    .clone();
                self.record_capture_pass(
                    state,
                    encoder,
                    &view,
                    RecordTarget::layer(layer_target, pixels, scale),
                    LoadOp::Clear(Color::TRANSPARENT),
                    layer.batches.clone(),
                )?;
            }
        }
        if state.backdrop.is_some() {
            self.prepare_root_backdrop(state, encoder, attachment_size, source)?;
        }
        if let Some(layers) = &mut state.layers {
            layers.ready = true;
        }
        Ok(())
    }

    pub(super) fn next_batch(&self, state: &UiPassState, index: usize) -> usize {
        match state.resources[index] {
            BatchResources::Layer(id) => state.geometry.layers.draws[id].batches.end,
            _ => index + 1,
        }
    }

    pub(super) fn record_captures(
        &self,
        state: &mut UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        mut scope: LayerPass,
    ) -> Result<(), RenderError> {
        let frame = state.prepared.as_ref().expect("prepared layers");
        let scale = frame.signature.scale;
        let queue = frame.queue.clone();
        let mut parents: Vec<(LayerPass, usize)> = Vec::new();
        loop {
            if scope.cursor >= scope.end {
                let Some((parent, id)) = parents.pop() else {
                    break;
                };
                let end = scope.end;
                self.record_scope_prefix(state, encoder, &mut scope, end)?;
                let texture = &state.layers.as_ref().expect("isolated layers").textures[id];
                if let Some(mask) = texture
                    .as_ref()
                    .and_then(|texture| texture.coverage.as_ref())
                {
                    // Preserve untouched samples in the main target. Filter padding belongs
                    // to the capture, while the actual layer draws determine its coverage.
                    self.record_capture_pass(
                        state,
                        encoder,
                        &mask.view,
                        RecordTarget {
                            coverage_only: true,
                            ..scope.target
                        },
                        LoadOp::Clear(Color::TRANSPARENT),
                        state.geometry.layers.draws[id].batches.clone(),
                    )?;
                }
                scope = parent;
                continue;
            }
            let index = scope.cursor;
            scope.cursor = self.next_batch(state, index);
            match state.resources[index] {
                BatchResources::Backdrop(id) => {
                    self.record_scope_prefix(state, encoder, &mut scope, index)?;
                    state.backdrop.as_mut().expect("backdrop state").capture(
                        self,
                        encoder,
                        (scope.view().texture(), &queue),
                        id,
                        state.geometry.backdrops[id],
                        (scope.target, scale),
                    );
                }
                BatchResources::Layer(id) => {
                    let layer = &state.geometry.layers.draws[id];
                    if !layer.has_backdrop {
                        continue;
                    }
                    let Some(pixels) = layer.pixels else { continue };
                    let texture = state.layers.as_ref().expect("isolated layers").textures[id]
                        .as_ref()
                        .expect("allocated layer");
                    let mut child = LayerPass::new(
                        RecordTarget::layer(
                            self.isolated_layer_target()
                                .ok_or(RenderError::UnsupportedLayerTarget)?,
                            pixels,
                            scale,
                        ),
                        Some(texture.view.clone()),
                        LoadOp::Clear(Color::TRANSPARENT),
                        layer.batches.clone(),
                    );
                    if let Some(mask) = &texture.coverage {
                        self.record_scope_prefix(state, encoder, &mut scope, index)?;
                        state.backdrop.as_mut().expect("backdrop state").seed(
                            self,
                            encoder,
                            (id, &queue),
                            &scope,
                            &child,
                        );
                        encoder.copy_texture_to_texture(
                            child.view().texture().as_image_copy(),
                            mask.seed.texture().as_image_copy(),
                            attachment_extent(pixels.size),
                        );
                        child.load = LoadOp::Load;
                    }
                    parents.push((scope, id));
                    scope = child;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn record_scope_prefix(
        &self,
        state: &UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        scope: &mut LayerPass,
        end: usize,
    ) -> Result<(), RenderError> {
        self.record_capture_pass(
            state,
            encoder,
            scope.view(),
            scope.target,
            scope.load,
            scope.start..end,
        )?;
        scope.start = end;
        scope.load = LoadOp::Load;
        Ok(())
    }

    fn record_capture_pass(
        &self,
        state: &UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        target: RecordTarget,
        load: LoadOp<Color>,
        batches: Range<usize>,
    ) -> Result<(), RenderError> {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Fret compositing pre-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        let [width, height] = target.pixels.size;
        if target.is_layer {
            pass.set_viewport(0.0, 0.0, width as f32, height as f32, 0.0, 1.0);
            pass.set_scissor_rect(0, 0, width, height);
        }
        self.record_batches(
            state,
            &mut UiRenderPass::new(&mut pass, target.pixels.size),
            target,
            batches,
        )
    }
}

pub(super) struct LayerPass {
    pub(super) target: RecordTarget,
    // A root that only visits self-contained layer captures has no attachment of its own.
    view: Option<wgpu::TextureView>,
    load: LoadOp<Color>,
    start: usize,
    cursor: usize,
    end: usize,
}

impl LayerPass {
    pub(super) fn new(
        target: RecordTarget,
        view: Option<wgpu::TextureView>,
        load: LoadOp<Color>,
        batches: Range<usize>,
    ) -> Self {
        Self {
            target,
            view,
            load,
            start: batches.start,
            cursor: batches.start,
            end: batches.end,
        }
    }

    pub(super) fn view(&self) -> &wgpu::TextureView {
        self.view
            .as_ref()
            .expect("scene reader requires an attachment")
    }
}

pub(crate) fn bucket_extent(
    [width, height]: [u32; 2],
    previous: Option<wgpu::Extent3d>,
    limit: u32,
) -> wgpu::Extent3d {
    let bucket = |side: u32, current: u32| {
        let next = side.checked_next_power_of_two().unwrap_or(limit).min(limit);
        // Keep a larger bucket across small changes at the boundary.
        if current >= next && current < next.saturating_mul(4) {
            current
        } else {
            next
        }
    };
    attachment_extent([
        bucket(width, previous.map_or(0, |size| size.width)),
        bucket(height, previous.map_or(0, |size| size.height)),
    ])
}

pub(super) fn attachment_extent([width, height]: [u32; 2]) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}

pub(super) fn attachment_texture(
    renderer: &WgpuUiRenderer,
    label: &str,
    format: wgpu::TextureFormat,
    size: wgpu::Extent3d,
    usage: Usage,
) -> wgpu::Texture {
    renderer.device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}
