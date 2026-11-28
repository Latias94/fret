//! Incremental layout with a persistent Taffy mirror and per-solve leaf measurements.

use std::iter::successors;

use fret_render::Rect;
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::SecondaryMap;
use taffy::geometry::Point;
use taffy::prelude::{Style, TaffyTree, TraversePartialTree, auto};
use taffy::style::Contain;
use taffy::{CacheTree, compute_leaf_layout};

pub use taffy::geometry::{Rect as Edges, Size};
pub use taffy::prelude::{
    AlignItems, AlignSelf, AvailableSpace, Display, FlexDirection, FlexWrap, JustifyContent, fr,
    length,
};
pub use taffy::style::Overflow;

use crate::tree::{DirtyFlags, NodeId, NodeKind, NodeStyle, UiTree};

/// A grid track size or repeated track definition.
pub type GridTrack = taffy::style::GridTemplateComponent<String>;

/// Positions a node relative to its immediate parent (or the viewport for a root).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Position {
    #[default]
    Relative,
    Absolute,
}

impl NodeStyle {
    fn contains_layout(&self) -> bool {
        (self.clip_children || self.overflow != Overflow::Visible)
            && self.width.is_some()
            && self.height.is_some()
    }

    fn to_taffy(&self) -> Style {
        let size = Size {
            width: self.width,
            height: self.height,
        };
        let fixed = self.contains_layout();
        let limits = if fixed { size } else { Size::NONE }.map(|v| v.map_or_else(auto, length));
        let overflow = if self.clip_children && self.overflow == Overflow::Visible {
            Overflow::Hidden
        } else {
            self.overflow
        };
        Style {
            size: size.map(|v| v.map_or_else(auto, length)),
            min_size: limits,
            max_size: limits,
            contain: if fixed {
                Contain::LAYOUT
            } else {
                Contain::NONE
            },
            overflow: Point {
                x: overflow,
                y: overflow,
            },
            display: self.display,
            flex_direction: self.flex_direction,
            flex_wrap: self.flex_wrap,
            flex_grow: self.flex_grow,
            flex_shrink: self.flex_shrink,
            grid_template_rows: self.grid_template_rows.clone(),
            grid_template_columns: self.grid_template_columns.clone(),
            align_items: self.align_items,
            align_self: self.align_self,
            justify_content: self.justify_content,
            position: match self.position {
                Position::Relative => taffy::Position::Relative,
                Position::Absolute => taffy::Position::Absolute,
            },
            inset: self.inset.map(|v| v.map_or_else(auto, length)),
            padding: length(self.padding),
            margin: self.margin.map(length),
            border: length(self.border_width),
            gap: length(self.gap),
            ..Style::DEFAULT
        }
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
enum SpaceKey {
    Definite(u32),
    MinContent,
    MaxContent,
}

impl From<AvailableSpace> for SpaceKey {
    fn from(space: AvailableSpace) -> Self {
        match space {
            AvailableSpace::Definite(value) => Self::Definite(value.to_bits()),
            AvailableSpace::MinContent => Self::MinContent,
            AvailableSpace::MaxContent => Self::MaxContent,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct MeasureKey {
    node: NodeId,
    known_bits: [Option<u32>; 2],
    available: [SpaceKey; 2],
    content_rev: u64,
}

impl MeasureKey {
    fn new(
        node: NodeId,
        known: Size<Option<f32>>,
        space: Size<AvailableSpace>,
        content_rev: u64,
    ) -> Self {
        Self {
            node,
            known_bits: [known.width, known.height].map(|v| v.map(f32::to_bits)),
            available: [space.width, space.height].map(SpaceKey::from),
            content_rev,
        }
    }
}

#[derive(Debug)]
pub(crate) struct LayoutState {
    taffy: TaffyTree<NodeId>,
    ids: SecondaryMap<NodeId, taffy::NodeId>,
    roots: FxHashSet<taffy::NodeId>,
    pending: FxHashMap<NodeId, DirtyFlags>,
    revisions: SecondaryMap<NodeId, u64>,
    subtree_dirty: FxHashMap<taffy::NodeId, usize>,
    solve_roots: FxHashSet<taffy::NodeId>,
    viewport: Option<(f32, f32)>,
    measures: FxHashMap<MeasureKey, Size<f32>>,
    bounds_stack: Vec<(taffy::NodeId, Point<f32>)>,
}

impl Default for LayoutState {
    fn default() -> Self {
        let mut taffy = TaffyTree::with_capacity(0);
        // Keep logical pixels and avoid Taffy's separate subtree rounding walk.
        taffy.disable_rounding();
        Self {
            taffy,
            ids: SecondaryMap::new(),
            roots: FxHashSet::default(),
            pending: FxHashMap::default(),
            revisions: SecondaryMap::new(),
            subtree_dirty: FxHashMap::default(),
            solve_roots: FxHashSet::default(),
            viewport: None,
            measures: FxHashMap::default(),
            bounds_stack: Vec::new(),
        }
    }
}

impl LayoutState {
    pub(crate) fn spawn(&mut self, id: NodeId) {
        let node = self
            .taffy
            .new_leaf_with_context(Style::DEFAULT, id)
            .expect("allocate mirrored node");
        self.ids.insert(id, node);
        self.roots.insert(node);
        self.revisions.insert(id, 0);
    }

    pub(crate) fn append_child(&mut self, parent: NodeId, child: NodeId) {
        let node = self.ids[child];
        if let Some(old_parent) = self.taffy.parent(node) {
            self.taffy
                .remove_child(old_parent, node)
                .expect("mirrored child");
        }
        self.taffy
            .add_child(self.ids[parent], node)
            .expect("mirrored parent and child");
        self.roots.remove(&node);
    }

    pub(crate) fn remove(&mut self, id: NodeId) {
        let node = self.ids.remove(id).expect("mirrored node");
        self.taffy.remove(node).expect("mirrored node");
        self.roots.remove(&node);
        self.pending.remove(&id);
        self.revisions.remove(id);
    }

    pub(crate) fn invalidate(&mut self, id: NodeId, flags: DirtyFlags) {
        if flags.contains(DirtyFlags::LAYOUT) {
            *self.pending.entry(id).or_default() |= flags;
            self.revisions[id] = self.revisions[id].wrapping_add(1);
        }
    }

    fn sync(&mut self, styles: &SecondaryMap<NodeId, NodeStyle>, resized: bool) {
        for (&id, &flags) in &self.pending {
            let mut node = self.ids[id];
            if flags.contains(DirtyFlags::STYLE) {
                self.taffy
                    .set_style(node, styles[id].to_taffy())
                    .expect("mirrored node");
            }
            let mut scheduled = resized;
            loop {
                let count = self.subtree_dirty.entry(node).or_default();
                *count += 1;
                if *count == 1 {
                    // A later enclosing solve must restore the placement of any locally solved root.
                    self.taffy.cache_clear(node);
                }
                let parent = self.taffy.parent(node);
                if !scheduled && (parent.is_none() || self.can_contain(node, styles)) {
                    self.solve_roots.insert(node);
                    scheduled = true;
                }
                let Some(parent) = parent else { break };
                node = parent;
            }
        }
        if resized {
            self.solve_roots.extend(&self.roots);
        }
    }

    fn can_contain(&self, node: taffy::NodeId, styles: &SecondaryMap<NodeId, NodeStyle>) -> bool {
        let id = mirrored_id(&self.taffy, node);
        // A changed boundary style needs its parent to assign the new outer box.
        styles[id].contains_layout()
            && !self
                .pending
                .get(&id)
                .is_some_and(|flags| flags.contains(DirtyFlags::STYLE))
            && self.taffy.unrounded_layout(node).size != Size::ZERO
    }
}

/// Lays out the pending branches in surface-local logical pixels.
///
/// The viewport supplies available space for parentless nodes. `measure` returns the
/// intrinsic content size of a leaf for Taffy's known dimensions and available space.
/// Mark a leaf with [`DirtyFlags::LAYOUT`] when external measurement inputs, such as
/// its font revision, change. Text and style mutations invalidate it automatically.
pub fn layout_tree(
    tree: &mut UiTree,
    viewport_size: (f32, f32),
    mut measure: impl FnMut(NodeId, &NodeKind, Size<Option<f32>>, Size<AvailableSpace>) -> Size<f32>,
) {
    let UiTree {
        layout,
        styles,
        kinds,
        bounds,
        ..
    } = tree;
    let resized = layout.viewport != Some(viewport_size);
    if !resized && layout.pending.is_empty() {
        return;
    }
    layout.subtree_dirty.clear();
    layout.solve_roots.clear();
    layout.sync(styles, resized);
    let viewport = Size {
        width: viewport_size.0,
        height: viewport_size.1,
    };
    for &root in &layout.solve_roots {
        let taffy = &mut layout.taffy;
        let parent = taffy.parent(root);
        if successors(parent, |&node| taffy.parent(node))
            .any(|node| layout.solve_roots.contains(&node))
        {
            continue;
        }
        let isolated = parent.is_some();
        let available = if isolated {
            taffy.unrounded_layout(root).size
        } else {
            viewport
        };
        let measures = &mut layout.measures;
        measures.clear();
        let revisions = &layout.revisions;
        taffy
            .compute_layout_with_measure(
                root,
                available.map(AvailableSpace::Definite),
                |input, _, id, style| {
                    let id = *id.expect("mirrored leaf");
                    compute_leaf_layout(
                        input,
                        style,
                        |_, _| 0.0,
                        |known, space| {
                            let key = MeasureKey::new(id, known, space, revisions[id]);
                            *measures
                                .entry(key)
                                .or_insert_with(|| measure(id, &kinds[id], known, space))
                        },
                    )
                },
            )
            .expect("mirrored layout root");
        write_bounds(taffy, root, isolated, bounds, &mut layout.bounds_stack);
    }
    layout.viewport = Some(viewport_size);
    layout.pending.clear();
}

fn mirrored_id(taffy: &TaffyTree<NodeId>, node: taffy::NodeId) -> NodeId {
    *taffy.get_node_context(node).expect("mirrored node context")
}

fn write_bounds(
    taffy: &TaffyTree<NodeId>,
    root: taffy::NodeId,
    isolated: bool,
    bounds: &mut SecondaryMap<NodeId, Rect>,
    stack: &mut Vec<(taffy::NodeId, Point<f32>)>,
) {
    if isolated {
        // The enclosing layout still owns the boundary's absolute position and size.
        let Rect { x, y, .. } = bounds[mirrored_id(taffy, root)];
        stack.extend(taffy.child_ids(root).map(|child| (child, Point { x, y })));
    } else {
        stack.push((root, Point::ZERO));
    }
    while let Some((node, origin)) = stack.pop() {
        let layout = taffy.unrounded_layout(node);
        let origin = origin + layout.location;
        let rect = Rect::new(origin.x, origin.y, layout.size.width, layout.size.height);
        bounds[mirrored_id(taffy, node)] = rect;
        stack.extend(taffy.child_ids(node).map(|child| (child, origin)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed_box(tree: &mut UiTree, width: f32, height: f32) -> NodeId {
        tree.spawn(
            NodeKind::Box,
            NodeStyle {
                width: Some(width),
                height: Some(height),
                ..Default::default()
            },
        )
    }

    fn layout(tree: &mut UiTree) {
        let mut probes = Vec::new();
        layout_tree(tree, (200.0, 100.0), |node, _, known, available| {
            let probe = (node, known, available);
            assert!(!probes.contains(&probe), "repeated leaf probe");
            probes.push(probe);
            Size::ZERO
        });
    }

    #[test]
    fn flex_row_and_column_write_nested_absolute_bounds() {
        let mut tree = UiTree::new();
        let root = fixed_box(&mut tree, 100.0, 100.0);
        let first = fixed_box(&mut tree, 10.0, 10.0);
        let column = fixed_box(&mut tree, 30.0, 40.0);
        let top = fixed_box(&mut tree, 8.0, 6.0);
        let bottom = fixed_box(&mut tree, 8.0, 6.0);
        let style = tree.style_mut(root).unwrap();
        style.padding = 5.0;
        style.gap = 7.0;
        let style = tree.style_mut(column).unwrap();
        style.flex_direction = FlexDirection::Column;
        style.padding = 2.0;
        style.gap = 4.0;
        tree.append_child(root, first).unwrap();
        tree.append_child(root, column).unwrap();
        tree.append_child(column, top).unwrap();
        tree.append_child(column, bottom).unwrap();

        layout(&mut tree);
        assert_eq!(tree.bounds(column), Some(Rect::new(22.0, 5.0, 30.0, 40.0)));
        assert_eq!(tree.bounds(top), Some(Rect::new(24.0, 7.0, 8.0, 6.0)));
        assert_eq!(tree.bounds(bottom), Some(Rect::new(24.0, 17.0, 8.0, 6.0)));

        tree.style_mut(root).unwrap().flex_direction = FlexDirection::Column;
        layout(&mut tree);
        assert_eq!(tree.bounds(column), Some(Rect::new(5.0, 22.0, 30.0, 40.0)));
        assert_eq!(tree.bounds(bottom), Some(Rect::new(7.0, 34.0, 8.0, 6.0)));
    }

    #[test]
    fn insertion_removal_and_reparenting_update_the_mirror() {
        let mut tree = UiTree::new();
        let root = fixed_box(&mut tree, 100.0, 50.0);
        tree.style_mut(root).unwrap().gap = 3.0;
        let first = fixed_box(&mut tree, 10.0, 10.0);
        tree.append_child(root, first).unwrap();
        layout(&mut tree);

        let next = fixed_box(&mut tree, 20.0, 10.0);
        tree.append_child(root, next).unwrap();
        layout(&mut tree);
        assert_eq!(tree.bounds(next), Some(Rect::new(13.0, 0.0, 20.0, 10.0)));

        assert!(tree.remove_subtree(first));
        layout(&mut tree);
        assert_eq!(tree.bounds(first), None);
        assert_eq!(tree.bounds(next), Some(Rect::new(0.0, 0.0, 20.0, 10.0)));

        let other = fixed_box(&mut tree, 100.0, 50.0);
        tree.style_mut(other).unwrap().padding = 5.0;
        tree.append_child(other, next).unwrap();
        layout(&mut tree);
        assert_eq!(tree.bounds(next), Some(Rect::new(5.0, 5.0, 20.0, 10.0)));
        assert!(tree.remove_subtree(other));
        layout(&mut tree);
        assert_eq!(tree.layout.taffy.total_node_count(), tree.len());
    }

    #[test]
    fn contained_edit_remeasures_only_the_changed_branch() {
        let mut tree = UiTree::new();
        let root = fixed_box(&mut tree, 200.0, 100.0);
        tree.style_mut(root).unwrap().padding = 5.0;
        let scroller = fixed_box(&mut tree, 150.0, 50.0);
        let style = tree.style_mut(scroller).unwrap();
        style.overflow = Overflow::Scroll;
        style.padding = 2.0;
        let panel = fixed_box(&mut tree, 60.0, 30.0);
        let style = tree.style_mut(panel).unwrap();
        style.clip_children = true;
        style.justify_content = JustifyContent::CENTER;
        style.align_items = AlignItems::START;
        let label = tree.spawn(NodeKind::Text("a".into()), NodeStyle::default());
        let sibling = fixed_box(&mut tree, 50.0, 30.0);
        let sibling_label = tree.spawn(NodeKind::Text("b".into()), NodeStyle::default());
        tree.append_child(root, scroller).unwrap();
        tree.append_child(scroller, panel).unwrap();
        tree.append_child(scroller, sibling).unwrap();
        tree.append_child(panel, label).unwrap();
        tree.append_child(sibling, sibling_label).unwrap();
        let measure_text = |_: NodeId, kind: &NodeKind, _, _| match kind {
            NodeKind::Text(text) => Size {
                width: text.len() as f32 * 10.0,
                height: 8.0,
            },
            _ => Size::ZERO,
        };

        layout_tree(&mut tree, (200.0, 100.0), measure_text);
        assert_eq!(tree.bounds(label), Some(Rect::new(32.0, 7.0, 10.0, 8.0)));
        tree.clear_dirty();
        tree.set_text(label, "abc").unwrap();
        tree.clear_dirty();
        let mut measured = false;
        layout_tree(&mut tree, (200.0, 100.0), |id, kind, known, available| {
            assert_eq!(id, label);
            measured = true;
            measure_text(id, kind, known, available)
        });

        assert!(measured);
        assert_eq!(tree.bounds(label), Some(Rect::new(22.0, 7.0, 30.0, 8.0)));
        assert_eq!(tree.bounds(panel), Some(Rect::new(7.0, 7.0, 60.0, 30.0)));
        assert!(tree.layout.taffy.dirty(tree.layout.ids[scroller]).unwrap());
        for node in [sibling, sibling_label] {
            assert!(!tree.layout.taffy.dirty(tree.layout.ids[node]).unwrap());
        }
        tree.mark_dirty(sibling, DirtyFlags::PAINT);
        layout_tree(&mut tree, (200.0, 100.0), |_, _, _, _| {
            panic!("clean layout must reuse the previous result")
        });

        tree.style_mut(panel).unwrap().width = Some(70.0);
        layout_tree(&mut tree, (200.0, 100.0), measure_text);
        assert_eq!(tree.bounds(sibling).unwrap().x, 77.0);
        assert!(!tree.layout.taffy.dirty(tree.layout.ids[scroller]).unwrap());
        assert!(tree.layout.taffy.dirty(tree.layout.ids[root]).unwrap());

        tree.style_mut(root).unwrap().padding = 8.0;
        layout_tree(&mut tree, (200.0, 100.0), measure_text);
        assert_eq!(tree.bounds(label), Some(Rect::new(30.0, 10.0, 30.0, 8.0)));
    }

    #[test]
    fn grid_tracks_and_absolute_position_resolve_in_viewport_space() {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                display: Display::Grid,
                width: Some(200.0),
                height: Some(40.0),
                padding: 3.0,
                gap: 5.0,
                grid_template_columns: vec![length(30.0), fr(1.0)],
                ..Default::default()
            },
        );
        let first = fixed_box(&mut tree, 10.0, 10.0);
        tree.style_mut(first).unwrap().margin.left = 2.0;
        let second = tree.spawn(NodeKind::Box, NodeStyle::default());
        let overlay = fixed_box(&mut tree, 8.0, 10.0);
        let style = tree.style_mut(overlay).unwrap();
        style.position = Position::Absolute;
        style.inset.right = Some(2.0);
        style.inset.top = Some(4.0);
        for child in [first, second, overlay] {
            tree.append_child(root, child).unwrap();
        }

        layout(&mut tree);
        assert_eq!(tree.bounds(first).unwrap().x, 5.0);
        assert_eq!(tree.bounds(second), Some(Rect::new(38.0, 3.0, 159.0, 34.0)));
        assert_eq!(tree.bounds(overlay), Some(Rect::new(190.0, 4.0, 8.0, 10.0)));

        tree.style_mut(root).unwrap().width = Some(120.0);
        layout(&mut tree);
        assert_eq!(tree.bounds(second).unwrap().width, 79.0);
        assert_eq!(tree.bounds(overlay).unwrap().x, 110.0);
    }

    #[test]
    fn viewport_resize_and_external_measure_revision_update_a_clean_root() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Text("a".into()), NodeStyle::default());
        let measure = |scale: f32| {
            move |_, _: &NodeKind, _, space: Size<AvailableSpace>| Size {
                width: space.width.into_option().unwrap() * scale,
                height: 8.0,
            }
        };
        layout_tree(&mut tree, (200.0, 100.0), measure(0.5));
        assert_eq!(tree.bounds(root).unwrap().width, 100.0);
        tree.clear_dirty();
        layout_tree(&mut tree, (120.0, 100.0), measure(0.5));
        assert_eq!(tree.bounds(root).unwrap().width, 60.0);
        tree.mark_dirty(root, DirtyFlags::LAYOUT);
        layout_tree(&mut tree, (120.0, 100.0), measure(0.25));
        assert_eq!(tree.bounds(root).unwrap().width, 30.0);
    }
}
