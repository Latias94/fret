//! Hostless, bring-your-own-`wgpu` renderer for Fret.
//!
//! Callers own `wgpu::Device`, `wgpu::Queue`, surfaces, and `wgpu::RenderPass`.
//! Built-in shaders are explicitly allowlisted in `BUILTIN_WGSL_MANIFEST` (`ADR-0022`).
//!
//! [`WgpuUiRenderer::prepare_with_trace`] exposes each draw boundary as a [`BatchBreak`].

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod atlas;
mod batch;
mod readback;
pub mod renderer;
mod sprite;
pub mod staging;
mod submission;
#[cfg(feature = "vello")]
pub mod vello_layer;

pub use batch::BatchBreak;
pub use fret_render::{AlphaMode, BatchBreakCounts, BatchBreakReason, ColorTransfer};
pub use readback::{AsyncReadbackQueue, ReadbackError, ReadbackTicket, Rgba8Readback};
pub use renderer::{
    BackdropCapabilities, BackdropSource, ExternalTextureDesc, FrameStats, GammaParams,
    GpuAdmissionLimits, GpuAdmissionResource, LayerPrepass, MaterialDesc, PassTargetKey,
    RenderError, RenderSlotCall, RendererCapabilities, SandboxRenderQuota, StagingUploadToken,
    TextureLease, TextureSamplerDesc, TextureTransaction, UiPassState, UiRenderPass,
    WgpuUiRenderer, ortho_projection,
};
pub use sprite::{SpriteUploadError, upload_srgb_sprite};
pub use staging::{
    DEFAULT_STAGING_CHUNK_SIZE, FrameRingUpload, STAGING_TEXTURE_ROW_ALIGNMENT, StagingError,
    StagingRing,
};
pub use submission::submit_checked;
#[cfg(feature = "vello")]
pub use vello_layer::{
    VelloLayerError, VelloLayerFormat, VelloLayerId, VelloLayerOptions, VelloLayerRenderer,
    VelloPrepass, VelloStagedPrepass,
};

#[doc(hidden)]
mod public_boundary_contracts {
    //! The draw boundary type is exposed at the crate root.
    //!
    //! ```compile_fail,E0603
    //! use fret_wgpu::batch::BatchBreak;
    //! ```
}
