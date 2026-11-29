//! Rasterize Vello scenes before a Fret UI pass, then composite them with
//! [`DrawCmd::ExternalTexture`](fret_render::DrawCmd::ExternalTexture).
//!
//! Reserve a [`TextureId`] for each layer. Register its descriptor with
//! [`WgpuUiRenderer::register_external_texture`](crate::WgpuUiRenderer::register_external_texture)
//! on first use and whenever the view changes. Record the UI pass after the pre-pass in the same
//! encoder, or submit the pre-pass before submitting the UI pass.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

use fret_render::{AlphaMode, ColorTransfer, TextureId};
use rustc_hash::FxHashMap;

use crate::ExternalTextureDesc;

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
    layers: FxHashMap<TextureId, CachedLayer>,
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

    /// Records one dirty layer before the main UI pass using an encoder from this device.
    ///
    /// Each scene's dimensions are in texture pixels. Equal dimensions and revision return
    /// `Ok(None)`. Change `revision` when the scene or any inputs it samples change. A new
    /// revision at the same size redraws the existing view. A size change allocates a new view.
    ///
    /// Submit the encoder to this renderer's queue and call [`VelloLayerUpdate::submitted`]
    /// before encoding the next dirty layer. Discard the encoder after a Vello render error.
    pub fn render<'a>(
        &'a mut self,
        encoder: &mut wgpu::CommandEncoder,
        id: TextureId,
        revision: u64,
        scene: &vello_gpu::Scene,
        texture_bindings: &vello_gpu::TextureBindings,
    ) -> Result<Option<VelloLayerUpdate<'a>>, VelloLayerError> {
        let (width, height) = (scene.width(), scene.height());
        let (width_px, height_px) = (u32::from(width), u32::from(height));
        let limit = self.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width_px > limit || height_px > limit {
            return Err(VelloLayerError::InvalidSize {
                width,
                height,
                limit,
            });
        }

        let reusable = self.layers.get(&id).filter(|layer| {
            let texture = layer.texture.view.texture();
            texture.width() == width_px && texture.height() == height_px
        });
        if reusable.is_some_and(|layer| layer.revision == revision) {
            return Ok(None);
        }
        let view_changed = reusable.is_none();
        let texture = reusable.map_or_else(
            || layer_texture(&self.device, width_px, height_px),
            |layer| layer.texture.clone(),
        );

        let mut backend = self.backend.take().unwrap_or_else(|| {
            Box::new(vello_gpu::Renderer::new(
                &self.device,
                &self.queue,
                &vello_gpu::RenderTargetConfig {
                    format: LAYER_FORMAT,
                    width,
                    height,
                },
            ))
        });
        let (renderer, resources) = backend.as_mut();
        renderer.render(
            scene,
            resources,
            encoder,
            vello_gpu::RenderTarget {
                view: &texture.view,
                depth_view: None,
            },
            texture_bindings,
            vello_gpu::RenderOptions::default(),
        )?;

        Ok(Some(VelloLayerUpdate {
            renderer: self,
            backend,
            id,
            layer: CachedLayer { revision, texture },
            view_changed,
        }))
    }

    /// Returns the descriptor for the last submitted revision of a layer.
    pub fn external_texture(&self, id: TextureId) -> Option<&ExternalTextureDesc> {
        self.layers.get(&id).map(|layer| &layer.texture)
    }

    /// Evicts a layer. Remove its registration with
    /// [`WgpuUiRenderer::unregister_external_texture`](crate::WgpuUiRenderer::unregister_external_texture)
    /// when retiring the ID from the UI. Existing views and leases keep the texture alive.
    pub fn remove(&mut self, id: TextureId) -> bool {
        self.layers.remove(&id).is_some()
    }
}

/// An encoded layer update that owns the shared Vello resources until submission is acknowledged.
///
/// Call [`Self::submitted`] after submitting the encoder. To abandon the update, drop it along
/// with the encoder or command buffer. The last submitted revision stays cached. If a new view
/// was registered for an abandoned update, restore the cached registration or unregister the ID.
#[derive(Debug)]
#[must_use = "acknowledge submission of the encoder to cache this revision"]
pub struct VelloLayerUpdate<'a> {
    renderer: &'a mut VelloLayerRenderer,
    backend: Box<VelloBackend>,
    id: TextureId,
    layer: CachedLayer,
    view_changed: bool,
}

impl VelloLayerUpdate<'_> {
    /// The sampled view and its lease. It can be registered before encoding the UI pass.
    pub fn external_texture(&self) -> &ExternalTextureDesc {
        &self.layer.texture
    }

    /// Whether the layer needs a new registration or a replacement view in the UI registry.
    pub fn view_changed(&self) -> bool {
        self.view_changed
    }

    /// Caches this revision after the caller submits the encoder that contains it.
    /// Pass the index returned by that submission. The next render can encode immediately.
    pub fn submitted(self, _submission: &wgpu::SubmissionIndex) {
        self.renderer.backend = Some(self.backend);
        self.renderer.layers.insert(self.id, self.layer);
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
