//! Optional native windowing, accessibility, docking, and file-watched asset reload for Fret.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
mod app_host;
#[cfg(all(
    target_arch = "wasm32",
    any(feature = "backend-cpu", feature = "backend-wgpu")
))]
mod browser;
#[cfg(feature = "backend-cpu")]
mod cpu;
#[cfg(not(target_arch = "wasm32"))]
pub mod driver_core;
pub mod hot_reload;
#[cfg(not(target_arch = "wasm32"))]
#[path = "shell/mod.rs"]
pub mod session;
#[cfg(not(target_arch = "wasm32"))]
mod surface;
#[cfg(all(feature = "backend-wgpu", not(target_arch = "wasm32")))]
pub use surface::DisplayColor;

#[cfg(not(target_arch = "wasm32"))]
pub use app_host::{ActionContext, AppHost};
#[cfg(all(
    target_arch = "wasm32",
    any(feature = "backend-cpu", feature = "backend-wgpu")
))]
pub use browser::{BrowserPresentError, BrowserPresenter};
#[cfg(feature = "backend-cpu")]
pub use cpu::{CpuPresentError, CpuPresenter};
#[cfg(not(target_arch = "wasm32"))]
pub use driver_core::{
    BlackboxFrame, DriverClockSample, HostSessionDriver, PlatformEffect, PlatformEffects,
    PresentGear,
};
pub use fret_a11y as a11y;
#[cfg(not(target_arch = "wasm32"))]
pub use session::FontPolicy;
#[cfg(all(feature = "backend-cpu", not(target_arch = "wasm32")))]
pub use session::SharedCpuContext;
#[cfg(not(target_arch = "wasm32"))]
pub use session::{
    ActiveDocumentPane, ClipboardError, ClipboardImage, ClipboardPayload, ClipboardService,
    CloseDecision, ClosePlan, CloseReason, ContinuousGrab, ContinuousGrabMode, CursorGrab,
    FrameRequests, Fullscreen, HostApp, HostCommand, HostConfig, HostEnvironment, HostError,
    HostEventProxy, HostSession, Icon, LockOwner, ResizeDirection, SurfaceRole, UiSurfaceRuntime,
    UserAttentionType, WindowLevel, gamepad_button_key,
};
#[cfg(all(feature = "backend-wgpu", not(target_arch = "wasm32")))]
pub use session::{DeviceErrorState, SharedGpuConfig, SharedGpuContext};
#[cfg(all(feature = "backend-wgpu", not(target_arch = "wasm32")))]
pub use surface::{CompositorLayerPlacement, RenderSlotContext, RenderSlots, render_slot_id};
#[cfg(not(target_arch = "wasm32"))]
pub use surface::{TextureUploadError, TextureUploads};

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

#[cfg(not(target_arch = "wasm32"))]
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
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use records;

/// Selects how the host presents frames on desktop or in the browser.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum HostBackend {
    /// Prefer a hardware GPU and fall back to software at startup with `backend-cpu` enabled.
    Auto,
    /// Use WGPU.
    #[cfg_attr(any(feature = "backend-wgpu", not(feature = "backend-cpu")), default)]
    Wgpu,
    /// Present with softbuffer or Canvas2D using the `backend-cpu` feature.
    #[cfg_attr(all(feature = "backend-cpu", not(feature = "backend-wgpu")), default)]
    Cpu,
}
