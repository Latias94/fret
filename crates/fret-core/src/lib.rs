//! Hostless SoA retained UI tree, dirty-flag invalidation, input routing, layout/text/IME,
//! composable headless behaviors, and host-neutral semantics.
//!
//! `fret-core` never owns a window, event loop, or GPU device.

pub mod behaviors;
pub mod input;
pub mod layout;
pub mod paint;
pub mod semantics;
pub mod text;
pub mod tree;
pub mod value;

pub use input::{
    ActionId, ActionInterner, ChangeSource, CommitPolicy, EditPhase, InputEvent, NavDirection,
    Ray3, UiAction, ValueEdit, WorldUiQuad, WriteBinding, ray_plane_to_ui_point,
};
pub use tree::{
    DirtyFlags, NodeId, NodeKind, NodeStyle, PointerEvents, PseudoState, TreeError, UiTree,
};
pub use value::{PathId, UiValue};
