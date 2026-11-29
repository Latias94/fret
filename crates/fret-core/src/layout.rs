//! Incremental layout with a persistent Taffy mirror and per-solve leaf measurements.

use std::{cell::Cell, iter::successors};

use bitflags::bitflags;
use fret_render::Rect;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use slotmap::SecondaryMap;
use taffy::geometry::Point;
use taffy::prelude::{Style, TaffyMaxContent, TaffyTree, TraversePartialTree, auto};
use taffy::style::{Contain, Dimension, LengthPercentage, LengthPercentageAuto};
use taffy::{CacheTree, NodeId as TaffyId, TaffyResult, compute_leaf_layout};

pub use taffy::geometry::{Rect as Edges, Size};
pub use taffy::prelude::{
    AlignItems, AlignSelf, AvailableSpace, Display, FlexDirection, FlexWrap, JustifyContent, fr,
    length,
};
pub use taffy::style::{Direction, Overflow};

use crate::behaviors::Placement;
use crate::text::{ResolvedTextStyle, TextStyle};
use crate::tree::{DirtyFlags, NodeId, NodeKind, NodeStyle, UiTree, accessors, records};
use crate::value::update;

/// A grid track size or repeated track definition.
pub type GridTrack = taffy::style::GridTemplateComponent<String>;

records! {
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    /// Positions a node relative to its parent or the viewport for a root.
    pub enum Position { #[default] Relative, Absolute, }
    #[derive(Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
    /// A logical length. `Percent` uses a ratio and viewport units use percentages.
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
        pub fn new(size: (f32, f32)) -> Self = Self { size, safe_area: Edges::default(), root_font_size: DEFAULT_ROOT_FONT_SIZE };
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
            Self::Percent(ratio) => return LengthPercentage::percent(ratio).into(),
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
    fn to_taffy(&self, direction: Direction, viewport: ViewportMetrics) -> (Style, UnitFlags) {
        let units = Cell::default();
        let context = (viewport, direction, &units);
        let percentage = |value: Length| value.to_taffy(context, length(0.0));
        let length_auto = |value: Length| value.to_taffy(context, LengthPercentageAuto::auto());
        let size = Size {
            width: length_auto(self.width),
            height: length_auto(self.height),
        };
        let (limits, contain) =
            if self.clips_children() && self.width.absolute() && self.height.absolute() {
                (size, Contain::LAYOUT)
            } else {
                (auto(), Contain::NONE)
            };
        let overflow = match (self.overflow, self.clip_children) {
            (Overflow::Visible, true) => Overflow::Hidden,
            (overflow, _) => overflow,
        };
        let gap = percentage(self.gap);
        let style = Style {
            size: size.map(Dimension::from),
            direction,
            min_size: limits,
            max_size: limits,
            contain,
            overflow: Point::ZERO.map(|_| overflow),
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
            inset: self.inset.physical(direction).map(length_auto),
            padding: self.padding.physical(direction).map(percentage),
            margin: self.margin.physical(direction).map(length_auto),
            border: length(self.border_width),
            gap: Size::ZERO.map(|_| gap),
            ..Style::DEFAULT
        };
        (style, units.get())
    }
}

type NodeContext = (NodeId, Option<Direction>);
type Mirror = TaffyTree<NodeContext>;
type MeasureKey = (NodeId, [Option<u32>; 2], [u64; 2]);

// Taffy's generic tree has no Default impl, while the remaining state starts empty.
macro_rules! layout_state {
    ($($(#[$doc:meta])* $field:ident: $ty:ty),+ $(,)?) => {
        #[derive(Debug)]
        pub(crate) struct LayoutState { taffy: Mirror, $($(#[$doc])* $field: $ty,)+ }
        impl Default for LayoutState {
            fn default() -> Self {
                let mut taffy = TaffyTree::with_capacity(0);
                // Preserve logical pixels and skip Taffy's separate rounding walk.
                taffy.disable_rounding();
                Self { taffy, $($field: Default::default(),)+ }
            }
        }
    };
}

layout_state! {
    ids: SecondaryMap<NodeId, TaffyId>,
    roots: FxHashSet<TaffyId>,
    // True means the pending node also needs a style sync.
    pending: FxHashMap<TaffyId, bool>,
    viewport: Option<ViewportMetrics>,
    popup: Option<(NodeId, Placement)>,
    relative: FxHashMap<TaffyId, UnitFlags>,
    root_direction: Direction,
    stack: Vec<(TaffyId, Point<f32>)>,
    solve_roots: FxHashSet<TaffyId>,
    measures: FxHashMap<MeasureKey, Size<f32>>,
}

impl LayoutState {
    accessors! {
        pub(crate) fn view(&self) -> Option<ViewportMetrics> = self.viewport.filter(|_| self.popup.is_none());
        pub(crate) fn root_ids(&self) -> impl Iterator<Item = NodeId> + '_ =
            self.roots.iter().map(|&id| context(&self.taffy, id).0);
        fn direction(&self, node: TaffyId) -> Direction =
            context(&self.taffy, node).1.unwrap_or(self.root_direction);
        pub(crate) fn spawn(&mut self, id: NodeId) -> () = {
            let node = mirrored(self.taffy.new_leaf_with_context(Style::DEFAULT, (id, None)));
            self.ids.insert(id, node);
            self.roots.insert(node);
        };
        pub(crate) fn reorder_children(&mut self, parent: NodeId, children: impl IntoIterator<Item = NodeId>) -> () = {
            let children: smallvec::SmallVec<[TaffyId; 16]> = children.into_iter().map(|id| self.ids[id]).collect();
            mirrored(self.taffy.set_children(self.ids[parent], &children));
        };
        pub(crate) fn invalidate(&mut self, id: NodeId, flags: DirtyFlags) -> () = {
            if flags.contains(DirtyFlags::LAYOUT) {
                *self.pending.entry(self.ids[id]).or_default() |= flags.contains(DirtyFlags::STYLE);
            }
        };
        pub(crate) fn remove(&mut self, id: NodeId) -> () = {
            let node = self.ids.remove(id).expect("mirrored node");
            mirrored(self.taffy.remove(node));
            self.roots.remove(&node);
            self.pending.remove(&node);
            self.relative.remove(&node);
        };
        pub(crate) fn scroll_limit(&self, id: NodeId, bounds: Rect) -> Option<[f32; 2]> = {
            self.viewport?;
            let node = self.ids[id];
            let layout = self.taffy.unrounded_layout(node);
            if (layout.size.width, layout.size.height) != (bounds.width, bounds.height) { return None; }
            let sign = if self.direction(node).is_rtl() { -1.0 } else { 1.0 };
            Some([sign * layout.scroll_width(), layout.scroll_height()])
        };
    }

    pub(crate) fn reparent(&mut self, child: NodeId, parent: Option<NodeId>) {
        let taffy = &mut self.taffy;
        let node = self.ids[child];
        if let Some(old_parent) = taffy.parent(node) {
            mirrored(taffy.remove_child(old_parent, node));
        }
        if let Some(parent) = parent {
            mirrored(taffy.add_child(self.ids[parent], node));
            self.roots.remove(&node);
        } else {
            self.roots.insert(node);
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
        let taffy = &mut self.taffy;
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
            let (id, previous) = context(taffy, node);
            let inherited = taffy.parent(node).and_then(|p| context(taffy, p).1);
            let direction = styles[id]
                .direction
                .resolve(inherited.unwrap_or(root_direction));
            if previous != Some(direction) {
                taffy.get_node_context_mut(node).expect("mirrored node").1 = Some(direction);
                pending.insert(node, true);
                stack.extend(taffy.child_ids(node).map(at_origin));
            }
        }
        let solve_roots = &mut self.solve_roots;
        solve_roots.clear();
        let resize = changed_units.contains(UnitFlags::VIEWPORT);
        for (&node, &style_dirty) in &*pending {
            let (id, direction) = context(taffy, node);
            let mut units = if style_dirty {
                let (style, units) =
                    styles[id].to_taffy(direction.unwrap_or(root_direction), viewport);
                mirrored(taffy.set_style(node, style));
                units
            } else {
                self.relative.get(&node).copied().unwrap_or_default()
            };
            let font = text_styles.get(id).map(|style| style.font_size);
            units.set(UnitFlags::TEXT_REM, matches!(font, Some(Length::Rem(_))));
            if units.is_empty() {
                self.relative.remove(&node);
            } else {
                self.relative.insert(node, units);
            }
            let (mut next, mut schedule) = (Some(node), !resize);
            while let Some(node) = next {
                // A later enclosing solve must restore the placement of any locally solved root.
                taffy.cache_clear(node);
                next = taffy.parent(node);
                // A changed boundary style needs its parent to place the new outer box.
                let is_boundary = || {
                    mirrored(taffy.style(node)).contain == Contain::LAYOUT
                        && pending.get(&node) != Some(&true)
                        && taffy.unrounded_layout(node).size != Size::ZERO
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
        let node = state.ids[id];
        let layout = state.taffy.unrounded_layout(node);
        let font_size = state
            .viewport
            .map_or(DEFAULT_ROOT_FONT_SIZE, |v| v.root_font_size);
        let bounds = inset_rect(self.bounds[id], layout.padding + layout.border);
        let style = TextStyle::defaulted(self.text_style(id)).resolve(
            state.direction(node),
            self.root_locale.as_ref(),
            font_size,
        );
        (bounds, style)
    }

    /// Margin, border, padding, and content boxes in surface coordinates.
    pub fn box_model(&self, id: NodeId) -> Option<[Rect; 4]> {
        let state = &self.layout;
        let layout = state.taffy.unrounded_layout(*state.ids.get(id)?);
        let border = self.bounds(id)?;
        let padding = inset_rect(border, layout.border);
        let boxes = [
            inset_rect(border, layout.margin.map(|v| -v)),
            border,
            padding,
            inset_rect(padding, layout.padding),
        ];
        let world = self.node_to_surface(id)?;
        Some(boxes.map(|rect| world.bounds(rect)))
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
    measure: impl FnMut(
        NodeId,
        &NodeKind,
        ResolvedTextStyle<'_>,
        Size<Option<f32>>,
        Size<AvailableSpace>,
    ) -> Size<f32>,
) {
    layout_surface(tree, metrics, None, measure);
}

/// Measures a native popup root against the monitor's logical working area.
pub fn layout_popup_tree(
    tree: &mut UiTree,
    metrics: ViewportMetrics,
    root: NodeId,
    placement: Placement,
    measure: impl FnMut(
        NodeId,
        &NodeKind,
        ResolvedTextStyle<'_>,
        Size<Option<f32>>,
        Size<AvailableSpace>,
    ) -> Size<f32>,
) {
    layout_surface(tree, metrics, Some((root, placement)), measure);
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
    ) -> Size<f32>,
) {
    let layout = &mut tree.layout;
    if layout.popup != popup {
        for (id, _) in layout.popup.into_iter().chain(popup) {
            if layout.ids.contains_key(id) {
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
    tree.dirty_visuals |= layout.viewport != Some(metrics);
    let direction = tree.root_direction;
    let resize = layout.sync(&tree.styles, &tree.text_styles, metrics, direction);
    let (width, height) = metrics.size;
    let viewport = Size { width, height };
    let (locale, font_size) = (tree.root_locale.as_ref(), metrics.root_font_size);
    let LayoutState {
        taffy,
        stack,
        roots,
        solve_roots,
        measures,
        ..
    } = layout;
    let candidates = if resize { &*roots } else { &*solve_roots };
    let mut bounds_changed = false;
    for &root in candidates {
        let parent = taffy.parent(root);
        if successors(parent, |&node| taffy.parent(node)).any(|node| candidates.contains(&node)) {
            continue;
        }
        let available = parent.map_or_else(|| viewport, |_| taffy.unrounded_layout(root).size);
        // Content and style stay fixed during this solve.
        measures.clear();
        let mut leaf = |input, _, node: Option<&mut NodeContext>, style: &Style| {
            let (id, _) = *node.expect("mirrored leaf");
            let intrinsic = |known: Size<Option<f32>>, space: Size<AvailableSpace>| {
                let bits = [known.width, known.height].map(|value| value.map(f32::to_bits));
                let key = (id, bits, [space.width, space.height].map(space_key));
                *measures.entry(key).or_insert_with(|| {
                    let authored = TextStyle::defaulted(tree.text_styles.get(id));
                    let style = authored.resolve(style.direction, locale, font_size);
                    measure(id, &tree.kinds[id], style, known, space).map(|extent| extent.max(0.0))
                })
            };
            compute_leaf_layout(input, style, |_, _| 0.0, intrinsic)
        };
        let id = context(taffy, root).0;
        let popup = tree
            .layers
            .placement(id)
            .or(popup.filter(|(node, _)| *node == id));
        let available = if popup.is_some() {
            Size::MAX_CONTENT
        } else {
            available.map(AvailableSpace::Definite)
        };
        mirrored(taffy.compute_layout_with_measure(root, available, &mut leaf));
        if let Some((_, placement)) = popup {
            let natural = taffy.unrounded_layout(root).size;
            let limit = placement.limit(
                [natural.width, natural.height],
                Rect::new(0.0, 0.0, width, height),
            );
            if limit != [natural.width, natural.height] {
                let authored = mirrored(taffy.style(root)).clone();
                let mut capped = authored.clone();
                capped.size = Size {
                    width: length(limit[0]),
                    height: length(limit[1]),
                };
                capped.min_size = auto();
                capped.max_size = auto();
                mirrored(taffy.set_style(root, capped));
                mirrored(taffy.compute_layout_with_measure(root, available, &mut leaf));
                mirrored(taffy.set_style(root, authored));
            }
        }
        if parent.is_some() {
            // The enclosing layout still owns the boundary's outer rectangle.
            let Rect { x, y, .. } = tree.bounds[context(taffy, root).0];
            stack.extend(taffy.child_ids(root).map(|child| (child, Point { x, y })));
        } else {
            stack.push((root, Point::ZERO));
        }
        while let Some((node, origin)) = stack.pop() {
            let layout = taffy.unrounded_layout(node);
            let position = origin + layout.location;
            let Size { width, height } = layout.size;
            let (id, _) = context(taffy, node);
            let bounds = Rect::new(position.x, position.y, width, height);
            if update(&mut tree.bounds[id], bounds) {
                bounds_changed = true;
                tree.a11y_dirty
                    .insert(id, crate::semantics::A11yChange::Full);
                tree.dirty_visuals = true;
            }
            stack.extend(taffy.child_ids(node).map(|child| (child, position)));
        }
    }
    layout.viewport = Some(metrics);
    layout.pending.clear();
    if bounds_changed {
        tree.invalidate_affines();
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
    fn context(taffy: &Mirror, node: TaffyId) -> NodeContext =
        *taffy.get_node_context(node).expect("mirrored node context");
    #[track_caller]
    fn mirrored<T>(result: TaffyResult<T>) -> T = result.expect("mirrored layout tree");
}
