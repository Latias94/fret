mod mount_scope;
mod portal;
pub use mount_scope::MountTimer;
pub use portal::{DomainHit, DomainHitRegistration, PortalClip, PortalHost, PortalModal};

use crate::EventKind;
use std::{iter::successors, sync::Arc};

use fret_render::Color;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use super::focus::FocusAddress;
use super::placement::PlacementConstraints;
use super::scope::{ScopeExtent, ScopeKind};
use super::{FocusCause, Interaction, PlacedLayer, Placement, PlacementSize, PlacementTarget};
use crate::{
    AttrChannel, ChangeSource, CommandContext, CueTrigger, DirtyFlags, EditMode, EditPhase, NodeId,
    OverlayHostScope, PseudoState, SeatId, TreeError, UiTree, UiValue, ValueEdit,
    layout::Display,
    lifecycle::{LayerClose, Transition},
    observe::InvalidationCause,
    semantics::SemanticsFlags as F,
    tree::{accessors, records},
};

records! {
    #[derive(Clone, Copy, PartialEq, Eq)]
    /// Presentation category that selects a layer's paint order and interaction policy.
    pub enum LayerKind {
        /// Independently presented content without transient outside-press dismissal.
        Persistent,
        /// Transient popup that can be anchored to another node.
        Popover,
        /// Popover associated with hover on its anchor or content.
        HoverCard,
        /// Menu that normally shields input and traps focus. Can opt out with `Layer::occlude`.
        Menu,
        /// Dialog that confines interaction and can paint a scrim over its backdrop.
        Modal,
        /// Tooltip painted above other layer categories.
        Tooltip,
    }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    /// When a pointer press outside an eligible layer requests dismissal.
    pub enum OutsidePressPolicy {
        /// Wait for a qualifying outside release for mouse or pen. Touch dismisses on down.
        #[default]
        Intentional,
        /// Request dismissal on the initial outside press.
        Sloppy,
    }
    #[derive(Clone, Copy, PartialEq)]
    /// Configuration for opening or updating a retained layer on a surface.
    #[non_exhaustive]
    pub struct Layer {
        /// Root of the retained content to present.
        pub root: NodeId,
        /// Presentation category used for paint, focus, and dismissal.
        pub kind: LayerKind,
        /// Invoking or anchoring node, if any.
        pub anchor: Option<NodeId>,
        /// Owning layer for nested presentation and dismissal.
        pub parent_layer: Option<NodeId>,
        /// Optional automatic placement rule for the layer's border box.
        pub placement: Option<Placement>,
        /// Explicit placement reference, which can differ from the invoking node.
        pub placement_target: Option<PlacementTarget>,
        /// Constraints applied when measuring independently placed content.
        pub placement_size: PlacementSize,
        /// Suppresses presentation when its anchor or placement reference detaches.
        pub hide_when_detached: bool,
        /// A menu with occlusion disabled is presented without input shielding or focus trapping.
        pub occlude: bool,
        /// Preserves anchor hover while the pointer travels toward this anchored layer.
        pub safe_corridor: bool,
        /// Allows a dropdown menu trigger to toggle its layer through the menu shield.
        pub toggle_opener: bool,
        /// Color painted over the modal backdrop.
        pub scrim_color: Color,
        /// Blur radius for content behind the modal, in logical pixels.
        pub backdrop_blur: f32,
        /// Multiplier for the animated modal scrim presence.
        pub scrim_opacity: f32,
        /// Allows Escape to dismiss this layer when its category accepts it.
        pub dismiss_on_escape: bool,
        /// Allows a press outside the layer to dismiss it, subject to its outside-press policy.
        pub dismiss_on_backdrop: bool,
        /// Allows eligible non-modal layers to dismiss when the presenting window loses focus.
        pub dismiss_on_blur: bool,
        /// Determines which phase of an outside pointer press requests dismissal.
        pub outside_press: OutsidePressPolicy,
        /// Allows an outside wheel event to dismiss an eligible overlay.
        pub dismiss_on_wheel: bool,
        /// Allows focus leaving a menu, popover, or hover card to dismiss it.
        pub dismiss_on_focus_outside: bool,
        /// Waits for a dismissal receipt before closing a non-modal overlay.
        pub managed_dismissal: bool,
        /// Optional owner of the authored `open` binding for direct dismissal receipts.
        pub dismiss_open_target: Option<NodeId>,
        /// Lets an outside dismissal also reach eligible content below the layer when routing permits it.
        pub click_through_dismiss: bool,
        /// Optional first focus target within a popover, menu, or modal.
        pub initial_focus: Option<NodeId>,
        /// For modals, focus the supplied target directly and fall back to the modal root.
        pub initial_focus_or_root: bool,
        /// For menus, restore focus to the live invoking anchor before the pre-open target.
        pub prefer_anchor_focus_on_close: bool,
        /// Blocks shortcut lookup outside the layer while its scope is active.
        pub block_shortcuts: bool,
        /// Sets the retained root's display to `None` when the layer closes.
        pub hide_on_close: bool,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    /// Trigger reported with a managed layer dismissal request.
    pub enum DismissReason {
        /// A pointer interaction on the modal backdrop qualified for dismissal.
        Backdrop,
        /// An outside pointer press qualified under a non-modal layer's press policy.
        PointerDownOutside,
        /// The Escape shortcut requested dismissal.
        Escape,
        /// The host reported loss of window focus.
        Blur,
        /// Seat focus moved from the layer to an outside target or was cleared.
        FocusOutside,
        /// Wheel input outside the layer requested dismissal.
        Wheel,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    /// A host decision requested by a layer. Each request can be resolved once.
    pub struct DismissAttempt {
        /// Root of the layer whose current opening requested dismissal.
        pub root: NodeId,
        /// Surface presenting the layer.
        pub surface: NodeId,
        /// Seat that originated the request.
        pub seat: SeatId,
        /// Event that qualified for dismissal.
        pub reason: DismissReason,
        /// Provenance of the input that requested dismissal.
        pub source: ChangeSource,
        serial: u64,
    }
    #[derive(Default)]
    /// Retained registry and paint order of layers across a tree's surfaces.
    pub struct LayerStack {
        // Persistent layers follow overlays in paint order.
        open: Vec<OpenLayer>,
        mounts: FxHashMap<NodeId, mount_scope::MountScope>,
        // Closed layers retain their routing boundary until removal.
        pub(super) roots: FxHashMap<NodeId, Option<NodeId>>,
        by_surface: FxHashMap<NodeId, SmallVec<[NodeId; 2]>>,
        portals: FxHashMap<NodeId, portal::Presentation>,
        world_overlay_hosts: FxHashSet<NodeId>,
        links: FxHashMap<NodeId, LayerLinks>,
        pub(super) outside_exempt: FxHashSet<NodeId>,
        dismiss_attempts: Vec<DismissAttempt>,
        pub(super) next_command_openers: FxHashMap<NodeId, Arc<CommandContext>>,
    }
}

#[derive(Debug)]
struct LayerLinks {
    open_child_layers: usize,
    active_descendant_lock: usize,
}

#[derive(Debug)]
pub(super) struct OpenLayer {
    pub(super) layer: Layer,
    pub(super) surface: NodeId,
    return_focus: SmallVec<[ReturnFocus; 1]>,
    menu_group: NodeId,
    dismiss_attempt: Option<DismissAttempt>,
    dismissal_revision: u64,
    exit_editing: LayerClose,
    command_seat: Option<SeatId>,
    command_openings: SmallVec<[(SeatId, Arc<CommandContext>); 1]>,
    pub(super) measured: Option<[f32; 2]>,
    pub(super) constraints: Option<PlacementConstraints>,
    pub(super) placed: Option<PlacedLayer>,
}

#[derive(Debug, Clone)]
struct ReturnFocus {
    seat: SeatId,
    surface: Option<NodeId>,
    target: Option<FocusAddress>,
    opener: Option<FocusAddress>,
    prefer_opener: bool,
}

impl ReturnFocus {
    fn live_target(&self, tree: &UiTree) -> Option<NodeId> {
        self.target.as_ref()?.live_node(tree)
    }

    fn preferred_opener(&self, tree: &UiTree) -> Option<NodeId> {
        let address = self.opener.as_ref().filter(|_| self.prefer_opener)?;
        address.live_node(tree)
    }
}

#[derive(Debug, Clone)]
struct LayerRecovery {
    fallback_surface: NodeId,
    focus: ReturnFocus,
    scope_return: Option<NodeId>,
}

type LayerRecoveries = SmallVec<[LayerRecovery; 1]>;

impl Layer {
    /// Creates a layer with kind-specific input occlusion and opt-in dismissal and placement.
    pub fn new(root: NodeId, kind: LayerKind) -> Self {
        Self {
            root,
            kind,
            anchor: None,
            parent_layer: None,
            placement: None,
            placement_target: None,
            placement_size: PlacementSize::empty(),
            hide_when_detached: false,
            occlude: kind != LayerKind::Tooltip,
            safe_corridor: false,
            toggle_opener: false,
            scrim_color: Color::TRANSPARENT,
            scrim_opacity: 1.0,
            backdrop_blur: 0.0,
            dismiss_on_escape: false,
            dismiss_on_backdrop: false,
            dismiss_on_blur: false,
            outside_press: OutsidePressPolicy::Intentional,
            dismiss_on_wheel: false,
            dismiss_on_focus_outside: false,
            managed_dismissal: false,
            dismiss_open_target: None,
            click_through_dismiss: false,
            initial_focus: None,
            initial_focus_or_root: false,
            prefer_anchor_focus_on_close: false,
            block_shortcuts: false,
            hide_on_close: false,
        }
    }

    /// Edits the configuration before it is opened or submitted as an update.
    pub fn with(mut self, edit: impl FnOnce(&mut Self)) -> Self {
        edit(&mut self);
        self
    }

    pub(crate) fn needs_dismiss_receipt(self) -> bool {
        self.kind == LayerKind::Modal || self.managed_dismissal
    }

    pub(super) fn is_passive_menu(self) -> bool {
        self.kind == LayerKind::Menu && !self.occlude
    }

    pub(super) fn allows_dismiss(self, reason: DismissReason) -> bool {
        !self.is_passive_menu()
            && match reason {
                DismissReason::Backdrop | DismissReason::PointerDownOutside => {
                    self.kind != LayerKind::Persistent
                        && reason == self.outside_dismiss_reason()
                        && self.dismiss_on_backdrop
                }
                DismissReason::FocusOutside => {
                    self.dismiss_on_focus_outside
                        && matches!(
                            self.kind,
                            LayerKind::Menu | LayerKind::Popover | LayerKind::HoverCard
                        )
                }
                DismissReason::Escape => {
                    self.dismiss_on_escape
                        && (self.kind.paint_rank() == 0
                            || self.kind == LayerKind::Tooltip && self.managed_dismissal)
                }
                DismissReason::Blur => {
                    self.dismiss_on_blur
                        && self.kind != LayerKind::Modal
                        && (self.managed_dismissal
                            || self.kind == LayerKind::Menu
                            || self.kind.is_popover())
                }
                DismissReason::Wheel => {
                    !matches!(self.kind, LayerKind::Modal | LayerKind::Persistent)
                        && self.dismiss_on_wheel
                }
            }
    }

    pub(crate) fn outside_dismiss_reason(self) -> DismissReason {
        if self.kind == LayerKind::Modal {
            DismissReason::Backdrop
        } else {
            DismissReason::PointerDownOutside
        }
    }

    pub(crate) fn position(self) -> Option<(PlacementTarget, Placement)> {
        let target = self.placement_target.or_else(|| {
            self.placement?;
            self.anchor.map(PlacementTarget::Anchor)
        })?;
        Some((target, self.placement.unwrap_or_default()))
    }

    pub(crate) fn placement_anchor(self) -> Option<NodeId> {
        match self.placement_target {
            Some(PlacementTarget::Anchor(anchor)) => Some(anchor),
            _ => self.anchor,
        }
    }
}

impl LayerKind {
    accessors! {
        pub(crate) fn traps_focus(self) -> bool = matches!(self, Self::Menu | Self::Modal);
        pub(crate) fn is_popover(self) -> bool = matches!(self, Self::Popover | Self::HoverCard);
        pub(super) fn paint_rank(self) -> u8 = match self { Self::Tooltip => 2, Self::Persistent => 1, _ => 0 };
    }
}

impl LayerStack {
    accessors! {
        pub(crate) fn len(&self) -> usize = self.open.len();
        pub(crate) fn entry(&self, index: usize) -> (NodeId, Layer) = (self.open[index].surface, self.open[index].layer);
        pub(crate) fn placement(&self, root: NodeId) -> Option<(NodeId, Placement)> = {
            let entry = self.open_layer(root)?;
            Some((entry.surface, entry.layer.position()?.1))
        };
        pub(super) fn open_layer(&self, root: NodeId) -> Option<&OpenLayer> = self.open.iter().find(|entry| entry.layer.root == root);
        pub(super) fn return_target(&self, tree: &UiTree, root: NodeId, seat: SeatId) -> Option<NodeId> =
            self.open_layer(root)?.return_focus.iter().find(|focus| focus.seat == seat)?.live_target(tree);
        pub(super) fn open_layer_mut(&mut self, root: NodeId) -> Option<&mut OpenLayer> = self.open.iter_mut().find(|entry| entry.layer.root == root);
        pub(crate) fn layer(&self, root: NodeId) -> Option<Layer> = self.open.iter().find(|entry| entry.layer.root == root).map(|entry| entry.layer);
        pub(crate) fn menu_group(&self, root: NodeId) -> Option<NodeId> = self.open.iter().find(|entry| entry.layer.root == root && entry.layer.kind == LayerKind::Menu).map(|entry| entry.menu_group);
        pub(crate) fn is_menu_anchor(&self, menu: NodeId, id: NodeId) -> bool = self.menu_group(menu).is_some_and(|group| {
            self.open.iter().any(|entry| entry.layer.kind == LayerKind::Menu && entry.menu_group == group && entry.layer.anchor == Some(id))
        });
        /// Iterates open layers across all surfaces in paint order.
        pub fn paint_order(&self) -> impl DoubleEndedIterator<Item = Layer> + '_ = self.open.iter().map(|entry| entry.layer);
        /// Iterates open layers for the specified surface in paint order.
        pub fn paint_order_in(&self, surface: NodeId) -> impl DoubleEndedIterator<Item = Layer> + '_ =
            self.open.iter().filter(move |entry| entry.surface == surface).map(|entry| entry.layer);
        /// Reports whether this root is registered with a presenting surface.
        pub fn contains(&self, root: NodeId) -> bool = self.surface(root).is_some();
        /// Counts the currently open direct child layers of this layer.
        pub fn open_child_layers(&self, root: NodeId) -> usize = self.links.get(&root).map_or(0, |link| link.open_child_layers);
        /// Reports whether descendant-layer interaction keeps this layer active.
        pub fn active_descendant_lock(&self, root: NodeId) -> bool = self.links.get(&root).is_some_and(|link| link.active_descendant_lock != 0);
        pub(crate) fn surface(&self, root: NodeId) -> Option<NodeId> = self.roots.get(&root).copied().flatten();
        pub(crate) fn roots_on(&self, surface: NodeId) -> &[NodeId] = self.by_surface.get(&surface).map_or(&[], |roots| roots.as_slice());
        /// Reports whether the node is registered as a layer boundary, including parked layers.
        pub fn is_layer_root(&self, root: NodeId) -> bool = self.roots.contains_key(&root);
        pub(crate) fn is_closed(&self, root: NodeId) -> bool = self.roots.get(&root) == Some(&None);
        pub(crate) fn separates_layout(&self, root: NodeId) -> bool =
            self.is_closed(root) || self.placement(root).is_some();
        /// Returns the last painted transient overlay on a surface among popovers, hover cards,
        /// menus, and modals.
        pub fn top_overlay(&self, surface: NodeId) -> Option<Layer> = self.overlay(surface, |_| true);
        fn overlay(&self, surface: NodeId, matches: impl Fn(Layer) -> bool) -> Option<Layer> =
            self.paint_order_in(surface).rfind(|l| l.kind.paint_rank() == 0 && matches(*l));
    }
}

impl UiTree {
    /// Selects the overlay boundary of an independently presented root. Lay out a world root
    /// with the logical extent used to render and ray-pick its `WorldSpace3D` quad.
    /// Returns `InvalidLayer` if the root is nested, is itself a layer, or has overlays presented
    /// on a different root. Reparenting the root clears its world scope.
    pub fn set_overlay_host_scope(
        &mut self,
        surface: NodeId,
        scope: OverlayHostScope,
    ) -> Result<(), TreeError> {
        self.kind(surface).ok_or(TreeError::MissingNode)?;
        if self.overlay_host_scope(surface) == scope {
            return Ok(());
        }
        match scope {
            OverlayHostScope::Surface => {
                self.layers.world_overlay_hosts.remove(&surface);
            }
            OverlayHostScope::WorldSpace3D => {
                if self.parent(surface).is_some() || self.layers.is_layer_root(surface) {
                    return Err(TreeError::InvalidLayer);
                }
                self.layers.world_overlay_hosts.insert(surface);
                if self
                    .layers
                    .open
                    .iter()
                    .any(|entry| !self.open_layer_stays_in_overlay_host(entry.surface, entry.layer))
                {
                    self.layers.world_overlay_hosts.remove(&surface);
                    return Err(TreeError::InvalidLayer);
                }
            }
        }
        self.layers_changed(surface);
        self.mark_dirty(surface, DirtyFlags::LAYOUT);
        Ok(())
    }

    /// Returns the surface's configured overlay boundary, defaulting to surface scope.
    pub fn overlay_host_scope(&self, surface: NodeId) -> OverlayHostScope {
        if self.layers.world_overlay_hosts.contains(&surface) {
            OverlayHostScope::WorldSpace3D
        } else {
            OverlayHostScope::Surface
        }
    }

    pub(crate) fn overlay_host_contains(&self, surface: NodeId, point: [f32; 2]) -> bool {
        self.overlay_host_scope(surface) != OverlayHostScope::WorldSpace3D
            || self
                .placement_viewport(surface)
                .is_some_and(|viewport| viewport.contains(point[0], point[1]))
    }

    fn layer_stays_in_overlay_host(
        &self,
        surface: NodeId,
        layer: Layer,
        opener: Option<NodeId>,
    ) -> bool {
        if self.layers.world_overlay_hosts.is_empty() {
            return true;
        }
        [
            Some(surface),
            Some(layer.root),
            layer.anchor,
            layer.placement_anchor(),
            layer.parent_layer,
            opener,
        ]
        .into_iter()
        .flatten()
        .all(|node| {
            self.surface_ancestors(node)
                .chain(successors(self.parent(node), |&id| self.parent(id)))
                .all(|ancestor| {
                    ancestor == surface || !self.layers.world_overlay_hosts.contains(&ancestor)
                })
        })
    }

    fn open_layer_stays_in_overlay_host(&self, surface: NodeId, layer: Layer) -> bool {
        self.layers.world_overlay_hosts.is_empty()
            || self.layer_stays_in_overlay_host(
                surface,
                layer,
                self.stored_layer_opener(layer.root)
                    .map(|opener| opener.node),
            )
    }

    /// Marks a routed region as exempt from dismissal by outside press or wheel.
    pub fn set_outside_dismiss_exempt(&mut self, id: NodeId, exempt: bool) {
        if exempt && self.kind(id).is_some() {
            self.layers.outside_exempt.insert(id);
        } else {
            self.layers.outside_exempt.remove(&id);
        }
    }

    pub(crate) fn move_layer_activity(&mut self, old: Option<NodeId>, new: Option<NodeId>) {
        if self.layers.links.is_empty() || old == new {
            return;
        }
        let old = old.and_then(|id| self.containing_layer(id));
        let new = new.and_then(|id| self.containing_layer(id));
        if old == new {
            return;
        }
        for (start, enter) in [(old, false), (new, true)] {
            let mut parent = start.and_then(|id| self.scope_layer_parent(id));
            while let Some(root) = parent {
                if let Some(link) = self.layers.links.get_mut(&root) {
                    if enter {
                        link.active_descendant_lock += 1;
                    } else {
                        link.active_descendant_lock = link.active_descendant_lock.saturating_sub(1);
                    }
                }
                parent = self.scope_layer_parent(root);
            }
        }
    }

    fn update_open_child_count(&mut self, parent: NodeId, opened: bool) {
        let Some(link) = self.layers.links.get_mut(&parent) else {
            return;
        };
        if opened {
            link.open_child_layers += 1;
        } else {
            link.open_child_layers -= 1;
        }
        let nested = link.open_child_layers != 0;
        self.set_state_attr(
            parent,
            AttrChannel::PLACEMENT,
            "data-nested-open",
            nested.then_some("true"),
        );
    }

    pub(crate) fn mark_layer_retiring(&mut self, root: NodeId) {
        if self.scope_tree.mark_presentation_exiting(root)
            && let Some(parent) = self.scope_layer_parent(root)
        {
            self.update_open_child_count(parent, false);
        }
    }

    accessors! {
        /// Returns the tree's retained layer registry for inspection.
        pub fn layers(&self) -> &LayerStack = &self.layers;
        /// Returns the surface that presents an open layer root.
        pub fn layer_surface(&self, root: NodeId) -> Option<NodeId> = self.layers.surface(root);
        /// The seat's command context captured before this layer received focus.
        pub fn layer_command_context(&self, root: NodeId, seat: SeatId) -> Option<&Arc<CommandContext>> =
            self.layers.open_layer(root)?.command_openings.iter().find(|(owner, _)| *owner == seat).map(|(_, context)| context);
        pub(crate) fn layer_selection_context(&self, source: NodeId, seat: SeatId) -> Option<Arc<CommandContext>> = {
            if self.layers.open.is_empty() { return None; }
            let entry = self.layers.open_layer(self.routed_root(source))?;
            self.layer_command_context(entry.layer.root, entry.command_seat.unwrap_or(seat)).cloned()
        };
        pub(crate) fn is_modal_container(&self, id: NodeId) -> bool =
            self.layer_presentation_is_live(id) && self.layers.layer(id).is_some_and(|layer| layer.kind == LayerKind::Modal);
        /// Layers presented on an available surface, in paint order.
        pub fn surface_layers(&self, surface: NodeId) -> impl DoubleEndedIterator<Item = Layer> + '_ = {
            let available = !self.has_presentation_flag(surface, F::HIDDEN | F::DISABLED);
            self.layers.paint_order_in(surface).filter(move |layer| {
                available && (self.exit_snapshot_portal_space(layer.root).is_some()
                    || self.open_layer_stays_in_overlay_host(surface, *layer))
            })
        };
        pub(crate) fn interactive_layers(&self, surface: NodeId) -> impl DoubleEndedIterator<Item = Layer> + '_ = {
            let available = self.is_available(surface);
            self.layers.paint_order_in(surface).filter(move |layer| available && !layer.is_passive_menu() && self.eligibility(layer.root).is_interaction_branch()
                && self.open_layer_stays_in_overlay_host(surface, *layer)
                && self.layer_presentation_is_live(layer.root))
        };
        pub(crate) fn top_interactive_overlay_for(&self, surface: NodeId, target: Option<NodeId>) -> Option<Layer> =
            self.interactive_layers(surface).rfind(|layer| layer.kind.paint_rank() == 0
                && self.layer_matches_mount(*layer, target) && self.layer_applies_with_global_scope(surface, *layer));
        pub(crate) fn dismissal_layers(&self, surface: NodeId) -> impl DoubleEndedIterator<Item = Layer> + '_ = {
            let available = self.is_available(surface);
            self.layers.paint_order_in(surface).filter(move |layer| {
                available && self.open_layer_stays_in_overlay_host(surface, *layer) && self.layer_can_dismiss(*layer)
            })
        };
    }

    pub(crate) fn escape_dismissal_layers(
        &self,
        surface: NodeId,
        target: Option<NodeId>,
    ) -> (Option<Layer>, Option<Layer>) {
        let modal = target
            .and_then(|node| self.active_modal_for(surface, node))
            .or_else(|| self.active_modal(surface));
        let mut layers = self.dismissal_layers(surface).rev().filter(|layer| {
            self.layer_matches_mount(*layer, target)
                && modal.is_none_or(|modal| self.layer_contains_hit(modal, layer.root))
                && (layer.kind.paint_rank() == 0
                    || layer.kind == LayerKind::Tooltip
                        && self.layer_dismisses(*layer, DismissReason::Escape))
        });
        let top = layers.next();
        if let Some(tooltip) = top.filter(|layer| layer.kind == LayerKind::Tooltip)
            && let Some(menu) = layers.find(|layer| layer.kind != LayerKind::Tooltip)
            && menu.kind == LayerKind::Menu
            && self.layer_dismisses(menu, DismissReason::Escape)
        {
            let root_menu = self
                .layers
                .menu_group(menu.root)
                .and_then(|root| self.layers.layer(root))
                .unwrap_or(menu);
            if self.layer_contains_hit(root_menu, tooltip.root) {
                return (Some(menu), Some(tooltip));
            }
        }
        (top, None)
    }

    fn validate_layer(&self, surface: NodeId, layer: Layer) -> Result<NodeId, TreeError> {
        let id = layer.root;
        self.kind(id).ok_or(TreeError::MissingNode)?;
        self.kind(surface).ok_or(TreeError::MissingNode)?;
        let valid_anchor = |anchor| {
            self.kind(anchor).is_some()
                && !self.is_within(anchor, id)
                && self.anchor_presents_on(surface, anchor)
        };
        let position = layer.position();
        if self.surface_ancestors(surface).any(|node| node == id)
            || layer
                .anchor
                .is_some_and(|anchor| self.kind(anchor).is_none())
            || layer.placement.is_some() && position.is_none()
            || position.is_some_and(|(target, _)| match target {
                PlacementTarget::Anchor(anchor) => !valid_anchor(anchor),
                PlacementTarget::ViewportCenter => false,
                PlacementTarget::ViewportTop(top) => !top.is_finite(),
                PlacementTarget::Point(point) => point.iter().any(|value| !value.is_finite()),
                PlacementTarget::Rect(rect) => {
                    ![rect.x, rect.y, rect.width, rect.height]
                        .into_iter()
                        .all(f32::is_finite)
                        || rect.width < 0.0
                        || rect.height < 0.0
                }
            })
            || layer.hide_when_detached
                && Self::overlay_anchor(layer).is_some_and(|opener| !valid_anchor(opener))
        {
            return Err(TreeError::InvalidLayer);
        }
        if let Some(parent) = layer.parent_layer {
            if !self.layers.contains(parent)
                || self.pseudo_state(parent).contains(PseudoState::EXITING)
                || self
                    .logical_layer_ancestors(parent)
                    .any(|ancestor| ancestor == id)
            {
                return Err(TreeError::InvalidLayer);
            }
            Ok((layer.kind == LayerKind::Menu)
                .then(|| self.layers.menu_group(parent))
                .flatten()
                .unwrap_or(id))
        } else {
            Ok(id)
        }
    }

    /// Opens a layer and saves each affected seat's focus and input surface.
    /// An exiting layer reopens with its entrance seeded from the interrupted exit.
    /// The controller must close an active managed sibling before opening a submenu.
    pub fn open_layer(&mut self, surface: NodeId, layer: Layer) -> Result<(), TreeError> {
        self.open_layer_inner(surface, layer, None, None, self.current_input_seat())
    }

    /// Opens a presentation on behalf of an explicit seat, even when that seat has no focus.
    pub fn open_layer_for_seat(
        &mut self,
        surface: NodeId,
        layer: Layer,
        seat: SeatId,
    ) -> Result<(), TreeError> {
        self.open_layer_inner(surface, layer, None, None, Some(seat))
    }

    /// Supplies the opener for the next presentation of a retained layer, including authored layers.
    pub fn set_next_layer_command_context(
        &mut self,
        root: NodeId,
        opener: Arc<CommandContext>,
    ) -> bool {
        if self.kind(root).is_none()
            || opener.surface_origin().tree != self.id()
            || !opener.is_valid_in(self)
            || self.is_within(opener.target(), root)
        {
            return false;
        }
        self.layers.next_command_openers.insert(root, opener);
        true
    }

    /// Opens a layer using a previously captured invocation, such as a context-menu trigger.
    pub fn open_layer_with_command_context(
        &mut self,
        surface: NodeId,
        layer: Layer,
        opener: Arc<CommandContext>,
    ) -> Result<(), TreeError> {
        if opener.surface_origin() != self.surface_origin(surface)
            || !opener.is_valid_in(self)
            || self.is_within(opener.target(), layer.root)
        {
            return Err(TreeError::InvalidLayer);
        }
        self.open_layer_inner(surface, layer, Some(opener), None, None)
    }

    fn open_layer_inner(
        &mut self,
        surface: NodeId,
        layer: Layer,
        opener: Option<Arc<CommandContext>>,
        portal: Option<portal::Presentation>,
        seat_hint: Option<SeatId>,
    ) -> Result<(), TreeError> {
        let id = layer.root;
        let mount = self.layer_mount_owner(layer);
        let opener_allowed = |tree: &Self, opener: &CommandContext| {
            opener.surface_origin() == tree.surface_origin(surface)
                && mount.is_none_or(|owner| tree.mount_scope(opener.target()) == Some(owner))
        };
        if !self.interaction_mount_live(id) {
            return Err(TreeError::MountRetired);
        }
        let command_opener = opener
            .as_deref()
            .or_else(|| self.layers.next_command_openers.get(&id).map(Arc::as_ref));
        if command_opener.is_some_and(|context| {
            context.surface() != surface
                && self.layers.world_overlay_hosts.contains(&context.surface())
                && context.is_valid_in(self)
        }) {
            return Err(TreeError::InvalidLayer);
        }
        let (layer, logical_opener) = self.resolve_layer_opening(
            surface,
            layer,
            command_opener.filter(|context| opener_allowed(self, context)),
            portal.is_some(),
        )?;
        if !self.layer_stays_in_overlay_host(
            surface,
            layer,
            logical_opener.map(|opener| opener.node),
        ) {
            return Err(TreeError::InvalidLayer);
        }
        let reopening =
            self.layers.contains(id) && self.pseudo_state(id).contains(PseudoState::EXITING);
        if self.layers.contains(id) && !reopening {
            return if self.layers.surface(id) == Some(surface)
                && self.layers.layer(id) == Some(layer)
                && self.layers.portals.get(&id) == portal.as_ref()
            {
                Ok(())
            } else {
                Err(TreeError::InvalidLayer)
            };
        }
        if (!reopening || mount != self.layer_mount(id))
            && let Err(error) = self.check_mount_overlay(mount)
        {
            self.layers.next_command_openers.remove(&id);
            return Err(error);
        }
        let menu_group = self.validate_layer(surface, layer)?;
        let sibling = layer
            .parent_layer
            .filter(|&parent| {
                layer.kind == LayerKind::Menu && self.layers.menu_group(parent).is_some()
            })
            .and_then(|parent| {
                self.layers.paint_order_in(surface).find(|sibling| {
                    sibling.kind == LayerKind::Menu
                        && sibling.parent_layer == Some(parent)
                        && !self
                            .pseudo_state(sibling.root)
                            .contains(PseudoState::EXITING)
                })
            });
        if sibling.is_some_and(Layer::needs_dismiss_receipt) {
            return Err(TreeError::InvalidLayer);
        }
        let next_opener = self.layers.next_command_openers.remove(&id);
        let opener = opener
            .or(next_opener)
            .filter(|opener| opener_allowed(self, opener));
        let panel = portal
            .as_ref()
            .and_then(|portal| portal.modal_extent(layer))
            .or_else(|| {
                (layer.kind == LayerKind::Modal).then(|| {
                    successors(layer.parent_layer, |&parent| {
                        self.layers
                            .layer(parent)
                            .and_then(|layer| layer.parent_layer)
                    })
                    .find_map(|parent| {
                        self.portal_modal_panel(parent).or_else(|| {
                            self.layers
                                .portals
                                .get(&parent)
                                .and_then(|portal| portal.modal_extent(layer))
                        })
                    })
                })?
            });
        if reopening {
            self.close_exiting_layer_for_reopen(id);
        } else {
            self.invalidate_exit(id);
        }
        let position = layer.position();
        if let Some(sibling) = sibling {
            let _ = self.retire_layer(sibling.root);
        }
        let opening_seat = opener.as_ref().map(|context| context.seat()).or(seat_hint);
        if let Some(seat) = opening_seat {
            self.note_seat_surface(surface, seat);
        }
        let open_generation = self.register_layer_scope(
            surface,
            layer,
            logical_opener,
            mount,
            (portal.is_some(), panel),
            opening_seat,
        );
        let local = self.layer_local_extent(id).is_some();
        let seats: SmallVec<[_; 1]> = self
            .focus_seats()
            .filter(|&seat| {
                let target = self.seat_scope_target(surface, seat);
                let in_extent = !local
                    || target.is_some_and(|node| self.layer_matches_mount(layer, Some(node)))
                    || target.is_none()
                        && (opening_seat == Some(seat)
                            || opening_seat.is_none() && seat == SeatId::PRIMARY);
                in_extent
                    && (self.focus_surface(seat).is_some_and(|root| {
                        root == surface
                            || layer.kind == LayerKind::Modal
                                && self.surface_ancestors(root).any(|node| node == surface)
                    }) || target.is_some()
                        || opening_seat == Some(seat)
                        || seat == SeatId::PRIMARY && self.focused().is_none())
            })
            .collect();
        let opener_node = logical_opener.map(|opener| opener.node);
        let prefer_opener = layer.kind == LayerKind::Menu && layer.prefer_anchor_focus_on_close;
        let return_focus = seats
            .iter()
            .map(|&seat| ReturnFocus {
                seat,
                surface: self.focus_surface(seat),
                target: self
                    .focused_for_seat(seat)
                    .map(|id| self.focus_address(id, seat)),
                opener: opener_node.map(|id| self.focus_address(id, seat)),
                prefer_opener,
            })
            .collect();
        let command_seat = opener.as_ref().map(|opener| opener.seat());
        let mut command_openings = SmallVec::new();
        if let Some(opener) = opener {
            command_openings.push((
                opener.seat(),
                Arc::new(Arc::unwrap_or_clone(opener).for_layer_opening(id, open_generation)),
            ));
        }
        let domain_hit = portal.as_ref().and_then(portal::Presentation::domain_hit);
        let trapping = layer.kind.traps_focus() && !layer.is_passive_menu();
        if trapping || layer.kind.is_popover() {
            for seat in seats.iter().copied() {
                if command_openings.iter().any(|(owner, _)| *owner == seat) {
                    continue;
                }
                if let Some(mut context) =
                    self.capture_command_context(surface, seat, opener_node.or(mount))
                    && !self.is_within(context.target(), id)
                {
                    if let Some(hit) = domain_hit {
                        context.set_domain_hit(self, hit.clone());
                    }
                    command_openings.push((
                        seat,
                        Arc::new(context.for_layer_opening(id, open_generation)),
                    ));
                }
            }
        }
        if mount.is_none() && panel.is_none() {
            self.clear_hovers(Some(id));
        }
        let state_parent = self.state_parent(id);
        let was_parked = self.layers.is_closed(id);
        if let Some(portal) = portal {
            self.layers.portals.insert(id, portal);
        }
        self.layers.roots.insert(id, Some(surface));
        self.layers.by_surface.entry(surface).or_default().push(id);
        let entry = OpenLayer {
            layer,
            surface,
            return_focus,
            menu_group,
            dismiss_attempt: None,
            dismissal_revision: open_generation,
            exit_editing: LayerClose::Cancel,
            command_seat,
            command_openings,
            measured: None,
            constraints: None,
            placed: None,
        };
        if let Some(owner) = mount
            && let Some(scope) = self.layers.mounts.get_mut(&owner)
        {
            scope.overlays += 1;
        }
        let stack = &mut self.layers.open;
        let index =
            stack.partition_point(|entry| entry.layer.kind.paint_rank() <= layer.kind.paint_rank());
        stack.insert(index, entry);
        self.layers.links.insert(
            id,
            LayerLinks {
                open_child_layers: 0,
                active_descendant_lock: 0,
            },
        );
        if let Some(parent) = layer.parent_layer {
            self.update_open_child_count(parent, true);
            if layer.kind == LayerKind::Modal {
                self.invalidate_ancestor_dismissals(parent, open_generation);
            }
        }
        self.state_parent_changed(id, state_parent);
        self.project_layer_open(id);
        if position.is_some() {
            self.reparent_layer_layout(id, None);
            self.mark_dirty(id, DirtyFlags::LAYOUT);
        } else if let Some(parent) = self.parent(id) {
            if was_parked {
                self.reparent_layer_layout(id, Some(parent));
            } else {
                self.mark_semantics(parent);
            }
        }
        if self.layout.retire_surface(id) {
            self.mark_dirty(id, DirtyFlags::STYLE | DirtyFlags::LAYOUT);
        }
        self.layers_changed(id);
        if (trapping || layer.block_shortcuts) && !layer.is_passive_menu() {
            if let Some(mount) = panel.or(mount) {
                self.cancel_key_chord_in_route(mount);
            } else {
                self.cancel_key_chord(surface);
            }
        }
        if (trapping || layer.kind.is_popover()) && self.is_available(id) {
            for seat in seats {
                if layer.initial_focus_or_root && trapping {
                    if !self
                        .autofocus_in(surface, id, seat)
                        .or(layer.initial_focus)
                        .is_some_and(|child| {
                            self.is_within(child, id)
                                && self.restore_focus_directly(surface, seat, child)
                        })
                    {
                        self.restore_focus_directly(surface, seat, id);
                    }
                    continue;
                }
                let focused = layer
                    .initial_focus
                    .filter(|&child| {
                        self.is_within(child, id)
                            && self.can_interact_for_seat(
                                surface,
                                seat,
                                child,
                                Interaction::Restore,
                            )
                    })
                    .or_else(|| {
                        (layer.kind == LayerKind::Modal || layer.kind.is_popover())
                            .then(|| self.autofocus_in(surface, id, seat))
                            .flatten()
                    })
                    .is_some_and(|child| {
                        self.focus_in(surface, seat, Some(child), FocusCause::Restored)
                    });
                if !focused && trapping {
                    self.focus_layer(surface, id, seat, |_, _| true);
                }
            }
        }
        self.on_lifecycle_transition(if trapping {
            Transition::ModalOpened { root: id }
        } else {
            Transition::LayerOpened(id)
        });
        if position.is_none() {
            self.start_deferred_animation(id);
        }
        self.reconcile_pointer_hover(surface);
        Ok(())
    }

    /// Retries autofocus after an authored popover's newly revealed bindings have settled.
    /// Only seats still on the opening focus are eligible.
    pub fn settle_popover_autofocus(&mut self, root: NodeId) {
        let Some(entry) = self.layers.open_layer(root) else {
            return;
        };
        let surface = entry.surface;
        if !entry.layer.kind.is_popover()
            || self
                .top_interactive_overlay_for(surface, Some(root))
                .map(|layer| layer.root)
                != Some(root)
        {
            return;
        }
        let seats: SmallVec<[_; 1]> = entry
            .return_focus
            .iter()
            .filter_map(|focus| {
                let focused = self.focused_for_seat(focus.seat);
                let matches = match &focus.target {
                    Some(address) => address
                        .live_node(self)
                        .is_some_and(|node| focused == Some(node)),
                    None => focused.is_none(),
                };
                (matches && self.focus_surface(focus.seat) == focus.surface).then_some(focus.seat)
            })
            .collect();
        for seat in seats {
            if let Some(id) = self.autofocus_in(surface, root, seat) {
                self.focus_in(surface, seat, Some(id), FocusCause::Restored);
            }
        }
    }

    /// Reconfigures a live layer in place, preserving its lifetime and pending dismissal.
    /// Returns `false` when opening or changing the surface, kind, or parent menu is required.
    pub fn update_open_layer(
        &mut self,
        surface: NodeId,
        mut layer: Layer,
    ) -> Result<bool, TreeError> {
        let id = layer.root;
        if self.layers.portals.contains_key(&id) {
            return Err(TreeError::InvalidLayer);
        }
        let Some(entry) = self.layers.open_layer(id).filter(|entry| {
            entry.surface == surface
                && entry.layer.kind == layer.kind
                && layer
                    .parent_layer
                    .is_none_or(|parent| Some(parent) == entry.layer.parent_layer)
        }) else {
            return Ok(false);
        };
        let old = entry.layer;
        layer.parent_layer = old.parent_layer;
        if old == layer {
            return Ok(true);
        }
        if !self.layer_stays_in_overlay_host(surface, layer, None) {
            return Err(TreeError::InvalidLayer);
        }
        self.validate_layer(surface, layer)?;
        let previous = old.position();
        let position = layer.position();
        let geometry_changed = old.placement_size != layer.placement_size || previous != position;
        self.update_layer_scope(layer);
        let entry = self.layers.open_layer_mut(id).expect("live layer");
        entry.layer = layer;
        if geometry_changed {
            entry.measured = None;
            entry.constraints = None;
            if entry.placed.take().is_some() {
                self.publish_placement_metrics_change();
            }
            self.set_state_attr(id, AttrChannel::PLACEMENT, "data-side", None);
            self.set_state_attr(id, AttrChannel::PLACEMENT, "data-align", None);
            self.set_layer_projection(id, None);
            if previous.is_some() != position.is_some() {
                if position.is_some() {
                    self.reparent_layer_layout(id, None);
                } else {
                    if let Some(parent) = self.parent(id) {
                        self.reparent_layer_layout(id, Some(parent));
                    }
                    self.start_deferred_animation(id);
                }
            }
            self.mark_dirty(id, DirtyFlags::LAYOUT);
        }
        self.invalidate(
            id,
            DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::A11Y,
            InvalidationCause::Interaction,
        );
        if old.occlude != layer.occlude || old.block_shortcuts != layer.block_shortcuts {
            self.invalidate_pointer_geometry();
        }
        if old.block_shortcuts != layer.block_shortcuts {
            self.cancel_key_chord_in_route(self.layer_mount(id).unwrap_or(surface));
        }
        Ok(true)
    }
    /// Registers an initially closed layer without presenting it or moving focus.
    pub fn park_layer(&mut self, root: NodeId) -> Result<(), TreeError> {
        self.kind(root).ok_or(TreeError::MissingNode)?;
        if self.layers.world_overlay_hosts.contains(&root) {
            return Err(TreeError::InvalidLayer);
        }
        if self.close_layer(root) || self.layers.is_closed(root) {
            return Ok(());
        }
        self.register_retained_scope(root, ScopeKind::Overlay, None, Default::default());
        self.scope_tree.deactivate(root, ScopeKind::Overlay);
        self.layers.roots.insert(root, None);
        if self.parent(root).is_some() {
            self.reparent_layer_layout(root, None);
        }
        self.layers_changed(root);
        self.on_lifecycle_transition(Transition::SubtreeSuspended(root));
        Ok(())
    }

    /// Stops routing a retained node as a layer and restores ordinary tree participation.
    pub fn unregister_layer(&mut self, root: NodeId) {
        let _ = self.close_layer(root);
        self.layers.next_command_openers.remove(&root);
        self.scope_tree.close_presentation(root);
        if self.layers.roots.remove(&root).is_some() {
            if let Some(parent) = self.parent(root) {
                self.reparent_layer_layout(root, Some(parent));
            }
            self.layers_changed(root);
        }
    }
    /// Closes the layer and its descendant layers immediately, recovering affected focus.
    /// Returns `false` if the layer is already closed.
    #[must_use]
    pub fn close_layer(&mut self, root: NodeId) -> bool {
        self.close_layer_with(root, LayerClose::Blur)
    }

    /// Prefers the original invoking node when a managed close restores focus.
    pub fn prefer_layer_invoker_focus_on_close(&mut self, root: NodeId) {
        if let Some(layer) = self.layers.open_layer_mut(root) {
            for focus in &mut layer.return_focus {
                focus.prefer_opener = true;
            }
        }
    }

    /// Retires normal presentation through its exit motion, or closes synchronously without one.
    #[must_use]
    pub fn retire_layer(&mut self, root: NodeId) -> bool {
        let (source, seat) = self.cue_origin();
        self.retire_layer_with(root, source, seat, LayerClose::Blur)
    }

    fn retire_layer_with(
        &mut self,
        root: NodeId,
        source: ChangeSource,
        seat: SeatId,
        editing: LayerClose,
    ) -> bool {
        let exiting = self.pseudo_state(root).contains(PseudoState::EXITING);
        let Some(entry) = self.layers.open_layer_mut(root) else {
            return false;
        };
        if exiting {
            return true;
        }
        entry.exit_editing = editing;
        if self.start_exit_for_seat(root, source, seat) {
            return true;
        }
        self.close_layer_internal(root, editing, true)
    }

    fn layer_exit_editing(&self, root: NodeId) -> LayerClose {
        self.layers
            .open_layer(root)
            .map_or(LayerClose::Cancel, |entry| entry.exit_editing)
    }

    pub(super) fn settle_layer_exit_edits(&mut self, root: NodeId) {
        if self.text_edits.is_empty() || !matches!(self.layer_exit_editing(root), LayerClose::Blur)
        {
            return;
        }
        let mut pending: SmallVec<[NodeId; 16]> = smallvec::smallvec![root];
        while let Some(id) = pending.pop() {
            if self.is_text_editing(id) {
                self.blur_text(id, ChangeSource::Programmatic);
            }
            pending.extend(self.inline_children(id));
        }
    }

    pub(super) fn reopen_exiting_layer(
        &mut self,
        surface: NodeId,
        layer: Layer,
    ) -> Result<(), TreeError> {
        let seat = self
            .scope_tree
            .presentation_scope(layer.root)
            .and_then(|scope| scope.opening_seat);
        if self.layers.portals.contains_key(&layer.root) {
            self.reopen_portal(layer, seat.ok_or(TreeError::InvalidLayer)?)
        } else {
            self.open_layer_inner(surface, layer, None, None, seat)
        }
    }

    pub(super) fn close_layer_with(&mut self, root: NodeId, editing: LayerClose) -> bool {
        self.close_layer_internal(root, editing, false)
    }

    pub(super) fn finish_layer_exit(&mut self, root: NodeId) -> bool {
        self.close_layer_internal(root, LayerClose::Blur, true)
    }

    fn close_layer_internal(&mut self, root: NodeId, editing: LayerClose, completed: bool) -> bool {
        if !self.layers.contains(root) {
            return false;
        }
        let recoveries = self.close_layer_set(
            self.layers_to_close(None, |_, id| id == root),
            editing,
            completed.then_some(root),
        );
        self.restore_layer_focus(recoveries, |_, _| true);
        self.reconcile_active_pointer_hover();
        true
    }
    fn close_layer_at(
        &mut self,
        index: usize,
        recoveries: &mut LayerRecoveries,
        editing: LayerClose,
    ) {
        let root = self.layers.open[index].layer.root;
        let surface = self.layers.open[index].surface;
        let blocking = self.layer_is_blocking(surface, root, false);
        if blocking {
            if let Some(mount) = self.layer_local_extent(root) {
                self.cancel_key_chord_in_route(mount);
            } else {
                self.cancel_key_chord(surface);
            }
        }
        let affected: SmallVec<[_; 1]> = self
            .focus_seats()
            .filter_map(|seat| {
                let focused = self.focused_in(root, seat);
                let idle_in_scope = blocking
                    && self.layer_local_extent(root).is_none()
                    && self.focused_for_seat(seat).is_none()
                    && self.focus_surface(seat) == Some(surface)
                    && self.layers.open[index]
                        .return_focus
                        .iter()
                        .any(|focus| focus.seat == seat);
                (focused.is_some() || idle_in_scope).then(|| {
                    let target = self
                        .scope_return_targets(focused.unwrap_or(root), root)
                        .find(|&target| !self.is_within(target, root));
                    (seat, target)
                })
            })
            .collect();
        let presentation_parent = self.state_parent(root);
        let OpenLayer {
            layer,
            return_focus,
            placed,
            ..
        } = self.layers.open.remove(index);
        self.layers.portals.remove(&root);
        self.forget_portal_overlay(root);
        if let Some(scope) = self
            .layer_mount(root)
            .and_then(|owner| self.layers.mounts.get_mut(&owner))
        {
            scope.overlays -= 1;
        }
        self.layers.roots.insert(root, None);
        if placed.is_some() {
            self.publish_placement_metrics_change();
        }
        self.clear_state_attr_channel(root, AttrChannel::PLACEMENT);
        if let std::collections::hash_map::Entry::Occupied(mut roots) =
            self.layers.by_surface.entry(surface)
        {
            roots.get_mut().retain(|id| *id != root);
            if roots.get().is_empty() {
                roots.remove();
            }
        }
        self.state_parent_changed(root, presentation_parent);
        self.layers
            .dismiss_attempts
            .retain(|attempt| attempt.root != root);
        if layer.position().is_some() {
            self.set_layer_projection(root, None);
        } else if self.parent(root).is_some() {
            self.reparent_layer_layout(root, None);
        }
        let return_to = |seat| {
            return_focus
                .iter()
                .find(|focus| focus.seat == seat)
                .cloned()
                .unwrap_or(ReturnFocus {
                    seat,
                    surface: None,
                    target: None,
                    opener: None,
                    prefer_opener: false,
                })
        };
        let displaced = |tree: &Self, focus: &ReturnFocus| {
            [
                focus.live_target(tree),
                focus.opener.as_ref().map(|address| address.node),
                focus.surface,
            ]
            .into_iter()
            .flatten()
            .any(|id| tree.is_within(id, root))
        };
        for recovery in recoveries.iter_mut() {
            if self.is_within(recovery.fallback_surface, root) || displaced(self, &recovery.focus) {
                recovery.fallback_surface = surface;
                recovery.focus = return_to(recovery.focus.seat);
                recovery.scope_return = self.scope_return_target(root);
            }
        }
        // A modal on an ancestor surface can hold a return address into this layer.
        for index in 0..self.layers.open.len() {
            for slot in 0..self.layers.open[index].return_focus.len() {
                let focus = &self.layers.open[index].return_focus[slot];
                if displaced(self, focus) {
                    self.layers.open[index].return_focus[slot] = return_to(focus.seat);
                }
            }
        }
        self.on_lifecycle_transition(Transition::LayerClosed {
            root,
            surface,
            editing,
        });
        self.mark_layer_retiring(root);
        self.scope_tree.park_presentation(root);
        self.layers.links.remove(&root);
        for (seat, scope_return) in affected {
            let recovery = LayerRecovery {
                fallback_surface: surface,
                focus: return_to(seat),
                scope_return,
            };
            if let Some(previous) = recoveries.iter_mut().find(|old| old.focus.seat == seat) {
                *previous = recovery;
            } else {
                recoveries.push(recovery);
            }
        }
        self.layers_changed(root);
        if layer.hide_on_close {
            let _ = self.style_mut(root, |style| style.display = Display::None);
        }
    }
    fn restore_layer_focus(
        &mut self,
        recoveries: LayerRecoveries,
        allowed: impl Fn(&Self, NodeId) -> bool,
    ) {
        for recovery in recoveries {
            let preferred = recovery.focus.preferred_opener(self);
            let ReturnFocus {
                seat,
                surface,
                target,
                opener,
                ..
            } = recovery.focus;
            let fallback = recovery.fallback_surface;
            if preferred.is_some()
                && self.try_restore_focus_address(fallback, seat, preferred, &[], &allowed)
            {
                continue;
            }
            if self.try_restore_focus_address(fallback, seat, recovery.scope_return, &[], &allowed)
            {
                continue;
            }
            let surface = surface.unwrap_or(fallback);
            let addresses: SmallVec<[_; 2]> = target.iter().chain(opener.iter()).collect();
            if self.try_restore_focus_address(surface, seat, None, &addresses, &allowed) {
                continue;
            }
            let active = std::iter::once(surface)
                .chain((surface != fallback).then_some(fallback))
                .find_map(|root| self.layer_input_scope(root).map(|scope| (root, scope)));
            if let Some(address) = addresses.first() {
                self.restore_parent_focus(
                    active.map_or(fallback, |(surface, _)| surface),
                    seat,
                    address,
                    address.node,
                    |tree, node| !allowed(tree, node),
                );
            } else if let Some((surface, scope)) = active {
                self.focus_layer(surface, scope, seat, &allowed);
            }
        }
    }
    fn layers_changed(&mut self, root: NodeId) {
        self.invalidate_paint_order();
        self.invalidate_affines();
        let dirty = DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::A11Y;
        self.invalidate(root, dirty, InvalidationCause::Interaction);
    }

    pub(crate) fn close_reparented_layers(&mut self, root: NodeId) {
        self.layers.world_overlay_hosts.remove(&root);
        let inside = |tree: &Self, id| authored_within(tree, id, root);
        let moved: SmallVec<[_; 4]> = self
            .layers
            .open
            .iter()
            .filter_map(|entry| {
                (inside(self, entry.layer.root)
                    || inside(self, entry.surface)
                    || self.scope_layer_parent(entry.layer.root).is_some()
                        && self
                            .stored_layer_opener(entry.layer.root)
                            .is_some_and(|opener| inside(self, opener.node))
                    || self
                        .portal_parent(entry.layer.root)
                        .is_some_and(|panel| inside(self, panel)))
                .then_some(entry.layer.root)
            })
            .collect();
        if !moved.is_empty() {
            let recoveries =
                self.close_layers_where(None, LayerClose::Cancel, |_, id| moved.contains(&id));
            self.restore_layer_focus(recoveries, |tree, id| !inside(tree, id));
        }
    }
    pub(crate) fn close_layers_in(&mut self, root: NodeId, exiting: Option<NodeId>) {
        let inside = |tree: &Self, id| authored_within(tree, id, root);
        let editing = exiting.map_or(LayerClose::Cancel, |root| self.layer_exit_editing(root));
        let mut recoveries = self.close_layers_where(exiting, editing, inside);
        let mut detach_openers = SmallVec::<[NodeId; 2]>::new();
        for entry in &mut self.layers.open {
            if !Self::layer_survives_opener_removal(entry.layer) {
                continue;
            }
            if entry
                .layer
                .anchor
                .is_some_and(|node| authored_within_links(&self.links, node, root))
            {
                entry.layer.anchor = None;
            }
            detach_openers.push(entry.layer.root);
        }
        for layer_root in detach_openers {
            if self
                .stored_layer_opener(layer_root)
                .is_some_and(|opener| inside(self, opener.node))
            {
                self.scope_tree.clear_presentation_opener(layer_root);
            }
        }
        if let Some(entry) = exiting.and_then(|root| self.layers.open_layer(root)) {
            let surface = entry.surface;
            let blocking = self.layer_is_blocking(surface, root, true);
            for focus in &entry.return_focus {
                let focused = self.focused_for_seat(focus.seat);
                let idle = blocking
                    && self.layer_local_extent(root).is_none()
                    && focused.is_none()
                    && self.focus_surface(focus.seat) == Some(surface);
                if !idle && !focused.is_some_and(|id| self.is_within(id, root)) {
                    continue;
                }
                if let Some(recovery) = recoveries.iter_mut().find(|r| r.focus.seat == focus.seat) {
                    if focus
                        .preferred_opener(self)
                        .is_some_and(|id| !inside(self, id))
                        || recovery
                            .focus
                            .live_target(self)
                            .is_none_or(|id| inside(self, id))
                            && focus.live_target(self).is_some_and(|id| !inside(self, id))
                    {
                        recovery.focus = focus.clone();
                    }
                } else {
                    recoveries.push(LayerRecovery {
                        fallback_surface: surface,
                        focus: focus.clone(),
                        scope_return: self
                            .scope_return_targets(focused.unwrap_or(root), root)
                            .find(|&target| !inside(self, target)),
                    });
                }
            }
            if blocking {
                self.cancel_key_chord_in_route(self.layer_local_extent(root).unwrap_or(surface));
            }
        }
        self.restore_layer_focus(recoveries, |tree, id| !inside(tree, id));
    }
    pub(crate) fn outside_dismissal_layer(
        &self,
        surface: NodeId,
        hit: Option<NodeId>,
        point: [f32; 2],
        wheel: bool,
    ) -> Option<Layer> {
        if !self.overlay_host_contains(surface, point)
            || (!self.layers.outside_exempt.is_empty()
                && hit.is_some_and(|hit| {
                    self.surface_ancestors(hit)
                        .any(|id| self.layers.outside_exempt.contains(&id))
                }))
        {
            return None;
        }
        let panel_modal = self.portal_modal_at(surface, point);
        let target = panel_modal
            .and_then(|layer| self.portal_modal_panel(layer.root))
            .or_else(|| self.mount_pointer_target(surface, hit, point));
        if wheel
            && hit.is_none()
            && (panel_modal.is_some()
                || target
                    .and_then(|target| self.active_modal_for(surface, target))
                    .or_else(|| self.active_modal(surface))
                    .is_some_and(|modal| self.layer_applies_at(modal.root, point)))
        {
            return None;
        }
        for layer in self.dismissal_layers(surface).rev() {
            let reason = if wheel {
                DismissReason::Wheel
            } else {
                layer.outside_dismiss_reason()
            };
            if layer.kind == LayerKind::Persistent
                || self.portal_modal_panel(layer.root).is_some()
                    && !self.layer_applies_at(layer.root, point)
                || panel_modal.is_some_and(|modal| !self.layer_contains_hit(modal, layer.root))
                || !self.layer_matches_mount(layer, target)
                || !self.layer_applies_with_global_scope(surface, layer)
            {
                continue;
            }
            if hit.is_some_and(|hit| {
                self.layer_contains_hit(layer, hit)
                    || !wheel
                        && layer.kind == LayerKind::Menu
                        && self.is_menu_toggle_opener(layer.root, hit)
                    || (layer.kind != LayerKind::Menu || !wheel && layer.toggle_opener)
                        && self
                            .layer_logical_opener(layer.root)
                            .is_some_and(|opener| self.is_within(hit, opener.node))
            }) || layer.kind == LayerKind::Modal
                && self.portal_modal_panel(layer.root).is_none()
                && self
                    .visual_bounds(layer.root)
                    .is_some_and(|bounds| bounds.contains(point[0], point[1]))
            {
                return None;
            }
            if self.layer_dismisses(layer, reason) {
                return Some(layer);
            }
            if layer.kind == LayerKind::Modal {
                return None;
            }
        }
        None
    }

    pub(super) fn is_menu_activation_opener(&self, menu: NodeId, id: NodeId) -> bool {
        self.menu_openers(menu).any(|(_, opener)| opener == id)
    }

    pub(crate) fn is_menu_toggle_opener(&self, menu: NodeId, id: NodeId) -> bool {
        self.menu_openers(menu)
            .any(|(layer, opener)| layer.toggle_opener && self.is_within(id, opener))
    }

    fn menu_openers(&self, menu: NodeId) -> impl Iterator<Item = (Layer, NodeId)> + '_ {
        let group = self.layers.menu_group(menu);
        self.layers.open.iter().filter_map(move |entry| {
            let layer = entry.layer;
            if layer.kind != LayerKind::Menu
                || Some(entry.menu_group) != group
                || !self.layer_presentation_is_live(layer.root)
            {
                return None;
            }
            Some((layer, self.layer_logical_opener(layer.root)?.node))
        })
    }

    pub(crate) fn dismiss_layer(
        &mut self,
        layer: Layer,
        reason: DismissReason,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        if !self.accepts_dismissal(layer, reason)
            || self
                .layer_surface(layer.root)
                .is_some_and(|surface| self.layer_dismissal_blocked(surface, layer.root))
        {
            return false;
        }
        if layer.needs_dismiss_receipt() {
            return self.request_dismissal(layer, reason, source, seat);
        }
        self.commit_dismissal(
            layer,
            source,
            seat,
            matches!(reason, DismissReason::Blur | DismissReason::FocusOutside),
            false,
        )
    }

    fn request_dismissal(
        &mut self,
        layer: Layer,
        reason: DismissReason,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        let Some(entry) = self.layers.open_layer_mut(layer.root) else {
            return false;
        };
        if entry.dismiss_attempt.is_none() {
            let attempt = DismissAttempt {
                root: layer.root,
                surface: entry.surface,
                seat,
                reason,
                source,
                serial: crate::tree::next_identity(),
            };
            entry.dismiss_attempt = Some(attempt);
            self.layers.dismiss_attempts.push(attempt);
        }
        true
    }

    /// Reports whether an unresolved dismissal attempt is currently pending for `root`.
    pub fn has_pending_dismiss_attempt(&self, root: NodeId) -> bool {
        self.layers
            .open_layer(root)
            .is_some_and(|entry| entry.dismiss_attempt.is_some())
    }

    pub(crate) fn has_dismiss_attempts(&self) -> bool {
        !self.layers.dismiss_attempts.is_empty()
    }

    /// Delivers requests in input order while allowing the host to resolve each independently.
    pub fn drain_dismiss_attempts(&mut self) -> std::vec::Drain<'_, DismissAttempt> {
        self.layers.dismiss_attempts.drain(..)
    }

    /// Takes the queued requests for layers managed by one controller runtime.
    pub fn take_matching_dismiss_attempts(
        &mut self,
        mut predicate: impl FnMut(DismissAttempt) -> bool,
    ) -> SmallVec<[DismissAttempt; 4]> {
        self.layers
            .dismiss_attempts
            .extract_if(.., |attempt| predicate(*attempt))
            .collect()
    }

    fn layer_can_dismiss(&self, layer: Layer) -> bool {
        let eligibility = self.eligibility(layer.root);
        !layer.is_passive_menu()
            && self.layer_presentation_is_live(layer.root)
            && (eligibility.is_interaction_branch()
                || layer.kind == LayerKind::Tooltip
                    && layer.managed_dismissal
                    && eligibility.is_painted()
                    && !eligibility.is_disabled())
    }

    pub(crate) fn layer_dismisses(&self, layer: Layer, reason: DismissReason) -> bool {
        self.layer_scope_policy(layer.root)
            .is_some_and(|policy| policy.dismiss)
            && layer.allows_dismiss(reason)
    }

    fn accepts_dismissal(&self, layer: Layer, reason: DismissReason) -> bool {
        self.layer_dismisses(layer, reason)
            || matches!(reason, DismissReason::Blur | DismissReason::FocusOutside)
                && self.layers.menu_group(layer.root) == Some(layer.root)
                && self.layer_can_dismiss(layer)
                && self.layer_surface(layer.root).is_some_and(|surface| {
                    self.dismissal_layers(surface).any(|child| {
                        self.layers.menu_group(child.root) == Some(layer.root)
                            && self.layer_dismisses(child, reason)
                    })
                })
    }

    fn invalidate_ancestor_dismissals(&mut self, parent: NodeId, revision: u64) {
        let mut ancestor = Some(parent);
        while let Some(root) = ancestor {
            if let Some(entry) = self.layers.open_layer_mut(root) {
                entry.dismissal_revision = revision;
                if let Some(attempt) = entry.dismiss_attempt.take() {
                    self.layers
                        .dismiss_attempts
                        .retain(|queued| *queued != attempt);
                }
            }
            ancestor = self.scope_layer_parent(root);
        }
    }

    /// Stamps the user dismissal authority of a layer's opening.
    /// Opening a logical descendant modal revokes earlier dismissal requests.
    pub fn layer_dismissal_revision(&self, root: NodeId) -> Option<u64> {
        self.layers
            .open_layer(root)
            .map(|entry| entry.dismissal_revision)
    }

    /// Whether a modal currently prevents a user from dismissing this layer.
    pub fn layer_dismissal_blocked(&self, surface: NodeId, root: NodeId) -> bool {
        self.layers.layer(root).is_some_and(|layer| {
            layer.kind == LayerKind::Modal
                && self
                    .active_modal_for(surface, root)
                    .is_none_or(|modal| modal.root != root)
                || self.layers.open_child_layers(root) > 0
                    && self.layers.open.iter().rev().any(|entry| {
                        let child = entry.layer.root;
                        entry.layer.kind == LayerKind::Modal
                            && self.layer_presentation_is_live(child)
                            && self
                                .logical_layer_ancestors(child)
                                .skip(1)
                                .any(|parent| parent == root)
                    })
        })
    }

    /// Checks that a dismissal receipt still belongs to the live opening and its current policy.
    pub fn is_current_dismiss_attempt(&self, attempt: DismissAttempt) -> bool {
        self.layers.open_layer(attempt.root).is_some_and(|entry| {
            let layer = entry.layer;
            entry.dismiss_attempt == Some(attempt)
                && self.is_available(attempt.surface)
                && self.layer_can_dismiss(layer)
                && !self.layer_is_retiring(layer.root)
                && !self.layer_dismissal_blocked(attempt.surface, attempt.root)
                && self.accepts_dismissal(layer, attempt.reason)
        })
    }

    /// Clipped bounds of an available overlay anchor on its presenting surface.
    pub fn overlay_anchor_bounds(
        &self,
        surface: NodeId,
        anchor: NodeId,
    ) -> Option<fret_render::Rect> {
        self.visible_anchor_bounds(surface, anchor)
    }

    /// Resolves a pending request. Rejection leaves edits, focus, and open state untouched.
    #[must_use]
    pub fn resolve_dismiss_attempt(&mut self, attempt: DismissAttempt, accept: bool) -> bool {
        self.resolve_dismiss_attempt_inner(attempt, accept, false)
    }

    /// Resolves a dismissal after a controller has already settled the layer's open port.
    #[must_use]
    pub fn resolve_managed_dismiss_attempt(
        &mut self,
        attempt: DismissAttempt,
        accept: bool,
    ) -> bool {
        self.resolve_dismiss_attempt_inner(attempt, accept, true)
    }

    fn resolve_dismiss_attempt_inner(
        &mut self,
        attempt: DismissAttempt,
        accept: bool,
        port_settled: bool,
    ) -> bool {
        let current = !accept || self.is_current_dismiss_attempt(attempt);
        let Some(entry) = self.layers.open_layer_mut(attempt.root) else {
            return false;
        };
        if entry.dismiss_attempt != Some(attempt) {
            return false;
        }
        entry.dismiss_attempt = None;
        let layer = entry.layer;
        self.layers
            .dismiss_attempts
            .retain(|queued| *queued != attempt);
        if !accept {
            return true;
        }
        if !current {
            return false;
        }
        if attempt.reason == DismissReason::Escape {
            let id = self
                .focused_in(attempt.root, attempt.seat)
                .unwrap_or(attempt.root);
            let _ = self.emit_cue(
                id,
                CueTrigger::Cancel,
                attempt.source,
                attempt.seat,
                self.center(id),
            );
        }
        self.commit_dismissal(
            layer,
            attempt.source,
            attempt.seat,
            matches!(
                attempt.reason,
                DismissReason::Blur | DismissReason::FocusOutside
            ),
            port_settled,
        )
    }

    fn commit_dismissal(
        &mut self,
        layer: Layer,
        source: ChangeSource,
        seat: SeatId,
        group: bool,
        port_settled: bool,
    ) -> bool {
        let root = if group {
            self.layers.menu_group(layer.root).unwrap_or(layer.root)
        } else {
            layer.root
        };
        let targets: SmallVec<[_; 4]> = self
            .layers
            .paint_order()
            .rev()
            .filter(|entry| {
                entry.root == root || group && self.layers.menu_group(entry.root) == Some(root)
            })
            .collect();
        for target in targets {
            let _ = self.trigger_for_seat(target.root, &EventKind::Dismiss, source, seat);
            let binding_owner = if port_settled && target.root == layer.root {
                target.root
            } else {
                target.dismiss_open_target.unwrap_or(target.root)
            };
            let _ = self.edit_bound_value(
                binding_owner,
                "open",
                ValueEdit {
                    mode: EditMode::Absolute(UiValue::Bool(false)),
                    phase: EditPhase::Commit,
                    trigger: crate::CommitPolicy::Change,
                    source_kind: source,
                },
            );
            let _ = self.emit_cue(
                target.root,
                CueTrigger::Close,
                source,
                seat,
                self.center(target.root),
            ) || target.anchor.is_some_and(|anchor| {
                self.emit_cue(anchor, CueTrigger::Close, source, seat, self.center(anchor))
            });
        }
        self.retire_layer_with(
            root,
            source,
            seat,
            if layer.kind == LayerKind::Modal {
                LayerClose::Cancel
            } else {
                LayerClose::Blur
            },
        )
    }

    pub(crate) fn retire_seat_layers(&mut self, seat: SeatId) {
        self.layers
            .dismiss_attempts
            .retain(|attempt| attempt.seat != seat);
        self.layers
            .next_command_openers
            .retain(|_, context| context.seat() != seat);
        for entry in &mut self.layers.open {
            entry.return_focus.retain(|focus| focus.seat != seat);
            entry.command_openings.retain(|(owner, _)| *owner != seat);
            if entry.command_seat == Some(seat) {
                entry.command_seat = None;
            }
            if entry
                .dismiss_attempt
                .is_some_and(|attempt| attempt.seat == seat)
            {
                entry.dismiss_attempt = None;
            }
        }
        let recoveries = self.close_layers_where(None, LayerClose::Cancel, |tree, root| {
            tree.scope_tree
                .presentation_scope(root)
                .is_some_and(|scope| {
                    scope.opening_seat == Some(seat)
                        && scope.scope_extent == ScopeExtent::LocalPanel
                })
        });
        self.restore_layer_focus(recoveries, |_, _| true);
    }

    pub(crate) fn dismiss_focus_outside_layers(
        &mut self,
        surface: NodeId,
        seat: SeatId,
        old: NodeId,
        new: Option<NodeId>,
        source: ChangeSource,
    ) {
        let layers: SmallVec<[Layer; 2]> = self
            .dismissal_layers(surface)
            .rev()
            .filter(|layer| {
                self.layer_dismisses(*layer, DismissReason::FocusOutside)
                    && self.layer_contains_hit(*layer, old)
                    && new.is_none_or(|node| !self.layer_contains_hit(*layer, node))
            })
            .collect();
        for layer in layers {
            if self.layer_presentation_is_live(layer.root) {
                self.dismiss_layer(layer, DismissReason::FocusOutside, source, seat);
            }
        }
    }

    pub(crate) fn dismiss_blurred_layers(&mut self, surface: NodeId, source: ChangeSource) -> bool {
        let mut layers = SmallVec::<[Layer; 4]>::new();
        for layer in self
            .dismissal_layers(surface)
            .rev()
            .filter(|layer| self.layer_dismisses(*layer, DismissReason::Blur))
        {
            let requested = self
                .layers
                .menu_group(layer.root)
                .and_then(|root| self.layers.layer(root))
                .unwrap_or(layer);
            if !layers.iter().any(|queued| queued.root == requested.root) {
                layers.push(requested);
            }
        }
        let mut changed = false;
        for layer in layers {
            changed |= self.dismiss_layer(layer, DismissReason::Blur, source, SeatId::PRIMARY);
        }
        changed
    }

    pub(crate) fn retire_detached_layers(&mut self, changed_subtree: Option<NodeId>) {
        let check_world_host = !self.layers.world_overlay_hosts.is_empty();
        let detached: SmallVec<[_; 4]> = self
            .layers
            .open
            .iter()
            .filter(|entry| {
                check_world_host
                    || entry.layer.hide_when_detached
                    || self.layers.portals.contains_key(&entry.layer.root)
            })
            .filter(|entry| changed_subtree.is_some() || !self.layer_is_retiring(entry.layer.root))
            .filter(|entry| self.exit_snapshot_portal_space(entry.layer.root).is_none())
            .filter_map(|entry| {
                if !self.open_layer_stays_in_overlay_host(entry.surface, entry.layer)
                    || !self.portal_is_live(entry.layer.root)
                {
                    return Some(entry.layer.root);
                }
                if !entry.layer.hide_when_detached {
                    return None;
                }
                let lost_opener =
                    self.stored_layer_opener(entry.layer.root)
                        .is_some_and(|opener| {
                            !opener.is_live_in(self)
                                || !self.anchor_presents_on(entry.surface, opener.node)
                        });
                let check_visibility = changed_subtree.is_none()
                    && (entry.placed.is_some()
                        || entry.measured.is_some()
                        || entry.layer.position().is_none());
                let anchor = entry.layer.placement_anchor();
                let lost_anchor = anchor.is_some_and(|anchor| {
                    if check_visibility {
                        self.visible_anchor_bounds(entry.surface, anchor).is_none()
                    } else {
                        !self.anchor_presents_on(entry.surface, anchor)
                    }
                });
                let detached = entry.layer.anchor.is_some_and(|opener| {
                    Some(opener) != anchor && !self.anchor_presents_on(entry.surface, opener)
                });
                (lost_opener || lost_anchor || detached).then_some(entry.layer.root)
            })
            .collect();
        if !detached.is_empty() {
            let recoveries =
                self.close_layers_where(None, LayerClose::Cancel, |_, id| detached.contains(&id));
            self.restore_layer_focus(recoveries, |tree, id| {
                changed_subtree.is_none_or(|root| !tree.is_within(id, root))
            });
        }
    }

    fn close_layers_where(
        &mut self,
        exiting: Option<NodeId>,
        editing: LayerClose,
        matches: impl Fn(&Self, NodeId) -> bool,
    ) -> LayerRecoveries {
        self.close_layer_set(self.layers_to_close(exiting, matches), editing, exiting)
    }

    fn layer_is_retiring(&self, root: NodeId) -> bool {
        self.scope_tree.presentation_is_exiting(root) || self.is_exiting_snapshot(root)
    }

    fn close_layer_set(
        &mut self,
        mut closing: SmallVec<[NodeId; 4]>,
        editing: LayerClose,
        normal_exit: Option<NodeId>,
    ) -> LayerRecoveries {
        let mut recoveries = LayerRecoveries::new();
        closing.sort_by_key(|&root| self.logical_layer_ancestors(root).count());
        for root in closing.into_iter().rev() {
            if normal_exit.is_some_and(|exit| {
                exit != root
                    && (self.scope_tree.presentation_is_exiting(root)
                        || self.has_explicit_exit_snapshot(exit)
                            && self.is_lexically_within(root, exit))
            }) {
                continue;
            }
            let Some(index) = self
                .layers
                .open
                .iter()
                .position(|entry| entry.layer.root == root)
            else {
                continue;
            };
            if normal_exit != Some(root) {
                self.invalidate_exit(root);
            }
            self.close_layer_at(index, &mut recoveries, editing);
        }
        recoveries
    }

    pub(crate) fn command_overlay_closing(
        &self,
        overlay: NodeId,
        context: &CommandContext,
    ) -> SmallVec<[NodeId; 4]> {
        if self
            .layer_open_generation(overlay)
            .is_none_or(|generation| !context.matches_layer_opening(overlay, generation))
            || self
                .layer_command_context(overlay, context.seat())
                .is_none_or(|opening| {
                    !std::ptr::eq(opening.as_ref(), context) && opening.as_ref() != context
                })
            || self
                .top_interactive_overlay_for(context.surface(), Some(overlay))
                .is_none_or(|layer| layer.root != overlay)
        {
            return SmallVec::new();
        }
        let root = self.layers.menu_group(overlay).unwrap_or(overlay);
        self.layers_to_close(None, |_, id| id == root)
    }

    fn layer_survives_opener_removal(layer: Layer) -> bool {
        layer.kind == LayerKind::Modal
            && !layer.hide_when_detached
            && matches!(
                layer.placement_target,
                Some(
                    PlacementTarget::ViewportCenter
                        | PlacementTarget::ViewportTop(_)
                        | PlacementTarget::Point(_)
                )
            )
    }

    fn layers_to_close(
        &self,
        keep: Option<NodeId>,
        matches: impl Fn(&Self, NodeId) -> bool,
    ) -> SmallVec<[NodeId; 4]> {
        let mut closing = SmallVec::<[NodeId; 4]>::new();
        loop {
            let count = closing.len();
            for entry in &self.layers.open {
                let opener_bound = !Self::layer_survives_opener_removal(entry.layer);
                if keep != Some(entry.layer.root)
                    && !closing.contains(&entry.layer.root)
                    && [
                        Some(entry.layer.root),
                        self.layer_mount(entry.layer.root),
                        opener_bound.then_some(entry.layer.anchor).flatten(),
                        opener_bound
                            .then(|| entry.layer.placement_anchor())
                            .flatten(),
                        opener_bound
                            .then(|| {
                                self.stored_layer_opener(entry.layer.root)
                                    .map(|opener| opener.node)
                            })
                            .flatten(),
                        self.scope_layer_parent(entry.layer.root),
                        self.portal_parent(entry.layer.root),
                        self.portal_anchor_target(entry.layer.root),
                        Some(entry.surface),
                    ]
                    .into_iter()
                    .flatten()
                    .any(|id| {
                        matches(self, id)
                            || closing.iter().any(|&root| {
                                self.is_within(id, root)
                                    || id == entry.layer.root && authored_within(self, id, root)
                            })
                    })
                {
                    closing.push(entry.layer.root);
                }
            }
            if closing.len() == count {
                break;
            }
        }
        closing
    }

    /// Cancels sessions in recycled subtrees and recovers focus once, outside the entire batch.
    /// Use [`Self::retire_occupant`] for each slot whose occupant is being replaced.
    pub fn reset_interactive_subtrees(&mut self, roots: impl IntoIterator<Item = NodeId>) {
        let roots: SmallVec<[_; 8]> = roots
            .into_iter()
            .filter(|&id| self.kind(id).is_some())
            .collect();
        if !roots.is_empty() {
            self.on_lifecycle_transition(Transition::SubtreesRecycled(&roots));
        }
    }

    pub(crate) fn retire_subtrees(&mut self, roots: &[NodeId], recycle: bool) {
        let mut pending: SmallVec<[_; 8]> = SmallVec::from_slice(roots);
        let mut reset = FxHashSet::default();
        loop {
            while let Some(id) = pending.pop() {
                if reset.insert(id) {
                    pending.extend_from_slice(self.children(id));
                }
            }
            pending.extend(self.layers.open.iter().filter_map(|entry| {
                let layer = entry.layer;
                let opener_bound = !Self::layer_survives_opener_removal(layer);
                ([
                    opener_bound.then_some(layer.anchor).flatten(),
                    opener_bound.then(|| layer.placement_anchor()).flatten(),
                    self.portal_anchor_target(layer.root),
                    self.scope_layer_parent(layer.root),
                    opener_bound
                        .then(|| {
                            self.stored_layer_opener(entry.layer.root)
                                .map(|opener| opener.node)
                        })
                        .flatten(),
                ]
                .into_iter()
                .flatten()
                .any(|node| reset.contains(&node))
                    && !reset.contains(&layer.root))
                .then_some(layer.root)
            }));
            if pending.is_empty() {
                break;
            }
        }
        // Detach retired openers/anchors from surviving unanchored modals so no dangling IDs remain.
        let mut detach_openers = SmallVec::<[NodeId; 2]>::new();
        for entry in &mut self.layers.open {
            if reset.contains(&entry.layer.root)
                || !Self::layer_survives_opener_removal(entry.layer)
            {
                continue;
            }
            if entry.layer.anchor.is_some_and(|node| reset.contains(&node)) {
                entry.layer.anchor = None;
            }
            detach_openers.push(entry.layer.root);
        }
        for root in detach_openers {
            if self
                .stored_layer_opener(root)
                .is_some_and(|opener| reset.contains(&opener.node))
            {
                self.scope_tree.clear_presentation_opener(root);
            }
        }
        let focused: SmallVec<[_; 1]> = self
            .focused_seats()
            .filter(|(_, id)| reset.contains(id))
            .map(|(seat, id)| {
                (
                    seat,
                    id,
                    self.focus_surface(seat)
                        .unwrap_or_else(|| self.interaction_root(id)),
                )
            })
            .collect();
        for &id in &reset {
            let _ = self.cancel_text_editing(id);
            if recycle {
                self.cancel_path_edits(id);
                self.retire_active_descendant(id);
                self.reset_scroll(id);
            }
        }
        if recycle {
            self.cancel_transfers_over(&reset);
        }
        let recoveries =
            self.close_layers_where(None, LayerClose::Cancel, |_, id| reset.contains(&id));
        for &(seat, _, _) in &focused {
            if self
                .focused_for_seat(seat)
                .is_some_and(|id| reset.contains(&id))
            {
                self.clear_focus_for_seat(seat);
            }
        }
        for &root in roots {
            if recycle {
                self.invalidate_command_scope(root);
            }
            self.retire_node_input(root);
        }
        if recycle {
            self.retire_recycled_output(&reset);
        }
        self.restore_layer_focus(recoveries, |_, id| !reset.contains(&id));
        for (seat, id, surface) in focused {
            if self.focused_for_seat(seat).is_some() {
                continue;
            }
            let unavailable = successors(Some(id), |&id| self.parent(id))
                .take_while(|id| reset.contains(id))
                .last()
                .unwrap_or(id);
            self.restore_focus(surface, seat, id, unavailable, |_, id| reset.contains(&id));
        }
    }
}

fn authored_within(tree: &UiTree, id: NodeId, root: NodeId) -> bool {
    successors(Some(id), |&node| tree.parent(node)).any(|node| node == root)
}

fn authored_within_links(
    links: &slotmap::SlotMap<NodeId, crate::tree::NodeLinks>,
    id: NodeId,
    root: NodeId,
) -> bool {
    successors(Some(id), |&node| links.get(node).and_then(|l| l.parent)).any(|node| node == root)
}
