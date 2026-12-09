//! Rasterize Vello scenes and composite them with
//! [`DrawCmd::ExternalTexture`](fret_render::DrawCmd::ExternalTexture).
//!
//! Record the dirty layers and the UI pass in one encoder. Use [`VelloPrepass::uv_rect`] for
//! each draw and [`VelloPrepass::stage_registry`] to make candidates visible to a scoped UI
//! texture registry. Acknowledge a successful submission to publish the layer revisions.

mod target;

use fret_render::UvRect;
use rustc_hash::FxHashMap;

use crate::{ExternalTextureDesc, RenderError};
use target::{LayerTarget, TargetConversion};
pub use vello_gpu;

/// Identifier in a Vello layer cache. The caller assigns texture IDs for UI sampling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VelloLayerId(pub u32);

/// Format of a compositable Vello layer.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VelloLayerFormat {
    /// The native premultiplied sRGB output of Vello in an unorm texture.
    #[default]
    Rgba8Unorm,
    /// Linear premultiplied samples exposed through an sRGB view.
    Rgba8UnormSrgb,
    /// Linear premultiplied samples in a floating-point texture for HDR compositing.
    Rgba16Float,
}

impl VelloLayerFormat {
    fn texture_format(self) -> wgpu::TextureFormat {
        match self {
            Self::Rgba8Unorm => wgpu::TextureFormat::Rgba8Unorm,
            Self::Rgba8UnormSrgb => wgpu::TextureFormat::Rgba8UnormSrgb,
            Self::Rgba16Float => wgpu::TextureFormat::Rgba16Float,
        }
    }
}

/// Allocation and sampling options for a Vello layer.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct VelloLayerOptions {
    /// Color format and encoding used when exposing the layer for sampling.
    pub format: VelloLayerFormat,
    /// Use an internal `Depth24Plus` attachment to reduce Vello's overdraw.
    pub depth: bool,
    /// Build and trilinearly sample a full mip chain in linear premultiplied color.
    /// This also makes `Rgba8Unorm` layers expose linear samples.
    pub mipmaps: bool,
}

impl VelloLayerOptions {
    fn linear_output(self) -> bool {
        self.mipmaps || self.format != VelloLayerFormat::Rgba8Unorm
    }
}

/// Errors from encoding a Vello layer.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum VelloLayerError {
    /// The scene has a zero dimension or exceeds the device's 2D texture limit.
    #[error("invalid Vello layer size {width}x{height}, expected dimensions in 1..={limit}")]
    InvalidSize {
        /// Requested scene width in pixels.
        width: u16,
        /// Requested scene height in pixels.
        height: u16,
        /// Maximum dimension supported by the device.
        limit: u32,
    },
    /// The batch has already failed and its encoder must be discarded.
    #[error("Vello prepass was aborted by a render error")]
    Aborted,
    /// Vello failed to encode the scene.
    #[error(transparent)]
    Render(#[from] vello_gpu::RenderError),
    /// Staging the rendered layer in Fret's texture registry failed.
    #[error(transparent)]
    Texture(#[from] RenderError),
}

#[derive(Debug)]
struct CachedLayer {
    revision: u64,
    size: [u16; 2],
    options: VelloLayerOptions,
    target: LayerTarget,
}

impl CachedLayer {
    fn uv_rect(&self) -> UvRect {
        let [width, height] = self.size.map(f32::from);
        let backing = self.target.texture.texture();
        UvRect {
            u1: width / backing.width() as f32,
            v1: height / backing.height() as f32,
            ..UvRect::FULL
        }
    }
}

#[derive(Debug)]
struct Backend {
    renderer: vello_gpu::Renderer,
    // Keep this instance private. Even if Cargo unifies vello_gpu/text, its out-of-encoder
    // atlas writes and submits stay dormant until glyph runs initialize these resources.
    resources: vello_gpu::Resources,
    needs_reset: bool,
}

/// A shared Vello renderer and its cached layer textures, all on one device and queue.
#[derive(Debug)]
pub struct VelloLayerRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    backend: Option<Box<Backend>>,
    conversion: TargetConversion,
    layers: FxHashMap<VelloLayerId, CachedLayer>,
}

impl VelloLayerRenderer {
    /// Creates an empty cache. Vello GPU resources are initialized on the first render.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        Self {
            device: device.clone(),
            queue: queue.clone(),
            backend: None,
            conversion: TargetConversion::default(),
            layers: FxHashMap::default(),
        }
    }

    /// Begins recording a batch of layers into one caller-owned encoder.
    pub fn begin_prepass(&mut self) -> VelloPrepass<'_> {
        VelloPrepass {
            renderer: self,
            used_backend: false,
            pending: FxHashMap::default(),
            aborted: false,
        }
    }

    /// Returns the descriptor for the last submitted revision of a layer.
    pub fn external_texture(&self, id: VelloLayerId) -> Option<&ExternalTextureDesc> {
        self.layers.get(&id).map(|layer| &layer.target.texture)
    }

    /// Returns the sampling region for the last submitted revision of a layer.
    pub fn uv_rect(&self, id: VelloLayerId) -> Option<UvRect> {
        self.layers.get(&id).map(CachedLayer::uv_rect)
    }

    /// Evicts a layer immediately. Retire the corresponding UI registration as well.
    /// Use [`VelloPrepass::remove`] to make an eviction part of a frame transaction.
    #[must_use]
    pub fn remove(&mut self, id: VelloLayerId) -> bool {
        self.layers.remove(&id).is_some()
    }

    /// Evicts all cached layers and returns their IDs for retirement from the UI registry.
    /// Vello's shared rendering resources remain available for reuse.
    pub fn clear(&mut self) -> Vec<VelloLayerId> {
        self.layers.drain().map(|(id, _)| id).collect()
    }

    /// Evicts all layers and releases shared Vello and conversion resources.
    /// The returned IDs identify the UI registrations to retire.
    pub fn reset_and_shrink(&mut self) -> Vec<VelloLayerId> {
        let ids = self.clear();
        self.layers.shrink_to_fit();
        self.backend = None;
        self.conversion = TargetConversion::default();
        ids
    }
}

/// A batch of Vello layer updates awaiting one submission.
///
/// Submit and acknowledge the encoder to commit the batch. To abandon the batch, drop the
/// prepass and discard the encoder or command buffer. Keep any candidate texture registrations
/// in a scoped transaction until the submission succeeds.
#[derive(Debug)]
#[must_use = "acknowledge submission of the encoder to publish the layer revisions"]
pub struct VelloPrepass<'a> {
    renderer: &'a mut VelloLayerRenderer,
    used_backend: bool,
    pending: FxHashMap<VelloLayerId, Option<CachedLayer>>,
    aborted: bool,
}

impl<'a> VelloPrepass<'a> {
    /// Reports whether rendering this layer would encode new vector work.
    pub fn needs_render(
        &self,
        id: VelloLayerId,
        revision: u64,
        size: [u16; 2],
        options: VelloLayerOptions,
    ) -> bool {
        !self.aborted
            && self.layer(id).is_none_or(|layer| {
                layer.revision != revision || layer.size != size || layer.options != options
            })
    }

    /// Records a dirty scene in the batch's encoder on the renderer's device.
    ///
    /// A matching revision, scene size, and options skips rendering. Change `revision` when
    /// the scene or sampled inputs change. The result is `true` when the sampled view changes.
    /// Use [`Self::uv_rect`] even if the view is reused across a resize.
    ///
    /// Path-based glyphs and external images can be recorded in a scene. Atlas-backed glyphs
    /// require Vello resources associated with their recorder and are unsupported by this cache.
    ///
    /// Invalid sizes leave the batch open. An upstream render error aborts the entire batch.
    /// Discard its encoder so recorded updates to previously submitted views are rolled back.
    pub fn render(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        id: VelloLayerId,
        revision: u64,
        scene: &vello_gpu::Scene,
        texture_bindings: &vello_gpu::TextureBindings,
        options: VelloLayerOptions,
    ) -> Result<bool, VelloLayerError> {
        if self.aborted {
            return Err(VelloLayerError::Aborted);
        }
        let size @ [width, height] = [scene.width(), scene.height()];
        let limit = self.renderer.device.limits().max_texture_dimension_2d;
        if size
            .into_iter()
            .any(|side| side == 0 || u32::from(side) > limit)
        {
            return Err(VelloLayerError::InvalidSize {
                width,
                height,
                limit,
            });
        }

        if !self.needs_render(id, revision, size, options) {
            return Ok(false);
        }
        let previous = self.layer(id);
        let old_backing = previous.map(|layer| layer.target.texture.texture().size());
        let backing = target::backing_size(size, old_backing, limit);
        // Two extents of the same layer encoded together need separate uniform storage.
        let reused_in_encoder = self.pending.contains_key(&id);
        let reusable = previous.filter(|layer| {
            layer.options == options
                && old_backing == Some(backing)
                && (!reused_in_encoder || layer.size == size)
        });
        let reused_target = reusable.map(|layer| layer.target.clone());
        let view_changed = reused_target.is_none();
        let renderer = &mut *self.renderer;
        let raster = renderer.conversion.raster_view(&renderer.device, backing);
        let target = reused_target.unwrap_or_else(|| {
            renderer
                .conversion
                .layer_target(&renderer.device, backing, options, &raster)
        });
        let backend = renderer.backend.get_or_insert_with(|| {
            let (renderer, resources) = vello_gpu::Renderer::new(
                &renderer.device,
                &renderer.queue,
                &vello_gpu::RenderTargetConfig {
                    format: raster.texture().format(),
                    width,
                    height,
                },
            );
            Box::new(Backend {
                renderer,
                resources,
                needs_reset: false,
            })
        });
        // Vello marks staged uploads as synced while recording. A previous abandoned batch
        // may have skipped those uploads. Reset the caches on reuse, preserving pipelines.
        if !self.used_backend && backend.needs_reset {
            backend.renderer.reset_and_shrink(&mut backend.resources);
        }
        backend.needs_reset = true;
        self.used_backend = true;
        if let Err(error) = backend.renderer.render(
            scene,
            &mut backend.resources,
            encoder,
            vello_gpu::RenderTarget {
                view: &raster,
                depth_view: target.depth.as_ref(),
            },
            texture_bindings,
            vello_gpu::RenderOptions::default(),
        ) {
            self.pending.clear();
            self.aborted = true;
            return Err(error.into());
        }
        renderer.conversion.write(
            &renderer.device,
            &renderer.queue,
            encoder,
            &target,
            size.map(u32::from),
        );
        self.pending.insert(
            id,
            Some(CachedLayer {
                revision,
                size,
                options,
                target,
            }),
        );
        Ok(view_changed)
    }

    /// Schedules an eviction and hides the layer from this prepass. Dropping the batch rolls
    /// back the eviction. A later render of the same ID in this batch supersedes it.
    #[must_use]
    pub fn remove(&mut self, id: VelloLayerId) -> bool {
        if self.aborted || self.layer(id).is_none() {
            return false;
        }
        if self.renderer.layers.contains_key(&id) {
            self.pending.insert(id, None);
        } else {
            self.pending.remove(&id);
        }
        true
    }

    /// Returns the candidate descriptor or the last submitted descriptor for a clean layer.
    pub fn external_texture(&self, id: VelloLayerId) -> Option<&ExternalTextureDesc> {
        self.layer(id).map(|layer| &layer.target.texture)
    }

    /// Returns the candidate sampling region, including changes within the same backing bucket.
    pub fn uv_rect(&self, id: VelloLayerId) -> Option<UvRect> {
        self.layer(id).map(CachedLayer::uv_rect)
    }

    /// Passes each final view replacement (`Some`) or eviction (`None`) to a scoped UI texture
    /// registry. The caller maps Vello IDs to UI texture IDs and publishes the registry after
    /// successful submission. On a staging error, drop the encoder and registry transaction.
    ///
    /// Same-view redraws need no registry update. The returned batch can only be acknowledged
    /// or dropped, so the staged entries cannot change while encoding the UI pass.
    pub fn stage_registry(
        self,
        mut stage: impl FnMut(VelloLayerId, Option<ExternalTextureDesc>) -> Result<(), RenderError>,
    ) -> Result<VelloStagedPrepass<'a>, VelloLayerError> {
        for (id, desc) in self.registry_changes()? {
            stage(id, desc)?;
        }
        Ok(VelloStagedPrepass(self))
    }

    /// Stages the final view changes with an async texture registry, including on browser WebGPU.
    pub async fn stage_registry_async(
        self,
        mut stage: impl AsyncFnMut(VelloLayerId, Option<ExternalTextureDesc>) -> Result<(), RenderError>,
    ) -> Result<VelloStagedPrepass<'a>, VelloLayerError> {
        for (id, desc) in self.registry_changes()? {
            stage(id, desc).await?;
        }
        Ok(VelloStagedPrepass(self))
    }

    fn registry_changes(
        &self,
    ) -> Result<
        impl Iterator<Item = (VelloLayerId, Option<ExternalTextureDesc>)> + '_,
        VelloLayerError,
    > {
        if self.aborted {
            return Err(VelloLayerError::Aborted);
        }
        Ok(self
            .pending
            .iter()
            .filter_map(|(&id, candidate)| match candidate {
                Some(layer) => {
                    let desc = &layer.target.texture;
                    self.renderer
                        .external_texture(id)
                        .is_none_or(|old| old.view() != desc.view())
                        .then(|| (id, Some(desc.clone())))
                }
                None => Some((id, None)),
            }))
    }

    /// Commits this batch after successful submission. An aborted batch has nothing to commit.
    /// Use [`Self::stage_registry`] first when a UI texture registry needs the candidate views
    /// in the same encoder.
    pub fn submitted(self, _submission: &wgpu::SubmissionIndex) {
        if self.aborted {
            return;
        }
        if let Some(backend) = self.renderer.backend.as_mut().filter(|_| self.used_backend) {
            backend.needs_reset = false;
        }
        for (id, layer) in self.pending {
            if let Some(layer) = layer {
                self.renderer.layers.insert(id, layer);
            } else {
                self.renderer.layers.remove(&id);
            }
        }
    }

    fn layer(&self, id: VelloLayerId) -> Option<&CachedLayer> {
        match self.pending.get(&id) {
            Some(candidate) => candidate.as_ref(),
            None => self.renderer.layers.get(&id),
        }
    }
}

/// A Vello prepass with its final descriptor changes staged in the caller's registry guard.
#[derive(Debug)]
#[must_use = "acknowledge submission of the encoder to publish the layer revisions"]
pub struct VelloStagedPrepass<'a>(VelloPrepass<'a>);

impl VelloStagedPrepass<'_> {
    /// Commits the layer revisions after successful submission of the caller's encoder.
    pub fn submitted(self, submission: &wgpu::SubmissionIndex) {
        self.0.submitted(submission);
    }
}
