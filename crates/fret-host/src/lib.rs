//! Optional native windowing, accessibility, docking, and file-watched asset reload for Fret.

#[cfg(not(target_arch = "wasm32"))]
pub mod a11y;
pub mod dock;
pub mod hot_reload;
#[cfg(not(target_arch = "wasm32"))]
pub mod session;

pub use dock::{HostWindowId, SurfaceId};
#[cfg(not(target_arch = "wasm32"))]
pub use session::{HostApp, HostConfig, HostError, HostSession};
