//! Multi-viewport docking seam for `dockspace` integration (`P3-U4`).

use fret_render::Rect;

use crate::session::HostWindowId;

/// Seam for plugging in `dockspace` multi-viewport docking without coupling `fret-core`.
pub trait DockHostPort {
    /// Requests tearing a panel out into a native floating OS window.
    fn open_floating_viewport(&mut self, title: &str, bounds: Rect) -> HostWindowId;
    /// Closes a floating OS window when docked back or dismissed.
    fn close_floating_viewport(&mut self, window: HostWindowId);
}
