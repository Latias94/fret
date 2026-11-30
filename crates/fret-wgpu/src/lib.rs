//! Hostless, bring-your-own-`wgpu` renderer for Fret.
//!
//! Callers own `wgpu::Device`, `wgpu::Queue`, surfaces, and `wgpu::RenderPass`.
//! Built-in shaders are hard-capped at ≤ 5 WGSL files (`ADR-0004`).

pub mod atlas;
pub mod batch;
pub mod renderer;
#[cfg(feature = "vello")]
pub mod vello_layer;

pub use batch::BatchBreak;
pub use fret_render::{AlphaMode, BatchBreakCounts, BatchBreakReason, ColorTransfer};
#[cfg(feature = "vello")]
pub use renderer::TextureTransaction;
pub use renderer::{
    BackdropSource, ExternalTextureDesc, FrameStats, GammaParams, ISOLATED_LAYER_TARGET,
    MaterialDesc, PassTargetKey, QuadInstance, RenderError, StagingUploadToken, TextureLease,
    TextureSamplerDesc, UiPassState, WgpuUiRenderer, ortho_projection,
};
#[cfg(feature = "vello")]
pub use vello_layer::{
    VelloLayerError, VelloLayerFormat, VelloLayerId, VelloLayerOptions, VelloLayerRenderer,
    VelloPrepass, VelloStagedPrepass,
};
