//! Hostless SoA retained UI tree, dirty-flag invalidation, input routing, layout/text/IME,
//! composable headless behaviors, and host-neutral semantics.
//!
//! `fret-core` never owns a window, event loop, or GPU device.

pub mod behaviors;
pub mod diagnostics;
mod eligibility;
pub mod input;
pub mod layout;
mod lifecycle;
pub mod observe;
pub mod paint;
mod removals;
mod resource;
pub mod semantics;
mod spatial;
mod state;
pub mod surface;
pub mod text;
pub mod tree;
pub mod value;

pub use eligibility::NodeEligibility;
pub use fret_render::SurfaceMapping;
pub use input::{
    ActionId, ActionInterner, ActiveInputDevice, AuthoredEvent, CaptureIntercept, CaptureRule,
    ChangeReason, ChangeSource, ClipboardIntent, ClipboardRequest, CommandAvailability,
    CommandContext, CommandDescriptor, CommandRegistry, CommandRoute, CommitPolicy, ContextDomain,
    ContextFallback, ContextKey, ContextLookup, ContextOrigin, ContextSlotValue, ContextTag, CueId,
    CueTrigger, CursorIcon, CursorResolver, DispatchOptions, DragEffect, DragPreview,
    DragPreviewContent, DropDestination, EditMode, EditPhase, EventKind, FallbackLayerId,
    FocusOnPointer, GamepadAxis, GestureSlop, HapticKind, HitFilter, InputEvent, InputOrigin,
    InputResponse, InputSample, KeyBinding, KeyChord, KeyCode, KeyRoutePolicy, KeyStroke, Keymap,
    LockOwner, Modifiers, NavDirection, PendingKeyChord, PhysicalKey, PointerButton, PointerId,
    Ray3, RoutingEvent, RoutingOutcome, RoutingReason, RoutingTrace, RoutingTraceEntry,
    RoutingTraceSubscription, ScrollCandidate, ScrollDecision, ScrollPhase, SeatId,
    ShortcutPlatform, ShortcutStroke, SkippedHit, SurfaceOrigin, TransactionId, UiAction, UiCue,
    UndoPolicy, ValueEdit, WorldPointerRouter, WorldPointerTarget, WorldUiFace, WorldUiHit,
    WorldUiPanel, WorldUiQuad, WriteBinding,
};
pub use removals::{RemovalCursor, RemovalLagged};
pub use resource::{MaterialPaintLease, ResourceStatus, TextureResolution, TextureResource};
pub use state::AttrChannel;
pub use surface::{UiScalePolicy, UiScaleSnap};
pub use text::{ImePurpose, ImeQuery, Utf16Range};
pub use tree::{
    ClipPath, DirtyFlags, FocusMode, NodeId, NodeKind, NodeMut, NodeStyle, PointerFilter,
    PseudoChange, PseudoState, Transform2d, TreeError, TreeId, UiTree,
};
pub use value::{PathId, UiValue};

/// Per-node extension state keyed by the full, generational [`NodeId`].
/// Use one map per [`UiTree`] and prune it with that tree's [`RemovalCursor`].
pub type NodeStateMap<T> = slotmap::SecondaryMap<NodeId, T>;
