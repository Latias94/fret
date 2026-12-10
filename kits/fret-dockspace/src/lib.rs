//! Bridges `dockspace` v0.3.0 and `dockspace_chrome` to retained Fret panes.
//!
//! The caller owns frame time, pane runtimes, rendering, and native window lifecycle.
#![forbid(unsafe_code)]

pub use dockspace;
pub use dockspace_chrome;

pub mod input;
pub mod measure;
pub mod native;
pub mod paint;
pub mod pane;
pub mod surface;
pub mod workspace;

pub use input::{
    DockInputController, DockInputOutcome, DockPointerButton, PaneCapture, PointerRoute,
    TabSpringLoad, activate_tab,
};
pub use measure::{StaticMetrics, TabLabelMeasurer, TabTextNodes};
pub use paint::{DockPainter, paint_surface};
pub use pane::{PanePlacement, PointerClearance};
pub use surface::{DockChromeState, PresentedTab, SolvedOpenPopup, SolvedSurface, SurfaceHit};
pub use workspace::{WorkspaceError, WorkspaceManager};
