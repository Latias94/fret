use crate::EventKind;
use std::iter::successors;

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use super::{FocusCause, Interaction, Placement};
use crate::{
    ChangeSource, CueTrigger, DirtyFlags, EditMode, EditPhase, NodeId, PseudoState, SeatId,
    TreeError, UiTree, UiValue, ValueEdit,
    layout::Display,
    lifecycle::{LayerClose, Transition},
    observe::InvalidationCause,
    semantics::SemanticsFlags as F,
    tree::{accessors, records},
};

records! {
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum LayerKind { Persistent, Popover, Menu, Modal, Tooltip, }
    #[derive(Clone, Copy, PartialEq)]
    #[non_exhaustive]
    pub struct Layer {
        pub root: NodeId, pub kind: LayerKind, pub anchor: Option<NodeId>,
        pub parent_layer: Option<NodeId>, pub placement: Option<Placement>,
        pub dismiss_on_escape: bool, pub dismiss_on_backdrop: bool, pub dismiss_on_blur: bool,
        pub click_through_dismiss: bool,
        /// Optional first focus target within a trapping layer.
        pub initial_focus: Option<NodeId>,
        pub block_shortcuts: bool, pub hide_on_close: bool,
    }
    #[derive(Default)]
    pub struct LayerStack {
        // Persistent layers follow overlays in paint order.
        open: Vec<OpenLayer>,
        // Closed layers retain their routing boundary until removal.
        pub(super) roots: FxHashMap<NodeId, Option<NodeId>>,
        by_surface: FxHashMap<NodeId, SmallVec<[NodeId; 2]>>,
    }
}

#[derive(Debug)]
struct OpenLayer {
    layer: Layer,
    surface: NodeId,
    return_focus: SmallVec<[ReturnFocus; 1]>,
    menu_group: NodeId,
}

#[derive(Debug, Clone, Copy)]
struct ReturnFocus {
    seat: SeatId,
    surface: Option<NodeId>,
    target: Option<NodeId>,
}

#[derive(Debug, Clone, Copy)]
struct LayerRecovery {
    fallback_surface: NodeId,
    focus: ReturnFocus,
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
            dismiss_on_escape: false,
            dismiss_on_backdrop: false,
            dismiss_on_blur: false,
            click_through_dismiss: false,
            initial_focus: None,
            block_shortcuts: false,
            hide_on_close: false,
        }
    }

    pub fn with(mut self, edit: impl FnOnce(&mut Self)) -> Self {
        edit(&mut self);
        self
    }
}

impl LayerKind {
    accessors! {
        pub(crate) fn traps_focus(self) -> bool = matches!(self, Self::Menu | Self::Modal);
        fn paint_rank(self) -> u8 = match self { Self::Tooltip => 2, Self::Persistent => 1, _ => 0 };
    }
}

impl LayerStack {
    accessors! {
        pub(crate) fn len(&self) -> usize = self.open.len();
        pub(crate) fn entry(&self, index: usize) -> (NodeId, Layer) = (self.open[index].surface, self.open[index].layer);
        pub(crate) fn placement(&self, root: NodeId) -> Option<(NodeId, Placement)> = {
            let entry = self.open.iter().find(|entry| entry.layer.root == root)?;
            Some((entry.surface, entry.layer.placement?))
        };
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
        pub(crate) fn layer_input_scope(&self, surface: NodeId) -> Option<NodeId> =
            self.interactive_layers(surface).rfind(|layer| layer.block_shortcuts || layer.kind.traps_focus()).map(|layer| layer.root);
    }
    /// Opens a layer and saves each affected seat's focus and input surface.
    pub fn open_layer(&mut self, surface: NodeId, layer: Layer) -> Result<(), TreeError> {
        let id = layer.root;
        self.kind(id).ok_or(TreeError::MissingNode)?;
        self.kind(surface).ok_or(TreeError::MissingNode)?;
        if self.layers.contains(id) {
            return if self.layers.surface(id) == Some(surface)
                && self.layers.layer(id) == Some(layer)
            {
                Ok(())
            } else {
                Err(TreeError::InvalidLayer)
            };
        }
        if self.surface_ancestors(surface).any(|node| node == id)
            || layer.placement.is_some()
                && !layer.anchor.is_some_and(|anchor| {
                    !self.is_within(anchor, id)
                        && self.kind(anchor).is_some()
                        && (self.is_within(anchor, surface)
                            || self.layers.surface(self.routed_root(anchor)) == Some(surface))
                })
        {
            return Err(TreeError::InvalidLayer);
        }
        let menu_group = if let Some(parent) = layer.parent_layer {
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
            let sibling = self
                .layers
                .paint_order_in(surface)
                .find(|sibling| sibling.parent_layer == Some(parent));
            if let Some(sibling) = sibling {
                let _ = self.close_layer(sibling.root);
            }
            group
        } else {
            id
        };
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
                target: self.focused_for_seat(seat),
            })
            .collect();
        let state_parent = self.state_parent(id);
        let was_parked = self.layers.is_closed(id);
        self.layers.roots.insert(id, Some(surface));
        self.layers.by_surface.entry(surface).or_default().push(id);
        let entry = OpenLayer {
            layer,
            surface,
            return_focus,
            menu_group,
        };
        let stack = &mut self.layers.open;
        let index =
            stack.partition_point(|entry| entry.layer.kind.paint_rank() <= layer.kind.paint_rank());
        stack.insert(index, entry);
        self.state_parent_changed(id, state_parent);
        if layer.placement.is_some() {
            self.reparent_layer_layout(id, None);
        } else if was_parked && let Some(parent) = self.parent(id) {
            self.reparent_layer_layout(id, Some(parent));
        }
        if self.layout.retire_surface(id) {
            self.mark_dirty(id, DirtyFlags::STYLE | DirtyFlags::LAYOUT);
        }
        self.layers_changed(id);
        let trapping = layer.kind.traps_focus();
        if trapping && self.is_available(id) {
            for seat in seats {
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
                        (layer.kind == LayerKind::Modal)
                            .then(|| self.autofocus_in(surface, id, seat))
                            .flatten()
                    })
                    .is_some_and(|child| {
                        self.focus_in(surface, seat, Some(child), FocusCause::Restored)
                    });
                if !focused {
                    self.focus_layer(surface, id, seat, |_| true);
                }
            }
        }
        self.on_lifecycle_transition(if trapping {
            Transition::ModalOpened { root: id }
        } else {
            Transition::LayerOpened(id)
        });
        self.reconcile_pointer_hover(surface);
        Ok(())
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
        if self.layers.roots.remove(&root).is_some() {
            if let Some(parent) = self.parent(root) {
                self.reparent_layer_layout(root, Some(parent));
            }
            self.layers_changed(root);
        }
    }
    #[must_use]
    pub fn close_layer(&mut self, root: NodeId) -> bool {
        if !self.layers.contains(root) {
            return false;
        }
        let recoveries = self.close_layers_where(None, LayerClose::Blur, |_, id| id == root);
        self.restore_layer_focus(recoveries, |_| true);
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
        let affected: SmallVec<[_; 1]> = self
            .focus_seats()
            .filter(|&seat| {
                let focused = self.focused_in(root, seat).is_some();
                let idle_in_scope = blocking
                    && self.focused_for_seat(seat).is_none()
                    && self.focus_surface(seat) == Some(surface);
                focused || idle_in_scope
            })
            .collect();
        let OpenLayer {
            layer,
            return_focus,
            ..
        } = self.layers.open.remove(index);
        self.layers.roots.insert(root, None);
        self.set_pseudo_state(root, PseudoState::OPEN, false);
        if let std::collections::hash_map::Entry::Occupied(mut roots) =
            self.layers.by_surface.entry(surface)
        {
            roots.get_mut().retain(|id| *id != root);
            if roots.get().is_empty() {
                roots.remove();
            }
        }
        self.state_parent_changed(root, Some(surface));
        if layer.placement.is_some() {
            self.set_layer_offset(root, [0.0; 2]);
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
            [focus.target, focus.surface]
                .into_iter()
                .flatten()
                .any(|id| tree.is_within(id, root))
        };
        for recovery in recoveries.iter_mut() {
            if self.is_within(recovery.fallback_surface, root) || displaced(self, recovery.focus) {
                recovery.fallback_surface = surface;
                recovery.focus = return_to(recovery.focus.seat);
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
        for seat in affected {
            let recovery = LayerRecovery {
                fallback_surface: surface,
                focus: return_to(seat),
            };
            if let Some(previous) = recoveries.iter_mut().find(|old| old.focus.seat == seat) {
                *previous = recovery;
            } else {
                recoveries.push(recovery);
            }
        }
        self.layers_changed(root);
        if layer.hide_on_close
            && let Some(mut style) = self.style(root)
        {
            style.display = Display::None;
            let _ = self.set_style(root, style);
        }
    }
    fn restore_layer_focus(
        &mut self,
        recoveries: LayerRecoveries,
        allowed: impl Fn(NodeId) -> bool,
    ) {
        for recovery in recoveries {
            let ReturnFocus {
                seat,
                surface,
                target,
            } = recovery.focus;
            let fallback = recovery.fallback_surface;
            let surface = surface.unwrap_or(fallback);
            if let Some(id) = target.filter(|&id| allowed(id))
                && self.focus_in(surface, seat, Some(id), FocusCause::Restored)
            {
                continue;
            }
            let active = std::iter::once(surface)
                .chain((surface != fallback).then_some(fallback))
                .find_map(|root| self.layer_input_scope(root).map(|scope| (root, scope)));
            if let Some((surface, scope)) = active {
                self.focus_layer(surface, scope, seat, &allowed);
            }
        }
    }
    fn layers_changed(&mut self, root: NodeId) {
        self.invalidate_paint_order();
        self.invalidate_affines();
        let dirty = DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::A11Y;
        self.invalidate(root, dirty, InvalidationCause::Interaction);
        self.reset_key_chord();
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

    pub(crate) fn close_layers_in(&mut self, root: NodeId) {
        self.close_layers_in_except(root, None);
    }
    pub(crate) fn close_layers_in_except(&mut self, root: NodeId, keep: Option<NodeId>) {
        let inside =
            |tree: &Self, id| successors(Some(id), |&id| tree.parent(id)).any(|id| id == root);
        let mut recoveries = self.close_layers_where(keep, LayerClose::Cancel, inside);
        for recovery in &mut recoveries {
            recovery.focus.target = recovery.focus.target.filter(|&id| !inside(self, id));
        }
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
                let target = focus.target.filter(|&id| !inside(self, id));
                let focus = ReturnFocus { target, ..focus };
                if let Some(recovery) = recoveries.iter_mut().find(|r| r.focus.seat == focus.seat) {
                    if recovery.focus.target.is_none() && target.is_some() {
                        recovery.focus = focus;
                    }
                } else {
                    recoveries.push(LayerRecovery {
                        fallback_surface: surface,
                        focus,
                    });
                }
            }
            self.reset_key_chord();
        }
        self.restore_layer_focus(recoveries, |_| true);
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
            let _ = self.trigger(target.root, &EventKind::Dismiss, source);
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
        if self.start_exit(root) {
            self.set_pseudo_state(root, PseudoState::OPEN, false);
            true
        } else {
            self.close_layer(root)
        }
    }

    pub(crate) fn dismiss_blurred_layers(&mut self, surface: NodeId, source: ChangeSource) -> bool {
        let mut changed = false;
        while let Some(layer) = {
            let mut layers = self.interactive_layers(surface);
            layers.rfind(|layer| layer.kind.paint_rank() == 0 && layer.dismiss_on_blur)
        } {
            changed |= self.dismiss_layer(layer, source, SeatId::PRIMARY, true);
        }
        changed
    }

    fn close_layers_where(
        &mut self,
        keep: Option<NodeId>,
        editing: LayerClose,
        matches: impl Fn(&Self, NodeId) -> bool,
    ) -> LayerRecoveries {
        let mut closing = SmallVec::<[NodeId; 4]>::new();
        loop {
            let count = closing.len();
            for entry in &self.layers.open {
                if keep != Some(entry.layer.root)
                    && !closing.contains(&entry.layer.root)
                    && [
                        Some(entry.layer.root),
                        entry.layer.anchor,
                        entry.layer.parent_layer,
                        Some(entry.surface),
                    ]
                    .into_iter()
                    .flatten()
                    .any(|id| {
                        matches(self, id)
                            || closing.iter().any(|&root| {
                                self.is_within(id, root)
                                    || id == entry.layer.root
                                        && successors(self.parent(id), |&node| self.parent(node))
                                            .any(|node| node == root)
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
            pending.extend(self.layers.paint_order().filter_map(|layer| {
                ([layer.anchor, layer.parent_layer]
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
                self.reset_scroll(id);
            }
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
            self.retire_node_input(root);
        }
        self.restore_layer_focus(recoveries, |id| !reset.contains(&id));
        for (seat, id, surface) in focused {
            if self.focused_for_seat(seat).is_some() {
                continue;
            }
            let unavailable = successors(Some(id), |&id| self.parent(id))
                .take_while(|id| reset.contains(id))
                .last()
                .unwrap_or(id);
            self.restore_focus(surface, seat, id, unavailable, |id| reset.contains(&id));
        }
    }
}
