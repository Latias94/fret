//! Hostless SoA retained UI tree, dirty-flag invalidation, input routing, layout/text/IME,
//! composable headless behaviors, and host-neutral semantics.
//!
//! `fret-core` never owns a window, event loop, or GPU device.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod behaviors;
pub mod diagnostics;
mod eligibility;
pub mod input;
pub mod layout;
mod lifecycle;
pub mod machine;
#[path = "behaviors/motion/api.rs"]
mod motion_api;
pub mod observe;
pub mod paint;
mod removals;
mod resource;
pub mod runtime;
pub mod semantics;
mod spatial;
mod state;
pub mod surface;
pub mod text;
pub mod tree;
pub mod value;

pub use behaviors::wake::{WakeLease, WakeLeaseId, WakeLeaseSnapshot, WakeReason, WakeRegistry};
pub use behaviors::{
    CollectionTopology, ControlledValue, CoreEditProposal, EditAddress, EditSession, FloatingSpec,
    FocusScopeBranch, InputRoutePolicy, ItemEligibility, NavContinuation, NavDelegate,
    OpenPresentation, OpeningId, PlacementStatus, PopupHopCredential, PresentationDestination,
    PresentationSeat, PresentationSource, PresentationUpdate, RoutingVerdict, ScopeExtent, ScopeId,
    ScopeKind, ScopePolicy, ScopeTree, SeatSelectionCursor, SelectionCore, SelectionDelta,
    TransactionSink, TransactionTargetStatus, WriterAuthority,
};
pub use eligibility::NodeEligibility;
pub use fret_render::SurfaceMapping;
pub use input::{
    ActionId, ActionInterner, ActiveInputDevice, ActiveTransferDrag, ArenaCandidateId,
    AuthoredEvent, AxisSettings, CandidateState, CaptureIntercept, CaptureRule, ChangeReason,
    ChangeSource, ClipboardIntent, ClipboardRequest, CommandAvailability, CommandContext,
    CommandDescriptor, CommandRegistry, CommandRoute, CommitPolicy, ContextDomain, ContextFallback,
    ContextKey, ContextLookup, ContextOrigin, ContextSlotValue, ContextTag, CueId, CueTrigger,
    CursorIcon, CursorResolver, DispatchOptions, DragAxis, DragEffect, DragHandles, DragPreview,
    DragPreviewContent, DropDestination, EditMode, EditPhase, EventKind, FallbackLayerId,
    FocusOnPointer, GamepadAxis, GamepadRepeatSettings, GestureAdmissionError, GestureArena,
    GestureCollection, GestureCollector, GestureDelivery, GestureEvent, GestureEvents, GestureId,
    GestureRegistration, GestureSlop, GestureSpec, HapticKind, HitFilter, InputDeviceId,
    InputEvent, InputOrigin, InputResponse, InputRoutingVerdict, InputSample, KeyBinding, KeyChord,
    KeyCode, KeyRoutePolicy, KeyStroke, Keymap, LockOwner, Modifiers, NavDirection, OwnerStamp,
    PendingKeyChord, PhysicalKey, PhysicalSequenceId, PointerButton, PointerDispatchOptions,
    PointerId, PointerSequenceKey, Ray3, RoutingEvent, RoutingOutcome, RoutingReason, RoutingTrace,
    RoutingTraceEntry, RoutingTraceSubscription, ScrollCandidate, ScrollDecision, ScrollPhase,
    ScrollSample, ScrollSessionState, ScrollSourceId, ScrollWriteLease, SeatId, SeatStamp,
    SequencePhase, ShortcutPlatform, ShortcutStroke, SkippedHit, SpringLoad, SpringLoadEvent,
    SurfaceOrigin, TransactionId, TransferDragHandoff, TransferDropValidator, UiAction, UiCue,
    UndoPolicy, ValueEdit, WhenCompileError, WhenExpr, WhenExprId, WhenOperand, WorldPointerRouter,
    WorldPointerTarget, WorldUiFace, WorldUiHit, WorldUiPanel, WorldUiQuad, WriteBinding,
};
pub use input::{
    AlphaHitMask, AlphaMaskHitFilter, ExternalDropHandoff, ExternalDropOutcome, OverlayHostScope,
    PointerVerdict,
};
pub use layout::Direction;
pub use layout::scroll::{OverscanPrewarmBudget, project_fling_snap_target};
pub use motion_api::{ClockDomain, FlipMode, MotionSampleLease, ValueSmoother};
pub use removals::{RemovalCursor, RemovalLagged};
pub use resource::{
    AtlasRegion, MaterialPaintLease, ResourceStatus, TextureResolution, TextureResource,
};
pub use state::{
    AttrChannel, EffectiveWakeSource, FrameClockSample, FrameDiagnosticRecord, FrameDiagnosticSink,
    FrameStage, OccupantEpoch, OccupantId, SurfaceWakeDemand, SurfaceWakeSnapshot, WakeDemand,
};
pub use surface::{UiScalePolicy, UiScaleSnap};
pub use text::{
    HoldAction, ImePurpose, ImeQuery, MirrorPolicy, RichSpan, RichSpanHit, RichToken,
    RichTokenPaint, RichTokenVisual, TextModifierRange, TextModifierUnit, Utf16Range,
};
pub use tree::{
    ClipPath, DirtyFlags, FocusMode, ModFrameDiagnostic, ModFrameUsage, ModRuntimeId, NodeId,
    NodeKind, NodeMut, NodeStyle, PointerFilter, PseudoChange, PseudoState, ThemedBackground,
    Transform2d, TreeError, TreeId, UiTree,
};
pub use value::{PathId, UiValue};

/// Per-node extension state keyed by the full, generational [`NodeId`].
/// Use one map per [`UiTree`] and prune it with that tree's [`RemovalCursor`].
pub type NodeStateMap<T> = slotmap::SecondaryMap<NodeId, T>;

#[doc(hidden)]
mod public_boundary_contracts {
    //! The tree and gesture API expose node identities and sequence observations.
    //!
    //! ```compile_fail,E0603
    //! use fret_core::tree::DenseColumn;
    //! ```
    //!
    //! ```compile_fail,E0603
    //! use fret_core::input::arena::SequenceSlot;
    //! ```
    //!
    //! ```compile_fail,E0624
    //! let _ = fret_core::GestureArena::MAX_SEQUENCES;
    //! ```
    //!
    //! ```compile_fail,E0616
    //! let tree = fret_core::UiTree::new();
    //! let _ = tree.kinds;
    //! ```
    //!
    //! ```compile_fail,E0616
    //! let style = fret_core::NodeStyle::default();
    //! let _ = style.calcs;
    //! ```
    //!
    //! ```compile_fail,E0616
    //! let semantics = fret_core::semantics::SemanticsNode::default();
    //! let _ = semantics.additional_labels;
    //! ```
}
