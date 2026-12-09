//! Hostless, bring-your-own-`wgpu` renderer for Fret.
//!
//! Callers own `wgpu::Device`, `wgpu::Queue`, surfaces, and `wgpu::RenderPass`.
//! Built-in shaders are explicitly allowlisted in `BUILTIN_WGSL_MANIFEST` (`ADR-0022`).

pub mod atlas;
pub mod batch;
mod readback;
pub mod renderer;
mod sprite;
#[cfg(feature = "vello")]
pub mod vello_layer;

pub use batch::BatchBreak;
pub use fret_render::{AlphaMode, BatchBreakCounts, BatchBreakReason, ColorTransfer};
pub use readback::{ReadbackError, Rgba8Readback};
pub use renderer::{
    BackdropCapabilities, BackdropSource, ExternalTextureDesc, FrameStats, GammaParams,
    GpuAdmissionLimits, GpuAdmissionResource, LayerPrepass, MaterialDesc, PassTargetKey,
    RenderError, RenderSlotCall, RendererCapabilities, SandboxRenderQuota, StagingUploadToken,
    TextureLease, TextureSamplerDesc, TextureTransaction, UiPassState, UiRenderPass,
    WgpuUiRenderer, ortho_projection,
};
pub use sprite::{SpriteUploadError, upload_srgb_sprite};
#[cfg(feature = "vello")]
pub use vello_layer::{
    VelloLayerError, VelloLayerFormat, VelloLayerId, VelloLayerOptions, VelloLayerRenderer,
    VelloPrepass, VelloStagedPrepass,
};
