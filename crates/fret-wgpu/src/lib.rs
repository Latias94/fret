//! Hostless, bring-your-own-`wgpu` renderer for Fret.
//!
//! Callers own `wgpu::Device`, `wgpu::Queue`, surfaces, and `wgpu::RenderPass`.
//! Built-in shaders are hard-capped at ≤ 5 WGSL files (`ADR-0004`).

pub mod atlas;
pub mod batch;
pub mod renderer;

pub use renderer::{FrameStats, QuadInstance, RenderError, WgpuUiRenderer, ortho_projection};
