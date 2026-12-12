//! Compile paint scopes into texture-backed groups and record their dependency-ordered pre-pass.

use std::ops::Range;

use fret_render::{
    BlendMode, Color as UiColor, ColorMatrix, ColorMatrixId, ColorTransfer, DrawList, Rect, UvRect,
};
use wgpu::{Color, LoadOp, TextureUsages as Usage};

use super::backdrop::CaptureUploads;
use super::instances::{ImageInstance, unit_opacity};
use super::record::{
    CaptureSlots, RenderSlotCall, full_scissor, full_viewport, validate_backdrop_extent,
    validate_backdrop_viewport,
};
use super::snap::screen_plane;
use super::{
    BackdropSource, BatchKey, BatchResources, Bounds, ClipState, Geometry, IDENTITY, Matrix,
    PassTargetKey, Pipeline, PreparedPass, RenderError, TextureSamplerDesc, UiPassState,
    WgpuUiRenderer, mul, ortho_projection, texture_binding,
};
use crate::{FrameRingUpload, UiRenderPass, batch::Batch};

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

    fn crop(bounds: Bounds, scale: f32, extent: [u32; 2]) -> Option<Self> {
        let scale = f64::from(scale);
        let [x, y] = std::array::from_fn(|i| {
            ((f64::from(bounds.min[i]) * scale).floor() as u32).min(extent[i])
        });
        let [right, bottom] = std::array::from_fn(|i| {
            ((f64::from(bounds.max[i]) * scale).ceil() as u32).min(extent[i])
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
#[derive(Debug, Clone, Copy)]
pub(super) struct RecordTarget {
    pub(super) key: PassTargetKey,
    pub(super) view_proj: Matrix,
    pub(super) pixels: PixelRegion,
    pub(super) scissor: [u32; 4],
    pub(super) hdr_white_scale: f32,
    hdr_headroom: Option<f32>,
    pub(super) target_encoding: ColorTransfer,
    pub(super) is_layer: bool,
    pub(super) coverage_only: bool,
    pub(super) scene_underlay: bool,
    pub(super) backdrop_prefix: bool,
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
                .map_or_else(|| screen_plane(projection), |world| mul(projection, world)),
            pixels: PixelRegion::attachment(size),
            scissor: full_scissor(size),
            hdr_white_scale: state.hdr_white_scale,
            hdr_headroom: state.hdr_headroom,
            target_encoding: state.target_encoding,
            is_layer: false,
            coverage_only: false,
            scene_underlay: false,
            backdrop_prefix: false,
        }
    }

    pub(super) fn layer(key: PassTargetKey, pixels: PixelRegion, scale: f32) -> Self {
        let rect = pixels.logical(scale);
        let mut translation = IDENTITY;
        translation[3] = [-rect.x, -rect.y, 0.0, 1.0];
        let projection = screen_plane(ortho_projection(rect.width, rect.height));
        Self {
            key,
            view_proj: mul(projection, translation),
            pixels,
            scissor: full_scissor(pixels.size),
            hdr_white_scale: 1.0,
            hdr_headroom: None,
            target_encoding: ColorTransfer::Linear,
            is_layer: true,
            coverage_only: false,
            scene_underlay: false,
            backdrop_prefix: false,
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

    pub(super) fn headroom(self) -> Option<f32> {
        self.hdr_headroom.map(|headroom| {
            if self.encoding() == 0
                && matches!(
                    self.key.color_format(),
                    wgpu::TextureFormat::Rgba16Float | wgpu::TextureFormat::Rgba32Float
                )
            {
                headroom
            } else {
                1.0
            }
        })
    }
}

#[derive(Debug)]
pub(super) struct LayerDraw {
    pub(super) parent: u32,
    depth: u32,
    depths: [usize; 2],
    instance: usize,
    end_instance: usize,
    bounds: Option<Bounds>,
    has_content: bool,
    composite_clip: Option<u32>,
    pub(super) opacity: f32,
    pub(super) backing: Option<wgpu::Extent3d>,
    has_backdrop: bool,
    needs_parent_scene: bool,
    pub(super) blend_mode: BlendMode,
    color_matrix: Option<ColorMatrixId>,
    pub(super) pixels: Option<PixelRegion>,
    pub(super) batches: Range<usize>,
}

impl LayerDraw {
    pub(super) fn uses_parent_scene(&self) -> bool {
        self.needs_parent_scene
    }

    pub(super) fn is_filtered(&self) -> bool {
        self.color_matrix.is_some()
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

    pub(super) fn depth(&self) -> u32 {
        self.current().map_or(0, |index| self.draws[index].depth)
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

#[cfg(test)]
mod geometry_tests {
    use super::*;
    use fret_render::ClipBox;

    #[test]
    fn w2a_isolated_mask_covers_parent_overflow_without_expanding_it() {
        let root = ClipState::new(Bounds::from_rect(Rect::new(0.0, 0.0, 100.0, 100.0)));
        let hint = Rect::new(10.0, 10.0, 10.0, 10.0);
        let mask_hint = Rect::new(12.0, 12.0, 2.0, 2.0);
        let parent_pixels = PixelRegion {
            origin: [10, 10],
            size: [24, 24],
        };
        for is_empty in [false, true] {
            let mut geometry = Geometry::default();
            geometry.transforms.push(IDENTITY);
            geometry.push_layer(1.0, BlendMode::SrcOver, hint, root, 0, None);
            geometry.emit_pending_layer_composites();
            geometry.layers.include(Bounds::from_rect(hint));
            geometry.push_layer(
                if is_empty { 0.0 } else { 1.0 },
                BlendMode::DstIn,
                mask_hint,
                root,
                0,
                None,
            );
            if !is_empty {
                geometry.emit_pending_layer_composites();
                geometry.layers.include(root.rect);
            }
            geometry.pop_layer().unwrap();
            geometry
                .layers
                .include(Bounds::from_rect(Rect::new(30.0, 30.0, 4.0, 4.0)));
            geometry.pop_layer().unwrap();
            geometry
                .finalize_layers(&DrawList::default(), 1.0, [100; 2], 100, None)
                .unwrap();
            let mask = &geometry.layers.draws[1];
            assert_eq!(geometry.layers.draws[0].pixels, Some(parent_pixels));
            assert_eq!(mask.pixels, Some(parent_pixels));
            assert_eq!(mask.end_instance, mask.instance + 1);
        }
    }

    #[test]
    fn w2a_empty_root_mask_uses_its_declared_crop_and_keeps_the_ancestor_clip() {
        let mut geometry = Geometry::default();
        geometry.transforms.push(IDENTITY);
        let root = ClipState::new(Bounds::from_rect(Rect::new(0.0, 0.0, 100.0, 100.0)));
        let clip = geometry
            .clip_shape(
                root,
                ClipBox::rect(Rect::new(20.0, 5.0, 40.0, 20.0)).resolve(None),
                0,
                Some(1.0),
                u32::MAX,
            )
            .unwrap();
        geometry.push_layer(
            0.0,
            BlendMode::DstIn,
            Rect::new(10.0, 10.0, 30.0, 15.0),
            clip,
            0,
            None,
        );
        geometry.pop_layer().unwrap();
        geometry
            .finalize_layers(&DrawList::default(), 1.0, [100; 2], 100, None)
            .unwrap();
        assert_eq!(
            geometry.layers.draws[0].pixels,
            Some(PixelRegion {
                origin: [20, 10],
                size: [20, 15],
            })
        );
        assert_eq!(geometry.gpu_clips.len(), 1);
    }

    #[test]
    fn w2a_root_mask_fully_behind_the_near_plane_has_no_crop() {
        let mut geometry = Geometry::default();
        let mut perspective = IDENTITY;
        perspective[0][3] = -0.01;
        geometry.transforms.extend([IDENTITY, perspective]);
        let root = ClipState::new(Bounds::from_rect(Rect::new(0.0, 0.0, 128.0, 128.0)));
        geometry.push_layer(
            0.0,
            BlendMode::DstIn,
            Rect::new(101.0, 5.0, 20.0, 16.0),
            root,
            1,
            None,
        );
        geometry.pop_layer().unwrap();
        geometry
            .finalize_layers(&DrawList::default(), 1.0, [128; 2], 128, None)
            .unwrap();
        assert_eq!(geometry.layers.active_count, 0);
        assert_eq!(geometry.layers.draws[0].pixels, None);
    }

    #[test]
    fn w2a_nested_mask_does_not_create_a_destination_in_an_empty_layer() {
        let mut geometry = Geometry::default();
        geometry.transforms.push(IDENTITY);
        let bounds = Rect::new(10.0, 10.0, 20.0, 20.0);
        let clip = ClipState::new(Bounds::from_rect(bounds));
        geometry.push_layer(1.0, BlendMode::SrcOver, bounds, clip, 0, None);
        geometry.push_layer(1.0, BlendMode::DstIn, bounds, clip, 0, None);
        geometry.emit_pending_layer_composites();
        geometry.layers.include_backdrop(clip.rect);
        geometry.pop_layer().unwrap();
        geometry.pop_layer().unwrap();
        geometry
            .finalize_layers(&DrawList::default(), 1.0, [100; 2], 100, None)
            .unwrap();
        assert_eq!(geometry.layers.active_count, 0);
        assert!(
            geometry
                .layers
                .draws
                .iter()
                .all(|draw| draw.pixels.is_none())
        );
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
        color_matrix: Option<ColorMatrixId>,
    ) {
        let depths = [self.clips.len(), self.transform_stack.len()];
        let opacity = unit_opacity(opacity);
        if self.layers.is_hidden() || (opacity == 0.0 && blend_mode != BlendMode::DstIn) {
            self.layers.hidden_depths.push(depths);
            return;
        }
        let bounds = self.clipped_bounds(Bounds::from_rect(bounds), clip, transform);
        let index = self.layers.count();
        self.layers.pending_start.get_or_insert(index);
        self.layers.draws.push(LayerDraw {
            parent: self.layers.scope,
            depth: self.layers.depth() + 1,
            depths,
            instance: 0,
            end_instance: 0,
            bounds,
            has_content: false,
            composite_clip: ((blend_mode == BlendMode::DstIn || color_matrix.is_some())
                && !clip.rect.is_empty())
            .then_some(clip.chain),
            opacity,
            backing: None,
            has_backdrop: false,
            needs_parent_scene: false,
            blend_mode,
            color_matrix,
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
            let layer = &self.layers.draws[index];
            let clip = if layer.blend_mode == BlendMode::DstIn {
                layer
                    .composite_clip
                    .map_or(0, |chain| self.materialize_clip(chain))
            } else {
                0
            };
            let layer = &mut self.layers.draws[index];
            layer.instance = self.instances.len();
            let mut key = BatchKey::quad(Pipeline::Layer(index as u32), 0);
            key.scope = layer.parent;
            self.batcher.push(key, Bounds::from_rect(bounds));
            self.instances.push(&ImageInstance::new(
                bounds,
                UiColor::WHITE.modulate_alpha(layer.opacity),
                UvRect::FULL,
                clip,
                ImageInstance::ISOLATED_LAYER_FLAGS,
            ));
        }
    }

    pub(super) fn pop_layer(&mut self) -> Result<(), RenderError> {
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
        let dst_in = self.layers.draws[index].blend_mode == BlendMode::DstIn;
        if dst_in {
            self.emit_pending_layer_composites();
        }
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
        let has_backdrop = layer.has_backdrop;
        let reads_parent = layer.uses_parent_scene();
        let visible = (!dst_in && layer.has_content)
            .then_some(layer.bounds)
            .flatten();
        if let Some(parent) = self.layers.current() {
            let parent = &mut self.layers.draws[parent];
            parent.has_backdrop |= has_backdrop;
            parent.needs_parent_scene |= reads_parent && parent.blend_mode == BlendMode::SrcOver;
        }
        if let Some(visible) = visible {
            self.layers.include(visible);
        }
        Ok(())
    }

    pub(super) fn finalize_layers(
        &mut self,
        list: &DrawList,
        scale: f32,
        extent: [u32; 2],
        max_dimension: u32,
        previous: Option<&LayerState>,
    ) -> Result<(), RenderError> {
        for index in 0..self.layers.count() {
            let layer = &self.layers.draws[index];
            let is_mask = layer.blend_mode == BlendMode::DstIn;
            if is_mask && layer.composite_clip.is_none() {
                continue;
            }
            let pixels = match layer.parent.checked_sub(1) {
                Some(parent) if is_mask => self.layers.draws[parent as usize].pixels,
                Some(parent) if self.layers.draws[parent as usize].pixels.is_none() => None,
                _ if layer.has_content || is_mask => layer
                    .bounds
                    .and_then(|bounds| PixelRegion::crop(bounds, scale, extent)),
                _ => None,
            };
            let Some(pixels) = pixels else { continue };
            super::GpuAdmissionResource::AttachmentDimension
                .check(u64::from(pixels.size[0].max(pixels.size[1])), max_dimension)?;
            self.layers.active_count += 1;
            let layer = &mut self.layers.draws[index];
            layer.pixels = Some(pixels);
            let previous = previous
                .and_then(|layers| layers.textures.get(index))
                .and_then(Option::as_ref)
                .map(|texture| texture.view.texture().size());
            let backing = bucket_extent(pixels.size, previous, max_dimension);
            layer.backing = Some(backing);
            self.instances
                .set_bounds(layer.instance, pixels.logical(scale));
            self.instances.set_image_uv(
                layer.instance,
                UvRect {
                    u1: pixels.size[0] as f32 / backing.width as f32,
                    v1: pixels.size[1] as f32 / backing.height as f32,
                    ..UvRect::FULL
                },
            );
            if let Some(id) = layer.color_matrix {
                let matrix = list
                    .color_matrix(id)
                    .ok_or(RenderError::InvalidDrawPayload)?;
                if *matrix == ColorMatrix::IDENTITY {
                    layer.color_matrix = None;
                } else {
                    let instance = layer.instance;
                    let clip = layer
                        .composite_clip
                        .map_or(0, |chain| self.materialize_clip(chain));
                    self.instances.set_layer_filter(instance, matrix, clip);
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct LayerTexture {
    pub(super) view: wgpu::TextureView,
    pub(super) binding: wgpu::BindGroup,
    pub(super) coverage: Option<LayerCoverage>,
    pub(super) scene_mask_binding: Option<wgpu::BindGroup>,
    scene_mask_parent: Option<usize>,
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
    cacheable: bool,
    confirmed: Option<[u32; 2]>,
}

impl LayerState {
    pub(super) fn resize(&mut self, count: usize, cacheable: bool) {
        self.textures.resize_with(count, || None);
        self.ready = false;
        self.cacheable = cacheable;
        self.confirmed = None;
    }

    pub(super) fn retire_replaced(&mut self, draws: &[LayerDraw]) {
        for (slot, layer) in self.textures.iter_mut().zip(draws) {
            if slot.as_ref().is_some_and(|old| {
                layer.backing != Some(old.view.texture().size())
                    || old.coverage.is_some() != layer.uses_parent_scene()
            }) {
                *slot = None;
            }
        }
        for (index, layer) in draws.iter().enumerate() {
            let parent = scene_mask_parent(layer, draws);
            let parent_retired = parent.is_some_and(|parent| self.textures[parent].is_none());
            if let Some(slot) = &mut self.textures[index]
                && (slot.scene_mask_parent != parent || parent_retired)
            {
                slot.scene_mask_binding = None;
                slot.scene_mask_parent = None;
            }
        }
    }
}

/// A recorded layer prepass. Confirm after checking that its submission was accepted.
/// Dropping or aborting an unconfirmed prepass makes the next prepass encode it again.
#[must_use = "submit the prepass encoder and confirm its submission"]
#[derive(Debug)]
pub struct LayerPrepass<'state> {
    state: &'state mut UiPassState,
    candidate: Option<[u32; 2]>,
    recorded: bool,
    staged_backdrop: bool,
}

impl LayerPrepass<'_> {
    /// The state to use for recording UI in the same encoder or in submission order.
    pub fn state(&self) -> &UiPassState {
        self.state
    }

    /// Acknowledges an accepted submission. Check errors before calling this method.
    /// A wgpu submission index alone does not prove acceptance.
    pub fn submitted(self, _submission: &wgpu::SubmissionIndex) {
        self.confirm_submitted();
    }

    /// Publishes the prepass after checking acceptance with [`crate::submit_checked`]
    /// or the caller's submission error scopes.
    pub fn confirm_submitted(mut self) {
        if let Some(extent) = self.candidate
            && let Some(layers) = &mut self.state.layers
        {
            layers.confirmed = Some(extent);
        }
        if self.staged_backdrop
            && let Some(backdrop) = &mut self.state.backdrop
        {
            backdrop.resolve_uploads(true);
        }
        self.recorded = false;
    }

    /// Rejects the prepass. Discard its encoder if it was never submitted.
    pub fn abort(self) {}
}

impl Drop for LayerPrepass<'_> {
    fn drop(&mut self) {
        if self.recorded {
            if let Some(layers) = &mut self.state.layers {
                layers.ready = false;
                layers.confirmed = None;
            }
            if let Some(backdrop) = &mut self.state.backdrop {
                if self.staged_backdrop {
                    backdrop.resolve_uploads(false);
                }
                backdrop.invalidate();
            }
        }
    }
}

fn scene_mask_parent(layer: &LayerDraw, draws: &[LayerDraw]) -> Option<usize> {
    (layer.blend_mode == BlendMode::DstIn)
        .then(|| layer.parent.checked_sub(1).map(|parent| parent as usize))
        .flatten()
        .filter(|&parent| draws[parent].uses_parent_scene())
}

impl UiPassState {
    pub(super) fn drop_compositing_targets(&mut self) {
        self.layers = None;
        self.backdrop = None;
    }

    fn offscreen_attachment_bytes(&self) -> u64 {
        let layers = self.layers.as_ref().map_or(0, |layers| {
            layers
                .textures
                .iter()
                .flatten()
                .map(|layer| {
                    let color = texture_bytes(layer.view.texture());
                    color
                        + layer.coverage.as_ref().map_or(0, |coverage| {
                            texture_bytes(coverage.view.texture())
                                + texture_bytes(coverage.seed.texture())
                        })
                })
                .sum()
        });
        layers
            + self
                .backdrop
                .as_ref()
                .map_or(0, |backdrop| backdrop.attachment_bytes())
    }
}

impl WgpuUiRenderer {
    /// Opts in to retaining a single top-level built-in quad layer across whole-prepare hits.
    /// Measure the baseline with [`Self::prepare_layers`] before choosing this path.
    pub fn prepare_layers_cached<'state>(
        &self,
        state: &'state mut UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        attachment_size: [u32; 2],
        source: BackdropSource<'_>,
    ) -> Result<LayerPrepass<'state>, RenderError> {
        self.check_recording_state(state)?;
        let candidate = state
            .layers
            .as_ref()
            .filter(|layers| layers.cacheable)
            .map(|_| attachment_size);
        let reused = candidate.is_some()
            && state
                .prepared
                .as_ref()
                .is_some_and(|frame| frame.whole_prepare_hit)
            && state
                .layers
                .as_ref()
                .is_some_and(|layers| layers.ready && layers.confirmed == candidate);
        if reused {
            state.last_stats.reset_prepasses();
            state.last_stats.peak_offscreen_attachment_bytes = state.offscreen_attachment_bytes();
        } else {
            self.prepare_layers(state, encoder, attachment_size, source)?;
        }
        Ok(LayerPrepass {
            state,
            candidate,
            recorded: !reused,
            staged_backdrop: false,
        })
    }

    /// Records isolated-layer and optional backdrop pre-passes before the main UI pass.
    /// Supply the main attachment's physical size and submit the pre-pass and UI in order.
    /// This uses the full attachment and scissor. For a narrower backdrop scissor, use
    /// [`Self::prepare_layers_with_viewport`].
    /// A `DstIn` layer masks earlier draws across its parent layer's full pixel footprint.
    /// At the root it masks only its declared bounds plus visible overflow, rounded to pixels.
    /// Ancestor clips still apply. Transparent source pixels, including an entirely empty mask,
    /// clear the destination within that footprint.
    /// `source` supplies the preceding scene when any backdrop is visible. With no visible
    /// isolated scopes or backdrop captures, this returns without encoding or allocating resources.
    /// To include host draws in the root capture, use [`Self::prepare_layers_with_slots`].
    /// Root custom materials replayed into a backdrop capture also need a pipeline for the
    /// single-sampled, depthless scene color target with the main target's cull mode.
    pub fn prepare_layers(
        &self,
        state: &mut UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        attachment_size: [u32; 2],
        source: BackdropSource<'_>,
    ) -> Result<(), RenderError> {
        self.prepare_layers_with_viewport(
            state,
            encoder,
            attachment_size,
            full_viewport(attachment_size),
            full_scissor(attachment_size),
            source,
        )
    }

    /// Records pre-passes using the viewport and scissor supplied to [`UiRenderPass`].
    /// Backdrop blur needs a full attachment viewport and the prepared screen projection.
    /// For a sub-viewport, render the scene and UI into a separate attachment of that size
    /// with a zero-origin viewport, then composite that attachment at the desired offset.
    /// For a full viewport with a narrower scissor, supply the same physical scissor to
    /// [`UiRenderPass::with_scissor`]. Only backdrop replay uses this scissor in the pre-pass.
    pub fn prepare_layers_with_viewport(
        &self,
        state: &mut UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        attachment_size: [u32; 2],
        viewport: [f32; 6],
        scissor: [u32; 4],
        source: BackdropSource<'_>,
    ) -> Result<(), RenderError> {
        self.prepare_layers_inner(
            state,
            encoder,
            (attachment_size, viewport, scissor),
            source,
            None,
            None,
        )
    }

    /// Records layer prepasses and replays visible root slots before a root scene reader.
    /// The callback may run again in the main pass. Use a replay-safe callback and a pipeline
    /// built for [`PassTargetKey::backdrop_prefix`], not the main pass's depth or MSAA state.
    pub fn prepare_layers_with_slots(
        &self,
        state: &mut UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        attachment_size: [u32; 2],
        source: BackdropSource<'_>,
        slots: impl for<'pass> FnMut(RenderSlotCall, &mut wgpu::RenderPass<'pass>),
    ) -> Result<(), RenderError> {
        self.prepare_layers_with_viewport_and_slots(
            state,
            encoder,
            attachment_size,
            (
                full_viewport(attachment_size),
                full_scissor(attachment_size),
            ),
            source,
            slots,
        )
    }

    /// Like [`Self::prepare_layers_with_viewport`], but also replays visible root slots using
    /// the same viewport and effective scissor as the main UI pass.
    pub fn prepare_layers_with_viewport_and_slots(
        &self,
        state: &mut UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        attachment_size: [u32; 2],
        (viewport, scissor): ([f32; 6], [u32; 4]),
        source: BackdropSource<'_>,
        mut slots: impl for<'pass> FnMut(RenderSlotCall, &mut wgpu::RenderPass<'pass>),
    ) -> Result<(), RenderError> {
        self.prepare_layers_inner(
            state,
            encoder,
            (attachment_size, viewport, scissor),
            source,
            None,
            Some(&mut slots),
        )
    }

    /// Records prepasses for a ring-prepared frame and stages any backdrop parameter changes
    /// in this encoder. Draw using the token's state in the same encoder, or submit the
    /// prepass before recording the main pass. Finish the ring before submission.
    pub fn prepare_layers_with_ring<'state>(
        &self,
        state: &'state mut UiPassState,
        upload: FrameRingUpload<'_>,
        attachment_size: [u32; 2],
        source: BackdropSource<'_>,
    ) -> Result<LayerPrepass<'state>, RenderError> {
        self.prepare_layers_staged(
            state,
            upload,
            (
                attachment_size,
                full_viewport(attachment_size),
                full_scissor(attachment_size),
            ),
            source,
            None,
        )
    }

    /// Like [`Self::prepare_layers_with_ring`], with explicit viewport, scissor and slot replay.
    pub fn prepare_layers_with_ring_and_slots<'state>(
        &self,
        state: &'state mut UiPassState,
        upload: FrameRingUpload<'_>,
        attachment_size: [u32; 2],
        (viewport, scissor): ([f32; 6], [u32; 4]),
        source: BackdropSource<'_>,
        mut slots: impl for<'pass> FnMut(RenderSlotCall, &mut wgpu::RenderPass<'pass>),
    ) -> Result<LayerPrepass<'state>, RenderError> {
        self.prepare_layers_staged(
            state,
            upload,
            (attachment_size, viewport, scissor),
            source,
            Some(&mut slots),
        )
    }

    fn prepare_layers_staged<'state>(
        &self,
        state: &'state mut UiPassState,
        upload: FrameRingUpload<'_>,
        region: ([u32; 2], [f32; 6], [u32; 4]),
        source: BackdropSource<'_>,
        slots: Option<&mut CaptureSlots<'_>>,
    ) -> Result<LayerPrepass<'state>, RenderError> {
        upload.ring.check_device(&self.device)?;
        self.prepare_layers_inner(
            state,
            upload.encoder,
            region,
            source,
            Some(upload.ring),
            slots,
        )
        .inspect_err(|_| {
            if let Some(layers) = &mut state.layers {
                layers.ready = false;
                layers.confirmed = None;
            }
            if let Some(backdrop) = &mut state.backdrop {
                backdrop.resolve_uploads(false);
                backdrop.invalidate();
            }
        })?;
        Ok(LayerPrepass {
            state,
            candidate: None,
            recorded: true,
            staged_backdrop: true,
        })
    }

    fn prepare_layers_inner(
        &self,
        state: &mut UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        (attachment_size, viewport, scissor): ([u32; 2], [f32; 6], [u32; 4]),
        source: BackdropSource<'_>,
        ring: Option<&mut crate::StagingRing>,
        slots: Option<&mut CaptureSlots<'_>>,
    ) -> Result<(), RenderError> {
        self.check_recording_state(state)?;
        let Some(frame) = &state.prepared else {
            return Ok(());
        };
        if frame.signature.sandbox.is_some()
            && (attachment_size != frame.pixel_extent || viewport != full_viewport(attachment_size))
        {
            return Err(RenderError::SandboxProjection);
        }
        state.last_stats.reset_prepasses();
        if state.layers.is_none() && state.backdrop.is_none() {
            return Ok(());
        }
        self.validate_attachment_size(attachment_size)?;
        let mut uploads = CaptureUploads {
            queue: frame.queue.clone(),
            ring,
        };
        let resident_before = state.offscreen_attachment_bytes();
        if let Some(backdrop) = &mut state.backdrop {
            validate_backdrop_viewport(attachment_size, viewport, scissor)?;
            validate_backdrop_extent(attachment_size, frame.viewport_size)?;
            backdrop.invalidate();
            backdrop.validate_root_capture(
                self,
                frame.signature.target,
                attachment_size,
                source,
            )?;
        }
        let layer_target = self.isolated_layer_target();
        if let Some(layers) = &mut state.layers {
            layers.ready = false;
            layers.confirmed = None;
            self.prepare_layer_textures(&state.geometry.layers.draws, layers, layer_target)?;
        }
        let mut layer_passes = 0;
        self.for_each_layer_pass(state, |view, target, batches| {
            layer_passes += 1;
            self.record_capture_pass(
                state,
                encoder,
                view,
                (target, LoadOp::Clear(Color::TRANSPARENT)),
                batches,
                None,
            )
        })?;
        state.last_stats.layer_pass_count = layer_passes;
        if state.backdrop.is_some() {
            self.prepare_root_backdrop(
                state,
                encoder,
                (attachment_size, scissor),
                source,
                &mut uploads,
                slots,
            )?;
        }
        if let Some(layers) = &mut state.layers {
            layers.ready = true;
        }
        state.last_stats.peak_offscreen_attachment_bytes =
            resident_before.max(state.offscreen_attachment_bytes());
        Ok(())
    }

    fn prepare_layer_textures(
        &self,
        draws: &[LayerDraw],
        layers: &mut LayerState,
        layer_target: Option<PassTargetKey>,
    ) -> Result<(), RenderError> {
        let textures = &mut layers.textures;
        for (index, layer) in draws.iter().enumerate() {
            if layer.pixels.is_none() {
                textures[index] = None;
                continue;
            }
            let layer_target = layer_target.ok_or(RenderError::UnsupportedLayerTarget)?;
            let extent = layer.backing.expect("visible layer backing");
            if textures[index].is_none() {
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
                textures[index] = Some(LayerTexture {
                    view,
                    binding,
                    coverage,
                    scene_mask_binding: None,
                    scene_mask_parent: None,
                });
            }
            if let Some(parent) = scene_mask_parent(layer, draws)
                && textures[index]
                    .as_ref()
                    .expect("allocated mask layer")
                    .scene_mask_binding
                    .is_none()
            {
                let binding = {
                    let mask_view = &textures[index].as_ref().expect("allocated mask layer").view;
                    let parent_seed = &textures[parent]
                        .as_ref()
                        .expect("allocated scene parent layer")
                        .coverage
                        .as_ref()
                        .expect("scene parent coverage")
                        .seed;
                    self.scene_mask_binding(mask_view, parent_seed)
                };
                let slot = textures[index].as_mut().expect("allocated mask layer");
                slot.scene_mask_binding = Some(binding);
                slot.scene_mask_parent = Some(parent);
            }
        }
        Ok(())
    }

    fn for_each_layer_pass(
        &self,
        state: &UiPassState,
        mut record: impl FnMut(
            &wgpu::TextureView,
            RecordTarget,
            Range<usize>,
        ) -> Result<(), RenderError>,
    ) -> Result<(), RenderError> {
        let Some(layers) = &state.layers else {
            return Ok(());
        };
        let scale = state
            .prepared
            .as_ref()
            .expect("prepared layers")
            .signature
            .scale;
        let layer_target = self.isolated_layer_target();
        for index in (0..layers.textures.len()).rev() {
            let layer = &state.geometry.layers.draws[index];
            let Some(pixels) = layer.pixels else {
                continue;
            };
            if !layer.has_backdrop {
                let layer_target = layer_target.ok_or(RenderError::UnsupportedLayerTarget)?;
                let view = &layers.textures[index]
                    .as_ref()
                    .expect("allocated isolated layer")
                    .view;
                record(
                    view,
                    RecordTarget::layer(layer_target, pixels, scale),
                    layer.batches.clone(),
                )?;
            }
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
        parents: &mut Vec<(LayerPass, usize)>,
        (uploads, mut slots): (&mut CaptureUploads<'_>, Option<&mut CaptureSlots<'_>>),
    ) -> Result<(), RenderError> {
        let frame = state.prepared.as_ref().expect("prepared layers");
        let scale = frame.signature.scale;
        let max_dimension = frame.max_texture_dimension;
        loop {
            if scope.cursor >= scope.end {
                let Some((parent, id)) = parents.pop() else {
                    break;
                };
                let end = scope.end;
                self.record_scope_prefix(state, encoder, &mut scope, end, &mut slots)?;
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
                        (
                            RecordTarget {
                                coverage_only: true,
                                scene_underlay: false,
                                ..scope.target
                            },
                            LoadOp::Clear(Color::TRANSPARENT),
                        ),
                        state.geometry.layers.draws[id].batches.clone(),
                        None,
                    )?;
                    state.last_stats.layer_pass_count += 1;
                }
                scope = parent;
                continue;
            }
            let index = scope.cursor;
            scope.cursor = self.next_batch(state, index);
            match state.resources[index] {
                BatchResources::Backdrop(id) => {
                    self.record_scope_prefix(state, encoder, &mut scope, index, &mut slots)?;
                    let (size, filters) = state
                        .backdrop
                        .as_mut()
                        .ok_or(RenderError::LayersNotPrepared)?
                        .capture(
                            self,
                            encoder,
                            (scope.view().texture(), uploads),
                            id,
                            state.geometry.backdrops[id],
                            (scope.target, scale, max_dimension),
                        )?;
                    state.last_stats.backdrop_copy(scope.view().texture(), size);
                    state.last_stats.filter_pass_count += filters;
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
                    if texture.coverage.is_some() {
                        self.record_scope_prefix(state, encoder, &mut scope, index, &mut slots)?;
                        let mask = state.layers.as_ref().expect("isolated layers").textures[id]
                            .as_ref()
                            .and_then(|texture| texture.coverage.as_ref())
                            .expect("scene-backed layer coverage");
                        state.backdrop.as_mut().expect("backdrop state").seed(
                            self,
                            encoder,
                            (id, uploads),
                            &scope,
                            &child,
                        )?;
                        encoder.copy_texture_to_texture(
                            child.view().texture().as_image_copy(),
                            mask.seed.texture().as_image_copy(),
                            attachment_extent(pixels.size),
                        );
                        state
                            .last_stats
                            .backdrop_copy(child.view().texture(), pixels.size);
                        state.last_stats.layer_pass_count += 1;
                        child.load = LoadOp::Load;
                        child.target.scene_underlay = true;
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
        state: &mut UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        scope: &mut LayerPass,
        end: usize,
        slots: &mut Option<&mut CaptureSlots<'_>>,
    ) -> Result<(), RenderError> {
        self.record_capture_pass(
            state,
            encoder,
            scope.view(),
            (scope.target, scope.load),
            scope.start..end,
            if scope.target.is_layer {
                None
            } else {
                slots.as_deref_mut()
            },
        )?;
        state.last_stats.layer_pass_count += 1;
        scope.start = end;
        scope.load = LoadOp::Load;
        Ok(())
    }

    fn record_capture_pass(
        &self,
        state: &UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        (target, load): (RecordTarget, LoadOp<Color>),
        batches: Range<usize>,
        slots: Option<&mut CaptureSlots<'_>>,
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
        pass.set_viewport(0.0, 0.0, width as f32, height as f32, 0.0, 1.0);
        let [x, y, width, height] = target.scissor;
        pass.set_scissor_rect(x, y, width, height);
        let mut recording =
            UiRenderPass::new(&mut pass, target.pixels.size).with_scissor(target.scissor);
        if let Some(callback) = slots {
            self.record_batches_with_slots(
                state,
                &mut recording,
                target,
                batches,
                Some(&mut |call, pass| callback(call, pass)),
            )
        } else {
            self.record_batches_with_slots(state, &mut recording, target, batches, None)
        }
    }
}

#[derive(Debug)]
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod prepass_tests {
    use fret_render::{
        AlphaMode, ClipShape, ColorTransfer, Corners, DrawCmd, GlyphKey, GlyphRunSource,
        PositionedGlyph, TextureId, TexturePaint, UiSurface, UvRect,
    };

    use super::*;
    use crate::{ExternalTextureDesc, GpuAdmissionLimits, GpuAdmissionResource};

    const SIZE: [u32; 2] = [128; 2];

    fn renderer_for_layers() -> (WgpuUiRenderer, wgpu::Queue, PassTargetKey) {
        let (adapter, device, queue) = super::super::noop_device();
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let format = wgpu::TextureFormat::Rgba16Float;
        let target = PassTargetKey::new(format);
        // Noop exposes no adapter format capabilities. Seed the pipeline for a
        // WebGPU-guaranteed format so these tests exercise the renderer and its
        // attachment lifecycle independently of hardware capability discovery.
        renderer.capabilities.isolated_layer_format = Some(format);
        renderer
            .pipelines
            .insert(target, renderer.shaders.pipelines(&device, target));
        (renderer, queue, target)
    }

    fn surface(side: f32) -> UiSurface {
        UiSurface::Offscreen {
            width: side,
            height: side,
            scale_factor: 1.0,
        }
    }

    fn layer(list: &mut DrawList, side: f32, children: impl FnOnce(&mut DrawList)) {
        let bounds = Rect::new(0.0, 0.0, side, side);
        list.push(DrawCmd::PushLayer {
            opacity: 0.75,
            blend_mode: BlendMode::SrcOver,
            bounds,
            color_matrix: None,
        });
        list.push_quad(
            bounds,
            UiColor::WHITE,
            Default::default(),
            1.0,
            Default::default(),
        );
        children(list);
        list.push(DrawCmd::PopLayer);
    }

    fn submit(renderer: &WgpuUiRenderer, state: &mut UiPassState, queue: &wgpu::Queue) {
        let mut encoder = renderer.device.create_command_encoder(&Default::default());
        renderer
            .prepare_layers(
                state,
                &mut encoder,
                SIZE,
                BackdropSource::Clear(Color::TRANSPARENT),
            )
            .unwrap();
        let submission_index = queue.submit([encoder.finish()]);
        renderer
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission_index),
                timeout: None,
            })
            .unwrap();
    }

    #[test]
    fn warmed_layer_preparation_and_submission_traversal_allocate_nothing() {
        let (mut renderer, queue, target) = renderer_for_layers();
        let mut state = renderer.create_pass_state();
        let mut list = DrawList::new();
        layer(&mut list, 96.0, |list| layer(list, 32.0, |_| {}));
        renderer
            .prepare(&mut state, &queue, &list, target, surface(128.0))
            .unwrap();
        submit(&renderer, &mut state, &queue);

        // Measure Fret's preparation and dispatch. The native encoder and queue allocate
        // their own command and submission storage even on the no-op backend.
        let allocations = allocation_counter::measure(|| {
            for _ in 0..16 {
                let stats = renderer
                    .prepare(&mut state, &queue, &list, target, surface(128.0))
                    .unwrap();
                assert_eq!(stats.instance_upload_bytes, 0);
                let target = renderer.isolated_layer_target();
                renderer
                    .prepare_layer_textures(
                        &state.geometry.layers.draws,
                        state.layers.as_mut().unwrap(),
                        target,
                    )
                    .unwrap();
                let mut passes = 0;
                renderer
                    .for_each_layer_pass(&state, |view, target, batches| {
                        assert_eq!(
                            target.pixels.size,
                            if passes == 0 { [32; 2] } else { [96; 2] }
                        );
                        assert!(view.texture().width() >= target.pixels.size[0]);
                        assert!(!batches.is_empty());
                        passes += 1;
                        Ok(())
                    })
                    .unwrap();
                assert_eq!(passes, 2);
            }
        });
        assert_eq!(allocations.count_total, 0, "{allocations:?}");
        submit(&renderer, &mut state, &queue);
    }

    #[test]
    fn admission_rejects_candidates_before_replacing_the_live_pass() {
        let (mut renderer, queue, target) = renderer_for_layers();
        let mut state = renderer.create_pass_state();
        let mut list = DrawList::new();
        layer(&mut list, 32.0, |_| {});
        renderer
            .prepare(&mut state, &queue, &list, target, surface(128.0))
            .unwrap();
        submit(&renderer, &mut state, &queue);
        let admitted = state.last_stats();
        let texture = state.layers.as_ref().unwrap().textures[0]
            .as_ref()
            .unwrap()
            .view
            .clone();

        list.clear();
        layer(&mut list, 2048.0, |list| {
            // Admission must run before the candidate can query or populate the atlas.
            list.push_glyph_run(
                &[PositionedGlyph {
                    key: GlyphKey {
                        size_px_q4: 256,
                        ..Default::default()
                    },
                    x: 10.0,
                    y: 30.0,
                }],
                UiColor::WHITE,
            );
            layer(list, 64.0, |_| {});
        });
        for (limits, expected) in [
            (
                GpuAdmissionLimits {
                    max_attachment_dimension: 1024,
                    ..Default::default()
                },
                (GpuAdmissionResource::AttachmentDimension, 2048, 1024),
            ),
            (
                GpuAdmissionLimits {
                    max_attachment_megapixels: 1,
                    ..Default::default()
                },
                (
                    GpuAdmissionResource::AttachmentSamples,
                    4_194_304,
                    1_000_000,
                ),
            ),
            (
                GpuAdmissionLimits {
                    max_offscreen_megapixels: 1,
                    ..Default::default()
                },
                (GpuAdmissionResource::OffscreenSamples, 4_194_304, 1_000_000),
            ),
            (
                GpuAdmissionLimits {
                    max_isolated_layers: 1,
                    ..Default::default()
                },
                (GpuAdmissionResource::IsolatedLayers, 2, 1),
            ),
            (
                GpuAdmissionLimits {
                    max_nesting_depth: 1,
                    ..Default::default()
                },
                (GpuAdmissionResource::NestingDepth, 2, 1),
            ),
        ] {
            renderer.set_gpu_admission_limits(limits);
            let error = renderer
                .prepare(&mut state, &queue, &list, target, surface(2048.0))
                .unwrap_err();
            assert!(
                matches!(error, RenderError::GpuAdmissionExceeded { resource, requested, limit }
                if (resource, requested, limit) == expected),
                "{error:?}"
            );
            assert_eq!(state.last_stats(), admitted);
            assert_eq!(state.layer_count(), 1);
            assert_eq!(renderer.glyph_atlas_page_count(), 0);
            let layers = state.layers.as_ref().unwrap();
            assert!(layers.ready);
            assert_eq!(layers.textures[0].as_ref().unwrap().view, texture);
        }
        submit(&renderer, &mut state, &queue);
    }
    #[test]
    fn implicit_texture_clips_share_admission_with_explicit_clips() {
        let (mut renderer, queue, target) = renderer_for_layers();
        let mut state = renderer.create_pass_state();
        let texture = attachment_texture(
            &renderer,
            "Texture clip regression",
            target.color_format(),
            attachment_extent([32; 2]),
            Usage::TEXTURE_BINDING,
        );
        let id = TextureId(9);
        renderer
            .register_external_texture(
                id,
                ExternalTextureDesc::from_texture(
                    texture,
                    ColorTransfer::Linear,
                    AlphaMode::Straight,
                    TextureSamplerDesc::LINEAR,
                ),
            )
            .unwrap();
        let mut list = DrawList::new();
        let bounds = Rect::new(0.0, 0.0, 32.0, 32.0);
        let corners = Corners::all(4.0);
        list.push_sprite(
            bounds,
            id,
            UvRect::FULL,
            UiColor::WHITE,
            TexturePaint::default(),
        );
        let admitted = renderer
            .prepare(&mut state, &queue, &list, target, surface(64.0))
            .unwrap();
        for (max_clip_paths, nested) in [(0, false), (1, true)] {
            renderer.set_gpu_admission_limits(GpuAdmissionLimits {
                max_clip_paths,
                ..Default::default()
            });
            list.clear();
            if nested {
                list.push(DrawCmd::PushClip(ClipShape::new(bounds, corners)));
                list.push_external_texture(bounds, id, UvRect::FULL, UiColor::WHITE, corners);
                list.push(DrawCmd::PopClip);
            } else {
                list.push_sprite(
                    bounds,
                    id,
                    UvRect::FULL,
                    UiColor::WHITE,
                    TexturePaint {
                        corners,
                        ..Default::default()
                    },
                );
            }
            assert!(matches!(
                renderer.prepare(&mut state, &queue, &list, target, surface(64.0)),
                Err(RenderError::GpuAdmissionExceeded { resource: GpuAdmissionResource::ClipPaths, requested, limit })
                    if limit == u64::from(max_clip_paths) && requested == limit + 1
            ));
            assert_eq!(state.last_stats(), admitted);
        }
    }

    #[test]
    fn reusable_empty_payload_validates_glyph_ranges_and_skips_empty_runs() {
        let (mut renderer, queue, target) = renderer_for_layers();
        let mut state = renderer.create_pass_state();
        let mut list = DrawList::new();
        let bounds = Rect::new(0.0, 0.0, 32.0, 32.0);
        list.push(DrawCmd::PushClip(ClipShape::rect(bounds)));
        list.push_glyph_pass(
            GlyphRunSource::Text { start: 0, count: 1 },
            UiColor::WHITE,
            [0.0; 2],
            0.0,
        );
        list.push(DrawCmd::PopClip);
        assert!(matches!(
            renderer.prepare(&mut state, &queue, &list, target, surface(64.0)),
            Err(RenderError::InvalidGlyphRange)
        ));

        list.clear();
        list.push(DrawCmd::PushLayer {
            opacity: 0.75,
            blend_mode: BlendMode::SrcOver,
            bounds,
            color_matrix: None,
        });
        list.push_glyph_pass(
            GlyphRunSource::Text { start: 0, count: 0 },
            UiColor::WHITE,
            [0.0; 2],
            0.0,
        );
        list.push(DrawCmd::PopLayer);
        let stats = renderer
            .prepare(&mut state, &queue, &list, target, surface(64.0))
            .unwrap();
        assert_eq!(stats.glyph_instances, 0);
        assert_eq!(state.layer_count(), 0);
        assert_eq!(renderer.glyph_atlas_page_count(), 0);
    }

    #[test]
    fn admitted_layer_replacement_retires_old_backing_before_allocating() {
        let (mut renderer, queue, target) = renderer_for_layers();
        renderer.set_gpu_admission_limits(GpuAdmissionLimits {
            max_offscreen_megapixels: 5,
            ..Default::default()
        });
        let mut state = renderer.create_pass_state();
        let mut list = DrawList::new();
        layer(&mut list, 1024.0, |_| {});
        layer(&mut list, 32.0, |_| {});
        renderer
            .prepare(&mut state, &queue, &list, target, surface(2048.0))
            .unwrap();
        submit(&renderer, &mut state, &queue);
        let slots = &state.layers.as_ref().unwrap().textures;
        assert_eq!(slots[0].as_ref().unwrap().view.texture().width(), 1024);
        let unchanged = slots[1].as_ref().unwrap().view.clone();

        list.clear();
        layer(&mut list, 2048.0, |_| {});
        layer(&mut list, 32.0, |_| {});
        renderer
            .prepare(&mut state, &queue, &list, target, surface(2048.0))
            .unwrap();
        let slots = &state.layers.as_ref().unwrap().textures;
        assert!(slots[0].is_none());
        assert_eq!(slots[1].as_ref().unwrap().view, unchanged);
        submit(&renderer, &mut state, &queue);
        assert_eq!(
            state.layers.as_ref().unwrap().textures[0]
                .as_ref()
                .unwrap()
                .view
                .texture()
                .width(),
            2048
        );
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
        if current >= next && current <= limit && current < next.saturating_mul(4) {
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

pub(super) fn texture_bytes(texture: &wgpu::Texture) -> u64 {
    u64::from(texture.width())
        * u64::from(texture.height())
        * u64::from(texture.format().block_copy_size(None).unwrap_or(0))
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
