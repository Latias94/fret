//! Orthogonal widget primitives, pooled virtual lists, and reflection-driven Inspector generation.
//!
//! `fret-widgets` stays capped at 12 canonical primitives (`ADR-0006`); visual theming and
//! composite widgets live in external `.fret` templates and stylesheets.

pub mod asset;
pub mod color;
#[cfg(feature = "devtools")]
pub mod devtools;
pub mod edit_history;
pub mod primitives;
pub mod property_inspector;
mod runtime;
mod toast;
pub mod virtual_list;

#[cfg(feature = "devtools")]
pub use devtools::VisualInspector;
pub use edit_history::{EditHistory, HistoryEntry, MergeMode, TransactionCoalescer};
pub use primitives::{
    DragNumber, Dropdown, MenuItem, NumberFeedback, NumberFormat, Primitive, ScrollBar,
    ScrollBarParts, ScrollSource, Slider, SliderParts, SplitPane, SplitPaneParts, Tab,
    TabActivation, TabParts, Tabs, TabsParts, Toggle, TreeItem, TreeRowParts, TreeView,
    WIDGET_TAGS, WidgetKind, WidgetThemePaths, Widgets,
};
pub use property_inspector::{
    BuiltInspector, InspectTarget, InspectorEdit, TargetId, build_inspector,
};
pub use runtime::UiSurfaceRuntime;
pub use toast::{Toast, ToastId, ToastQueue};
pub use virtual_list::{NodePool, ScrollAlign, VirtualAxis};
