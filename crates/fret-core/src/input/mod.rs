//! Host-agnostic input events, change provenance, `UiAction` queue, and 3D raycast projection.

pub mod arena;
mod capture;
mod clipboard;
mod commands;
mod control;
mod drag;
mod edge_scroll;
mod files;
mod gamepad;
mod gestures;
mod hit;
mod hover;
mod keyboard;
mod keymap;
mod keys;
mod pen;
mod pointer;
mod submenu;
mod trace;
mod world;

pub use crate::behaviors::RoutingVerdict as InputRoutingVerdict;
pub use arena::{
    ArenaCandidateId, CandidateState, DragAxis, GestureAdmissionError, GestureArena,
    GestureDelivery, GestureEvent, GestureEvents, GestureId, GestureRegistration, GestureSpec,
    OwnerStamp, PointerSequenceKey, SequencePhase, TransferDragHandoff, TransferDragIdentity,
};
pub use capture::{CaptureIntercept, CaptureRule};
pub use clipboard::{ClipboardIntent, ClipboardRequest};
pub use commands::{
    CommandAvailability, CommandContext, CommandDescriptor, CommandRegistry, CommandRoute,
    ContextDomain, ContextFallback, ContextKey, ContextLookup, ContextOrigin, ContextSlotValue,
    FallbackLayerId, UndoPolicy,
};
pub use control::ControlKeys;
pub use drag::{
    ActiveTransferDrag, DragHandles, DragPreview, DragPreviewContent, DragSession, DropReceipt,
    ExternalDropHandoff, ExternalDropOutcome, SpringLoad, SpringLoadEvent, TransferDropValidator,
};
pub use gamepad::{AxisSettings, GamepadAxis, GamepadRepeatSettings};
pub use gestures::GestureCollector;
pub use hit::{AlphaHitMask, AlphaMaskHitFilter, HitFilter};
pub use hover::CursorResolver;
pub use keymap::{
    KeyBinding, KeyChord, KeyRoutePolicy, Keymap, PendingKeyChord, ShortcutStroke,
    WhenCompileError, WhenExpr, WhenExprId, WhenOperand,
};
pub use keys::{KeyCode, PhysicalKey, ShortcutPlatform};
pub use pen::{PenDynamics, PenInput, PenPhase, PenSample};
pub use pointer::FocusOnPointer;
pub use submenu::SafeCorridor;
pub use trace::{
    RoutingEvent, RoutingOutcome, RoutingReason, RoutingTrace, RoutingTraceEntry,
    RoutingTraceSubscription, ScrollCandidate, ScrollDecision, SkippedHit,
};
pub use world::{
    OverlayHostScope, PointerVerdict, Ray3, WorldPointerRouter, WorldPointerTarget, WorldUiFace,
    WorldUiHit, WorldUiPanel, WorldUiQuad, ray_depth_occluded,
};

use std::{iter::successors, path::PathBuf, sync::Arc};

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use slotmap::SparseSecondaryMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    NodeId, NodeKind, OccupantId, PathId, TreeId, UiTree, UiValue, Utf16Range,
    behaviors::{FocusCause, Interaction},
    tree::{accessors, records},
    value::VectorChannel,
};

mod edits;
pub use edits::{
    AuthoredActionStamp, AuthoredEvent, AuthoredEventInput, AuthoredInputRoute, CompletionStamps,
    EditReceiptDependency, InputRoleBinding,
};

records! {
    #[derive(Clone, PartialEq, Serialize, Deserialize, Copy, Eq, Hash, Default)]
    /// Interned action identifier emitted by interactive UI nodes.
    pub struct ActionId(pub u32);
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
    #[serde(transparent)]
    /// Identifies one player or controller's navigation context in a tree.
    pub struct SeatId(pub u32);
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(transparent)]
    /// Identifies an input gesture or an atomic group of actions.
    pub struct TransactionId(pub u64);
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    /// The logical surface that produced an action, independent of window presentation.
    pub struct SurfaceOrigin { pub tree: TreeId, pub root: NodeId }

    #[derive(Clone, PartialEq, Serialize, Deserialize, Copy, Eq, Hash)]
    /// Gamepad/keyboard directional navigation inputs.
    pub enum NavDirection { Up, Down, Left, Right, UpLeft, UpRight, DownLeft, DownRight }

    #[derive(Clone, PartialEq, Serialize, Deserialize, Copy, Eq, Hash, Default)]
    /// Causality source tagging UI actions and mutations (supports Undo/telemetry/modality).
    pub enum ChangeSource { Mouse, Touch, Pen, Ray3D, Gamepad, Keyboard, #[default] Programmatic, Agent, }

    #[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    /// Interaction intent independently of the device that initiated the edit.
    pub enum ChangeReason {
        Escape, OutsidePress, TriggerToggle, #[default] Programmatic, Drag, Typing,
        ImeCommit, StepKey, Wheel, Blur, CaptureLost, External,
    }

    #[derive(Clone, PartialEq, Serialize, Deserialize, Copy, Eq, Hash, Default)]
    /// Edit lifecycle enabling Undo/Redo coalescing across continuous drags (`ADR-0011`).
    pub enum EditPhase { Begin, Live, #[default] Commit, Cancel, }

    #[derive(Clone, PartialEq, Serialize, Deserialize)]
    /// Value or numeric change carried by a path edit.
    pub enum EditMode {
        Absolute(UiValue),
        /// Cumulative change from each target's value at `Begin`. `Cancel` restores those values.
        RelativeDelta(f64),
        /// Cumulative multiplier of each target's value at `Begin`.
        ScaleRatio(f64),
    }

    #[derive(Clone, PartialEq, Copy, Eq, Default)]
    /// When a two-way property sends its committed value to the store.
    pub enum CommitPolicy {
        #[default] Change, Blur, Enter,
        /// Publishes live updates as one undoable edit until blur, Enter, or cancel.
        Session,
    }
    #[derive(Clone, PartialEq, Copy, Eq)]
    pub struct WriteBinding { pub path: PathId, pub commit: CommitPolicy, }
    #[derive(Clone, PartialEq)]
    pub struct ValueEdit {
        pub mode: EditMode, pub phase: EditPhase, pub trigger: CommitPolicy, pub source_kind: ChangeSource,
    }
    #[derive(Clone, PartialEq, Serialize, Deserialize, Copy, Eq, Hash, Default)]
    pub struct Modifiers {
        pub shift: bool, pub ctrl: bool, pub alt: bool, pub meta: bool,
        #[serde(default)] pub caps_lock: bool, #[serde(default)] pub num_lock: bool,
    }
    #[derive(Clone, PartialEq, Serialize, Deserialize, Eq, Hash)]
    pub struct KeyStroke { pub key: KeyCode, pub modifiers: Modifiers, pub physical_key: Option<PhysicalKey> }
    #[derive(Clone, PartialEq, Serialize, Deserialize, Eq, Hash)]
    pub struct ContextTag(pub SmolStr);
    #[derive(Clone, PartialEq, Serialize, Deserialize, Copy, Eq, Hash)]
    pub struct DragKindId(pub u32);
    #[derive(Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub enum DragEffect { #[default] Move, Copy, Link, }
    #[derive(Clone, PartialEq, Serialize, Deserialize, Eq)]
    pub struct DragPayload {
        pub kind: DragKindId, pub handles: DragHandles,
        #[serde(default)] pub effect: DragEffect, pub text: Option<SmolStr>,
    }
    #[derive(Clone, PartialEq, Serialize, Deserialize, Copy, Eq)]
    pub enum DropZone { Inside, Before, After, }
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    pub enum DropZones {
        #[default] Inside,
        /// Three equal zones along the x axis.
        Horizontal,
        /// Three equal zones along the y axis.
        Vertical,
        /// Two equal zones, Before and After, along the y axis.
        VerticalSplit,
        /// Outer quarters for Before and After, and the middle half for Inside.
        VerticalInset,
    }
    #[derive(Clone, PartialEq, Eq, Default)]
    pub struct DropTarget {
        pub accepts: SmallVec<[DragKindId; 2]>,
        pub zones: DropZones,
        /// The host validates the model hierarchy. Core still rejects dropping onto the source itself.
        pub allow_ui_descendant: bool,
    }
    #[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub struct DropDestination {
        pub surface: SurfaceOrigin, pub target: NodeId,
        /// Opaque drop credential issued by the receiving tree. This is not a semantic ID.
        pub target_identity: u64, pub zone: DropZone,
    }

    #[derive(Clone, PartialEq, Serialize, Deserialize)]
    /// Action emitted by UI interaction for the host engine to consume at a deterministic frame point.
    #[non_exhaustive]
    pub enum UiAction {
        Trigger {
            source: NodeId, action: ActionId, payload: Option<UiValue>, source_kind: ChangeSource,
            seat: SeatId, surface: SurfaceOrigin, tx: TransactionId,
            /// Surface-local opening point for a context menu request.
            point: Option<[f32; 2]>,
            /// Opening route carried by commands and context menu requests.
            #[serde(default)]
            command_context: Option<Arc<CommandContext>>,
        },
        SetPath {
            source: NodeId, path: PathId, mode: EditMode, phase: EditPhase, source_kind: ChangeSource,
            #[serde(default)] reason: ChangeReason,
            seat: SeatId, surface: SurfaceOrigin, tx: TransactionId,
            /// A scalar edit of one component in the canonical vector path.
            channel: Option<VectorChannel>,
        },
        /// A foreign source has no local node ID. Its identity travels in the payload.
        DragDrop { source: Option<NodeId>, target: NodeId, payload: DragPayload, zone: DropZone, source_kind: ChangeSource, surface: SurfaceOrigin },
        /// One terminal action on the source surface after an accepted drop.
        DragEnd { source: NodeId, payload: DragPayload, destination: DropDestination, source_kind: ChangeSource, surface: SurfaceOrigin },
        /// One terminal action on the source surface when no drop was accepted.
        DragCancel { source: NodeId, payload: DragPayload, source_kind: ChangeSource, surface: SurfaceOrigin },
        ExternalFileDrop { target: NodeId, #[serde(with = "files::paths")] paths: Vec<PathBuf>, surface: SurfaceOrigin },
    }
    #[derive(Clone, PartialEq, Serialize, Deserialize, Copy, Eq, Hash)]
    pub enum PointerId { Mouse, Touch(u64), Pen(u64), Ray(u32), }
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    pub enum InputOrigin { #[default] Real, TouchEmulated, Programmatic }
    #[derive(Clone, PartialEq)]
    pub struct InputSample { pub event: InputEvent, pub origin: InputOrigin }
    #[derive(Clone, PartialEq, Copy, Eq, Hash)]
    pub enum PointerButton { Primary, Secondary, Middle, Other(u16), }
    #[derive(Clone, PartialEq, Copy, Eq, Default)]
    pub enum CursorIcon { #[default] Default, None, Pointer, Text, Crosshair, Grab, Grabbing,
        EwResize, NsResize, NeswResize, NwseResize, ColResize, RowResize, Move,
        NwResize, NeResize, SwResize, SeResize, NResize, SResize, EResize, WResize,
        NotAllowed, Wait, Progress, Help, Cell, Alias, Copy, NoDrop, ContextMenu, AllScroll,
        ZoomIn, ZoomOut, }
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    pub enum LockOwner { #[default] None, EngineFpsLook, EngineCameraOrbit, FretWidget }
    #[derive(Clone, PartialEq, Copy, Default)]
    pub struct InputResponse {
        /// The routing outcome for this event, including cleanup that did not execute a UI action.
        pub verdict: InputRoutingVerdict,
        /// The seat resolved by the input router, including the physical pointer's owner.
        pub seat: SeatId,
        /// The physical device of a pointer event. Unstamped pointers use the default device.
        pub pointer_device: InputDeviceId,
        pub consumed: bool,
        /// A focused editor received the key and can accept its native text as a follow-up event.
        pub accepts_text: bool,
        pub ime_owned: bool, pub suppressed: bool,
        pub target: Option<NodeId>, pub viewport_hit: Option<(NodeId, [f32; 2])>,
        pub pointer_lock: Option<bool>,
        /// An opted-in editor requested paste from the host's primary selection.
        pub primary_paste: Option<NodeId>,
        /// A text editor requested standard clipboard I/O from the presenter.
        pub clipboard: Option<ClipboardRequest>,
    }
    #[derive(Clone, PartialEq, Copy, Eq)]
    pub struct PointerCapture {
        pub id: PointerId, pub button: PointerButton, pub target: NodeId,
        pub pointer_lock: bool,
        /// Escape and a secondary press cancel an edit or gesture with this flag.
        pub cancel_on_escape: bool,
    }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    pub enum PointerLockCursor { #[default] Hidden, Visible }
    #[derive(Clone, Copy, PartialEq)]
    pub struct GestureSlop { pub mouse: f32, pub touch: f32 }
    #[derive(Clone, PartialEq, Copy, Eq)]
    #[non_exhaustive]
    pub enum CueTrigger {
        Hover, Focus, Click, Disabled, ValueChange, Open, Close, DragStart, Drop, Boundary,
        Navigate, Confirm, Cancel, Invalid, AnimationStart, AnimationCancel, AnimationMarker,
    }
    #[derive(Clone, PartialEq, Eq, Hash)]
    pub struct CueId(pub SmolStr);
    #[derive(Clone, PartialEq, Copy, Eq, Default)]
    pub enum HapticKind { #[default] None, Light, Medium, Heavy, Selection, Success, Warning, Error, }
    #[derive(Clone, PartialEq)]
    pub struct CueSpec { pub cue: CueId, pub haptic: HapticKind, pub param: Option<f32> }

    #[derive(Clone, PartialEq)]
    pub struct UiCue {
        pub source: NodeId, pub trigger: CueTrigger, pub cue: CueId, pub haptic: HapticKind,
        pub source_kind: ChangeSource, pub seat: SeatId, pub screen_pos: [f32; 2], pub param: Option<f32>,
        /// Real seconds from the start of the host frame. Immediate cues use zero.
        pub subframe_offset_s: f32,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum ScrollPhase { Started, Moved, Ended, Cancelled }

    #[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(transparent)]
    /// Host-issued identity of an input device across dispatches.
    pub struct InputDeviceId(pub u64);
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(transparent)]
    /// Host-issued serial of one physical sequence on the input device.
    pub struct PhysicalSequenceId(pub u64);
    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    pub struct ScrollSourceId {
        pub device: InputDeviceId, pub pointer: PointerId, pub sequence: PhysicalSequenceId,
    }
    #[derive(Clone, Copy, PartialEq)]
    /// A scroll sample in surface-local logical pixels with a caller-supplied timestamp.
    pub struct ScrollSample {
        pub source: ScrollSourceId, pub phase: ScrollPhase, pub delta: [f32; 2],
        pub point: [f32; 2], pub time_ns: u64,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum ScrollSessionState { Direct, AwaitMomentum, NativeMomentum, Fling, RetiredTail }
    #[derive(Clone, Copy, PartialEq, Eq)]
    /// Exclusive write ownership of one scroll axis within the owning tree.
    pub struct ScrollWriteLease {
        pub node: NodeId,
        /// Horizontal is 0 and vertical is 1.
        pub axis: u8,
        pub owner: OwnerStamp,
    }

    #[derive(Clone, Default)]
    /// Interns action names into stable identifiers.
    pub struct ActionInterner { ids: FxHashMap<SmolStr, ActionId>, names: Vec<SmolStr> }
}

impl UiAction {
    /// Physical identity for a live drag delivery or completion.
    pub const fn transfer_identity(&self) -> Option<TransferDragIdentity> {
        match self {
            Self::DragDrop { payload, .. }
            | Self::DragEnd { payload, .. }
            | Self::DragCancel { payload, .. } => payload.transfer_identity(),
            _ => None,
        }
    }

    /// Returns the presenting surface recorded when the action was queued.
    pub const fn surface(&self) -> SurfaceOrigin {
        match self {
            Self::Trigger { surface, .. }
            | Self::SetPath { surface, .. }
            | Self::DragDrop { surface, .. }
            | Self::DragEnd { surface, .. }
            | Self::DragCancel { surface, .. }
            | Self::ExternalFileDrop { surface, .. } => *surface,
        }
    }
}

impl Default for GestureSlop {
    fn default() -> Self {
        Self {
            mouse: 4.0,
            touch: 8.0,
        }
    }
}

impl UiCue {
    fn with_spec(
        source: NodeId,
        trigger: CueTrigger,
        source_kind: ChangeSource,
        seat: SeatId,
        screen_pos: [f32; 2],
        spec: &CueSpec,
        subframe_offset_s: f32,
    ) -> Self {
        let subframe_offset_s = if subframe_offset_s.is_finite() {
            subframe_offset_s.max(0.0)
        } else {
            0.0
        };
        Self {
            source,
            trigger,
            cue: spec.cue.clone(),
            haptic: spec.haptic,
            source_kind,
            seat,
            screen_pos,
            param: spec.param,
            subframe_offset_s,
        }
    }
}

impl ActionInterner {
    pub fn intern(&mut self, name: &str) -> ActionId {
        self.ids.get(name).copied().unwrap_or_else(|| {
            let id = ActionId(self.names.len() as u32);
            let name = SmolStr::new(name);
            self.ids.insert(name.clone(), id);
            self.names.push(name);
            id
        })
    }
    accessors! {
        pub fn resolve(&self, id: ActionId) -> Option<&str> = self.names.get(id.0 as usize).map(SmolStr::as_str);
        pub fn checkpoint(&self) -> usize = self.names.len();
        pub fn rollback(&mut self, checkpoint: usize) -> () = {
            for name in self.names.drain(checkpoint.min(self.names.len())..) { self.ids.remove(&name); }
        };
    }
}

impl PointerId {
    accessors! {
        pub fn device(self) -> ActiveInputDevice = match self {
            Self::Mouse => ActiveInputDevice::Mouse,
            Self::Touch(_) => ActiveInputDevice::Touch,
            Self::Pen(_) => ActiveInputDevice::Stylus,
            Self::Ray(_) => ActiveInputDevice::Ray3D,
        };
        pub fn source(self) -> ChangeSource = self.device().source();
    }
}

impl UiTree {
    /// Captures a revision-bound clipboard request from a platform clipboard event or menu.
    pub fn request_clipboard(
        &mut self,
        root: NodeId,
        intent: ClipboardIntent,
    ) -> Option<ClipboardRequest> {
        let target = self.focused()?;
        let key = match intent {
            ClipboardIntent::Copy => "c",
            ClipboardIntent::Cut => "x",
            ClipboardIntent::Paste => "v",
        };
        let stroke = KeyStroke::logical(
            KeyCode::Character(key.into()),
            self.shortcut_platform().primary_modifiers(),
        );
        self.clipboard_key(root, target, &stroke, false)?.clipboard
    }
}

impl EditMode {
    /// Resolves the value to apply on `Live` or `Commit` using the caller's baseline.
    /// Integer deltas round to the nearest integer and saturate when added to an `I64`.
    pub fn apply_to(&self, baseline: &UiValue) -> Option<UiValue> {
        let delta = match self {
            Self::Absolute(value) => return Some(value.clone()),
            Self::RelativeDelta(delta) => *delta,
            Self::ScaleRatio(ratio) => {
                if !ratio.is_finite() {
                    return None;
                }
                return match baseline {
                    UiValue::I64(_) | UiValue::U64(_) if *ratio == 1.0 => Some(baseline.clone()),
                    UiValue::I64(base) => {
                        let value = *base as f64 * ratio;
                        value
                            .is_finite()
                            .then_some(UiValue::I64(value.round() as i64))
                    }
                    UiValue::U64(base) => {
                        let value = *base as f64 * ratio;
                        value
                            .is_finite()
                            .then_some(UiValue::U64(value.round() as u64))
                    }
                    UiValue::F64(base) => {
                        let value = base * ratio;
                        value.is_finite().then_some(UiValue::F64(value))
                    }
                    _ => None,
                };
            }
        };
        if !delta.is_finite() {
            return None;
        }
        match baseline {
            UiValue::I64(base) => {
                let value = i128::from(*base).saturating_add(delta.round() as i128);
                Some(UiValue::I64(
                    value.clamp(i64::MIN.into(), i64::MAX.into()) as i64
                ))
            }
            UiValue::F64(base) => {
                let value = base + delta;
                value.is_finite().then_some(UiValue::F64(value))
            }
            _ => None,
        }
    }

    /// Applies a channel edit onto the latest whole value. A cancel should merge the
    /// channel from the captured `Begin` value onto the latest value using `VectorChannel::merge`.
    pub fn apply_channel(
        &self,
        channel: VectorChannel,
        baseline: &UiValue,
        latest: &UiValue,
    ) -> Option<UiValue> {
        let component = self.apply_to(&channel.project(baseline)?)?;
        channel.merge(latest, &component)
    }
}

impl InputDeviceId {
    pub const DEFAULT: Self = Self(0);
}

impl DragKindId {
    pub const DOCK: Self = Self(u32::MAX);
    /// A drop target can accept paths supplied by the platform's file drag service.
    pub const EXTERNAL_FILES: Self = Self(u32::MAX - 1);
}

impl DragPayload {
    /// Identifies the in-process transfer that delivered this payload. The stamp is transient
    /// and independent of payload equality and serialization.
    pub const fn transfer_identity(&self) -> Option<TransferDragIdentity> {
        self.handles.transfer_identity()
    }

    pub fn new(kind: DragKindId, handle: u64) -> Self {
        Self::with_handles(kind, [handle])
    }

    pub fn with_handles(kind: DragKindId, handles: impl IntoIterator<Item = u64>) -> Self {
        Self {
            kind,
            handles: handles.into_iter().collect(),
            effect: DragEffect::Move,
            text: None,
        }
    }

    pub fn first_handle(&self) -> Option<u64> {
        self.handles.first().copied()
    }
}

impl DropTarget {
    pub fn new(kind: DragKindId) -> Self {
        Self {
            accepts: smallvec::smallvec![kind],
            ..Self::default()
        }
    }
}

impl SeatId {
    /// The seat for the system pointer, keyboard, IME, and accessibility focus.
    pub const PRIMARY: Self = Self(0);
}

macro_rules! devices {
    ($($(#[$attr:meta])* $variant:ident: $name:literal => $source:ident,)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
        pub enum ActiveInputDevice { $($(#[$attr])* $variant,)* }

        impl ActiveInputDevice {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $name,)* }
            }
            pub fn source(self) -> ChangeSource {
                match self { $(Self::$variant => ChangeSource::$source,)* }
            }
            pub(crate) fn focus_visible(self) -> bool {
                matches!(self, Self::Keyboard | Self::Gamepad)
            }
        }
    };
}

devices! {
    #[default] Mouse: "mouse" => Mouse,
    Touch: "touch" => Touch,
    Stylus: "stylus" => Pen,
    Keyboard: "keyboard" => Keyboard,
    Gamepad: "gamepad" => Gamepad,
    Ray3D: "ray3d" => Ray3D,
}

impl ActiveInputDevice {
    /// Alias for the stylus modality used by existing Rust integrations.
    #[allow(non_upper_case_globals)]
    pub const Pen: Self = Self::Stylus;
}

/// Direct finger panning admitted by this node along the hit route.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum TouchAction {
    #[default]
    Auto,
    None,
    PanX,
    PanY,
    Manipulation,
}

impl TouchAction {
    pub const AUTHORED_NAMES: &'static [&'static str] =
        &["auto", "none", "pan-x", "pan-y", "manipulation"];

    fn pan_axes(self) -> [bool; 2] {
        match self {
            Self::Auto | Self::Manipulation => [true, true],
            Self::None => [false, false],
            Self::PanX => [true, false],
            Self::PanY => [false, true],
        }
    }
}

macro_rules! input_events {
    (pointer { $($event:ident => $phase:ident($($arg:ident: $ty:ty),+),)* }
     other { $($other:tt)* }) => {
        /// Surface-local input. Hosts map platform events before dispatch.
        #[derive(Debug, Clone, PartialEq)]
        #[non_exhaustive]
        pub enum InputEvent {
            $($event { id: PointerId, point: [f32; 2], $($arg: $ty),+ },)*
            $($other)*
        }

        #[derive(Debug, Clone, Copy)]
        pub enum PointerPhase {
            $($phase($($ty),+),)*
            Pinch(f64, ScrollPhase), Rotate(f32, ScrollPhase), DoubleTap,
        }
        impl PointerPhase {
            fn event(self) -> EventKind {
                match self {
                    $(Self::$phase(..) => input_events!(@kind $event),)*
                    Self::Pinch(..) => EventKind::Pinch,
                    Self::Rotate(..) => EventKind::Rotate,
                    Self::DoubleTap => EventKind::DoubleTap,
                }
            }
            pub fn at(self, id: PointerId, point: [f32; 2]) -> InputEvent {
                match self {
                    $(Self::$phase($($arg),+) => InputEvent::$event { id, point, $($arg),+ },)*
                    Self::Pinch(delta, phase) => InputEvent::Pinch { pointer: id, position: point, delta, phase },
                    Self::Rotate(delta, phase) => InputEvent::Rotate { pointer: id, position: point, delta, phase },
                    Self::DoubleTap => InputEvent::DoubleTap { pointer: id, position: point },
                }
            }
        }
        impl InputEvent {
            pub fn pointer_id(&self) -> Option<PointerId> {
                self.pointer().map(|pointer| pointer.id).or_else(|| match *self {
                    Self::PointerLeave { id } | Self::PointerCancel { id } | Self::KeyedScrollCancel { id, .. } => Some(id),
                    _ => None,
                })
            }

            fn pointer(&self) -> Option<PointerInput<'_>> {
                Some(match *self {
                    $(Self::$event { id, point, $($arg),+ } => PointerInput { id, point, phase: PointerPhase::$phase($($arg),+), pen: None },)*
                    Self::Pinch { pointer, position, delta, phase } => PointerInput { id: pointer, point: position, phase: PointerPhase::Pinch(delta, phase), pen: None },
                    Self::Rotate { pointer, position, delta, phase } => PointerInput { id: pointer, point: position, phase: PointerPhase::Rotate(delta, phase), pen: None },
                    Self::DoubleTap { pointer, position } => PointerInput { id: pointer, point: position, phase: PointerPhase::DoubleTap, pen: None },
                    Self::Pen(ref pen) => PointerInput { id: pen.pointer_id(), point: pen.sample.point, phase: pen.phase.into(), pen: Some(pen) },
                    _ => return None,
                })
            }
        }
    };
    (@kind TrackpadScroll) => { EventKind::Wheel };
    (@kind $event:ident) => { EventKind::$event };
}

macro_rules! event_kinds {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        /// An action route attached to a node.
        #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[non_exhaustive]
        pub enum EventKind { $($variant,)+ Custom(SmolStr) }

        impl EventKind {
            pub fn named(name: &str) -> Self {
                match name { $($name => Self::$variant,)+ _ => Self::Custom(name.into()) }
            }

            pub fn as_str(&self) -> &str {
                match self { $(Self::$variant => $name,)+ Self::Custom(name) => name.as_str() }
            }
        }
    };
}

event_kinds! {
    Click => "click", DoubleClick => "double_click", PointerDown => "pointer_down", PointerUp => "pointer_up", PointerMove => "pointer_move",
    PointerEnter => "pointer_enter", PointerLeave => "pointer_leave", Wheel => "wheel", ContextMenu => "context_menu",
    Pinch => "pinch", Rotate => "rotate", DoubleTap => "double_tap",
    KeyDown => "key_down", KeyUp => "key_up", Cancel => "cancel", Dismiss => "dismiss", Expand => "expand", Collapse => "collapse",
    AnimationStart => "animation_start", AnimationCancel => "animation_cancel",
    AnimationEnd => "animation_end", TransitionEnd => "transition_end",
    DragStart => "drag_start", DragEnd => "drag_end", DragCancel => "drag_cancel", Drop => "drop",
    Submit => "submit",
}

input_events! {
    pointer {
        PointerMove => Move(delta: [f32; 2]),
        PointerDown => Down(button: PointerButton),
        PointerUp => Up(button: PointerButton),
        Wheel => Wheel(delta: [f32; 2], modifiers: Modifiers),
        TrackpadScroll => TrackpadScroll(delta: [f32; 2], modifiers: Modifiers, phase: ScrollPhase),
    }
    other {
        /// Incremental magnification, positive when zooming in.
        Pinch { pointer: PointerId, position: [f32; 2], delta: f64, phase: ScrollPhase },
        /// Incremental rotation in degrees, positive counterclockwise.
        Rotate { pointer: PointerId, position: [f32; 2], delta: f32, phase: ScrollPhase },
        DoubleTap { pointer: PointerId, position: [f32; 2] },
        /// Stylus down, move or up with optional analog channels and coalesced samples.
        Pen(Arc<PenInput>),
        PointerLeave { id: PointerId },
        PointerCancel { id: PointerId },
        /// Cancels one world-routed physical scroll source while preserving its identity.
        /// This internal delivery is converted back into a keyed cancelled scroll sample at
        /// the receiving surface and does not invoke an authored event handler directly.
        KeyedScrollCancel { id: PointerId, sample: ScrollSample },
        ExternalFileHover { paths: Vec<PathBuf>, point: [f32; 2] },
        ExternalFileDrop { paths: Vec<PathBuf>, point: [f32; 2] },
        ExternalFileLeave,
        WindowFocus(bool),
        KeyDown { stroke: KeyStroke, repeat: bool },
        KeyUp { stroke: KeyStroke },
        /// The optional selection is relative to `text`, in UTF-16 code units.
        ImePreedit { text: SmolStr, selection_utf16: Option<Utf16Range> },
        TextCommit(SmolStr),
        Navigate { direction: NavDirection, device: ActiveInputDevice, seat: SeatId },
        /// Samples a normalized analog axis. Frame ticks coalesce left-stick updates into navigation.
        GamepadAxis { seat: SeatId, axis: GamepadAxis, value: f32 },
        /// Sets a digital direction hold, or releases it with `None`.
        GamepadNavigationHold { seat: SeatId, direction: Option<NavDirection> },
        Confirm { device: ActiveInputDevice, seat: SeatId },
        Cancel { device: ActiveInputDevice, seat: SeatId },
    }
}

impl InputEvent {
    /// Returns the stylus packet on events that opt into pen dynamics.
    pub fn pen_input(&self) -> Option<&PenInput> {
        match self {
            Self::Pen(pen) => Some(pen),
            _ => None,
        }
    }

    /// Returns a finite, nonzero scroll delta in the surface's logical pixels.
    pub fn scroll_delta(&self) -> Option<[f32; 2]> {
        let delta = match *self {
            Self::Wheel { delta, .. } => delta,
            Self::TrackpadScroll { delta, phase, .. } if phase != ScrollPhase::Cancelled => delta,
            _ => return None,
        };
        let delta = delta.map(|axis| if axis.is_finite() { axis } else { 0.0 });
        (delta != [0.0; 2]).then_some(delta)
    }

    pub fn seat(&self) -> SeatId {
        match *self {
            Self::Navigate { seat, .. }
            | Self::GamepadAxis { seat, .. }
            | Self::GamepadNavigationHold { seat, .. }
            | Self::Confirm { seat, .. }
            | Self::Cancel { seat, .. } => seat,
            _ => SeatId::PRIMARY,
        }
    }
}

type InputPath = SmallVec<[NodeId; 16]>;
const MAX_PENDING_CUES: usize = 1024;
type DropHit = (NodeId, DropZone);
pub type DropAllowed<'a> =
    dyn Fn(&UiTree, Option<NodeId>, NodeId, &DragPayload, DropZone) -> bool + 'a;

struct InputFilters<'a, 'b> {
    drop: Option<&'a DropAllowed<'a>>,
    hit: Option<&'a HitFilter<'a>>,
    hover: HoverTracking,
    pointer: PointerDispatchOptions<'b>,
    press: Option<PointerSequenceKey>,
}

pub type GestureCollection<'a> = dyn FnMut(&mut GestureCollector<'_>) + 'a;

/// Pointer adapter credentials and an optional collection hook for this dispatch.
#[derive(Default)]
pub struct PointerDispatchOptions<'a> {
    /// `None` uses the adapter's default pointer device.
    pub device: Option<InputDeviceId>,
    /// Invoked on a UI-owned primary press after built-in registrations and before the arena seals.
    pub collect_gestures: Option<&'a mut GestureCollection<'a>>,
}

impl std::fmt::Debug for PointerDispatchOptions<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PointerDispatchOptions")
            .field("device", &self.device)
            .field("collect_gestures", &self.collect_gestures.is_some())
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HoverTracking {
    Surface,
    Candidate,
    Preserve,
}

/// Caller policies used together for the duration of one input dispatch.
#[derive(Clone, Copy, Default)]
pub struct DispatchOptions<'a> {
    pub drop_allowed: Option<&'a DropAllowed<'a>>,
    pub hit_filter: Option<&'a HitFilter<'a>>,
}

impl std::fmt::Debug for DispatchOptions<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DispatchOptions")
            .field("drop_allowed", &self.drop_allowed.is_some())
            .field("hit_filter", &self.hit_filter.is_some())
            .finish()
    }
}

records! {
    #[derive(Default)]
    struct NodeInput {
        cues: SmallVec<[(CueTrigger, CueSpec); 2]>,
        actions: SmallVec<[(EventKind, ActionId); 2]>, bindings: SmallVec<[(SmolStr, WriteBinding); 1]>,
        event_argument: Option<Box<UiValue>>,
        capture: SmallVec<[CaptureRule; 1]>,
        owns_activation: bool, touch_drag: bool, control_keys: ControlKeys, action_string_limit: Option<usize>,
    }
    #[derive(Clone, Copy)]
    struct Press { point: [f32; 2], owner: NodeId, count: u8, shifted: bool }
    #[derive(Clone, Copy)]
    struct Capture { spec: PointerCapture, device: InputDeviceId, surface: NodeId, press: Option<Press>, touch_scroll: Option<capture::TouchScroll>, mode: CaptureMode, lock_cursor: PointerLockCursor, point: Option<[f32; 2]>, token: Option<TransactionId> }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum CaptureMode { Pointer, BoundEdit, ControllerEdit, GestureEdit(GestureId, ArenaCandidateId) }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ButtonState { Held, Suppressed, AwaitRelease, }
    #[derive(Clone, Copy)]
    struct ButtonPress { key: (PointerId, PointerButton), device: InputDeviceId, sequence: Option<PhysicalSequenceId>, state: ButtonState, surface: Option<NodeId> }
    #[derive(Clone, Copy)]
    struct PointerPosition { root: NodeId, id: PointerId, device: InputDeviceId, point: [f32; 2], filtered: bool, hit: Option<NodeId>, corridor: Option<submenu::HoverCorridor> }
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct HoverKey { root: NodeId, device: InputDeviceId, id: PointerId }
    #[derive(Default)]
    pub(crate) struct InputState {
        captures: SmallVec<[Capture; 4]>, hovers: SmallVec<[(HoverKey, InputPath); 4]>, hover_path: InputPath,
        pointer_positions: SmallVec<[PointerPosition; 4]>, hover_dirty: bool,
        gesture_slop: GestureSlop,
        gestures: gestures::GestureClock,
        arena: GestureArena,
        buttons: SmallVec<[ButtonPress; 4]>, ancestor_path: InputPath,
        outside_presses: SmallVec<[pointer::OutsidePress; 2]>,
        nodes: SparseSecondaryMap<NodeId, NodeInput>,
        control_pointer_focus: SparseSecondaryMap<NodeId, FocusOnPointer>,
        pub(crate) control_focus_modes: SparseSecondaryMap<NodeId, crate::FocusMode>,
        drag_sources: FxHashMap<NodeId, drag::DragSource>,
        drop_targets: FxHashMap<NodeId, drag::DropRegistration>,
        pending_drop_targets: FxHashMap<NodeId, drag::DropStamp>,
        drag_completions: Option<Arc<drag::DragCompletions>>,
        file_hover: Option<files::FileHover>,
        cues: Vec<UiCue>, cue_capacity: usize, actions: Vec<UiAction>, keymap: Keymap,
        shortcut_availability: Option<CommandAvailability>, keymap_claimed: bool,
        routing_trace: Option<RoutingTrace>,
        trace_subscribers: Vec<trace::TraceSubscriber>,
        trace_dispatch: trace::TraceDispatch,
        edits: edits::Edits, handlers: edits::Handlers,
        action_origin: Option<(SeatId, NodeId, Option<TransactionId>)>,
        cue_origin: Option<(ChangeSource, SeatId)>,
        keyboard_platform: Option<ShortcutPlatform>,
        gamepads: gamepad::Gamepads,
        dismiss_keys: SmallVec<[(NodeId, Option<PhysicalKey>); 1]>,
        ime: keyboard::ImeOwnership,
        last_real_touch: Option<f64>, emulated_buttons: SmallVec<[pointer::EmulatedPress; 2]>,
        context_points: SparseSecondaryMap<NodeId, ContextMenuOpening>,
        pub(crate) activity: u64, pub(crate) root: Option<NodeId>,
        pointer_drift: FxHashMap<SeatId, pointer::PointerDrift>,
        pointer_seats: FxHashMap<InputDeviceId, SeatId>,
        safe_corridor_stall: Option<std::time::Duration>,
        spring_load_targets: FxHashMap<NodeId, drag::SpringLoad>,
        device_projections: SparseSecondaryMap<NodeId, SmallVec<[(SeatId, ActiveInputDevice); 2]>>,
        seat_generations: FxHashMap<SeatId, u64>,
        activation: Option<NodeId>, control_key: Option<NodeId>, navigation: Option<NavDirection>, pointer_lock: Option<bool>,
    }
}

#[derive(Debug, Clone, Copy)]
struct PointerInput<'a> {
    id: PointerId,
    point: [f32; 2],
    phase: PointerPhase,
    pen: Option<&'a Arc<PenInput>>,
}

#[derive(Debug)]
struct ContextMenuOpening {
    surface: NodeId,
    occupant: OccupantId,
    point: [f32; 2],
    context: Option<Arc<CommandContext>>,
}

impl From<InputEvent> for InputSample {
    fn from(event: InputEvent) -> Self {
        event.with_origin(InputOrigin::Real)
    }
}

impl InputEvent {
    pub fn with_origin(self, origin: InputOrigin) -> InputSample {
        InputSample {
            event: self,
            origin,
        }
    }
}

impl InputResponse {
    accessors! {
        fn routed(target: Option<NodeId>, blocked: bool) -> Self =
            Self { target, consumed: blocked || target.is_some(), ..Self::default() };
    }

    fn with_verdict(mut self, verdict: InputRoutingVerdict) -> Self {
        self.verdict = verdict;
        self
    }

    fn with_route_policy(mut self, policy: crate::InputRoutePolicy) -> Self {
        if policy == crate::InputRoutePolicy::UiOnly {
            self.consumed = true;
            if self.verdict == InputRoutingVerdict::PassToEngine {
                self.verdict = InputRoutingVerdict::ConsumedByUi;
            }
        }
        self
    }
}

fn take_by<A: smallvec::Array>(
    values: &mut SmallVec<A>,
    test: impl FnMut(&A::Item) -> bool,
) -> Option<A::Item> {
    let index = values.iter().position(test)?;
    Some(values.swap_remove(index))
}

impl UiTree {
    pub fn gesture_arena(&self) -> &GestureArena {
        &self.input.arena
    }

    /// Queues a path proposal with its captured occupant while preserving the `SetPath` wire form.
    /// Set `began_session` when a Begin was already queued for this transaction. Retirement
    /// replaces an undelivered Commit for that session with a Cancel.
    pub fn queue_path_proposal(
        &mut self,
        writer: crate::OccupantId,
        path: PathId,
        channel: Option<VectorChannel>,
        source_kind: ChangeSource,
        proposal: crate::CoreEditProposal,
        began_session: bool,
    ) -> bool {
        let surface_occupant = self.occupant_id(proposal.surface.root);
        let cancel = proposal.phase == EditPhase::Cancel;
        if writer.tree != self.id()
            || proposal.surface.tree != self.id()
            || !cancel
                && (!writer.is_live_in(self)
                    || surface_occupant.is_none()
                    || proposal
                        .occupant
                        .is_none_or(|owner| !owner.is_live_in(self)))
        {
            return false;
        }
        let action = UiAction::SetPath {
            source: writer.node,
            path,
            mode: proposal.mode.clone(),
            phase: proposal.phase,
            source_kind,
            reason: proposal.reason,
            seat: proposal.seat,
            surface: proposal.surface,
            tx: proposal.tx,
            channel,
        };
        if !self.accepts_action(&action) {
            return false;
        }
        self.resolve_action_queue_with_provenance(|_, mut actions, mut stamps| {
            stamps.push(edits::AuthoredActionStamp {
                offset: actions.len(),
                node: writer.node,
                transition_epoch: None,
                occupant: Some(writer),
                origin_occupant: proposal.occupant,
                surface_occupant,
                tx: Some(proposal.tx),
                dependency: None,
                session_commit: began_session && proposal.phase == EditPhase::Commit,
                edit: Some(proposal),
            });
            actions.push(action);
            (actions, stamps)
        });
        true
    }

    pub(crate) fn has_surface_pointer_work(&self, root: NodeId) -> bool {
        (self
            .input
            .captures
            .iter()
            .any(|capture| capture.surface == root)
            || self
                .input
                .arena
                .transfers()
                .any(|(_, transfer)| transfer.root == root))
            && self.has_edge_scroll_work()
            || self.has_gamepad_work_on(root)
    }

    fn input_node(&mut self, id: NodeId, create: bool) -> Option<&mut NodeInput> {
        if create {
            self.kind(id)?;
            Some(self.input.nodes.entry(id)?.or_default())
        } else {
            self.input.nodes.get_mut(id)
        }
    }
    fn prune_input_node(&mut self, id: NodeId) {
        if self.input.nodes.get(id).is_some_and(|node| {
            node.cues.is_empty()
                && node.actions.is_empty()
                && node.event_argument.is_none()
                && node.bindings.is_empty()
                && node.capture.is_empty()
                && !node.owns_activation
                && !node.touch_drag
                && node.control_keys.is_empty()
                && node.action_string_limit.is_none()
        }) {
            self.input.nodes.remove(id);
        }
    }
    accessors! {
        pub fn set_cue(&mut self, id: NodeId, trigger: CueTrigger, cue: Option<CueSpec>) -> () = {
            if let Some(node) = self.input_node(id, cue.is_some()) {
                node.cues.retain(|(kind, _)| *kind != trigger);
                node.cues.extend(cue.map(|cue| (trigger, cue)));
            }
            self.prune_input_node(id);
        };
        /// Enables collection of up to `capacity` pending cues. Zero disables collection.
        /// Capacity is capped at 1024. Timeline markers retry when the queue is full.
        /// Other new cues are dropped when the queue is full.
        pub fn set_cue_capacity(&mut self, capacity: usize) -> () = {
            self.input.cue_capacity = capacity.min(MAX_PENDING_CUES);
            if capacity == 0 { self.input.cues = Vec::new(); }
            else { self.input.cues.truncate(self.input.cue_capacity); }
        };
        /// Attempts to queue the node's cue and reports whether one was configured.
        #[must_use]
        pub fn emit_cue(&mut self, source: NodeId, trigger: CueTrigger, source_kind: ChangeSource, seat: SeatId, screen_pos: [f32; 2]) -> bool = {
            let cue = self.input.nodes.get(source).and_then(|node| node.cues.iter().find(|(kind, _)| *kind == trigger));
            let Some((_, cue)) = cue else { return false };
            if self.input.cues.len() < self.input.cue_capacity {
                self.input.cues.push(UiCue::with_spec(source, trigger, source_kind, seat, screen_pos, cue, 0.0));
            }
            true
        };
        pub(crate) fn try_emit_cue_spec(&mut self, source: NodeId, trigger: CueTrigger, (source_kind, seat): (ChangeSource, SeatId),
            screen_pos: [f32; 2], cue: &CueSpec, subframe_offset_s: f32) -> bool = {
            if self.input.cues.len() < self.input.cue_capacity {
                self.input.cues.push(UiCue::with_spec(source, trigger, source_kind, seat, screen_pos, cue, subframe_offset_s));
                return true;
            }
            self.input.cue_capacity == 0
        };
        pub fn drain_cues(&mut self) -> std::vec::Drain<'_, UiCue> = self.input.cues.drain(..);
        /// Checks whether a queued action meets the source node's output constraints.
        pub fn accepts_action(&self, action: &UiAction) -> bool = {
            // Check on admission so a queued write stays bounded after its source is removed.
            if let UiAction::SetPath { source, mode, .. } = action {
                if self.is_text_input(*source) && self.text_presentation(*source).is_masked() { return false; }
                match mode {
                    EditMode::Absolute(value) if self.input.nodes.get(*source).and_then(|node| node.action_string_limit)
                        .is_some_and(|max| !value.strings_fit(max)) => return false,
                    EditMode::RelativeDelta(delta) | EditMode::ScaleRatio(delta) if !delta.is_finite() => return false,
                    _ => {}
                }
            }
            if let UiAction::Trigger { source, payload, .. } = action {
                return self.accepts_trigger_payload(*source, payload.as_ref());
            }
            true
        };
        fn accepts_trigger_payload(&self, source: NodeId, payload: Option<&UiValue>) -> bool =
            payload.is_none_or(|value| self.input.nodes.get(source).and_then(|node| node.action_string_limit)
                .is_none_or(|max| value.strings_fit(max)));
        /// The result of the shortcut claimed by the most recent dispatch, if any.
        pub fn last_shortcut_availability(&self) -> Option<&CommandAvailability> = self.input.shortcut_availability.as_ref();
        /// Whether the latest input dispatch was claimed by a keymap binding or chord.
        pub fn input_keymap_claimed(&self) -> bool = self.input.keymap_claimed;
        pub fn emit_action(&mut self, action: UiAction) -> () = {
            self.try_emit_action(action);
        };
        pub fn try_emit_action(&mut self, action: UiAction) -> bool = {
            if !self.accepts_action(&action) { return false; }
            self.input.actions.push(action);
            true
        };
        pub fn drain_actions(&mut self) -> std::vec::Drain<'_, UiAction> = {
            self.flush_drag_events();
            self.clear_completion_stamps();
            self.input.actions.drain(..)
        };
        pub fn retain_actions(&mut self, mut keep: impl FnMut(&UiAction) -> bool) -> () =
            self.input.handlers.retain_actions(&mut self.input.actions, |action, _| keep(action));
        pub fn pending_actions(&self) -> &[UiAction] = &self.input.actions;
        pub fn has_input_output(&self) -> bool = !self.input.actions.is_empty() || !self.input.handlers.pending.is_empty()
            || !self.input.cues.is_empty() || self.has_dismiss_attempts() || self.has_pending_drag_events();
        /// The enabled node activated by the most recent input dispatch.
        pub fn input_activation(&self) -> Option<NodeId> = self.input.activation;
        /// Controller that claimed the current key or directional navigation event.
        pub fn input_control_key(&self) -> Option<NodeId> = self.input.control_key;
        /// The navigation direction remaining after keymap and IME interception.
        pub fn input_navigation(&self) -> Option<NavDirection> = self.input.navigation;
        pub fn take_pointer_lock_request(&mut self) -> Option<bool> = self.input.pointer_lock.take();
        pub fn set_write_bindings(&mut self, id: NodeId, bindings: &[(SmolStr, WriteBinding)]) -> () =
            self.set_node_list(id, bindings, |node| &mut node.bindings);
        /// Supplies the value copied into events emitted by this node's authored actions.
        pub fn set_event_argument(&mut self, id: NodeId, payload: Option<UiValue>) -> () = {
            if let Some(node) = self.input_node(id, payload.is_some()) {
                if node.event_argument.as_deref() == payload.as_ref() { return; }
                node.event_argument = payload.map(Box::new);
            }
            self.prune_input_node(id);
        };
        /// Sets the byte limit for strings in SetPath actions emitted by this node.
        pub fn set_action_string_limit(&mut self, id: NodeId, limit: Option<usize>) -> () = {
            if let Some(node) = self.input_node(id, limit.is_some()) { node.action_string_limit = limit; }
            self.prune_input_node(id);
        };
        pub fn set_click_action(&mut self, id: NodeId, action: Option<ActionId>) -> () = {
            if self.event_action(id, &EventKind::Click) != action
                && let Some(node) = self.input_node(id, action.is_some()) {
                node.actions.retain(|(name, _)| *name != EventKind::Click);
                node.actions.extend(action.map(|action| (EventKind::Click, action)));
                self.mark_semantics(id);
                self.prune_input_node(id);
            }
        };
        fn cancel_bound_edits(&mut self, source: NodeId, source_kind: ChangeSource, reason: ChangeReason) -> () = {
            let paths = self.input.nodes.get(source).map(|node| {
                node.bindings.iter().map(|(_, binding)| binding.path).collect::<SmallVec<[_; 2]>>()
            }).unwrap_or_default();
            for path in paths {
                self.cancel_capture_path_edit(source, path, source_kind, reason);
            }
        };
    }
    pub fn set_event_actions(&mut self, id: NodeId, actions: &[(EventKind, ActionId)]) {
        let advertised = [EventKind::Click, EventKind::ContextMenu];
        let before = advertised
            .each_ref()
            .map(|event| self.event_action(id, event).is_some());
        self.set_node_list(id, actions, |node| &mut node.actions);
        if before
            != advertised
                .each_ref()
                .map(|event| self.event_action(id, event).is_some())
        {
            self.mark_semantics(id);
        }
    }
    fn set_node_list<A: smallvec::Array>(
        &mut self,
        id: NodeId,
        items: &[A::Item],
        column: fn(&mut NodeInput) -> &mut SmallVec<A>,
    ) where
        A::Item: Clone,
    {
        if let Some(node) = self.input_node(id, !items.is_empty()) {
            let list = column(node);
            list.clear();
            list.extend(items.iter().cloned());
        }
        self.prune_input_node(id);
    }
    accessors! {
        pub(crate) fn event_action(&self, id: NodeId, event: &EventKind) -> Option<ActionId> =
            Some(self.input.nodes.get(id)?.actions.iter().find(|(name, _)| name == event)?.1);
        pub(crate) fn write_binding(&self, id: NodeId, property: &str) -> Option<WriteBinding> =
            Some(self.input.nodes.get(id)?.bindings.iter().find(|(name, _)| name == property)?.1);
        #[must_use]
        pub fn trigger(&mut self, source: NodeId, event: &EventKind, source_kind: ChangeSource) -> bool =
            self.trigger_for_seat(source, event, source_kind, self.event_seat());
        #[must_use]
        pub fn trigger_for_seat(&mut self, source: NodeId, event: &EventKind, source_kind: ChangeSource, seat: SeatId) -> bool = {
            self.trigger_routed(source, event, source_kind, seat, None)
        };
        fn trigger_id(&mut self, source: NodeId, action: ActionId, source_kind: ChangeSource) -> () =
            self.emit_trigger(source, action, None, source_kind, self.event_seat());
        /// Originating seat while handling an input event, or the primary seat outside dispatch.
        pub fn event_seat(&self) -> SeatId = self.input.action_origin.map_or(SeatId::PRIMARY, |(seat, _, _)| seat);
        pub(crate) fn cue_origin(&self) -> (ChangeSource, SeatId) = self.input.cue_origin.unwrap_or_else(|| self.input.action_origin.map_or(
            (ChangeSource::Programmatic, SeatId::PRIMARY), |(seat, _, _)| (self.active_input_device_for_seat(seat).source(), seat)));
        pub fn context_menu_point(&self, surface: NodeId, source: NodeId) -> Option<[f32; 2]> = {
            Some(self.context_menu_opening(surface, source)?.point)
        };
        pub fn context_menu_command_context(&self, surface: NodeId, source: NodeId) -> Option<Arc<CommandContext>> =
            self.context_menu_opening(surface, source)?.context.clone();
        fn context_menu_opening(&self, surface: NodeId, source: NodeId) -> Option<&ContextMenuOpening> = {
            self.input.context_points.get(source).filter(|opening| {
                opening.surface == surface && opening.occupant.is_live_in(self)
            })
        };
        pub(crate) fn pointer_point_in(&self, root: NodeId, id: PointerId) -> Option<[f32; 2]> = self.input.pointer_positions.iter()
            .rfind(|position| position.root == root && position.id == id).map(|position| position.point);
        fn pointer_point_for(&self, key: HoverKey) -> Option<[f32; 2]> = self.input.pointer_positions.iter()
            .find(|position| position.key() == key).map(|position| position.point);
    }

    fn trigger_routed(
        &mut self,
        source: NodeId,
        event: &EventKind,
        source_kind: ChangeSource,
        seat: SeatId,
        pen: Option<&Arc<PenInput>>,
    ) -> bool {
        let cleared = *event == EventKind::Click
            && seat == SeatId::PRIMARY
            && self.clear_linked_text(source, source_kind);
        self.queue_routed_authored_event(source, event, source_kind, seat, pen)
            || self.event_action(source, event).is_some_and(|action| {
                let payload = self
                    .input
                    .nodes
                    .get(source)
                    .and_then(|node| node.event_argument.as_deref())
                    .cloned();
                self.emit_trigger(source, action, payload, source_kind, seat);
                true
            })
            || cleared
    }

    pub fn emit_trigger(
        &mut self,
        source: NodeId,
        action: ActionId,
        payload: Option<UiValue>,
        source_kind: ChangeSource,
        seat: SeatId,
    ) {
        let (surface, tx) = self.trigger_origin(source);
        self.emit_action(UiAction::Trigger {
            source,
            action,
            payload,
            source_kind,
            seat,
            surface,
            tx,
            point: None,
            command_context: self.layer_selection_context(source, seat),
        });
    }

    /// Pairs a presenting root with the identity of the tree that owns it.
    pub fn surface_origin(&self, root: NodeId) -> SurfaceOrigin {
        SurfaceOrigin {
            tree: self.id(),
            root,
        }
    }

    fn trigger_origin(&mut self, source: NodeId) -> (SurfaceOrigin, TransactionId) {
        let new_tx = TransactionId::allocate;
        let (root, tx) = if let Some((_, surface, tx)) = &mut self.input.action_origin {
            (*surface, *tx.get_or_insert_with(new_tx))
        } else {
            (self.interaction_root(source), new_tx())
        };
        (self.surface_origin(root), tx)
    }

    /// Shares the input origin with controllers that continue handling the event after dispatch.
    pub fn with_input_origin<T>(
        &mut self,
        surface: NodeId,
        seat: SeatId,
        run: impl FnOnce(&mut Self) -> T,
    ) -> T {
        if self
            .input
            .action_origin
            .is_some_and(|(active_seat, active_surface, _)| {
                (active_seat, active_surface) == (seat, surface)
            })
        {
            return run(self);
        }
        let previous = self.input.action_origin.replace((seat, surface, None));
        let result = run(self);
        self.input.action_origin = previous;
        result
    }

    /// Applies deferred state changes with their original input source and seat.
    pub fn with_cue_origin<T>(
        &mut self,
        origin: (ChangeSource, SeatId),
        run: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let previous = self.input.cue_origin.replace(origin);
        let result = run(self);
        self.input.cue_origin = previous;
        result
    }

    /// Routes a context menu invocation with its opening point in the presenting surface.
    #[must_use]
    pub fn trigger_context_menu(
        &mut self,
        source: NodeId,
        source_kind: ChangeSource,
        pointer_point: Option<[f32; 2]>,
    ) -> bool {
        self.trigger_context_menu_for_target(source, source, source_kind, pointer_point)
    }

    pub(crate) fn trigger_context_menu_for_target(
        &mut self,
        source: NodeId,
        target: NodeId,
        source_kind: ChangeSource,
        pointer_point: Option<[f32; 2]>,
    ) -> bool {
        self.trigger_routed_context_menu(source, target, source_kind, pointer_point, None)
    }

    fn trigger_routed_context_menu(
        &mut self,
        source: NodeId,
        target: NodeId,
        source_kind: ChangeSource,
        pointer_point: Option<[f32; 2]>,
        pen: Option<&Arc<PenInput>>,
    ) -> bool {
        if !self.has_node_event(source, &EventKind::ContextMenu) {
            return false;
        }
        let (surface, tx) = self.trigger_origin(source);
        let Some(point) = pointer_point
            .or_else(|| self.context_menu_anchor(surface.root, target))
            .filter(|point| point.iter().all(|value| value.is_finite()))
        else {
            return false;
        };
        let Some(occupant) = self.occupant_id(source) else {
            return false;
        };
        let seat = self.event_seat();
        let command_context = self
            .capture_command_context(surface.root, seat, Some(target))
            .map(Arc::new);
        self.input.context_points.insert(
            source,
            ContextMenuOpening {
                surface: surface.root,
                occupant,
                point,
                context: command_context.clone(),
            },
        );
        if self.queue_authored_event(
            source,
            &EventKind::ContextMenu,
            AuthoredEventInput {
                source_kind,
                seat,
                surface,
                tx,
                point: Some(point),
                command_context: command_context.clone(),
                payload: None,
            },
            pen,
        ) {
            return true;
        }
        let Some(action) = self.event_action(source, &EventKind::ContextMenu) else {
            return false;
        };
        let payload = self
            .input
            .nodes
            .get(source)
            .and_then(|node| node.event_argument.as_deref())
            .cloned();
        self.emit_action(UiAction::Trigger {
            source,
            action,
            payload,
            source_kind,
            seat,
            surface,
            tx,
            point: Some(point),
            command_context,
        });
        true
    }

    pub(crate) fn context_menu_anchor(&self, surface: NodeId, target: NodeId) -> Option<[f32; 2]> {
        let bounds = self.visible_anchor_bounds(surface, target)?;
        Some([bounds.x, bounds.y + bounds.height])
    }
    /// Emits a two-way update when the authoring policy accepts the edit.
    #[must_use]
    pub fn edit_bound_value(&mut self, source: NodeId, property: &str, edit: ValueEdit) -> bool {
        let Some(binding) = self.write_binding(source, property) else {
            return false;
        };
        if edit.phase != EditPhase::Cancel && binding.commit != edit.trigger {
            return false;
        }
        self.emit_path_edit(
            source,
            binding.path,
            edit.mode,
            edit.phase,
            edit.source_kind,
        );
        true
    }
    accessors! {
        pub fn input_activity(&self) -> u64 = self.input.activity;
        /// Gives a control first claim on activation and pointer gestures over its ancestors.
        pub fn set_control_activation(&mut self, id: NodeId, enabled: bool) -> () = {
            if let Some(node) = self.input_node(id, enabled) { node.owns_activation = enabled; }
            if !enabled { self.prune_input_node(id); }
        };
        /// Reserves touch motion for a control's drag before ancestor scrolling.
        pub fn set_touch_drag(&mut self, id: NodeId, enabled: bool) -> () = {
            if let Some(node) = self.input_node(id, enabled) { node.touch_drag = enabled; }
            if !enabled { self.prune_input_node(id); }
        };
        fn owns_activation(&self, id: NodeId) -> bool = self.is_text_input(id) || self.is_text_selectable(id)
            || self.input.nodes.get(id).is_some_and(|node| node.owns_activation);
        pub(crate) fn remove_input_node(&mut self, id: NodeId) -> () = {
            if self.input.root == Some(id) { self.input.root = None; }
            if self.has_gamepad_axis_state() { self.clear_gamepad_axes(id); }
            self.input.pointer_positions.retain(|pointer| pointer.root != id);
            self.input.gestures.remove_node(id);
            self.input.ime.remove_node(id);
            self.remove_tooltip(id);
            self.input.context_points.remove(id);
            self.retire_keymap_node(id);
            self.remove_wheel_scroll_target(id);
            self.input.nodes.remove(id);
            self.input.device_projections.remove(id);
            self.input.control_pointer_focus.remove(id);
            self.input.control_focus_modes.remove(id);
            self.retire_authored_input(id);
            self.input.drag_sources.remove(&id);
            self.input.drop_targets.remove(&id);
            self.input.spring_load_targets.remove(&id);
            self.invalidate_drop_destination(id);
        };
    }
    /// The device observed on this live presenting surface for the selected seat.
    pub fn input_device_on(&self, surface: NodeId, seat: SeatId) -> ActiveInputDevice {
        self.input
            .device_projections
            .get(surface)
            .and_then(|entries| entries.iter().find(|(id, _)| *id == seat))
            .map_or_else(ActiveInputDevice::default, |(_, device)| *device)
    }

    pub fn retire_input_seat(&mut self, seat: SeatId) {
        let generation = self.input.seat_generations.entry(seat).or_default();
        *generation = generation.wrapping_add(1);
        self.clear_seat_pointer_hovers(seat);
        self.input.pointer_drift.remove(&seat);
        self.input.pointer_seats.retain(|_, owner| *owner != seat);
        self.scope_tree.forget_seat(seat);
        self.forget_gamepad_axes(seat);
        self.cancel_key_chords_for_seat(seat);
        self.retire_focus_seat(seat);
        self.retire_seat_layers(seat);
        for (_, entries) in &mut self.input.device_projections {
            entries.retain(|(id, _)| *id != seat);
        }
    }

    pub(crate) fn current_input_seat(&self) -> Option<SeatId> {
        self.input.action_origin.map(|(seat, _, _)| seat)
    }

    pub fn input_seat_generation(&self, seat: SeatId) -> u64 {
        self.input
            .seat_generations
            .get(&seat)
            .copied()
            .unwrap_or_default()
    }

    fn switch_device(&mut self, seat: SeatId, device: ActiveInputDevice) {
        self.switch_device_with_focus(seat, device, false);
    }

    fn switch_device_with_focus(
        &mut self,
        seat: SeatId,
        device: ActiveInputDevice,
        preserve_focus_visible: bool,
    ) {
        if let Some((_, surface, _)) = self.input.action_origin
            && self.kind(surface).is_some()
            && let Some(entry) = self.input.device_projections.entry(surface)
        {
            let entries = entry.or_default();
            if let Some((_, current)) = entries.iter_mut().find(|(id, _)| *id == seat) {
                *current = device;
            } else {
                entries.push((seat, device));
            }
        }
        if seat == SeatId::PRIMARY {
            self.input.activity = crate::tree::next_identity();
        }
        let now = self.input_clock().now();
        if device != self.active_input_device_for_seat(seat) || device == ActiveInputDevice::Gamepad
        {
            self.input.pointer_drift.entry(seat).or_default().reset(now);
        }
        if self.set_seat_device(seat, device, preserve_focus_visible) {
            self.clear_seat_pointer_hovers(seat);
            if device != ActiveInputDevice::Gamepad {
                self.cancel_gamepad_hold(seat);
            }
        }
    }

    accessors! {
        fn routed_ancestors(&self, root: NodeId, target: NodeId) -> impl Iterator<Item = NodeId> + '_ =
            successors(Some(target), move |&id| if id == root { None } else { self.route_parent(id) });
        fn route(&self, root: NodeId, target: NodeId, path: &mut InputPath) -> () =
            path.extend(self.routed_ancestors(root, target));
        fn disabled_in(&self, path: &[NodeId]) -> Option<NodeId> =
            path.iter().copied().find(|&id| self.locally_disabled(id));
        pub(crate) fn interactive_viewport(&self, id: NodeId) -> bool =
            matches!(self.kind(id), Some(NodeKind::Viewport { interactive: true, .. }));
        fn blur_pointer_focus(&mut self, root: NodeId) -> () = {
            let seat = self.event_seat();
            if self.focused_for_seat(seat).is_some_and(|id| self.can_interact_for_seat(root, seat, id, Interaction::Pointer)) {
                self.focus_in(root, seat, None, FocusCause::Pointer);
            }
        };
        fn activation_owner(&self, path: &[NodeId]) -> Option<NodeId> = path.iter().copied()
            .find(|&id| self.owns_activation(id) || self.has_node_event(id, &EventKind::Click)
                || self.has_node_event(id, &EventKind::DoubleClick));
    }

    fn bubble<const TRACE: bool>(
        &mut self,
        path: &[NodeId],
        event: &EventKind,
        source: ChangeSource,
        pen: Option<&Arc<PenInput>>,
    ) -> bool {
        let seat = self.event_seat();
        let handler = path
            .iter()
            .copied()
            .find(|&id| self.trigger_routed(id, event, source, seat, pen));
        if TRACE && let Some(handler) = handler {
            self.trace_handler(handler);
        }
        handler.is_some()
    }

    fn activate(
        &mut self,
        root: NodeId,
        path: &[NodeId],
        source: ChangeSource,
        seat: SeatId,
        point: [f32; 2],
        pen: Option<&Arc<PenInput>>,
    ) -> bool {
        let owner = self.activation_owner(path);
        self.input.activation = owner.or(path.first().copied());
        let editing = seat == SeatId::PRIMARY
            && self
                .input
                .activation
                .is_some_and(|id| self.focused() == Some(id) && self.focus_text(root, id));
        let cue = path
            .iter()
            .any(|&id| self.emit_cue(id, CueTrigger::Click, source, seat, point));
        owner.is_some_and(|id| {
            self.trigger_routed(id, &EventKind::Click, source, seat, pen)
                || self.owns_activation(id)
        }) || cue
            || editing
    }
    /// Routes one surface-local input with the caller's current hit and drop policies.
    #[must_use]
    pub fn dispatch(
        &mut self,
        root: NodeId,
        event: impl Into<InputSample>,
        options: DispatchOptions<'_>,
    ) -> InputResponse {
        self.dispatch_with_pointer_options(root, event, options, PointerDispatchOptions::default())
    }

    /// Routes an input with physical pointer identity and pre-seal gesture collection.
    #[must_use]
    pub fn dispatch_with_pointer_options(
        &mut self,
        root: NodeId,
        event: impl Into<InputSample>,
        options: DispatchOptions<'_>,
        pointer: PointerDispatchOptions<'_>,
    ) -> InputResponse {
        self.dispatch_pointer_input(root, event.into(), options, pointer, None)
    }

    /// Routes an adapter-stamped press through ordinary input and gesture collection.
    #[must_use]
    pub fn dispatch_with_pointer_sequence(
        &mut self,
        root: NodeId,
        event: impl Into<InputSample>,
        options: DispatchOptions<'_>,
        mut pointer: PointerDispatchOptions<'_>,
        key: PointerSequenceKey,
    ) -> InputResponse {
        pointer.device = Some(key.device);
        self.dispatch_pointer_input(root, event.into(), options, pointer, Some(key))
    }

    fn dispatch_pointer_input(
        &mut self,
        root: NodeId,
        sample: InputSample,
        options: DispatchOptions<'_>,
        pointer: PointerDispatchOptions<'_>,
        key: Option<PointerSequenceKey>,
    ) -> InputResponse {
        self.input.keymap_claimed = false;
        if key.is_some_and(|key| !self.accepts_pointer_sequence(root, &sample.event, key))
            || self.suppress_emulated_input(&sample.event, sample.origin)
        {
            self.start_number_wheel_dispatch();
            let device = pointer.device.unwrap_or_default();
            let seat = self.seat_for_input(&sample.event, device);
            let mut response = suppressed_input();
            response.pointer_device = device;
            return self.finish_input_dispatch(root, seat, response);
        }
        self.dispatch_classified_input_with(
            root,
            sample.event,
            options,
            HoverTracking::Surface,
            pointer,
            key,
        )
    }

    /// Resolves an event's seat with the same physical-device mapping as dispatch.
    /// Callers capturing pre-dispatch state should supply the device they will dispatch with.
    pub fn seat_for_input(&self, event: &InputEvent, device: InputDeviceId) -> SeatId {
        if event.pointer_id().is_some() {
            self.pointer_device_seat(device)
        } else {
            event.seat()
        }
    }

    pub(crate) fn end_input_frame(&mut self) {
        let now = self.input_time();
        self.input.ime.next_frame(now);
    }

    fn dispatch_classified_input(
        &mut self,
        root: NodeId,
        event: InputEvent,
        options: DispatchOptions<'_>,
        hover: HoverTracking,
    ) -> InputResponse {
        self.dispatch_classified_input_with(
            root,
            event,
            options,
            hover,
            PointerDispatchOptions::default(),
            None,
        )
    }

    fn dispatch_classified_input_with(
        &mut self,
        root: NodeId,
        event: InputEvent,
        options: DispatchOptions<'_>,
        hover: HoverTracking,
        pointer: PointerDispatchOptions<'_>,
        press: Option<PointerSequenceKey>,
    ) -> InputResponse {
        self.start_number_wheel_dispatch();
        if let InputEvent::KeyedScrollCancel { mut sample, .. } = event {
            sample.phase = ScrollPhase::Cancelled;
            sample.delta = [0.0; 2];
            return self.dispatch_scroll_sample_with_options(
                root,
                sample,
                Modifiers::default(),
                options,
            );
        }
        self.reap_mount_interaction_scopes();
        self.reap_portals();
        let device = pointer.device.unwrap_or_default();
        let seat = self.seat_for_input(&event, device);
        if event.pointer_id().is_none() {
            self.note_seat_surface(root, seat);
        }
        let previous_device = self.set_legacy_wheel_device(device);
        let filters = InputFilters {
            drop: options.drop_allowed,
            hit: options.hit_filter,
            hover,
            pointer,
            press,
        };
        let mut response = self.with_input_origin(root, seat, |tree| {
            if tree.is_routing_trace_enabled(root)
                && let Some(kind) = RoutingEvent::of(&event)
            {
                return tree.trace_dispatch(root, kind, seat, |tree| {
                    tree.route_input::<true>(root, event, filters)
                });
            }
            tree.route_input::<false>(root, event, filters)
        });
        self.set_legacy_wheel_device(previous_device);
        response.pointer_device = device;
        self.finish_input_dispatch(root, seat, response)
    }

    pub(crate) fn finish_input_dispatch(
        &mut self,
        root: NodeId,
        seat: SeatId,
        mut response: InputResponse,
    ) -> InputResponse {
        self.finish_number_wheel_dispatch();
        response.seat = seat;
        if response.verdict == InputRoutingVerdict::PassToEngine && response.consumed {
            response.verdict = InputRoutingVerdict::ConsumedByUi;
        }
        self.input.keymap.last_routing_verdict = Some((root, seat, response.verdict));
        self.record_diagnostic(crate::FrameDiagnosticRecord::RoutingVerdict {
            surface_root: root,
            seat,
            verdict: response.verdict,
        });
        response
    }

    fn route_input<const TRACE: bool>(
        &mut self,
        root: NodeId,
        event: InputEvent,
        filters: InputFilters<'_, '_>,
    ) -> InputResponse {
        let hit_filter = filters.hit;
        let device = filters.pointer.device.unwrap_or_default();
        self.track_observation(|stats| stats.input_events += 1);
        let seat = self.event_seat();
        let primary = seat == SeatId::PRIMARY;
        let physical_pointer = event.pointer_id().is_some();
        if primary {
            self.input.root = self.kind(root).is_some().then_some(root);
        }
        self.sync_focus_surface(root, seat);
        self.input.activation = None;
        self.input.control_key = None;
        self.input.navigation = None;
        self.input.shortcut_availability = None;
        self.reconcile_active_pointer_hover();
        self.refresh_affines();
        let mut path = std::mem::take(&mut self.input.ancestor_path);
        path.clear();
        let pointer = event.pointer();
        let has_pointer = pointer.is_some();
        let window_blurred = matches!(event, InputEvent::WindowFocus(false));
        let window_refocused =
            matches!(event, InputEvent::WindowFocus(true)) && !self.window_has_focus(root);
        let pressed_pointer = pointer.and_then(|pointer| {
            matches!(pointer.phase, PointerPhase::Down(_)).then_some(pointer.id)
        });
        let keyboard = matches!(event, InputEvent::KeyDown { .. });
        let previous_focus = self.focused_for_seat(seat);
        let cancel_tooltip = pressed_pointer.is_some()
            || event.scroll_delta().is_some()
            || matches!(
                event,
                InputEvent::ExternalFileHover { .. }
                    | InputEvent::ExternalFileDrop { .. }
                    | InputEvent::KeyDown { .. }
                    | InputEvent::Cancel { .. }
            );
        if pressed_pointer.is_some() && primary {
            self.finish_ime_key_sequence(root);
        }
        let mut response = if let Some(pointer) = pointer {
            self.pointer::<TRACE>(root, pointer, &mut path, filters)
        } else if let (InputEvent::PointerCancel { .. }, Some(press)) = (&event, filters.press) {
            self.cancel_dispatched_press(root, press)
        } else {
            match event {
                InputEvent::PointerCancel { id } => {
                    self.forget_pointer_in_for_device(root, device, id);
                    let scrolled = self.cancel_smooth_wheel(root, id);
                    let cancelled = self.cancel_sequences_where(|tree, gesture, sequence| {
                        !tree.input.arena.is_legacy(gesture)
                            && sequence.surface == root
                            && sequence.key.device == device
                            && sequence.key.pointer == id
                    }) != 0;
                    if self.pointer_owned_elsewhere_for(root, device, id)
                        || self.input.buttons.iter().any(|press| {
                            press.device == device
                                && press.key.0 == id
                                && press.state != ButtonState::AwaitRelease
                                && press.surface.is_some_and(|surface| surface != root)
                        })
                    {
                        InputResponse::routed(None, scrolled || cancelled)
                            .with_verdict(InputRoutingVerdict::CleanupOnly)
                    } else {
                        self.break_pointer_clicks(root, device, id, None);
                        let mut response =
                            self.cancel_pointer_for(device, id, ChangeReason::CaptureLost);
                        self.release_buttons_for(device, id);
                        response.consumed |= scrolled || cancelled;
                        response.with_verdict(InputRoutingVerdict::CleanupOnly)
                    }
                }
                InputEvent::PointerLeave { id } => {
                    let ui_hover = self
                        .pointer_hit_in_for_device(root, device, id)
                        .is_some_and(|target| {
                            self.input_route_policy(root, target)
                                != crate::InputRoutePolicy::EngineOnly
                        });
                    let mut cleared = false;
                    for index in 0..self.input.captures.len() {
                        let capture = &mut self.input.captures[index];
                        if capture.surface != root
                            || capture.spec.id != id
                            || capture.device != device
                        {
                            continue;
                        }
                        capture.point = None;
                        let capture = *capture;
                        self.retire_edge_scroll_capture(capture);
                        self.refresh_press_path(capture);
                        cleared = true;
                    }
                    self.forget_pointer_in_for_device(root, device, id);
                    cleared |= self.leave_transfer_pointer(root, device, id);
                    InputResponse::default().with_verdict(if cleared {
                        InputRoutingVerdict::CleanupOnly
                    } else if ui_hover && self.pointer_hit_in_for_device(root, device, id).is_none()
                    {
                        InputRoutingVerdict::ControlDefault
                    } else {
                        InputRoutingVerdict::PassToEngine
                    })
                }
                InputEvent::ExternalFileHover {
                    paths,
                    point: [x, y],
                } => self.hover_external_files(root, [x, y], &paths, filters.hit),
                InputEvent::ExternalFileDrop {
                    paths,
                    point: [x, y],
                } => self.drop_external_files(root, [x, y], paths, filters.hit),
                InputEvent::ExternalFileLeave => self.leave_external_files(root),
                InputEvent::GamepadAxis { seat, axis, value } => {
                    self.route_gamepad_axis(root, seat, axis, value)
                }
                InputEvent::GamepadNavigationHold { seat, direction } => {
                    self.route_gamepad_hold(root, seat, direction)
                }
                event => self.dispatch_keys::<TRACE>(root, event, &mut path, hit_filter),
            }
        };
        self.input.ancestor_path = path;
        if let Some(filter) = hit_filter {
            self.reconcile_pointer_hover_with_hit_filter(root, Some(filter));
        } else {
            self.reconcile_active_pointer_hover();
        }
        if window_refocused {
            self.suppress_restored_tooltips(root);
        } else if cancel_tooltip && !response.ime_owned {
            let new_focus = self
                .focused_for_seat(seat)
                .filter(|&id| keyboard && Some(id) != previous_focus);
            if !pressed_pointer.is_some_and(|pointer| {
                self.interactive_tooltip_contains_press(root, pointer, response.target)
            }) {
                self.cancel_tooltip_for_target(root, response.target.or(previous_focus), new_focus);
            }
            if new_focus.is_some() {
                let _ = self.tick_tooltips(root, 0.0);
            }
        } else if !window_blurred && (has_pointer || self.has_tooltip_work()) {
            let _ = self.tick_tooltips(root, 0.0);
        }
        if primary || physical_pointer {
            response.pointer_lock = self.take_pointer_lock_request();
        }
        response
    }
}

fn suppressed_input() -> InputResponse {
    InputResponse {
        verdict: InputRoutingVerdict::CleanupOnly,
        consumed: true,
        suppressed: true,
        ..InputResponse::default()
    }
}

impl TransactionId {
    /// Allocates an ID for a controller transaction that spans multiple input events.
    pub fn allocate() -> Self {
        Self(crate::tree::next_identity())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NodeKind, NodeStyle};

    #[test]
    fn three_drag_handles_stay_inline() {
        let payload = DragPayload::with_handles(DragKindId(1), [10, 20, 30]);
        assert_eq!(payload.handles.as_slice(), [10, 20, 30]);
        assert!(!payload.handles.spilled());
        assert!(!payload.clone().handles.spilled());
    }

    #[test]
    fn clearing_input_configuration_releases_the_last_sparse_entry() {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.set_key_context(node, None);
        tree.set_control_keys(node, ControlKeys::empty());
        assert!(tree.input.nodes.get(node).is_none());

        tree.set_key_context(node, Some(ContextTag("panel".into())));
        tree.set_control_keys(node, ControlKeys::EDGES);
        tree.set_key_context(node, None);
        assert!(tree.has_control_keys(node));
        tree.set_control_keys(node, ControlKeys::empty());
        assert!(tree.input.nodes.get(node).is_none());

        tree.set_key_context(node, Some(ContextTag("panel".into())));
        assert!(tree.key_context(node).is_some());
        tree.set_key_context(node, None);
        assert!(tree.key_context(node).is_none());
        assert!(tree.input.nodes.get(node).is_none());
    }
}
