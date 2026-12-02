//! Optional native windowing, accessibility, docking, and file-watched asset reload for Fret.

pub mod dock;
pub mod hot_reload;
#[cfg(not(target_arch = "wasm32"))]
pub mod session;

pub use dock::{HostWindowId, SurfaceId};
pub use fret_a11y as a11y;
#[cfg(not(target_arch = "wasm32"))]
pub use session::{
    ClipboardError, ClipboardImage, ClipboardService, CloseReason, DeviceErrorState, FrameRequests,
    HostApp, HostConfig, HostEnvironment, HostError, HostSession, LockOwner, SharedGpuConfig,
    SharedGpuContext, UiSurfaceRuntime, gamepad_button_key,
};
