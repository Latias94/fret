use std::iter::successors;

use fret_render::Rect;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use super::{FocusCause, axis_overflow, finite, rect_axes};
use crate::{
    DirtyFlags, NodeId, TreeError, UiTree,
    layout::Display,
    observe::InvalidationCause,
    tree::{accessors, records},
};

records! {
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum LayerKind { Persistent, Popover, Menu, Modal, }
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub struct Layer { pub root: NodeId, pub kind: LayerKind, pub anchor: Option<NodeId>, pub light_dismiss: bool, pub block_shortcuts: bool, pub hide_on_close: bool, }
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum PlacementSide { Above, Below, Left, Right, }
    #[derive(Clone, Copy)]
    struct OpenLayer { layer: Layer, surface: NodeId, return_focus: Option<NodeId> }
    #[derive(Default)]
    pub struct LayerStack {
        // Persistent layers follow overlays in paint order.
        open: Vec<OpenLayer>,
        // Closed layers retain their routing boundary until removal.
        pub(super) roots: FxHashMap<NodeId, Option<NodeId>>,
    }
}

impl LayerKind {
    accessors! { fn traps_focus(self) -> bool = matches!(self, Self::Menu | Self::Modal); }
}

impl LayerStack {
    accessors! {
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
            self.paint_order_in(surface).rfind(|l| l.kind != LayerKind::Persistent && matches(*l));
    }
}

/// Positions a popup on its preferred side, flips if that fits better, then shifts into the viewport.
pub fn compute_placement(
    anchor: Rect,
    size: [f32; 2],
    viewport: Rect,
    side: PlacementSide,
    gap: f32,
) -> (Rect, PlacementSide) {
    use PlacementSide::*;
    let (axis, before, opposite) = match side {
        Above => (1, true, Below),
        Below => (1, false, Above),
        Left => (0, true, Right),
        Right => (0, false, Left),
    };
    let clean = |rect| rect_axes(rect).map(|[start, len]| [finite(start), finite(len).max(0.0)]);
    let (anchor, viewport) = (clean(anchor), clean(viewport));
    let size = size.map(|v| finite(v).max(0.0));
    let [start, extent] = anchor[axis];
    let gap = finite(gap);
    let (near, far) = (start - size[axis] - gap, start + extent + gap);
    let (mut at, other) = if before { (near, far) } else { (far, near) };
    let overflow = |x| {
        axis_overflow(viewport[axis], [x, size[axis]])
            .into_iter()
            .sum::<f32>()
    };
    let mut side = side;
    if overflow(other) < overflow(at) {
        (at, side) = (other, opposite);
    }
    let [x, y] = std::array::from_fn(|i| {
        let [lo, span] = viewport[i];
        let wanted = if i == axis { at } else { anchor[i][0] };
        finite(wanted).max(lo).min(lo + (span - size[i]).max(0.0))
    });
    (Rect::new(x, y, size[0], size[1]), side)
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
            return Ok(());
        }
        self.cancel_presses_in(id);
        self.layers.roots.insert(id, Some(surface));
        let entry = OpenLayer {
            layer,
            surface,
            return_focus: self.focused(),
        };
        let stack = &mut self.layers.open;
        let index = if layer.kind == LayerKind::Persistent {
            stack.len()
        } else {
            stack.partition_point(|entry| entry.layer.kind != LayerKind::Persistent)
        };
        stack.insert(index, entry);
        self.layers_changed(id);
        if layer.kind.traps_focus() {
            self.focus_layer(surface, id, |_| true);
        }
        self.reconcile_pointer_hover(surface);
        Ok(())
    }
    pub fn close_layer(&mut self, root: NodeId) -> bool {
        let Some(index) = self.layers.paint_order().position(|l| l.root == root) else {
            return false;
        };
        let recovery = self.close_layer_at(index);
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
        } = entry;
        let root = layer.root;
        let focused = self.focused_in(root).is_some();
        let restore =
            focused || self.focused().is_none() && self.layers.input_scope(surface) == Some(root);
        self.layers.open.remove(index);
        self.layers.roots.insert(root, None);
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
    fn close_layers_where(&mut self, matches: impl Fn(&Self, NodeId) -> bool) -> Option<OpenLayer> {
        let mut recovery = None;
        while let Some(index) = self.layers.open.iter().rposition(|entry| {
            [
                Some(entry.layer.root),
                entry.layer.anchor,
                Some(entry.surface),
            ]
            .into_iter()
            .flatten()
            .any(|id| matches(self, id))
        }) {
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
                (layer.anchor.is_some_and(|anchor| reset.contains(&anchor))
                    && !reset.contains(&layer.root))
                .then_some(layer.root)
            }));
            if pending.is_empty() {
                break;
            }
        }
        let focused = self.focused().filter(|id| reset.contains(id));
        for &id in &reset {
            self.cancel_text_editing(id);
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
