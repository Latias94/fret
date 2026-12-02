//! Authored style values and the retained columns used by layout, paint, and input.

use bitflags::bitflags;
use fret_render::{
    BlendMode, BorderWidths, ClipPolygon, Color, Corners, Isolation, MAX_CLIP_POLYGON_VERTICES,
    QuadDecoration, Rect,
};
use slotmap::SparseSecondaryMap;

use crate::layout::{
    AlignItems, AlignSelf, Direction, Display, EdgeInsets, FlexDirection, FlexWrap, GridTrack,
    InlineEdgePrecedence, JustifyContent, LayoutDirection, Length, Overflow, OverscrollBehavior,
    Position, parse_grid_tracks,
};

use super::{
    CursorIcon, Dirty, NodeId, NodeMap, PAINT_A11Y, PAINT_HIT, PointerFilter, STYLE_LAYOUT,
    UiValue, update, update_sparse,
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
macro_rules! style_columns {
    ($value:ident;
     flags { $($(#[$bdoc:meta])* $bfield:ident: $bit:ident [$bdirty:expr] => $bname:literal $(|| $bderived:ident)?,)+ }
     dense { $($column:ident: $row:ident $([ $bits:ident ])? {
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
            $($(#[$bdoc])* pub $bfield: bool,)+
            $($($(#[$doc])* pub $field: $ty,)+)+
            $($(#[$sdoc])* pub $sfield: $sty,)+
            $($(#[$odoc])* pub $ofield: Option<$oty>,)+
            pub grid_template_rows: Vec<GridTrack>,
            pub grid_template_columns: Vec<GridTrack>,
            pub cursor: Option<CursorIcon>,
        }

        impl Default for NodeStyle {
            fn default() -> Self {
                Self {
                    $($bfield: false,)+
                    $($($field: $default,)+)+
                    $($sfield: $sdefault,)+
                    $($ofield: None,)+
                    grid_template_rows: Vec::new(),
                    grid_template_columns: Vec::new(),
                    cursor: None,
                }
            }
        }

        $(
            #[derive(Debug, Clone, Copy)]
            pub(crate) struct $row { $($bits: NodeBits,)? $(pub(crate) $field: $ty,)+ }
        )+

        impl NodeFlags {
            $(pub(crate) fn $bfield(self) -> bool {
                self.bits.contains(NodeBits::$bit) $(|| self.$bderived())?
            })+
        }

        #[derive(Debug, Default)]
        pub(crate) struct StyleColumns {
            $(pub(crate) $column: NodeMap<$row>,)+
            $(pub(crate) $scolumn: Column<$sty>,)+
            $(pub(crate) $ocolumn: Column<$oty>,)+
            pub(crate) grid: Column<GridStyle>,
            cursors: Column<NodeCursor>,
        }

        impl NodeStyle {
            /// Applies a named style property shared by declarative and runtime updates.
            #[must_use]
            pub fn apply_property(&mut self, name: &str, $value: &UiValue) -> bool {
                self.read_property(name, $value).is_some()
            }

            fn read_property(&mut self, name: &str, $value: &UiValue) -> Option<()> {
                match name {
                    $($bname => self.$bfield = if *$value == UiValue::Null { false } else { typed_value!($value, Bool)? },)+
                    $($($($name => self.$field = if *$value == UiValue::Null { $default } else { $read },)?)*)+
                    $($($sname => self.$sfield = if *$value == UiValue::Null { $sdefault } else { $sread },)?) +
                    $($($oname => self.$ofield = if *$value == UiValue::Null { None } else { $oread },)?) +
                    "cursor" => self.cursor = read_cursor($value)?,
                    "grid-template-rows" => self.grid_template_rows = parse_grid_tracks($value)?,
                    "grid-template-columns" => self.grid_template_columns = parse_grid_tracks($value)?,
                    "scroll-axis" => {
                        (self.overflow_x, self.overflow_y) = scroll_overflow($value)?;
                    }
                    _ => if let Some(side) = border_width_side(name) {
                        self.border_width_overrides[side] = optional_pixels($value)?;
                    } else if let Some(side) = border_inline_side(name) {
                        self.border_inline_widths[side] = optional_pixels($value)?;
                    } else if let Some(corner) = corner_field(name) {
                        *corner(&mut self.corners) = optional_pixels($value)?.unwrap_or_default();
                    } else if let Some(edit) = DecorationEdit::parse(name, $value) {
                        edit_decoration(&mut self.decoration, |decoration| edit.apply(decoration))?;
                    } else {
                        let (edge, side) = edge_property(name)?;
                        let edges = match edge {
                            LayoutEdge::Inset => &mut self.inset,
                            LayoutEdge::Padding => &mut self.padding,
                            LayoutEdge::Margin => &mut self.margin,
                        };
                        *edges = read_edge(*edges, side, $value)?;
                    },
                }
                Some(())
            }
        }

        impl StyleColumns {
            pub(super) fn insert(&mut self, id: NodeId, style: NodeStyle) {
                $(self.$column.insert(id, $row { $($bits: NodeBits::empty(),)? $($field: style.$field,)+ });)+
                self.write_bits(id, &style);
                self.write_cold(id, style);
            }

            pub(super) fn remove(&mut self, id: NodeId) {
                $(self.$column.remove(id);)+
                $(self.$scolumn.remove(id);)+
                $(self.$ocolumn.remove(id);)+
                self.grid.remove(id);
                self.cursors.remove(id);
            }

            pub(super) fn snapshot(&self, id: NodeId) -> Option<NodeStyle> {
                $(let $column = self.$column.get(id)?;)+
                let grid = self.grid.get(id);
                Some(NodeStyle {
                    $($bfield: self.flags[id].bits.contains(NodeBits::$bit),)+
                    $($($field: $column.$field,)+)+
                    $($sfield: self.$scolumn.get(id).copied().unwrap_or_else(|| $sdefault),)+
                    $($ofield: self.$ocolumn.get(id).cloned(),)+
                    grid_template_rows: grid.map_or_else(Vec::new, |grid| grid.grid_template_rows.clone()),
                    grid_template_columns: grid.map_or_else(Vec::new, |grid| grid.grid_template_columns.clone()),
                    cursor: self.authored_cursor(id),
                })
            }

            pub(super) fn replace(&mut self, id: NodeId, style: NodeStyle) -> Dirty {
                let mut flags = self.write_bits(id, &style);
                $(let current = &mut self.$column[id];
                    $(if update(&mut current.$field, style.$field) { flags |= $dirty; })+
                )+
                flags | self.write_cold(id, style)
            }

            fn write_bits(&mut self, id: NodeId, style: &NodeStyle) -> Dirty {
                let mut flags = Dirty::empty();
                let row = &mut self.flags[id];
                $(if row.bits.contains(NodeBits::$bit) != style.$bfield {
                    row.bits.set(NodeBits::$bit, style.$bfield);
                    flags |= $bdirty;
                })+
                flags
            }

            fn write_cold(&mut self, id: NodeId, style: NodeStyle) -> Dirty {
                let mut flags = Dirty::empty();
                $(if set_nondefault(&mut self.$scolumn, id, style.$sfield, $sdefault) { flags |= $sdirty; })+
                $(if update_sparse(&mut self.$ocolumn, id, style.$ofield) { flags |= $odirty; })+
                let grid = GridStyle {
                    grid_template_rows: style.grid_template_rows,
                    grid_template_columns: style.grid_template_columns,
                };
                if update_sparse(&mut self.grid, id, (!grid.is_empty()).then_some(grid)) {
                    flags |= STYLE_LAYOUT;
                }
                if self.set_authored_cursor(id, style.cursor) { flags |= Dirty::HIT; }
                flags
            }

            pub(super) fn apply_property(&mut self, id: NodeId, name: &str, $value: &UiValue) -> Option<Dirty> {
                let (changed, flags) = match name {
                    $($bname => {
                        let value = if *$value == UiValue::Null { false } else { typed_value!($value, Bool)? };
                        let flags = &mut self.flags[id];
                        let changed = flags.bits.contains(NodeBits::$bit) != value;
                        flags.bits.set(NodeBits::$bit, value);
                        (changed, $bdirty)
                    },)+
                    $($($($name => (update(&mut self.$column[id].$field, if *$value == UiValue::Null { $default } else { $read }), $dirty),)?)*)+
                    $($($sname => (set_nondefault(&mut self.$scolumn, id, if *$value == UiValue::Null { $sdefault } else { $sread }, $sdefault), $sdirty),)?) +
                    $($($oname => (update_sparse(&mut self.$ocolumn, id, if *$value == UiValue::Null { None } else { $oread }), $odirty),)?) +
                    "cursor" => (self.set_authored_cursor(id, read_cursor($value)?), Dirty::HIT),
                    "grid-template-rows" | "grid-template-columns" => (
                        self.set_grid_tracks(id, name == "grid-template-rows", parse_grid_tracks($value)?),
                        STYLE_LAYOUT,
                    ),
                    "scroll-axis" => {
                        let (x, y) = scroll_overflow($value)?;
                        let row = &mut self.flags[id];
                        (update(&mut row.overflow_x, x) | update(&mut row.overflow_y, y), Dirty::ALL)
                    }
                    _ => if let Some(side) = border_width_side(name) {
                        let mut next = self.border_widths.get(id).copied().unwrap_or_default();
                        next[side] = optional_pixels($value)?;
                        (set_nondefault(&mut self.border_widths, id, next, [None; 4]), STYLE_LAYOUT)
                    } else if let Some(side) = border_inline_side(name) {
                        let mut next = self.border_inline_widths.get(id).copied().unwrap_or_default();
                        next[side] = optional_pixels($value)?;
                        (set_nondefault(&mut self.border_inline_widths, id, next, [None; 2]), STYLE_LAYOUT)
                    } else if let Some(corner) = corner_field(name) {
                        (update(corner(&mut self.visual[id].corners), optional_pixels($value)?.unwrap_or_default()), PAINT_HIT)
                    } else if let Some(edit) = DecorationEdit::parse(name, $value) {
                        (self.edit_decoration(id, |decoration| edit.apply(decoration))?, Dirty::PAINT)
                    } else {
                        let (edge, side) = edge_property(name)?;
                        let (column, default) = match edge {
                            LayoutEdge::Inset => (&mut self.inset, EdgeInsets::default()),
                            LayoutEdge::Padding => (&mut self.padding, EdgeInsets::ZERO),
                            LayoutEdge::Margin => (&mut self.margin, EdgeInsets::ZERO),
                        };
                        let next = read_edge(column.get(id).copied().unwrap_or(default), side, $value)?;
                        (set_nondefault(column, id, next, default), STYLE_LAYOUT)
                    },
                };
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
        const FOCUSABLE = 1 << 1;
        const AUTOFOCUS = 1 << 2;
        const STOP_PROPAGATION = 1 << 3;
    }
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct GridStyle {
    pub(crate) grid_template_rows: Vec<GridTrack>,
    pub(crate) grid_template_columns: Vec<GridTrack>,
}

impl GridStyle {
    fn is_empty(&self) -> bool {
        self.grid_template_rows.is_empty() && self.grid_template_columns.is_empty()
    }

    fn tracks_mut(&mut self, rows: bool) -> &mut Vec<GridTrack> {
        if rows {
            &mut self.grid_template_rows
        } else {
            &mut self.grid_template_columns
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct NodeCursor {
    authored: Option<CursorIcon>,
    interaction: Option<CursorIcon>,
}

fn set_nondefault<T: PartialEq>(column: &mut Column<T>, id: NodeId, value: T, default: T) -> bool {
    update_sparse(column, id, (value != default).then_some(value))
}

style_columns! {
    v;
    flags {
        clip_children: CLIP [Dirty::ALL] => "clip-children",
        focusable: FOCUSABLE [PAINT_A11Y] => "focusable",
        /// Nominates a default focus target when an enclosing modal opens.
        autofocus: AUTOFOCUS [PAINT_A11Y] => "autofocus",
        stop_propagation: STOP_PROPAGATION [Dirty::HIT.union(Dirty::A11Y)] => "stop-propagation" || stops_passive_pointer,
    }
    dense {
      flags: NodeFlags [bits] {
        display: Display [Dirty::ALL] = Display::default() => "display" =>
            parse_enum!(v, Display, "none" => None, "flex" => Flex, "grid" => Grid),
        overflow_x: Overflow [Dirty::ALL] = Overflow::Visible,
        overflow_y: Overflow [Dirty::ALL] = Overflow::Visible,
        pointer_filter: PointerFilter [PAINT_HIT.union(Dirty::A11Y)] = PointerFilter::Pass => "pointer-filter" =>
            parse_enum!(v, PointerFilter, "pass" => Pass, "stop" => Stop, "ignore-self" => IgnoreSelf, "ignore-tree" => IgnoreTree),
        z_index: i32 [PAINT_HIT] = 0 => "z-index" => v.pixel_scalar()? as i32,
        opacity: f32 [Dirty::PAINT] = 1.0 => "opacity" => v.pixel_scalar()?.clamp(0.0, 1.0),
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
      layout: LayoutStyle {
        width: Length [STYLE_LAYOUT] = Length::Auto => "width" => v.length()?,
        height: Length [STYLE_LAYOUT] = Length::Auto => "height" => v.length()?,
        min_width: Length [STYLE_LAYOUT] = Length::Auto => "min-width" => v.length()?,
        min_height: Length [STYLE_LAYOUT] = Length::Auto => "min-height" => v.length()?,
        max_width: Length [STYLE_LAYOUT] = Length::Auto => "max-width" => v.length()?,
        max_height: Length [STYLE_LAYOUT] = Length::Auto => "max-height" => v.length()?,
        direction: LayoutDirection [STYLE_LAYOUT] = LayoutDirection::Inherit => "direction" =>
            parse_enum!(v, LayoutDirection, "ltr" => Ltr, "rtl" => Rtl, "inherit" => Inherit),
        flex_direction: FlexDirection [STYLE_LAYOUT] = FlexDirection::default() => "flex-direction" =>
            parse_enum!(v, FlexDirection, "row" => Row, "column" => Column,
                "row-reverse" => RowReverse, "column-reverse" => ColumnReverse),
        flex_grow: f32 [STYLE_LAYOUT] = 0.0 => "flex-grow" => v.pixel_scalar()?,
        flex_shrink: f32 [STYLE_LAYOUT] = 1.0 => "flex-shrink" => v.pixel_scalar()?,
        flex_wrap: FlexWrap [STYLE_LAYOUT] = FlexWrap::default() => "flex-wrap" =>
            parse_enum!(v, FlexWrap, "wrap" => Wrap, "no-wrap" => NoWrap, "wrap-reverse" => WrapReverse),
        align_items: AlignItems [STYLE_LAYOUT] = AlignItems::default() => "align-items" | "align" =>
            parse_enum!(v, AlignItems, "start" => START, "center" => CENTER,
                "end" | "bottom-left" => END, "stretch" => STRETCH),
        align_self: Option<AlignSelf> [STYLE_LAYOUT] = None => "align-self" => read_align_self(v)?,
        justify_content: JustifyContent [STYLE_LAYOUT] = JustifyContent::default() => "justify-content" =>
            parse_enum!(v, JustifyContent, "start" => START, "center" => CENTER, "end" => END,
                "space-between" => SPACE_BETWEEN, "space-around" => SPACE_AROUND,
                "space-evenly" => SPACE_EVENLY),
        position: Position [STYLE_LAYOUT] = Position::default() => "position" =>
            parse_enum!(v, Position, "relative" => Relative, "absolute" => Absolute),
        gap: Length [STYLE_LAYOUT] = Length::Px(0.0) => "gap" => v.length()?,
      }
      visual: VisualStyle {
        background: Color [Dirty::PAINT] = Color::TRANSPARENT => "background" | "bg" => typed_value!(v, Color)?,
        border_color: Color [Dirty::PAINT] = Color::TRANSPARENT => "border-color" => typed_value!(v, Color)?,
        text_color: Color [Dirty::PAINT] = Color::BLACK => "color" | "text-color" => typed_value!(v, Color)?,
        tint: Color [Dirty::PAINT] = Color::WHITE => "tint" => typed_value!(v, Color)?,
        corners: Corners [PAINT_HIT] = Corners::default() => "radius" => Corners::all(optional_pixels(v)?.unwrap_or_default()),
        border_width: f32 [STYLE_LAYOUT] = 0.0 => "border-width" => optional_pixels(v)?.unwrap_or_default(),
      }
    }
    sparse {
        /// Paints sprite and icon content horizontally reflected in a right-to-left layout.
        mirror_rtl in rtl_mirrors: bool [PAINT_HIT] = false => "mirror-rtl" =>
            if *v == UiValue::Null { false } else { typed_value!(v, Bool)? },
        /// Overrides the uniform layout border, in left, right, top, bottom order.
        border_width_overrides in border_widths: [Option<f32>; 4] [STYLE_LAYOUT] = [None; 4],
        /// Logical border widths, in start and end order.
        border_inline_widths in border_inline_widths: [Option<f32>; 2] [STYLE_LAYOUT] = [None; 2],
        inset in inset: EdgeInsets [STYLE_LAYOUT] = EdgeInsets::default(),
        padding in padding: EdgeInsets [STYLE_LAYOUT] = EdgeInsets::ZERO,
        margin in margin: EdgeInsets [STYLE_LAYOUT] = EdgeInsets::ZERO,
        /// Cascade precedence for the horizontal edges of padding, margin, inset, and border, respectively.
        inline_edge_precedence in edge_precedence: [InlineEdgePrecedence; 4] [STYLE_LAYOUT] = [InlineEdgePrecedence::default(); 4],
        /// Expands the node's pointer target in local coordinates without affecting layout or paint.
        hit_slop in hit_slops: EdgeInsets [Dirty::HIT] = EdgeInsets::ZERO => "hit-slop" => EdgeInsets::all(v.length()?),
        backdrop_blur in backdrop_blurs: f32 [Dirty::PAINT] = 0.0 => "backdrop-blur" => v.pixel_scalar()?,
    }
    optional {
        /// Clips this node and its inline descendants without changing layout.
        clip_path in clip_paths: ClipPath [PAINT_HIT] => "clip-path" => ClipPath::parse(v.as_str()?)?,
        /// Vertical spacing between rows. Falls back to `gap`.
        row_gap in row_gaps: Length [STYLE_LAYOUT] => "row-gap" => Some(v.length()?),
        /// Horizontal spacing between columns. Falls back to `gap`.
        column_gap in column_gaps: Length [STYLE_LAYOUT] => "column-gap" => Some(v.length()?),
        aspect_ratio in aspect_ratio: f32 [STYLE_LAYOUT] => "aspect-ratio" => if *v == UiValue::Null || v.as_str() == Some("auto") { None } else {
            Some(v.pixel_scalar().filter(|ratio| ratio.is_finite() && *ratio > 0.0)?)
        },
        tab_index in tab_indices: i32 [PAINT_A11Y] => "tab-index" =>
            if *v == UiValue::Null { None } else { Some(v.pixel_scalar()? as i32) },
        /// Paint-only border widths. Layout uses `border_width` and `border_width_overrides`.
        paint_border in paint_borders: BorderWidths [Dirty::PAINT | Dirty::HIT],
        decoration in decorations: QuadDecoration [Dirty::PAINT],
    }
}

impl NodeStyle {
    /// Configures a style value before attaching it to a node.
    pub fn with(mut self, edit: impl FnOnce(&mut Self)) -> Self {
        edit(&mut self);
        self
    }

    pub fn clips_children(&self) -> bool {
        clip_axes(self.clip_children, [self.overflow_x, self.overflow_y]).contains(&true)
    }

    pub fn scrolls(&self) -> bool {
        [self.overflow_x, self.overflow_y].contains(&Overflow::Scroll)
    }
}

impl NodeFlags {
    pub(crate) fn stops_passive_pointer(self) -> bool {
        self.pointer_filter == PointerFilter::Stop
    }

    pub(crate) fn clip_axes(self) -> [bool; 2] {
        clip_axes(self.clip_children(), [self.overflow_x, self.overflow_y])
    }

    pub(crate) fn scrolls(self) -> bool {
        self.scroll_axes().contains(&true)
    }

    pub(crate) fn scroll_axes(self) -> [bool; 2] {
        [self.overflow_x, self.overflow_y].map(|overflow| overflow == Overflow::Scroll)
    }
}

fn clip_axes(clip: bool, overflow: [Overflow; 2]) -> [bool; 2] {
    overflow.map(|axis| clip || axis != Overflow::Visible)
}

#[derive(PartialEq)]
pub(super) struct StyleKeys {
    pub(super) order: (Display, i32, [bool; 2]),
    pub(super) hit: (
        PointerFilter,
        Corners,
        BorderWidths,
        EdgeInsets,
        Option<CursorIcon>,
    ),
}

impl StyleColumns {
    pub(crate) fn edit_decoration(
        &mut self,
        id: NodeId,
        edit: impl FnOnce(&mut QuadDecoration) -> Option<bool>,
    ) -> Option<bool> {
        if let Some(decoration) = self.decorations.get_mut(id) {
            let changed = edit(decoration)?;
            if changed && *decoration == QuadDecoration::default() {
                self.decorations.remove(id);
            }
            return Some(changed);
        }
        let mut decoration = QuadDecoration::default();
        let changed = edit(&mut decoration)?;
        if changed {
            self.decorations.insert(id, decoration);
        }
        Some(changed)
    }

    pub(super) fn keys(&self, id: NodeId, direction: Direction) -> StyleKeys {
        let flags = self.flags[id];
        StyleKeys {
            order: (flags.display, flags.z_index, flags.clip_axes()),
            hit: (
                flags.pointer_filter,
                self.visual[id].corners,
                self.painted_border(id, direction),
                self.hit_slops.get(id).copied().unwrap_or(EdgeInsets::ZERO),
                self.authored_cursor(id),
            ),
        }
    }

    pub(crate) fn authored_cursor(&self, id: NodeId) -> Option<CursorIcon> {
        self.cursors.get(id)?.authored
    }

    pub(crate) fn cursor(&self, id: NodeId) -> Option<CursorIcon> {
        let cursor = self.cursors.get(id)?;
        cursor.interaction.or(cursor.authored)
    }

    fn set_authored_cursor(&mut self, id: NodeId, cursor: Option<CursorIcon>) -> bool {
        let mut row = self.cursors.get(id).copied().unwrap_or_default();
        row.authored = cursor;
        set_nondefault(&mut self.cursors, id, row, NodeCursor::default())
    }

    pub(crate) fn set_interaction_cursor(
        &mut self,
        id: NodeId,
        cursor: Option<CursorIcon>,
    ) -> bool {
        let mut row = self.cursors.get(id).copied().unwrap_or_default();
        row.interaction = cursor;
        set_nondefault(&mut self.cursors, id, row, NodeCursor::default())
    }

    pub(crate) fn painted_border(&self, id: NodeId, direction: Direction) -> BorderWidths {
        self.paint_borders
            .get(id)
            .copied()
            .unwrap_or_else(|| self.layout_border(id, direction))
    }

    fn set_grid_tracks(&mut self, id: NodeId, rows: bool, tracks: Vec<GridTrack>) -> bool {
        if let Some(grid) = self.grid.get_mut(id) {
            let changed = update(grid.tracks_mut(rows), tracks);
            if changed && grid.is_empty() {
                self.grid.remove(id);
            }
            return changed;
        }
        if tracks.is_empty() {
            return false;
        }
        let mut grid = GridStyle::default();
        *grid.tracks_mut(rows) = tracks;
        self.grid.insert(id, grid);
        true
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

fn corner_field(name: &str) -> Option<CornerField> {
    Some(match name {
        "radius-top-left" => |corners| &mut corners.top_left,
        "radius-top-right" => |corners| &mut corners.top_right,
        "radius-bottom-right" => |corners| &mut corners.bottom_right,
        "radius-bottom-left" => |corners| &mut corners.bottom_left,
        _ => return None,
    })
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

fn read_cursor(value: &UiValue) -> Option<Option<CursorIcon>> {
    if *value == UiValue::Null || value.as_str() == Some("auto") {
        return Some(None);
    }
    Some(Some(CursorIcon::from_css_name(value.as_str()?)?))
}

enum LayoutEdge {
    Inset,
    Padding,
    Margin,
}

fn edge_property(name: &str) -> Option<(LayoutEdge, &str)> {
    let (group, side) = name.split_at(name.find('-').unwrap_or(name.len()));
    let edge = match group {
        "inset" if !matches!(side, "-x" | "-y") => LayoutEdge::Inset,
        "padding" => LayoutEdge::Padding,
        "margin" => LayoutEdge::Margin,
        _ => return None,
    };
    Some((edge, side))
}

fn read_edge(mut edges: EdgeInsets, side: &str, value: &UiValue) -> Option<EdgeInsets> {
    let length = value.length()?;
    let physical = (!matches!(value, UiValue::Null)).then_some(length);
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
