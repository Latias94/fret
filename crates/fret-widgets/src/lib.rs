//! Orthogonal widget primitives, pooled virtual lists, and reflection-driven Inspector generation.
//!
//! `fret-widgets` stays capped at 12 canonical primitives (`ADR-0006`); visual theming and
//! composite widgets live in external `.fret` templates and stylesheets.

pub mod inspector;
pub mod primitives;
mod runtime;
mod toast;
pub mod virtual_list;

pub use inspector::{BuiltInspector, VisualInspector, build_inspector};
pub use primitives::{
    DragNumber, Dropdown, MenuItem, Primitive, ScrollBar, Slider, SplitPane, Tab, TabActivation,
    Tabs, Toggle, TreeItem, TreeRowParts, TreeView, WidgetKind, WidgetThemePaths, Widgets,
};
pub use runtime::UiSurfaceRuntime;
pub use toast::{Toast, ToastId, ToastQueue};
pub use virtual_list::{NodePool, VirtualAxis};
