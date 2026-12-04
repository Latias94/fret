//! Hostless, bring-your-own-`wgpu` renderer for Fret.
//!
//! Callers own `wgpu::Device`, `wgpu::Queue`, surfaces, and `wgpu::RenderPass`.
//! Built-in shaders are explicitly allowlisted in `BUILTIN_WGSL_MANIFEST` (`ADR-0022`).

pub mod atlas;
pub mod batch;
pub mod renderer;
mod sprite;
#[cfg(feature = "vello")]
pub mod vello_layer;

pub use batch::BatchBreak;
pub use fret_render::{AlphaMode, BatchBreakCounts, BatchBreakReason, ColorTransfer};
#[cfg(feature = "vello")]
pub use renderer::TextureTransaction;
pub use renderer::{
    BackdropSource, ExternalTextureDesc, FrameStats, GammaParams, GpuAdmissionLimits,
    GpuAdmissionResource, MaterialDesc, PassTargetKey, RenderError, RenderSlotCall,
    RendererCapabilities, StagingUploadToken, TextureLease, TextureSamplerDesc, UiPassState,
    UiRenderPass, WgpuUiRenderer, ortho_projection,
};
pub use sprite::{SpriteUploadError, upload_srgb_sprite};
#[cfg(feature = "vello")]
pub use vello_layer::{
    VelloLayerError, VelloLayerFormat, VelloLayerId, VelloLayerOptions, VelloLayerRenderer,
    VelloPrepass, VelloStagedPrepass,
};
