//! Host-agnostic input events, change provenance, `UiAction` queue, and 3D raycast projection.

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use slotmap::SecondaryMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{NodeId, PathId, UiValue};

/// Interned action identifier emitted by interactive UI nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct ActionId(pub u32);

/// Interns action names into stable identifiers.
#[derive(Debug, Default, Clone)]
pub struct ActionInterner {
    ids: FxHashMap<SmolStr, ActionId>,
    names: Vec<SmolStr>,
}

impl ActionInterner {
    pub fn intern(&mut self, name: &str) -> ActionId {
        if let Some(&id) = self.ids.get(name) {
            return id;
        }
        let id = ActionId(self.names.len() as u32);
        let name = SmolStr::new(name);
        self.ids.insert(name.clone(), id);
        self.names.push(name);
        id
    }

    pub fn resolve(&self, id: ActionId) -> Option<&str> {
        self.names.get(id.0 as usize).map(SmolStr::as_str)
    }
}

/// Gamepad/keyboard directional navigation inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NavDirection {
    Up,
    Down,
    Left,
    Right,
}

/// Causality source tagging UI actions and mutations (supports Undo/telemetry/modality).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ChangeSource {
    Mouse,
    Touch,
    Pen,
    Ray3D,
    Gamepad,
    Keyboard,
    #[default]
    Programmatic,
    Agent,
}

/// Two-phase edit lifecycle enabling Undo/Redo coalescing across continuous drags (`ADR-0002`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum EditPhase {
    Begin,
    Live,
    #[default]
    Commit,
    Cancel,
}

/// When a two-way property sends its committed value to the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommitPolicy {
    #[default]
    Change,
    Blur,
    Enter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteBinding {
    pub path: PathId,
    pub commit: CommitPolicy,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ValueEdit {
    pub value: UiValue,
    pub phase: EditPhase,
    pub trigger: CommitPolicy,
    pub source_kind: ChangeSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointerId {
    Mouse,
    Touch(u64),
    Pen(u64),
    Ray(u32),
}

impl PointerId {
    fn source(self) -> ChangeSource {
        match self {
            Self::Mouse => ChangeSource::Mouse,
            Self::Touch(_) => ChangeSource::Touch,
            Self::Pen(_) => ChangeSource::Pen,
            Self::Ray(_) => ChangeSource::Ray3D,
        }
    }

    fn device(self) -> ActiveInputDevice {
        match self {
            Self::Mouse => ActiveInputDevice::Mouse,
            Self::Touch(_) | Self::Pen(_) => ActiveInputDevice::Touch,
            Self::Ray(_) => ActiveInputDevice::Ray3D,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointerButton {
    Primary,
    Secondary,
    Middle,
    Other(u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

impl Modifiers {
    fn shortcut(self) -> bool {
        self.ctrl || self.alt || self.meta
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KeyCode {
    Character(SmolStr),
    Arrow(NavDirection),
    Tab,
    Enter,
    Escape,
    Space,
    Backspace,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    Function(u8),
    Modifier,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KeyStroke {
    pub key: KeyCode,
    pub modifiers: Modifiers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActiveInputDevice {
    #[default]
    Mouse,
    Touch,
    Keyboard,
    Gamepad,
    Ray3D,
}

impl ActiveInputDevice {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mouse => "mouse",
            Self::Touch => "touch",
            Self::Keyboard => "keyboard",
            Self::Gamepad => "gamepad",
            Self::Ray3D => "ray3d",
        }
    }

    pub(crate) fn focus_visible(self) -> bool {
        matches!(self, Self::Keyboard | Self::Gamepad)
    }

    pub(crate) fn source(self) -> ChangeSource {
        match self {
            Self::Mouse => ChangeSource::Mouse,
            Self::Touch => ChangeSource::Touch,
            Self::Keyboard => ChangeSource::Keyboard,
            Self::Gamepad => ChangeSource::Gamepad,
            Self::Ray3D => ChangeSource::Ray3D,
        }
    }
}

/// Surface-local input. Hosts project world rays and map platform key codes before dispatch.
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    PointerMove {
        id: PointerId,
        x: f32,
        y: f32,
        delta: [f32; 2],
    },
    PointerDown {
        id: PointerId,
        x: f32,
        y: f32,
        button: PointerButton,
    },
    PointerUp {
        id: PointerId,
        x: f32,
        y: f32,
        button: PointerButton,
    },
    PointerCancel {
        id: PointerId,
    },
    Wheel {
        id: PointerId,
        x: f32,
        y: f32,
        delta: [f32; 2],
    },
    WindowFocus(bool),
    KeyDown {
        stroke: KeyStroke,
        repeat: bool,
    },
    KeyUp {
        stroke: KeyStroke,
    },
    ImePreedit {
        text: SmolStr,
        marked_range: Option<std::ops::Range<usize>>,
    },
    TextCommit(SmolStr),
    Navigate {
        direction: NavDirection,
        device: ActiveInputDevice,
    },
    Confirm {
        device: ActiveInputDevice,
    },
    Cancel {
        device: ActiveInputDevice,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorIcon {
    #[default]
    Default,
    Pointer,
    Text,
    Crosshair,
    Grab,
    Grabbing,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct InputResponse {
    pub consumed: bool,
    pub target: Option<NodeId>,
    pub viewport_hit: Option<(NodeId, [f32; 2])>,
    pub cursor: CursorIcon,
    pub pointer_lock: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointerCapture {
    pub id: PointerId,
    pub target: NodeId,
    pub pointer_lock: bool,
    pub cancel_on_escape: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContextTag(pub SmolStr);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyBinding {
    pub chord: SmallVec<[KeyStroke; 2]>,
    pub context: Option<ContextTag>,
    pub action: ActionId,
    pub layer: i32,
    pub allow_in_text_input: bool,
    pub repeat: bool,
}

#[derive(Debug, Default)]
pub struct Keymap {
    bindings: Vec<KeyBinding>,
    pending: Option<KeyStroke>,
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

    pub fn clear(&mut self) {
        self.bindings.clear();
        self.pending = None;
    }

    fn resolve(
        &mut self,
        stroke: KeyStroke,
        repeat: bool,
        editing: bool,
        path: &[NodeId],
        contexts: &SecondaryMap<NodeId, ContextTag>,
        block_globals: bool,
    ) -> Option<Option<ActionId>> {
        let pending = if repeat {
            self.pending.clone()
        } else {
            self.pending.take()
        };
        for previous in [pending.as_ref(), None]
            .into_iter()
            .take(1 + usize::from(pending.is_some()))
        {
            let candidate = self
                .bindings
                .iter()
                .enumerate()
                .filter_map(|(index, binding)| {
                    if (repeat && !binding.repeat)
                        || (editing && !stroke.modifiers.shortcut() && !binding.allow_in_text_input)
                    {
                        return None;
                    }
                    let depth = match &binding.context {
                        Some(context) => {
                            path.iter()
                                .rev()
                                .rposition(|&id| contexts.get(id) == Some(context))?
                                + 1
                        }
                        None if !block_globals => 0,
                        None => return None,
                    };
                    let action = match (previous, binding.chord.as_slice()) {
                        (Some(first), [a, b]) if a == first && b == &stroke => Some(binding.action),
                        (None, [a]) if a == &stroke => Some(binding.action),
                        (None, [a, _]) if a == &stroke && !repeat => None,
                        _ => return None,
                    };
                    Some(((binding.layer, depth, index), action))
                })
                .max_by_key(|(score, _)| *score);
            if let Some((_, action)) = candidate {
                self.pending = action.is_none().then_some(stroke);
                return Some(action);
            }
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CueTrigger {
    Hover,
    Focus,
    Click,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CueId(pub SmolStr);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HapticKind {
    #[default]
    None,
    Light,
    Medium,
    Heavy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CueSpec {
    pub cue: CueId,
    pub haptic: HapticKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UiCue {
    pub source: NodeId,
    pub trigger: CueTrigger,
    pub cue: CueId,
    pub haptic: HapticKind,
    pub source_kind: ChangeSource,
    pub screen_pos: [f32; 2],
}

/// Action emitted by UI interaction for the host engine to consume at a deterministic frame point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum UiAction {
    Trigger {
        source: NodeId,
        action: ActionId,
        source_kind: ChangeSource,
    },
    SetPath {
        source: NodeId,
        path: PathId,
        value: UiValue,
        phase: EditPhase,
        source_kind: ChangeSource,
    },
}

/// 3D picking ray in world space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ray3 {
    pub origin: [f32; 3],
    pub dir: [f32; 3],
}

/// Finite 3D world-space UI quad used for diegetic raycast hit-testing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldUiQuad {
    pub origin: [f32; 3],
    pub right: [f32; 3],
    pub down: [f32; 3],
    pub width_px: f32,
    pub height_px: f32,
    pub pixels_per_unit: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldUiHit {
    pub x: f32,
    pub y: f32,
    /// Ray parameter `t`. With a unit ray direction this is a world-space distance.
    pub distance: f32,
    pub front_facing: bool,
}

/// Projects a ray onto the centered UI plane using the quad's right/down basis.
pub fn ray_plane_to_ui_point(ray: Ray3, quad: WorldUiQuad) -> Option<WorldUiHit> {
    if ![quad.pixels_per_unit, quad.width_px, quad.height_px]
        .into_iter()
        .all(|size| size.is_finite() && size > 0.0)
    {
        return None;
    }

    let normal = cross(quad.right, quad.down);
    let denom = dot(ray.dir, normal);
    if denom.abs() < 1e-6 {
        return None;
    }

    let diff = sub(quad.origin, ray.origin);
    let t = dot(diff, normal) / denom;
    if !t.is_finite() || t < 0.0 {
        return None;
    }

    let hit = [
        ray.origin[0] + ray.dir[0] * t,
        ray.origin[1] + ray.dir[1] * t,
        ray.origin[2] + ray.dir[2] * t,
    ];
    let local = sub(hit, quad.origin);
    let world_w = quad.width_px / quad.pixels_per_unit;
    let world_h = quad.height_px / quad.pixels_per_unit;

    let normal_squared = dot(normal, normal);
    let u = dot(cross(local, quad.down), normal) / (normal_squared * world_w) + 0.5;
    let v = dot(cross(quad.right, local), normal) / (normal_squared * world_h) + 0.5;
    if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
        Some(WorldUiHit {
            x: u * quad.width_px,
            y: v * quad.height_px,
            distance: t,
            front_facing: denom > 0.0,
        })
    } else {
        None
    }
}

#[inline]
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

use std::iter::successors;

use crate::behaviors::can_focus;
use crate::layout::{Display, Overflow};
use crate::tree::Affine2;
use crate::{NodeKind, PointerEvents, PseudoState, UiTree};

#[derive(Debug, Default)]
pub(crate) struct InputState {
    captures: SmallVec<[PointerCapture; 4]>,
    pressed: SmallVec<[(PointerId, NodeId); 4]>,
    pointer_hovers: SmallVec<[(PointerId, NodeId); 4]>,
    suppressed: SmallVec<[PointerId; 4]>,
    ancestor_path: SmallVec<[NodeId; 16]>,
    contexts: SecondaryMap<NodeId, ContextTag>,
    cues: SecondaryMap<NodeId, SmallVec<[(CueTrigger, CueSpec); 2]>>,
    cursor_icons: SecondaryMap<NodeId, CursorIcon>,
    queued_cues: Vec<UiCue>,
    keymap: Keymap,
    device: ActiveInputDevice,
    mouse_drift: [f32; 2],
    preedit: Option<(SmolStr, std::ops::Range<usize>)>,
    pointer_lock: Option<bool>,
}

#[derive(Debug, Clone, Copy)]
enum PointerPhase {
    Move([f32; 2]),
    Down(PointerButton),
    Up(PointerButton),
    Wheel([f32; 2]),
}

impl UiTree {
    pub fn set_cue(&mut self, id: NodeId, trigger: CueTrigger, cue: Option<CueSpec>) {
        if self.kind(id).is_none() {
            return;
        }
        if let Some(cues) = self.input.cues.get_mut(id) {
            cues.retain(|(kind, _)| *kind != trigger);
        }
        if let Some(cue) = cue {
            self.input
                .cues
                .entry(id)
                .expect("live node")
                .or_default()
                .push((trigger, cue));
        }
    }

    fn cue(&self, id: NodeId, trigger: CueTrigger) -> Option<&CueSpec> {
        self.input
            .cues
            .get(id)?
            .iter()
            .find_map(|(kind, cue)| (*kind == trigger).then_some(cue))
    }

    pub(crate) fn emit_cue(
        &mut self,
        id: NodeId,
        trigger: CueTrigger,
        source_kind: ChangeSource,
        screen_pos: [f32; 2],
    ) -> bool {
        let Some(cue) = self.cue(id, trigger).cloned() else {
            return false;
        };
        self.input.queued_cues.push(UiCue {
            source: id,
            trigger,
            cue: cue.cue,
            haptic: cue.haptic,
            source_kind,
            screen_pos,
        });
        true
    }

    pub fn drain_cues(&mut self) -> Vec<UiCue> {
        std::mem::take(&mut self.input.queued_cues)
    }

    pub fn active_input_device(&self) -> ActiveInputDevice {
        self.input.device
    }

    pub fn wants_keyboard(&self) -> bool {
        self.input.preedit.is_some()
            || self.editing_focused().is_some()
            || self.layers().blocks_shortcuts()
    }

    pub fn ime_preedit(&self) -> Option<(&str, std::ops::Range<usize>)> {
        let (text, range) = self.input.preedit.as_ref()?;
        Some((text, range.clone()))
    }

    pub(crate) fn clear_preedit(&mut self) {
        self.input.preedit = None;
    }

    fn editing_focused(&self) -> Option<NodeId> {
        self.focused().filter(|&id| self.is_text_editing(id))
    }

    pub fn keymap_mut(&mut self) -> &mut Keymap {
        &mut self.input.keymap
    }

    pub fn set_key_context(&mut self, id: NodeId, context: Option<ContextTag>) {
        if let Some(context) = context.filter(|_| self.kind(id).is_some()) {
            self.input.contexts.insert(id, context);
        } else {
            self.input.contexts.remove(id);
        }
        self.reset_key_chord();
    }

    pub(crate) fn reset_key_chord(&mut self) {
        self.input.keymap.pending = None;
    }

    pub fn set_cursor(&mut self, id: NodeId, cursor: CursorIcon) {
        if self.kind(id).is_some() {
            self.input.cursor_icons.insert(id, cursor);
        }
    }

    pub fn pointer_capture(&self, id: PointerId) -> Option<PointerCapture> {
        self.input
            .captures
            .iter()
            .copied()
            .find(|capture| capture.id == id)
    }

    pub fn capture_pointer(&mut self, capture: PointerCapture) -> bool {
        if !self.node_available(capture.target) {
            return false;
        }
        self.release_pointer(capture.id);
        self.input.captures.push(capture);
        if capture.pointer_lock {
            self.input.pointer_lock = Some(true);
        }
        true
    }

    fn release_pointer(&mut self, id: PointerId) -> Option<PointerCapture> {
        let index = self
            .input
            .captures
            .iter()
            .position(|capture| capture.id == id)?;
        let capture = self.input.captures.swap_remove(index);
        if capture.pointer_lock
            && !self
                .input
                .captures
                .iter()
                .any(|capture| capture.pointer_lock)
        {
            self.input.pointer_lock = Some(false);
        }
        Some(capture)
    }

    fn clear_pressed(&mut self, id: PointerId) -> Option<NodeId> {
        let index = self
            .input
            .pressed
            .iter()
            .position(|(pointer, _)| *pointer == id)?;
        let (_, target) = self.input.pressed.swap_remove(index);
        if !self.input.pressed.iter().any(|&(_, other)| other == target) {
            self.set_pseudo_state(target, PseudoState::ACTIVE, false);
        }
        Some(target)
    }

    fn cancel_pointer(&mut self, id: PointerId, escape: bool) -> Option<NodeId> {
        let capture = self.release_pointer(id);
        let pressed = self.clear_pressed(id);
        self.input.suppressed.retain(|dismissed| *dismissed != id);
        let target = capture.map(|c| c.target).or(pressed);
        if let Some(capture) = capture.filter(|c| !escape || c.cancel_on_escape) {
            self.cancel_bound_edits(capture.target, id.source());
        }
        self.update_hover(id, None, [0.0; 2]);
        target
    }

    fn clear_pointers(&mut self, escape: bool) -> bool {
        let mut released = false;
        while let Some(&capture) = self.input.captures.last() {
            released |= self.cancel_pointer(capture.id, escape).is_some();
            if escape {
                self.input.suppressed.push(capture.id);
            }
        }
        while let Some(&(id, _)) = self.input.pressed.last() {
            released |= self.cancel_pointer(id, escape).is_some();
        }
        self.clear_pointer_hovers();
        if !escape {
            self.input.suppressed.clear();
        }
        released
    }

    pub(crate) fn suppress_subtree_captures(&mut self, root: NodeId) {
        while let Some(capture) = self
            .input
            .captures
            .iter()
            .find(|c| self.is_within(c.target, root))
        {
            let pointer = capture.id;
            self.cancel_pointer(pointer, false);
            self.input.suppressed.push(pointer);
        }
    }

    pub(crate) fn remove_input_node(&mut self, id: NodeId) {
        self.suppress_subtree_captures(id);
        while let Some(&(pointer, _)) = self.input.pressed.iter().find(|&&(_, target)| target == id)
        {
            self.cancel_pointer(pointer, false);
        }
        while let Some(&(pointer, _)) = self
            .input
            .pointer_hovers
            .iter()
            .find(|&&(_, node)| self.is_within(node, id))
        {
            self.update_hover(pointer, None, [0.0; 2]);
        }
        self.input.contexts.remove(id);
        self.input.cues.remove(id);
        self.input.cursor_icons.remove(id);
    }

    pub(crate) fn clear_pointer_hovers(&mut self) {
        while let Some(&(id, _)) = self.input.pointer_hovers.last() {
            self.update_hover(id, None, [0.0; 2]);
        }
    }

    fn update_hover(&mut self, id: PointerId, target: Option<NodeId>, point: [f32; 2]) {
        let old = self
            .input
            .pointer_hovers
            .iter()
            .position(|(pointer, _)| *pointer == id);
        if old.is_some_and(|index| Some(self.input.pointer_hovers[index].1) == target) {
            return;
        }
        let old = old.map(|index| self.input.pointer_hovers.swap_remove(index).1);
        if let Some(target) = target {
            self.input.pointer_hovers.push((id, target));
        }
        let mut node = old;
        while let Some(id) = node {
            if !self
                .input
                .pointer_hovers
                .iter()
                .any(|&(_, hit)| self.is_within(hit, id))
            {
                self.set_pseudo_state(id, PseudoState::HOVERED, false);
            }
            node = self.route_parent(id);
        }
        let mut node = target;
        while let Some(source) = node {
            if !self.pseudo_state(source).contains(PseudoState::HOVERED) {
                self.set_pseudo_state(source, PseudoState::HOVERED, true);
                if self.node_available(source) {
                    self.emit_cue(source, CueTrigger::Hover, id.source(), point);
                }
            }
            node = self.route_parent(source);
        }
    }

    fn switch_device(&mut self, device: ActiveInputDevice) {
        if self.input.device == device {
            return;
        }
        self.input.device = device;
        self.input.mouse_drift = [0.0; 2];
        if device.focus_visible() {
            self.clear_pointer_hovers();
        }
        if let Some(focused) = self.focused() {
            self.set_pseudo_state(focused, PseudoState::FOCUS_VISIBLE, device.focus_visible());
        }
    }

    /// Hit-tests the tree and its layers in reverse paint order.
    pub fn hit_test(&self, root: NodeId, x: f32, y: f32) -> Option<NodeId> {
        self.layer_hit(root, [x, y]).0
    }

    fn layer_hit(&self, root: NodeId, point: [f32; 2]) -> (Option<NodeId>, bool) {
        for layer in self.layers().paint_order().rev() {
            let hit = self.hit_branch(layer.root, point, Affine2::IDENTITY);
            if hit.is_some() {
                return (hit, false);
            }
            if layer.kind != crate::behaviors::LayerKind::Persistent {
                return (None, true);
            }
        }
        (
            self.node_inverse(root)
                .and_then(|inverse| self.hit_branch(root, point, inverse)),
            false,
        )
    }

    fn hit_branch(&self, root: NodeId, point: [f32; 2], parent: Affine2) -> Option<NodeId> {
        let style = self.styles.get(root)?;
        if style.display == Display::None || style.pointer_events == PointerEvents::None {
            return None;
        }
        let inverse = self.world_inverse(root, parent)?;
        let bounds = self.bounds[root];
        let [x, y] = inverse.point(point);
        let drawable = bounds.width > 0.0 && bounds.height > 0.0;
        let inside = drawable && bounds.contains(x, y);
        if style.clips_children()
            && (!drawable
                || !inverse
                    .inverse()?
                    .bounds(bounds)
                    .contains(point[0], point[1]))
        {
            return None;
        }
        let scroll = self.scroll_offset(root);
        let child_inverse = if scroll == [0.0; 2] {
            inverse
        } else {
            Affine2::translation(scroll).compose(inverse)
        };
        let mut top = None;
        for &child in self.children(root).iter().rev() {
            let z = self.styles[child].z_index;
            if top.is_none_or(|(best_z, _)| z > best_z)
                && !self.layers().is_layer_root(child)
                && let Some(hit) = self.hit_branch(child, point, child_inverse)
            {
                top = Some((z, hit));
            }
        }
        top.map(|(_, hit)| hit)
            .or_else(|| (inside && style.pointer_events == PointerEvents::Auto).then_some(root))
    }

    fn route(&self, root: NodeId, id: NodeId, path: &mut SmallVec<[NodeId; 16]>) {
        path.extend(successors(Some(id), |&id| {
            (id != root).then(|| self.route_parent(id)).flatten()
        }));
    }

    fn bubble(&mut self, path: &[NodeId], event: &str, source: ChangeSource) -> bool {
        path.iter()
            .copied()
            .any(|id| self.trigger(id, event, source))
    }

    fn activate(&mut self, path: &[NodeId], source: ChangeSource, point: [f32; 2]) -> bool {
        if let Some(disabled) = path
            .iter()
            .copied()
            .find(|&id| self.pseudo_state(id).contains(PseudoState::DISABLED))
        {
            self.emit_cue(disabled, CueTrigger::Disabled, source, point);
            return true;
        }
        let cue = path
            .iter()
            .copied()
            .any(|id| self.emit_cue(id, CueTrigger::Click, source, point));
        self.bubble(path, "click", source) || cue
    }

    pub fn dispatch_input(&mut self, root: NodeId, event: InputEvent) -> InputResponse {
        self.track_observation(|stats| stats.input_events += 1);
        self.recover_unavailable_focus();
        let mut path = std::mem::take(&mut self.input.ancestor_path);
        path.clear();
        let mut response = match event {
            InputEvent::PointerMove { id, x, y, delta } => {
                self.pointer(root, id, [x, y], PointerPhase::Move(delta), &mut path)
            }
            InputEvent::PointerDown { id, x, y, button } => {
                self.pointer(root, id, [x, y], PointerPhase::Down(button), &mut path)
            }
            InputEvent::PointerUp { id, x, y, button } => {
                self.pointer(root, id, [x, y], PointerPhase::Up(button), &mut path)
            }
            InputEvent::Wheel { id, x, y, delta } => {
                self.pointer(root, id, [x, y], PointerPhase::Wheel(delta), &mut path)
            }
            InputEvent::PointerCancel { id } => {
                let target = self.cancel_pointer(id, false);
                InputResponse {
                    target,
                    consumed: target.is_some(),
                    ..Default::default()
                }
            }
            event => self.dispatch_keys(root, event, &mut path),
        };
        self.input.ancestor_path = path;
        response.pointer_lock = self.input.pointer_lock.take();
        response
    }

    fn pointer(
        &mut self,
        root: NodeId,
        id: PointerId,
        point: [f32; 2],
        phase: PointerPhase,
        path: &mut SmallVec<[NodeId; 16]>,
    ) -> InputResponse {
        let device = id.device();
        let source = id.source();
        match phase {
            PointerPhase::Down(_) => self.switch_device(device),
            PointerPhase::Move(delta) if device != self.input.device => {
                let [dx, dy] = if id == PointerId::Mouse {
                    for (total, change) in self.input.mouse_drift.iter_mut().zip(delta) {
                        if change.is_finite() {
                            *total += change;
                        }
                    }
                    self.input.mouse_drift
                } else {
                    delta
                };
                if id != PointerId::Mouse || dx * dx + dy * dy > 16.0 {
                    self.switch_device(device);
                }
            }
            _ => {}
        }
        if let Some(index) = self
            .input
            .suppressed
            .iter()
            .position(|&pointer| pointer == id)
        {
            if matches!(phase, PointerPhase::Up(_) | PointerPhase::Down(_)) {
                self.input.suppressed.swap_remove(index);
            }
            if !matches!(phase, PointerPhase::Down(_)) {
                return InputResponse {
                    consumed: true,
                    ..Default::default()
                };
            }
        }
        let capture = self.pointer_capture(id);
        let overlay = self.layers().top_overlay();
        let shield = capture.is_some_and(|c| {
            overlay.is_some_and(|layer| {
                !self.is_within(c.target, layer.root)
                    && !self.layers().paint_order().any(|candidate| {
                        candidate.kind == crate::behaviors::LayerKind::Persistent
                            && self.is_within(c.target, candidate.root)
                    })
            })
        });
        let (target, blocked) = match capture {
            Some(c) if !shield => (Some(c.target), false),
            _ => self.layer_hit(root, point),
        };
        let mut response = InputResponse {
            target,
            consumed: capture.is_some() || target.is_some() || blocked,
            ..Default::default()
        };
        if shield {
            self.cancel_pointer(id, false);
            if !matches!(phase, PointerPhase::Up(_)) {
                self.input.suppressed.push(id);
            }
        }
        if blocked
            && matches!(phase, PointerPhase::Down(_))
            && let Some(layer) = overlay.filter(|layer| layer.light_dismiss)
        {
            self.trigger(layer.root, "dismiss", source);
            self.close_layer(layer.root);
            self.input.suppressed.push(id);
        }
        if matches!(phase, PointerPhase::Move(_)) && self.active_input_device() == device {
            self.update_hover(id, target, point);
        }
        let pressed = if matches!(phase, PointerPhase::Up(_)) {
            self.release_pointer(id);
            self.update_hover(id, None, point);
            self.clear_pressed(id)
        } else {
            None
        };
        let Some(target) = target else {
            return response;
        };
        self.route(root, target, path);
        let disabled = path
            .iter()
            .copied()
            .find(|&id| self.pseudo_state(id).contains(PseudoState::DISABLED));
        if let Some(disabled) = disabled {
            if matches!(phase, PointerPhase::Down(PointerButton::Primary)) {
                self.emit_cue(disabled, CueTrigger::Disabled, source, point);
            }
            return response;
        }
        let viewport = path.iter().copied().find(|&id| {
            matches!(
                self.kind(id),
                Some(NodeKind::Viewport {
                    interactive: true,
                    ..
                })
            )
        });
        if let Some(viewport) = viewport
            && let Some(inverse) = self.node_inverse(viewport)
        {
            let [x, y] = inverse.point(point);
            let rect = self.viewport_content_rect(viewport);
            if rect.contains(x, y) {
                response.viewport_hit = Some((viewport, [x - rect.x, y - rect.y]));
            }
        }
        response.cursor = path
            .iter()
            .find_map(|&id| self.input.cursor_icons.get(id).copied())
            .unwrap_or_else(|| {
                if capture.is_some_and(|c| c.pointer_lock) {
                    CursorIcon::Grabbing
                } else if self.is_text_editing(target) {
                    CursorIcon::Text
                } else if viewport.is_some() {
                    CursorIcon::Crosshair
                } else if path
                    .iter()
                    .any(|&id| self.event_action(id, "click").is_some())
                {
                    CursorIcon::Pointer
                } else {
                    CursorIcon::Default
                }
            });
        match phase {
            PointerPhase::Down(button) => {
                if let Some(focus) = path.iter().copied().find(|&id| {
                    self.styles[id].focusable || can_focus(&self.styles[id]) || viewport == Some(id)
                }) {
                    self.focus_with_cause(Some(focus), crate::behaviors::FocusCause::Pointer);
                }
                if button == PointerButton::Primary && (viewport.is_none() || capture.is_some()) {
                    self.clear_pressed(id);
                    self.input.pressed.push((id, target));
                    self.set_pseudo_state(target, PseudoState::ACTIVE, true);
                    if capture.is_none() {
                        self.capture_pointer(PointerCapture {
                            id,
                            target,
                            pointer_lock: false,
                            cancel_on_escape: false,
                        });
                    }
                }
                self.bubble(path, "pointer-down", source);
            }
            PointerPhase::Up(button) => {
                self.bubble(path, "pointer-up", source);
                if button == PointerButton::Primary
                    && pressed == Some(target)
                    && self.within_press_bounds(path, point)
                {
                    self.activate(path, source, point);
                }
            }
            PointerPhase::Move(_) => {
                self.bubble(path, "pointer-move", source);
            }
            PointerPhase::Wheel(delta) => {
                for &id in path.iter() {
                    if self.styles[id].overflow == Overflow::Scroll
                        && self.scroll_by(id, delta, false)
                    {
                        break;
                    }
                    if self.trigger(id, "wheel", source) {
                        break;
                    }
                }
            }
        }
        response
    }

    fn within_press_bounds(&self, path: &[NodeId], point: [f32; 2]) -> bool {
        path.iter().copied().enumerate().all(|(depth, id)| {
            let style = &self.styles[id];
            if style.display == Display::None || style.pointer_events == PointerEvents::None {
                return false;
            }
            if depth == 0 {
                let bounds = self.bounds[id];
                return style.pointer_events == PointerEvents::Auto
                    && bounds.width > 0.0
                    && bounds.height > 0.0
                    && self.node_inverse(id).is_some_and(|inverse| {
                        let [x, y] = inverse.point(point);
                        bounds.contains(x, y)
                    });
            }
            !style.clips_children()
                || self
                    .visual_bounds(id)
                    .is_some_and(|r| r.contains(point[0], point[1]))
        })
    }

    fn dispatch_keys(
        &mut self,
        root: NodeId,
        event: InputEvent,
        path: &mut SmallVec<[NodeId; 16]>,
    ) -> InputResponse {
        let source = match &event {
            InputEvent::Navigate { device, .. }
            | InputEvent::Confirm { device }
            | InputEvent::Cancel { device } => Some(*device),
            InputEvent::KeyDown { stroke, .. } if stroke.key != KeyCode::Modifier => {
                Some(ActiveInputDevice::Keyboard)
            }
            InputEvent::ImePreedit { .. } | InputEvent::TextCommit(_) => {
                Some(ActiveInputDevice::Keyboard)
            }
            _ => None,
        };
        if let Some(device) = source {
            self.switch_device(device);
        }
        let overlay = self.layers().top_overlay();
        let blocked = self.layers().blocks_shortcuts();
        let target = self.focused().filter(|&id| {
            self.node_available(id)
                && (!blocked || overlay.is_some_and(|layer| self.is_within(id, layer.root)))
        });
        let scope = overlay.map_or(root, |layer| layer.root);
        self.route(root, target.unwrap_or(scope), path);
        let editing = self.editing_focused().is_some();
        let source = self.active_input_device().source();
        let preedit = self.input.preedit.is_some();
        let escape = matches!(&event, InputEvent::KeyDown { stroke, repeat: false }
            if stroke.key == KeyCode::Escape && !stroke.modifiers.shortcut());
        let cancel = matches!(event, InputEvent::Cancel { .. })
            || escape
                && (preedit
                    || !self.input.captures.is_empty()
                    || !self.input.pressed.is_empty()
                    || overlay.is_some_and(|layer| layer.light_dismiss));
        let consumed = match event {
            InputEvent::WindowFocus(false) => {
                self.clear_preedit();
                self.reset_key_chord();
                if let Some(id) = self.focused() {
                    self.set_text_editing(id, false);
                }
                self.clear_pointers(false)
            }
            InputEvent::ImePreedit { text, marked_range } if editing => {
                self.input.preedit = marked_range
                    .filter(|range| {
                        range.start <= range.end
                            && text.is_char_boundary(range.start)
                            && text.is_char_boundary(range.end)
                    })
                    .map(|range| (text, range));
                self.reset_key_chord();
                true
            }
            InputEvent::TextCommit(text) if editing => {
                self.clear_preedit();
                if let Some(id) = target {
                    self.edit_bound_value(
                        id,
                        "value",
                        ValueEdit {
                            value: UiValue::Str(std::sync::Arc::from(text.as_str())),
                            phase: EditPhase::Commit,
                            trigger: CommitPolicy::Change,
                            source_kind: ChangeSource::Keyboard,
                        },
                    );
                }
                true
            }
            InputEvent::Navigate { direction, .. } if !preedit => {
                self.spatial_focus(root, direction)
            }
            InputEvent::Confirm { .. } if !preedit => {
                target.is_some_and(|id| self.activate(path, source, self.center(id)))
            }
            _ if cancel => {
                let released = self.clear_pointers(true);
                self.reset_key_chord();
                if preedit {
                    self.clear_preedit();
                    true
                } else if released {
                    true
                } else if let Some(layer) = overlay.filter(|layer| layer.light_dismiss) {
                    self.trigger(layer.root, "dismiss", source);
                    self.close_layer(layer.root)
                } else {
                    self.bubble(path, "cancel", source)
                }
            }
            InputEvent::KeyDown { stroke, repeat }
                if !preedit && stroke.key != KeyCode::Modifier =>
            {
                let shortcuts = self.input.keymap.resolve(
                    stroke.clone(),
                    repeat,
                    editing,
                    path,
                    &self.input.contexts,
                    blocked,
                );
                if let Some(action) = shortcuts {
                    if let Some(action) = action
                        && let Some(&source) =
                            path.first().filter(|&&source| self.kind(source).is_some())
                    {
                        self.emit_action(UiAction::Trigger {
                            source,
                            action,
                            source_kind: ChangeSource::Keyboard,
                        });
                    }
                    true
                } else if !stroke.modifiers.shortcut() {
                    match stroke.key {
                        KeyCode::Escape if !repeat => self.bubble(path, "cancel", source),
                        KeyCode::Tab => self.tab_focus(root, stroke.modifiers.shift),
                        KeyCode::Arrow(direction) if !editing => {
                            self.spatial_focus(root, direction)
                        }
                        KeyCode::Enter | KeyCode::Space if !editing && !repeat => {
                            target.is_some_and(|id| self.activate(path, source, self.center(id)))
                        }
                        _ => editing || self.bubble(path, "key-down", source),
                    }
                } else {
                    self.bubble(path, "key-down", source)
                }
            }
            InputEvent::KeyUp { .. } if !preedit => {
                self.bubble(path, "key-up", ChangeSource::Keyboard)
            }
            InputEvent::KeyDown { .. } | InputEvent::KeyUp { .. } => preedit,
            _ => false,
        };
        InputResponse {
            consumed: consumed || blocked,
            target: self.focused(),
            ..Default::default()
        }
    }
}
