//! Authored style values and the retained columns used by layout, paint, and input.

use bitflags::bitflags;
use fret_render::{
    BlendMode, BorderColors, BorderWidths, ClipPolygon, Color, Corners, Isolation,
    MAX_CLIP_POLYGON_VERTICES, QuadDecoration, Rect, TextureSampling,
};
use slotmap::SparseSecondaryMap;

use crate::input::TouchAction;
use crate::layout::SizingSlots;
use crate::layout::{
    AlignContent, AlignItems, AlignSelf, CalcId, CalcLengths, Direction, Display, EdgeInsets,
    FlexDirection, FlexWrap, GridAutoFlow, GridPlacement, GridTrack, InlineEdgePrecedence,
    JustifyContent, JustifyItems, JustifySelf, LayoutDirection, Length, Line, Overflow,
    OverflowAnchor, OverscrollBehavior, Position, ScrollMode, TrackSize, parse_auto_tracks,
    parse_grid_placement, parse_grid_tracks,
};
use crate::runtime::{AxisSizing, ContainerTopology, DisplayMode, LayoutAxis};

use super::{
    CursorIcon, DenseColumn, Dirty, FocusMode, NodeId, NodeMap, PAINT_A11Y, PAINT_HIT,
    PointerFilter, STYLE_LAYOUT, TreeError, UiTree, UiValue, release_column, update, update_sparse,
};

mod decoration;
use decoration::DecorationEdit;
pub(crate) use decoration::{
    ShadowField, ShadowProperty, ShadowValue, edit_decoration, edit_shadow, has_primary_shadow,
    primary_shadow, remove_primary_shadow,
};

/// An ordered convex polygon in distances from the node's untransformed top-left corner.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipPath {
    points: [[Length; 2]; MAX_CLIP_POLYGON_VERTICES],
    len: u8,
}

impl ClipPath {
    /// Accepts three to eight strictly convex points in either winding, using percentages or pixels.
    /// Mixed units are checked in a 100-by-100 reference box and again at the actual layout size.
    pub fn polygon(points: &[[Length; 2]]) -> Option<Self> {
        if !(3..=MAX_CLIP_POLYGON_VERTICES).contains(&points.len())
            || !points.iter().flatten().all(|length| {
                matches!(length, Length::Px(value) | Length::Percent(value) if value.is_finite())
            })
        {
            return None;
        }
        let mut path = Self {
            points: [[Length::Auto; 2]; MAX_CLIP_POLYGON_VERTICES],
            len: points.len() as u8,
        };
        path.points[..points.len()].copy_from_slice(points);
        path.resolve(Rect::new(0.0, 0.0, 100.0, 100.0))?;
        Some(path)
    }

    /// Parses `none` or `polygon(x y, ...)`. The outer `None` denotes invalid syntax or geometry.
    pub fn parse(text: &str) -> Option<Option<Self>> {
        let text = text.trim();
        if text == "none" {
            return Some(None);
        }
        let coordinate = |text: &str| {
            if let Some(value) = text.strip_suffix('%') {
                Some(Length::Percent(value.parse().ok()?))
            } else {
                Some(Length::Px(text.strip_suffix("px")?.parse().ok()?))
            }
        };
        let mut points = [[Length::Auto; 2]; MAX_CLIP_POLYGON_VERTICES];
        let mut len = 0;
        for pair in text.strip_prefix("polygon(")?.strip_suffix(')')?.split(',') {
            let mut axes = pair.split_whitespace();
            *points.get_mut(len)? = [coordinate(axes.next()?)?, coordinate(axes.next()?)?];
            if axes.next().is_some() {
                return None;
            }
            len += 1;
        }
        Some(Some(Self::polygon(&points[..len])?))
    }

    /// Resolves the same local polygon used by paint and hit testing.
    /// Returns `None` if mixed-unit vertices become degenerate or nonconvex at this size.
    pub fn resolve(&self, bounds: Rect) -> Option<ClipPolygon> {
        let length = |value, extent| match value {
            Length::Px(px) => px,
            Length::Percent(percent) => (percent / 100.0) * extent,
            _ => unreachable!("clip coordinates are validated during construction"),
        };
        let mut vertices = [[0.0; 2]; MAX_CLIP_POLYGON_VERTICES];
        let vertices = &mut vertices[..usize::from(self.len)];
        for (vertex, &[x, y]) in vertices.iter_mut().zip(&self.points) {
            *vertex = [
                bounds.x + length(x, bounds.width),
                bounds.y + length(y, bounds.height),
            ];
        }
        ClipPolygon::new(vertices)
    }
}

// Each property declares its default, invalidation and storage once. NodeStyle is an authored
// value. The runtime updates the corresponding retained column directly.
macro_rules! store_cold {
    ($self:ident, $id:ident, $column:ident, $value:expr) => {
        update_cold(
            &mut $self.presence_bits[$id],
            Cold::$column,
            &mut $self.$column,
            $id,
            $value,
        )
    };
}

macro_rules! style_columns {
    ($value:ident, $length:ident;
     flags { $($(#[$bdoc:meta])* $bfield:ident: $bit:ident [$bdirty:expr] => $bname:literal $(|| $bderived:ident)?,)+ }
     dense { $($column:ident: $row:ident as $storage:ident $([ $bits:ident $qdisplay:ident ])? {
        $($(#[$doc:meta])* $field:ident: $ty:ty [$dirty:expr] = $default:expr
            $(=> $name:pat => $read:expr)?,)+
     })+ }
     sparse { $($(#[$sdoc:meta])* $sfield:ident in $scolumn:ident: $sty:ty [$sdirty:expr] = $sdefault:expr
            $(=> $sname:pat => $sread:expr)?,)+ }
     optional { $($(#[$odoc:meta])* $ofield:ident in $ocolumn:ident: $oty:ty [$odirty:expr]
            $(=> $oname:pat => $oread:expr)?,)+ }) => {
        /// Authored style for a node. The tree stores its fields in separate columns.
        #[derive(Debug, Clone, PartialEq)]
        #[non_exhaustive]
        pub struct NodeStyle {
            /// Authored focus admission policy. A control may override it while mounted.
            pub focus_mode: FocusMode,
            /// Single-slot width. `None` uses the legacy fields or the topology's automatic default.
            pub w: Option<AxisSizing>,
            /// Single-slot height. `None` uses the legacy fields or the topology's automatic default.
            pub h: Option<AxisSizing>,
            $($(#[$bdoc])* pub $bfield: bool,)+
            $($($(#[$doc])* pub $field: $ty,)+)+
            $($(#[$sdoc])* pub $sfield: $sty,)+
            $($(#[$odoc])* pub $ofield: Option<$oty>,)+
            /// Explicit grid row tracks in declaration order.
            pub grid_template_rows: Vec<GridTrack>,
            /// Explicit grid column tracks in declaration order.
            pub grid_template_columns: Vec<GridTrack>,
            /// Repeating sizing pattern for implicit rows.
            pub grid_auto_rows: Vec<TrackSize>,
            /// Repeating sizing pattern for implicit columns.
            pub grid_auto_columns: Vec<TrackSize>,
            /// Cursor override consulted during pointer routing.
            pub cursor: Option<CursorIcon>,
            pub(crate) calcs: CalcLengths,
        }

        impl Default for NodeStyle {
            fn default() -> Self {
                Self {
                    focus_mode: FocusMode::None,
                    w: None,
                    h: None,
                    $($bfield: false,)+
                    $($($field: $default,)+)+
                    $($sfield: $sdefault,)+
                    $($ofield: None,)+
                    grid_template_rows: Vec::new(),
                    grid_template_columns: Vec::new(),
                    grid_auto_rows: Vec::new(),
                    grid_auto_columns: Vec::new(),
                    cursor: None,
                    calcs: CalcLengths::default(),
                }
            }
        }

        $(
            #[derive(Debug, Clone, Copy)]
            pub(crate) struct $row { $($bits: NodeBits, $qdisplay: Option<DisplayMode>,)? $(pub(crate) $field: $ty,)+ }
        )+

        impl NodeFlags {
            $(pub(crate) fn $bfield(self) -> bool {
                self.bits.contains(NodeBits::$bit) $(|| self.$bderived())?
            })+
        }

        #[expect(non_camel_case_types, reason = "Each generated variant matches its column name")]
        #[derive(Clone, Copy)]
        #[repr(u8)]
        enum Cold { $($scolumn,)+ $($ocolumn,)+ grid, calcs, cursors }

        #[derive(Debug, Default)]
        pub(crate) struct StyleColumns {
            $(pub(crate) $column: $storage<$row>,)+
            presence_bits: DenseColumn<u64>,
            pub(crate) sizing: SizingSlots,
            nodes_with_topology_or_sizing: usize,
            $(pub(crate) $scolumn: Column<$sty>,)+
            $(pub(crate) $ocolumn: Column<$oty>,)+
            pub(crate) grid: Column<GridStyle>,
            pub(crate) calcs: Column<CalcLengths>,
            cursors: Column<NodeCursor>,
        }

        impl NodeStyle {
            /// Applies a named style property shared by declarative and runtime updates.
            #[must_use]
            pub fn apply_property(&mut self, name: &str, $value: &UiValue) -> bool {
                self.read_property(name, $value).is_some()
            }

            fn read_property(&mut self, name: &str, $value: &UiValue) -> Option<()> {
                let mut $length = || self.calcs.read($value);
                match name {
                    "focus-mode" | "focusable" => self.focus_mode = read_focus_mode($value)?,
                    $($bname => self.$bfield = if *$value == UiValue::Null { false } else { typed_value!($value, Bool)? },)+
                    $($($($name => self.$field = if *$value == UiValue::Null { $default } else { $read },)?)*)+
                    $($($sname => self.$sfield = if *$value == UiValue::Null { $sdefault } else { $sread },)?) +
                    $($($oname => self.$ofield = if *$value == UiValue::Null { None } else { $oread },)?) +
                    "cursor" => self.cursor = read_cursor($value)?,
                    "grid-template-rows" => self.grid_template_rows = parse_grid_tracks($value, &mut self.calcs)?,
                    "grid-template-columns" => self.grid_template_columns = parse_grid_tracks($value, &mut self.calcs)?,
                    "grid-auto-rows" => self.grid_auto_rows = parse_auto_tracks($value, &mut self.calcs)?,
                    "grid-auto-columns" => self.grid_auto_columns = parse_auto_tracks($value, &mut self.calcs)?,
                    "scroll-axis" => {
                        (self.overflow_x, self.overflow_y) = scroll_overflow($value)?;
                    }
                    "overflow" => {
                        let overflow = read_overflow($value)?;
                        (self.overflow_x, self.overflow_y) = (overflow, overflow);
                    }
                    "radius" => {
                        self.corners = Corners::all(optional_pixels($value)?.unwrap_or_default());
                        self.logical_corners = [None; 4];
                        self.corner_physical_wins = [0; 2];
                    }
                    "radius-start" => {
                        let radius = optional_pixels($value)?;
                        self.logical_corners[0] = radius;
                        self.logical_corners[3] = radius;
                        if radius.is_some() {
                            self.corner_physical_wins[0] &= !((1 << 0) | (1 << 1));
                            self.corner_physical_wins[1] &= !((1 << 0) | (1 << 1));
                        }
                    }
                    "radius-end" => {
                        let radius = optional_pixels($value)?;
                        self.logical_corners[1] = radius;
                        self.logical_corners[2] = radius;
                        if radius.is_some() {
                            self.corner_physical_wins[0] &= !((1 << 2) | (1 << 3));
                            self.corner_physical_wins[1] &= !((1 << 2) | (1 << 3));
                        }
                    }
                    _ => if let Some(side) = border_width_side(name) {
                        self.border_width_overrides[side] = optional_pixels($value)?;
                    } else if let Some(side) = border_inline_side(name) {
                        self.border_inline_widths[side] = optional_pixels($value)?;
                    } else if let Some((corner, row, phys_mask)) = physical_corner_spec(name) {
                        *corner(&mut self.corners) = optional_pixels($value)?.unwrap_or_default();
                        if has_logical_corner_row(self.logical_corners, row) {
                            self.corner_physical_wins[row] |= phys_mask;
                        }
                    } else if let Some((slot, row, clear_mask)) = logical_corner_spec(name) {
                        let radius = optional_pixels($value)?;
                        self.logical_corners[slot] = radius;
                        if radius.is_some() {
                            self.corner_physical_wins[row] &= !clear_mask;
                        }
                    } else if let Some(edit) = DecorationEdit::parse(name, $value) {
                        edit_decoration(&mut self.decoration, |decoration| edit.apply(decoration))?;
                    } else {
                        let (edge, side) = edge_property(name)?;
                        let edges = match edge {
                            LayoutEdge::Inset => &mut self.inset,
                            LayoutEdge::Padding => &mut self.padding,
                            LayoutEdge::Margin => &mut self.margin,
                            LayoutEdge::ScrollPadding => &mut self.scroll_padding,
                            LayoutEdge::ScrollMargin => &mut self.scroll_margin,
                        };
                        *edges = read_edge(*edges, side, $length()?, *$value == UiValue::Null)?;
                    },
                }
                Some(())
            }
        }

        impl StyleColumns {
            $(pub(crate) fn $sfield(&self, id: NodeId) -> Option<&$sty> {
                self.get_cold(Cold::$scolumn, &self.$scolumn, id)
            })+

            $(pub(crate) fn $ofield(&self, id: NodeId) -> Option<&$oty> {
                self.get_cold(Cold::$ocolumn, &self.$ocolumn, id)
            })+

            pub(crate) fn release_heap_columns(self, record: &mut dyn FnMut(&'static str, &mut dyn FnMut())) {
                $(release_column(record, concat!("styles.", stringify!($column)), self.$column);)+
                $(release_column(record, concat!("styles.", stringify!($scolumn)), self.$scolumn);)+
                $(release_column(record, concat!("styles.", stringify!($ocolumn)), self.$ocolumn);)+
                release_column(record, "styles.presence_bits", self.presence_bits);
                self.sizing.release_heap_columns(record);
                release_column(record, "styles.grid", self.grid);
                release_column(record, "styles.calcs", self.calcs);
                release_column(record, "styles.cursors", self.cursors);
            }

            pub(crate) fn box_clip_path(&self, id: NodeId) -> Option<&ClipPath> {
                (self.flags[id].display() != Display::Contents)
                    .then(|| self.clip_path(id))
                    .flatten()
            }

            pub(crate) fn has_topology_or_axis_sizing(&self) -> bool {
                self.nodes_with_topology_or_sizing != 0
            }

            pub(super) fn insert(&mut self, id: NodeId, style: NodeStyle) {
                self.nodes_with_topology_or_sizing += usize::from(style.topology.is_some() || style.w.is_some() || style.h.is_some());
                $(self.$column.insert(id, $row { $($bits: NodeBits::empty(), $qdisplay: None,)? $($field: style.$field,)+ });)+
                self.presence_bits.insert(id, 0);
                self.write_bits(id, &style);
                self.write_cold(id, style);
            }

            pub(super) fn remove(&mut self, id: NodeId) {
                let bits = std::mem::take(&mut self.presence_bits[id]);
                $(if Cold::$scolumn.present(bits) { self.$scolumn.remove(id); })+
                $(if Cold::$ocolumn.present(bits) { self.$ocolumn.remove(id); })+
                if Cold::grid.present(bits) { self.grid.remove(id); }
                if Cold::calcs.present(bits) { self.calcs.remove(id); }
                if Cold::cursors.present(bits) { self.cursors.remove(id); }
                self.nodes_with_topology_or_sizing -= usize::from(self.flags[id].topology.is_some() || self.sizing.get(id) != [None; 2]);
                self.sizing.set(id, [None; 2]);
                self.flags.remove(id);
            }

            pub(super) fn snapshot(&self, id: NodeId) -> Option<NodeStyle> {
                self.flags.get(id)?;
                $(let $column = &self.$column[id];)+
                let grid = self.grid_style(id);
                let [w, h] = self.sizing.get(id);
                Some(NodeStyle {
                    w,
                    h,
                    focus_mode: self.flags[id].focus_mode(),
                    $($bfield: self.flags[id].bits.contains(NodeBits::$bit),)+
                    $($($field: $column.$field,)+)+
                    $($sfield: self.$sfield(id).copied().unwrap_or_else(|| $sdefault),)+
                    $($ofield: self.$ofield(id).cloned(),)+
                    grid_template_rows: grid.map_or_else(Vec::new, |grid| grid.grid_template_rows.clone()),
                    grid_template_columns: grid.map_or_else(Vec::new, |grid| grid.grid_template_columns.clone()),
                    grid_auto_rows: grid.map_or_else(Vec::new, |grid| grid.grid_auto_rows.clone()),
                    grid_auto_columns: grid.map_or_else(Vec::new, |grid| grid.grid_auto_columns.clone()),
                    cursor: self.authored_cursor(id),
                    calcs: self.calc_lengths(id).cloned().unwrap_or_default(),
                })
            }

            pub(super) fn replace(&mut self, id: NodeId, style: NodeStyle) -> Dirty {
                self.nodes_with_topology_or_sizing += usize::from(style.topology.is_some() || style.w.is_some() || style.h.is_some());
                self.nodes_with_topology_or_sizing -= usize::from(self.flags[id].topology.is_some() || self.sizing.get(id) != [None; 2]);
                let mut flags = self.write_bits(id, &style);
                $(let current = &mut self.$column[id];
                    $(if update(&mut current.$field, style.$field) { flags |= $dirty; })+
                )+
                flags | self.write_cold(id, style)
            }

            fn write_bits(&mut self, id: NodeId, style: &NodeStyle) -> Dirty {
                let mut flags = Dirty::empty();
                let row = &mut self.flags[id];
                if row.set_focus_mode(style.focus_mode) { flags |= PAINT_A11Y; }
                $(if row.bits.contains(NodeBits::$bit) != style.$bfield {
                    row.bits.set(NodeBits::$bit, style.$bfield);
                    flags |= $bdirty;
                })+
                flags
            }

            fn write_cold(&mut self, id: NodeId, style: NodeStyle) -> Dirty {
                let mut flags = Dirty::empty();
                let style = style.normalized();
                if self.sizing.set(id, [style.w, style.h]) { flags |= STYLE_LAYOUT; }
                $(if store_cold!(self, id, $scolumn, (style.$sfield != $sdefault).then_some(style.$sfield)) { flags |= $sdirty; })+
                $(if store_cold!(self, id, $ocolumn, style.$ofield) { flags |= $odirty; })+
                self.flags[id].bits.set(NodeBits::SCROLL_DISABLED, style.scroll_mode == ScrollMode::Never);
                let grid = GridStyle {
                    grid_template_rows: style.grid_template_rows,
                    grid_template_columns: style.grid_template_columns,
                    grid_auto_rows: style.grid_auto_rows,
                    grid_auto_columns: style.grid_auto_columns,
                };
                if store_cold!(self, id, grid, (!grid.is_empty()).then_some(grid)) {
                    flags |= STYLE_LAYOUT;
                }
                if self.store_calcs(id, style.calcs) { flags |= STYLE_LAYOUT; }
                if self.set_authored_cursor(id, style.cursor) { flags |= Dirty::HIT; }
                flags
            }

            pub(super) fn apply_property(&mut self, id: NodeId, name: &str, $value: &UiValue) -> Option<Dirty> {
                let mut calcs = if Cold::calcs.present(self.presence_bits[id]) {
                    self.presence_bits[id] &= !Cold::calcs.mask();
                    self.calcs.remove(id).unwrap_or_default()
                } else { CalcLengths::default() };
                let dirty = self.apply_style_property(id, name, $value, &mut calcs);
                self.store_calcs(id, calcs);
                dirty
            }

            fn apply_style_property(&mut self, id: NodeId, name: &str, $value: &UiValue, calcs: &mut CalcLengths) -> Option<Dirty> {
                let mut $length = || calcs.read($value);
                let (changed, flags) = match name {
                    "focus-mode" | "focusable" => (self.flags[id].set_focus_mode(read_focus_mode($value)?), PAINT_A11Y),
                    $($bname => {
                        let value = if *$value == UiValue::Null { false } else { typed_value!($value, Bool)? };
                        let flags = &mut self.flags[id];
                        let changed = flags.bits.contains(NodeBits::$bit) != value;
                        flags.bits.set(NodeBits::$bit, value);
                        (changed, $bdirty)
                    },)+
                    $($($($name => (update(&mut self.$column[id].$field, if *$value == UiValue::Null { $default } else { $read }), $dirty),)?)*)+
                    $($($sname => {
                        let value = if *$value == UiValue::Null { $sdefault } else { $sread };
                        (store_cold!(self, id, $scolumn, (value != $sdefault).then_some(value)), $sdirty)
                    },)?) +
                    $($($oname => (store_cold!(self, id, $ocolumn, if *$value == UiValue::Null { None } else { $oread }), $odirty),)?) +
                    "cursor" => (self.set_authored_cursor(id, read_cursor($value)?), Dirty::HIT),
                    "grid-template-rows" | "grid-template-columns" => (
                        self.edit_grid(id, |grid| Some(update(if name == "grid-template-rows" {
                            &mut grid.grid_template_rows
                        } else { &mut grid.grid_template_columns }, parse_grid_tracks($value, calcs)?)))?,
                        STYLE_LAYOUT,
                    ),
                    "grid-auto-rows" | "grid-auto-columns" => (
                        self.edit_grid(id, |grid| Some(update(if name == "grid-auto-rows" {
                            &mut grid.grid_auto_rows
                        } else { &mut grid.grid_auto_columns }, parse_auto_tracks($value, calcs)?)))?,
                        STYLE_LAYOUT,
                    ),
                    "scroll-axis" => {
                        let (x, y) = scroll_overflow($value)?;
                        let row = &mut self.flags[id];
                        (update(&mut row.overflow_x, x) | update(&mut row.overflow_y, y), Dirty::ALL)
                    }
                    "overflow" => {
                        let overflow = read_overflow($value)?;
                        let row = &mut self.flags[id];
                        (update(&mut row.overflow_x, overflow) | update(&mut row.overflow_y, overflow), Dirty::ALL)
                    }
                    "radius" => {
                        let mut changed = update(
                            &mut self.visual[id].corners,
                            Corners::all(optional_pixels($value)?.unwrap_or_default()),
                        );
                        changed |= store_cold!(self, id, logical_corners, None);
                        changed |= store_cold!(self, id, corner_physical_wins, None);
                        (changed, PAINT_HIT)
                    }
                    "radius-start" => {
                        let radius = optional_pixels($value)?;
                        let mut next = self.logical_corners(id).copied().unwrap_or_default();
                        next[0] = radius;
                        next[3] = radius;
                        let mut changed =
                            store_cold!(self, id, logical_corners, (next != [None; 4]).then_some(next));
                        if radius.is_some()
                            && let Some(&mut mut wins) = self.corner_physical_wins(id).copied().as_mut()
                        {
                            wins[0] &= !((1 << 0) | (1 << 1));
                            wins[1] &= !((1 << 0) | (1 << 1));
                            changed |= store_cold!(self, id, corner_physical_wins, (wins != [0; 2]).then_some(wins));
                        }
                        (changed, PAINT_HIT)
                    }
                    "radius-end" => {
                        let radius = optional_pixels($value)?;
                        let mut next = self.logical_corners(id).copied().unwrap_or_default();
                        next[1] = radius;
                        next[2] = radius;
                        let mut changed =
                            store_cold!(self, id, logical_corners, (next != [None; 4]).then_some(next));
                        if radius.is_some()
                            && let Some(&mut mut wins) = self.corner_physical_wins(id).copied().as_mut()
                        {
                            wins[0] &= !((1 << 2) | (1 << 3));
                            wins[1] &= !((1 << 2) | (1 << 3));
                            changed |= store_cold!(self, id, corner_physical_wins, (wins != [0; 2]).then_some(wins));
                        }
                        (changed, PAINT_HIT)
                    }
                    _ => if let Some(side) = border_width_side(name) {
                        let mut next = self.border_width_overrides(id).copied().unwrap_or_default();
                        next[side] = optional_pixels($value)?;
                        (store_cold!(self, id, border_widths, (next != [None; 4]).then_some(next)), STYLE_LAYOUT)
                    } else if let Some(side) = border_inline_side(name) {
                        let mut next = self.border_inline_widths(id).copied().unwrap_or_default();
                        next[side] = optional_pixels($value)?;
                        (store_cold!(self, id, border_inline_widths, (next != [None; 2]).then_some(next)), STYLE_LAYOUT)
                    } else if let Some((corner, row, phys_mask)) = physical_corner_spec(name) {
                        let mut changed = update(corner(&mut self.visual[id].corners), optional_pixels($value)?.unwrap_or_default());
                        if let Some(&logical) = self.logical_corners(id)
                            && has_logical_corner_row(logical, row)
                        {
                            let mut wins = self.corner_physical_wins(id).copied().unwrap_or_default();
                            wins[row] |= phys_mask;
                            changed |= store_cold!(self, id, corner_physical_wins, (wins != [0; 2]).then_some(wins));
                        }
                        (changed, PAINT_HIT)
                    } else if let Some((slot, row, clear_mask)) = logical_corner_spec(name) {
                        let radius = optional_pixels($value)?;
                        let mut next = self.logical_corners(id).copied().unwrap_or_default();
                        next[slot] = radius;
                        let mut changed =
                            store_cold!(self, id, logical_corners, (next != [None; 4]).then_some(next));
                        if radius.is_some()
                            && let Some(&mut mut wins) = self.corner_physical_wins(id).copied().as_mut()
                        {
                            wins[row] &= !clear_mask;
                            changed |= store_cold!(self, id, corner_physical_wins, (wins != [0; 2]).then_some(wins));
                        }
                        (changed, PAINT_HIT)
                    } else if let Some(edit) = DecorationEdit::parse(name, $value) {
                        (self.edit_decoration(id, |decoration| edit.apply(decoration))?, Dirty::PAINT)
                    } else {
                        let (edge, side) = edge_property(name)?;
                        let (bit, column, default, dirty) = match edge {
                            LayoutEdge::Inset => (Cold::inset, &mut self.inset, EdgeInsets::default(), STYLE_LAYOUT),
                            LayoutEdge::Padding => (Cold::padding, &mut self.padding, EdgeInsets::ZERO, STYLE_LAYOUT),
                            LayoutEdge::Margin => (Cold::margin, &mut self.margin, EdgeInsets::ZERO, STYLE_LAYOUT),
                            LayoutEdge::ScrollPadding => (Cold::scroll_paddings, &mut self.scroll_paddings, EdgeInsets::ZERO, Dirty::HIT),
                            LayoutEdge::ScrollMargin => (Cold::scroll_margins, &mut self.scroll_margins, EdgeInsets::ZERO, Dirty::HIT),
                        };
                        let bits = &mut self.presence_bits[id];
                        let old = if bit.present(*bits) { column[id] } else { default };
                        let next = read_edge(old, side, $length()?, *$value == UiValue::Null)?;
                        (update_cold(bits, bit, column, id, (next != default).then_some(next)), dirty)
                    },
                };
                if name == "scroll-mode" {
                    let disabled = self.scroll_mode(id) == Some(&ScrollMode::Never);
                    self.flags[id].bits.set(NodeBits::SCROLL_DISABLED, disabled);
                }
                Some(if changed { flags } else { Dirty::empty() })
            }
        }
    };
}

type Column<T> = SparseSecondaryMap<NodeId, T>;

bitflags! {
    #[derive(Debug, Clone, Copy)]
    struct NodeBits: u8 {
        const CLIP = 1 << 0;
        const ARIA_HIDDEN = 1 << 1;
        const AUTOFOCUS = 1 << 2;
        const STOP_PROPAGATION = 1 << 3;
        const SCROLL_DISABLED = 1 << 4;
        const STOP_SCROLL = 1 << 5;
        const FOCUS_MODE = 0b11 << 6;
    }
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct GridStyle {
    pub(crate) grid_template_rows: Vec<GridTrack>,
    pub(crate) grid_template_columns: Vec<GridTrack>,
    pub(crate) grid_auto_rows: Vec<TrackSize>,
    pub(crate) grid_auto_columns: Vec<TrackSize>,
}

impl GridStyle {
    fn is_empty(&self) -> bool {
        self.grid_template_rows.is_empty()
            && self.grid_template_columns.is_empty()
            && self.grid_auto_rows.is_empty()
            && self.grid_auto_columns.is_empty()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct NodeCursor {
    authored: Option<CursorIcon>,
    interaction: Option<CursorIcon>,
}

impl Cold {
    fn mask(self) -> u64 {
        1 << self as u8
    }

    fn present(self, bits: u64) -> bool {
        bits & self.mask() != 0
    }
}

fn update_cold<T: PartialEq>(
    bits: &mut u64,
    bit: Cold,
    column: &mut Column<T>,
    id: NodeId,
    value: Option<T>,
) -> bool {
    if value.is_some() {
        *bits |= bit.mask();
    } else if bit.present(*bits) {
        *bits &= !bit.mask();
    } else {
        return false;
    }
    update_sparse(column, id, value)
}

fn read_focus_mode(value: &UiValue) -> Option<FocusMode> {
    Some(match value {
        UiValue::Null => FocusMode::None,
        UiValue::Bool(value) => FocusMode::from(*value),
        _ => match value.as_str()? {
            "none" => FocusMode::None,
            "click" => FocusMode::Click,
            "all" => FocusMode::All,
            "accessibility" => FocusMode::Accessibility,
            _ => return None,
        },
    })
}

style_columns! {
    v, read_length;
    flags {
        /// Clips descendants to the node's box on both axes.
        clip_children: CLIP [Dirty::ALL] => "clip-children",
        /// Nominates a default focus target when an enclosing modal opens.
        autofocus: AUTOFOCUS [PAINT_A11Y] => "autofocus",
        /// Stops non-scroll pointer propagation at the node.
        stop_propagation: STOP_PROPAGATION [Dirty::HIT.union(Dirty::A11Y)] => "stop-propagation" || stops_passive_pointer,
        /// Stops wheel and trackpad propagation at the node.
        stop_scroll: STOP_SCROLL [Dirty::HIT] => "stop-scroll",
    }
    dense {
      flags: NodeFlags as NodeMap [bits query_display] {
        /// Determines whether the node generates a box and how it lays out children.
        display: Display [Dirty::ALL] = Display::default() => "display" =>
            parse_enum!(v, Display, "none" => None, "flex" => Flex, "grid" => Grid, "contents" => Contents),
        /// Explicit container topology. When omitted, existing flex and grid styles retain their behavior.
        topology: Option<ContainerTopology> [STYLE_LAYOUT] = None,
        /// Box generation independently of the selected topology.
        display_mode: DisplayMode [Dirty::ALL] = DisplayMode::Auto,
        /// Clipping and scrolling policy along the horizontal axis.
        overflow_x: Overflow [Dirty::ALL] = Overflow::Visible => "overflow-x" => read_overflow(v)?,
        /// Clipping and scrolling policy along the vertical axis.
        overflow_y: Overflow [Dirty::ALL] = Overflow::Visible => "overflow-y" => read_overflow(v)?,
        /// Policy for picking the node and propagating input along its route.
        pointer_filter: PointerFilter [PAINT_HIT.union(Dirty::A11Y)] = PointerFilter::Pass => "pointer-filter" =>
            parse_enum!(v, PointerFilter, "pass" => Pass, "stop" => Stop, "stop-scroll" => StopScroll,
                "ignore-self" => IgnoreSelf, "ignore-tree" => IgnoreTree),
        /// Stacking order among siblings. Equal values retain tree order.
        z_index: i32 [PAINT_HIT] = 0 => "z-index" => v.pixel_scalar()? as i32,
        /// Visual alpha multiplier, where one is fully opaque.
        opacity: f32 [Dirty::PAINT] = 1.0 => "opacity" => v.pixel_scalar()?.clamp(0.0, 1.0),
        /// Whether residual scroll can travel beyond a scroll boundary.
        overscroll_behavior: OverscrollBehavior [Dirty::HIT] = OverscrollBehavior::Auto => "overscroll-behavior" =>
            parse_enum!(v, OverscrollBehavior, "auto" => Auto, "contain" => Contain),
        /// Controls whether this node and its inline descendants paint into a separate layer.
        isolation: Isolation [Dirty::PAINT] = Isolation::Auto => "isolate-layer" =>
            match v {
                UiValue::Bool(true) => Isolation::Isolate,
                UiValue::Bool(false) => Isolation::Auto,
                _ => return None,
            },
        /// How this node's layer composites with earlier draws.
        blend_mode: BlendMode [Dirty::PAINT] = BlendMode::SrcOver => "blend-mode" =>
            parse_enum!(v, BlendMode, "src-over" => SrcOver, "multiply" => Multiply, "screen" => Screen,
                "additive" => Additive, "darken" => Darken, "lighten" => Lighten,
                "subtract" => Subtract, "dst-in" => DstIn),
      }
      layout: LayoutStyle as DenseColumn {
        /// Preferred horizontal size before layout constraints.
        width: Length [STYLE_LAYOUT] = Length::Auto => "width" => read_length()?,
        /// Preferred vertical size before layout constraints.
        height: Length [STYLE_LAYOUT] = Length::Auto => "height" => read_length()?,
        /// Lower bound on the resolved width.
        min_width: Length [STYLE_LAYOUT] = Length::Auto => "min-width" => read_length()?,
        /// Lower bound on the resolved height.
        min_height: Length [STYLE_LAYOUT] = Length::Auto => "min-height" => read_length()?,
        /// Upper bound on the resolved width.
        max_width: Length [STYLE_LAYOUT] = Length::Auto => "max-width" => read_length()?,
        /// Upper bound on the resolved height.
        max_height: Length [STYLE_LAYOUT] = Length::Auto => "max-height" => read_length()?,
        /// Authored direction for layout and logical horizontal edges.
        direction: LayoutDirection [STYLE_LAYOUT | PAINT_HIT] = LayoutDirection::Inherit => "direction" =>
            parse_enum!(v, LayoutDirection, "ltr" => Ltr, "rtl" => Rtl, "inherit" => Inherit),
        /// Main axis and ordering of flex items.
        flex_direction: FlexDirection [STYLE_LAYOUT] = FlexDirection::default() => "flex-direction" =>
            parse_enum!(v, FlexDirection, "row" => Row, "column" => Column,
                "row-reverse" => RowReverse, "column-reverse" => ColumnReverse),
        /// Main axis of a wrapping `Flow` container.
        flow_axis: LayoutAxis [STYLE_LAYOUT] = LayoutAxis::X,
        /// Share of extra main-axis space the flex item can take.
        flex_grow: f32 [STYLE_LAYOUT] = 0.0 => "flex-grow" => v.pixel_scalar()?,
        /// Weight for contracting the flex item when main-axis space is short.
        flex_shrink: f32 [STYLE_LAYOUT] = 1.0 => "flex-shrink" => v.pixel_scalar()?,
        /// Whether and in which direction items wrap onto additional flex lines.
        flex_wrap: FlexWrap [STYLE_LAYOUT] = FlexWrap::default() => "flex-wrap" =>
            parse_enum!(v, FlexWrap, "wrap" => Wrap, "nowrap" => NoWrap, "wrap-reverse" => WrapReverse),
        /// Default cross-axis alignment for children in flex or block-axis alignment in grid.
        align_items: AlignItems [STYLE_LAYOUT] = AlignItems::default() => "align-items" | "align" =>
            parse_enum!(v, AlignItems, "start" => START, "center" => CENTER,
                "end" => END, "stretch" => STRETCH, "baseline" => BASELINE),
        /// Overrides this item's alignment within its parent.
        align_self: Option<AlignSelf> [STYLE_LAYOUT] = None => "align-self" => read_align_self(v)?,
        /// Distribution of spare space along the flex main axis or grid inline axis.
        justify_content: JustifyContent [STYLE_LAYOUT] = JustifyContent::default() => "justify-content" =>
            parse_enum!(v, JustifyContent, "start" => START, "center" => CENTER, "end" => END, "stretch" => STRETCH,
                "space-between" => SPACE_BETWEEN, "space-around" => SPACE_AROUND,
                "space-evenly" => SPACE_EVENLY),
        /// Controls whether the node participates in normal flow and how insets apply.
        position: Position [STYLE_LAYOUT] = Position::default() => "position" =>
            parse_enum!(v, Position, "relative" => Relative, "absolute" => Absolute, "sticky" => Sticky),
        /// Default spacing between items or tracks when an axis-specific gap is absent.
        gap: Length [STYLE_LAYOUT] = Length::Px(0.0) => "gap" => read_length()?,
      }
      visual: VisualStyle as DenseColumn {
        /// Fill color behind the node's content.
        background: Color [Dirty::PAINT] = Color::TRANSPARENT => "background" | "bg" => typed_value!(v, Color)?,
        /// Default stroke color for the box border.
        border_color: Color [Dirty::PAINT] = Color::TRANSPARENT => "border-color" => typed_value!(v, Color)?,
        /// Default text and vector icon foreground color.
        text_color: Color [Dirty::PAINT] = Color::BLACK => "color" | "text-color" => typed_value!(v, Color)?,
        /// Color multiplier for sampled texture content.
        tint: Color [Dirty::PAINT] = Color::WHITE => "tint" => typed_value!(v, Color)?,
        /// Physical corner radii before logical overrides are applied.
        corners: Corners [PAINT_HIT] = Corners::default(),
        /// Uniform border width used by layout, in logical pixels.
        border_width: f32 [STYLE_LAYOUT] = 0.0 => "border-width" => optional_pixels(v)?.unwrap_or_default(),
      }
    }
    sparse {
        /// Finger panning policy for the node's hit route.
        touch_action in touch_actions: TouchAction [Dirty::HIT] = TouchAction::Auto => "touch-action" =>
            parse_enum!(v, TouchAction, "auto" => Auto, "none" => None, "pan-x" => PanX, "pan-y" => PanY, "manipulation" => Manipulation),
        /// Initial main-axis extent before flex growth or contraction.
        flex_basis in flex_bases: Length [STYLE_LAYOUT] = Length::Auto => "flex-basis" => read_length()?,
        /// Traversal and packing rule for automatic grid placement.
        grid_auto_flow in grid_auto_flows: GridAutoFlow [STYLE_LAYOUT] = GridAutoFlow::Row => "grid-auto-flow" =>
            parse_enum!(v, GridAutoFlow, "row" => Row, "column" => Column, "row dense" => RowDense, "column dense" => ColumnDense),
        /// Controls scroll availability and reservation of scrollbar space.
        scroll_mode in scroll_modes: ScrollMode [Dirty::ALL] = ScrollMode::Auto => "scroll-mode" =>
            parse_enum!(v, ScrollMode, "auto" => Auto, "always" => Always, "never" => Never, "reserve" => Reserve),
        /// Controls preservation of a visible content anchor during relayout.
        overflow_anchor in overflow_anchors: OverflowAnchor [STYLE_LAYOUT] = OverflowAnchor::Auto => "overflow-anchor" =>
            parse_enum!(v, OverflowAnchor, "auto" => Auto, "none" => None),
        /// Paints sprite and icon content horizontally reflected in a right-to-left layout.
        mirror_rtl in rtl_mirrors: bool [PAINT_HIT] = false => "mirror-rtl" =>
            if *v == UiValue::Null { false } else { typed_value!(v, Bool)? },
        /// Overrides the uniform layout border, in left, right, top, bottom order.
        border_width_overrides in border_widths: [Option<f32>; 4] [STYLE_LAYOUT] = [None; 4],
        /// Logical border widths, in start and end order.
        border_inline_widths in border_inline_widths: [Option<f32>; 2] [STYLE_LAYOUT] = [None; 2],
        /// Physical border color overrides, in left, right, top, bottom order.
        border_color_overrides in border_colors: [Option<Color>; 4] [Dirty::PAINT] = [None; 4],
        /// Logical border color overrides, in start and end order.
        border_inline_colors in border_inline_colors: [Option<Color>; 2] [Dirty::PAINT] = [None; 2],
        /// Filtering override for sprite and viewport textures.
        texture_sampling in texture_samplings: TextureSampling [Dirty::PAINT] = TextureSampling::Linear => "sampling" =>
            parse_enum!(v, TextureSampling, "linear" => Linear, "nearest" => Nearest),
        /// Allows pixel alignment or preserves fractional edges throughout the painted subtree.
        pixel_snap in pixel_snaps: Option<bool> [Dirty::PAINT] = None => "pixel-snap" =>
            match (v, v.as_str()) {
                (UiValue::Bool(value), _) => Some(*value),
                (_, Some("auto")) => None,
                (_, Some("none")) => Some(false),
                _ => return None,
            },
        /// Logical corner radii, in top-start, top-end, bottom-end, bottom-start order.
        logical_corners in logical_corners: [Option<f32>; 4] [PAINT_HIT] = [None; 4],
        /// Cascade precedence mask (per top/bottom row) where physical corner radii beat logical ones.
        corner_physical_wins in corner_physical_wins: [u8; 2] [PAINT_HIT] = [0; 2],
        /// Offsets used for positioned layout or sticky geometry.
        inset in inset: EdgeInsets [STYLE_LAYOUT] = EdgeInsets::default(),
        /// Space inside the border and outside the content box.
        padding in padding: EdgeInsets [STYLE_LAYOUT] = EdgeInsets::ZERO,
        /// Space outside the border box.
        margin in margin: EdgeInsets [STYLE_LAYOUT] = EdgeInsets::ZERO,
        /// Cascade precedence for the horizontal edges of padding, margin, inset, and border width, respectively.
        inline_edge_precedence in edge_precedence: [InlineEdgePrecedence; 4] [STYLE_LAYOUT] = [InlineEdgePrecedence::default(); 4],
        /// Independent cascade precedence for horizontal border color overrides (start/end vs left/right).
        border_color_edge_precedence in border_color_precedence: InlineEdgePrecedence [Dirty::PAINT] = InlineEdgePrecedence::default(),
        /// Expands the node's pointer target in local coordinates without affecting layout or paint.
        hit_slop in hit_slops: EdgeInsets [Dirty::HIT] = EdgeInsets::ZERO => "hit-slop" => EdgeInsets::all(read_length()?),
        /// Insets the scroll target region used when revealing content.
        scroll_padding in scroll_paddings: EdgeInsets [Dirty::HIT] = EdgeInsets::ZERO,
        /// Expands this node's area when revealing it within a scroll viewport.
        scroll_margin in scroll_margins: EdgeInsets [Dirty::HIT] = EdgeInsets::ZERO,
        /// Blur radius in logical pixels for content behind the node.
        backdrop_blur in backdrop_blurs: f32 [Dirty::PAINT] = 0.0 => "backdrop-blur" => v.pixel_scalar()?,
    }
    optional {
        /// Relative offset along the effective stack or frame parent's inline axis.
        offset_x in offsets_x: Length [STYLE_LAYOUT] => "offset-x" => read_length(),
        /// Relative offset along the effective stack or frame parent's block axis.
        offset_y in offsets_y: Length [STYLE_LAYOUT] => "offset-y" => read_length(),
        /// Row start and end placement in the parent grid.
        grid_row in grid_rows: Line<GridPlacement<String>> [STYLE_LAYOUT] => "grid-row" => read_grid_placement(v)?,
        /// Column start and end placement in the parent grid.
        grid_column in grid_columns: Line<GridPlacement<String>> [STYLE_LAYOUT] => "grid-column" => read_grid_placement(v)?,
        /// Default inline alignment of children within grid cells.
        justify_items in justify_items: JustifyItems [STYLE_LAYOUT] => "justify-items" => read_align_self(v)?,
        /// Overrides the item's inline alignment within its grid cell.
        justify_self in justify_selfs: JustifySelf [STYLE_LAYOUT] => "justify-self" => read_align_self(v)?,
        /// Distribution of spare space between flex lines or grid rows.
        align_content in align_contents: AlignContent [STYLE_LAYOUT] => "align-content" => read_align_content(v)?,
        /// Fraction of the natural vertical extent exposed by layout and paint.
        reveal_height in reveal_heights: f32 [Dirty::ALL] => "reveal-height" => Some(v.pixel_scalar()?.clamp(0.0, 1.0)),
        /// Fraction of the natural horizontal extent exposed by layout and paint.
        reveal_width in reveal_widths: f32 [Dirty::ALL] => "reveal-width" => Some(v.pixel_scalar()?.clamp(0.0, 1.0)),
        /// Clips this node and its inline descendants without changing layout.
        clip_path in clip_paths: ClipPath [PAINT_HIT] => "clip-path" => ClipPath::parse(v.as_str()?)?,
        /// Vertical spacing between rows. Falls back to `gap`.
        row_gap in row_gaps: Length [STYLE_LAYOUT] => "row-gap" => Some(read_length()?),
        /// Horizontal spacing between columns. Falls back to `gap`.
        column_gap in column_gaps: Length [STYLE_LAYOUT] => "column-gap" => Some(read_length()?),
        /// Preferred width-to-height ratio used when layout can infer a dimension.
        aspect_ratio in aspect_ratio: f32 [STYLE_LAYOUT] => "aspect-ratio" => read_aspect_ratio(v)?,
        /// Sequential focus order override. Negative values exclude the node from that traversal.
        tab_index in tab_indices: i32 [PAINT_A11Y] => "tab-index" =>
            if *v == UiValue::Null { None } else { Some(v.pixel_scalar()? as i32) },
        /// Paint-only border widths. Layout uses `border_width` and `border_width_overrides`.
        paint_border in paint_borders: BorderWidths [Dirty::PAINT | Dirty::HIT],
        /// Additional box paint such as gradients, shadows, or background layers.
        decoration in decorations: QuadDecoration [Dirty::PAINT],
    }
}

fn effective_display(
    legacy: Display,
    mode: DisplayMode,
    topology: Option<ContainerTopology>,
) -> Display {
    match (legacy, mode, topology) {
        (Display::None, _, _) | (_, DisplayMode::None, _) => Display::None,
        (_, DisplayMode::Contents, _) => Display::Contents,
        (
            _,
            DisplayMode::Auto,
            Some(ContainerTopology::Grid | ContainerTopology::Stack | ContainerTopology::Frame),
        ) => Display::Grid,
        (_, DisplayMode::Auto, Some(_)) => Display::Flex,
        (legacy, DisplayMode::Auto, None) => legacy,
    }
}

impl NodeStyle {
    fn effective_display(&self) -> Display {
        effective_display(self.display, self.display_mode, self.topology)
    }

    /// Configures a style value before attaching it to a node.
    pub fn with(mut self, edit: impl FnOnce(&mut Self)) -> Self {
        edit(&mut self);
        self
    }

    /// Reports whether explicit clipping, reveal, or overflow clips inline descendants.
    pub fn clips_children(&self) -> bool {
        self.effective_display() != Display::Contents
            && (self.reveal_width.is_some()
                || self.reveal_height.is_some()
                || clip_axes(self.clip_children, [self.overflow_x, self.overflow_y])
                    .contains(&true))
    }

    /// Reports whether this style admits routed scrolling on either axis.
    pub fn scrolls(&self) -> bool {
        self.effective_display() != Display::Contents
            && self.scroll_mode != ScrollMode::Never
            && [self.overflow_x, self.overflow_y]
                .iter()
                .any(|axis| matches!(axis, Overflow::Scroll | Overflow::Auto))
    }

    /// Parses a composite length for use in this style's dimensions, edges, or grid tracks.
    pub fn calc_length(&mut self, expression: &str) -> Option<Length> {
        self.calcs.parse(expression)
    }

    fn normalized(mut self) -> Self {
        let reveal = |ratio: f32| {
            if ratio.is_finite() {
                ratio.clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        self.reveal_width = self.reveal_width.map(reveal);
        self.reveal_height = self.reveal_height.map(reveal);
        self
    }
}

impl NodeFlags {
    pub(crate) fn display(self) -> Display {
        self.display_for_query(self.query_display)
    }

    pub(crate) fn display_for_query(self, query: Option<DisplayMode>) -> Display {
        effective_display(
            self.display,
            query.unwrap_or(self.display_mode),
            self.topology,
        )
    }

    pub(crate) fn aria_hidden(self) -> bool {
        self.bits.contains(NodeBits::ARIA_HIDDEN)
    }

    pub(crate) fn set_aria_hidden(&mut self, hidden: bool) -> bool {
        let changed = self.aria_hidden() != hidden;
        self.bits.set(NodeBits::ARIA_HIDDEN, hidden);
        changed
    }

    pub(crate) fn focus_mode(self) -> FocusMode {
        match (self.bits & NodeBits::FOCUS_MODE).bits() >> 6 {
            1 => FocusMode::Click,
            2 => FocusMode::All,
            3 => FocusMode::Accessibility,
            _ => FocusMode::None,
        }
    }

    fn set_focus_mode(&mut self, mode: FocusMode) -> bool {
        let next =
            (self.bits - NodeBits::FOCUS_MODE) | NodeBits::from_bits_retain((mode as u8) << 6);
        self.bits.bits() != next.bits() && {
            self.bits = next;
            true
        }
    }

    pub(crate) fn stops_passive_pointer(self) -> bool {
        self.pointer_filter == PointerFilter::Stop
    }

    pub(crate) fn blocks_scroll(self) -> bool {
        self.stop_scroll() || self.pointer_filter == PointerFilter::StopScroll
    }

    pub(crate) fn stops_scroll_bubble(self) -> bool {
        self.blocks_scroll() || self.bits.contains(NodeBits::STOP_PROPAGATION)
    }

    pub(crate) fn clip_axes(self) -> [bool; 2] {
        if self.display() == Display::Contents {
            return [false; 2];
        }
        clip_axes(self.clip_children(), [self.overflow_x, self.overflow_y])
    }

    pub(crate) fn scrolls(self) -> bool {
        self.scroll_axes().contains(&true)
    }

    pub(crate) fn scroll_axes(self) -> [bool; 2] {
        [self.overflow_x, self.overflow_y].map(|overflow| {
            matches!(overflow, Overflow::Scroll | Overflow::Auto)
                && self.display() != Display::Contents
                && !self.bits.contains(NodeBits::SCROLL_DISABLED)
        })
    }

    pub(crate) fn auto_scroll_axes(self) -> [bool; 2] {
        [self.overflow_x, self.overflow_y].map(|overflow| {
            overflow == Overflow::Auto
                && self.display() != Display::Contents
                && !self.bits.contains(NodeBits::SCROLL_DISABLED)
        })
    }
}

fn clip_axes(clip: bool, overflow: [Overflow; 2]) -> [bool; 2] {
    overflow.map(|axis| clip || overflow.contains(&Overflow::Auto) || axis != Overflow::Visible)
}

impl UiTree {
    /// Returns the node's texture filtering policy, defaulting to the registered sampler.
    pub fn texture_sampling(&self, id: NodeId) -> TextureSampling {
        self.styles
            .texture_sampling(id)
            .copied()
            .unwrap_or_default()
    }

    pub(super) fn set_texture_sampling(
        &mut self,
        id: NodeId,
        sampling: TextureSampling,
    ) -> Result<(), TreeError> {
        self.kind(id).ok_or(TreeError::MissingNode)?;
        if self.styles.set_texture_sampling(id, sampling) {
            self.mark_dirty(id, Dirty::PAINT);
        }
        Ok(())
    }

    /// Whether the retained overflow and reveal settings clip the node's children.
    pub fn node_clips_children(&self, id: NodeId) -> bool {
        self.clip_axes(id).contains(&true)
    }

    /// Whether the retained style enables scrolling on either axis.
    pub fn node_scrolls(&self, id: NodeId) -> bool {
        self.styles
            .flags
            .get(id)
            .is_some_and(|style| style.scrolls())
    }

    /// Horizontal and vertical child clipping, including reveals and reserved gutters.
    pub fn clip_axes(&self, id: NodeId) -> [bool; 2] {
        self.styles
            .flags
            .get(id)
            .map_or([false; 2], |_| self.styles.clip_axes(id))
    }

    /// Horizontal and vertical scroll eligibility, regardless of the current content size.
    pub fn scroll_axes(&self, id: NodeId) -> [bool; 2] {
        self.styles
            .flags
            .get(id)
            .map_or([false; 2], |flags| flags.scroll_axes())
    }
}

#[derive(PartialEq)]
pub(super) struct StyleKeys {
    pub(super) order: (Display, i32, [bool; 2]),
    pub(super) focus_mode: FocusMode,
    pub(super) foreground: Color,
    pub(super) hit: (
        PointerFilter,
        Corners,
        BorderWidths,
        EdgeInsets,
        Option<CursorIcon>,
    ),
}

impl StyleColumns {
    pub(crate) fn set_query_display(&mut self, id: NodeId, display: Option<DisplayMode>) -> bool {
        update(&mut self.flags[id].query_display, display)
    }

    fn get_cold<'a, T>(&self, bit: Cold, column: &'a Column<T>, id: NodeId) -> Option<&'a T> {
        bit.present(*self.presence_bits.get(id)?)
            .then(|| column.get(id))
            .flatten()
    }

    pub(crate) fn calc_lengths(&self, id: NodeId) -> Option<&CalcLengths> {
        self.get_cold(Cold::calcs, &self.calcs, id)
    }

    pub(crate) fn grid_style(&self, id: NodeId) -> Option<&GridStyle> {
        self.get_cold(Cold::grid, &self.grid, id)
    }

    pub(crate) fn edit_decoration(
        &mut self,
        id: NodeId,
        edit: impl FnOnce(&mut QuadDecoration) -> Option<bool>,
    ) -> Option<bool> {
        if Cold::decorations.present(self.presence_bits[id]) {
            let decoration = &mut self.decorations[id];
            let changed = edit(decoration)?;
            if changed && *decoration == QuadDecoration::default() {
                self.decorations.remove(id);
                self.presence_bits[id] &= !Cold::decorations.mask();
            }
            return Some(changed);
        }
        let mut decoration = QuadDecoration::default();
        let changed = edit(&mut decoration)?;
        if changed {
            self.decorations.insert(id, decoration);
            self.presence_bits[id] |= Cold::decorations.mask();
        }
        Some(changed)
    }

    pub(crate) fn remove_primary_shadow(&mut self, id: NodeId, inset: bool) -> bool {
        if !Cold::decorations.present(self.presence_bits[id]) {
            return false;
        }
        let mut slot = self.decorations.remove(id);
        let removed = remove_primary_shadow(&mut slot, inset);
        if let Some(decoration) = slot {
            self.decorations.insert(id, decoration);
        } else {
            self.presence_bits[id] &= !Cold::decorations.mask();
        }
        removed
    }

    pub(super) fn keys(&self, id: NodeId, direction: Direction) -> StyleKeys {
        let flags = self.flags[id];
        StyleKeys {
            order: (flags.display(), flags.z_index, self.clip_axes(id)),
            focus_mode: flags.focus_mode(),
            foreground: self.visual[id].text_color,
            hit: (
                flags.pointer_filter,
                self.resolved_corners(id, direction),
                self.painted_border(id, direction),
                self.hit_slop(id).copied().unwrap_or(EdgeInsets::ZERO),
                self.authored_cursor(id),
            ),
        }
    }

    pub(crate) fn authored_cursor(&self, id: NodeId) -> Option<CursorIcon> {
        self.get_cold(Cold::cursors, &self.cursors, id)?.authored
    }

    pub(crate) fn cursor(&self, id: NodeId) -> Option<CursorIcon> {
        let cursor = self.get_cold(Cold::cursors, &self.cursors, id)?;
        cursor.interaction.or(cursor.authored)
    }

    fn set_authored_cursor(&mut self, id: NodeId, cursor: Option<CursorIcon>) -> bool {
        let mut row = self
            .get_cold(Cold::cursors, &self.cursors, id)
            .copied()
            .unwrap_or_default();
        row.authored = cursor;
        store_cold!(
            self,
            id,
            cursors,
            (row != NodeCursor::default()).then_some(row)
        )
    }

    pub(crate) fn set_interaction_cursor(
        &mut self,
        id: NodeId,
        cursor: Option<CursorIcon>,
    ) -> bool {
        let mut row = self
            .get_cold(Cold::cursors, &self.cursors, id)
            .copied()
            .unwrap_or_default();
        row.interaction = cursor;
        store_cold!(
            self,
            id,
            cursors,
            (row != NodeCursor::default()).then_some(row)
        )
    }

    pub(crate) fn painted_border(&self, id: NodeId, direction: Direction) -> BorderWidths {
        self.paint_border(id)
            .copied()
            .unwrap_or_else(|| self.layout_border(id, direction))
    }

    pub(crate) fn has_border_color_overrides(&self, id: NodeId) -> bool {
        self.border_color_overrides(id).is_some() || self.border_inline_colors(id).is_some()
    }

    pub(crate) fn resolved_border_colors(
        &self,
        id: NodeId,
        direction: Direction,
    ) -> Option<BorderColors> {
        let physical = self.border_color_overrides(id);
        let inline = self.border_inline_colors(id);
        if physical.is_none() && inline.is_none() {
            return self
                .decoration(id)
                .and_then(|decoration| decoration.border_colors);
        }
        let mut colors = physical.copied().unwrap_or_default();
        if let Some(&inline) = inline {
            let precedence = self
                .border_color_edge_precedence(id)
                .copied()
                .unwrap_or_default();
            precedence.resolve_overrides(&mut colors, inline, direction);
        }
        let [left, right, top, bottom] =
            colors.map(|color| color.unwrap_or(self.visual[id].border_color));
        Some(BorderColors {
            left,
            right,
            top,
            bottom,
        })
    }

    pub(crate) fn border_edge_precedence(&self, id: NodeId) -> InlineEdgePrecedence {
        self.inline_edge_precedence(id)
            .map_or_else(InlineEdgePrecedence::default, |orders| orders[3])
    }

    pub(crate) fn preserves_pixel_edges(&self, id: NodeId) -> bool {
        self.pixel_snap(id) == Some(&Some(false))
    }

    fn set_texture_sampling(&mut self, id: NodeId, sampling: TextureSampling) -> bool {
        store_cold!(
            self,
            id,
            texture_samplings,
            (sampling != TextureSampling::Linear).then_some(sampling)
        )
    }

    pub(crate) fn resolved_corners(&self, id: NodeId, direction: Direction) -> Corners {
        let corners = self.visual[id].corners;
        let Some(&logical) = self.logical_corners(id) else {
            return corners;
        };
        let wins = self.corner_physical_wins(id).copied().unwrap_or_default();
        resolve_logical_corners(corners, logical, wins, direction)
    }

    pub(crate) fn set_corners(&mut self, id: NodeId, corners: Corners) -> bool {
        let mut changed = update(&mut self.visual[id].corners, corners);
        changed |= store_cold!(self, id, logical_corners, None);
        changed |= store_cold!(self, id, corner_physical_wins, None);
        changed
    }

    fn edit_grid(
        &mut self,
        id: NodeId,
        edit: impl FnOnce(&mut GridStyle) -> Option<bool>,
    ) -> Option<bool> {
        if Cold::grid.present(self.presence_bits[id]) {
            let grid = &mut self.grid[id];
            let changed = edit(grid)?;
            if changed && grid.is_empty() {
                self.grid.remove(id);
                self.presence_bits[id] &= !Cold::grid.mask();
            }
            return Some(changed);
        }
        let mut grid = GridStyle::default();
        let changed = edit(&mut grid)?;
        if changed {
            self.grid.insert(id, grid);
            self.presence_bits[id] |= Cold::grid.mask();
        }
        Some(changed)
    }

    pub(crate) fn reveal(&self, id: NodeId) -> [Option<f32>; 2] {
        [
            self.reveal_width(id).copied(),
            self.reveal_height(id).copied(),
        ]
    }

    pub(crate) fn clip_axes(&self, id: NodeId) -> [bool; 2] {
        let flags = self.flags[id];
        if flags.display() == Display::Contents {
            return [false; 2];
        }
        let [x, y] = flags.clip_axes();
        let gutters = x != y
            && matches!(
                self.scroll_mode(id),
                Some(ScrollMode::Always | ScrollMode::Reserve)
            );
        let [scroll_x, scroll_y] = flags.scroll_axes();
        [
            x || gutters && scroll_y || Cold::reveal_widths.present(self.presence_bits[id]),
            y || gutters && scroll_x || Cold::reveal_heights.present(self.presence_bits[id]),
        ]
    }

    fn store_calcs(&mut self, id: NodeId, mut calcs: CalcLengths) -> bool {
        if !calcs.is_empty() {
            let layout = &self.layout[id];
            let mut used = smallvec::SmallVec::<[CalcId; 8]>::new();
            let mut add = |length| {
                if let Length::Calc(calc) = length {
                    used.push(calc);
                }
            };
            for length in [
                layout.width,
                layout.height,
                layout.min_width,
                layout.min_height,
                layout.max_width,
                layout.max_height,
                layout.gap,
            ] {
                add(length);
            }
            self.sizing
                .get(id)
                .into_iter()
                .flatten()
                .flat_map(AxisSizing::lengths)
                .for_each(&mut add);
            for length in [
                &self.offsets_x,
                &self.offsets_y,
                &self.flex_bases,
                &self.row_gaps,
                &self.column_gaps,
            ]
            .into_iter()
            .filter_map(|map| map.get(id))
            {
                add(*length);
            }
            for edges in [
                &self.inset,
                &self.padding,
                &self.margin,
                &self.hit_slops,
                &self.scroll_paddings,
                &self.scroll_margins,
            ]
            .into_iter()
            .filter_map(|map| map.get(id))
            {
                [
                    Some(edges.start),
                    Some(edges.end),
                    Some(edges.top),
                    Some(edges.bottom),
                    edges.left,
                    edges.right,
                ]
                .into_iter()
                .flatten()
                .for_each(&mut add);
            }
            if let Some(grid) = self.grid_style(id) {
                grid.grid_template_rows
                    .iter()
                    .chain(&grid.grid_template_columns)
                    .flat_map(GridTrack::track_sizes)
                    .chain(&grid.grid_auto_rows)
                    .chain(&grid.grid_auto_columns)
                    .flat_map(|size| size.lengths())
                    .for_each(add);
            }
            calcs.retain(&used);
        }
        store_cold!(self, id, calcs, (!calcs.is_empty()).then_some(calcs))
    }
}

fn read_align_self(value: &UiValue) -> Option<Option<AlignSelf>> {
    if *value == UiValue::Null || value.as_str() == Some("auto") {
        return Some(None);
    }
    Some(Some(
        parse_enum!(value, AlignSelf, "start" => START, "center" => CENTER, "end" => END,
            "stretch" => STRETCH, "baseline" => BASELINE),
    ))
}

fn read_align_content(value: &UiValue) -> Option<Option<AlignContent>> {
    if value.as_str() == Some("auto") {
        return Some(None);
    }
    Some(Some(
        parse_enum!(value, AlignContent, "start" => START, "center" => CENTER,
        "end" => END, "stretch" => STRETCH, "space-around" => SPACE_AROUND,
        "space-between" => SPACE_BETWEEN, "space-evenly" => SPACE_EVENLY),
    ))
}

fn read_grid_placement(value: &UiValue) -> Option<Option<Line<GridPlacement<String>>>> {
    let placement = parse_grid_placement(value)?;
    Some((placement != Line::default()).then_some(placement))
}

fn read_aspect_ratio(value: &UiValue) -> Option<Option<f32>> {
    let positive = |value: f32| (value.is_finite() && value > 0.0).then_some(value);
    let ratio = if let Some(text) = value.as_str() {
        if text == "auto" {
            return Some(None);
        }
        let (width, height) = text.split_once('/')?;
        positive(width.trim().parse().ok()?)? / positive(height.trim().parse().ok()?)?
    } else {
        value.pixel_scalar()?
    };
    Some(Some(positive(ratio)?))
}

fn optional_pixels(value: &UiValue) -> Option<Option<f32>> {
    if *value == UiValue::Null {
        Some(None)
    } else {
        Some(Some(value.pixel_scalar()?.max(0.0)))
    }
}

fn border_width_side(name: &str) -> Option<usize> {
    Some(match name {
        "border-left-width" => 0,
        "border-right-width" => 1,
        "border-top-width" => 2,
        "border-bottom-width" => 3,
        _ => return None,
    })
}

fn border_inline_side(name: &str) -> Option<usize> {
    match name {
        "border-start-width" => Some(0),
        "border-end-width" => Some(1),
        _ => None,
    }
}

type CornerField = fn(&mut Corners) -> &mut f32;

fn physical_corner_spec(name: &str) -> Option<(CornerField, usize, u8)> {
    Some(match name {
        "radius-top-left" => (|corners| &mut corners.top_left, 0, (1 << 0) | (1 << 2)),
        "radius-top-right" => (|corners| &mut corners.top_right, 0, (1 << 1) | (1 << 3)),
        "radius-bottom-right" => (|corners| &mut corners.bottom_right, 1, (1 << 1) | (1 << 3)),
        "radius-bottom-left" => (|corners| &mut corners.bottom_left, 1, (1 << 0) | (1 << 2)),
        _ => return None,
    })
}

fn logical_corner_spec(name: &str) -> Option<(usize, usize, u8)> {
    Some(match name {
        "radius-top-start" => (0, 0, (1 << 0) | (1 << 1)),
        "radius-top-end" => (1, 0, (1 << 2) | (1 << 3)),
        "radius-bottom-end" => (2, 1, (1 << 2) | (1 << 3)),
        "radius-bottom-start" => (3, 1, (1 << 0) | (1 << 1)),
        _ => return None,
    })
}

fn has_logical_corner_row(logical: [Option<f32>; 4], row: usize) -> bool {
    if row == 0 {
        logical[0].is_some() || logical[1].is_some()
    } else {
        logical[2].is_some() || logical[3].is_some()
    }
}

fn resolve_logical_corners(
    mut corners: Corners,
    [top_start, top_end, bottom_end, bottom_start]: [Option<f32>; 4],
    [top_wins, bottom_wins]: [u8; 2],
    direction: Direction,
) -> Corners {
    let rtl = direction.is_rtl();
    let ([tl, tr], [tl_bit, tr_bit]) = if rtl {
        ([top_end, top_start], [2, 1])
    } else {
        ([top_start, top_end], [0, 3])
    };
    if let Some(radius) = tl
        && top_wins & (1 << tl_bit) == 0
    {
        corners.top_left = radius;
    }
    if let Some(radius) = tr
        && top_wins & (1 << tr_bit) == 0
    {
        corners.top_right = radius;
    }
    let ([bl, br], [bl_bit, br_bit]) = if rtl {
        ([bottom_end, bottom_start], [2, 1])
    } else {
        ([bottom_start, bottom_end], [0, 3])
    };
    if let Some(radius) = bl
        && bottom_wins & (1 << bl_bit) == 0
    {
        corners.bottom_left = radius;
    }
    if let Some(radius) = br
        && bottom_wins & (1 << br_bit) == 0
    {
        corners.bottom_right = radius;
    }
    corners
}

fn scroll_overflow(value: &UiValue) -> Option<(Overflow, Overflow)> {
    use Overflow::{Scroll, Visible};
    match (value, value.as_str()) {
        (UiValue::Null, _) | (_, Some("vertical")) => Some((Visible, Scroll)),
        (_, Some("horizontal")) => Some((Scroll, Visible)),
        (_, Some("both")) => Some((Scroll, Scroll)),
        _ => None,
    }
}

fn read_overflow(value: &UiValue) -> Option<Overflow> {
    if *value == UiValue::Null {
        return Some(Overflow::Visible);
    }
    Some(
        parse_enum!(value, Overflow, "visible" => Visible, "clip" => Clip,
        "hidden" => Hidden, "scroll" => Scroll, "auto" => Auto),
    )
}

fn read_cursor(value: &UiValue) -> Option<Option<CursorIcon>> {
    if *value == UiValue::Null || value.as_str() == Some("auto") {
        return Some(None);
    }
    Some(Some(CursorIcon::from_name(value.as_str()?)?))
}

enum LayoutEdge {
    Inset,
    Padding,
    Margin,
    ScrollPadding,
    ScrollMargin,
}

fn edge_property(name: &str) -> Option<(LayoutEdge, &str)> {
    if let Some(side) = name.strip_prefix("scroll-padding") {
        return Some((LayoutEdge::ScrollPadding, side));
    }
    if let Some(side) = name.strip_prefix("scroll-margin") {
        return Some((LayoutEdge::ScrollMargin, side));
    }
    let (group, side) = name.split_at(name.find('-').unwrap_or(name.len()));
    let edge = match group {
        "inset" => LayoutEdge::Inset,
        "padding" => LayoutEdge::Padding,
        "margin" => LayoutEdge::Margin,
        _ => return None,
    };
    Some((edge, side))
}

fn read_edge(mut edges: EdgeInsets, side: &str, length: Length, clear: bool) -> Option<EdgeInsets> {
    if matches!(length, Length::MinContent | Length::MaxContent) {
        return None;
    }
    let physical = (!clear).then_some(length);
    match side {
        "" => edges = EdgeInsets::all(length),
        "-start" => edges.start = length,
        "-end" => edges.end = length,
        "-top" => edges.top = length,
        "-bottom" => edges.bottom = length,
        "-left" => edges.left = physical,
        "-right" => edges.right = physical,
        "-x" => {
            (edges.start, edges.end) = (length, length);
            (edges.left, edges.right) = (None, None);
        }
        "-y" => (edges.top, edges.bottom) = (length, length),
        _ => return None,
    }
    Some(edges)
}
