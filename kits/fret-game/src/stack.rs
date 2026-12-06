//! Input intent for a HUD branch and contextual prompts for its actions.

use bitflags::bitflags;
use fret_core::behaviors::ControllerGlyphFamily;
use fret_core::input::ContextTag;
use fret_core::{
    ActionId, InputRoutePolicy as CoreRoutePolicy, NodeId, OccupantId, PointerFilter, ScopeId,
    ScopeKind, SeatId, UiTree,
};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use smol_str::SmolStr;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    GameOnly,
    GameAndUi,
    UiOnly,
}

/// A cursor lock request for the host to apply on the presenting surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorLock {
    Unlocked,
    Confined,
    Locked,
}

bitflags! {
    /// The camera look axes permitted by the current game UI layer.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct CameraLookMask: u8 {
        const YAW = 1 << 0;
        const PITCH = 1 << 1;
    }
}

/// Input intent for the active game UI layer. The host applies cursor and camera requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputRoutePolicy {
    pub mode: InputMode,
    pub cursor_lock: Option<CursorLock>,
    pub camera_look: CameraLookMask,
}

impl InputRoutePolicy {
    pub const GAME_ONLY: Self = Self {
        mode: InputMode::GameOnly,
        cursor_lock: None,
        camera_look: CameraLookMask::all(),
    };
    pub const GAME_AND_UI: Self = Self {
        mode: InputMode::GameAndUi,
        ..Self::GAME_ONLY
    };
    pub const UI_ONLY: Self = Self {
        mode: InputMode::UiOnly,
        cursor_lock: None,
        camera_look: CameraLookMask::empty(),
    };
}

impl From<InputRoutePolicy> for CoreRoutePolicy {
    fn from(policy: InputRoutePolicy) -> Self {
        match policy.mode {
            InputMode::GameOnly => Self::EngineOnly,
            InputMode::GameAndUi => Self::UiThenEngine,
            InputMode::UiOnly => Self::UiOnly,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum StackError {
    #[error("the HUD's active stack scope is unavailable")]
    HudUnavailable,
    #[error("the HUD already owns an active stack scope")]
    HudAlreadyRegistered,
    #[error("the layer must be a live branch in the HUD scope")]
    InvalidLayer,
    #[error("the layer is already on the stack")]
    LayerAlreadyOpen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StackLayer {
    root: OccupantId,
    opening: Option<u64>,
    policy: InputRoutePolicy,
    active_pointer_filter: Option<PointerFilter>,
}

/// A HUD base and a stack of layers whose top supplies the HUD branch's input intent.
///
/// Use retained descendants and Core overlays on the HUD's surface. When the HUD shares
/// a surface, open its overlays with an opener in the HUD's logical scope. Core owns focus,
/// dismissal, and paint order. Refresh after external layer or mount changes.
#[derive(Debug)]
pub struct ActivatableStack {
    hud: OccupantId,
    scope: ScopeId,
    base_policy: InputRoutePolicy,
    layers: SmallVec<[StackLayer; 4]>,
}

impl ActivatableStack {
    pub fn new(
        tree: &mut UiTree,
        hud: NodeId,
        policy: InputRoutePolicy,
    ) -> Result<Self, StackError> {
        let root = tree.occupant_id(hud).ok_or(StackError::HudUnavailable)?;
        if tree
            .scope_tree()
            .scope_for(hud, ScopeKind::ActiveStack)
            .is_some()
        {
            return Err(StackError::HudAlreadyRegistered);
        }
        let scope = tree
            .set_active_stack_scope(hud, Some(policy.into()))
            .ok_or(StackError::HudUnavailable)?;
        Ok(Self {
            hud: root,
            scope,
            base_policy: policy,
            layers: SmallVec::new(),
        })
    }

    pub fn active_node(&self) -> NodeId {
        self.layers
            .last()
            .map_or(self.hud.node, |layer| layer.root.node)
    }

    pub fn input_route_policy(&self) -> InputRoutePolicy {
        self.layers
            .last()
            .map_or(self.base_policy, |layer| layer.policy)
    }

    /// Updates the HUD's route, for example when nearby world targets become selectable.
    pub fn set_base_policy(
        &mut self,
        tree: &mut UiTree,
        policy: InputRoutePolicy,
    ) -> Result<(), StackError> {
        self.refresh(tree)?;
        self.base_policy = policy;
        if self.layers.is_empty() {
            let _ = tree.set_active_stack_scope(self.hud.node, Some(policy.into()));
        }
        Ok(())
    }

    /// Pushes a visible HUD layer. Core overlays should already have their opening registered.
    pub fn push(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        policy: InputRoutePolicy,
    ) -> Result<(), StackError> {
        self.refresh(tree)?;
        let root = tree.occupant_id(root).ok_or(StackError::InvalidLayer)?;
        self.push_layer(tree, root, policy, None)
    }

    pub fn pop(&mut self, tree: &mut UiTree) -> Result<Option<NodeId>, StackError> {
        self.refresh(tree)?;
        let previous = self.layers.pop();
        self.project_top(tree, previous);
        Ok(previous.map(|layer| layer.root.node))
    }

    /// Retires layers that closed, left this scope, or lost their retained occupant.
    pub fn refresh(&mut self, tree: &mut UiTree) -> Result<(), StackError> {
        self.check_scope(tree)?;
        let previous = self.layers.last().copied();
        self.layers.retain(|layer| {
            layer.root.is_live_in(tree)
                && tree.layer_open_generation(layer.root.node) == layer.opening
                && in_hud_scope(tree, self.hud.node, self.scope, layer.root.node)
        });
        self.project_top(tree, previous);
        Ok(())
    }

    /// Releases the HUD scope. Call before discarding the stack while the HUD remains mounted.
    pub fn detach(&mut self, tree: &mut UiTree) -> Result<(), StackError> {
        self.check_scope(tree)?;
        Self::deactivate_pointer(tree, self.layers.last().copied());
        self.layers.clear();
        let _ = tree.set_active_stack_scope(self.hud.node, None);
        Ok(())
    }

    pub(crate) fn check_layer(&self, tree: &UiTree, root: OccupantId) -> Result<(), StackError> {
        self.check_scope(tree)?;
        if root == self.hud
            || !root.is_live_in(tree)
            || !in_hud_scope(tree, self.hud.node, self.scope, root.node)
        {
            return Err(StackError::InvalidLayer);
        }
        Ok(())
    }

    pub(crate) fn has_pointer_layer(&self, root: OccupantId) -> bool {
        self.layers
            .iter()
            .any(|layer| layer.root == root && layer.active_pointer_filter.is_some())
    }

    pub(crate) fn push_layer(
        &mut self,
        tree: &mut UiTree,
        root: OccupantId,
        policy: InputRoutePolicy,
        active_pointer_filter: Option<PointerFilter>,
    ) -> Result<(), StackError> {
        self.check_layer(tree, root)?;
        if self.has_layer(root) {
            return Err(StackError::LayerAlreadyOpen);
        }
        let previous = self.layers.last().copied();
        self.layers.push(StackLayer {
            root,
            opening: tree.layer_open_generation(root.node),
            policy,
            active_pointer_filter,
        });
        self.project_top(tree, previous);
        Ok(())
    }

    pub(crate) fn remove_pointer_layer(&mut self, tree: &mut UiTree, root: OccupantId) -> bool {
        let Some(index) = self
            .layers
            .iter()
            .position(|layer| layer.root == root && layer.active_pointer_filter.is_some())
        else {
            return false;
        };
        let previous = self.layers.last().copied();
        self.layers.remove(index);
        self.project_top(tree, previous);
        true
    }

    pub(crate) fn has_layer(&self, root: OccupantId) -> bool {
        self.layers.iter().any(|layer| layer.root == root)
    }

    fn check_scope(&self, tree: &UiTree) -> Result<(), StackError> {
        if self.hud.is_live_in(tree)
            && tree
                .scope_tree()
                .scope_for(self.hud.node, ScopeKind::ActiveStack)
                == Some(self.scope)
        {
            Ok(())
        } else {
            Err(StackError::HudUnavailable)
        }
    }

    fn project_top(&self, tree: &mut UiTree, previous: Option<StackLayer>) {
        let top = self.layers.last().copied();
        if top == previous {
            return;
        }
        Self::deactivate_pointer(tree, previous);
        if let Some(top) = top
            && let Some(filter) = top.active_pointer_filter
        {
            set_pointer_filter(tree, top.root, filter);
        }
        let _ = tree.set_active_stack_scope(self.hud.node, Some(self.input_route_policy().into()));
    }

    fn deactivate_pointer(tree: &mut UiTree, layer: Option<StackLayer>) {
        if let Some(layer) = layer.filter(|layer| layer.active_pointer_filter.is_some()) {
            set_pointer_filter(tree, layer.root, PointerFilter::IgnoreTree);
        }
    }
}

fn in_hud_scope(tree: &UiTree, hud: NodeId, scope: ScopeId, target: NodeId) -> bool {
    if !tree.is_available(target) {
        return false;
    }
    let surface = tree.interaction_root(hud);
    let mut next = tree.nearest_scope(target);
    for _ in 0..tree.scope_tree().len() {
        let Some(record) = next.and_then(|id| tree.scope_record(id)) else {
            break;
        };
        if !record.active || record.surface_root != Some(surface) {
            break;
        }
        if record.kind == ScopeKind::ActiveStack {
            return record.id == scope;
        }
        if record.kind == ScopeKind::Surface {
            return record.node == hud;
        }
        next = record.logical_parent;
    }
    false
}

pub(crate) fn set_pointer_filter(tree: &mut UiTree, root: OccupantId, filter: PointerFilter) {
    if root.is_live_in(tree)
        && let Ok(mut node) = tree.node_mut(root.node)
    {
        let _ = node.edit_style(|style| style.pointer_filter = filter);
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PromptDevice {
    #[default]
    KeyboardMouse,
    GamepadXbox,
    GamepadPlayStation,
    GamepadSwitch,
    Touch,
}

impl PromptDevice {
    /// Resolves the current prompt family from Core's active device and gamepad metadata.
    pub fn for_seat(tree: &UiTree, seat: SeatId) -> Self {
        match tree.controller_glyph_family_for_seat(seat) {
            ControllerGlyphFamily::Kbm => Self::KeyboardMouse,
            ControllerGlyphFamily::Xbox | ControllerGlyphFamily::SteamDeck => Self::GamepadXbox,
            ControllerGlyphFamily::PlayStation => Self::GamepadPlayStation,
            ControllerGlyphFamily::Nintendo => Self::GamepadSwitch,
            ControllerGlyphFamily::Touch => Self::Touch,
        }
    }
}

/// Host-provided visual asset and accessible text IDs for an action binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputPrompt {
    pub visual_id: SmolStr,
    pub accessible_id: SmolStr,
}

type Prompts = FxHashMap<(ActionId, PromptDevice), InputPrompt>;

#[derive(Debug, Default)]
pub struct InputActionBar {
    global: Prompts,
    contextual: FxHashMap<ContextTag, Prompts>,
}

impl InputActionBar {
    pub fn bind(
        &mut self,
        context: Option<ContextTag>,
        action: ActionId,
        device: PromptDevice,
        prompt: InputPrompt,
    ) -> Option<InputPrompt> {
        let prompts = match context {
            Some(context) => self.contextual.entry(context).or_default(),
            None => &mut self.global,
        };
        prompts.insert((action, device), prompt)
    }

    /// Looks up the first binding for this device, with contexts in most-specific-first order.
    pub fn resolve(
        &self,
        contexts: &[ContextTag],
        action: ActionId,
        device: PromptDevice,
    ) -> Option<&InputPrompt> {
        let key = (action, device);
        contexts
            .iter()
            .find_map(|context| self.contextual.get(context)?.get(&key))
            .or_else(|| self.global.get(&key))
    }

    /// Resolves a prompt from the active layer's Core command context and the seat's device.
    /// Refresh the stack after external mount or layer changes before reading its prompts.
    pub fn resolve_active(
        &self,
        tree: &UiTree,
        stack: &ActivatableStack,
        seat: SeatId,
        action: ActionId,
    ) -> Option<&InputPrompt> {
        stack.check_scope(tree).ok()?;
        if let Some(layer) = stack.layers.last() {
            stack.check_layer(tree, layer.root).ok()?;
            if tree.layer_open_generation(layer.root.node) != layer.opening {
                return None;
            }
        }
        let surface = tree.interaction_root(stack.hud.node);
        let context = tree.capture_command_context(surface, seat, Some(stack.active_node()))?;
        self.resolve(context.tags(), action, PromptDevice::for_seat(tree, seat))
    }
}
