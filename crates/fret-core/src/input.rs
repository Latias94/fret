//! Host-agnostic input events, change provenance, `UiAction` queue, and 3D raycast projection.

use std::{
    iter::successors,
    ops::Range,
    sync::{Arc, Weak},
};

use fret_render::{Color, Rect};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use slotmap::SparseSecondaryMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::behaviors::{FocusCause, Interaction, Layer, LayerKind, accepts_focus};
use crate::layout::{Display, LayoutDirection, Length, Overflow};
use crate::semantics::{SemanticsFlags, SemanticsNode};
use crate::tree::{Affine2, accessors, records};
use crate::value::update;
use crate::{
    NodeId, NodeKind, NodeStyle, PathId, PointerEvents, PseudoState, Transform2d, TreeId, UiTree,
    UiValue,
};

records! {
    #[derive(Clone, PartialEq, Serialize, Deserialize, Copy, Eq, Hash, Default)]
    /// Interned action identifier emitted by interactive UI nodes.
    pub struct ActionId(pub u32);

    #[derive(Clone, PartialEq, Serialize, Deserialize, Copy, Eq, Hash)]
    /// Gamepad/keyboard directional navigation inputs.
    pub enum NavDirection { Up, Down, Left, Right, }

    #[derive(Clone, PartialEq, Serialize, Deserialize, Copy, Eq, Hash, Default)]
    /// Causality source tagging UI actions and mutations (supports Undo/telemetry/modality).
    pub enum ChangeSource { Mouse, Touch, Pen, Ray3D, Gamepad, Keyboard, #[default] Programmatic, Agent, }

    #[derive(Clone, PartialEq, Serialize, Deserialize, Copy, Eq, Hash, Default)]
    /// Edit lifecycle enabling Undo/Redo coalescing across continuous drags (`ADR-0002`).
    pub enum EditPhase { Begin, Live, #[default] Commit, Cancel, }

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
        pub value: UiValue, pub phase: EditPhase, pub trigger: CommitPolicy, pub source_kind: ChangeSource,
    }
    #[derive(Clone, PartialEq, Serialize, Deserialize, Copy, Eq, Hash, Default)]
    pub struct Modifiers { pub shift: bool, pub ctrl: bool, pub alt: bool, pub meta: bool, }
    #[derive(Clone, PartialEq, Serialize, Deserialize, Eq, Hash)]
    pub enum KeyCode {
        Character(SmolStr), Arrow(NavDirection), Tab, Enter, Escape, Space, Backspace, Delete,
        Home, End, PageUp, PageDown, Function(u8), Modifier,
    }
    #[derive(Clone, PartialEq, Serialize, Deserialize, Eq, Hash)]
    pub struct KeyStroke { pub key: KeyCode, pub modifiers: Modifiers }
    #[derive(Clone, PartialEq, Serialize, Deserialize, Eq, Hash)]
    pub struct ContextTag(pub SmolStr);
    #[derive(Clone, PartialEq, Serialize, Deserialize, Eq)]
    pub struct KeyBinding {
        pub chord: SmallVec<[KeyStroke; 2]>, pub context: Option<ContextTag>, pub action: ActionId,
        pub layer: i32, pub allow_in_text_input: bool, pub repeat: bool,
    }

    #[derive(Clone, PartialEq, Serialize, Deserialize, Copy, Eq, Hash)]
    pub struct DragKindId(pub u32);
    #[derive(Clone, PartialEq, Serialize, Deserialize, Eq)]
    pub struct DragPayload { pub kind: DragKindId, pub handle: u64, pub text: Option<SmolStr>, }
    #[derive(Clone, PartialEq, Serialize, Deserialize, Copy, Eq)]
    pub enum DropZone { Inside, Before, After, }
    #[derive(Clone, PartialEq, Eq)]
    pub struct DropTarget {
        pub accepts: SmallVec<[DragKindId; 2]>,
        /// Divide the local height into Before, Inside, and After thirds.
        pub vertical_zones: bool,
    }

    #[derive(Clone, PartialEq, Serialize, Deserialize)]
    /// Action emitted by UI interaction for the host engine to consume at a deterministic frame point.
    pub enum UiAction {
        Trigger { source: NodeId, action: ActionId, source_kind: ChangeSource },
        SetPath { source: NodeId, path: PathId, value: UiValue, phase: EditPhase, source_kind: ChangeSource },
        /// A foreign source has no local node ID. Its identity travels in the payload.
        DragDrop { source: Option<NodeId>, target: NodeId, payload: DragPayload, zone: DropZone, source_kind: ChangeSource },
    }
    #[derive(Clone, PartialEq, Serialize, Deserialize, Copy, Eq, Hash)]
    pub enum PointerId { Mouse, Touch(u64), Pen(u64), Ray(u32), }
    #[derive(Clone, PartialEq, Copy, Eq, Hash)]
    pub enum PointerButton { Primary, Secondary, Middle, Other(u16), }
    #[derive(Clone, PartialEq, Copy, Eq, Default)]
    pub enum CursorIcon { #[default] Default, Pointer, Text, Crosshair, Grab, Grabbing,
        EwResize, NsResize, NeswResize, NwseResize, ColResize, RowResize, Move,
        NotAllowed, Wait, Progress, Help, Copy, ZoomIn, ZoomOut, }
    #[derive(Clone, PartialEq, Copy, Default)]
    pub struct InputResponse {
        pub consumed: bool,
        /// A focused editor received the key and can accept its native text as a follow-up event.
        pub accepts_text: bool,
        pub target: Option<NodeId>, pub viewport_hit: Option<(NodeId, [f32; 2])>,
        pub cursor: CursorIcon, pub pointer_lock: Option<bool>,
    }
    #[derive(Clone, PartialEq, Copy, Eq)]
    pub struct PointerCapture {
        pub id: PointerId, pub button: PointerButton, pub target: NodeId,
        pub pointer_lock: bool, pub cancel_on_escape: bool,
    }
    #[derive(Clone, PartialEq, Copy, Eq)]
    pub enum CueTrigger { Hover, Focus, Click, Disabled, }
    #[derive(Clone, PartialEq, Eq, Hash)]
    pub struct CueId(pub SmolStr);
    #[derive(Clone, PartialEq, Copy, Eq, Default)]
    pub enum HapticKind { #[default] None, Light, Medium, Heavy, }
    #[derive(Clone, PartialEq, Eq)]
    pub struct CueSpec { pub cue: CueId, pub haptic: HapticKind }

    #[derive(Clone, PartialEq)]
    pub struct UiCue {
        pub source: NodeId, pub trigger: CueTrigger, pub cue: CueId, pub haptic: HapticKind,
        pub source_kind: ChangeSource, pub seat: u32, pub screen_pos: [f32; 2],
    }

    #[derive(Clone, PartialEq, Copy)]
    /// 3D picking ray in world space.
    pub struct Ray3 { pub origin: [f32; 3], pub dir: [f32; 3] }

    #[derive(Clone, PartialEq, Copy)]
    /// Finite 3D world-space UI quad used for diegetic raycast hit-testing.
    pub struct WorldUiQuad {
        pub origin: [f32; 3], pub right: [f32; 3], pub down: [f32; 3],
        pub width_px: f32, pub height_px: f32, pub pixels_per_unit: f32,
    }
    #[derive(Clone, PartialEq, Copy)]
    pub struct WorldUiHit {
        pub x: f32, pub y: f32,
        /// Ray parameter `t`. With a unit ray direction this is a world-space distance.
        pub distance: f32,
        pub front_facing: bool,
    }
    #[derive(Clone, Default)]
    /// Interns action names into stable identifiers.
    pub struct ActionInterner { ids: FxHashMap<SmolStr, ActionId>, names: Vec<SmolStr> }
    #[derive(Default)]
    pub struct Keymap { bindings: Vec<KeyBinding>, pending: Option<KeyStroke> }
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
        fn device(self) -> ActiveInputDevice = match self {
            Self::Mouse => ActiveInputDevice::Mouse,
            Self::Touch(_) | Self::Pen(_) => ActiveInputDevice::Touch,
            Self::Ray(_) => ActiveInputDevice::Ray3D,
        };
        pub fn source(self) -> ChangeSource = match self {
            Self::Pen(_) => ChangeSource::Pen,
            _ => self.device().source(),
        };
    }
}

impl Modifiers {
    accessors! { pub fn shortcut(self) -> bool = self.ctrl || self.alt || self.meta; }
}

impl WriteBinding {
    accessors! {
        pub(crate) fn action(self, source: NodeId, value: UiValue, phase: EditPhase, source_kind: ChangeSource) -> UiAction =
            UiAction::SetPath { source, path: self.path, value, phase, source_kind };
    }
}

macro_rules! devices {
    ($($(#[$attr:meta])* $variant:ident: $name:literal,)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
        pub enum ActiveInputDevice { $($(#[$attr])* $variant,)* }

        impl ActiveInputDevice {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $name,)* }
            }
            pub fn source(self) -> ChangeSource {
                match self { $(Self::$variant => ChangeSource::$variant,)* }
            }
            pub(crate) fn focus_visible(self) -> bool {
                matches!(self, Self::Keyboard | Self::Gamepad)
            }
        }
    };
}

devices! {
    #[default] Mouse: "mouse",
    Touch: "touch",
    Keyboard: "keyboard",
    Gamepad: "gamepad",
    Ray3D: "ray3d",
}

macro_rules! input_events {
    (pointer { $($event:ident => $phase:ident($arg:ident: $ty:ty) = $bubble:literal,)* }
     other { $($other:tt)* }) => {
        /// Surface-local input. Hosts map platform events before dispatch.
        #[derive(Debug, Clone, PartialEq)]
        pub enum InputEvent {
            $($event { id: PointerId, x: f32, y: f32, $arg: $ty },)*
            $($other)*
        }

        #[derive(Debug, Clone, Copy)]
        pub enum PointerPhase { $($phase($ty),)* }
        impl PointerPhase {
            fn event(self) -> &'static str { match self { $(Self::$phase(_) => $bubble,)* } }
            pub fn at(self, id: PointerId, [x, y]: [f32; 2]) -> InputEvent {
                match self { $(Self::$phase($arg) => InputEvent::$event { id, x, y, $arg },)* }
            }
        }
        impl InputEvent {
            fn pointer(&self) -> Option<PointerInput> {
                match *self {
                    $(Self::$event { id, x, y, $arg } => Some(PointerInput { id, point: [x, y], phase: PointerPhase::$phase($arg) }),)*
                    _ => None,
                }
            }
        }
    };
}

input_events! {
    pointer {
        PointerMove => Move(delta: [f32; 2]) = "pointer-move",
        PointerDown => Down(button: PointerButton) = "pointer-down",
        PointerUp => Up(button: PointerButton) = "pointer-up",
        Wheel => Wheel(delta: [f32; 2]) = "wheel",
    }
    other {
        PointerLeave { id: PointerId },
        PointerCancel { id: PointerId },
        WindowFocus(bool),
        KeyDown { stroke: KeyStroke, repeat: bool },
        KeyUp { stroke: KeyStroke },
        /// The optional selection is relative to `text`, in UTF-16 code units.
        ImePreedit { text: SmolStr, selection_utf16: Option<Range<usize>> },
        TextCommit(SmolStr),
        Navigate { direction: NavDirection, device: ActiveInputDevice },
        Confirm { device: ActiveInputDevice },
        Cancel { device: ActiveInputDevice },
    }
}

impl Keymap {
    pub fn bind(&mut self, binding: KeyBinding) -> bool {
        if !(1..=2).contains(&binding.chord.len()) {
            return false;
        }
        self.bindings.push(binding);
        self.pending = None;
        true
    }
    accessors! { pub fn clear(&mut self) -> () = { self.bindings.clear(); self.pending = None; }; }
    fn resolve(
        &mut self,
        stroke: &KeyStroke,
        repeat: bool,
        editing: bool,
        depth: impl Fn(&ContextTag) -> Option<usize>,
        globals: bool,
    ) -> Option<Option<ActionId>> {
        let pending = if repeat { None } else { self.pending.take() };
        let typing = editing && !stroke.modifiers.shortcut();
        let candidates = self.bindings.iter().filter_map(|binding| {
            if repeat && !binding.repeat || typing && !binding.allow_in_text_input {
                return None;
            }
            let (followed, complete) = match binding.chord.as_slice() {
                [first, next] if Some(first) == pending.as_ref() && next == stroke => (true, true),
                [first] if first == stroke => (false, true),
                [first, _] if first == stroke && !repeat => (false, false),
                _ => return None,
            };
            let depth = binding
                .context
                .as_ref()
                .map_or_else(|| globals.then_some(0), &depth)?;
            Some((
                (followed, binding.layer, depth),
                complete.then_some(binding.action),
            ))
        });
        let (_, action) = candidates.max_by_key(|(score, _)| *score)?;
        if action.is_none() {
            self.pending = Some(stroke.clone());
        }
        Some(action)
    }
}

/// Projects a ray onto the centered UI plane using the quad's right/down basis.
pub fn ray_plane_to_ui_point(ray: Ray3, quad: WorldUiQuad) -> Option<WorldUiHit> {
    let WorldUiQuad {
        origin,
        right,
        down,
        width_px,
        height_px,
        pixels_per_unit,
    } = quad;
    if ![width_px, height_px, pixels_per_unit]
        .into_iter()
        .all(|x| x.is_finite() && x > 0.0)
    {
        return None;
    }
    let normal = cross(right, down);
    let normal_sq = dot(normal, normal);
    let denom = dot(ray.dir, normal);
    let epsilon = 1e-6 * normal_sq.sqrt() * dot(ray.dir, ray.dir).sqrt();
    if !denom.is_finite() || denom.abs() <= epsilon {
        return None;
    }
    let offset = std::array::from_fn(|i| ray.origin[i] - origin[i]);
    let distance = -dot(offset, normal) / denom;
    if !distance.is_finite() || distance < 0.0 {
        return None;
    }
    let local = std::array::from_fn(|i| offset[i] + ray.dir[i] * distance);
    let project = |axis, extent| dot(axis, normal) * (pixels_per_unit / normal_sq) + extent * 0.5;
    let x = project(cross(local, down), width_px);
    let y = project(cross(right, local), height_px);
    ((0.0..=width_px).contains(&x) && (0.0..=height_px).contains(&y)).then_some(WorldUiHit {
        x,
        y,
        distance,
        front_facing: denom > 0.0,
    })
}

accessors! {
    fn dot(a: [f32; 3], b: [f32; 3]) -> f32 = a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] = std::array::from_fn(|i| {
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        a[j] * b[k] - a[k] * b[j]
    });
}

type InputPath = SmallVec<[NodeId; 16]>;
type DropHit = (NodeId, DropZone);
pub type DropAllowed<'a> =
    dyn Fn(&UiTree, Option<NodeId>, NodeId, &DragPayload, DropZone) -> bool + 'a;

records! {
    #[derive()]
    /// An in-flight drag that can be moved to another tree by the host.
    pub struct DragSession { origin: TreeId, source: NodeId, pointer: PointerId, payload: DragPayload, lifetime: Weak<()> }
    #[derive(Default)]
    struct NodeInput {
        context: Option<ContextTag>, cues: SmallVec<[(CueTrigger, CueSpec); 2]>, cursor: Option<CursorIcon>,
        actions: SmallVec<[(SmolStr, ActionId); 2]>, bindings: SmallVec<[(SmolStr, WriteBinding); 1]>,
        owns_activation: bool, action_string_limit: Option<usize>,
    }
    #[derive(Clone, Copy)]
    struct Capture { spec: PointerCapture, press: Option<[f32; 2]> }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ButtonState { Held, Suppressed, AwaitRelease, }
    #[derive(Clone, Copy)]
    struct PointerInput { id: PointerId, point: [f32; 2], phase: PointerPhase }
    #[derive(Default)]
    pub(crate) struct InputState {
        captures: SmallVec<[Capture; 4]>, hovers: SmallVec<[(PointerId, NodeId); 4]>,
        buttons: SmallVec<[((PointerId, PointerButton), ButtonState); 4]>, ancestor_path: InputPath,
        nodes: SparseSecondaryMap<NodeId, NodeInput>,
        drag_sources: FxHashMap<NodeId, DragPayload>, drag_lifetimes: FxHashMap<NodeId, Arc<()>>,
        drop_targets: FxHashMap<NodeId, DropTarget>,
        drag: Option<DragSession>,
        drag_preview: Option<NodeId>, drag_over: Option<DropHit>,
        cues: Vec<UiCue>, actions: Vec<UiAction>, keymap: Keymap,
        device: ActiveInputDevice, pub(crate) activity: u64, pub(crate) root: Option<NodeId>, seat: u32, mouse_drift: [f32; 2],
        activation: Option<NodeId>, navigation: Option<NavDirection>, pointer_lock: Option<bool>,
    }
}

impl DragSession {
    accessors! {
        pub fn pointer(&self) -> PointerId = self.pointer;
        pub fn payload(&self) -> &DragPayload = &self.payload;
    }
}

impl InputResponse {
    accessors! {
        fn routed(target: Option<NodeId>, blocked: bool) -> Self =
            Self { target, consumed: blocked || target.is_some(), ..Self::default() };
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
    fn input_node(&mut self, id: NodeId, create: bool) -> Option<&mut NodeInput> {
        if create {
            self.kind(id)?;
            Some(self.input.nodes.entry(id)?.or_default())
        } else {
            self.input.nodes.get_mut(id)
        }
    }
    accessors! {
        /// Tags subsequent cues with the caller's active controller or player.
        pub fn set_input_seat(&mut self, seat: u32) -> () = self.input.seat = seat;
        pub fn set_cue(&mut self, id: NodeId, trigger: CueTrigger, cue: Option<CueSpec>) -> () = {
            if let Some(node) = self.input_node(id, cue.is_some()) {
                node.cues.retain(|(kind, _)| *kind != trigger);
                node.cues.extend(cue.map(|cue| (trigger, cue)));
            }
        };
        /// Queues the node's configured cue for an interaction handled by a controller.
        pub fn emit_cue(&mut self, source: NodeId, trigger: CueTrigger, source_kind: ChangeSource, screen_pos: [f32; 2]) -> bool = {
            let cue = self.input.nodes.get(source).and_then(|node| node.cues.iter().find(|(kind, _)| *kind == trigger));
            let Some((_, cue)) = cue else { return false };
            self.input.cues.push(UiCue { source, trigger, cue: cue.cue.clone(), haptic: cue.haptic, source_kind, seat: self.input.seat, screen_pos });
            true
        };
        pub fn drain_cues(&mut self) -> Vec<UiCue> = std::mem::take(&mut self.input.cues);
        pub fn emit_action(&mut self, action: UiAction) -> () = {
            // Check on admission so a queued write stays bounded after its source is removed.
            if let UiAction::SetPath { source, value: UiValue::Str(text), .. } = &action
                && self.input.nodes.get(*source).and_then(|node| node.action_string_limit)
                    .is_some_and(|max| text.len() > max) {
                return;
            }
            self.input.actions.push(action);
        };
        pub fn drain_actions(&mut self) -> std::vec::Drain<'_, UiAction> = self.input.actions.drain(..);
        pub fn pending_actions(&self) -> &[UiAction] = &self.input.actions;
        /// The enabled node activated by the most recent input dispatch.
        pub fn input_activation(&self) -> Option<NodeId> = self.input.activation;
        /// The navigation direction remaining after keymap and IME interception.
        pub fn input_navigation(&self) -> Option<NavDirection> = self.input.navigation;
        pub fn take_pointer_lock_request(&mut self) -> Option<bool> = self.input.pointer_lock.take();
        pub fn set_write_bindings(&mut self, id: NodeId, bindings: &[(SmolStr, WriteBinding)]) -> () =
            self.set_node_list(id, bindings, |node| &mut node.bindings);
        /// Sets the byte limit for strings in SetPath actions emitted by this node.
        pub fn set_action_string_limit(&mut self, id: NodeId, limit: Option<usize>) -> () = {
            if let Some(node) = self.input_node(id, limit.is_some()) { node.action_string_limit = limit; }
        };
        pub fn set_click_action(&mut self, id: NodeId, action: ActionId) -> () = {
            if let Some(node) = self.input_node(id, true) {
                node.actions.retain(|(name, _)| name != "click");
                node.actions.push(("click".into(), action));
                self.mark_semantics(id);
            }
        };
        fn cancel_bound_edits(&mut self, source: NodeId, source_kind: ChangeSource) -> () = {
            if let Some(node) = self.input.nodes.get(source) {
                self.input.actions.extend(node.bindings.iter().map(|(_, binding)| {
                    binding.action(source, UiValue::Null, EditPhase::Cancel, source_kind)
                }));
            }
        };
    }
    pub fn set_event_actions(&mut self, id: NodeId, actions: &[(SmolStr, ActionId)]) {
        let clicked = self.event_action(id, "click");
        self.set_node_list(id, actions, |node| &mut node.actions);
        if self.event_action(id, "click") != clicked {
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
    }
    accessors! {
        pub(crate) fn event_action(&self, id: NodeId, event: &str) -> Option<ActionId> =
            Some(self.input.nodes.get(id)?.actions.iter().find(|(name, _)| name == event)?.1);
        pub(crate) fn write_binding(&self, id: NodeId, property: &str) -> Option<WriteBinding> =
            Some(self.input.nodes.get(id)?.bindings.iter().find(|(name, _)| name == property)?.1);
        pub fn trigger(&mut self, source: NodeId, event: &str, source_kind: ChangeSource) -> bool =
            self.event_action(source, event).is_some_and(|action| {
                self.trigger_id(source, action, source_kind);
                true
            });
        fn trigger_id(&mut self, source: NodeId, action: ActionId, source_kind: ChangeSource) -> () =
            self.emit_action(UiAction::Trigger { source, action, source_kind });
    }
    /// Emits a two-way update when the authoring policy accepts the edit.
    pub fn edit_bound_value(&mut self, source: NodeId, property: &str, edit: ValueEdit) -> bool {
        let Some(binding) = self.write_binding(source, property) else {
            return false;
        };
        if edit.phase != EditPhase::Cancel && binding.commit != edit.trigger {
            return false;
        }
        self.emit_action(binding.action(source, edit.value, edit.phase, edit.source_kind));
        true
    }
    accessors! {
        pub fn active_input_device(&self) -> ActiveInputDevice = self.input.device;
        pub fn input_activity(&self) -> u64 = self.input.activity;
        pub fn keymap_mut(&mut self) -> &mut Keymap = &mut self.input.keymap;
        pub fn wants_keyboard(&self, root: NodeId) -> bool = self.layers().input_scope()
            .or(self.focused().filter(|&id| self.is_text_editing(id)))
            .is_some_and(|id| self.can_interact_in(root, id, Interaction::Restore));
        pub fn set_key_context(&mut self, id: NodeId, context: Option<ContextTag>) -> () = {
            if let Some(node) = self.input_node(id, context.is_some()) { node.context = context; }
            self.reset_key_chord();
        };
        pub(crate) fn reset_key_chord(&mut self) -> () = self.input.keymap.pending = None;
        pub(crate) fn clear_pointer_hovers(&mut self) -> () = self.clear_hovers(None);
        /// Gives a control first claim on activation and pointer gestures over its ancestors.
        pub fn set_control_activation(&mut self, id: NodeId, enabled: bool) -> () = {
            if let Some(node) = self.input_node(id, enabled) { node.owns_activation = enabled; }
        };
        fn owns_activation(&self, id: NodeId) -> bool = self.is_text_input(id)
            || self.input.nodes.get(id).is_some_and(|node| node.owns_activation);
        pub(crate) fn remove_input_node(&mut self, id: NodeId) -> () = {
            if self.input.root == Some(id) { self.input.root = None; }
            self.input.nodes.remove(id);
            self.input.drag_sources.remove(&id);
            self.input.drag_lifetimes.remove(&id);
            self.input.drop_targets.remove(&id);
        };
        pub fn set_cursor(&mut self, id: NodeId, cursor: CursorIcon) -> () = {
            if let Some(node) = self.input_node(id, true) {
                node.cursor = Some(cursor);
            }
        };
        fn capture(&self, id: PointerId) -> Option<Capture> = self.input.captures.iter().find(|c| c.spec.id == id).copied();
        pub fn pointer_capture(&self, id: PointerId) -> Option<PointerCapture> = Some(self.capture(id)?.spec);
        pub fn drag_session(&self) -> Option<&DragSession> = self.input.drag.as_ref();
        pub fn drag_over(&self) -> Option<(NodeId, DropZone)> = self.input.drag_over;
        fn pointer_drag(&self, id: PointerId) -> Option<&DragSession> = self.drag_session().filter(|drag| drag.pointer == id);
        fn local_drag_source(&self, drag: &DragSession) -> Option<NodeId> =
            (self.id() == drag.origin && self.kind(drag.source).is_some()).then_some(drag.source);
        fn move_drag_preview(&mut self, [x, y]: [f32; 2]) -> () = {
            if let Some(preview) = self.input.drag_preview {
                self.write_transform(preview, Transform2d { translate: [x + 8.0, y + 8.0], ..Default::default() });
            }
        };
    }
    /// Detaches the drag for transfer. Hover can resume before the originating window sees release.
    pub fn take_drag_session(&mut self) -> Option<DragSession> {
        let drag = self.end_drag(false)?;
        let key = (drag.pointer, PointerButton::Primary);
        take_by(&mut self.input.buttons, |entry| entry.0 == key);
        if !matches!(drag.pointer, PointerId::Touch(_)) {
            self.input.buttons.push((key, ButtonState::AwaitRelease));
        }
        Some(drag)
    }
    pub fn set_drag_source(&mut self, id: NodeId, payload: Option<DragPayload>) {
        if let Some(payload) = payload.filter(|_| self.kind(id).is_some()) {
            self.input.drag_sources.insert(id, payload);
        } else {
            self.input.drag_sources.remove(&id);
            self.input.drag_lifetimes.remove(&id);
        }
    }
    pub fn set_drop_target(&mut self, id: NodeId, target: Option<DropTarget>) {
        let target = target.filter(|_| self.kind(id).is_some());
        if self.input.drop_targets.get(&id) == target.as_ref() {
            return;
        }
        match target {
            Some(target) => self.input.drop_targets.insert(id, target),
            None => self.input.drop_targets.remove(&id),
        };
        if self.drag_over().is_some_and(|(over, _)| over == id) {
            self.set_drag_over(None);
        }
    }
    /// Attaches a detached drag at the receiver's surface-local position.
    /// Returns the session if its source expired or this tree already owns a drag.
    pub fn resume_drag_session(
        &mut self,
        drag: DragSession,
        point: [f32; 2],
    ) -> Result<(), DragSession> {
        if self.input.drag.is_some() || drag.lifetime.strong_count() == 0 {
            return Err(drag);
        }
        self.set_capture(drag.pointer, None, None);
        self.track_button(drag.pointer, PointerPhase::Down(PointerButton::Primary));
        let label = drag.payload.text.clone();
        let kind = label.map_or(NodeKind::Box, NodeKind::Text);
        let style = NodeStyle {
            background: Color::from_linear(1.0, 1.0, 1.0, 0.85),
            pointer_events: PointerEvents::None,
            direction: LayoutDirection::Ltr,
            width: Length::Px(96.0),
            height: Length::Px(24.0),
            ..Default::default()
        };
        let preview = self.spawn(kind, style);
        self.set_semantics(
            preview,
            Some(SemanticsNode {
                flags: SemanticsFlags::DEBUG_OVERLAY,
                ..Default::default()
            }),
        );
        self.set_bounds(preview, Rect::new(0.0, 0.0, 96.0, 24.0));
        self.open_layer(Layer {
            root: preview,
            kind: LayerKind::Persistent,
            anchor: None,
            light_dismiss: false,
            block_shortcuts: false,
            hide_on_close: false,
        })
        .expect("fresh drag preview");
        self.input.drag_preview = Some(preview);
        self.move_drag_preview(point);
        self.input.drag = Some(drag);
        Ok(())
    }
    fn end_drag(&mut self, suppress_release: bool) -> Option<DragSession> {
        let drag = self.input.drag.take()?;
        self.set_drag_over(None);
        if suppress_release {
            self.suppress(drag.pointer, PointerButton::Primary);
        }
        if let Some(id) = self.input.drag_preview.take() {
            self.remove_subtree(id);
        }
        Some(drag)
    }
    fn set_drag_over(&mut self, over: Option<DropHit>) {
        let old = std::mem::replace(&mut self.input.drag_over, over);
        if old.map(|over| over.0) != over.map(|over| over.0) {
            for (hit, enabled) in [(old, false), (over, true)] {
                if let Some((id, _)) = hit {
                    self.set_pseudo_state(id, PseudoState::DRAG_OVER, enabled);
                }
            }
        }
    }
    /// Claims the pointer for a gesture without inheriting an implicit click or drag.
    pub fn capture_pointer(&mut self, spec: PointerCapture) -> bool {
        if self.pointer_drag(spec.id).is_some()
            || self.capture(spec.id).is_some_and(|capture| {
                capture.press.is_none() && capture.spec.target != spec.target
            })
            || !self.can_interact_in(
                self.interaction_root(spec.target),
                spec.target,
                Interaction::Pointer,
            )
        {
            return false;
        }
        self.input
            .buttons
            .retain_mut(|(key, state)| match (key.0 == spec.id, *state) {
                (true, ButtonState::AwaitRelease) => false,
                (true, _) => {
                    *state = ButtonState::Held;
                    true
                }
                _ => true,
            });
        self.set_capture(spec.id, Some(spec), None);
        true
    }
    fn set_capture(
        &mut self,
        id: PointerId,
        spec: Option<PointerCapture>,
        press: Option<[f32; 2]>,
    ) -> Option<Capture> {
        let captures = &mut self.input.captures;
        let old = take_by(captures, |c| c.spec.id == id);
        captures.extend(spec.map(|spec| Capture { spec, press }));
        if spec.is_some_and(|c| c.pointer_lock) {
            self.input.pointer_lock = Some(true);
        } else if old.is_some_and(|c| c.spec.pointer_lock)
            && !captures.iter().any(|c| c.spec.pointer_lock)
        {
            self.input.pointer_lock = Some(false);
        }
        if let Some(Capture {
            spec,
            press: Some(_),
        }) = old
            && !captures
                .iter()
                .any(|c| c.press.is_some() && c.spec.target == spec.target)
        {
            self.set_pseudo_state(spec.target, PseudoState::ACTIVE, false);
        }
        old
    }
    fn suppress(&mut self, id: PointerId, button: PointerButton) {
        let key = (id, button);
        let old = take_by(&mut self.input.buttons, |p| p.0 == key);
        self.input.buttons.push((
            key,
            match old {
                Some((_, ButtonState::Held | ButtonState::Suppressed)) => ButtonState::Suppressed,
                _ => ButtonState::AwaitRelease,
            },
        ));
    }
    fn cancel_pointer(&mut self, id: PointerId, escape: bool) -> InputResponse {
        self.update_hover(id, None, [0.0; 2]);
        let drag = self.pointer_drag(id).is_some() && self.end_drag(true).is_some();
        let target = self.set_capture(id, None, None).map(|c| {
            self.suppress(id, c.spec.button);
            if !escape || c.spec.cancel_on_escape {
                self.cancel_bound_edits(c.spec.target, id.source());
            }
            c.spec.target
        });
        InputResponse::routed(target, drag)
    }
    fn cancel_captures(&mut self, matches: impl Fn(&Self, NodeId) -> bool, escape: bool) -> bool {
        let mut released = false;
        while let Some(c) = self
            .input
            .captures
            .iter()
            .find(|c| matches(self, c.spec.target))
            .copied()
        {
            self.cancel_pointer(c.spec.id, escape);
            if c.press.is_none() && matches!(c.spec.id, PointerId::Touch(_)) {
                self.release_buttons(Some(c.spec.id));
            }
            released = true;
        }
        released
    }
    fn clear_pointers(&mut self, escape: bool) -> bool {
        let released = self.cancel_captures(|_, _| true, escape);
        if !escape {
            self.clear_pointer_hovers();
            self.release_buttons(None);
        }
        released
    }
    fn release_buttons(&mut self, pointer: Option<PointerId>) {
        self.input
            .buttons
            .retain_mut(|&mut ((id, _), ref mut state)| {
                if pointer.is_some_and(|pointer| pointer != id) {
                    return true;
                }
                let suppressed = *state != ButtonState::Held;
                *state = ButtonState::AwaitRelease;
                suppressed && !matches!(id, PointerId::Touch(_))
            });
    }
    pub(crate) fn remove_subtree_input(&mut self, root: NodeId) {
        if self.input.drag_preview == Some(root) {
            self.input.drag_preview = None;
        }
        self.cancel_target_input(root, true);
    }
    accessors! {
        /// Closes attached layers and retires input for a suspended subtree.
        pub fn suspend_input(&mut self, root: NodeId) -> () = {
            self.close_layers_in(root);
            self.recover_focus(root);
            self.remove_subtree_input(root);
        };
        pub(crate) fn cancel_occluded_input(&mut self) -> () = {
            let blocked = |tree: &Self, id| !tree.can_interact_in(tree.interaction_root(id), id, Interaction::Pointer);
            if self.drag_session().and_then(|drag| self.local_drag_source(drag)).is_some_and(|id| blocked(self, id)) { self.end_drag(true); }
            if self.drag_over().is_some_and(|(id, _)| blocked(self, id)) { self.set_drag_over(None); }
            self.cancel_captures(blocked, false);
        };
    }
    pub(crate) fn cancel_target_input(&mut self, root: NodeId, subtree: bool) {
        let matches = |tree: &Self, id| id == root || subtree && tree.is_within(id, root);
        if subtree {
            let mut lifetimes = std::mem::take(&mut self.input.drag_lifetimes);
            lifetimes.retain(|&id, lifetime| !matches(self, id) && Arc::weak_count(lifetime) > 0);
            self.input.drag_lifetimes = lifetimes;
        } else {
            self.input.drag_lifetimes.remove(&root);
        }
        let source = self
            .drag_session()
            .and_then(|drag| self.local_drag_source(drag));
        let over = self.drag_over().is_some_and(|(id, _)| matches(self, id));
        if source.is_some_and(|id| matches(self, id)) {
            self.end_drag(true);
        } else if over {
            self.set_drag_over(None);
        }
        self.cancel_captures(matches, false);
        self.clear_hovers(Some(root));
    }
    pub(crate) fn clear_hovers(&mut self, root: Option<NodeId>) {
        while let Some(&(id, _)) = self
            .input
            .hovers
            .iter()
            .find(|&&(_, hit)| root.is_none_or(|root| self.is_within(hit, root)))
        {
            self.update_hover(id, None, [0.0; 2]);
        }
    }
    fn update_hover(&mut self, id: PointerId, target: Option<NodeId>, point: [f32; 2]) {
        let hovers = &mut self.input.hovers;
        let old = take_by(hovers, |p| p.0 == id).map(|p| p.1);
        hovers.extend(target.map(|target| (id, target)));
        if old == target {
            return;
        }
        for (mut node, enter) in [(old, false), (target, true)] {
            while let Some(ancestor) = node {
                let keep = if enter {
                    self.pseudo_state(ancestor).contains(PseudoState::HOVERED)
                } else {
                    self.input
                        .hovers
                        .iter()
                        .any(|&(_, hit)| self.is_within(hit, ancestor))
                };
                if keep {
                    break;
                }
                self.set_pseudo_state(ancestor, PseudoState::HOVERED, enter);
                if enter {
                    self.emit_cue(ancestor, CueTrigger::Hover, id.source(), point);
                }
                node = self.route_parent(ancestor);
            }
        }
    }
    fn switch_device(&mut self, device: ActiveInputDevice) {
        self.input.activity = crate::tree::next_identity();
        self.input.mouse_drift = [0.0; 2];
        if !update(&mut self.input.device, device) {
            return;
        }
        if device.focus_visible() {
            self.clear_pointer_hovers();
        }
        if let Some(focused) = self.focused() {
            self.set_pseudo_state(focused, PseudoState::FOCUS_VISIBLE, device.focus_visible());
        }
    }

    accessors! {
        /// Hit-tests the tree and its layers in reverse paint order.
        pub fn hit_test(&self, root: NodeId, x: f32, y: f32) -> Option<NodeId> = self.layer_hit::<false>(root, [x, y]).0;
        /// Picks the frontmost visible node, including visual-only nodes.
        pub fn inspect_hit_test(&self, root: NodeId, point: [f32; 2]) -> Option<NodeId> = self.layer_hit::<true>(root, point).0;
    }
    fn layer_hit<const INSPECT: bool>(
        &self,
        root: NodeId,
        point: [f32; 2],
    ) -> (Option<NodeId>, bool) {
        let hit = |id| self.hit_branch::<INSPECT>(id, point, self.node_inverse(id)?);
        for layer in self.layers().paint_order().rev() {
            if INSPECT
                && self
                    .semantic_flags(layer.root)
                    .intersects(SemanticsFlags::DEBUG_OVERLAY | SemanticsFlags::HIDDEN)
            {
                continue;
            }
            let target = hit(layer.root);
            let blocked = !INSPECT && layer.kind != LayerKind::Persistent;
            if target.is_some() || blocked {
                return (target, target.is_none());
            }
        }
        (hit(root), false)
    }
    fn hit_branch<const INSPECT: bool>(
        &self,
        root: NodeId,
        point: [f32; 2],
        inverse: Affine2,
    ) -> Option<NodeId> {
        let style = self.styles.get(root)?;
        if style.display == Display::None
            || if INSPECT {
                self.authored_semantics(root).is_some_and(|node| {
                    node.flags
                        .intersects(SemanticsFlags::DEBUG_OVERLAY | SemanticsFlags::HIDDEN)
                })
            } else {
                style.pointer_events == PointerEvents::None
            }
        {
            return None;
        }
        let bounds = self.bounds[root];
        let drawable = bounds.width > 0.0 && bounds.height > 0.0;
        let [x, y] = inverse.point(point);
        let inside = drawable && bounds.contains(x, y);
        if style.clips_children() && !inside {
            return None;
        }
        let scroll = self.scroll_offset(root);
        let child_inverse = Affine2::translation(scroll).compose(inverse);
        let mut best = None;
        for child in self.inline_children(root).rev() {
            let z = self.styles[child].z_index;
            if best.is_none_or(|(top, _)| z > top)
                && let Some(inv) = self.world_inverse(child, child_inverse)
                && let Some(hit) = self.hit_branch::<INSPECT>(child, point, inv)
            {
                best = Some((z, hit));
            }
        }
        best.map(|(_, hit)| hit).or_else(|| {
            (inside && (INSPECT || style.pointer_events == PointerEvents::Auto)).then_some(root)
        })
    }
    accessors! {
        fn routed_ancestors(&self, root: NodeId, target: NodeId) -> impl Iterator<Item = NodeId> + '_ =
            successors(Some(target), move |&id| if id == root { None } else { self.route_parent(id) });
        fn route(&self, root: NodeId, target: NodeId, path: &mut InputPath) -> () =
            path.extend(self.routed_ancestors(root, target));
        fn bubble(&mut self, path: &[NodeId], event: &str, source: ChangeSource) -> bool =
            path.iter().any(|&id| self.trigger(id, event, source));
        fn disabled_in(&self, path: &[NodeId]) -> Option<NodeId> =
            path.iter().copied().find(|&id| self.pseudo_state(id).contains(PseudoState::DISABLED));
        fn interactive_viewport(&self, id: NodeId) -> bool =
            matches!(self.kind(id), Some(NodeKind::Viewport { interactive: true, .. }));
        fn blur_text_pointer(&mut self, root: NodeId) -> () = {
            if self.focused().is_some_and(|id| self.is_text_editing(id)
                && self.can_interact_in(root, id, Interaction::Pointer)) {
                self.focus_with_cause(None, FocusCause::Pointer);
            }
        };
    }
    fn activate(&mut self, path: &[NodeId], source: ChangeSource, point: [f32; 2]) -> bool {
        let owner = path
            .iter()
            .copied()
            .find(|&id| self.owns_activation(id) || self.event_action(id, "click").is_some());
        self.input.activation = owner.or(path.first().copied());
        let editing = self.input.activation.is_some_and(|id| {
            self.focused() == Some(id) && self.focus_text(self.interaction_root(id), id)
        });
        let cue = path
            .iter()
            .any(|&id| self.emit_cue(id, CueTrigger::Click, source, point));
        owner.is_some_and(|id| self.trigger(id, "click", source) || self.owns_activation(id))
            || cue
            || editing
    }
    fn dismiss_layer(&mut self, source: ChangeSource) -> bool {
        let Some(layer) = self.layers().top_overlay().filter(|l| l.light_dismiss) else {
            return false;
        };
        self.trigger(layer.root, "dismiss", source);
        self.close_layer(layer.root)
    }
    fn begin_drag(&mut self, root: NodeId, point: [f32; 2], capture: Capture) -> Option<()> {
        let [x, y] = capture.press?;
        let [dx, dy] = [point[0] - x, point[1] - y];
        let distance = dx * dx + dy * dy;
        if !distance.is_finite() || distance <= 16.0 || capture.spec.pointer_lock {
            return None;
        }
        let source = self
            .routed_ancestors(root, capture.spec.target)
            .find(|id| {
                self.input.drag_sources.contains_key(id)
                    || self.owns_activation(*id)
                    || self.interactive_viewport(*id)
            })?;
        let payload = self.input.drag_sources.get(&source)?.clone();
        let lifetime = Arc::downgrade(self.input.drag_lifetimes.entry(source).or_default());
        let pointer = capture.spec.id;
        let drag = DragSession {
            source,
            pointer,
            payload,
            origin: self.id(),
            lifetime,
        };
        self.resume_drag_session(drag, point).ok()
    }
    fn drop_at(
        &self,
        root: NodeId,
        point: [f32; 2],
        source: Option<NodeId>,
        payload: &DragPayload,
        allowed: &DropAllowed<'_>,
    ) -> Option<DropHit> {
        let hit = self.layer_hit::<false>(root, point).0?;
        if !self.can_interact_in(root, hit, Interaction::Pointer) {
            return None;
        }
        self.routed_ancestors(root, hit).find_map(|id| {
            let target = self.input.drop_targets.get(&id)?;
            if !target.accepts.contains(&payload.kind)
                || source.is_some_and(|s| self.is_within(id, s))
            {
                return None;
            }
            let [x, y] = self.node_inverse(id)?.point(point);
            let rect = self.bounds[id];
            let third = (y - rect.y) / rect.height * 3.0;
            let zone = match target.vertical_zones {
                true if third < 1.0 => DropZone::Before,
                true if third >= 2.0 => DropZone::After,
                _ => DropZone::Inside,
            };
            (rect.width > 0.0
                && rect.height > 0.0
                && rect.contains(x, y)
                && allowed(self, source, id, payload, zone))
            .then_some((id, zone))
        })
    }
    fn route_drag(
        &mut self,
        root: NodeId,
        event: PointerInput,
        allowed: &DropAllowed<'_>,
    ) -> Option<InputResponse> {
        use PointerPhase::{Move, Up};
        let PointerInput { id, point, phase } = event;
        let drag = self.pointer_drag(id)?;
        let over = match phase {
            Move(_) | Up(PointerButton::Primary) => {
                let source = self.local_drag_source(drag);
                let hit = self.drop_at(root, point, source, &drag.payload, allowed);
                if matches!(phase, Up(_)) {
                    let payload = self.end_drag(false)?.payload;
                    if let Some((target, zone)) = hit {
                        self.emit_action(UiAction::DragDrop {
                            source,
                            target,
                            payload,
                            zone,
                            source_kind: id.source(),
                        });
                    }
                } else {
                    self.move_drag_preview(point);
                    self.set_drag_over(hit);
                }
                hit
            }
            _ => self.drag_over(),
        };
        Some(InputResponse {
            cursor: CursorIcon::Grabbing,
            ..InputResponse::routed(over.map(|over| over.0), true)
        })
    }
    accessors! {
        pub fn dispatch_input(&mut self, root: NodeId, event: InputEvent) -> InputResponse =
            self.dispatch_input_with_drop(root, event, &|_, _, _, _, _| true);
    }
    /// Rechecks the host's drop policy before highlighting a target and before emitting a drop.
    pub fn dispatch_input_with_drop(
        &mut self,
        root: NodeId,
        event: InputEvent,
        drop_allowed: &DropAllowed<'_>,
    ) -> InputResponse {
        self.track_observation(|stats| stats.input_events += 1);
        self.input.root = self.kind(root).is_some().then_some(root);
        self.input.activation = None;
        self.input.navigation = None;
        self.refresh_affines();
        let mut path = std::mem::take(&mut self.input.ancestor_path);
        path.clear();
        let mut response = if let Some(pointer) = event.pointer() {
            self.pointer(root, pointer, &mut path, drop_allowed)
        } else if let InputEvent::PointerCancel { id } = event {
            let response = self.cancel_pointer(id, false);
            self.release_buttons(Some(id));
            response
        } else if let InputEvent::PointerLeave { id } = event {
            self.update_hover(id, None, [0.0; 2]);
            if self.pointer_drag(id).is_some() {
                self.set_drag_over(None);
            }
            InputResponse::default()
        } else {
            self.dispatch_keys(root, event, &mut path)
        };
        self.input.ancestor_path = path;
        response.pointer_lock = self.take_pointer_lock_request();
        response
    }
    fn pointer(
        &mut self,
        root: NodeId,
        event: PointerInput,
        path: &mut InputPath,
        drop_allowed: &DropAllowed<'_>,
    ) -> InputResponse {
        use PointerPhase::*;
        let PointerInput { id, point, phase } = event;
        if self
            .pointer_drag(id)
            .is_some_and(|drag| drag.lifetime.strong_count() == 0)
        {
            self.end_drag(true);
        }
        if self.track_button(id, phase) {
            return InputResponse::routed(None, true);
        }
        let stored = self.capture(id);
        let capture = stored.map(|c| c.spec);
        let drag = self.pointer_drag(id);
        let held = drag
            .map(|_| PointerButton::Primary)
            .or(capture.map(|c| c.button));
        let anchor = drag
            .and_then(|drag| self.local_drag_source(drag))
            .or(capture.map(|c| c.target));
        let releases = matches!(phase, Up(button) if held.is_none_or(|held| held == button));
        if anchor.is_some_and(|id| !self.can_interact_in(root, id, Interaction::Pointer)) {
            self.cancel_pointer(id, false);
            if let Up(button) = phase
                && releases
            {
                take_by(&mut self.input.buttons, |p| p.0 == (id, button));
            }
            return InputResponse::routed(None, true);
        }
        if matches!(phase, Move(_))
            && self.input.drag.is_none()
            && !self.input.drag_sources.is_empty()
            && let Some(capture) = stored
        {
            self.begin_drag(root, point, capture);
        }
        if let Some(response) = self.route_drag(root, event, drop_allowed) {
            return response;
        }
        let source = id.source();
        let (hit, shield) = if capture.is_none() || releases {
            self.layer_hit::<false>(root, point)
        } else {
            (None, false)
        };
        let target = capture.map(|c| c.target).or(hit);
        let mut response = InputResponse::routed(target, shield);
        let press = releases.then(|| self.set_capture(id, None, None)).flatten();
        if releases || matches!(phase, Move(_)) && self.input.device == id.device() {
            let hover = if releases {
                hit.filter(|_| !matches!(id, PointerId::Touch(_)))
            } else {
                target
            };
            self.update_hover(
                id,
                hover.filter(|&hit| {
                    self.input.device == id.device()
                        && self.can_interact_in(root, hit, Interaction::Pointer)
                }),
                point,
            );
        }
        let Some(target) = target else {
            if shield
                && let Down(button) = phase
                && self.dismiss_layer(source)
            {
                self.suppress(id, button);
            }
            if !shield && matches!(phase, Down(PointerButton::Primary)) {
                self.blur_text_pointer(root);
            }
            return response;
        };
        self.route(root, target, path);
        if let Some(disabled) = self.disabled_in(path) {
            if matches!(phase, Down(PointerButton::Primary)) {
                self.emit_cue(disabled, CueTrigger::Disabled, source, point);
            }
            return response;
        }
        let viewport = self.interactive_viewport(target);
        if !self.can_interact_in(root, target, Interaction::Pointer) {
            return InputResponse::routed(None, shield);
        }
        if viewport && let Some(inverse) = self.node_inverse(target) {
            let [x, y] = inverse.point(point);
            let rect = self.viewport_content_rect(target);
            response.viewport_hit = rect
                .contains(x, y)
                .then_some((target, [x - rect.x, y - rect.y]));
        }
        use CursorIcon::{Crosshair, Default, Grabbing, Pointer, Text};
        let clickable = || {
            path.iter()
                .any(|&id| self.event_action(id, "click").is_some())
        };
        response.cursor = path
            .iter()
            .find_map(|&id| self.input.nodes.get(id)?.cursor)
            .unwrap_or_else(|| match () {
                _ if capture.is_some_and(|c| c.pointer_lock) => Grabbing,
                _ if self.is_text_editing(target) => Text,
                _ if viewport => Crosshair,
                _ if clickable() => Pointer,
                _ => Default,
            });
        if let Down(button) = phase {
            let focus = viewport.then_some(target).or_else(|| {
                path.iter()
                    .copied()
                    .find(|&id| accepts_focus(&self.styles[id]))
            });
            if let Some(focus) = focus {
                self.focus_with_cause(Some(focus), FocusCause::Pointer);
            } else if button == PointerButton::Primary {
                self.blur_text_pointer(root);
            }
            if button == PointerButton::Primary
                && capture.is_none()
                && (!viewport || self.input.drag_sources.contains_key(&target))
            {
                let spec = PointerCapture {
                    id,
                    button,
                    target,
                    pointer_lock: false,
                    cancel_on_escape: false,
                };
                self.set_capture(id, Some(spec), Some(point));
                self.set_pseudo_state(target, PseudoState::ACTIVE, true);
                self.select_text_at(root, target, point, false);
            }
        }
        if matches!(phase, Move(_)) && capture.is_some_and(|c| c.button == PointerButton::Primary) {
            self.select_text_at(root, target, point, true);
        }
        match phase {
            Wheel(delta) => path.iter().any(|&id| {
                (self.styles[id].overflow == Overflow::Scroll && self.scroll_by(id, delta, false))
                    || self.trigger(id, "wheel", source)
            }),
            _ => self.bubble(path, phase.event(), source),
        };
        let click = press
            .is_some_and(|c| c.press.is_some() && !c.spec.cancel_on_escape && !c.spec.pointer_lock);
        if click && hit.is_some_and(|h| self.is_within(h, target)) {
            self.activate(path, source, point);
        }
        response
    }
    fn track_button(&mut self, id: PointerId, phase: PointerPhase) -> bool {
        use PointerPhase::{Down, Move, Up};
        match phase {
            Down(button) | Up(button) => {
                let press = (id, button);
                let buttons = &mut self.input.buttons;
                let old = take_by(buttons, |p| p.0 == press);
                if matches!(phase, Up(_)) {
                    return old.is_some_and(|(_, state)| state != ButtonState::Held);
                }
                buttons.push((press, ButtonState::Held));
                self.switch_device(id.device());
            }
            _ if self.input.buttons.iter().any(|&((pointer, _), state)| {
                pointer == id && state == ButtonState::Suppressed
            }) =>
            {
                return true;
            }
            Move(delta) if id == PointerId::Mouse => {
                for (total, change) in self.input.mouse_drift.iter_mut().zip(delta) {
                    if change.is_finite() {
                        *total += change;
                    }
                }
                let [dx, dy] = self.input.mouse_drift;
                if dx * dx + dy * dy > 16.0 {
                    self.switch_device(id.device());
                }
            }
            Move(delta)
                if id.device() != self.input.device
                    || delta
                        .into_iter()
                        .any(|value| value.is_finite() && value != 0.0) =>
            {
                self.switch_device(id.device());
            }
            _ => {}
        }
        false
    }
    fn dispatch_keys(
        &mut self,
        root: NodeId,
        event: InputEvent,
        path: &mut InputPath,
    ) -> InputResponse {
        use InputEvent::*;
        use KeyCode::{Arrow, Enter, Escape, Modifier, Space, Tab};
        let device = match &event {
            Navigate { device, .. } | Confirm { device } | Cancel { device } => Some(*device),
            KeyDown { stroke, .. } if stroke.key != Modifier => Some(ActiveInputDevice::Keyboard),
            ImePreedit { .. } | TextCommit(_) => Some(ActiveInputDevice::Keyboard),
            _ => None,
        };
        if let Some(device) = device {
            self.switch_device(device);
        }
        let source = self.input.device.source();
        let scope = self.focus_trap();
        let allowed = |id| self.can_interact_in(root, id, Interaction::Focus);
        let target = self.focused().filter(|&id| allowed(id));
        if let Some(id) = target.or(scope).or(Some(root)).filter(|&id| allowed(id)) {
            self.route(root, id, path);
        }
        let shortcuts = !self
            .layers()
            .paint_order()
            .any(|layer| layer.block_shortcuts);
        let editor = target.and_then(|id| self.selection_edit(id));
        let composing = editor.is_some_and(|edit| edit.composing());
        let editing = target.filter(|_| editor.is_some());
        let cancel = matches!(event, Cancel { .. })
            || matches!(&event,
            KeyDown { stroke, repeat: false } if stroke.key == Escape && !stroke.modifiers.shortcut());
        let activate =
            |tree: &mut Self| target.is_some_and(|id| tree.activate(path, source, tree.center(id)));
        let mut accepts_text = false;
        let consumed = match event {
            WindowFocus(false) => {
                self.reset_key_chord();
                self.focused()
                    .is_some_and(|id| self.finish_text(id, Some(CommitPolicy::Blur), source))
                    | self.end_drag(true).is_some()
                    | self.clear_pointers(false)
            }
            WindowFocus(true) => target.is_some_and(|id| self.focus_text(root, id)),
            ImePreedit {
                text,
                selection_utf16,
            } => editing.is_some_and(|id| {
                let changed = self.preedit_text(id, &text, selection_utf16);
                if changed {
                    self.reset_key_chord();
                }
                changed
            }),
            TextCommit(text) => editing.is_some_and(|id| self.commit_text(id, &text, source)),
            _ if cancel => {
                self.end_drag(true).is_some()
                    || self.input.keymap.pending.take().is_some()
                    || editing
                        .filter(|_| composing)
                        .is_some_and(|id| self.preedit_text(id, "", None))
                    || self.clear_pointers(true)
                    || editing.is_some_and(|id| self.finish_text(id, None, source))
                    || (!path.is_empty() && self.dismiss_layer(source))
                    || self.bubble(path, "cancel", source)
            }
            KeyDown { .. } | KeyUp { .. } | Confirm { .. } | Navigate { .. } if composing => true,
            _ if path.is_empty() => false,
            Confirm { .. } => activate(self),
            Navigate { direction, .. } => self.navigate_input(root, direction, editing.is_some()),
            KeyDown { stroke, repeat } if stroke.key != Modifier => {
                let input = &mut self.input;
                let depth = |tag: &ContextTag| {
                    path.iter()
                        .position(|&id| {
                            input.nodes.get(id).and_then(|n| n.context.as_ref()) == Some(tag)
                        })
                        .map(|i| path.len() - i)
                };
                let action =
                    input
                        .keymap
                        .resolve(&stroke, repeat, editing.is_some(), depth, shortcuts);
                if let Some(action) = action {
                    if let Some((action, source)) = action.zip(path.first().copied())
                        && self.kind(source).is_some()
                    {
                        self.trigger_id(source, action, ChangeSource::Keyboard);
                    }
                    true
                } else {
                    let plain = !stroke.modifiers.shortcut();
                    match (&stroke.key, plain, editing) {
                        (Tab, true, _) => self.tab_focus(root, stroke.modifiers.shift),
                        (Arrow(dir), true, None) => self.navigate_input(root, *dir, false),
                        (Enter | Space, true, None) if !repeat => activate(self),
                        _ => {
                            let handled = self.bubble(path, "key-down", source)
                                | editing.is_some_and(|id| self.edit_text_key(id, &stroke));
                            accepts_text =
                                editing.is_some_and(|id| self.is_text_editing(id)) && !handled;
                            handled || editing.is_some() && plain
                        }
                    }
                }
            }
            KeyUp { .. } => self.bubble(path, "key-up", ChangeSource::Keyboard),
            _ => false,
        };
        InputResponse {
            consumed: consumed || scope.is_some(),
            accepts_text,
            target: self
                .focused()
                .filter(|&id| self.can_interact_in(root, id, Interaction::Focus)),
            ..Default::default()
        }
    }
    fn navigate_input(&mut self, root: NodeId, direction: NavDirection, editing: bool) -> bool {
        self.input.navigation = Some(direction);
        editing || self.spatial_focus(root, direction)
    }
}
