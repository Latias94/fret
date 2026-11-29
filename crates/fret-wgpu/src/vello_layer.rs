//! Rasterize Vello scenes before a Fret UI pass, then composite them with
//! [`DrawCmd::ExternalTexture`](fret_render::DrawCmd::ExternalTexture).
//!
//! Reserve a [`VelloLayerId`] for each layer. Register its descriptor with
//! [`WgpuUiRenderer::register_external_texture`](crate::WgpuUiRenderer::register_external_texture)
//! on first use and whenever the view changes. Record all dirty layers and then the UI pass in
//! the same encoder. Call [`VelloPrepass::submitted`] after submitting that encoder to the queue.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

use fret_render::{AlphaMode, ColorTransfer};
use rustc_hash::FxHashMap;

use crate::ExternalTextureDesc;

/// The reserved texture ID used to composite this layer in the UI pass.
pub use fret_render::TextureId as VelloLayerId;
pub use vello_gpu;

// Vello writes premultiplied sRGB values. A UNORM view lets Fret decode them after unpremultiplying.
const LAYER_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
type VelloBackend = (vello_gpu::Renderer, vello_gpu::Resources);

/// Errors from encoding a Vello layer.
#[derive(Debug, thiserror::Error)]
pub enum VelloLayerError {
    /// The scene has a zero dimension or exceeds the device's 2D texture limit.
    #[error("invalid Vello layer size {width}x{height}, expected dimensions in 1..={limit}")]
    InvalidSize { width: u16, height: u16, limit: u32 },
    #[error(transparent)]
    Render(#[from] vello_gpu::RenderError),
}

#[derive(Debug)]
struct CachedLayer {
    revision: u64,
    texture: ExternalTextureDesc,
}

/// A shared Vello renderer and its cached layer textures, all on one device and queue.
#[derive(Debug)]
pub struct VelloLayerRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    backend: Option<Box<VelloBackend>>,
    layers: FxHashMap<VelloLayerId, CachedLayer>,
}

impl VelloLayerRenderer {
    /// Creates an empty cache. Vello GPU resources are initialized on the first render.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        Self {
            device: device.clone(),
            queue: queue.clone(),
            backend: None,
            layers: FxHashMap::default(),
        }
    }

    /// Begins recording a batch of layers into one caller-owned encoder.
    pub fn begin_prepass(&mut self) -> VelloPrepass<'_> {
        VelloPrepass {
            renderer: self,
            backend: None,
            pending: FxHashMap::default(),
        }
    }

    /// Returns the descriptor for the last submitted revision of a layer.
    pub fn external_texture(&self, id: VelloLayerId) -> Option<&ExternalTextureDesc> {
        self.layers.get(&id).map(|layer| &layer.texture)
    }

    /// Evicts a layer. Remove its registration with
    /// [`WgpuUiRenderer::unregister_external_texture`](crate::WgpuUiRenderer::unregister_external_texture)
    /// when retiring the ID from the UI. Existing views and leases keep the texture alive.
    pub fn remove(&mut self, id: VelloLayerId) -> bool {
        self.layers.remove(&id).is_some()
    }
}

/// A batch of Vello layer updates awaiting one submission.
///
/// Call [`Self::submitted`] after submitting the encoder. To abandon the batch, drop it and
/// discard the encoder or command buffer. Each layer keeps its last submitted revision. If the
/// UI registry was updated with a pending view, restore the committed descriptor or unregister
/// the ID if it was new.
#[derive(Debug)]
#[must_use = "acknowledge submission of the encoder to cache the layer revisions"]
pub struct VelloPrepass<'a> {
    renderer: &'a mut VelloLayerRenderer,
    backend: Option<Box<VelloBackend>>,
    pending: FxHashMap<VelloLayerId, CachedLayer>,
}

impl VelloPrepass<'_> {
    /// Records a dirty layer into the batch's encoder, which must belong to the renderer's device.
    ///
    /// Scene dimensions are in texture pixels. A matching revision and size skips rendering.
    /// Change `revision` when the scene or any inputs it samples change. A new revision at the
    /// same size redraws the existing view. `Ok(true)` requests registration of a new or resized
    /// view with the UI renderer. `Ok(false)` keeps the existing view.
    ///
    /// An invalid size leaves earlier work intact. After a Vello render error, discard the
    /// encoder and drop the pre-pass.
    pub fn render(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        id: VelloLayerId,
        revision: u64,
        scene: &vello_gpu::Scene,
        texture_bindings: &vello_gpu::TextureBindings,
    ) -> Result<bool, VelloLayerError> {
        let (width, height) = (scene.width(), scene.height());
        let (width_px, height_px) = (u32::from(width), u32::from(height));
        let limit = self.renderer.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width_px > limit || height_px > limit {
            return Err(VelloLayerError::InvalidSize {
                width,
                height,
                limit,
            });
        }

        let reusable = self.layer(id).filter(|layer| {
            let texture = layer.texture.view.texture();
            texture.width() == width_px && texture.height() == height_px
        });
        if reusable.is_some_and(|layer| layer.revision == revision) {
            return Ok(false);
        }
        let view_changed = reusable.is_none();
        let texture = reusable.map_or_else(
            || layer_texture(&self.renderer.device, width_px, height_px),
            |layer| layer.texture.clone(),
        );

        // Vello's WGPU path without text stages uploads in the encoder. Scratch can be reused
        // in command order, but the backend's upload state is valid only after submission.
        let mut backend = self
            .backend
            .take()
            .or_else(|| self.renderer.backend.take())
            .unwrap_or_else(|| {
                Box::new(vello_gpu::Renderer::new(
                    &self.renderer.device,
                    &self.renderer.queue,
                    &vello_gpu::RenderTargetConfig {
                        format: LAYER_FORMAT,
                        width,
                        height,
                    },
                ))
            });
        let (renderer, resources) = backend.as_mut();
        if let Err(error) = renderer.render(
            scene,
            resources,
            encoder,
            vello_gpu::RenderTarget {
                view: &texture.view,
                depth_view: None,
            },
            texture_bindings,
            vello_gpu::RenderOptions::default(),
        ) {
            self.pending.clear();
            return Err(error.into());
        }
        self.backend = Some(backend);
        self.pending.insert(id, CachedLayer { revision, texture });
        Ok(view_changed)
    }

    /// Returns the pending descriptor or the last submitted descriptor for a clean layer.
    /// Register the view and its lease before recording the UI pass.
    pub fn external_texture(&self, id: VelloLayerId) -> Option<&ExternalTextureDesc> {
        self.layer(id).map(|layer| &layer.texture)
    }

    /// Commits the pending revisions after the caller submits this batch's encoder.
    /// Pass the index returned by that submission. The next batch can encode immediately.
    pub fn submitted(self, _submission: &wgpu::SubmissionIndex) {
        if let Some(backend) = self.backend {
            self.renderer.backend = Some(backend);
        }
        self.renderer.layers.extend(self.pending);
    }

    fn layer(&self, id: VelloLayerId) -> Option<&CachedLayer> {
        self.pending
            .get(&id)
            .or_else(|| self.renderer.layers.get(&id))
    }
}

fn layer_texture(device: &wgpu::Device, width: u32, height: u32) -> ExternalTextureDesc {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Fret Vello layer"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: LAYER_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    ExternalTextureDesc {
        view: texture.create_view(&Default::default()),
        transfer: ColorTransfer::Srgb,
        alpha: AlphaMode::Premultiplied,
        filter: wgpu::FilterMode::Linear,
        #[cfg(not(target_arch = "wasm32"))]
        owner: Some(Arc::new(texture)),
        // On WebGPU the view itself owns the texture handle, which is local to the browser thread.
        #[cfg(target_arch = "wasm32")]
        owner: None,
    }
}
