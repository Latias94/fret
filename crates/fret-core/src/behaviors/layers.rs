use crate::EventKind;
use std::iter::successors;

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use super::{FocusCause, Placement};
use crate::{
    ChangeSource, DirtyFlags, NodeId, TreeError, UiTree,
    layout::Display,
    observe::InvalidationCause,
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
        pub light_dismiss: bool, pub click_through_dismiss: bool,
        pub block_shortcuts: bool, pub hide_on_close: bool,
    }
    #[derive(Clone, Copy)]
    struct OpenLayer { layer: Layer, surface: NodeId, return_focus: Option<NodeId>, menu_group: NodeId }
    #[derive(Default)]
    pub struct LayerStack {
        // Persistent layers follow overlays in paint order.
        open: Vec<OpenLayer>,
        // Closed layers retain their routing boundary until removal.
        pub(super) roots: FxHashMap<NodeId, Option<NodeId>>,
    }
}

impl Layer {
    pub fn new(root: NodeId, kind: LayerKind) -> Self {
        Self {
            root,
            kind,
            anchor: None,
            parent_layer: None,
            placement: None,
            light_dismiss: false,
            click_through_dismiss: false,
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
        pub fn paint_order(&self) -> impl DoubleEndedIterator<Item = Layer> + '_ = self.open.iter().map(|entry| entry.layer);
        pub fn paint_order_in(&self, surface: NodeId) -> impl DoubleEndedIterator<Item = Layer> + '_ =
            self.open.iter().filter(move |entry| entry.surface == surface).map(|entry| entry.layer);
        pub fn contains(&self, root: NodeId) -> bool = self.surface(root).is_some();
        pub(crate) fn surface(&self, root: NodeId) -> Option<NodeId> = self.roots.get(&root).copied().flatten();
        pub fn is_layer_root(&self, root: NodeId) -> bool = self.roots.contains_key(&root);
        pub(crate) fn is_closed(&self, root: NodeId) -> bool = self.roots.get(&root) == Some(&None);
        pub fn top_overlay(&self, surface: NodeId) -> Option<Layer> = self.overlay(surface, |_| true);
        pub(crate) fn input_scope(&self, surface: NodeId) -> Option<NodeId> = self.overlay(surface, |l| l.block_shortcuts || l.kind.traps_focus()).map(|l| l.root);
        fn overlay(&self, surface: NodeId, matches: impl Fn(Layer) -> bool) -> Option<Layer> =
            self.paint_order_in(surface).rfind(|l| l.kind.paint_rank() == 0 && matches(*l));
    }
}

impl UiTree {
    accessors! {
        pub fn layers(&self) -> &LayerStack = &self.layers;
    }
    /// Opens a layer on the given surface and saves its return focus in that surface.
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
        if id == surface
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
        self.cancel_presses_in(id);
        self.layers.roots.insert(id, Some(surface));
        let entry = OpenLayer {
            layer,
            surface,
            return_focus: self.focused(),
            menu_group,
        };
        let stack = &mut self.layers.open;
        let index =
            stack.partition_point(|entry| entry.layer.kind.paint_rank() <= layer.kind.paint_rank());
        stack.insert(index, entry);
        if layer.placement.is_some() {
            self.reparent_layer_layout(id, None);
        }
        self.layers_changed(id);
        if layer.kind.traps_focus() {
            self.focus_layer(surface, id, |_| true);
        }
        self.reconcile_pointer_hover(surface);
        Ok(())
    }
    #[must_use]
    pub fn close_layer(&mut self, root: NodeId) -> bool {
        if !self.layers.contains(root) {
            return false;
        }
        let recovery = self.close_layers_where(|_, id| id == root);
        self.restore_layer_focus(recovery, |_| true);
        self.reconcile_active_pointer_hover();
        true
    }
    fn close_layer_at(&mut self, index: usize) -> Option<OpenLayer> {
        let entry = self.layers.open[index];
        let OpenLayer {
            layer,
            surface,
            return_focus,
            ..
        } = entry;
        let root = layer.root;
        let focused = self.focused_in(root).is_some();
        let restore =
            focused || self.focused().is_none() && self.layers.input_scope(surface) == Some(root);
        self.layers.open.remove(index);
        self.layers.roots.insert(root, None);
        if layer.placement.is_some() {
            self.set_layer_offset(root, [0.0; 2]);
            self.reparent_layer_layout(root, self.parent(root));
        }
        for index in 0..self.layers.open.len() {
            if self.layers.open[index].surface == surface
                && self.layers.open[index]
                    .return_focus
                    .is_some_and(|id| self.is_within(id, root))
            {
                self.layers.open[index].return_focus = return_focus;
            }
        }
        self.cancel_text_edits_in(root);
        if focused {
            self.set_focus(None);
        }
        self.remove_subtree_input(root);
        self.layers_changed(root);
        if layer.hide_on_close
            && let Some(mut style) = self.style(root).cloned()
        {
            style.display = Display::None;
            let _ = self.set_style(root, style);
        }
        restore.then_some(entry)
    }
    fn restore_layer_focus(
        &mut self,
        recovery: Option<OpenLayer>,
        allowed: impl Fn(NodeId) -> bool,
    ) {
        let Some(OpenLayer {
            surface,
            return_focus,
            ..
        }) = recovery
        else {
            return;
        };
        if let Some(id) = return_focus.filter(|&id| allowed(id))
            && self.focus_in(surface, Some(id), FocusCause::Restored)
        {
            return;
        }
        if let Some(scope) = self.layers.input_scope(surface) {
            self.focus_layer(surface, scope, allowed);
        }
    }
    fn layers_changed(&mut self, root: NodeId) {
        self.invalidate_paint_order();
        self.invalidate_affines();
        let dirty = DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::A11Y;
        self.invalidate(root, dirty, InvalidationCause::Interaction);
        self.reset_key_chord();
    }
    pub(crate) fn close_layers_in(&mut self, root: NodeId) {
        let inside =
            |tree: &Self, id| successors(Some(id), |&id| tree.parent(id)).any(|id| id == root);
        let recovery = self.close_layers_where(inside);
        if let Some(entry) = recovery {
            let target = entry.return_focus.filter(|&id| !inside(self, id));
            self.restore_layer_focus(
                Some(OpenLayer {
                    return_focus: target,
                    ..entry
                }),
                |_| true,
            );
        }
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
            .map(|entry| entry.root)
            .collect();
        for target in targets {
            let _ = self.trigger(target, &EventKind::Dismiss, source);
        }
        self.close_layer(root)
    }

    pub(crate) fn dismiss_blurred_layers(&mut self, surface: NodeId, source: ChangeSource) -> bool {
        let mut changed = false;
        while let Some(layer) = self.layers.overlay(surface, |layer| layer.light_dismiss) {
            changed |= self.dismiss_layer(layer, source, true);
        }
        changed
    }

    fn close_layers_where(&mut self, matches: impl Fn(&Self, NodeId) -> bool) -> Option<OpenLayer> {
        let mut closing = SmallVec::<[NodeId; 4]>::new();
        loop {
            let count = closing.len();
            for entry in &self.layers.open {
                if !closing.contains(&entry.layer.root)
                    && [
                        Some(entry.layer.root),
                        entry.layer.anchor,
                        entry.layer.parent_layer,
                        Some(entry.surface),
                    ]
                    .into_iter()
                    .flatten()
                    .any(|id| matches(self, id) || closing.contains(&id))
                {
                    closing.push(entry.layer.root);
                }
            }
            if closing.len() == count {
                break;
            }
        }
        let mut recovery = None;
        while let Some(index) = self
            .layers
            .open
            .iter()
            .rposition(|entry| closing.contains(&entry.layer.root))
        {
            recovery = self.close_layer_at(index).or(recovery);
        }
        recovery
    }

    /// Cancels sessions in recycled subtrees and recovers focus once, outside the entire batch.
    pub fn reset_interactive_subtrees(&mut self, roots: impl IntoIterator<Item = NodeId>) {
        let roots: SmallVec<[_; 8]> = roots
            .into_iter()
            .filter(|&id| self.kind(id).is_some())
            .collect();
        if roots.is_empty() {
            return;
        }
        let mut pending = roots.clone();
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
        let focused = self.focused().filter(|id| reset.contains(id));
        for &id in &reset {
            let _ = self.cancel_text_editing(id);
            self.reset_scroll(id);
        }
        let recovery = self.close_layers_where(|_, id| reset.contains(&id));
        if self.focused().is_some_and(|id| reset.contains(&id)) {
            self.set_focus(None);
        }
        for root in roots {
            self.remove_subtree_input(root);
        }
        if recovery.is_some() {
            self.restore_layer_focus(recovery, |id| !reset.contains(&id));
        }
        if let Some(id) = focused.filter(|_| self.focused().is_none()) {
            let unavailable = successors(Some(id), |&id| self.parent(id))
                .take_while(|id| reset.contains(id))
                .last()
                .unwrap_or(id);
            let surface = recovery.map_or_else(|| self.interaction_root(id), |entry| entry.surface);
            self.restore_focus(surface, id, unavailable, |id| reset.contains(&id));
        }
    }
}
