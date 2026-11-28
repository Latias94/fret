//! Structure-of-Arrays retained [`UiTree`] with `O(dirty)` invalidation tracking.

use std::sync::Mutex;

use bitflags::bitflags;
use fret_render::{Color, Corners, MaterialId, NineSliceInsets, Rect, TextureId, UvRect};
use rustc_hash::FxHashSet;
use slotmap::{SecondaryMap, SlotMap, new_key_type};
use smallvec::SmallVec;
use smol_str::SmolStr;
use thiserror::Error;

use crate::input::{ActionId, ChangeSource, UiAction};
use crate::layout::{
    AlignItems, AlignSelf, Display, Edges, FlexDirection, FlexWrap, GridTrack, JustifyContent,
    LayoutState, Overflow, Position,
};
use crate::{paint::PaintScratch, text::TextStyle};

new_key_type! {
    /// Stable generational identifier for a retained UI node.
    pub struct NodeId;
}

bitflags! {
    /// Fine-grained invalidation bits per node.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct DirtyFlags: u8 {
        const STYLE  = 1 << 0;
        const LAYOUT = 1 << 1;
        const PAINT  = 1 << 2;
        const HIT    = 1 << 3;
        const A11Y   = 1 << 4;
        const ALL    = Self::STYLE.bits()
                     | Self::LAYOUT.bits()
                     | Self::PAINT.bits()
                     | Self::HIT.bits()
                     | Self::A11Y.bits();
    }
}

/// Compact node kind distinguishing rendering & interaction semantics.
#[derive(Debug, Clone, PartialEq)]
pub enum NodeKind {
    Box,
    Text(SmolStr),
    Sprite {
        texture: TextureId,
        uv: UvRect,
        nine_slice: Option<NineSliceInsets>,
    },
    Viewport {
        texture: TextureId,
        interactive: bool,
    },
    Custom {
        material: MaterialId,
    },
}

/// Style payload stored in the SoA style column. Lengths are in logical pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeStyle {
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub display: Display,
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub grid_template_rows: Vec<GridTrack>,
    pub grid_template_columns: Vec<GridTrack>,
    pub align_items: AlignItems,
    pub align_self: Option<AlignSelf>,
    pub justify_content: JustifyContent,
    pub position: Position,
    pub inset: Edges<Option<f32>>,
    pub padding: f32,
    pub margin: Edges<f32>,
    pub gap: f32,
    /// Clipped or scrollable nodes with both dimensions set have a fixed layout footprint.
    pub overflow: Overflow,
    pub background: Color,
    pub border_color: Color,
    pub border_width: f32,
    pub corners: Corners,
    /// Optional visual border widths per side. Layout still uses `border_width`.
    pub paint_border: Option<NineSliceInsets>,
    /// Signed shadow sigma in logical pixels, positive for drop and negative for inset.
    pub shadow_blur: f32,
    pub text_color: Color,
    pub tint: Color,
    pub clip_children: bool,
    pub focusable: bool,
    pub z_index: i32,
}

impl Default for NodeStyle {
    fn default() -> Self {
        Self {
            width: None,
            height: None,
            display: Display::default(),
            flex_direction: FlexDirection::default(),
            flex_wrap: FlexWrap::default(),
            flex_grow: 0.0,
            flex_shrink: 1.0,
            grid_template_rows: Vec::new(),
            grid_template_columns: Vec::new(),
            align_items: AlignItems::default(),
            align_self: None,
            justify_content: JustifyContent::default(),
            position: Position::default(),
            inset: Edges::default(),
            padding: 0.0,
            margin: Edges::default(),
            gap: 0.0,
            overflow: Overflow::Visible,
            background: Color::TRANSPARENT,
            border_color: Color::TRANSPARENT,
            border_width: 0.0,
            corners: Corners::default(),
            paint_border: None,
            shadow_blur: 0.0,
            text_color: Color::BLACK,
            tint: Color::WHITE,
            clip_children: false,
            focusable: false,
            z_index: 0,
        }
    }
}

/// Tree topology slot stored separately from style/layout/paint columns (SoA).
#[derive(Debug, Clone, Default)]
struct NodeLinks {
    parent: Option<NodeId>,
    children: SmallVec<[NodeId; 4]>,
    key: Option<SmolStr>,
}

/// Errors produced by tree topology mutations.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum TreeError {
    #[error("node does not exist")]
    MissingNode,
    #[error("cannot reparent a node beneath itself or its descendant")]
    CycleDetected,
    #[error("material parameters exceed 64 bytes")]
    MaterialParametersTooLarge,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MaterialParameters {
    pub bytes: [u8; 64],
    pub len: u8,
}

/// Structure-of-Arrays retained UI tree with `O(dirty)` invalidation tracking.
#[derive(Debug, Default)]
pub struct UiTree {
    links: SlotMap<NodeId, NodeLinks>,
    pub(crate) kinds: SecondaryMap<NodeId, NodeKind>,
    pub(crate) styles: SecondaryMap<NodeId, NodeStyle>,
    pub(crate) bounds: SecondaryMap<NodeId, Rect>,
    pub(crate) layout: LayoutState,
    pub(crate) paint_scratch: Mutex<PaintScratch>,
    pub(crate) text_styles: SecondaryMap<NodeId, TextStyle>,
    pub(crate) material_parameters: SecondaryMap<NodeId, MaterialParameters>,
    dirty: SecondaryMap<NodeId, DirtyFlags>,
    click_actions: SecondaryMap<NodeId, ActionId>,
    dirty_queue: Vec<NodeId>,
    dirty_set: FxHashSet<NodeId>,
    focused: Option<NodeId>,
    actions: Vec<UiAction>,
}

impl UiTree {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.links.len()
    }

    pub fn is_empty(&self) -> bool {
        self.links.is_empty()
    }

    pub fn spawn(&mut self, kind: NodeKind, style: NodeStyle) -> NodeId {
        let id = self.links.insert(NodeLinks::default());
        self.kinds.insert(id, kind);
        self.styles.insert(id, style);
        self.bounds.insert(id, Rect::default());
        self.layout.spawn(id);
        self.dirty.insert(id, DirtyFlags::empty());
        self.mark_dirty(id, DirtyFlags::ALL);
        id
    }

    pub fn set_key(&mut self, id: NodeId, key: impl Into<SmolStr>) -> Result<(), TreeError> {
        let links = self.links.get_mut(id).ok_or(TreeError::MissingNode)?;
        links.key = Some(key.into());
        Ok(())
    }

    pub fn key(&self, id: NodeId) -> Option<&str> {
        self.links.get(id).and_then(|l| l.key.as_deref())
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) -> Result<(), TreeError> {
        if !self.links.contains_key(parent) || !self.links.contains_key(child) {
            return Err(TreeError::MissingNode);
        }
        let mut cursor = Some(parent);
        while let Some(curr) = cursor {
            if curr == child {
                return Err(TreeError::CycleDetected);
            }
            cursor = self.links.get(curr).and_then(|l| l.parent);
        }

        if let Some(old_parent) = self.links[child].parent {
            if old_parent == parent {
                return Ok(());
            }
            if let Some(old_links) = self.links.get_mut(old_parent) {
                old_links.children.retain(|c| *c != child);
            }
            self.mark_dirty(
                old_parent,
                DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::HIT,
            );
        }

        self.links[child].parent = Some(parent);
        self.links[parent].children.push(child);
        self.layout.append_child(parent, child);
        self.invalidate_paint_order();
        self.mark_dirty(
            parent,
            DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::HIT,
        );
        self.mark_dirty(child, DirtyFlags::ALL);
        Ok(())
    }

    pub fn remove_subtree(&mut self, id: NodeId) -> bool {
        if !self.links.contains_key(id) {
            return false;
        }
        self.invalidate_paint_order();
        if let Some(parent) = self.links[id].parent {
            if let Some(p_links) = self.links.get_mut(parent) {
                p_links.children.retain(|c| *c != id);
            }
            self.mark_dirty(
                parent,
                DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::HIT,
            );
        }

        let mut stack = vec![id];
        while let Some(curr) = stack.pop() {
            if let Some(links) = self.links.remove(curr) {
                stack.extend(links.children);
            }
            self.layout.remove(curr);
            self.kinds.remove(curr);
            self.styles.remove(curr);
            self.bounds.remove(curr);
            self.text_styles.remove(curr);
            self.material_parameters.remove(curr);
            self.dirty.remove(curr);
            self.click_actions.remove(curr);
            self.dirty_set.remove(&curr);
            if self.focused == Some(curr) {
                self.focused = None;
            }
        }
        true
    }

    pub fn children(&self, id: NodeId) -> &[NodeId] {
        self.links.get(id).map_or(&[], |l| l.children.as_slice())
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.links.get(id).and_then(|l| l.parent)
    }

    pub fn kind(&self, id: NodeId) -> Option<&NodeKind> {
        self.kinds.get(id)
    }

    pub fn set_text(&mut self, id: NodeId, text: impl Into<SmolStr>) -> Result<(), TreeError> {
        let kind = self.kinds.get_mut(id).ok_or(TreeError::MissingNode)?;
        let next = text.into();
        if let NodeKind::Text(curr) = kind {
            if *curr == next {
                return Ok(());
            }
            *curr = next;
        } else {
            *kind = NodeKind::Text(next);
        }
        self.mark_dirty(
            id,
            DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::A11Y,
        );
        Ok(())
    }

    pub fn style(&self, id: NodeId) -> Option<&NodeStyle> {
        self.styles.get(id)
    }

    /// Overrides the default shaping properties for a text node.
    pub fn set_text_style(&mut self, id: NodeId, style: TextStyle) -> Result<(), TreeError> {
        if !self.links.contains_key(id) {
            return Err(TreeError::MissingNode);
        }
        if self.text_styles.get(id) != Some(&style) {
            self.text_styles.insert(id, style);
            self.mark_dirty(id, DirtyFlags::LAYOUT | DirtyFlags::PAINT);
        }
        Ok(())
    }

    pub fn text_style(&self, id: NodeId) -> Option<&TextStyle> {
        self.text_styles.get(id)
    }

    /// Updates the inline payload used when extracting a custom material.
    pub fn set_material_parameters(&mut self, id: NodeId, bytes: &[u8]) -> Result<(), TreeError> {
        if !self.links.contains_key(id) {
            return Err(TreeError::MissingNode);
        }
        if bytes.len() > 64 {
            return Err(TreeError::MaterialParametersTooLarge);
        }
        let mut parameters = MaterialParameters {
            bytes: [0; 64],
            len: bytes.len() as u8,
        };
        parameters.bytes[..bytes.len()].copy_from_slice(bytes);
        self.material_parameters.insert(id, parameters);
        self.mark_dirty(id, DirtyFlags::PAINT);
        Ok(())
    }

    pub fn style_mut(&mut self, id: NodeId) -> Option<&mut NodeStyle> {
        if self.styles.contains_key(id) {
            self.invalidate_paint_order();
            self.mark_dirty(
                id,
                DirtyFlags::STYLE | DirtyFlags::LAYOUT | DirtyFlags::PAINT,
            );
            self.styles.get_mut(id)
        } else {
            None
        }
    }

    /// Updates the fill color with paint-only invalidation.
    pub fn set_background(&mut self, id: NodeId, background: Color) -> Result<(), TreeError> {
        let style = self.styles.get_mut(id).ok_or(TreeError::MissingNode)?;
        if style.background != background {
            style.background = background;
            self.mark_dirty(id, DirtyFlags::PAINT);
        }
        Ok(())
    }

    pub fn set_bounds(&mut self, id: NodeId, rect: Rect) {
        if let Some(slot) = self.bounds.get_mut(id) {
            *slot = rect;
        }
    }

    pub fn bounds(&self, id: NodeId) -> Option<Rect> {
        self.bounds.get(id).copied()
    }

    pub fn set_click_action(&mut self, id: NodeId, action: ActionId) {
        if self.links.contains_key(id) {
            self.click_actions.insert(id, action);
        }
    }

    pub fn mark_dirty(&mut self, id: NodeId, flags: DirtyFlags) {
        if let Some(entry) = self.dirty.get_mut(id) {
            entry.insert(flags);
            self.layout.invalidate(id, flags);
            self.record_dirty(id);
        }
    }

    pub fn dirty_flags(&self, id: NodeId) -> DirtyFlags {
        self.dirty.get(id).copied().unwrap_or(DirtyFlags::empty())
    }

    pub fn dirty_nodes(&self) -> &[NodeId] {
        &self.dirty_queue
    }

    /// Clears the pending dirty set after layout/paint synchronization without freeing capacity.
    /// Queued layout invalidations are retained until the layout pass consumes them.
    pub fn clear_dirty(&mut self) {
        for &id in &self.dirty_queue {
            if let Some(flags) = self.dirty.get_mut(id) {
                *flags = DirtyFlags::empty();
            }
        }
        self.dirty_queue.clear();
        self.dirty_set.clear();
    }

    pub fn focused(&self) -> Option<NodeId> {
        self.focused
    }

    pub fn set_focus(&mut self, id: Option<NodeId>) {
        if let Some(node) = id
            && !self.links.contains_key(node)
        {
            return;
        }
        self.focused = id;
    }

    pub fn emit_action(&mut self, action: UiAction) {
        self.actions.push(action);
    }

    pub fn drain_actions(&mut self) -> std::vec::Drain<'_, UiAction> {
        self.actions.drain(..)
    }

    /// Hit-tests computed bounds (deepest matching child wins).
    pub fn hit_test(&self, root: NodeId, x: f32, y: f32) -> Option<NodeId> {
        if self.styles.get(root)?.display == Display::None {
            return None;
        }
        let rect = self.bounds.get(root)?;
        // TODO: Include overflow children of unclipped containers in LayerStack hit testing.
        if !rect.contains(x, y) {
            return None;
        }
        let mut top = None;
        for &child in self.children(root).iter().rev() {
            let z = self.styles[child].z_index;
            if top.is_none_or(|(best_z, _)| z > best_z)
                && let Some(hit) = self.hit_test(child, x, y)
            {
                top = Some((z, hit));
            }
        }
        Some(top.map_or(root, |(_, hit)| hit))
    }

    /// Dispatches a click at `(x, y)` and enqueues the target node's bound [`ActionId`], if any.
    pub fn dispatch_click(&mut self, root: NodeId, x: f32, y: f32) -> Option<NodeId> {
        let target = self.hit_test(root, x, y)?;
        if self.styles.get(target).is_some_and(|s| s.focusable) {
            self.focused = Some(target);
        }
        if let Some(&action) = self.click_actions.get(target) {
            self.emit_action(UiAction {
                source: target,
                action,
                source_kind: ChangeSource::Mouse,
                phase: crate::input::EditPhase::Commit,
                payload_f32: None,
                payload_text: None,
            });
        }
        Some(target)
    }

    fn record_dirty(&mut self, id: NodeId) {
        if self.dirty_set.insert(id) {
            self.dirty_queue.push(id);
        }
    }

    fn invalidate_paint_order(&mut self) {
        self.paint_scratch
            .get_mut()
            .expect("paint scratch lock poisoned")
            .invalidate_order();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_invalidation_stays_local_to_mutated_node() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let label_a = tree.spawn(NodeKind::Text("A".into()), NodeStyle::default());
        let label_b = tree.spawn(NodeKind::Text("B".into()), NodeStyle::default());
        tree.append_child(root, label_a).unwrap();
        tree.append_child(root, label_b).unwrap();
        tree.clear_dirty();

        assert!(tree.dirty_nodes().is_empty());

        tree.set_text(label_a, "A2").unwrap();
        assert_eq!(tree.dirty_nodes(), &[label_a]);
        assert!(tree.dirty_flags(label_b).is_empty());

        tree.clear_dirty();
        tree.set_text(label_a, "A2").unwrap();
        assert!(tree.dirty_nodes().is_empty());
    }

    #[test]
    fn background_updates_only_invalidate_paint() {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.clear_dirty();
        tree.set_background(node, Color::WHITE).unwrap();
        assert_eq!(tree.dirty_flags(node), DirtyFlags::PAINT);
        tree.clear_dirty();
        tree.set_background(node, Color::WHITE).unwrap();
        assert!(tree.dirty_nodes().is_empty());
    }

    #[test]
    fn hit_test_and_action_dispatch_work_without_closures() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let btn = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                focusable: true,
                ..Default::default()
            },
        );
        tree.append_child(root, btn).unwrap();
        tree.set_bounds(root, Rect::new(0.0, 0.0, 400.0, 300.0));
        tree.set_bounds(btn, Rect::new(20.0, 20.0, 120.0, 40.0));
        tree.set_click_action(btn, ActionId(7));

        let hit = tree.dispatch_click(root, 40.0, 35.0);
        assert_eq!(hit, Some(btn));
        assert_eq!(tree.focused(), Some(btn));
        let actions: Vec<_> = tree.drain_actions().collect();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].action, ActionId(7));
        assert_eq!(actions[0].source_kind, ChangeSource::Mouse);
    }
}
