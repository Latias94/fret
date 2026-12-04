//! Bridges dockspace's logical surfaces to retained Fret panes.
//!
//! The caller owns frame time, pane runtimes, rendering, and presentation receipts.
#![forbid(unsafe_code)]

pub use dockspace;

pub mod input;
pub mod measure;
pub mod paint;
pub mod pane;

pub use input::{
    PaneCapture, PointerRoute, PresentedPaneMap, pane_hit, raises_contained, route_pointer,
};
pub use measure::{FretSurfaceMeasurer, TabTextNodes};
pub use paint::{DockPainter, FretSurfaceVisitor, paint_display_list};
pub use pane::PanePlacement;
