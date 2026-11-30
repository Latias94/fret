//! Incremental layout with a persistent Taffy mirror and per-solve leaf measurements.

use std::cell::Cell;

use bitflags::bitflags;
use fret_render::{FontScope, Rect};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use slotmap::SecondaryMap;
use taffy::geometry::Point;
use taffy::prelude::{Style, auto, length};
use taffy::style::{Contain, Dimension, LengthPercentage, LengthPercentageAuto};
use taffy::{compute_leaf_layout, compute_root_layout};

pub use taffy::geometry::{Rect as Edges, Size};
pub use taffy::prelude::{
    AlignItems, AlignSelf, AvailableSpace, Display, FlexDirection, FlexWrap, JustifyContent,
};
pub use taffy::style::{Direction, Overflow};

use crate::behaviors::Placement;
use crate::text::{ResolvedTextStyle, TextLayoutCache, TextPresentation, TextStyle};
use crate::tree::{DirtyFlags, NodeId, NodeKind, NodeStyle, UiTree, accessors, records};
use crate::value::update;

/// A grid track size or repeated track definition.
pub use grid::{GridMax, GridMin, GridTrack, RepetitionCount, TrackSize};

/// Resolved CSS boxes in surface coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxModel {
    pub margin: Rect,
    pub border: Rect,
    pub padding: Rect,
    pub content: Rect,
}

impl BoxModel {
    pub fn rects(self) -> [Rect; 4] {
        [self.margin, self.border, self.padding, self.content]
    }
}

mod grid;
pub(crate) mod scroll;
mod solve;
use solve::{LayoutNode, Solve, has_enclosing_solve, taffy_id};

records! {
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    /// Positions a node relative to its parent or the viewport for a root.
    pub enum Position { #[default] Relative, Absolute, }
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    /// Whether an exhausted scroll view passes motion to outer scroll views.
    pub enum OverscrollBehavior { #[default] Auto, Contain }
    #[derive(Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
    /// A logical length. `Percent` and viewport-relative units use CSS percentages.
    pub enum Length {
        #[default] Auto,
        Px(f32), Percent(f32), Vw(f32), Vh(f32), Vmin(f32), Vmax(f32), Rem(f32), SafeInset(SafeEdge, f32),
    }
    #[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum SafeEdge { Top, Right, Bottom, Left, InlineStart, InlineEnd, }
    #[derive(Clone, Copy, PartialEq)]
    pub struct ViewportMetrics {
        pub size: (f32, f32), pub safe_area: Edges<f32>, pub root_font_size: f32,
    }
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    pub enum LayoutDirection { #[default] Inherit, Ltr, Rtl, }
    #[derive(Clone, Copy, PartialEq, Default)]
    /// Logical horizontal edges with optional physical overrides.
    pub struct EdgeInsets {
        pub start: Length, pub end: Length, pub top: Length, pub bottom: Length,
        pub left: Option<Length>, pub right: Option<Length>,
    }
}

pub(crate) const DEFAULT_ROOT_FONT_SIZE: f32 = 16.0;

impl ViewportMetrics {
    accessors! {
        pub fn new(size: (f32, f32)) -> Self = Self { size, safe_area: Edges::default(), root_font_size: DEFAULT_ROOT_FONT_SIZE }.normalized();
    }
}

impl ViewportMetrics {
    fn normalized(self) -> Self {
        let extent = |value: f32| {
            if value.is_finite() {
                value.max(0.0)
            } else {
                0.0
            }
        };
        Self {
            size: (extent(self.size.0), extent(self.size.1)),
            safe_area: self.safe_area.map(extent),
            root_font_size: if self.root_font_size.is_finite() && self.root_font_size > 0.0 {
                self.root_font_size
            } else {
                DEFAULT_ROOT_FONT_SIZE
            },
        }
    }
}

impl LayoutDirection {
    accessors! {
        pub(crate) fn resolve(self, inherited: Direction) -> Direction =
            match self { Self::Inherit => inherited, Self::Ltr => Direction::Ltr, Self::Rtl => Direction::Rtl };
    }
}

impl EdgeInsets {
    pub const ZERO: Self = Self::all(Length::Px(0.0));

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

    accessors! {
        fn physical(self, direction: Direction) -> Edges<Length> = {
            let (left, right) = if direction.is_rtl() { (self.end, self.start) } else { (self.start, self.end) };
            Edges { left: self.left.unwrap_or(left), right: self.right.unwrap_or(right), top: self.top, bottom: self.bottom }
        };
    }
}

impl UiTree {
    pub(crate) fn resolve_hit_slop(&self, id: NodeId, slop: EdgeInsets, size: Rect) -> Edges<f32> {
        let direction = self.styles[id].direction.resolve(self.layout.direction(id));
        let viewport = self
            .layout
            .viewport
            .unwrap_or_else(|| ViewportMetrics::new((0.0, 0.0)));
        let units = Cell::default();
        let resolve = |edge: Length, extent| {
            edge.to_taffy((viewport, direction, &units), LengthPercentageAuto::auto())
                .resolve_to_option(extent, |_, _| 0.0)
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or(0.0)
        };
        let Edges {
            left,
            right,
            top,
            bottom,
        } = slop.physical(direction);
        Edges {
            left: resolve(left, size.width),
            right: resolve(right, size.width),
            top: resolve(top, size.height),
            bottom: resolve(bottom, size.height),
        }
    }
}

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    struct UnitFlags: u8 {
        const VIEWPORT = 1;
        const SAFE_AREA = 2;
        const ROOT_FONT = 4;
        const TEXT_REM = 8;
    }
}

impl Length {
    accessors! { fn absolute(self) -> bool = !matches!(self, Self::Auto | Self::Percent(_)); }

    fn to_taffy<T: From<LengthPercentage>>(
        self,
        (view, direction, units): (ViewportMetrics, Direction, &Cell<UnitFlags>),
        automatic: T,
    ) -> T {
        use Direction::{Ltr, Rtl};
        use SafeEdge::*;
        let (width, height) = view.size;
        let (px, flags) = match self {
            Self::Auto => return automatic,
            Self::Px(px) => return LengthPercentage::length(px).into(),
            Self::Percent(percent) => return LengthPercentage::percent(percent / 100.0).into(),
            Self::Vw(part) => (width * (part / 100.0), UnitFlags::VIEWPORT),
            Self::Vh(part) => (height * (part / 100.0), UnitFlags::VIEWPORT),
            Self::Vmin(part) => (width.min(height) * (part / 100.0), UnitFlags::VIEWPORT),
            Self::Vmax(part) => (width.max(height) * (part / 100.0), UnitFlags::VIEWPORT),
            Self::Rem(part) => (view.root_font_size * part, UnitFlags::ROOT_FONT),
            Self::SafeInset(edge, offset) => {
                let inset = match (edge, direction) {
                    (Top, _) => view.safe_area.top,
                    (Bottom, _) => view.safe_area.bottom,
                    (Left, _) | (InlineStart, Ltr) | (InlineEnd, Rtl) => view.safe_area.left,
                    (Right, _) | (InlineStart, Rtl) | (InlineEnd, Ltr) => view.safe_area.right,
                };
                (offset + inset, UnitFlags::SAFE_AREA)
            }
        };
        units.set(units.get() | flags);
        LengthPercentage::length(px).into()
    }
}

impl NodeStyle {
    fn to_taffy(
        &self,
        direction: Direction,
        viewport: ViewportMetrics,
        include_grid: bool,
    ) -> (Style, UnitFlags) {
        let units = Cell::default();
        let context = (viewport, direction, &units);
        let percentage = |value: Length| value.to_taffy(context, length(0.0));
        let length_auto = |value: Length| value.to_taffy(context, LengthPercentageAuto::auto());
        let size = Size {
            width: length_auto(self.width),
            height: length_auto(self.height),
        };
        let contain = if self.layout_boundary() {
            Contain::LAYOUT
        } else {
            Contain::NONE
        };
        let limits = |width, height| {
            Size { width, height }.map(|value: Length| value.to_taffy(context, auto()))
        };
        let min_size = limits(self.min_width, self.min_height);
        let max_size = limits(self.max_width, self.max_height);
        let overflow = Point {
            x: self.overflow_x,
            y: self.overflow_y,
        }
        .map(|overflow| {
            if self.clip_children && overflow == Overflow::Visible {
                Overflow::Hidden
            } else {
                overflow
            }
        });
        let gap = percentage(self.gap);
        let tracks = |tracks: &[GridTrack]| {
            if include_grid {
                tracks.iter().map(|track| track.resolve(context)).collect()
            } else {
                Vec::new()
            }
        };
        let style = Style {
            size: size.map(Dimension::from),
            direction,
            min_size,
            max_size,
            aspect_ratio: self
                .aspect_ratio
                .filter(|ratio| ratio.is_finite() && *ratio > 0.0),
            contain,
            overflow,
            display: self.display,
            flex_direction: self.flex_direction,
            flex_wrap: self.flex_wrap,
            flex_grow: self.flex_grow,
            flex_shrink: self.flex_shrink,
            grid_template_rows: tracks(&self.grid_template_rows),
            grid_template_columns: tracks(&self.grid_template_columns),
            align_items: self.align_items,
            align_self: self.align_self,
            justify_content: self.justify_content,
            position: match self.position {
                Position::Relative => taffy::Position::Relative,
                Position::Absolute => taffy::Position::Absolute,
            },
            inset: self.inset.physical(direction).map(length_auto),
            padding: self.padding.physical(direction).map(percentage),
            margin: self.margin.physical(direction).map(length_auto),
            border: length(self.border_width),
            gap: Size::ZERO.map(|_| gap),
            ..Style::DEFAULT
        };
        (style, units.get())
    }

    fn layout_boundary(&self) -> bool {
        self.clip_axes() == [true; 2] && self.width.absolute() && self.height.absolute()
    }

    fn layout_units(&self, direction: Direction, viewport: ViewportMetrics) -> UnitFlags {
        let (_, units) = self.to_taffy(direction, viewport, false);
        let units = Cell::new(units);
        for track in self
            .grid_template_rows
            .iter()
            .chain(&self.grid_template_columns)
        {
            track.flags((viewport, direction, &units));
        }
        units.into_inner()
    }
}

type MeasureKey = (NodeId, [Option<u32>; 2], [u64; 2]);

#[derive(Debug, Default)]
pub(crate) struct LayoutState {
    nodes: SecondaryMap<NodeId, LayoutNode>,
    roots: FxHashSet<NodeId>,
    // True means the pending node also needs a style sync.
    pending: FxHashMap<NodeId, bool>,
    viewport: Option<ViewportMetrics>,
    text_input: Option<(FontScope, f32)>,
    popup: Option<(NodeId, Placement)>,
    relative: FxHashMap<NodeId, UnitFlags>,
    root_direction: Direction,
    stack: Vec<(NodeId, Point<f32>)>,
    solve_roots: FxHashSet<NodeId>,
    measures: FxHashMap<MeasureKey, Size<f32>>,
}

impl LayoutState {
    accessors! {
        pub(crate) fn view(&self) -> Option<ViewportMetrics> = self.viewport.filter(|_| self.popup.is_none());
        pub(crate) fn root_ids(&self) -> impl Iterator<Item = NodeId> + '_ = self.roots.iter().copied();
        fn direction(&self, node: NodeId) -> Direction = self.nodes[node].direction.unwrap_or(self.root_direction);
        pub(crate) fn spawn(&mut self, id: NodeId) -> () = {
            self.nodes.insert(id, LayoutNode::default());
            self.roots.insert(id);
        };
        pub(crate) fn reorder_children(&mut self, parent: NodeId, children: impl IntoIterator<Item = NodeId>) -> () = {
            let existing = &mut self.nodes[parent].children;
            existing.clear();
            existing.extend(children);
        };
        pub(crate) fn invalidate(&mut self, id: NodeId, flags: DirtyFlags) -> () = {
            if flags.contains(DirtyFlags::LAYOUT) {
                *self.pending.entry(id).or_default() |= flags.contains(DirtyFlags::STYLE);
            }
        };
        pub(crate) fn remove(&mut self, id: NodeId) -> () = {
            if let Some(parent) = self.nodes.remove(id).and_then(|node| node.parent)
                && let Some(node) = self.nodes.get_mut(parent) {
                node.children.retain(|child| *child != id);
            }
            self.roots.remove(&id);
            self.pending.remove(&id);
            self.relative.remove(&id);
        };
        pub(crate) fn scroll_limit(&self, id: NodeId, bounds: Rect) -> Option<[f32; 2]> = {
            self.viewport?;
            let layout = self.nodes.get(id)?.measured;
            if (layout.size.width, layout.size.height) != (bounds.width, bounds.height) { return None; }
            let sign = if self.direction(id).is_rtl() { -1.0 } else { 1.0 };
            Some([sign * layout.scroll_width(), layout.scroll_height()])
        };
    }

    pub(crate) fn reparent(&mut self, child: NodeId, parent: Option<NodeId>) {
        let old = std::mem::replace(&mut self.nodes[child].parent, parent);
        if let Some(old) = old {
            self.nodes[old].children.retain(|id| *id != child);
        }
        if let Some(parent) = parent {
            self.nodes[parent].children.push(child);
            self.roots.remove(&child);
        } else {
            self.roots.insert(child);
        }
    }

    fn sync(
        &mut self,
        styles: &SecondaryMap<NodeId, NodeStyle>,
        text_styles: &SecondaryMap<NodeId, TextStyle>,
        viewport: ViewportMetrics,
        root_direction: Direction,
    ) -> bool {
        let mut changed_units = UnitFlags::VIEWPORT;
        if let Some(last) = self.viewport {
            changed_units.set(UnitFlags::VIEWPORT, last.size != viewport.size);
            changed_units.set(UnitFlags::SAFE_AREA, last.safe_area != viewport.safe_area);
            let font_changed = last.root_font_size != viewport.root_font_size;
            changed_units.set(UnitFlags::ROOT_FONT | UnitFlags::TEXT_REM, font_changed);
        }
        if !changed_units.is_empty() {
            for (&node, &units) in &self.relative {
                let changed = units & changed_units;
                if !changed.is_empty() {
                    *self.pending.entry(node).or_default() |= changed != UnitFlags::TEXT_REM;
                }
            }
        }
        let nodes = &mut self.nodes;
        let at_origin = |node| (node, Point::ZERO);
        let stack = &mut self.stack;
        stack.clear();
        let pending = &mut self.pending;
        stack.extend(
            pending
                .iter()
                .filter_map(|(&node, &style)| style.then_some(at_origin(node))),
        );
        if std::mem::replace(&mut self.root_direction, root_direction) != root_direction {
            stack.extend(self.roots.iter().copied().map(at_origin));
        }
        while let Some((node, _)) = stack.pop() {
            let previous = nodes[node].direction;
            let inherited = nodes[node].parent.and_then(|p| nodes[p].direction);
            let direction = styles[node]
                .direction
                .resolve(inherited.unwrap_or(root_direction));
            if previous != Some(direction) {
                nodes[node].direction = Some(direction);
                pending.insert(node, true);
                stack.extend(nodes[node].children.iter().copied().map(at_origin));
            }
        }
        let solve_roots = &mut self.solve_roots;
        solve_roots.clear();
        let resize = changed_units.contains(UnitFlags::VIEWPORT);
        for (&node, &style_dirty) in &*pending {
            let mut units = if style_dirty {
                let direction = nodes[node].direction.unwrap_or(root_direction);
                styles[node].layout_units(direction, viewport)
            } else {
                self.relative.get(&node).copied().unwrap_or_default()
            };
            let font = text_styles.get(node).map(|style| style.font_size);
            units.set(UnitFlags::TEXT_REM, matches!(font, Some(Length::Rem(_))));
            if units.is_empty() {
                self.relative.remove(&node);
            } else {
                self.relative.insert(node, units);
            }
            let (mut next, mut schedule) = (Some(node), !resize);
            while let Some(node) = next {
                // A later enclosing solve must restore the placement of any locally solved root.
                nodes[node].cache.clear();
                next = nodes[node].parent;
                // A changed boundary style needs its parent to place the new outer box.
                let is_boundary = || {
                    styles[node].layout_boundary()
                        && pending.get(&node) != Some(&true)
                        && nodes[node].measured.size != Size::ZERO
                };
                if schedule && (next.is_none() || is_boundary()) {
                    solve_roots.insert(node);
                    schedule = false;
                }
            }
        }
        resize
    }
}

impl UiTree {
    pub(crate) fn text_layout_inputs(&self, id: NodeId) -> (Rect, ResolvedTextStyle<'_>) {
        let state = &self.layout;
        let layout = state.nodes[id].measured;
        let font_size = state
            .viewport
            .map_or(DEFAULT_ROOT_FONT_SIZE, |v| v.root_font_size);
        let bounds = inset_rect(self.bounds[id], layout.padding + layout.border);
        let style = TextStyle::defaulted(self.text_style(id)).resolve(
            state.direction(id),
            self.root_locale.as_ref(),
            font_size,
        );
        (bounds, style)
    }

    /// Content box in layout coordinates before visual transforms and scrolling.
    pub fn content_bounds(&self, id: NodeId) -> Option<Rect> {
        let layout = self.layout.nodes.get(id)?.measured;
        Some(inset_rect(self.bounds(id)?, layout.padding + layout.border))
    }

    /// Margin, border, padding, and content boxes in surface coordinates.
    pub fn box_model(&self, id: NodeId) -> Option<BoxModel> {
        let state = &self.layout;
        let layout = state.nodes.get(id)?.measured;
        let border = self.bounds(id)?;
        let padding = inset_rect(border, layout.border);
        let boxes = [
            inset_rect(border, layout.margin.map(|v| -v)),
            border,
            padding,
            inset_rect(padding, layout.padding),
        ];
        let world = self.node_to_surface(id)?;
        let [margin, border, padding, content] = boxes.map(|rect| world.bounds(rect));
        Some(BoxModel {
            margin,
            border,
            padding,
            content,
        })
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
        ResolvedTextStyle<'_>,
        Size<Option<f32>>,
        Size<AvailableSpace>,
    ) -> Size<f32>,
) {
    if tree.layout.text_input.take().is_some() {
        tree.invalidate_text_measurements();
    }
    layout_surface(
        tree,
        metrics,
        None,
        |id, kind, style, known, available, _| measure(id, kind, style, known, available),
        |_, _| {},
    );
}

/// Lays out dirty branches using native text measurement and current font metrics.
pub fn layout_tree_with_text(
    tree: &mut UiTree,
    metrics: ViewportMetrics,
    text: &mut TextLayoutCache,
    scale: f32,
) {
    layout_tree_with_text_and_measure(tree, metrics, text, scale, |_, _, _, _, _| Size::ZERO);
}

/// Uses native text for text leaves and a caller measure for other leaf kinds.
pub fn layout_tree_with_text_and_measure(
    tree: &mut UiTree,
    metrics: ViewportMetrics,
    text: &mut TextLayoutCache,
    scale: f32,
    measure: impl FnMut(
        NodeId,
        &NodeKind,
        ResolvedTextStyle<'_>,
        Size<Option<f32>>,
        Size<AvailableSpace>,
    ) -> Size<f32>,
) {
    layout_with_text(tree, metrics, None, text, scale, measure);
}

/// Measures a native popup root against the monitor's logical working area.
pub fn layout_popup_tree_with_text(
    tree: &mut UiTree,
    metrics: ViewportMetrics,
    root: NodeId,
    placement: Placement,
    text: &mut TextLayoutCache,
    scale: f32,
) {
    layout_popup_tree_with_text_and_measure(
        tree,
        metrics,
        root,
        placement,
        text,
        scale,
        |_, _, _, _, _| Size::ZERO,
    );
}

/// Measures a native popup with the same text and custom leaf measurement as a regular surface.
pub fn layout_popup_tree_with_text_and_measure(
    tree: &mut UiTree,
    metrics: ViewportMetrics,
    root: NodeId,
    placement: Placement,
    text: &mut TextLayoutCache,
    scale: f32,
    measure: impl FnMut(
        NodeId,
        &NodeKind,
        ResolvedTextStyle<'_>,
        Size<Option<f32>>,
        Size<AvailableSpace>,
    ) -> Size<f32>,
) {
    layout_with_text(tree, metrics, Some((root, placement)), text, scale, measure);
}

fn layout_with_text(
    tree: &mut UiTree,
    metrics: ViewportMetrics,
    popup: Option<(NodeId, Placement)>,
    text: &mut TextLayoutCache,
    scale: f32,
    mut measure: impl FnMut(
        NodeId,
        &NodeKind,
        ResolvedTextStyle<'_>,
        Size<Option<f32>>,
        Size<AvailableSpace>,
    ) -> Size<f32>,
) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    text.bind_tree(tree, scale);
    let stamp = (text.font_scope(), scale);
    if tree.layout.text_input.replace(stamp) != Some(stamp) && tree.layout.viewport.is_some() {
        tree.invalidate_text_measurements();
    }
    let mut editors = smallvec::SmallVec::<[NodeId; 8]>::new();
    layout_surface(
        tree,
        metrics,
        popup,
        |id, kind, style, known, available, presentation| {
            if let (Some(width), Some(height)) = (known.width, known.height) {
                return Size { width, height };
            }
            let measured = if let Some(content) = kind.text_content() {
                // Taffy derives this content width from the known border box and its insets.
                let (width, height) = text.measure_presented(
                    id,
                    content,
                    style,
                    available.width,
                    scale,
                    presentation,
                );
                Size { width, height }
            } else {
                measure(id, kind, style, known, available)
            };
            Size {
                width: known.width.unwrap_or(measured.width),
                height: known.height.unwrap_or(measured.height),
            }
        },
        |id, edit| {
            if edit {
                editors.push(id);
            }
        },
    );
    for id in editors {
        if tree.focused() != Some(id) {
            let _ = text.refresh_editor(tree, tree.interaction_root(id), id);
        }
    }
    if let Some(id) = tree.focused() {
        let root = tree
            .focus_surface(crate::SeatId::PRIMARY)
            .unwrap_or_else(|| tree.interaction_root(id));
        text.reveal_focused_editor(tree, root, id);
    }
}

fn layout_surface(
    tree: &mut UiTree,
    metrics: ViewportMetrics,
    popup: Option<(NodeId, Placement)>,
    mut measure: impl FnMut(
        NodeId,
        &NodeKind,
        ResolvedTextStyle<'_>,
        Size<Option<f32>>,
        Size<AvailableSpace>,
        TextPresentation,
    ) -> Size<f32>,
    mut on_layout: impl FnMut(NodeId, bool),
) {
    let metrics = metrics.normalized();
    let layout = &mut tree.layout;
    let popup = popup.filter(|(id, _)| layout.nodes.contains_key(*id));
    if layout.popup != popup {
        for (id, _) in layout.popup.into_iter().chain(popup) {
            if layout.nodes.contains_key(id) {
                layout.invalidate(id, DirtyFlags::LAYOUT);
            }
        }
        layout.popup = popup;
    }
    if layout.viewport == Some(metrics)
        && layout.pending.is_empty()
        && tree.root_direction == layout.root_direction
    {
        tree.reconcile_active_pointer_hover();
        return;
    }
    let viewport_changed = layout.viewport != Some(metrics);
    tree.dirty_visuals |= viewport_changed;
    let direction = tree.root_direction;
    let resize = layout.sync(&tree.styles, &tree.text_styles, metrics, direction);
    let (width, height) = metrics.size;
    let viewport = Size { width, height };
    let (locale, font_size) = (tree.root_locale.as_ref(), metrics.root_font_size);
    let LayoutState {
        nodes,
        stack,
        roots,
        solve_roots,
        measures,
        ..
    } = layout;
    let candidates = if resize { &*roots } else { &*solve_roots };
    let mut bounds_changed = false;
    let mut clamp_scroll = smallvec::SmallVec::<[NodeId; 8]>::new();
    for &root in candidates {
        let parent = nodes[root].parent;
        if has_enclosing_solve(nodes, root, candidates) {
            continue;
        }
        let available = parent.map_or_else(|| viewport, |_| nodes[root].measured.size);
        // Content and style stay fixed during this solve.
        measures.clear();
        let mut leaf = |input, id: NodeId, style: &Style| {
            let intrinsic = |known: Size<Option<f32>>, space: Size<AvailableSpace>| {
                let bits = [known.width, known.height].map(|value| value.map(f32::to_bits));
                let key = (id, bits, [space.width, space.height].map(space_key));
                *measures.entry(key).or_insert_with(|| {
                    let authored = TextStyle::defaulted(tree.text_styles.get(id));
                    let style = authored.resolve(style.direction, locale, font_size);
                    let presentation = if tree.kinds[id].text_content().is_some() {
                        TextPresentation::resolve(
                            id,
                            &tree.links,
                            &tree.semantics,
                            &tree.text_edits,
                        )
                    } else {
                        TextPresentation::default()
                    };
                    measure(id, &tree.kinds[id], style, known, space, presentation)
                        .map(|extent| extent.max(0.0))
                })
            };
            compute_leaf_layout(input, style, |_, _| 0.0, intrinsic)
        };
        let popup = tree
            .layers
            .placement(root)
            .or(popup.filter(|(node, _)| *node == root));
        let capped = popup.map(|(_, placement)| {
            let [limited_width, limited_height] =
                placement.max_size(Rect::new(0.0, 0.0, width, height));
            (
                root,
                Size {
                    width: limited_width,
                    height: limited_height,
                },
            )
        });
        let available = capped.map_or_else(
            || available.map(AvailableSpace::Definite),
            |(_, size)| {
                size.map(|cap| cap.map_or(AvailableSpace::MaxContent, AvailableSpace::Definite))
            },
        );
        let fixed_root = parent.map(|_| (root, nodes[root].measured.size));
        let mut solve = Solve {
            nodes,
            styles: &tree.styles,
            viewport: metrics,
            root_direction: direction,
            capped,
            fixed_root,
            measure: &mut leaf,
            a11y_dirty: &mut tree.a11y_dirty,
        };
        compute_root_layout(&mut solve, taffy_id(root), available);
        if parent.is_some() {
            // The enclosing layout still owns the boundary's outer rectangle.
            nodes[root].cache.clear();
            if tree.scroll_offsets.get(root).is_some() {
                clamp_scroll.push(root);
            }
            let Rect { x, y, .. } = tree.bounds[root];
            stack.extend(
                nodes[root]
                    .children
                    .iter()
                    .map(|&child| (child, Point { x, y })),
            );
        } else {
            stack.push((root, Point::ZERO));
        }
        while let Some((node, origin)) = stack.pop() {
            let layout = nodes[node].measured;
            let position = origin + layout.location;
            let Size { width, height } = layout.size;
            let bounds = Rect::new(position.x, position.y, width, height);
            if update(&mut tree.bounds[node], bounds) {
                bounds_changed = true;
                tree.a11y_dirty
                    .insert(node, crate::semantics::A11yChange::Full);
                tree.dirty_visuals = true;
            }
            on_layout(node, tree.text_edits.get(node).is_some());
            if tree.scroll_offsets.get(node).is_some() {
                clamp_scroll.push(node);
            }
            stack.extend(nodes[node].children.iter().map(|&child| (child, position)));
        }
    }
    layout.viewport = Some(metrics);
    layout.pending.clear();
    for node in clamp_scroll {
        tree.reclamp_scroll(node);
    }
    if bounds_changed {
        tree.invalidate_affines();
    }
    if bounds_changed || viewport_changed {
        tree.invalidate_pointer_geometry();
    }
    tree.reconcile_active_pointer_hover();
    tree.track_observation(|stats| stats.layout_passes += 1);
}

accessors! {
    // Intrinsic constraints sit outside the full range of f32 bit patterns.
    fn space_key(space: AvailableSpace) -> u64 = match space {
        AvailableSpace::Definite(value) => u64::from(value.to_bits()),
        AvailableSpace::MinContent => 1 << 32,
        AvailableSpace::MaxContent => 1 << 33,
    };
    fn inset_rect(r: Rect, e: Edges<f32>) -> Rect = Rect::new(
        r.x + e.left, r.y + e.top,
        (r.width - e.left - e.right).max(0.0), (r.height - e.top - e.bottom).max(0.0),
    );
}
