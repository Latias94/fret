//! Incremental layout with a persistent Taffy mirror and per-solve leaf measurements.

use std::cell::Cell;

use bitflags::bitflags;
use fret_render::{FontScope, Rect, UiSurface};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use slotmap::{SecondaryMap, SparseSecondaryMap};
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
use crate::tree::{DirtyFlags, NodeId, NodeKind, UiTree, accessors, records, style::StyleColumns};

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
pub(crate) use grid::parse_grid_tracks;
pub(crate) mod scroll;
mod solve;
use solve::{
    Children, LayoutCaches, LayoutNode, PostState, ResolvedStyles, Solve, StyleLease, children_of,
    has_enclosing_solve, taffy_id,
};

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
        pub size: [f32; 2], pub safe_area: Edges<f32>, pub root_font_size: f32,
    }
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    pub enum LayoutDirection { #[default] Inherit, Ltr, Rtl, }
    #[derive(Clone, Copy, PartialEq, Default)]
    /// Logical horizontal edges with optional physical overrides.
    pub struct EdgeInsets {
        pub start: Length, pub end: Length, pub top: Length, pub bottom: Length,
        pub left: Option<Length>, pub right: Option<Length>,
    }
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    pub struct InlineEdgePrecedence(u8);
}

pub(crate) const DEFAULT_ROOT_FONT_SIZE: f32 = 16.0;

impl ViewportMetrics {
    accessors! {
        pub fn new(size: [f32; 2]) -> Self = Self { size, safe_area: Edges::default(), root_font_size: DEFAULT_ROOT_FONT_SIZE }.normalized();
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
            size: self.size.map(extent),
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
        fn physical(self, direction: Direction, precedence: InlineEdgePrecedence) -> Edges<Length> = {
            let (left, right) = if direction.is_rtl() { (self.end, self.start) } else { (self.start, self.end) };
            let (left_bit, right_bit) = if direction.is_rtl() { (2, 1) } else { (0, 3) };
            let choose = |bit: u8, physical: Option<Length>, logical| if (precedence.0 & (1_u8 << bit)) != 0_u8 {
                logical
            } else { physical.unwrap_or(logical) };
            Edges { left: choose(left_bit, self.left, left), right: choose(right_bit, self.right, right), top: self.top, bottom: self.bottom }
        };
    }
}

impl InlineEdgePrecedence {
    /// Compares cascade order so newer logical edges override their mapped physical edges in either direction.
    pub fn from_order([start, end, left, right]: [usize; 4]) -> Self {
        let wins = [start > left, start > right, end > left, end > right];
        Self(
            wins.into_iter()
                .enumerate()
                .fold(0, |bits, (index, wins)| bits | (u8::from(wins) << index)),
        )
    }
}

impl UiTree {
    pub(crate) fn resolve_hit_slop(&self, id: NodeId, slop: EdgeInsets, size: Rect) -> Edges<f32> {
        let direction = self.styles.layout[id]
            .direction
            .resolve(self.layout.direction(id));
        let viewport = self
            .layout
            .viewport
            .unwrap_or_else(|| ViewportMetrics::new([0.0, 0.0]));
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
        } = slop.physical(direction, InlineEdgePrecedence::default());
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
    pub(crate) fn is_finite(self) -> bool {
        match self {
            Self::Auto => true,
            Self::Px(value)
            | Self::Percent(value)
            | Self::Vw(value)
            | Self::Vh(value)
            | Self::Vmin(value)
            | Self::Vmax(value)
            | Self::Rem(value)
            | Self::SafeInset(_, value) => value.is_finite(),
        }
    }

    fn absolute(self) -> bool {
        !matches!(self, Self::Auto | Self::Percent(_)) && self.is_finite()
    }

    fn to_taffy<T: From<LengthPercentage>>(
        self,
        (view, direction, units): (ViewportMetrics, Direction, &Cell<UnitFlags>),
        automatic: T,
    ) -> T {
        use Direction::{Ltr, Rtl};
        use SafeEdge::*;
        if !self.is_finite() {
            return automatic;
        }
        let [width, height] = view.size;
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
        if px.is_finite() {
            LengthPercentage::length(px).into()
        } else {
            automatic
        }
    }
}

impl StyleColumns {
    fn to_taffy(
        &self,
        id: NodeId,
        direction: Direction,
        viewport: ViewportMetrics,
    ) -> (Style, UnitFlags) {
        let layout = &self.layout[id];
        let flags = &self.flags[id];
        let units = Cell::default();
        let context = (viewport, direction, &units);
        let percentage = |value: Length| value.to_taffy(context, length(0.0));
        let length_auto = |value: Length| value.to_taffy(context, LengthPercentageAuto::auto());
        let size = Size {
            width: length_auto(layout.width),
            height: length_auto(layout.height),
        };
        let contain = if flags.clip_axes() == [true; 2]
            && layout.width.absolute()
            && layout.height.absolute()
        {
            Contain::LAYOUT
        } else {
            Contain::NONE
        };
        let limits = |width, height| {
            Size { width, height }.map(|value: Length| value.to_taffy(context, auto()))
        };
        let min_size = limits(layout.min_width, layout.min_height);
        let max_size = limits(layout.max_width, layout.max_height);
        let overflow = Point {
            x: flags.overflow_x,
            y: flags.overflow_y,
        }
        .map(|overflow| {
            if flags.clip_children() && overflow == Overflow::Visible {
                Overflow::Hidden
            } else {
                overflow
            }
        });
        let gap = percentage(layout.gap);
        let tracks =
            |tracks: &[GridTrack]| tracks.iter().map(|track| track.resolve(context)).collect();
        let grid = self.grid.get(id);
        let [padding_order, margin_order, inset_order] =
            self.edge_precedence.get(id).copied().unwrap_or_default();
        let [left, right, top, bottom] = self.layout_border(id).sanitized().0;
        let style = Style {
            size: size.map(Dimension::from),
            direction,
            min_size,
            max_size,
            aspect_ratio: self
                .aspect_ratio
                .get(id)
                .copied()
                .filter(|ratio| ratio.is_finite() && *ratio > 0.0),
            contain,
            overflow,
            display: flags.display,
            flex_direction: layout.flex_direction,
            flex_wrap: layout.flex_wrap,
            flex_grow: layout.flex_grow,
            flex_shrink: layout.flex_shrink,
            grid_template_rows: grid.map_or_else(Vec::new, |grid| tracks(&grid.grid_template_rows)),
            grid_template_columns: grid
                .map_or_else(Vec::new, |grid| tracks(&grid.grid_template_columns)),
            align_items: layout.align_items,
            align_self: layout.align_self,
            justify_content: layout.justify_content,
            position: match layout.position {
                Position::Relative => taffy::Position::Relative,
                Position::Absolute => taffy::Position::Absolute,
            },
            inset: self
                .inset
                .get(id)
                .copied()
                .unwrap_or_default()
                .physical(direction, inset_order)
                .map(length_auto),
            padding: self
                .padding
                .get(id)
                .copied()
                .unwrap_or(EdgeInsets::ZERO)
                .physical(direction, padding_order)
                .map(percentage),
            margin: self
                .margin
                .get(id)
                .copied()
                .unwrap_or(EdgeInsets::ZERO)
                .physical(direction, margin_order)
                .map(length_auto),
            border: Edges {
                left,
                right,
                top,
                bottom,
            }
            .map(length),
            gap: Size::ZERO.map(|_| gap),
            ..Style::DEFAULT
        };
        (style, units.get())
    }
}

type MeasureKey = (NodeId, [Option<u32>; 2], [u64; 2]);

const WARM_SCRATCH_CAPACITY: usize = 64;

#[derive(Debug, Default)]
pub(crate) struct LayoutState {
    nodes: SecondaryMap<NodeId, LayoutNode>,
    children: Children,
    caches: LayoutCaches,
    styles: StyleLease,
    roots: FxHashSet<NodeId>,
    // True means the pending node also needs a style sync.
    pending: FxHashMap<NodeId, bool>,
    viewport: Option<ViewportMetrics>,
    pub(crate) clip_scale: Option<f32>,
    text_input: Option<(FontScope, f32)>,
    popup: Option<(NodeId, Placement)>,
    relative: FxHashMap<NodeId, UnitFlags>,
    root_direction: Direction,
    stack: Vec<NodeId>,
    changed: Vec<NodeId>,
    solve_roots: FxHashSet<NodeId>,
    measures: FxHashMap<MeasureKey, Size<f32>>,
}

impl LayoutState {
    accessors! {
        pub(crate) fn view(&self) -> Option<ViewportMetrics> = self.viewport.filter(|_| self.popup.is_none());
        pub(crate) fn parent(&self, id: NodeId) -> Option<NodeId> = self.nodes.get(id)?.parent;
        pub(crate) fn root_ids(&self) -> impl Iterator<Item = NodeId> + '_ = self.roots.iter().copied();
        pub(crate) fn direction(&self, node: NodeId) -> Direction = self.nodes[node].direction.unwrap_or(self.root_direction);
        pub(crate) fn invalidate(&mut self, id: NodeId, flags: DirtyFlags) -> () = {
            if flags.contains(DirtyFlags::LAYOUT) {
                *self.pending.entry(id).or_default() |= flags.contains(DirtyFlags::STYLE);
            }
        };
        pub(crate) fn scroll_limit(&self, id: NodeId, bounds: Rect) -> Option<[f32; 2]> = {
            self.viewport?;
            let layout = self.nodes.get(id)?.measured;
            if (layout.size.width, layout.size.height) != (bounds.width, bounds.height) { return None; }
            let sign = if self.direction(id).is_rtl() { -1.0 } else { 1.0 };
            Some([sign * layout.scroll_width(), layout.scroll_height()])
        };
    }

    pub(crate) fn spawn(&mut self, id: NodeId, parent: Option<NodeId>) {
        self.nodes.insert(
            id,
            LayoutNode {
                parent,
                ..LayoutNode::default()
            },
        );
        if let Some(parent) = parent {
            self.attach_child(parent, id);
        } else {
            self.roots.insert(id);
        }
    }

    pub(crate) fn remove(&mut self, id: NodeId) {
        if let Some(node) = self.nodes.remove(id) {
            if let Some(parent) = node.parent {
                self.detach_child(parent, id);
            }
            self.styles.remove(id, node.style);
        }
        self.children.remove(id);
        self.caches.remove(id);
        self.roots.remove(&id);
        self.pending.remove(&id);
        self.relative.remove(&id);
    }

    pub(crate) fn reparent(&mut self, child: NodeId, parent: Option<NodeId>) {
        let old = std::mem::replace(&mut self.nodes[child].parent, parent);
        if let Some(old) = old {
            self.detach_child(old, child);
        }
        if let Some(parent) = parent {
            self.attach_child(parent, child);
            self.roots.remove(&child);
        } else {
            self.roots.insert(child);
        }
    }

    pub(crate) fn reorder_children(
        &mut self,
        parent: NodeId,
        children: impl IntoIterator<Item = NodeId>,
    ) {
        let mut children = children.into_iter().peekable();
        if children.peek().is_none() {
            self.children.remove(parent);
        } else {
            let existing = self
                .children
                .entry(parent)
                .expect("live parent")
                .or_default();
            existing.clear();
            existing.extend(children);
        }
    }

    fn attach_child(&mut self, parent: NodeId, child: NodeId) {
        self.children
            .entry(parent)
            .expect("live parent")
            .or_default()
            .push(child);
    }

    fn detach_child(&mut self, parent: NodeId, child: NodeId) {
        if let Some(children) = self.children.get_mut(parent) {
            children.retain(|id| *id != child);
            if children.is_empty() {
                self.children.remove(parent);
            }
        }
    }

    fn sync(
        &mut self,
        styles: &StyleColumns,
        text_styles: &SparseSecondaryMap<NodeId, TextStyle>,
        viewport: ViewportMetrics,
        root_direction: Direction,
        resolved: &mut ResolvedStyles,
        cold: bool,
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
        let stack = &mut self.stack;
        stack.clear();
        let pending = &mut self.pending;
        stack.extend(
            pending
                .iter()
                .filter_map(|(&node, &style)| style.then_some(node)),
        );
        if std::mem::replace(&mut self.root_direction, root_direction) != root_direction {
            stack.extend(self.roots.iter().copied());
        }
        while let Some(node) = stack.pop() {
            let previous = nodes[node].direction;
            let inherited = nodes[node].parent.and_then(|p| nodes[p].direction);
            let direction = styles.layout[node]
                .direction
                .resolve(inherited.unwrap_or(root_direction));
            if previous != Some(direction) {
                nodes[node].direction = Some(direction);
                pending.insert(node, true);
                stack.extend_from_slice(children_of(&self.children, node));
            }
        }
        let solve_roots = &mut self.solve_roots;
        solve_roots.clear();
        let resize = changed_units.contains(UnitFlags::VIEWPORT);
        for (&node, &style_dirty) in &*pending {
            let mut units = if style_dirty {
                let entry = &mut nodes[node];
                let direction = entry.direction.unwrap_or(root_direction);
                let (style, units) = styles.to_taffy(node, direction, viewport);
                let old = if cold {
                    Default::default()
                } else {
                    entry.style
                };
                entry.style = resolved.sync(node, old, style);
                self.caches.contained.remove(node);
                units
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
            nodes[node].queue_post(node, &mut self.changed);
            let (mut next, mut schedule) = (Some(node), !resize);
            while let Some(node) = next {
                // A later enclosing solve must restore the placement of any locally solved root.
                self.caches.clear(node);
                next = nodes[node].parent;
                // A changed boundary style needs its parent to place the new outer box.
                let is_boundary = || {
                    self.caches.contained.contains_key(node)
                        && pending.get(&node) != Some(&true)
                        && nodes[node].measured.size != Size::ZERO
                };
                if schedule && (next.is_none() || is_boundary()) {
                    solve_roots.insert(node);
                    schedule = false;
                }
            }
        }
        if cold && self.viewport.is_some() {
            for (node, entry) in nodes.iter_mut() {
                if pending.get(&node) != Some(&true) {
                    let direction = entry.direction.unwrap_or(root_direction);
                    let (style, _) = styles.to_taffy(node, direction, viewport);
                    entry.style = resolved.sync(node, Default::default(), style);
                }
            }
        }
        resize
    }
}

impl UiTree {
    pub(crate) fn text_layout_inputs(&self, id: NodeId) -> (Rect, ResolvedTextStyle<'_>) {
        self.text_layout_inputs_at(id, self.bounds(id).unwrap_or_default())
    }

    pub(crate) fn text_layout_inputs_at(
        &self,
        id: NodeId,
        outer: Rect,
    ) -> (Rect, ResolvedTextStyle<'_>) {
        let state = &self.layout;
        let layout = state.nodes[id].measured;
        let font_size = state
            .viewport
            .map_or(DEFAULT_ROOT_FONT_SIZE, |v| v.root_font_size);
        let bounds = inset_rect(outer, layout.padding + layout.border);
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

    pub(crate) fn text_content_clip(
        &self,
        id: NodeId,
        outer: Rect,
    ) -> Option<fret_render::ClipShape> {
        let layout = self.layout.nodes.get(id)?.measured;
        let content = layout.padding + layout.border;
        let border = self.styles.painted_border(id).sanitized();
        let insets = [content.left, content.right, content.top, content.bottom];
        let edges = fret_render::BorderWidths(std::array::from_fn(|i| insets[i].max(border.0[i])));
        (edges != border).then(|| {
            fret_render::ClipShape::padding_box(outer, Default::default(), edges, [true; 2])
        })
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

type MeasureLeaf<'a> = dyn FnMut(
        NodeId,
        &NodeKind,
        ResolvedTextStyle<'_>,
        Size<Option<f32>>,
        Size<AvailableSpace>,
    ) -> Size<f32>
    + 'a;

/// Options for an incremental layout pass in logical pixels.
pub struct LayoutPass<'a> {
    metrics: ViewportMetrics,
    text: Option<(&'a mut TextLayoutCache, f32)>,
    snap: LayoutSnap,
    popup: Option<(NodeId, Placement)>,
    measure: Option<&'a mut MeasureLeaf<'a>>,
}

enum LayoutSnap {
    TextScale,
    Surface(Option<f32>),
}

impl std::fmt::Debug for LayoutPass<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LayoutPass")
            .field("metrics", &self.metrics)
            .field("popup", &self.popup)
            .field("scale", &self.text.as_ref().map(|(_, scale)| scale))
            .finish_non_exhaustive()
    }
}

impl<'a> LayoutPass<'a> {
    pub fn new(metrics: ViewportMetrics) -> Self {
        Self {
            metrics,
            text: None,
            snap: LayoutSnap::TextScale,
            popup: None,
            measure: None,
        }
    }

    #[must_use]
    pub fn with_text(mut self, cache: &'a mut TextLayoutCache, scale: f32) -> Self {
        self.text = Some((cache, scale));
        self
    }

    /// Match the surface's geometric pixel snapping independently of the text raster scale.
    /// Without a surface, layout assumes a screen overlay with the scale passed to `with_text`.
    #[must_use]
    pub fn for_surface(mut self, surface: UiSurface) -> Self {
        self.snap = LayoutSnap::Surface(match surface {
            UiSurface::ScreenOverlay { scale_factor, .. } => Some(scale_factor),
            _ => None,
        });
        self
    }

    /// Measures a native popup against its monitor's logical working area.
    #[must_use]
    pub fn for_popup(mut self, root: NodeId, placement: Placement) -> Self {
        self.popup = Some((root, placement));
        self
    }

    /// Measures leaves not handled by native text layout. Mark the leaf with
    /// [`DirtyFlags::LAYOUT`] when external measurement inputs change.
    #[must_use]
    pub fn with_measure(mut self, measure: &'a mut MeasureLeaf<'a>) -> Self {
        self.measure = Some(measure);
        self
    }
}

impl UiTree {
    /// Lays out pending branches and publishes the resulting input geometry.
    pub fn layout(&mut self, pass: LayoutPass<'_>) {
        let LayoutPass {
            metrics,
            popup,
            text,
            snap,
            mut measure,
        } = pass;
        let clip_scale = match snap {
            LayoutSnap::TextScale => Some(text.as_ref().map_or(1.0, |(_, scale)| *scale)),
            LayoutSnap::Surface(scale) => scale,
        }
        .map(|scale| {
            if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                1.0
            }
        });
        if self.layout.clip_scale != clip_scale {
            self.layout.clip_scale = clip_scale;
            self.dirty_visuals = true;
            self.invalidate_pointer_geometry();
        }
        let measure = |id, kind: &NodeKind, style: ResolvedTextStyle<'_>, known, available| {
            measure.as_deref_mut().map_or(Size::ZERO, |measure| {
                measure(id, kind, style, known, available)
            })
        };
        if let Some((cache, scale)) = text {
            layout_with_text(self, metrics, popup, cache, scale, measure);
        } else {
            if self.layout.text_input.take().is_some() {
                self.invalidate_text_measurements();
            }
            let mut measure = measure;
            layout_surface(
                self,
                metrics,
                popup,
                |id, kind, style, known, available, _| measure(id, kind, style, known, available),
                |_, _| {},
            );
        }
    }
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
    let tree_id = tree.id();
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
                    (tree_id, id),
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
            let root = tree.interaction_root(id);
            let _ = text.refresh_editor(tree, root, id);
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
    let (mut resolved, cold) = layout.styles.checkout();
    let resize = layout.sync(
        &tree.styles,
        &tree.text_styles,
        metrics,
        direction,
        &mut resolved,
        cold,
    );
    let [width, height] = metrics.size;
    let viewport = Size { width, height };
    let (locale, font_size) = (tree.root_locale.as_ref(), metrics.root_font_size);
    let LayoutState {
        nodes,
        children,
        caches,
        changed,
        roots,
        solve_roots,
        measures,
        ..
    } = layout;
    let candidates = if resize { &*roots } else { &*solve_roots };
    for &root in candidates {
        let parent = nodes[root].parent;
        if has_enclosing_solve(nodes, root, candidates) {
            continue;
        }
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
        let capped = popup.filter(|_| parent.is_none()).map(|(_, placement)| {
            let [limited_width, limited_height] =
                placement.max_size(Rect::new(0.0, 0.0, width, height));
            Size {
                width: limited_width,
                height: limited_height,
            }
        });
        let available = capped.map_or_else(
            || viewport.map(AvailableSpace::Definite),
            |size| size.map(|cap| cap.map_or(AvailableSpace::MaxContent, AvailableSpace::Definite)),
        );
        resolved.prepare_popup(root, nodes[root].style, capped);
        let popup = resolved.popup_style(root).map(|style| (root, style));
        let contained = caches.contained.get(root).copied();
        let mut solve = Solve {
            nodes,
            children,
            styles: &resolved,
            popup,
            kinds: &tree.kinds,
            flags: &tree.styles.flags,
            caches,
            changed,
            measure: &mut leaf,
            a11y_changes: &mut tree.a11y_changes,
        };
        if let Some(input) = contained.filter(|_| parent.is_some()) {
            solve.compute_contained(root, input);
        } else {
            compute_root_layout(&mut solve, taffy_id(root), available);
        }
    }
    resolved.checkin();
    layout.viewport = Some(metrics);
    layout.pending.clear();
    layout.stack.shrink_to(WARM_SCRATCH_CAPACITY);
    layout.pending.shrink_to(WARM_SCRATCH_CAPACITY);
    layout.measures.clear();
    layout.measures.shrink_to(WARM_SCRATCH_CAPACITY);
    let bounds_changed = publish_layout(tree, &mut on_layout);
    if bounds_changed {
        tree.dirty_visuals = true;
        tree.invalidate_affines();
    }
    if bounds_changed || viewport_changed {
        tree.invalidate_pointer_geometry();
    }
    tree.reconcile_active_pointer_hover();
    tree.track_observation(|stats| stats.layout_passes += 1);
}

fn publish_layout(tree: &mut UiTree, on_layout: &mut impl FnMut(NodeId, bool)) -> bool {
    let mut changed = std::mem::take(&mut tree.layout.changed);
    let mut bounds_changed = false;
    for id in changed.drain(..) {
        let Some(entry) = tree.layout.nodes.get_mut(id) else {
            continue;
        };
        entry.post = PostState::Clean;
        let Point { x, y } = entry.measured.location;
        let Size { width, height } = entry.measured.size;
        bounds_changed |= tree.write_local_bounds(id, Rect::new(x, y, width, height));
        on_layout(id, tree.text_edits.get(id).is_some());
        if tree.scroll_offsets.contains_key(id) {
            tree.reclamp_scroll(id);
        }
    }
    changed.shrink_to(WARM_SCRATCH_CAPACITY);
    tree.layout.changed = changed;
    bounds_changed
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NodeStyle;

    #[test]
    fn post_walk_skips_stable_branches_and_updates_descendants_of_moved_nodes() {
        let mut tree = UiTree::new();
        let fixed = |width, height| {
            NodeStyle::default().with(|style| {
                style.width = Length::Px(width);
                style.height = Length::Px(height);
            })
        };
        let root = tree.spawn(NodeKind::Box, fixed(200.0, 100.0));
        let stable = tree
            .spawn_child(root, NodeKind::Box, fixed(80.0, 20.0))
            .unwrap();
        for _ in 0..32 {
            tree.spawn_child(stable, NodeKind::Box, fixed(2.0, 2.0))
                .unwrap();
        }
        let moved = tree
            .spawn_child(root, NodeKind::Box, fixed(50.0, 30.0))
            .unwrap();
        let descendant = tree
            .spawn_child(moved, NodeKind::Box, fixed(5.0, 8.0))
            .unwrap();
        let metrics = ViewportMetrics::new([200.0, 100.0]);
        tree.layout(LayoutPass::new(metrics));
        assert_eq!(tree.bounds(descendant).unwrap().x, 80.0);

        tree.style_mut(moved, |style| style.inset.start = Length::Px(7.0))
            .unwrap();
        let mut visited = Vec::new();
        layout_surface(
            &mut tree,
            metrics,
            None,
            |_, _, _, _, _, _| Size::ZERO,
            |id, _| visited.push(id),
        );
        assert_eq!(
            tree.bounds(descendant),
            Some(Rect::new(87.0, 0.0, 5.0, 8.0))
        );
        visited.sort_unstable();
        assert_eq!(visited, [root, moved]);

        tree.set_text(descendant, "edited").unwrap();
        visited.clear();
        layout_surface(
            &mut tree,
            metrics,
            None,
            |_, _, _, _, _, _| Size::ZERO,
            |id, _| visited.push(id),
        );
        assert_eq!(visited, [descendant]);
    }
}
