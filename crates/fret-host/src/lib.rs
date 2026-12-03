//! Optional native windowing, accessibility, docking, and file-watched asset reload for Fret.

#[cfg(feature = "backend-cpu")]
mod cpu;
pub mod dock;
pub mod hot_reload;
#[cfg(not(target_arch = "wasm32"))]
pub mod session;

#[cfg(all(feature = "backend-cpu", target_arch = "wasm32"))]
pub use cpu::{BrowserPresentError, BrowserPresenter};
#[cfg(feature = "backend-cpu")]
pub use cpu::{CpuPresentError, CpuPresenter};
pub use dock::{HostWindowId, SurfaceId};
pub use fret_a11y as a11y;
#[cfg(all(feature = "backend-cpu", not(target_arch = "wasm32")))]
pub use session::SharedCpuContext;
#[cfg(not(target_arch = "wasm32"))]
pub use session::{
    ClipboardError, ClipboardImage, ClipboardService, CloseReason, DeviceErrorState, FrameRequests,
    Fullscreen, HostApp, HostCommand, HostConfig, HostEnvironment, HostError, HostSession, Icon,
    LockOwner, ResizeDirection, SharedGpuConfig, SharedGpuContext, UiSurfaceRuntime,
    UserAttentionType, WindowLevel, gamepad_button_key,
};

/// Selects how the host presents frames on desktop or in the browser.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum HostBackend {
    /// Prefer a hardware GPU and fall back to software at startup with `backend-cpu` enabled.
    Auto,
    /// Use WGPU.
    #[default]
    Wgpu,
    /// Present with softbuffer or Canvas2D using the `backend-cpu` feature.
    Cpu,
}
