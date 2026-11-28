//! Incremental layout with a persistent Taffy mirror and per-solve leaf measurements.

use std::iter::successors;

use bitflags::bitflags;
use fret_render::Rect;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use slotmap::SecondaryMap;
use taffy::geometry::Point;
use taffy::prelude::{Style, TaffyTree, TraversePartialTree, auto};
use taffy::style::{Contain, Dimension, LengthPercentage, LengthPercentageAuto};
use taffy::{CacheTree, compute_leaf_layout};

pub use taffy::geometry::{Rect as Edges, Size};
pub use taffy::prelude::{
    AlignItems, AlignSelf, AvailableSpace, Display, FlexDirection, FlexWrap, JustifyContent, fr,
    length,
};
pub use taffy::style::{Direction, Overflow};

use crate::text::{TextStyle, resolve_text_style};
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

/// A length in the UI's logical coordinate system. `Percent` uses a ratio;
/// viewport units use percentages of the indicated viewport dimension.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum Length {
    #[default]
    Auto,
    Px(f32),
    Percent(f32),
    Vw(f32),
    Vh(f32),
    Vmin(f32),
    Vmax(f32),
    Rem(f32),
    SafeInset(SafeEdge, f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SafeEdge {
    Top,
    Right,
    Bottom,
    Left,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportMetrics {
    pub size: (f32, f32),
    pub safe_area: Edges<f32>,
    pub root_font_size: f32,
}

impl ViewportMetrics {
    pub fn new(size: (f32, f32)) -> Self {
        Self {
            size,
            safe_area: Edges::default(),
            root_font_size: 16.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LayoutDirection {
    #[default]
    Inherit,
    Ltr,
    Rtl,
}

impl LayoutDirection {
    fn resolve(self, inherited: Direction) -> Direction {
        match self {
            Self::Inherit => inherited,
            Self::Ltr => Direction::Ltr,
            Self::Rtl => Direction::Rtl,
        }
    }
}

/// Logical horizontal edges with optional physical overrides.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EdgeInsets {
    pub start: Length,
    pub end: Length,
    pub top: Length,
    pub bottom: Length,
    pub left: Option<Length>,
    pub right: Option<Length>,
}

impl EdgeInsets {
    pub const fn all(value: Length) -> Self {
        Self {
            start: value,
            end: value,
            top: value,
            bottom: value,
            left: None,
            right: None,
        }
    }

    fn physical(self, direction: Direction) -> Edges<Length> {
        let (left, right) = match direction {
            Direction::Ltr => (self.start, self.end),
            Direction::Rtl => (self.end, self.start),
        };
        Edges {
            left: self.left.unwrap_or(left),
            right: self.right.unwrap_or(right),
            top: self.top,
            bottom: self.bottom,
        }
    }

    fn units(self) -> UnitFlags {
        [self.start, self.end, self.top, self.bottom]
            .into_iter()
            .chain(self.left)
            .chain(self.right)
            .fold(UnitFlags::empty(), |units, value| units | value.units())
    }
}

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    struct UnitFlags: u8 {
        const VIEWPORT = 1;
        const SAFE_AREA = 2;
        const ROOT_FONT = 4;
    }
}

impl Length {
    fn units(self) -> UnitFlags {
        match self {
            Self::Vw(_) | Self::Vh(_) | Self::Vmin(_) | Self::Vmax(_) => UnitFlags::VIEWPORT,
            Self::Rem(_) => UnitFlags::ROOT_FONT,
            Self::SafeInset(..) => UnitFlags::SAFE_AREA,
            _ => UnitFlags::empty(),
        }
    }

    fn absolute(self) -> bool {
        !matches!(self, Self::Auto | Self::Percent(_))
    }

    fn length_percentage(self, view: ViewportMetrics) -> LengthPercentage {
        let (width, height) = view.size;
        let px = match self {
            Self::Auto => 0.0,
            Self::Px(px) => px,
            Self::Percent(ratio) => return LengthPercentage::percent(ratio),
            Self::Vw(part) => width * (part / 100.0),
            Self::Vh(part) => height * (part / 100.0),
            Self::Vmin(part) => width.min(height) * (part / 100.0),
            Self::Vmax(part) => width.max(height) * (part / 100.0),
            Self::Rem(part) => view.root_font_size * part,
            Self::SafeInset(edge, offset) => {
                offset
                    + match edge {
                        SafeEdge::Top => view.safe_area.top,
                        SafeEdge::Right => view.safe_area.right,
                        SafeEdge::Bottom => view.safe_area.bottom,
                        SafeEdge::Left => view.safe_area.left,
                    }
            }
        };
        LengthPercentage::length(px)
    }

    fn length_auto(self, view: ViewportMetrics) -> LengthPercentageAuto {
        match self {
            Self::Auto => auto(),
            value => value.length_percentage(view).into(),
        }
    }
}

impl NodeStyle {
    pub(crate) fn layout_changed(&self, other: &Self) -> bool {
        self.width != other.width
            || self.height != other.height
            || self.direction != other.direction
            || self.display != other.display
            || self.flex_direction != other.flex_direction
            || self.flex_wrap != other.flex_wrap
            || self.flex_grow != other.flex_grow
            || self.flex_shrink != other.flex_shrink
            || self.grid_template_rows != other.grid_template_rows
            || self.grid_template_columns != other.grid_template_columns
            || self.align_items != other.align_items
            || self.align_self != other.align_self
            || self.justify_content != other.justify_content
            || self.position != other.position
            || self.inset != other.inset
            || self.padding != other.padding
            || self.margin != other.margin
            || self.border_width != other.border_width
            || self.gap != other.gap
            || self.overflow != other.overflow
            || self.clip_children != other.clip_children
    }

    fn contains_layout(&self) -> bool {
        (self.clip_children || self.overflow != Overflow::Visible)
            && self.width.absolute()
            && self.height.absolute()
    }

    fn units(&self) -> UnitFlags {
        self.width.units()
            | self.height.units()
            | self.gap.units()
            | self.padding.units()
            | self.margin.units()
            | self.inset.units()
    }

    fn to_taffy(&self, direction: Direction, viewport: ViewportMetrics) -> Style {
        let size = Size {
            width: self.width,
            height: self.height,
        }
        .map(|value| value.length_auto(viewport));
        let fixed = self.contains_layout();
        let limits = if fixed { size } else { auto() };
        let overflow = if self.clip_children && self.overflow == Overflow::Visible {
            Overflow::Hidden
        } else {
            self.overflow
        };
        Style {
            size: size.map(Dimension::from),
            direction,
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
            inset: self
                .inset
                .physical(direction)
                .map(|value| value.length_auto(viewport)),
            padding: self
                .padding
                .physical(direction)
                .map(|value| value.length_percentage(viewport)),
            margin: self
                .margin
                .physical(direction)
                .map(|value| value.length_auto(viewport)),
            border: length(self.border_width),
            gap: Size {
                width: self.gap.length_percentage(viewport),
                height: self.gap.length_percentage(viewport),
            },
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
    viewport: Option<ViewportMetrics>,
    relative: FxHashMap<NodeId, UnitFlags>,
    root_direction: Direction,
    directions: SecondaryMap<NodeId, Direction>,
    direction_stack: Vec<taffy::NodeId>,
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
            relative: FxHashMap::default(),
            root_direction: Direction::Ltr,
            directions: SecondaryMap::new(),
            direction_stack: Vec::new(),
            measures: FxHashMap::default(),
            bounds_stack: Vec::new(),
        }
    }
}

impl LayoutState {
    pub(crate) fn root_ids(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.roots.iter().map(|&id| mirrored_id(&self.taffy, id))
    }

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

    pub(crate) fn reorder_children(&mut self, parent: NodeId, children: &[NodeId]) {
        let children: smallvec::SmallVec<[taffy::NodeId; 16]> =
            children.iter().map(|&id| self.ids[id]).collect();
        self.taffy
            .set_children(self.ids[parent], &children)
            .expect("mirrored children");
    }

    pub(crate) fn direction(&self, id: NodeId) -> Direction {
        self.directions
            .get(id)
            .copied()
            .unwrap_or(self.root_direction)
    }

    pub(crate) fn text_insets(&self, id: NodeId) -> Edges<f32> {
        let layout = self.taffy.unrounded_layout(self.ids[id]);
        Edges {
            left: layout.padding.left + layout.border.left,
            right: layout.padding.right + layout.border.right,
            top: layout.padding.top + layout.border.top,
            bottom: layout.padding.bottom + layout.border.bottom,
        }
    }

    pub(crate) fn remove(&mut self, id: NodeId) {
        let node = self.ids.remove(id).expect("mirrored node");
        self.taffy.remove(node).expect("mirrored node");
        self.roots.remove(&node);
        self.pending.remove(&id);
        self.revisions.remove(id);
        self.relative.remove(&id);
        self.directions.remove(id);
    }

    pub(crate) fn invalidate(&mut self, id: NodeId, flags: DirtyFlags) {
        if flags.contains(DirtyFlags::LAYOUT) {
            *self.pending.entry(id).or_default() |= flags;
            self.revisions[id] = self.revisions[id].wrapping_add(1);
        }
    }

    fn sync_directions(&mut self, styles: &SecondaryMap<NodeId, NodeStyle>, root: Direction) {
        self.direction_stack.extend(
            self.pending
                .iter()
                .filter(|(_, flags)| flags.contains(DirtyFlags::STYLE))
                .map(|(&id, _)| self.ids[id]),
        );
        if self.root_direction != root {
            self.root_direction = root;
            self.direction_stack.extend(&self.roots);
        }
        while let Some(node) = self.direction_stack.pop() {
            let id = mirrored_id(&self.taffy, node);
            let parent = self
                .taffy
                .parent(node)
                .map(|parent| mirrored_id(&self.taffy, parent));
            let direction = styles[id]
                .direction
                .resolve(parent.map_or(root, |id| self.direction(id)));
            if self.directions.get(id) != Some(&direction) {
                self.directions.insert(id, direction);
                self.invalidate(id, DirtyFlags::STYLE | DirtyFlags::LAYOUT);
                self.direction_stack.extend(self.taffy.child_ids(node));
            }
        }
    }

    fn sync(
        &mut self,
        styles: &SecondaryMap<NodeId, NodeStyle>,
        viewport: ViewportMetrics,
        resized: bool,
        changed_units: UnitFlags,
    ) {
        if !changed_units.is_empty() {
            for (&id, &units) in &self.relative {
                if units.intersects(changed_units) {
                    *self.pending.entry(id).or_default() |= DirtyFlags::STYLE | DirtyFlags::LAYOUT;
                }
            }
        }
        for (&id, &flags) in &self.pending {
            let mut node = self.ids[id];
            if flags.contains(DirtyFlags::STYLE) {
                let units = styles[id].units();
                if units.is_empty() {
                    self.relative.remove(&id);
                } else {
                    self.relative.insert(id, units);
                }
                self.taffy
                    .set_style(node, styles[id].to_taffy(self.direction(id), viewport))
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
    metrics: ViewportMetrics,
    mut measure: impl FnMut(
        NodeId,
        &NodeKind,
        &TextStyle,
        Size<Option<f32>>,
        Size<AvailableSpace>,
    ) -> Size<f32>,
) {
    let UiTree {
        layout,
        styles,
        kinds,
        bounds,
        text_styles,
        root_direction,
        root_locale,
        ..
    } = tree;
    let resized = layout.viewport.is_none_or(|last| last.size != metrics.size);
    let mut changed_units = UnitFlags::empty();
    changed_units.set(UnitFlags::VIEWPORT, resized);
    changed_units.set(
        UnitFlags::SAFE_AREA,
        layout
            .viewport
            .is_some_and(|last| last.safe_area != metrics.safe_area),
    );
    changed_units.set(
        UnitFlags::ROOT_FONT,
        layout
            .viewport
            .is_some_and(|last| last.root_font_size != metrics.root_font_size),
    );
    if changed_units.is_empty()
        && layout.pending.is_empty()
        && *root_direction == layout.root_direction
    {
        return;
    }
    layout.subtree_dirty.clear();
    layout.solve_roots.clear();
    layout.sync_directions(styles, *root_direction);
    layout.sync(styles, metrics, resized, changed_units);
    let viewport = Size {
        width: metrics.size.0,
        height: metrics.size.1,
    };
    let default_text = TextStyle::default();
    let directions = &layout.directions;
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
                            *measures.entry(key).or_insert_with(|| {
                                let style = resolve_text_style(
                                    text_styles.get(id).unwrap_or(&default_text),
                                    directions[id],
                                    root_locale.as_ref(),
                                );
                                measure(id, &kinds[id], &style, known, space)
                            })
                        },
                    )
                },
            )
            .expect("mirrored layout root");
        write_bounds(taffy, root, isolated, bounds, &mut layout.bounds_stack);
    }
    layout.viewport = Some(metrics);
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

    #[test]
    fn responsive_units_and_logical_edges_use_viewport_metrics_and_taffy_rtl() {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                width: Length::Vw(50.0),
                height: Length::Rem(5.0),
                padding: EdgeInsets {
                    start: Length::SafeInset(SafeEdge::Left, 2.0),
                    top: Length::SafeInset(SafeEdge::Top, 12.0),
                    ..EdgeInsets::default()
                },
                ..NodeStyle::default()
            },
        );
        let first = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                width: Length::Percent(0.5),
                height: Length::Px(10.0),
                ..NodeStyle::default()
            },
        );
        let second = fixed_box(&mut tree, 10.0, 10.0);
        tree.append_child(root, first).unwrap();
        tree.append_child(root, second).unwrap();
        let mut view = ViewportMetrics::new((400.0, 100.0));
        view.safe_area.left = 18.0;
        view.safe_area.top = 8.0;
        layout_tree(&mut tree, view, |_, _, _, _, _| Size::ZERO);
        assert_eq!(tree.bounds(root), Some(Rect::new(0.0, 0.0, 200.0, 80.0)));
        assert_eq!(tree.bounds(first), Some(Rect::new(20.0, 20.0, 90.0, 10.0)));
        assert_eq!(tree.bounds(second).unwrap().x, 110.0);
        tree.clear_dirty();
        tree.set_root_language(Direction::Rtl, Some("ar".into()));
        view.safe_area.top = 18.0;
        view.root_font_size = 20.0;
        layout_tree(&mut tree, view, |_, _, _, _, _| Size::ZERO);
        assert_eq!(tree.bounds(root), Some(Rect::new(200.0, 0.0, 200.0, 100.0)));
        assert_eq!(tree.bounds(first), Some(Rect::new(290.0, 30.0, 90.0, 10.0)));
        assert_eq!(tree.bounds(second).unwrap().x, 280.0);
    }

    fn fixed_box(tree: &mut UiTree, width: f32, height: f32) -> NodeId {
        tree.spawn(
            NodeKind::Box,
            NodeStyle {
                width: Length::Px(width),
                height: Length::Px(height),
                ..Default::default()
            },
        )
    }

    fn layout(tree: &mut UiTree) {
        let mut probes = Vec::new();
        layout_tree(
            tree,
            ViewportMetrics::new((200.0, 100.0)),
            |node, _, _, known, available| {
                let probe = (node, known, available);
                assert!(!probes.contains(&probe), "repeated leaf probe");
                probes.push(probe);
                Size::ZERO
            },
        );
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
        style.padding = EdgeInsets::all(Length::Px(5.0));
        style.gap = Length::Px(7.0);
        let style = tree.style_mut(column).unwrap();
        style.flex_direction = FlexDirection::Column;
        style.padding = EdgeInsets::all(Length::Px(2.0));
        style.gap = Length::Px(4.0);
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
        tree.style_mut(root).unwrap().gap = Length::Px(3.0);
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
        tree.style_mut(other).unwrap().padding = EdgeInsets::all(Length::Px(5.0));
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
        tree.style_mut(root).unwrap().padding = EdgeInsets::all(Length::Px(5.0));
        let scroller = fixed_box(&mut tree, 150.0, 50.0);
        let style = tree.style_mut(scroller).unwrap();
        style.overflow = Overflow::Scroll;
        style.padding = EdgeInsets::all(Length::Px(2.0));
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
        let measure_text = |_: NodeId, kind: &NodeKind, _: &TextStyle, _, _| match kind {
            NodeKind::Text(text) => Size {
                width: text.len() as f32 * 10.0,
                height: 8.0,
            },
            _ => Size::ZERO,
        };

        layout_tree(
            &mut tree,
            ViewportMetrics::new((200.0, 100.0)),
            measure_text,
        );
        assert_eq!(tree.bounds(label), Some(Rect::new(32.0, 7.0, 10.0, 8.0)));
        tree.clear_dirty();
        tree.set_text(label, "abc").unwrap();
        tree.clear_dirty();
        let mut measured = false;
        layout_tree(
            &mut tree,
            ViewportMetrics::new((200.0, 100.0)),
            |id, kind, style, known, available| {
                assert_eq!(id, label);
                measured = true;
                measure_text(id, kind, style, known, available)
            },
        );

        assert!(measured);
        assert_eq!(tree.bounds(label), Some(Rect::new(22.0, 7.0, 30.0, 8.0)));
        assert_eq!(tree.bounds(panel), Some(Rect::new(7.0, 7.0, 60.0, 30.0)));
        assert!(tree.layout.taffy.dirty(tree.layout.ids[scroller]).unwrap());
        for node in [sibling, sibling_label] {
            assert!(!tree.layout.taffy.dirty(tree.layout.ids[node]).unwrap());
        }
        tree.mark_dirty(sibling, DirtyFlags::PAINT);
        layout_tree(
            &mut tree,
            ViewportMetrics::new((200.0, 100.0)),
            |_, _, _, _, _| panic!("clean layout must reuse the previous result"),
        );

        tree.style_mut(panel).unwrap().width = Length::Px(70.0);
        layout_tree(
            &mut tree,
            ViewportMetrics::new((200.0, 100.0)),
            measure_text,
        );
        assert_eq!(tree.bounds(sibling).unwrap().x, 77.0);
        assert!(!tree.layout.taffy.dirty(tree.layout.ids[scroller]).unwrap());
        assert!(tree.layout.taffy.dirty(tree.layout.ids[root]).unwrap());

        tree.style_mut(root).unwrap().padding = EdgeInsets::all(Length::Px(8.0));
        layout_tree(
            &mut tree,
            ViewportMetrics::new((200.0, 100.0)),
            measure_text,
        );
        assert_eq!(tree.bounds(label), Some(Rect::new(30.0, 10.0, 30.0, 8.0)));
    }

    #[test]
    fn grid_tracks_and_absolute_position_resolve_in_viewport_space() {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                display: Display::Grid,
                width: Length::Px(200.0),
                height: Length::Px(40.0),
                padding: EdgeInsets::all(Length::Px(3.0)),
                gap: Length::Px(5.0),
                grid_template_columns: vec![length(30.0), fr(1.0)],
                ..Default::default()
            },
        );
        let first = fixed_box(&mut tree, 10.0, 10.0);
        tree.style_mut(first).unwrap().margin.left = Some(Length::Px(2.0));
        let second = tree.spawn(NodeKind::Box, NodeStyle::default());
        let overlay = fixed_box(&mut tree, 8.0, 10.0);
        let style = tree.style_mut(overlay).unwrap();
        style.position = Position::Absolute;
        style.inset.right = Some(Length::Px(2.0));
        style.inset.top = Length::Px(4.0);
        for child in [first, second, overlay] {
            tree.append_child(root, child).unwrap();
        }

        layout(&mut tree);
        assert_eq!(tree.bounds(first).unwrap().x, 5.0);
        assert_eq!(tree.bounds(second), Some(Rect::new(38.0, 3.0, 159.0, 34.0)));
        assert_eq!(tree.bounds(overlay), Some(Rect::new(190.0, 4.0, 8.0, 10.0)));

        tree.style_mut(root).unwrap().width = Length::Px(120.0);
        layout(&mut tree);
        assert_eq!(tree.bounds(second).unwrap().width, 79.0);
        assert_eq!(tree.bounds(overlay).unwrap().x, 110.0);
    }

    #[test]
    fn viewport_resize_and_external_measure_revision_update_a_clean_root() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Text("a".into()), NodeStyle::default());
        let measure = |scale: f32| {
            move |_, _: &NodeKind, _: &TextStyle, _, space: Size<AvailableSpace>| Size {
                width: space.width.into_option().unwrap() * scale,
                height: 8.0,
            }
        };
        layout_tree(
            &mut tree,
            ViewportMetrics::new((200.0, 100.0)),
            measure(0.5),
        );
        assert_eq!(tree.bounds(root).unwrap().width, 100.0);
        tree.clear_dirty();
        layout_tree(
            &mut tree,
            ViewportMetrics::new((120.0, 100.0)),
            measure(0.5),
        );
        assert_eq!(tree.bounds(root).unwrap().width, 60.0);
        tree.mark_dirty(root, DirtyFlags::LAYOUT);
        layout_tree(
            &mut tree,
            ViewportMetrics::new((120.0, 100.0)),
            measure(0.25),
        );
        assert_eq!(tree.bounds(root).unwrap().width, 30.0);
    }
}
