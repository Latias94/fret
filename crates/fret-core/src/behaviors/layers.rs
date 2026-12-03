use crate::EventKind;
use std::{iter::successors, sync::Arc};

use fret_render::Color;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use super::placement::PlacementConstraints;
use super::{FocusCause, Interaction, PlacedLayer, Placement, PlacementSize, PlacementTarget};
use crate::{
    AttrChannel, ChangeSource, CommandContext, CueTrigger, DirtyFlags, EditMode, EditPhase, NodeId,
    PseudoState, SeatId, TreeError, UiTree, UiValue, ValueEdit,
    layout::Display,
    lifecycle::{LayerClose, Transition},
    observe::InvalidationCause,
    semantics::SemanticsFlags as F,
    tree::{accessors, next_identity, records},
};

records! {
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum LayerKind { Persistent, Popover, HoverCard, Menu, Modal, Tooltip, }
    #[derive(Clone, Copy, PartialEq)]
    #[non_exhaustive]
    pub struct Layer {
        pub root: NodeId, pub kind: LayerKind, pub anchor: Option<NodeId>,
        pub parent_layer: Option<NodeId>, pub placement: Option<Placement>,
        pub placement_target: Option<PlacementTarget>, pub placement_size: PlacementSize,
        pub hide_when_detached: bool, pub occlude: bool,
        /// Preserves anchor hover while the pointer travels toward this anchored layer.
        pub safe_corridor: bool,
        pub scrim_color: Color, pub backdrop_blur: f32,
        pub dismiss_on_escape: bool, pub dismiss_on_backdrop: bool, pub dismiss_on_blur: bool,
        /// Waits for a dismissal receipt before closing a non-modal overlay.
        pub managed_dismissal: bool,
        pub click_through_dismiss: bool,
        /// Optional first focus target within a popover, menu, or modal.
        pub initial_focus: Option<NodeId>,
        /// For modals, focus the supplied target directly and fall back to the modal root.
        pub initial_focus_or_root: bool,
        pub block_shortcuts: bool, pub hide_on_close: bool,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum DismissReason { Backdrop, Escape, Blur }
    #[derive(Clone, Copy, PartialEq, Eq)]
    /// A host decision requested by a layer. Each request can be resolved once.
    pub struct DismissAttempt {
        pub root: NodeId, pub surface: NodeId, pub seat: SeatId, pub reason: DismissReason,
        pub source: ChangeSource, serial: u64,
    }
    #[derive(Default)]
    pub struct LayerStack {
        // Persistent layers follow overlays in paint order.
        open: Vec<OpenLayer>,
        // Closed layers retain their routing boundary until removal.
        pub(super) roots: FxHashMap<NodeId, Option<NodeId>>,
        by_surface: FxHashMap<NodeId, SmallVec<[NodeId; 2]>>,
        dismiss_attempts: Vec<DismissAttempt>,
        pub(super) next_command_openers: FxHashMap<NodeId, Arc<CommandContext>>,
    }
}

#[derive(Debug)]
pub(super) struct OpenLayer {
    pub(super) layer: Layer,
    pub(super) surface: NodeId,
    open_generation: u64,
    return_focus: SmallVec<[ReturnFocus; 1]>,
    menu_group: NodeId,
    dismiss_attempt: Option<DismissAttempt>,
    opener_identity: Option<(NodeId, u64)>,
    command_seat: Option<SeatId>,
    command_openings: SmallVec<[(SeatId, Arc<CommandContext>); 1]>,
    pub(super) measured: Option<[f32; 2]>,
    pub(super) constraints: Option<PlacementConstraints>,
    pub(super) placed: Option<PlacedLayer>,
}

#[derive(Debug, Clone, Copy)]
struct ReturnFocus {
    seat: SeatId,
    surface: Option<NodeId>,
    target: Option<(NodeId, u64)>,
}

impl ReturnFocus {
    fn live_target(self, tree: &UiTree) -> Option<NodeId> {
        let (id, identity) = self.target?;
        (tree.kind(id).is_some() && tree.semantics_id(id) == identity).then_some(id)
    }
}

#[derive(Debug, Clone, Copy)]
struct LayerRecovery {
    fallback_surface: NodeId,
    focus: ReturnFocus,
    scope_return: Option<NodeId>,
}

type LayerRecoveries = SmallVec<[LayerRecovery; 1]>;

impl Layer {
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
            scrim_color: Color::TRANSPARENT,
            backdrop_blur: 0.0,
            dismiss_on_escape: false,
            dismiss_on_backdrop: false,
            dismiss_on_blur: false,
            managed_dismissal: false,
            click_through_dismiss: false,
            initial_focus: None,
            initial_focus_or_root: false,
            block_shortcuts: false,
            hide_on_close: false,
        }
    }

    pub fn with(mut self, edit: impl FnOnce(&mut Self)) -> Self {
        edit(&mut self);
        self
    }

    pub(crate) fn needs_dismiss_receipt(self) -> bool {
        self.kind == LayerKind::Modal || self.managed_dismissal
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

    fn opener(self) -> Option<NodeId> {
        self.anchor.or_else(|| self.placement_anchor())
    }
}

impl LayerKind {
    accessors! {
        pub(crate) fn traps_focus(self) -> bool = matches!(self, Self::Menu | Self::Modal);
        pub(crate) fn is_popover(self) -> bool = matches!(self, Self::Popover | Self::HoverCard);
        fn paint_rank(self) -> u8 = match self { Self::Tooltip => 2, Self::Persistent => 1, _ => 0 };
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
        pub fn paint_order(&self) -> impl DoubleEndedIterator<Item = Layer> + '_ = self.open.iter().map(|entry| entry.layer);
        pub fn paint_order_in(&self, surface: NodeId) -> impl DoubleEndedIterator<Item = Layer> + '_ =
            self.open.iter().filter(move |entry| entry.surface == surface).map(|entry| entry.layer);
        pub fn contains(&self, root: NodeId) -> bool = self.surface(root).is_some();
        pub(crate) fn surface(&self, root: NodeId) -> Option<NodeId> = self.roots.get(&root).copied().flatten();
        pub(crate) fn roots_on(&self, surface: NodeId) -> &[NodeId] = self.by_surface.get(&surface).map_or(&[], |roots| roots.as_slice());
        pub fn is_layer_root(&self, root: NodeId) -> bool = self.roots.contains_key(&root);
        pub(crate) fn is_closed(&self, root: NodeId) -> bool = self.roots.get(&root) == Some(&None);
        pub(crate) fn separates_layout(&self, root: NodeId) -> bool =
            self.is_closed(root) || self.placement(root).is_some();
        pub fn top_overlay(&self, surface: NodeId) -> Option<Layer> = self.overlay(surface, |_| true);
        fn overlay(&self, surface: NodeId, matches: impl Fn(Layer) -> bool) -> Option<Layer> =
            self.paint_order_in(surface).rfind(|l| l.kind.paint_rank() == 0 && matches(*l));
    }
}

impl UiTree {
    accessors! {
        pub fn layers(&self) -> &LayerStack = &self.layers;
        /// Returns the surface that presents an open layer root.
        pub fn layer_surface(&self, root: NodeId) -> Option<NodeId> = self.layers.surface(root);
        /// The seat's command context captured before this layer received focus.
        pub fn layer_command_context(&self, root: NodeId, seat: SeatId) -> Option<&Arc<CommandContext>> =
            self.layers.open_layer(root)?.command_openings.iter().find(|(owner, _)| *owner == seat).map(|(_, context)| context);
        pub(crate) fn layer_open_generation(&self, root: NodeId) -> Option<u64> = self.layers.open_layer(root)
            .filter(|_| !self.pseudo_state(root).contains(PseudoState::EXITING)).map(|entry| entry.open_generation);
        pub(crate) fn layer_selection_context(&self, source: NodeId, seat: SeatId) -> Option<Arc<CommandContext>> = {
            if self.layers.open.is_empty() { return None; }
            let entry = self.layers.open_layer(self.routed_root(source))?;
            self.layer_command_context(entry.layer.root, entry.command_seat.unwrap_or(seat)).cloned()
        };
        pub(crate) fn is_modal_container(&self, id: NodeId) -> bool =
            self.layers.contains(id) && self.layers.layer(id).is_some_and(|layer| layer.kind == LayerKind::Modal);
        /// Layers presented on an available surface, in paint order.
        pub fn surface_layers(&self, surface: NodeId) -> impl DoubleEndedIterator<Item = Layer> + '_ = {
            let available = !self.has_presentation_flag(surface, F::HIDDEN | F::DISABLED);
            self.layers.paint_order_in(surface).filter(move |_| available)
        };
        pub(crate) fn interactive_layers(&self, surface: NodeId) -> impl DoubleEndedIterator<Item = Layer> + '_ = {
            let available = self.is_available(surface);
            self.layers.paint_order_in(surface).filter(move |layer| available && self.eligibility(layer.root).is_focus_eligible())
        };
        pub(crate) fn top_interactive_overlay(&self, surface: NodeId) -> Option<Layer> =
            self.interactive_layers(surface).rfind(|layer| layer.kind.paint_rank() == 0);
        fn dismissal_layers(&self, surface: NodeId) -> impl DoubleEndedIterator<Item = Layer> + '_ = {
            let available = self.is_available(surface);
            self.layers.paint_order_in(surface).filter(move |layer| {
                let eligibility = self.eligibility(layer.root);
                available && (eligibility.is_focus_eligible()
                    || layer.kind == LayerKind::Tooltip && layer.managed_dismissal
                        && eligibility.is_painted() && !eligibility.is_disabled()
                        && !self.pseudo_state(layer.root).contains(PseudoState::EXITING))
            })
        };
        pub(crate) fn top_dismissal_layer(&self, surface: NodeId, reason: DismissReason) -> Option<Layer> =
            self.dismissal_layers(surface).rfind(|layer| layer.kind.paint_rank() == 0
                || layer.managed_dismissal && match reason {
                    DismissReason::Escape => layer.dismiss_on_escape,
                    DismissReason::Backdrop => layer.dismiss_on_backdrop,
                    DismissReason::Blur => layer.dismiss_on_blur,
                });
        pub(crate) fn active_modal(&self, surface: NodeId) -> Option<Layer> =
            self.interactive_layers(surface).rfind(|layer| layer.kind == LayerKind::Modal);
        pub(crate) fn layer_input_scope(&self, surface: NodeId) -> Option<NodeId> =
            self.interactive_layers(surface).rfind(|layer| layer.block_shortcuts || layer.kind.traps_focus()).map(|layer| layer.root);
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
            })
            || layer.hide_when_detached
                && layer.opener().is_some_and(|opener| !valid_anchor(opener))
        {
            return Err(TreeError::InvalidLayer);
        }
        if let Some(parent) = layer.parent_layer {
            let group = self
                .layers
                .menu_group(parent)
                .filter(|_| {
                    self.layers.surface(parent) == Some(surface) && layer.kind == LayerKind::Menu
                })
                .ok_or(TreeError::InvalidLayer)?;
            if !layer
                .anchor
                .is_some_and(|anchor| self.is_within(anchor, parent))
            {
                return Err(TreeError::InvalidLayer);
            }
            Ok(group)
        } else {
            Ok(id)
        }
    }

    /// Opens a layer and saves each affected seat's focus and input surface.
    /// An exiting layer reopens with its entrance seeded from the interrupted exit.
    pub fn open_layer(&mut self, surface: NodeId, layer: Layer) -> Result<(), TreeError> {
        self.open_layer_inner(surface, layer, None)
    }

    /// Supplies the opener for the next presentation of a retained layer, including authored layers.
    pub fn set_next_layer_command_context(
        &mut self,
        root: NodeId,
        opener: Arc<CommandContext>,
    ) -> bool {
        if self.kind(root).is_none()
            || opener.surface_origin().tree != self.id()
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
            || self.is_within(opener.target(), layer.root)
        {
            return Err(TreeError::InvalidLayer);
        }
        self.open_layer_inner(surface, layer, Some(opener))
    }

    fn open_layer_inner(
        &mut self,
        surface: NodeId,
        layer: Layer,
        opener: Option<Arc<CommandContext>>,
    ) -> Result<(), TreeError> {
        let id = layer.root;
        let reopening =
            self.layers.contains(id) && self.pseudo_state(id).contains(PseudoState::EXITING);
        if self.layers.contains(id) && !reopening {
            return if self.layers.surface(id) == Some(surface)
                && self.layers.layer(id) == Some(layer)
            {
                Ok(())
            } else {
                Err(TreeError::InvalidLayer)
            };
        }
        let menu_group = self.validate_layer(surface, layer)?;
        let next_opener = self.layers.next_command_openers.remove(&id);
        let opener = opener.or_else(|| {
            next_opener.filter(|opener| opener.surface_origin() == self.surface_origin(surface))
        });
        let opener_identity = opener
            .as_deref()
            .and_then(CommandContext::target_identity)
            .or_else(|| {
                layer
                    .opener()
                    .map(|opener| (opener, self.semantics_id(opener)))
            });
        if opener_identity.is_some_and(|(opener, identity)| {
            self.kind(opener).is_none()
                || self.semantics_id(opener) != identity
                || layer.hide_when_detached && !self.anchor_presents_on(surface, opener)
        }) {
            return Err(TreeError::InvalidLayer);
        }
        if reopening {
            self.close_exiting_layer_for_reopen(id);
        }
        let position = layer.position();
        if let Some(parent) = layer.parent_layer {
            let sibling = self
                .layers
                .paint_order_in(surface)
                .find(|sibling| sibling.parent_layer == Some(parent));
            if let Some(sibling) = sibling {
                let _ = self.close_layer(sibling.root);
            }
        }
        let seats: SmallVec<[_; 1]> = self
            .focus_seats()
            .filter(|&seat| {
                self.focus_surface(seat).is_some_and(|root| {
                    root == surface
                        || layer.kind == LayerKind::Modal
                            && self.surface_ancestors(root).any(|node| node == surface)
                }) || seat == SeatId::PRIMARY && self.focused().is_none()
            })
            .collect();
        let return_focus = seats
            .iter()
            .map(|&seat| ReturnFocus {
                seat,
                surface: self.focus_surface(seat),
                target: self
                    .focused_for_seat(seat)
                    .map(|id| (id, self.semantics_id(id))),
            })
            .collect();
        let open_generation = next_identity();
        let command_seat = opener.as_ref().map(|opener| opener.seat());
        let mut command_openings = SmallVec::new();
        if let Some(opener) = opener {
            command_openings.push((
                opener.seat(),
                Arc::new(Arc::unwrap_or_clone(opener).for_layer_opening(id, open_generation)),
            ));
        }
        if layer.kind.traps_focus() || layer.kind.is_popover() {
            for seat in seats.iter().copied().chain([SeatId::PRIMARY]) {
                if command_openings.iter().any(|(owner, _)| *owner == seat) {
                    continue;
                }
                if let Some(context) = self.capture_command_context(surface, seat, layer.opener())
                    && !self.is_within(context.target(), id)
                {
                    command_openings.push((
                        seat,
                        Arc::new(context.for_layer_opening(id, open_generation)),
                    ));
                }
            }
        }
        let state_parent = self.state_parent(id);
        let was_parked = self.layers.is_closed(id);
        self.layers.roots.insert(id, Some(surface));
        self.layers.by_surface.entry(surface).or_default().push(id);
        let entry = OpenLayer {
            layer,
            surface,
            open_generation,
            return_focus,
            menu_group,
            dismiss_attempt: None,
            opener_identity,
            command_seat,
            command_openings,
            measured: None,
            constraints: None,
            placed: None,
        };
        let stack = &mut self.layers.open;
        let index =
            stack.partition_point(|entry| entry.layer.kind.paint_rank() <= layer.kind.paint_rank());
        stack.insert(index, entry);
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
        let trapping = layer.kind.traps_focus();
        if trapping || layer.block_shortcuts {
            self.cancel_key_chord(surface);
        }
        if (trapping || layer.kind.is_popover()) && self.is_available(id) {
            for seat in seats {
                if layer.initial_focus_or_root && trapping {
                    if !layer.initial_focus.is_some_and(|child| {
                        self.is_within(child, id)
                            && self.restore_focus_directly(surface, seat, child)
                    }) {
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
                .top_interactive_overlay(surface)
                .map(|layer| layer.root)
                != Some(root)
        {
            return;
        }
        let seats: SmallVec<[_; 1]> = entry
            .return_focus
            .iter()
            .filter_map(|focus| {
                let focused = self
                    .focused_for_seat(focus.seat)
                    .map(|id| (id, self.semantics_id(id)));
                (focused == focus.target && self.focus_surface(focus.seat) == focus.surface)
                    .then_some(focus.seat)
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
    pub fn update_open_layer(&mut self, surface: NodeId, layer: Layer) -> Result<bool, TreeError> {
        let id = layer.root;
        let Some(entry) = self.layers.open_layer(id).filter(|entry| {
            entry.surface == surface
                && entry.layer.kind == layer.kind
                && entry.layer.parent_layer == layer.parent_layer
        }) else {
            return Ok(false);
        };
        let old = entry.layer;
        if old == layer {
            return Ok(true);
        }
        self.validate_layer(surface, layer)?;
        let previous = old.position();
        let position = layer.position();
        let geometry_changed = old.placement_size != layer.placement_size || previous != position;
        let opener_identity = entry.opener_identity.or_else(|| {
            let opener = layer.opener()?;
            Some((opener, self.semantics_id(opener)))
        });
        let entry = self.layers.open_layer_mut(id).expect("live layer");
        entry.layer = layer;
        entry.opener_identity = opener_identity;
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
            self.cancel_key_chord(surface);
        }
        Ok(true)
    }
    /// Registers an initially closed layer without presenting it or moving focus.
    pub fn park_layer(&mut self, root: NodeId) -> Result<(), TreeError> {
        self.kind(root).ok_or(TreeError::MissingNode)?;
        if self.close_layer(root) || self.layers.is_closed(root) {
            return Ok(());
        }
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
        if self.layers.roots.remove(&root).is_some() {
            if let Some(parent) = self.parent(root) {
                self.reparent_layer_layout(root, Some(parent));
            }
            self.layers_changed(root);
        }
    }
    #[must_use]
    pub fn close_layer(&mut self, root: NodeId) -> bool {
        self.close_layer_with(root, LayerClose::Blur)
    }

    pub(super) fn close_layer_with(&mut self, root: NodeId, editing: LayerClose) -> bool {
        if !self.layers.contains(root) {
            return false;
        }
        let recoveries = self.close_layers_where(None, editing, |_, id| id == root);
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
            self.cancel_key_chord(surface);
        }
        let affected: SmallVec<[_; 1]> = self
            .focus_seats()
            .filter_map(|seat| {
                let focused = self.focused_in(root, seat);
                let idle_in_scope = blocking
                    && self.focused_for_seat(seat).is_none()
                    && self.focus_surface(seat) == Some(surface);
                (focused.is_some() || idle_in_scope).then(|| {
                    let target = self
                        .scope_return_targets(focused.unwrap_or(root), root)
                        .find(|&target| !self.is_within(target, root));
                    (seat, target)
                })
            })
            .collect();
        let OpenLayer {
            layer,
            return_focus,
            placed,
            ..
        } = self.layers.open.remove(index);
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
        self.state_parent_changed(root, Some(surface));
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
                .copied()
                .find(|focus| focus.seat == seat)
                .unwrap_or(ReturnFocus {
                    seat,
                    surface: None,
                    target: None,
                })
        };
        let displaced = |tree: &Self, focus: ReturnFocus| {
            [focus.live_target(tree), focus.surface]
                .into_iter()
                .flatten()
                .any(|id| tree.is_within(id, root))
        };
        for recovery in recoveries.iter_mut() {
            if self.is_within(recovery.fallback_surface, root) || displaced(self, recovery.focus) {
                recovery.fallback_surface = surface;
                recovery.focus = return_to(recovery.focus.seat);
                recovery.scope_return = self.focus_scope(root).and_then(|scope| scope.return_focus);
            }
        }
        // A modal on an ancestor surface can hold a return address into this layer.
        for index in 0..self.layers.open.len() {
            for slot in 0..self.layers.open[index].return_focus.len() {
                let focus = self.layers.open[index].return_focus[slot];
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
            let ReturnFocus {
                seat,
                surface,
                target,
            } = recovery.focus;
            let fallback = recovery.fallback_surface;
            if let Some(id) = recovery
                .scope_return
                .filter(|&id| self.is_restorable_focus(fallback, seat, id, &|id| allowed(self, id)))
                && self.focus_in(fallback, seat, Some(id), FocusCause::Restored)
            {
                continue;
            }
            let surface = surface.unwrap_or(fallback);
            let live_target = recovery.focus.live_target(self);
            if let Some(id) = live_target
                .filter(|&id| self.is_restorable_focus(surface, seat, id, &|id| allowed(self, id)))
                && self.focus_in(surface, seat, Some(id), FocusCause::Restored)
            {
                continue;
            }
            let active = std::iter::once(surface)
                .chain((surface != fallback).then_some(fallback))
                .find_map(|root| self.layer_input_scope(root).map(|scope| (root, scope)));
            if let Some((surface, scope)) = active {
                self.focus_layer(surface, scope, seat, &allowed);
            } else if let Some((id, _)) = target {
                self.restore_focus(fallback, seat, id, id, |tree, node| !allowed(tree, node));
            }
        }
    }
    fn layers_changed(&mut self, root: NodeId) {
        self.invalidate_paint_order();
        self.invalidate_affines();
        let dirty = DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::A11Y;
        self.invalidate(root, dirty, InvalidationCause::Interaction);
    }

    fn layer_is_blocking(&self, surface: NodeId, root: NodeId, starting_exit: bool) -> bool {
        self.layers
            .overlay(surface, |layer| {
                (layer.block_shortcuts || layer.kind.traps_focus())
                    && (starting_exit && layer.root == root
                        || !self.pseudo_state(layer.root).contains(PseudoState::EXITING))
            })
            .is_some_and(|layer| layer.root == root)
    }

    pub(crate) fn close_reparented_layers(&mut self, root: NodeId) {
        let inside = |tree: &Self, id| authored_within(tree, id, root);
        let moved: SmallVec<[_; 4]> = self
            .layers
            .open
            .iter()
            .filter_map(|entry| {
                (inside(self, entry.layer.root) || inside(self, entry.surface))
                    .then_some(entry.layer.root)
            })
            .collect();
        if !moved.is_empty() {
            let recoveries =
                self.close_layers_where(None, LayerClose::Cancel, |_, id| moved.contains(&id));
            self.restore_layer_focus(recoveries, |tree, id| !inside(tree, id));
        }
    }
    pub(crate) fn close_layers_in_except(&mut self, root: NodeId, keep: Option<NodeId>) {
        let inside = |tree: &Self, id| authored_within(tree, id, root);
        let mut recoveries = self.close_layers_where(keep, LayerClose::Cancel, inside);
        if let Some(entry) =
            keep.and_then(|root| self.layers.open.iter().find(|l| l.layer.root == root))
        {
            let surface = entry.surface;
            let blocking = self.layer_is_blocking(surface, root, true);
            for &focus in &entry.return_focus {
                let focused = self.focused_for_seat(focus.seat);
                let idle = blocking
                    && focused.is_none()
                    && self.focus_surface(focus.seat) == Some(surface);
                if !idle && !focused.is_some_and(|id| self.is_within(id, root)) {
                    continue;
                }
                if let Some(recovery) = recoveries.iter_mut().find(|r| r.focus.seat == focus.seat) {
                    if recovery
                        .focus
                        .live_target(self)
                        .is_none_or(|id| inside(self, id))
                        && focus.live_target(self).is_some_and(|id| !inside(self, id))
                    {
                        recovery.focus = focus;
                    }
                } else {
                    recoveries.push(LayerRecovery {
                        fallback_surface: surface,
                        focus,
                        scope_return: self
                            .scope_return_targets(focused.unwrap_or(root), root)
                            .find(|&target| !inside(self, target)),
                    });
                }
            }
            if blocking {
                self.cancel_key_chord(surface);
            }
        }
        self.restore_layer_focus(recoveries, |tree, id| !inside(tree, id));
    }
    pub(crate) fn layer_contains_hit(&self, layer: Layer, hit: NodeId) -> bool {
        self.is_within(hit, layer.root)
            || layer.kind == LayerKind::Menu
                && self
                    .layers
                    .menu_group(self.routed_root(hit))
                    .zip(self.layers.menu_group(layer.root))
                    .is_some_and(|(a, b)| a == b)
    }

    pub(crate) fn dismiss_layer(
        &mut self,
        layer: Layer,
        reason: DismissReason,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        if layer.needs_dismiss_receipt() {
            return self.request_dismissal(layer, reason, source, seat);
        }
        self.commit_dismissal(layer, source, seat, reason != DismissReason::Escape)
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

    /// Resolves a pending request. Rejection leaves edits, focus, and open state untouched.
    #[must_use]
    pub fn resolve_dismiss_attempt(&mut self, attempt: DismissAttempt, accept: bool) -> bool {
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
        if layer.kind == LayerKind::Modal
            && self
                .active_modal(attempt.surface)
                .is_none_or(|modal| modal.root != attempt.root)
        {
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
            attempt.reason != DismissReason::Escape,
        )
    }

    fn commit_dismissal(
        &mut self,
        layer: Layer,
        source: ChangeSource,
        seat: SeatId,
        group: bool,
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
            let _ = self.edit_bound_value(
                target.root,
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
        self.start_exit_for_seat(root, source, seat)
            || self.close_layer_with(
                root,
                if layer.kind == LayerKind::Modal {
                    LayerClose::Cancel
                } else {
                    LayerClose::Blur
                },
            )
    }

    pub(crate) fn dismiss_blurred_layers(&mut self, surface: NodeId, source: ChangeSource) -> bool {
        let mut changed = false;
        let layers: SmallVec<[_; 4]> = self
            .dismissal_layers(surface)
            .rev()
            .filter(|layer| {
                layer.kind != LayerKind::Modal
                    && (layer.managed_dismissal
                        || layer.kind == LayerKind::Menu
                        || layer.kind.is_popover())
                    && layer.dismiss_on_blur
            })
            .collect();
        for layer in layers {
            changed |= self.dismiss_layer(layer, DismissReason::Blur, source, SeatId::PRIMARY);
        }
        changed
    }

    pub(crate) fn retire_detached_layers(&mut self, changed_subtree: Option<NodeId>) {
        let detached: SmallVec<[_; 4]> = self
            .layers
            .open
            .iter()
            .filter(|entry| entry.layer.hide_when_detached)
            .filter_map(|entry| {
                let lost_opener = entry.opener_identity.is_some_and(|(opener, identity)| {
                    self.kind(opener).is_none()
                        || self.semantics_id(opener) != identity
                        || !self.anchor_presents_on(entry.surface, opener)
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
        keep: Option<NodeId>,
        editing: LayerClose,
        matches: impl Fn(&Self, NodeId) -> bool,
    ) -> LayerRecoveries {
        let closing = self.layers_to_close(keep, matches);
        let mut recoveries = LayerRecoveries::new();
        while let Some(index) = self
            .layers
            .open
            .iter()
            .rposition(|entry| closing.contains(&entry.layer.root))
        {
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
                .top_interactive_overlay(context.surface())
                .is_none_or(|layer| layer.root != overlay)
        {
            return SmallVec::new();
        }
        let root = self.layers.menu_group(overlay).unwrap_or(overlay);
        self.layers_to_close(None, |_, id| id == root)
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
                if keep != Some(entry.layer.root)
                    && !closing.contains(&entry.layer.root)
                    && [
                        Some(entry.layer.root),
                        entry.layer.anchor,
                        entry.layer.placement_anchor(),
                        entry.opener_identity.map(|(opener, _)| opener),
                        entry.layer.parent_layer,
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
                ([
                    layer.anchor,
                    layer.placement_anchor(),
                    layer.parent_layer,
                    entry.opener_identity.map(|(opener, _)| opener),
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
        if recycle
            && self
                .drag_over()
                .is_some_and(|(target, _)| reset.contains(&target))
        {
            self.cancel_drag();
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
