use std::iter::successors;

use fret_render::Rect;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use super::{FocusCause, Interaction, axis_overflow, finite, rect_axes};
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
    #[derive(Default)]
    pub struct LayerStack {
        // Persistent layers follow overlays in paint order.
        open: Vec<(Layer, Option<NodeId>)>,
        // Closed layers retain their routing boundary until removal.
        pub(super) roots: FxHashMap<NodeId, bool>,
    }
}

impl LayerKind {
    accessors! { fn traps_focus(self) -> bool = matches!(self, Self::Menu | Self::Modal); }
}

impl LayerStack {
    accessors! {
        pub fn paint_order(&self) -> impl DoubleEndedIterator<Item = Layer> + '_ = self.open.iter().map(|&(layer, _)| layer);
        pub fn contains(&self, root: NodeId) -> bool = self.roots.get(&root).copied().unwrap_or_default();
        pub fn is_layer_root(&self, root: NodeId) -> bool = self.roots.contains_key(&root);
        pub(crate) fn is_closed(&self, root: NodeId) -> bool = self.roots.get(&root) == Some(&false);
        pub fn top_overlay(&self) -> Option<Layer> = self.overlay(|_| true);
        pub(crate) fn input_scope(&self) -> Option<NodeId> = self.overlay(|l| l.block_shortcuts || l.kind.traps_focus()).map(|l| l.root);
        fn overlay(&self, matches: impl Fn(Layer) -> bool) -> Option<Layer> =
            self.paint_order().rfind(|l| l.kind != LayerKind::Persistent && matches(*l));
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
    pub fn open_layer(&mut self, layer: Layer) -> Result<(), TreeError> {
        let id = layer.root;
        self.kind(id).ok_or(TreeError::MissingNode)?;
        if self.layers.contains(id) {
            return Ok(());
        }
        self.clear_pointer_hovers();
        self.layers.roots.insert(id, true);
        let entry = (layer, self.focused());
        let stack = &mut self.layers.open;
        let index = if layer.kind == LayerKind::Persistent {
            stack.len()
        } else {
            stack.partition_point(|(l, _)| l.kind != LayerKind::Persistent)
        };
        stack.insert(index, entry);
        self.layers_changed(id);
        if layer.kind.traps_focus() {
            self.focus_layer(id);
        }
        self.cancel_occluded_input();
        Ok(())
    }
    pub fn close_layer(&mut self, root: NodeId) -> bool {
        let index = self.layers.paint_order().position(|l| l.root == root);
        index
            .inspect(|&index| self.close_layer_at(index, true))
            .is_some()
    }
    fn close_layer_at(&mut self, index: usize, recover: bool) {
        let root = self.layers.open[index].0.root;
        let restore = self.focused_in(root).is_some() || self.layers.input_scope() == Some(root);
        self.clear_pointer_hovers();
        let (layer, target) = self.layers.open.remove(index);
        self.layers.roots.insert(root, false);
        for index in 0..self.layers.open.len() {
            if self.layers.open[index]
                .1
                .is_some_and(|id| self.is_within(id, root))
            {
                self.layers.open[index].1 = target;
            }
        }
        self.remove_subtree_input(root);
        self.layers_changed(root);
        if recover && restore {
            let target = target.filter(|&id| {
                self.can_interact_in(self.interaction_root(id), id, Interaction::Restore)
            });
            if target.is_none()
                && let Some(scope) = self.layers.input_scope()
            {
                self.focus_layer(scope);
            } else {
                self.focus_with_cause(target, FocusCause::Restored);
            }
        }
        if layer.hide_on_close
            && let Some(mut style) = self.style(root).cloned()
        {
            style.display = Display::None;
            let _ = self.set_style(root, style);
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
        self.close_layers_where(
            |tree, id| successors(Some(id), |&id| tree.parent(id)).any(|id| id == root),
            true,
        );
    }
    fn close_layers_where(&mut self, matches: impl Fn(&Self, NodeId) -> bool, recover: bool) {
        while let Some(index) = self.layers.open.iter().rposition(|(layer, _)| {
            [Some(layer.root), layer.anchor]
                .into_iter()
                .flatten()
                .any(|id| matches(self, id))
        }) {
            self.close_layer_at(index, recover);
        }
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
        if focused.is_some() {
            self.set_focus(None);
        }
        self.close_layers_where(|_, id| reset.contains(&id), false);
        for root in roots {
            self.remove_subtree_input(root);
        }
        if let Some(id) = focused {
            let unavailable = successors(Some(id), |&id| self.parent(id))
                .take_while(|id| reset.contains(id))
                .last()
                .unwrap_or(id);
            self.restore_focus(id, unavailable, |id| reset.contains(&id));
        }
    }
}
