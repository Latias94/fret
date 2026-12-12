mod mount_scope;
mod opening;
mod portal;
pub use mount_scope::MountTimer;
pub use opening::{
    FloatingSpec, OpenPresentation, OpeningId, PresentationDestination, PresentationSeat,
    PresentationSource, PresentationUpdate,
};
pub use portal::{
    DomainHit, DomainHitRegistration, PortalClip, PortalHost, PortalModal, PortalSpec,
};

use crate::EventKind;
use std::{iter::successors, sync::Arc};

use fret_render::Color;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use super::focus::FocusAddress;
use super::placement::PlacementMeasurement;
use super::scope::{ScopeExtent, ScopeKind};
use super::{FocusCause, Placement, PlacementSize, PlacementStatus, PlacementTarget};
use crate::{
    AttrChannel, ChangeSource, CommandContext, CommitPolicy, CueTrigger, DirtyFlags, EditMode,
    EditPhase, NodeId, OccupantId, OverlayHostScope, PseudoState, SeatId, SeatStamp, TreeError,
    UiTree, UiValue, ValueEdit, WriteBinding,
    layout::Display,
    lifecycle::{LayerClose, Transition},
    observe::InvalidationCause,
    semantics::SemanticsFlags as F,
    tree::release_column,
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
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    /// Controls visual retention of descendant layers during normal retirement.
    pub enum ChildExitPolicy {
        /// Run configured child exits and let running child exits finish.
        #[default]
        RetainAnimated,
        /// Close descendants synchronously, including those already exiting.
        Immediate,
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
        /// Visual retention policy for this layer's descendants on normal retirement.
        pub child_exit_policy: ChildExitPolicy,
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
        /// Requires a receipt when focus leaves a controller-owned opening.
        pub focus_outside_requires_receipt: bool,
        /// Waits for a dismissal receipt before closing a non-modal overlay.
        pub managed_dismissal: bool,
        /// Optional owner of the authored `open` binding for direct dismissal receipts.
        pub dismiss_open_target: Option<NodeId>,
        /// Lets an outside dismissal also reach eligible content below the layer when routing permits it.
        pub click_through_dismiss: bool,
        /// Optional first focus target within a popover, menu, or modal.
        pub initial_focus: Option<NodeId>,
        /// Searches for the authored autofocus target when opening or settling this layer.
        pub auto_focus: bool,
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
        revision: u64,
        serial: u64,
    }
    #[derive(Default)]
    /// Retained registry and paint order of layers across a tree's surfaces.
    pub struct LayerStack {
        // Persistent layers follow overlays in paint order.
        open: Vec<OpenLayer>,
        open_indices: FxHashMap<NodeId, usize>,
        mounts: FxHashMap<NodeId, mount_scope::MountScope>,
        // Closed layers retain their routing boundary until removal.
        pub(super) roots: FxHashMap<NodeId, Option<NodeId>>,
        by_surface: FxHashMap<NodeId, SmallVec<[NodeId; 2]>>,
        portals: FxHashMap<NodeId, portal::Presentation>,
        pub(super) declarative_portals: FxHashMap<NodeId, portal::DeclarativePortal>,
        world_overlay_hosts: FxHashSet<NodeId>,
        links: FxHashMap<NodeId, LayerLinks>,
        pub(super) outside_exempt: FxHashSet<NodeId>,
        dismiss_attempts: Vec<DismissAttempt>,
        pub(super) next_command_openers: FxHashMap<NodeId, (OccupantId, Arc<CommandContext>)>,
    }
}

#[derive(Debug)]
struct LayerLinks {
    open_child_layers: usize,
    active_descendant_lock: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DismissOpenBinding {
    occupant: OccupantId,
    mount: Option<NodeId>,
    binding: WriteBinding,
    generation: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct DismissOpenBindings {
    target: Option<DismissOpenBinding>,
    settled_root: Option<DismissOpenBinding>,
}

#[derive(Debug)]
pub(super) struct OpenLayer {
    pub(super) layer: Layer,
    pub(super) surface: NodeId,
    return_focus: SmallVec<[ReturnFocus; 1]>,
    menu_group: NodeId,
    dismiss_attempt: Option<DismissAttempt>,
    dismiss_open_bindings: DismissOpenBindings,
    dismissal_revision: u64,
    exit_editing: LayerClose,
    command_seat: Option<SeatId>,
    command_openings: SmallVec<[(SeatId, Arc<CommandContext>); 1]>,
    seat: Option<SeatStamp>,
    command_opener: Option<Arc<CommandContext>>,
    pub(super) floating: Option<FloatingSpec>,
    pub(super) measurement: Option<PlacementMeasurement>,
    pub(super) placement: PlacementStatus,
    pub(super) available_size: Option<[f32; 2]>,
}

#[derive(Debug, Clone)]
struct ReturnFocus {
    seat: SeatId,
    surface: Option<OccupantId>,
    target: Option<FocusAddress>,
    opener: Option<FocusAddress>,
    prefer_opener: bool,
    switched_idle_surface: bool,
}

impl ReturnFocus {
    fn live_target(&self, tree: &UiTree) -> Option<NodeId> {
        self.target.as_ref()?.live_node(tree)
    }

    fn preferred_opener(&self, tree: &UiTree) -> Option<NodeId> {
        let address = self.opener.as_ref().filter(|_| self.prefer_opener)?;
        address.live_node(tree)
    }

    fn idle_in(&self, tree: &UiTree, surface: NodeId, blocking_globally: bool) -> bool {
        (blocking_globally || self.switched_idle_surface)
            && tree.focused_for_seat(self.seat).is_none()
            && tree.focus_surface(self.seat) == Some(surface)
    }
}

#[derive(Debug, Clone)]
struct LayerRecovery {
    fallback_surface: NodeId,
    focus: ReturnFocus,
    scope_return: Option<NodeId>,
    restore_idle_surface: bool,
}

type LayerRecoveries = SmallVec<[LayerRecovery; 1]>;

#[derive(Clone, Copy)]
enum ClosePhase {
    Immediate,
    Retire { root: NodeId, retain_root: bool },
    Complete(NodeId),
    Reopen(NodeId),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExitPresentation {
    Close,
    Start,
    Keep,
    Inherit,
}

impl Layer {
    /// Creates a layer with kind-specific input occlusion and opt-in dismissal and placement.
    pub fn new(root: NodeId, kind: LayerKind) -> Self {
        Self {
            root,
            kind,
            anchor: None,
            parent_layer: None,
            child_exit_policy: ChildExitPolicy::default(),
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
            focus_outside_requires_receipt: true,
            managed_dismissal: false,
            dismiss_open_target: None,
            click_through_dismiss: false,
            initial_focus: None,
            auto_focus: true,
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
    pub(crate) fn release_heap_columns(
        mut self,
        record: &mut dyn FnMut(&'static str, &mut dyn FnMut()),
    ) {
        release_column(
            record,
            "layers.open_indices",
            std::mem::take(&mut self.open_indices),
        );
        release_column(record, "layers", self);
    }

    fn open_index(&self, root: NodeId) -> Option<usize> {
        #[cfg(test)]
        OPEN_INDEX_LOOKUPS.with(|count| count.set(count.get() + 1));
        self.open_indices.get(&root).copied()
    }

    fn insert_open_layer(&mut self, entry: OpenLayer) {
        let rank = entry.layer.kind.paint_rank();
        let index = self
            .open
            .partition_point(|entry| entry.layer.kind.paint_rank() <= rank);
        self.open.insert(index, entry);
        self.reindex_open_layers(index);
    }

    fn remove_open_layer(&mut self, index: usize) -> OpenLayer {
        let entry = self.open.remove(index);
        self.open_indices.remove(&entry.layer.root);
        self.reindex_open_layers(index);
        entry
    }

    fn reindex_open_layers(&mut self, start: usize) {
        for (index, entry) in self.open.iter().enumerate().skip(start) {
            self.open_indices.insert(entry.layer.root, index);
        }
    }

    pub(crate) fn is_placement_hidden(&self, root: NodeId) -> bool {
        self.open_layer(root).is_some_and(|entry| {
            entry.placement == PlacementStatus::Hidden
                || entry.layer.kind != LayerKind::Modal
                    && entry.placement == PlacementStatus::Unprojectable
        })
    }

    accessors! {
        pub(crate) fn len(&self) -> usize = self.open.len();
        pub(super) fn entries(&self) -> impl Iterator<Item = &OpenLayer> + '_ = self.open.iter();
        pub(super) fn open_layer(&self, root: NodeId) -> Option<&OpenLayer> = self.open.get(self.open_index(root)?);
        pub(super) fn return_target(&self, tree: &UiTree, root: NodeId, seat: SeatId) -> Option<NodeId> =
            self.open_layer(root)?.return_focus.iter().find(|focus| focus.seat == seat)?.live_target(tree);
        pub(super) fn open_layer_mut(&mut self, root: NodeId) -> Option<&mut OpenLayer> = {
            let index = self.open_index(root)?;
            self.open.get_mut(index)
        };
        pub(crate) fn layer(&self, root: NodeId) -> Option<Layer> = self.open_layer(root).map(|entry| entry.layer);
        pub(crate) fn menu_group(&self, root: NodeId) -> Option<NodeId> = {
            let entry = self.open_layer(root)?;
            (entry.layer.kind == LayerKind::Menu).then_some(entry.menu_group)
        };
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
            self.is_closed(root) || self.is_positioned(root);
        pub(crate) fn is_positioned(&self, root: NodeId) -> bool = self.portals.contains_key(&root)
            || self.open_layer(root).is_some_and(|entry| entry.layer.position().is_some() || entry.floating.is_some());
        pub(super) fn entry_is_positioned(&self, entry: &OpenLayer) -> bool =
            entry.floating.is_some() || entry.layer.position().is_some() || self.portals.contains_key(&entry.layer.root);
        pub(crate) fn overlay_panel(&self, root: NodeId) -> Option<NodeId> = {
            let portal = self.portals.get(&root)?;
            portal.overlay.then_some(portal.host.panel())
        };
        /// Returns the last painted transient overlay on a surface among popovers, hover cards,
        /// menus, and modals.
        pub fn top_overlay(&self, surface: NodeId) -> Option<Layer> = self.overlay(surface, |_| true);
        fn overlay(&self, surface: NodeId, matches: impl Fn(Layer) -> bool) -> Option<Layer> =
            self.paint_order_in(surface).rfind(|l| l.kind.paint_rank() == 0 && matches(*l));
    }
}

#[cfg(test)]
thread_local! {
    static OPEN_INDEX_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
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
                layer.with(|layer| {
                    if let Some(anchor) = self.geometric_anchor(layer.root) {
                        layer.placement_target = Some(PlacementTarget::Anchor(anchor));
                    }
                }),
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
            link.open_child_layers = link.open_child_layers.saturating_sub(1);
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
        if self.scope_tree.mark_presentation_exiting(root) {
            self.revoke_layer_dismissal(root, crate::tree::next_identity());
            if let Some(parent) = self.scope_layer_parent(root) {
                self.update_open_child_count(parent, false);
            }
            self.revalidate_menu_group_dismissal(root);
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
                && self.layer_interaction_is_live(layer.root))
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

    pub(crate) fn cancel_opening(
        &self,
        surface: NodeId,
        seat: SeatId,
        target: Option<NodeId>,
    ) -> Option<Layer> {
        let modal = target
            .and_then(|node| self.active_modal_for(surface, node))
            .or_else(|| self.active_modal(surface));
        let eligible = |layer: &Layer| {
            self.layer_matches_mount(*layer, target)
                && modal.is_none_or(|modal| self.scope_contains(modal.root, layer.root))
                && (layer.kind == LayerKind::Modal
                    || layer.occlude
                    || self
                        .presentation_seat(layer.root)
                        .is_none_or(|owner| owner.seat == seat))
        };
        let layers = || self.dismissal_layers(surface).filter(eligible);
        layers()
            .rfind(|layer| {
                layer.kind.paint_rank() == 0
                    && (target.is_none_or(|node| self.layer_focus_contains(*layer, node))
                        || layer.kind == LayerKind::Modal
                        || layer.occlude
                        || self.presentation_seat(layer.root).is_none()
                            && self.layer_logical_opener(layer.root).is_none())
            })
            .or_else(|| {
                layers().rfind(|layer| {
                    self.layer_dismisses(*layer, DismissReason::Escape)
                        && (layer.kind.paint_rank() > 0
                            || self.presentation_seat(layer.root).is_none())
                })
            })
    }

    /// Supplies the opener for the next presentation of a retained layer, including authored layers.
    pub fn set_next_layer_command_context(
        &mut self,
        root: NodeId,
        opener: Arc<CommandContext>,
    ) -> bool {
        let Some(target) = self.occupant_id(root) else {
            return false;
        };
        if opener.surface_origin().tree != self.id()
            || !opener.is_valid_in(self)
            || self.is_within(opener.target(), root)
        {
            return false;
        }
        self.layers
            .next_command_openers
            .insert(root, (target, opener));
        true
    }

    /// Peeks the queued command opener for this layer root without consuming it.
    pub fn peek_next_layer_command_context(&self, root: NodeId) -> Option<&Arc<CommandContext>> {
        let (target, opener) = self.layers.next_command_openers.get(&root)?;
        (self.occupant_id(root) == Some(*target)
            && target.is_live_in(self)
            && opener.surface_origin().tree == self.id()
            && opener.is_valid_in(self)
            && !self.is_within(opener.target(), root))
        .then_some(opener)
    }

    /// Discards the queued command opener for this layer root, if present.
    pub fn clear_next_command_opener(&mut self, root: NodeId) -> bool {
        self.layers.next_command_openers.remove(&root).is_some()
    }

    pub(crate) fn prune_retired_command_opener(&mut self, root: NodeId) {
        if self
            .layers
            .next_command_openers
            .get(&root)
            .is_some_and(|(target, _)| !target.is_live_in(self))
        {
            self.clear_next_command_opener(root);
        }
    }

    /// Retries autofocus after an authored popover's newly revealed bindings have settled.
    /// Only seats still on the opening focus are eligible.
    pub fn settle_popover_autofocus(&mut self, root: NodeId) {
        let Some(entry) = self.layers.open_layer(root) else {
            return;
        };
        let surface = entry.surface;
        if !entry.layer.kind.is_popover()
            || !entry.layer.auto_focus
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
                let opening_surface = if focus.target.is_none()
                    && entry.seat.is_some_and(|owner| owner.seat == focus.seat)
                    && self.is_available(surface)
                {
                    Some(surface)
                } else {
                    focus.surface.map(|surface| surface.node)
                };
                (matches && self.focus_surface(focus.seat) == opening_surface).then_some(focus.seat)
            })
            .collect();
        for seat in seats {
            if let Some(id) = self.autofocus_in(surface, root, seat) {
                self.focus_in(surface, seat, Some(id), FocusCause::Restored);
            }
        }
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
        if self.can_start_exit_motion(root) {
            self.start_exit_for_seat(root, source, seat) || self.finish_layer_exit(root)
        } else {
            self.with_cue_origin((source, seat), |tree| tree.retire_layer_branch(root, false));
            self.reconcile_active_pointer_hover();
            true
        }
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

    pub(super) fn close_layer_with(&mut self, root: NodeId, editing: LayerClose) -> bool {
        self.close_layer_internal(root, editing, ClosePhase::Immediate)
    }

    pub(super) fn finish_layer_exit(&mut self, root: NodeId) -> bool {
        self.close_layer_internal(root, LayerClose::Blur, ClosePhase::Complete(root))
    }

    fn close_layer_internal(
        &mut self,
        root: NodeId,
        editing: LayerClose,
        phase: ClosePhase,
    ) -> bool {
        if !self.layers.contains(root) {
            return false;
        }
        let recoveries = self.close_layer_set(
            self.layers_to_close(|_, id| id == root),
            editing,
            phase,
            None,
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
        phase: ClosePhase,
        keep_visible: bool,
    ) {
        let root = self.layers.open[index].layer.root;
        let surface = self.layers.open[index].surface;
        let blocking =
            self.layer_is_blocking(surface, root, matches!(phase, ClosePhase::Retire { .. }));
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
                let idle_in_scope = self.layers.open[index].return_focus.iter().any(|focus| {
                    focus.seat == seat
                        && focus.idle_in(
                            self,
                            surface,
                            blocking && self.layer_local_extent(root).is_none(),
                        )
                });
                (focused.is_some() || idle_in_scope).then(|| {
                    let target = self
                        .scope_return_targets(focused.unwrap_or(root), root)
                        .find(|&target| !self.is_within(target, root));
                    (seat, target, idle_in_scope)
                })
            })
            .collect();
        let presentation_parent = self.state_parent(root);
        let positioned = self.layers.is_positioned(root);
        self.request_placement_refresh(surface);
        let OpenLayer {
            layer,
            return_focus,
            available_size,
            menu_group,
            ..
        } = self.layers.remove_open_layer(index);
        self.layers.portals.remove(&root);
        if let Some(scope) = self
            .layer_mount(root)
            .and_then(|owner| self.layers.mounts.get_mut(&owner))
        {
            scope.overlays -= 1;
        }
        self.layers.roots.insert(root, None);
        if available_size.is_some() {
            self.publish_placement_metrics_change(surface);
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
        if positioned {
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
                    switched_idle_surface: false,
                })
        };
        let displaced = |tree: &Self, focus: &ReturnFocus| {
            [
                focus.live_target(tree),
                focus.opener.as_ref().map(|address| address.node),
                focus.surface.map(|surface| surface.node),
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
            preserve_motion: matches!(phase, ClosePhase::Reopen(id) if id == root),
        });
        self.forget_frozen_layer(root);
        self.mark_layer_retiring(root);
        self.scope_tree.park_presentation(root);
        self.layers.links.remove(&root);
        if layer.kind == LayerKind::Menu && menu_group != root {
            self.revalidate_layer_dismissal(menu_group);
        }
        for (seat, scope_return, idle_in_scope) in affected {
            let focus = return_to(seat);
            let recovery = LayerRecovery {
                fallback_surface: surface,
                restore_idle_surface: idle_in_scope && focus.switched_idle_surface,
                focus,
                scope_return,
            };
            if let Some(previous) = recoveries.iter_mut().find(|old| old.focus.seat == seat) {
                *previous = recovery;
            } else {
                recoveries.push(recovery);
            }
        }
        self.layers_changed(root);
        if layer.hide_on_close && !keep_visible {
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
            let prior_surface = surface
                .filter(|surface| surface.is_live_in(self) && allowed(self, surface.node))
                .map(|surface| surface.node);
            if recovery.restore_idle_surface
                && self.focused_for_seat(seat).is_none()
                && self.focus_surface(seat) == Some(fallback)
            {
                self.restore_idle_seat_surface(seat, prior_surface);
                continue;
            }
            if preferred.is_some()
                && self.try_restore_focus_address(fallback, seat, preferred, &[], &allowed)
            {
                continue;
            }
            if self.try_restore_focus_address(fallback, seat, recovery.scope_return, &[], &allowed)
            {
                continue;
            }
            let surface = prior_surface.unwrap_or(fallback);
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
            } else if let Some(surface) = prior_surface {
                self.note_seat_surface(surface, seat);
            }
        }
    }

    pub(crate) fn reconcile_unprojectable_focus(&mut self) {
        if self.layers.open.is_empty() {
            return;
        }
        let focused: SmallVec<[_; 1]> = self
            .focused_seats()
            .filter_map(|(seat, node)| {
                let root = self.routed_root(node);
                self.layers
                    .is_placement_hidden(root)
                    .then_some((seat, node, root))
            })
            .collect();
        for (seat, node, root) in focused {
            let Some(entry) = self.layers.open_layer(root) else {
                continue;
            };
            let surface = entry.surface;
            let recovery = entry
                .return_focus
                .iter()
                .find(|focus| focus.seat == seat)
                .map(|focus| LayerRecovery {
                    fallback_surface: surface,
                    focus: focus.clone(),
                    scope_return: self
                        .scope_return_targets(node, root)
                        .find(|&target| !self.is_within(target, root)),
                    restore_idle_surface: false,
                });
            self.cancel_text_session_owned_by(node, seat);
            if let Some(recovery) = recovery {
                self.focus_in(surface, seat, None, FocusCause::Restored);
                self.restore_layer_focus(smallvec::smallvec![recovery], |tree, node| {
                    !tree.is_within(node, root)
                });
            } else {
                self.restore_focus(surface, seat, node, root, |_, _| false);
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
                self.close_layers_where(LayerClose::Cancel, |_, id| moved.contains(&id));
            self.restore_layer_focus(recoveries, |tree, id| !inside(tree, id));
        }
    }
    pub(crate) fn close_layers_in(&mut self, root: NodeId) {
        let inside = |tree: &Self, id| authored_within(tree, id, root);
        let recoveries = self.close_layers_where(LayerClose::Cancel, inside);
        self.detach_unbound_modal_openers(root);
        self.restore_layer_focus(recoveries, |tree, id| !inside(tree, id));
    }

    pub(crate) fn retire_layer_branch(&mut self, root: NodeId, retain_root: bool) {
        let closing = self.layers_to_close(|tree, id| authored_within(tree, id, root));
        let editing = self.layer_exit_editing(root);
        let recoveries = self.close_layer_set(
            closing,
            editing,
            ClosePhase::Retire { root, retain_root },
            None,
        );
        self.detach_unbound_modal_openers(root);
        self.restore_layer_focus(recoveries, |tree, id| !authored_within(tree, id, root));
    }

    fn detach_unbound_modal_openers(&mut self, root: NodeId) {
        let mut detach_openers = SmallVec::<[NodeId; 2]>::new();
        for entry in &mut self.layers.open {
            if !Self::layer_survives_opener_removal(entry) {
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
                .is_some_and(|opener| authored_within(self, opener.node, root))
            {
                self.scope_tree.clear_presentation_opener(layer_root);
            }
        }
    }

    fn retire_layer_authority(&mut self, root: NodeId, recoveries: &mut LayerRecoveries) {
        let Some(entry) = self.layers.open_layer(root) else {
            return;
        };
        let surface = entry.surface;
        let blocking = self.layer_is_blocking(surface, root, true);
        for focus in &entry.return_focus {
            let focused = self.focused_in(root, focus.seat);
            let idle = focus.idle_in(
                self,
                surface,
                blocking && self.layer_local_extent(root).is_none(),
            );
            if let Some(recovery) = recoveries.iter_mut().find(|r| r.focus.seat == focus.seat) {
                let previous_in_branch = [
                    recovery.focus.live_target(self),
                    recovery.focus.opener.as_ref().map(|opener| opener.node),
                ]
                .into_iter()
                .flatten()
                .any(|id| self.is_within(id, root));
                if previous_in_branch || idle || focused.is_some() {
                    recovery.fallback_surface = surface;
                    recovery.focus = focus.clone();
                    recovery.scope_return = recovery
                        .scope_return
                        .filter(|&target| !self.is_within(target, root));
                }
            } else if idle || focused.is_some() {
                recoveries.push(LayerRecovery {
                    fallback_surface: surface,
                    focus: focus.clone(),
                    restore_idle_surface: idle && focus.switched_idle_surface,
                    scope_return: self
                        .scope_return_targets(focused.unwrap_or(root), root)
                        .find(|&target| !self.is_within(target, root)),
                });
            }
        }
        if blocking {
            self.cancel_key_chord_in_route(self.layer_local_extent(root).unwrap_or(surface));
        }
        self.retire_layer_routes(root, surface, LayerClose::Cancel);
    }

    pub(crate) fn outside_dismissal_layer(
        &self,
        surface: NodeId,
        hit: Option<NodeId>,
        shield: Option<NodeId>,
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
        let local_shield = shield.filter(|&shield| self.layer_local_extent(shield).is_some());
        let panel_modal = self.portal_modal_at(surface, point, hit.or(local_shield));
        let target = panel_modal
            .and_then(|layer| self.portal_modal_panel(layer.root))
            .or(local_shield.filter(|_| hit.is_none()))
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
                || !self.layer_interaction_is_live(layer.root)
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
        if layer.needs_dismiss_receipt()
            && (reason != DismissReason::FocusOutside || layer.focus_outside_requires_receipt)
        {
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
        self.revalidate_layer_dismissal(layer.root);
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
                revision: entry.dismissal_revision,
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
            .and_then(|entry| entry.dismiss_attempt)
            .is_some_and(|attempt| self.is_current_dismiss_attempt(attempt))
    }

    pub(crate) fn has_dismiss_attempts(&self) -> bool {
        self.layers
            .dismiss_attempts
            .iter()
            .any(|&attempt| self.is_current_dismiss_attempt(attempt))
    }

    /// Delivers requests in input order while allowing the host to resolve each independently.
    pub fn drain_dismiss_attempts(&mut self) -> std::vec::Drain<'_, DismissAttempt> {
        self.prune_queued_dismiss_attempts();
        self.layers.dismiss_attempts.drain(..)
    }

    /// Takes the queued requests for layers managed by one controller runtime.
    pub fn take_matching_dismiss_attempts(
        &mut self,
        mut predicate: impl FnMut(DismissAttempt) -> bool,
    ) -> SmallVec<[DismissAttempt; 4]> {
        self.prune_queued_dismiss_attempts();
        self.layers
            .dismiss_attempts
            .extract_if(.., |attempt| predicate(*attempt))
            .collect()
    }

    fn layer_can_dismiss(&self, layer: Layer) -> bool {
        let eligibility = self.eligibility(layer.root);
        !layer.is_passive_menu()
            && self.layer_interaction_is_live(layer.root)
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
            self.revoke_layer_dismissal(root, revision);
            ancestor = self.scope_layer_parent(root);
        }
    }

    fn revoke_blocked_dismissals(&mut self, surface: NodeId) {
        let blocked: SmallVec<[_; 4]> = self
            .layers
            .open
            .iter()
            .filter_map(|entry| {
                (entry.surface == surface
                    && self.layer_dismissal_blocked(surface, entry.layer.root))
                .then_some(entry.layer.root)
            })
            .collect();
        for root in blocked {
            self.revoke_layer_dismissal(root, crate::tree::next_identity());
        }
    }

    pub(super) fn revoke_layer_dismissal(&mut self, root: NodeId, revision: u64) {
        if let Some(entry) = self.layers.open_layer_mut(root) {
            entry.dismissal_revision = revision;
            if let Some(attempt) = entry.dismiss_attempt.take() {
                self.layers
                    .dismiss_attempts
                    .retain(|queued| *queued != attempt);
            }
        }
        self.clear_layer_outside_presses(root);
    }

    fn revalidate_layer_dismissal(&mut self, root: NodeId) {
        if self
            .layers
            .open_layer(root)
            .and_then(|entry| entry.dismiss_attempt)
            .is_some_and(|attempt| !self.is_current_dismiss_attempt(attempt))
        {
            self.revoke_layer_dismissal(root, crate::tree::next_identity());
        }
    }

    fn revalidate_menu_group_dismissal(&mut self, member: NodeId) {
        if let Some(group) = self
            .layers
            .menu_group(member)
            .filter(|&group| group != member)
        {
            self.revalidate_layer_dismissal(group);
        }
    }

    fn prune_queued_dismiss_attempts(&mut self) {
        let mut queued = std::mem::take(&mut self.layers.dismiss_attempts);
        queued.retain(|&attempt| {
            if self.is_current_dismiss_attempt(attempt) {
                return true;
            }
            if self
                .layers
                .open_layer(attempt.root)
                .is_some_and(|entry| entry.dismiss_attempt == Some(attempt))
            {
                self.revoke_layer_dismissal(attempt.root, crate::tree::next_identity());
            }
            false
        });
        self.layers.dismiss_attempts = queued;
    }

    /// Stamps the user dismissal authority of a layer's opening.
    /// A modal that blocks this layer revokes its earlier dismissal requests.
    pub fn layer_dismissal_revision(&self, root: NodeId) -> Option<u64> {
        if !self.layer_interaction_is_live(root) {
            return None;
        }
        self.layers
            .open_layer(root)
            .map(|entry| entry.dismissal_revision)
    }

    /// Whether a modal currently prevents a user from dismissing this layer.
    pub fn layer_dismissal_blocked(&self, surface: NodeId, root: NodeId) -> bool {
        self.layers.layer(root).is_some_and(|layer| {
            let modal = self.active_modal_for(surface, root);
            let blocked_by_modal = if layer.kind == LayerKind::Modal {
                modal.is_none_or(|modal| modal.root != root)
            } else {
                modal.is_some_and(|modal| {
                    !self.layer_contains_hit(modal, root)
                        && self
                            .layers
                            .paint_order_in(surface)
                            .rev()
                            .find(|layer| layer.root == modal.root || layer.root == root)
                            .is_some_and(|layer| layer.root == modal.root)
                })
            };
            blocked_by_modal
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
                && entry.dismissal_revision == attempt.revision
                && layer.needs_dismiss_receipt()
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
            let binding = self.layers.open_layer(target.root).and_then(|entry| {
                let bindings = entry.dismiss_open_bindings;
                if port_settled
                    && target.root == layer.root
                    && target
                        .dismiss_open_target
                        .is_some_and(|owner| owner != target.root)
                {
                    bindings.settled_root
                } else {
                    bindings.target
                }
            });
            if let Some(binding) = binding.filter(|&binding| {
                self.dismiss_open_binding(binding.occupant, self.layer_mount(target.root))
                    == Some(binding)
            }) {
                let _ = self.edit_bound_value(
                    binding.occupant.node,
                    "open",
                    ValueEdit {
                        mode: EditMode::Absolute(UiValue::Bool(false)),
                        phase: EditPhase::Commit,
                        trigger: CommitPolicy::Change,
                        source_kind: source,
                    },
                );
            }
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

    fn dismiss_open_binding(
        &self,
        occupant: OccupantId,
        required_mount: Option<NodeId>,
    ) -> Option<DismissOpenBinding> {
        let mount = self.mount_scope(occupant.node);
        let (binding, generation) = self.open_binding_with_generation(occupant.node)?;
        (occupant.is_live_in(self)
            && self.interaction_mount_live(occupant.node)
            && required_mount.is_none_or(|owner| mount == Some(owner))
            && binding.commit == CommitPolicy::Change)
            .then_some(DismissOpenBinding {
                occupant,
                mount,
                binding,
                generation,
            })
    }

    pub(super) fn transfer_tooltip_seat(&mut self, root: NodeId, seat: crate::SeatStamp) {
        if let Some(entry) = self.layers.open_layer_mut(root)
            && entry.layer.kind == LayerKind::Tooltip
        {
            entry.seat = Some(seat);
            self.scope_tree.set_presentation_seat(root, Some(seat.seat));
        }
    }

    pub(crate) fn retire_seat_layers(&mut self, seat: SeatId) {
        self.layers
            .dismiss_attempts
            .retain(|attempt| attempt.seat != seat);
        self.layers
            .next_command_openers
            .retain(|_, (_, context)| context.seat() != seat);
        for entry in &mut self.layers.open {
            entry.return_focus.retain(|focus| focus.seat != seat);
            entry.command_openings.retain(|(owner, _)| *owner != seat);
            if entry.command_seat == Some(seat) {
                entry.command_seat = None;
            }
            if entry
                .command_opener
                .as_ref()
                .is_some_and(|opener| opener.seat() == seat)
            {
                entry.command_opener = None;
            }
            if entry.seat.is_some_and(|owner| owner.seat == seat)
                && !self.layers.portals.contains_key(&entry.layer.root)
                && self
                    .scope_tree
                    .presentation_scope(entry.layer.root)
                    .is_some_and(|scope| scope.scope_extent == ScopeExtent::SurfaceGlobal)
            {
                entry.seat = None;
                self.scope_tree.clear_presentation_seat(entry.layer.root);
            }
            if entry
                .dismiss_attempt
                .is_some_and(|attempt| attempt.seat == seat)
            {
                entry.dismiss_attempt = None;
            }
        }
        let recoveries = self.close_layers_where(LayerClose::Cancel, |tree, root| {
            tree.scope_tree
                .presentation_scope(root)
                .is_some_and(|scope| {
                    scope.opening_seat == Some(seat)
                        && (scope.scope_extent == ScopeExtent::LocalPanel
                            || tree.layers.portals.contains_key(&root))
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
                    && !self.has_pending_outside_press(layer.root)
                    && self
                        .presentation_seat(layer.root)
                        .is_none_or(|owner| owner.seat == seat)
                    && self.layer_focus_contains(*layer, old)
                    && new.is_none_or(|node| !self.layer_focus_contains(*layer, node))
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
        self.retire_detached_layers_matching(changed_subtree, |_, _| true);
    }

    pub(crate) fn retire_invalid_layer_sources(
        &mut self,
        includes: impl Fn(&Self, NodeId) -> bool,
    ) {
        if !self.layers.portals.is_empty() || !self.layers.world_overlay_hosts.is_empty() {
            self.retire_detached_layers_matching(None, includes);
        }
    }

    fn retire_detached_layers_matching(
        &mut self,
        changed_subtree: Option<NodeId>,
        includes: impl Fn(&Self, NodeId) -> bool,
    ) {
        let check_world_host = !self.layers.world_overlay_hosts.is_empty();
        let detached: SmallVec<[_; 4]> = self
            .layers
            .open
            .iter()
            .filter(|entry| {
                check_world_host
                    || changed_subtree.is_some() && entry.layer.hide_when_detached
                    || self.layers.portals.contains_key(&entry.layer.root)
            })
            .filter(|entry| includes(self, entry.surface))
            .filter(|entry| changed_subtree.is_some() || !self.layer_is_retiring(entry.layer.root))
            .filter(|entry| self.exit_snapshot_portal_space(entry.layer.root).is_none())
            .filter(|entry| {
                !self.open_layer_stays_in_overlay_host(entry.surface, entry.layer)
                    || !self.portal_entry_is_live(entry)
                    || changed_subtree.is_some() && self.layer_anchor_detached(entry, false)
            })
            .map(|entry| entry.layer.root)
            .collect();
        if !detached.is_empty() {
            let recoveries =
                self.close_layers_where(LayerClose::Cancel, |_, id| detached.contains(&id));
            self.restore_layer_focus(recoveries, |tree, id| {
                changed_subtree.is_none_or(|root| !tree.is_within(id, root))
            });
        }
    }

    fn layer_anchor_detached(&self, entry: &OpenLayer, check_visibility: bool) -> bool {
        let layer = entry.layer;
        let surface = entry.surface;
        if !layer.hide_when_detached
            || layer.kind == LayerKind::Modal && self.portal_parent(layer.root).is_some()
        {
            return false;
        }
        let dependencies = self.layers.entry_dependencies(entry, None);
        let anchor = dependencies.detach_anchor;
        let lost_anchor = anchor.is_some_and(|anchor| {
            if !check_visibility {
                return !self.anchor_presents_on(surface, anchor);
            }
            let anchor_root = self.routed_root(anchor);
            if self.layers.is_placement_hidden(anchor_root) {
                return true;
            }
            if dependencies.panel.is_some()
                && dependencies.anchor.is_some()
                && self.layers.overlay_panel(layer.root).is_none()
            {
                self.layer_geometry(layer.root)
                    .is_none_or(|geometry| geometry.reference_is_hidden())
            } else {
                self.visible_anchor_bounds(surface, anchor).is_none()
            }
        });
        lost_anchor
            || self.stored_layer_opener(layer.root).is_some_and(|opener| {
                !opener.is_live_in(self) || !self.anchor_presents_on(surface, opener.node)
            })
            || layer.anchor.is_some_and(|opener| {
                Some(opener) != anchor && !self.anchor_presents_on(surface, opener)
            })
    }

    pub(crate) fn retire_layer_with_detached_anchor(
        &mut self,
        root: NodeId,
        measuring: bool,
    ) -> bool {
        let Some(entry) = self.layers.open_layer(root) else {
            return false;
        };
        if !entry.layer.hide_when_detached || self.layer_is_retiring(root) {
            return false;
        }
        // Before the first layout, hover has no new anchor geometry to test.
        let visibility =
            measuring || entry.measurement.is_some() || !self.layers.entry_is_positioned(entry);
        if !self.layer_anchor_detached(entry, visibility) {
            return false;
        }
        let close = |tree: &mut Self| {
            let recoveries = tree.close_layers_where(LayerClose::Cancel, |_, id| id == root);
            tree.restore_layer_focus(recoveries, |_, _| true);
        };
        if self.placement_input_is_external(entry.surface) {
            close(self);
        } else {
            self.with_layout_feedback(close);
        }
        true
    }

    fn close_layers_where(
        &mut self,
        editing: LayerClose,
        matches: impl Fn(&Self, NodeId) -> bool,
    ) -> LayerRecoveries {
        self.close_layer_set(
            self.layers_to_close(matches),
            editing,
            ClosePhase::Immediate,
            None,
        )
    }

    fn layer_is_retiring(&self, root: NodeId) -> bool {
        self.scope_tree.presentation_is_exiting(root) || self.is_exiting_snapshot(root)
    }

    fn close_layer_set(
        &mut self,
        mut closing: SmallVec<[NodeId; 4]>,
        editing: LayerClose,
        phase: ClosePhase,
        keep_visible: Option<NodeId>,
    ) -> LayerRecoveries {
        self.with_layout_publication(|tree| {
            let mut recoveries = LayerRecoveries::new();
            closing.sort_unstable_by_key(|&root| tree.logical_layer_ancestors(root).count());
            if let ClosePhase::Retire { root, retain_root } = phase {
                tree.retire_layer_set(&closing, root, retain_root, editing, &mut recoveries);
                return recoveries;
            }
            for root in closing.into_iter().rev() {
                if matches!(phase, ClosePhase::Complete(completed) if completed != root)
                    && tree.scope_tree.presentation_is_exiting(root)
                {
                    continue;
                }
                let Some(index) = tree.layers.open_index(root) else {
                    continue;
                };
                if !matches!(phase, ClosePhase::Complete(completed) if completed == root) {
                    tree.invalidate_exit(root);
                }
                tree.close_layer_at(
                    index,
                    &mut recoveries,
                    editing,
                    phase,
                    keep_visible == Some(root),
                );
            }
            recoveries
        })
    }

    fn retire_layer_set(
        &mut self,
        closing: &[NodeId],
        branch: NodeId,
        retain_branch: bool,
        editing: LayerClose,
        recoveries: &mut LayerRecoveries,
    ) {
        let policy = self
            .layers
            .layer(branch)
            .map_or(ChildExitPolicy::default(), |layer| layer.child_exit_policy);
        let explicit = self.has_explicit_exit_snapshot(branch);
        let presentations: SmallVec<[_; 4]> = closing
            .iter()
            .rev()
            .map(|&root| {
                let presentation = if root == branch {
                    if retain_branch {
                        ExitPresentation::Keep
                    } else {
                        ExitPresentation::Close
                    }
                } else if policy == ChildExitPolicy::Immediate {
                    ExitPresentation::Close
                } else if self.scope_tree.presentation_is_exiting(root) {
                    ExitPresentation::Keep
                } else if self.can_start_exit_motion(root) {
                    ExitPresentation::Start
                } else if explicit && self.is_lexically_within(root, branch) {
                    // Existing explicit snapshots include their lexical paint, even a layer with no tracks.
                    ExitPresentation::Inherit
                } else {
                    ExitPresentation::Close
                };
                (root, presentation)
            })
            .collect();
        for &(root, presentation) in &presentations {
            if presentation == ExitPresentation::Start {
                if let Some(entry) = self.layers.open_layer_mut(root) {
                    entry.exit_editing = editing;
                }
                self.settle_layer_exit_edits(root);
                self.enter_layer_exit_state(root);
            }
            if presentation == ExitPresentation::Inherit {
                self.revoke_layer_dismissal(root, crate::tree::next_identity());
                self.revalidate_menu_group_dismissal(root);
            } else {
                self.mark_layer_retiring(root);
            }
        }
        // All openings have lost input authority. Settle the resulting focus once.
        let phase = ClosePhase::Retire {
            root: branch,
            retain_root: retain_branch,
        };
        let (source, seat) = self.cue_origin();
        for (root, presentation) in presentations {
            if matches!(
                presentation,
                ExitPresentation::Keep | ExitPresentation::Inherit
            ) || presentation == ExitPresentation::Start
                && self.start_exit_motion(root, source, seat)
            {
                self.retire_layer_authority(root, recoveries);
            } else if let Some(index) = self.layers.open_index(root) {
                if presentation != ExitPresentation::Start {
                    self.invalidate_exit(root);
                }
                self.close_layer_at(index, recoveries, editing, phase, false);
            }
        }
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
        self.layers_to_close(|_, id| id == root)
    }

    fn layer_survives_opener_removal(entry: &OpenLayer) -> bool {
        let layer = entry.layer;
        layer.kind == LayerKind::Modal
            && !layer.hide_when_detached
            && matches!(
                entry
                    .floating
                    .map(|spec| spec.target)
                    .or(layer.placement_target),
                Some(
                    PlacementTarget::ViewportCenter
                        | PlacementTarget::ViewportTop(_)
                        | PlacementTarget::Point(_)
                        | PlacementTarget::Rect(_)
                )
            )
    }

    fn layers_to_close(&self, matches: impl Fn(&Self, NodeId) -> bool) -> SmallVec<[NodeId; 4]> {
        let mut closing = SmallVec::<[NodeId; 4]>::new();
        loop {
            let count = closing.len();
            for entry in &self.layers.open {
                let opener_bound = !Self::layer_survives_opener_removal(entry);
                if !closing.contains(&entry.layer.root)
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
                        self.geometric_anchor(entry.layer.root),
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
                let opener_bound = !Self::layer_survives_opener_removal(entry);
                ([
                    opener_bound.then_some(layer.anchor).flatten(),
                    opener_bound.then(|| layer.placement_anchor()).flatten(),
                    self.geometric_anchor(layer.root),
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
            if reset.contains(&entry.layer.root) || !Self::layer_survives_opener_removal(entry) {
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
        let recoveries = self.close_layers_where(LayerClose::Cancel, |_, id| reset.contains(&id));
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
    tree.is_lexically_within(id, root)
}

fn authored_within_links(
    links: &slotmap::SlotMap<NodeId, crate::tree::NodeLinks>,
    id: NodeId,
    root: NodeId,
) -> bool {
    successors(Some(id), |&node| links.get(node).and_then(|l| l.parent)).any(|node| node == root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        NodeKind, NodeStyle,
        layout::{LayoutPass, Length, RootSizing, ViewportMetrics},
    };
    use fret_render::Rect;

    #[test]
    fn dirty_overlay_passes_use_linear_index_lookups_and_allocate_nothing() {
        let lookups = [50, 100].map(|count| {
            let mut tree = UiTree::new();
            let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
            let style = NodeStyle::default().with(|style| {
                style.width = Length::Px(20.0);
                style.height = Length::Px(10.0);
            });
            let moving = tree
                .spawn_child(surface, NodeKind::Box, style.clone())
                .unwrap();
            let still = tree
                .spawn_child(surface, NodeKind::Box, style.clone())
                .unwrap();
            let popups: Vec<_> = (0..count)
                .map(|index| {
                    let root = tree.spawn(NodeKind::Box, style.clone());
                    let anchor = if index == 0 { moving } else { still };
                    tree.open_layer(
                        surface,
                        Layer::new(root, LayerKind::Persistent).with(|layer| {
                            layer.placement_target = Some(PlacementTarget::Anchor(anchor));
                        }),
                    )
                    .unwrap();
                    root
                })
                .collect();
            // Inserting and removing a lower paint rank shifts every persistent layer.
            let front = tree.spawn(NodeKind::Box, style);
            tree.open_layer(surface, Layer::new(front, LayerKind::Popover))
                .unwrap();
            assert_eq!(tree.layers.open_index(front), Some(0));
            assert_eq!(tree.layers.open_index(popups[0]), Some(1));
            assert!(tree.retire_layer(front));
            assert_eq!(tree.layers.open_index(front), None);
            for (index, &root) in popups.iter().enumerate() {
                assert_eq!(tree.layers.open_index(root), Some(index));
            }
            let pass = || {
                LayoutPass::new(ViewportMetrics::new([240.0, 180.0]))
                    .for_root(surface, RootSizing::Surface)
            };
            tree.layout(pass());
            let fixed = tree.layer_placement(popups[1]).unwrap();
            let frame = |tree: &mut UiTree, x| {
                tree.set_bounds(moving, Rect::new(x, 20.0, 20.0, 10.0));
                tree.layout(pass());
                tree.clear_dirty();
            };
            for x in [30.0, 42.0, 30.0, 42.0] {
                frame(&mut tree, x);
            }
            tree.track_layout_solves(true);
            OPEN_INDEX_LOOKUPS.set(0);
            let allocations = allocation_counter::measure(|| {
                for _ in 0..8 {
                    frame(&mut tree, 42.0);
                    frame(&mut tree, 30.0);
                }
            });
            let lookups = OPEN_INDEX_LOOKUPS.get();
            assert_eq!(tree.layout_solve_count(), 0);
            assert_eq!(
                tree.layer_placement(popups[0]).unwrap().bounds,
                Rect::new(30.0, 30.0, 20.0, 10.0)
            );
            assert!(
                popups[1..]
                    .iter()
                    .all(|&root| tree.layer_placement(root) == Some(fixed))
            );
            assert_eq!((allocations.count_total, allocations.bytes_total), (0, 0));
            assert!(
                lookups >= count * 16,
                "{lookups} lookups for {count} layers over 16 frames"
            );
            lookups
        });
        assert!(lookups[1] <= 2 * lookups[0], "{lookups:?}");
        println!("50 and 100 layers over 16 dirty frames: {lookups:?} indexed lookups");
    }
}
