//! Optional native windowing, accessibility, docking, and file-watched asset reload for Fret.

#[cfg(feature = "backend-cpu")]
mod cpu;
#[doc(hidden)]
pub mod dock {
    pub use crate::{HostWindowId, SurfaceId};
}
pub mod hot_reload;
#[cfg(not(target_arch = "wasm32"))]
pub mod session;

#[cfg(all(feature = "backend-cpu", target_arch = "wasm32"))]
pub use cpu::{BrowserPresentError, BrowserPresenter};
#[cfg(feature = "backend-cpu")]
pub use cpu::{CpuPresentError, CpuPresenter};
pub use fret_a11y as a11y;
#[cfg(all(feature = "backend-cpu", not(target_arch = "wasm32")))]
pub use session::SharedCpuContext;
#[cfg(not(target_arch = "wasm32"))]
pub use session::{
    ActiveDocumentPane, ClipboardError, ClipboardImage, ClipboardService, CloseDecision, ClosePlan,
    CloseReason, DeviceErrorState, FrameRequests, Fullscreen, HostApp, HostCommand, HostConfig,
    HostEnvironment, HostError, HostSession, Icon, LockOwner, ResizeDirection, SharedGpuConfig,
    SharedGpuContext, SurfaceRole, UiSurfaceRuntime, UserAttentionType, WindowLevel,
    gamepad_button_key,
};

/// A retained application UI surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SurfaceId(pub u64);

impl SurfaceId {
    pub const ROOT: Self = Self(1);
}

/// An independent native window lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HostWindowId(pub u64);

impl HostWindowId {
    pub const PRIMARY: Self = Self(1);
}

macro_rules! records {
    ($($item:item)*) => { $($item)* };
}

#[cfg(not(target_arch = "wasm32"))]
macro_rules! accessors {
    ($($(#[$attr:meta])* $vis:vis fn $name:ident($($arg:tt)*) -> $ret:ty = $body:expr;)*) => {
        $($(#[$attr])* $vis fn $name($($arg)*) -> $ret { $body })*
    };
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use accessors;
pub(crate) use records;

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
