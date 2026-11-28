//! Optional standalone multi-window desktop host for Fret.
//!
//! Embedded `wgpu` engines do **not** need to depend on `fret-host`. Standalone tools and
//! editors use this crate to bridge `winit`, incremental `accesskit`, `.fret` file watching,
//! and multi-viewport `dockspace` hosting.

pub mod a11y;
pub mod dock;
pub mod hot_reload;
pub mod session;

pub use dock::DockHostPort;
pub use session::{HostApp, HostConfig, HostError, HostSession, HostWindowBinding, HostWindowId};
