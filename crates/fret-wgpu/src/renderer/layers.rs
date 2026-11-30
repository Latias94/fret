//! Compile paint scopes into texture-backed groups and record their dependency-ordered pre-pass.

use std::ops::Range;

use fret_render::{BlendMode, ColorTransfer, Rect};
use wgpu::{Color, LoadOp, TextureUsages as Usage};

use super::{
    BackdropSource, BatchKey, BatchResources, Bounds, ClipState, Geometry, IDENTITY, Matrix,
    PassTargetKey, Pipeline, PreparedPass, QuadInstance, RenderError, TextureSamplerDesc,
    UiPassState, WgpuUiRenderer, mul, ortho_projection, texture_binding,
};
use crate::batch::Batch;

/// The color attachment contract for custom materials drawn inside an isolated layer.
pub const ISOLATED_LAYER_TARGET: PassTargetKey =
    PassTargetKey::new(wgpu::TextureFormat::Rgba16Float, None, 1);

pub(super) fn batch_target(target: PassTargetKey, scope: u32) -> PassTargetKey {
    if scope == 0 {
        target
    } else {
        ISOLATED_LAYER_TARGET
    }
}

#[derive(Debug, Clone, Copy)]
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
        }
    }

    fn layer(pixels: PixelRegion, scale: f32) -> Self {
        let rect = pixels.logical(scale);
        let mut translation = IDENTITY;
        translation[3] = [-rect.x, -rect.y, 0.0, 1.0];
        let mut projection = ortho_projection(rect.width, rect.height);
        projection[2] = [0.0; 4];
        Self {
            key: ISOLATED_LAYER_TARGET,
            view_proj: mul(projection, translation),
            pixels,
            hdr_white_scale: 1.0,
            target_encoding: ColorTransfer::Linear,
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
    pub(super) blend_mode: BlendMode,
    pub(super) pixels: Option<PixelRegion>,
    pub(super) batches: Range<usize>,
}

#[derive(Debug, Default)]
pub(super) struct LayerGeometry {
    scope: u32,
    pub(super) draws: Vec<LayerDraw>,
}

impl LayerGeometry {
    pub(super) fn clear(&mut self) {
        self.scope = 0;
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

    pub(super) fn depths(&self) -> Option<[usize; 2]> {
        self.current().map(|index| self.draws[index].depths)
    }

    pub(super) fn include(&mut self, visible: Bounds) {
        if let Some(index) = self.current() {
            let bounds = &mut self.draws[index].bounds;
            *bounds = Some(bounds.map_or(visible, |prior| prior.union(visible)));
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
        bounds: Option<Bounds>,
        clip: ClipState,
    ) {
        let index = self.layers.count() as u32;
        let mut key = BatchKey::quad(Pipeline::Layer(index), 0);
        key.scope = self.layers.scope;
        // The composite is a paint-order barrier. Children accumulate its actual footprint as
        // they are collected, including shadows and visible overflow beyond the sizing hint.
        self.batcher.push(key, clip.rect);
        self.layers.draws.push(LayerDraw {
            parent: key.scope,
            depths: [self.clips.len(), self.transform_stack.len()],
            instance: self.instances.len(),
            end_instance: 0,
            bounds,
            blend_mode,
            pixels: None,
            batches: 0..0,
        });
        self.layers.scope = index + 1;
        let opacity = 0.0_f32.max(opacity).min(1.0);
        self.instances.push(QuadInstance {
            clip_rect: clip.rect.as_array(),
            params: [
                [1.0, 1.0, 1.0, opacity],
                [0.0, 0.0, 1.0, 1.0],
                [1.0, 0.0, 0.0, 0.0],
                [0.0; 4],
                [0.0; 4],
            ],
            ..QuadInstance::default()
        });
    }

    pub(super) fn pop_layer(&mut self, frame: &PreparedPass) -> Result<(), RenderError> {
        let index = self
            .layers
            .current()
            .ok_or(RenderError::UnbalancedDrawList)?;
        let layer = &mut self.layers.draws[index];
        if layer.depths != [self.clips.len(), self.transform_stack.len()] {
            return Err(RenderError::UnbalancedDrawList);
        }
        layer.end_instance = self.instances.len();
        self.layers.scope = layer.parent;
        layer.pixels = layer
            .bounds
            .and_then(|bounds| PixelRegion::crop(bounds, frame));
        if let Some(pixels) = layer.pixels {
            let rect = pixels.logical(frame.signature.scale);
            self.instances[layer.instance].bounds = bytemuck::cast(rect);
            self.layers.include(Bounds::from_rect(rect));
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct LayerTexture {
    texture: wgpu::Texture,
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
    /// `source` is read only when a root backdrop needs the preceding scene. With no isolated
    /// scopes or backdrop captures, this returns without encoding or allocating resources.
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
            backdrop.ready = false;
        }
        let Some(frame) = &state.prepared else {
            return Ok(());
        };
        self.validate_attachment_size(attachment_size)?;
        let scale = frame.signature.scale;
        for index in (0..state.geometry.layers.count()).rev() {
            let layer = &state.geometry.layers.draws[index];
            let batches = layer.batches.clone();
            let cache = &mut state.layers.as_mut().expect("layer state").textures[index];
            let Some(pixels) = layer.pixels else {
                *cache = None;
                continue;
            };
            self.validate_attachment_size(pixels.size)?;
            let extent = attachment_extent(pixels.size);
            if cache
                .as_ref()
                .is_none_or(|old| old.texture.size() != extent)
            {
                let texture = attachment_texture(
                    self,
                    "Fret isolated layer",
                    ISOLATED_LAYER_TARGET.color_format,
                    extent,
                    Usage::RENDER_ATTACHMENT | Usage::TEXTURE_BINDING | Usage::COPY_SRC,
                );
                let binding = texture_binding(
                    &self.device,
                    &self.textures_layout,
                    &self.samplers[&TextureSamplerDesc::LINEAR],
                    &texture.create_view(&Default::default()),
                );
                *cache = Some(LayerTexture { texture, binding });
            }
            let texture = cache
                .as_ref()
                .expect("allocated isolated layer")
                .texture
                .clone();
            self.record_captures(
                state,
                encoder,
                LayerPass {
                    target: RecordTarget::layer(pixels, scale),
                    texture: &texture,
                    load: LoadOp::Clear(Color::TRANSPARENT),
                    batches,
                    isolated: true,
                },
            );
        }
        if self
            .next_backdrop(state, 0..state.resources.len())
            .is_some()
        {
            self.prepare_root_backdrop(state, encoder, attachment_size, source)?;
        }
        if let Some(layers) = &mut state.layers {
            layers.ready = true;
        }
        if let Some(backdrop) = &mut state.backdrop {
            backdrop.ready = true;
        }
        Ok(())
    }

    pub(super) fn next_batch(&self, state: &UiPassState, index: usize) -> usize {
        match state.resources[index] {
            BatchResources::Layer(id) => state.geometry.layers.draws[id].batches.end,
            _ => index + 1,
        }
    }

    fn next_backdrop(&self, state: &UiPassState, batches: Range<usize>) -> Option<(usize, usize)> {
        state.backdrop.as_ref()?;
        let mut index = batches.start;
        while index < batches.end {
            if let BatchResources::Backdrop(id) = state.resources[index] {
                return Some((index, id));
            }
            index = self.next_batch(state, index);
        }
        None
    }

    pub(super) fn record_captures(
        &self,
        state: &mut UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        scope: LayerPass<'_>,
    ) {
        let LayerPass {
            target,
            texture,
            mut load,
            batches,
            isolated,
        } = scope;
        let view = texture.create_view(&Default::default());
        let mut start = batches.start;
        let mut next = start;
        while let Some((index, id)) = self.next_backdrop(state, next..batches.end) {
            let snapshot = state.backdrop.as_mut().expect("backdrop state").snapshot(
                self,
                id,
                texture.format(),
                texture.size(),
            );
            self.record_capture_pass(state, encoder, &view, target, load, start..index);
            encoder.copy_texture_to_texture(
                texture.as_image_copy(),
                snapshot.as_image_copy(),
                texture.size(),
            );
            load = LoadOp::Load;
            start = index;
            next = index + 1;
        }
        if isolated {
            self.record_capture_pass(state, encoder, &view, target, load, start..batches.end);
        }
    }

    fn record_capture_pass(
        &self,
        state: &UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        target: RecordTarget,
        load: LoadOp<Color>,
        batches: Range<usize>,
    ) {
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
        self.record_batches(state, &mut pass, target, batches);
    }
}

pub(super) struct LayerPass<'a> {
    pub(super) target: RecordTarget,
    pub(super) texture: &'a wgpu::Texture,
    pub(super) load: LoadOp<Color>,
    pub(super) batches: Range<usize>,
    pub(super) isolated: bool,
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
