//! Structure-of-Arrays retained [`UiTree`] with `O(dirty)` invalidation tracking.

use std::{
    iter::successors,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use bitflags::bitflags;
use fret_render::{
    Affine2d, BlendMode, BorderWidths, Color, Corners, Icon, Isolation, MaterialId,
    NineSliceInsets, QuadDecoration, Rect, TextureId, UvRect,
};
use rustc_hash::FxHashSet;
use slotmap::{SecondaryMap, SlotMap, SparseSecondaryMap, new_key_type};
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};
use thiserror::Error;

use crate::behaviors::{FocusState, Interaction, LayerStack, MotionProperty, MotionState};
use crate::input::{CursorIcon, InputState, SeatId};
use crate::layout::{
    AlignItems, AlignSelf, Direction, Display, EdgeInsets, FlexDirection, FlexWrap, GridTrack,
    JustifyContent, LayoutDirection, LayoutState, Length, Overflow, OverscrollBehavior, Position,
};
use crate::observe::{InvalidationCause, Observation};
use crate::removals::Removals;
use crate::semantics::{A11yChange, SemanticsNode};
pub use crate::state::PseudoState;
use crate::{
    paint::PaintScratch,
    text::{RichText, TextContent, TextEditState, TextStyle},
    value::{UiValue, update, update_str},
};

new_key_type! {
    /// Stable generational identifier for a retained UI node.
    pub struct NodeId;
}

/// Process-unique identity for the tree that owns a set of node IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TreeId(u64);

static NEXT_IDENTITY: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_identity() -> u64 {
    let mut id = NEXT_IDENTITY.load(Ordering::Relaxed);
    loop {
        let next = id.checked_add(1).expect("identity space exhausted");
        match NEXT_IDENTITY.compare_exchange_weak(id, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return id,
            Err(current) => id = current,
        }
    }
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
        const ALL    = Self::STYLE.bits() | Self::LAYOUT.bits() | Self::PAINT.bits() | Self::HIT.bits() | Self::A11Y.bits();
    }
}

use DirtyFlags as Dirty;

const STYLE_LAYOUT: Dirty = Dirty::ALL.difference(Dirty::A11Y);
const TOPOLOGY_DIRTY: Dirty = Dirty::ALL.difference(Dirty::STYLE);
const PAINT_HIT: Dirty = Dirty::PAINT.union(Dirty::HIT);
const PAINT_A11Y: Dirty = Dirty::PAINT.union(Dirty::A11Y);
const TEXT_LAYOUT: Dirty = Dirty::LAYOUT.union(Dirty::PAINT);

records! {
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    pub enum PointerEvents { #[default] Auto, BoxNone, None }
    #[derive(Clone, PartialEq)]
    /// Compact node kind distinguishing rendering and interaction semantics.
    pub enum NodeKind {
        Box,
        Text(SmolStr),
        RichText(Arc<RichText>),
        /// A monochrome vector icon fitted to the content box and painted with `color`.
        Icon(Icon),
        Sprite { texture: TextureId, uv: UvRect, nine_slice: Option<NineSliceInsets> },
        Viewport { texture: TextureId, uv: UvRect, interactive: bool },
        Custom { material: MaterialId, vertex_count: u32 },
    }
}

macro_rules! typed_value {
    ($value:expr, $kind:ident) => {
        match $value {
            UiValue::$kind(value) => Some(*value),
            _ => None,
        }
    };
}

impl NodeKind {
    /// Creates a custom material node with the instanced-quad vertex count.
    pub const fn custom(material: MaterialId) -> Self {
        Self::Custom {
            material,
            vertex_count: 4,
        }
    }

    accessors! {
        /// Applies a property to a compatible primitive.
        #[must_use]
        pub fn apply_property(&mut self, name: &str, value: &UiValue) -> bool = self.update_property(name, value).is_some();
        pub fn text_content(&self) -> Option<TextContent<'_>> = match self {
            Self::Text(text) => Some(TextContent::Plain(text)),
            Self::RichText(text) => Some(TextContent::Rich(text)),
            _ => None,
        };
    }
    fn update_property(&mut self, name: &str, value: &UiValue) -> Option<bool> {
        use UiValue as V;
        Some(match (name, self) {
            ("value", Self::Text(text)) => match value {
                V::Str(value) => update_str(text, value),
                V::I64(value) => update(text, format_smolstr!("{value}")),
                V::F64(value) => update(text, format_smolstr!("{value}")),
                V::Bool(value) => update(text, format_smolstr!("{value}")),
                _ => update(text, SmolStr::default()),
            },
            ("texture", Self::Sprite { texture, .. } | Self::Viewport { texture, .. }) => {
                update(texture, typed_value!(value, Texture)?)
            }
            ("uv", Self::Sprite { uv, .. } | Self::Viewport { uv, .. }) => {
                let [u0, v0, u1, v1] = typed_value!(value, Vec4)?;
                update(uv, UvRect { u0, v0, u1, v1 })
            }
            ("nine-slice", Self::Sprite { nine_slice, .. }) => {
                let [left, right, top, bottom] = typed_value!(value, Vec4)?;
                let insets = NineSliceInsets {
                    left,
                    top,
                    right,
                    bottom,
                    inset_scale: 1.0,
                };
                update(nine_slice, Some(insets))
            }
            ("interactive", Self::Viewport { interactive, .. }) => {
                update(interactive, typed_value!(value, Bool)?)
            }
            ("material", kind) => {
                let material = MaterialId(typed_value!(value, I64)?.try_into().ok()?);
                match kind {
                    Self::Custom {
                        material: current, ..
                    } => update(current, material),
                    _ => update(kind, Self::custom(material)),
                }
            }
            ("vertex-count", Self::Custom { vertex_count, .. }) => {
                update(vertex_count, typed_value!(value, I64)?.try_into().ok()?)
            }
            _ => return None,
        })
    }
}

macro_rules! fields_with_defaults {
    ($(#[$meta:meta])* $name:ident { $($(#[$doc:meta])* $field:ident: $ty:ty = $default:expr,)+ }) => {
        $(#[$meta])* pub struct $name { $($(#[$doc])* pub $field: $ty,)+ }
        impl Default for $name {
            fn default() -> Self { Self { $($field: $default,)+ } }
        }
    };
}

macro_rules! node_style {
    ($value:ident; $($base:expr => {
        $($(#[$doc:meta])* $field:ident: $ty:ty = $default:expr
            $(=> $name:pat => $read:expr)?,)+
    })+) => {
        fields_with_defaults! {
            /// Style payload stored in the SoA style column.
            #[derive(Debug, Clone, PartialEq)]
            #[non_exhaustive]
            NodeStyle { $($($(#[$doc])* $field: $ty = $default,)+)+ }
        }
        impl NodeStyle {
            /// Configures a style value before attaching it to a node.
            pub fn with(mut self, edit: impl FnOnce(&mut Self)) -> Self { edit(&mut self); self }

            fn changed_flags(&self, other: &Self) -> Dirty {
                let mut flags = Dirty::empty();
                $(if $(self.$field != other.$field)||+ { flags |= $base; })+
                flags
            }
            fn update_property(&mut self, name: &str, $value: &UiValue) -> Option<Dirty> {
                let (changed, flags) = match name {
                    $($($($name => (update(&mut self.$field, $read), $base),)?)+)+
                    "overflow" => {
                        let overflow = parse_overflow($value)?;
                        (update(&mut self.overflow_x, overflow) | update(&mut self.overflow_y, overflow), Dirty::ALL)
                    },
                    _ => if let Some(changed) = self.update_decoration(name, $value) {
                        (changed, Dirty::PAINT)
                    } else {
                        (self.update_edges(name, $value)?, STYLE_LAYOUT)
                    },
                };
                Some(if changed { flags } else { Dirty::empty() })
            }
        }
    };
}

macro_rules! parse_enum {
    ($value:ident, $ty:ident, $($name:pat => $variant:ident),+ $(,)?) => {
        match $value.as_str()? { $($name => $ty::$variant,)+ _ => return None }
    };
}

pub(crate) use parse_enum;

fn parse_overflow(value: &UiValue) -> Option<Overflow> {
    if *value == UiValue::Null {
        return Some(Overflow::Visible);
    }
    Some(
        parse_enum!(value, Overflow, "visible" => Visible, "clip" => Clip, "hidden" => Hidden, "scroll" => Scroll),
    )
}

node_style! {
    v;
    Dirty::ALL => {
        display: Display = Display::default() => "display" =>
            parse_enum!(v, Display, "none" => None, "flex" => Flex, "grid" => Grid),
        overflow_x: Overflow = Overflow::Visible => "overflow-x" => parse_overflow(v)?,
        overflow_y: Overflow = Overflow::Visible => "overflow-y" => parse_overflow(v)?,
        clip_children: bool = false => "clip-children" => typed_value!(v, Bool)?,
    }
    STYLE_LAYOUT => {
        width: Length = Length::Auto => "width" => v.length()?,
        height: Length = Length::Auto => "height" => v.length()?,
        min_width: Length = Length::Auto => "min-width" => v.length()?,
        min_height: Length = Length::Auto => "min-height" => v.length()?,
        max_width: Length = Length::Auto => "max-width" => v.length()?,
        max_height: Length = Length::Auto => "max-height" => v.length()?,
        aspect_ratio: Option<f32> = None => "aspect-ratio" => if *v == UiValue::Null || v.as_str() == Some("auto") { None } else {
            Some(v.pixel_scalar().filter(|ratio| ratio.is_finite() && *ratio > 0.0)?)
        },
        direction: LayoutDirection = LayoutDirection::Inherit => "direction" =>
            parse_enum!(v, LayoutDirection, "ltr" => Ltr, "rtl" => Rtl, "inherit" => Inherit),
        flex_direction: FlexDirection = FlexDirection::default() => "flex-direction" =>
            parse_enum!(v, FlexDirection, "row" => Row, "column" => Column,
                "row-reverse" => RowReverse, "column-reverse" => ColumnReverse),
        flex_wrap: FlexWrap = FlexWrap::default() => "flex-wrap" =>
            parse_enum!(v, FlexWrap, "wrap" => Wrap, "no-wrap" => NoWrap, "wrap-reverse" => WrapReverse),
        flex_grow: f32 = 0.0 => "flex-grow" => v.pixel_scalar()?,
        flex_shrink: f32 = 1.0 => "flex-shrink" => v.pixel_scalar()?,
        grid_template_rows: Vec<GridTrack> = Vec::new(),
        grid_template_columns: Vec<GridTrack> = Vec::new(),
        align_items: AlignItems = AlignItems::default() => "align-items" | "align" =>
            parse_enum!(v, AlignItems, "start" => START, "center" => CENTER,
                "end" | "bottom-left" => END, "stretch" => STRETCH),
        align_self: Option<AlignSelf> = None,
        justify_content: JustifyContent = JustifyContent::default() => "justify-content" =>
            parse_enum!(v, JustifyContent, "start" => START, "center" => CENTER, "end" => END,
                "space-between" => SPACE_BETWEEN, "space-around" => SPACE_AROUND,
                "space-evenly" => SPACE_EVENLY),
        position: Position = Position::default() => "position" =>
            parse_enum!(v, Position, "relative" => Relative, "absolute" => Absolute),
        inset: EdgeInsets = EdgeInsets::default(),
        padding: EdgeInsets = EdgeInsets::ZERO,
        margin: EdgeInsets = EdgeInsets::ZERO,
        gap: Length = Length::Px(0.0) => "gap" => v.length()?,
        border_width: f32 = 0.0 => "border-width" => v.pixel_scalar()?.max(0.0),
    }
    PAINT_A11Y => {
        focusable: bool = false => "focusable" => typed_value!(v, Bool)?,
        /// Nominates a default focus target when an enclosing modal opens.
        autofocus: bool = false => "autofocus" => typed_value!(v, Bool)?,
        tab_index: Option<i32> = None => "tab-index" =>
            if *v == UiValue::Null { None } else { Some(v.pixel_scalar()? as i32) },
    }
    PAINT_HIT => {
        pointer_events: PointerEvents = PointerEvents::Auto => "pointer-events" =>
            parse_enum!(v, PointerEvents, "auto" => Auto, "box-none" => BoxNone, "none" => None),
        z_index: i32 = 0 => "z-index" => v.pixel_scalar()? as i32,
        corners: Corners = Corners::default() => "radius" => Corners::all(v.pixel_scalar()?.max(0.0)),
    }
    Dirty::HIT.union(Dirty::A11Y) => {
        stop_propagation: bool = false => "stop-propagation" => typed_value!(v, Bool)?,
    }
    Dirty::HIT => {
        overscroll_behavior: OverscrollBehavior = OverscrollBehavior::Auto => "overscroll-behavior" =>
            parse_enum!(v, OverscrollBehavior, "auto" => Auto, "contain" => Contain),
        cursor: Option<CursorIcon> = None => "cursor" =>
            if *v == UiValue::Null || v.as_str() == Some("auto") { None } else { Some(CursorIcon::from_css_name(v.as_str()?)?) },
        /// Expands the node's pointer target in local coordinates without affecting layout or paint.
        hit_slop: EdgeInsets = EdgeInsets::ZERO,
    }
    Dirty::PAINT => {
        background: Color = Color::TRANSPARENT => "background" | "bg" => typed_value!(v, Color)?,
        border_color: Color = Color::TRANSPARENT => "border-color" => typed_value!(v, Color)?,
        /// Per-side visual border widths. Layout uses `border_width`.
        paint_border: Option<BorderWidths> = None,
        /// Signed shadow sigma in logical pixels (positive for drop, negative for inset).
        shadow_blur: f32 = 0.0 => "shadow-blur" => v.pixel_scalar()?,
        decoration: Option<Box<QuadDecoration>> = None,
        backdrop_blur: f32 = 0.0 => "backdrop-blur" => v.pixel_scalar()?,
        text_color: Color = Color::BLACK => "color" | "text-color" => typed_value!(v, Color)?,
        tint: Color = Color::WHITE => "tint" => typed_value!(v, Color)?,
        opacity: f32 = 1.0 => "opacity" => v.pixel_scalar()?.clamp(0.0, 1.0),
        /// Controls whether this node and its inline descendants paint into a separate layer.
        isolation: Isolation = Isolation::Auto => "isolation" =>
            parse_enum!(v, Isolation, "auto" => Auto, "isolate" => Isolate),
        /// How this node's layer composites with earlier draws.
        blend_mode: BlendMode = BlendMode::SrcOver => "blend-mode" =>
            parse_enum!(v, BlendMode, "src-over" => SrcOver, "multiply" => Multiply, "screen" => Screen, "additive" => Additive),
    }
}

impl NodeStyle {
    accessors! {
        pub fn clips_children(&self) -> bool = self.clip_axes().into_iter().any(|axis| axis);
        pub fn scrolls(&self) -> bool = self.scroll_axes().into_iter().any(|axis| axis);
        pub(crate) fn scroll_axes(&self) -> [bool; 2] = [self.overflow_x, self.overflow_y].map(|overflow| overflow == Overflow::Scroll);
        pub(crate) fn clip_axes(&self) -> [bool; 2] = [self.overflow_x, self.overflow_y].map(|overflow| self.clip_children || overflow != Overflow::Visible);
        pub(crate) fn painted_border(&self) -> BorderWidths = self.paint_border.unwrap_or(BorderWidths::all(self.border_width));
        fn paint_order_key(&self) -> (Display, i32, [bool; 2]) = (self.display, self.z_index, self.clip_axes());
        fn hit_shape_key(&self) -> (PointerEvents, Corners, EdgeInsets, Option<CursorIcon>) = (self.pointer_events, self.corners, self.hit_slop, self.cursor);
        /// Applies a named style property shared by declarative and runtime updates.
        #[must_use]
        pub fn apply_property(&mut self, name: &str, value: &UiValue) -> bool = self.update_property(name, value).is_some();
    }
    fn update_decoration(&mut self, name: &str, value: &UiValue) -> Option<bool> {
        use fret_render::{BorderStyle, LinearGradient};
        let mut next = self.decoration.as_deref().copied().unwrap_or_default();
        let gradient = || {
            next.gradient.unwrap_or(LinearGradient {
                angle: 0.0,
                start: Color::TRANSPARENT,
                end: Color::TRANSPARENT,
            })
        };
        match name {
            "rim-color" => next.rim_color = value.as_color()?,
            "ring-color" => next.ring_color = value.as_color()?,
            "ring-width" => next.ring_width = value.pixel_scalar()?,
            "ring-offset" => next.ring_offset = value.pixel_scalar()?,
            "shadow-offset" => next.shadow_offset = value.as_vec2()?,
            "shadow-offset-x" => next.shadow_offset[0] = value.pixel_scalar()?,
            "shadow-offset-y" => next.shadow_offset[1] = value.pixel_scalar()?,
            "shadow-spread" => next.shadow_spread = value.pixel_scalar()?,
            "shadow-color" => next.shadow_color = value.as_color()?,
            "border-style" => {
                next.border_style =
                    parse_enum!(value, BorderStyle, "solid" => Solid, "dashed" => Dashed)
            }
            "gradient-angle" => {
                next.gradient = Some(LinearGradient {
                    angle: value.pixel_scalar()?,
                    ..gradient()
                })
            }
            "gradient-start" => {
                next.gradient = Some(LinearGradient {
                    start: value.as_color()?,
                    ..gradient()
                })
            }
            "gradient-end" => {
                next.gradient = Some(LinearGradient {
                    end: value.as_color()?,
                    ..gradient()
                })
            }
            _ => return None,
        }
        let old = self.decoration.as_deref().copied().unwrap_or_default();
        let changed = old != next;
        if changed {
            self.decoration = (next != QuadDecoration::default()).then(|| Box::new(next));
        }
        Some(changed)
    }

    fn update_edges(&mut self, name: &str, value: &UiValue) -> Option<bool> {
        let (group, side) = name.split_at(name.find('-').unwrap_or(name.len()));
        let edges = match group {
            "padding" => &mut self.padding,
            "margin" => &mut self.margin,
            "inset" => &mut self.inset,
            _ => return None,
        };
        let length = value.length()?;
        let physical = (!matches!(value, UiValue::Null)).then_some(length);
        Some(match side {
            "" => update(edges, EdgeInsets::all(length)),
            "-start" => update(&mut edges.start, length),
            "-end" => update(&mut edges.end, length),
            "-top" => update(&mut edges.top, length),
            "-bottom" => update(&mut edges.bottom, length),
            "-left" => update(&mut edges.left, physical),
            "-right" => update(&mut edges.right, physical),
            _ => return None,
        })
    }
}

records! {
    #[derive(Clone, Default)]
    pub(crate) struct NodeLinks { pub(crate) parent: Option<NodeId>, children: SmallVec<[NodeId; 4]>, key: Option<SmolStr> }
    #[derive(Clone, Copy)]
    #[derive(PartialEq)]
    pub(crate) struct MaterialParameters { pub bytes: [u8; 64], pub len: u8 }
    #[derive(Error, PartialEq, Eq)]
    #[non_exhaustive]
    /// Errors produced by tree mutations.
    pub enum TreeError {
        #[error("invalid layer anchor, parent, or surface")] InvalidLayer,
        #[error("widget registry belongs to a different tree")] ForeignTree,
        #[error("node does not exist")] MissingNode,
        #[error("cannot reparent a node beneath itself or its descendant")] CycleDetected,
        #[error("children must be a permutation of the existing child list")] InvalidChildOrder,
        #[error("material parameters exceed 64 bytes")] MaterialParametersTooLarge,
        #[error("node does not use a custom material")] NotCustomMaterial,
        #[error("text is composing")] TextComposing,
    }
}

type NodeMap<T> = SecondaryMap<NodeId, T>;

macro_rules! accessors {
    ($($(#[$doc:meta])* $vis:vis fn $name:ident$(<$generic:ident>)?($($args:tt)*) -> $out:ty = $body:expr;)*) => {
        $($(#[$doc])* $vis fn $name$(<$generic>)?($($args)*) -> $out { $body })*
    };
}
pub(crate) use accessors;

macro_rules! records {
    ($(#[derive($($derive:ident),*)] $(#[$doc:meta])* $vis:vis $kind:ident $name:ident $body:tt $(;)?)*) => {
        $(records!(@item #[derive(Debug, $($derive),*)] $(#[$doc])* $vis $kind $name $body);)*
    };
    (@item $(#[$meta:meta])* $vis:vis struct $name:ident ($($field:tt)*)) => {
        $(#[$meta])* $vis struct $name($($field)*);
    };
    (@item $(#[$meta:meta])* $vis:vis $kind:ident $name:ident {$($fields:tt)*}) => {
        $(#[$meta])* $vis $kind $name { $($fields)* }
    };
}
pub(crate) use records;

// Declare node columns and subtree cleanup together.
macro_rules! tree_columns {
    (
        maps { $($map_vis:vis $map:ident: $value:ty
            $(=> $get:ident -> $out:ty $([$($method:ident),+])?)?,)* }
        sets { $($set_vis:vis $set:ident,)* }
        fields { $($field_vis:vis $field:ident: $ty:ty,)* }
    ) => {
        #[derive(Debug)]
        pub struct UiTree {
            id: TreeId,
            $($map_vis $map: $value,)*
            $($set_vis $set: FxHashSet<NodeId>,)*
            $($field_vis $field: $ty,)*
        }
        impl Default for UiTree {
            fn default() -> Self {
                Self {
                    id: TreeId(next_identity()),
                    $($map: Default::default(),)*
                    $($set: Default::default(),)*
                    $($field: Default::default(),)*
                }
            }
        }
        impl UiTree {
            $($(pub fn $get(&self, id: NodeId) -> $out { self.$map.get(id)$($(.$method())+)? })?)*
            fn clear_columns(&mut self, id: NodeId) {
                $(self.$map.remove(id);)*
                $(self.$set.remove(&id);)*
            }
        }
    };
}

tree_columns! {
    maps {
        pub(crate) kinds: NodeMap<NodeKind> => kind -> Option<&NodeKind>,
        pub(crate) styles: NodeMap<NodeStyle> => style -> Option<&NodeStyle>,
        pub(crate) bounds: NodeMap<Rect> => bounds -> Option<Rect> [copied],
        pub(crate) text_styles: NodeMap<TextStyle> => text_style -> Option<&TextStyle>,
        pub(crate) material_parameters: NodeMap<MaterialParameters>,
        pub(crate) pseudo: NodeMap<PseudoState> => pseudo_state -> PseudoState [copied, unwrap_or_default],
        pub(crate) local_pseudo: SparseSecondaryMap<NodeId, PseudoState>,
        pub(crate) focus_within: SparseSecondaryMap<NodeId, usize>,
        transforms: SparseSecondaryMap<NodeId, Transform2d> => transform -> Option<Transform2d> [copied],
        pub(crate) layer_offsets: NodeMap<[f32; 2]>,
        world_inv_affine: SparseSecondaryMap<NodeId, Option<Affine2d>>,
        pub(crate) scroll_offsets: NodeMap<[f32; 2]> => scroll_offset -> [f32; 2] [copied, unwrap_or_default],
        viewport_contents: NodeMap<[f32; 2]>,
        pub(crate) semantics: SparseSecondaryMap<NodeId, SemanticsNode>,
        pub(crate) a11y_dirty: SparseSecondaryMap<NodeId, A11yChange>,
        pub(crate) text_edits: SparseSecondaryMap<NodeId, TextEditState>,
    }
    sets { pub(crate) pseudo_dirty, pub(crate) finished_editing, }
    fields {
        pub(crate) links: SlotMap<NodeId, NodeLinks>,
        dirty: NodeMap<(Dirty, usize)>,
        dirty_queue: Vec<NodeId>,
        pub(crate) layout: LayoutState,
        pub(crate) paint_scratch: Mutex<PaintScratch>,
        pub(crate) root_direction: Direction,
        pub(crate) root_locale: Option<SmolStr>,
        pub(crate) focus: FocusState,
        pub(crate) layers: LayerStack,
        pub(crate) input: InputState,
        pub(crate) motion: MotionState,
        pub(crate) scroll_motion: crate::layout::scroll::ScrollMotion,
        pub(crate) tooltips: crate::behaviors::tooltip::TooltipState,
        pub(crate) observation: Option<Observation>,
        pub(crate) removals: Removals,
        affines_dirty: bool,
        pub(crate) dirty_visuals: bool,
    }
}

pub(crate) fn set_sparse<T: PartialEq>(
    column: &mut NodeMap<T>,
    id: NodeId,
    value: Option<T>,
) -> bool {
    let Some(value) = value else {
        return column.remove(id).is_some();
    };
    if let Some(slot) = column.get_mut(id) {
        return update(slot, value);
    }
    column.insert(id, value);
    true
}

impl UiTree {
    accessors! {
        pub fn new() -> Self = Self::default();
        pub fn id(&self) -> TreeId = self.id;
        pub fn len(&self) -> usize = self.links.len();
        pub fn is_empty(&self) -> bool = self.links.is_empty();
        pub fn children(&self, id: NodeId) -> &[NodeId] = self.links.get(id).map_or(&[], |l| l.children.as_slice());
        pub fn parent(&self, id: NodeId) -> Option<NodeId> = self.links.get(id).and_then(|l| l.parent);
        pub fn key(&self, id: NodeId) -> Option<&str> = self.links.get(id)?.key.as_deref();
        pub fn root_direction(&self) -> Direction = self.root_direction;
        pub fn root_locale(&self) -> Option<&str> = self.root_locale.as_deref();
        pub fn dirty_nodes(&self) -> &[NodeId] = &self.dirty_queue;
        pub fn dirty_flags(&self, id: NodeId) -> DirtyFlags = self.dirty.get(id).map_or(Dirty::empty(), |entry| entry.0);
        /// Reports whether the draw list needs rebuilding since the last `clear_dirty`.
        pub fn has_dirty_visuals(&self) -> bool = self.dirty_visuals;
        pub fn a11y_dirty(&self) -> impl Iterator<Item = (NodeId, A11yChange)> + '_ =
            self.a11y_dirty.iter().map(|(node, &change)| (node, change));
        pub fn has_a11y_dirty(&self) -> bool = !self.a11y_dirty.is_empty();
        /// Releases the publication set so a sparse update never scans a previous large allocation.
        pub fn clear_a11y_dirty(&mut self) -> () = self.a11y_dirty = SparseSecondaryMap::new();
        pub(crate) fn mark_semantics(&mut self, id: NodeId) -> () = { self.a11y_dirty.insert(id, A11yChange::Full); };
        pub fn text_edit(&self, id: NodeId) -> Option<&TextEditState> = self.text_edits.get(id);
        pub fn is_text_editing(&self, id: NodeId) -> bool = self.text_edit(id).is_some_and(TextEditState::is_editing);
        pub fn drain_pseudo_dirty(&mut self, matches: impl FnMut(&NodeId) -> bool) -> impl Iterator<Item = NodeId> =
            self.pseudo_dirty.extract_if(matches);
        /// Drains nodes whose value bindings may resume after an edit.
        pub fn drain_finished_text_edits(&mut self, matches: impl FnMut(&NodeId) -> bool) -> impl Iterator<Item = NodeId> =
            self.finished_editing.extract_if(matches);
        /// Cancels a reused node's interaction before its authored identity or binding changes.
        pub fn reset_interactive_state(&mut self, id: NodeId) -> () = {
            let _ = self.cancel_text_editing(id);
            self.recover_focus_where(id, |_, focused| focused == id);
            self.cancel_target_input(id, false);
            self.reset_scroll(id);
        };
        pub(crate) fn reset_scroll(&mut self, id: NodeId) -> () = {
            self.stop_scroll_motion(id);
            let scrolled = self.scroll_offsets.remove(id).is_some();
            self.spatial_changed(id, scrolled);
        };
        /// Invalidates text measurements when the caller changes the font database.
        pub fn invalidate_text_measurements(&mut self) -> () = {
            let nodes: SmallVec<[_; 16]> = self.kinds.iter()
                .filter_map(|(id, kind)| kind.text_content().is_some().then_some(id)).collect();
            for id in nodes { self.mark_dirty(id, TEXT_LAYOUT | Dirty::A11Y); }
        };
        pub(crate) fn invalidate_text_presentation(&mut self, root: NodeId) -> () = {
            let mut pending: SmallVec<[NodeId; 16]> = smallvec::smallvec![root];
            while let Some(id) = pending.pop() {
                if self.kinds[id].text_content().is_some() {
                    if let Some(edit) = self.text_edits.get_mut(id) { edit.invalidate_geometry(); }
                    self.mark_dirty(id, TEXT_LAYOUT);
                }
                pending.extend_from_slice(self.children(id));
            }
        };
        pub fn mark_dirty(&mut self, id: NodeId, flags: DirtyFlags) -> () = self.invalidate(id, flags, InvalidationCause::Mutation);
        pub fn set_text(&mut self, id: NodeId, text: impl Into<SmolStr>) -> Result<(), TreeError> = self.set_kind(id, NodeKind::Text(text.into()));
        pub(crate) fn has_visual_transforms(&self) -> bool = !self.transforms.is_empty() || !self.scroll_offsets.is_empty() || !self.layer_offsets.is_empty() || self.scroll_motion.has_overshoot();
        pub(crate) fn invalidate_affines(&mut self) -> () = self.affines_dirty = !self.transforms.is_empty();
        pub(crate) fn invalidate_paint_order(&mut self) -> () = {
            self.dirty_visuals = true;
            self.paint_scratch.get_mut().unwrap_or_else(PoisonError::into_inner).invalidate_order();
        };
        /// Overrides the default shaping properties for a text node.
        pub fn set_text_style(&mut self, id: NodeId, style: Option<TextStyle>) -> Result<(), TreeError> = {
            self.kind(id).ok_or(TreeError::MissingNode)?;
            if set_sparse(&mut self.text_styles, id, style) { self.mark_dirty(id, TEXT_LAYOUT | Dirty::A11Y); }
            Ok(())
        };
        /// Updates the inline payload used when extracting a custom material.
        pub fn set_material_parameters(&mut self, id: NodeId, payload: Option<&[u8]>) -> Result<(), TreeError> = {
            self.kind(id).ok_or(TreeError::MissingNode)?;
            let parameters = if let Some(payload) = payload {
                let mut bytes = [0; 64];
                bytes.get_mut(..payload.len()).ok_or(TreeError::MaterialParametersTooLarge)?.copy_from_slice(payload);
                Some(MaterialParameters { bytes, len: payload.len() as u8 })
            } else { None };
            if set_sparse(&mut self.material_parameters, id, parameters) { self.mark_dirty(id, Dirty::PAINT); }
            Ok(())
        };
        /// Sets the number of vertices emitted by a custom material. Zero skips the draw.
        pub fn set_custom_vertex_count(&mut self, id: NodeId, count: u32) -> Result<(), TreeError> = {
            let NodeKind::Custom { vertex_count, .. } = self.kinds.get_mut(id).ok_or(TreeError::MissingNode)? else {
                return Err(TreeError::NotCustomMaterial);
            };
            if update(vertex_count, count) { self.mark_dirty(id, Dirty::PAINT); }
            Ok(())
        };
        /// Applies a style edit with the same invalidation as [`Self::set_style`].
        pub fn style_mut(&mut self, id: NodeId, edit: impl FnOnce(&mut NodeStyle)) -> Result<(), TreeError> = {
            let mut style = self.style(id).ok_or(TreeError::MissingNode)?.clone();
            edit(&mut style);
            self.set_style(id, style)
        };
        /// Updates the fill color with paint-only invalidation.
        pub fn set_background(&mut self, id: NodeId, background: Color) -> Result<(), TreeError> = {
            self.style(id).ok_or(TreeError::MissingNode)?;
            let _ = self.apply_property(id, "background", &UiValue::Color(background));
            Ok(())
        };
        pub fn set_text_color(&mut self, id: NodeId, color: Color) -> Result<(), TreeError> =
            self.style_mut(id, |style| style.text_color = color);
        pub fn set_opacity(&mut self, id: NodeId, opacity: f32) -> Result<(), TreeError> =
            self.style_mut(id, |style| style.opacity = opacity.clamp(0.0, 1.0));
        pub fn set_border(&mut self, id: NodeId, width: f32, color: Color) -> Result<(), TreeError> =
            self.style_mut(id, |style| { style.border_width = width.max(0.0); style.border_color = color; });
        pub fn set_corners(&mut self, id: NodeId, corners: Corners) -> Result<(), TreeError> =
            self.style_mut(id, |style| style.corners = corners);
        pub fn set_bounds(&mut self, id: NodeId, rect: Rect) -> () = {
            if let Some(slot) = self.bounds.get_mut(id) && update(slot, rect) {
                self.mark_semantics(id);
                self.dirty_visuals = true;
                self.invalidate_pointer_geometry();
                if self.transforms.contains_key(id) { self.invalidate_affines(); }
            }
        };
        /// Clears dirty flags without freeing capacity. Pending layout solves are retained.
        pub fn clear_dirty(&mut self) -> () = {
            self.dirty_visuals = false;
            for id in self.dirty_queue.drain(..) { self.dirty[id].0 = Dirty::empty(); }
        };
    }
    pub fn spawn(&mut self, kind: NodeKind, style: NodeStyle) -> NodeId {
        let id = self.links.insert(NodeLinks::default());
        self.kinds.insert(id, kind);
        self.styles.insert(id, style);
        self.bounds.insert(id, Rect::default());
        self.layout.spawn(id);
        self.dirty.insert(id, (DirtyFlags::empty(), 0));
        self.update_focus_candidate(id);
        self.track_observation(|stats| stats.spawned += 1);
        self.invalidate(id, DirtyFlags::ALL, InvalidationCause::Topology);
        id
    }
    /// Inserts a new child of a live node.
    pub fn spawn_child(
        &mut self,
        parent: NodeId,
        kind: NodeKind,
        style: NodeStyle,
    ) -> Result<NodeId, TreeError> {
        self.kind(parent).ok_or(TreeError::MissingNode)?;
        let child = self.spawn(kind, style);
        self.reparent(child, None, Some(parent));
        Ok(child)
    }

    /// Finds the first keyed node in subtree order starting at `root`.
    pub fn find_by_key(&self, root: NodeId, key: &str) -> Option<NodeId> {
        self.kind(root)?;
        let mut pending: SmallVec<[_; 16]> = smallvec::smallvec![root];
        while let Some(id) = pending.pop() {
            if self.key(id) == Some(key) {
                return Some(id);
            }
            pending.extend(self.children(id).iter().rev().copied());
        }
        None
    }
    pub fn set_key(&mut self, id: NodeId, key: impl Into<SmolStr>) -> Result<(), TreeError> {
        let link = self.links.get_mut(id).ok_or(TreeError::MissingNode)?;
        if update(&mut link.key, Some(key.into())) {
            self.mark_semantics(id);
        }
        Ok(())
    }
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) -> Result<(), TreeError> {
        self.links.get(parent).ok_or(TreeError::MissingNode)?;
        let old = self.links.get(child).ok_or(TreeError::MissingNode)?.parent;
        if successors(Some(parent), |&id| self.parent(id)).any(|id| id == child) {
            return Err(TreeError::CycleDetected);
        }
        if old != Some(parent) {
            self.reparent(child, old, Some(parent));
        }
        Ok(())
    }
    accessors! {
        /// Makes the subtree a layout root and preserves its node IDs and content.
        pub fn detach_subtree(&mut self, id: NodeId) -> Result<(), TreeError> = {
            if let Some(parent) = self.links.get(id).ok_or(TreeError::MissingNode)?.parent {
                self.reparent(id, Some(parent), None);
            }
            Ok(())
        };
        fn reparent(&mut self, child: NodeId, old: Option<NodeId>, parent: Option<NodeId>) -> () = {
            let previous = self.routed_root(child);
            let next = parent.filter(|_| !self.layers.is_layer_root(child))
                .map_or(child, |parent| self.routed_root(parent));
            let retires_sessions = previous != next || parent.is_some_and(|id| !self.is_available(id));
            if retires_sessions { self.close_layers_in(child); }
            let focused: SmallVec<[_; 1]> = self.focused_seats().filter(|&(_, id)| self.is_within(id, child)).map(|(seat, id)| {
                let surface = self.focus_surface(seat).unwrap_or_else(|| self.interaction_root(child));
                (seat, id, surface, self.focus_trap(surface, seat))
            }).collect();
            if retires_sessions {
                self.cancel_text_edits_in(child);
                self.remove_subtree_input(child);
            } else if old.is_some() {
                self.cancel_presses_in(child);
                self.clear_hovers(Some(child));
            }
            let state_parent = self.state_parent(child);
            self.unlink(child, old);
            self.links[child].parent = parent;
            if let Some(parent) = parent { self.links[parent].children.push(child); }
            self.state_parent_changed(child, state_parent);
            if self.layers.placement(child).is_none() { self.layout.reparent(child, parent); }
            self.invalidate_affines();
            self.children_changed(old.into_iter().chain(parent));
            self.mark_dirty(child, Dirty::ALL);
            let masked = |id| self.text_presentation(id).is_masked();
            if !self.semantics.is_empty() && (old.is_some_and(masked) != parent.is_some_and(masked)) {
                self.invalidate_text_presentation(child);
            }
            if !retires_sessions && old.is_some() { self.cancel_unavailable_input(); }
            for (seat, id, surface, trap) in focused {
                let loses_focus = retires_sessions || trap.is_some_and(|scope| !self.is_within(id, scope))
                    || !self.can_interact_for_seat(surface, seat, id, Interaction::Focus);
                if loses_focus {
                    if seat == SeatId::PRIMARY { let _ = self.cancel_text_editing(id); }
                    self.clear_focus_for_seat(seat);
                    if let Some(scope) = trap { self.focus_layer(surface, scope, seat, |_| true); }
                }
            }
        };
    }
    #[must_use]
    pub fn remove_subtree(&mut self, id: NodeId) -> bool {
        if !self.links.contains_key(id) {
            return false;
        }
        self.suspend_input(id);
        let parent = self.parent(id);
        self.unlink(id, parent);
        self.children_changed(parent);

        let record_removals = self.removals.begin();
        let mut stack: SmallVec<[NodeId; 16]> = smallvec::smallvec![id];
        while let Some(curr) = stack.pop() {
            self.remove_input_node(curr);
            self.remove_focus_node(curr);
            self.motion.remove(curr);
            self.stop_scroll_motion(curr);
            self.layout.remove(curr);
            self.clear_columns(curr);
            if record_removals {
                self.removals.push(curr);
            }
            self.track_observation(|stats| stats.removed += 1);
            stack.extend(self.links.remove(curr).expect("live child").children);
            if let Some((flags, index)) = self.dirty.remove(curr)
                && !flags.is_empty()
            {
                self.dirty_queue.swap_remove(index);
                if let Some(&moved) = self.dirty_queue.get(index) {
                    self.dirty[moved].1 = index;
                }
            }
        }
        self.invalidate_affines();
        true
    }
    pub(crate) fn reparent_layer_layout(&mut self, id: NodeId, parent: Option<NodeId>) {
        self.layout.reparent(id, parent);
        if let Some(owner) = self.parent(id) {
            self.layout.reorder_children(
                owner,
                self.links[owner]
                    .children
                    .iter()
                    .copied()
                    .filter(|&id| self.layers.placement(id).is_none()),
            );
            self.children_changed([owner]);
        }
        self.mark_dirty(id, Dirty::ALL);
    }
    fn unlink(&mut self, child: NodeId, parent: Option<NodeId>) {
        if let Some(parent) = parent {
            self.links[parent].children.retain(|id| *id != child);
        }
    }
    fn children_changed(&mut self, parents: impl IntoIterator<Item = NodeId>) {
        self.invalidate_paint_order();
        for parent in parents {
            self.invalidate(parent, TOPOLOGY_DIRTY, InvalidationCause::Topology);
        }
    }

    /// Sets the sibling order while keeping all nodes attached to their current parent.
    pub fn reorder_children(&mut self, parent: NodeId, order: &[NodeId]) -> Result<(), TreeError> {
        let links = self.links.get_mut(parent).ok_or(TreeError::MissingNode)?;
        let children = &mut links.children;
        if children.as_slice() == order {
            return Ok(());
        }
        let mut ids: FxHashSet<_> = children.iter().copied().collect();
        if children.len() != order.len() || !order.iter().all(|id| ids.remove(id)) {
            return Err(TreeError::InvalidChildOrder);
        }
        children.copy_from_slice(order);
        self.layout.reorder_children(
            parent,
            order
                .iter()
                .copied()
                .filter(|&id| self.layers.placement(id).is_none()),
        );
        self.children_changed([parent]);
        Ok(())
    }
    pub fn set_kind(&mut self, id: NodeId, kind: NodeKind) -> Result<(), TreeError> {
        if self.text_edit(id).is_some_and(TextEditState::composing) {
            return Err(TreeError::TextComposing);
        }
        self.edit_kind(id, |current| Some(update(current, kind)))
            .map(|_| ())
    }
    fn edit_kind(
        &mut self,
        id: NodeId,
        edit: impl FnOnce(&mut NodeKind) -> Option<bool>,
    ) -> Result<Option<bool>, TreeError> {
        let kind = self.kinds.get_mut(id).ok_or(TreeError::MissingNode)?;
        let was_text = kind.text_content().is_some();
        let changed = edit(kind);
        if changed == Some(true) {
            let is_text = kind.text_content().is_some();
            if let Some(state) = self.text_edits.get_mut(id) {
                match kind {
                    NodeKind::Text(text) => state.sync(text.clone()),
                    NodeKind::RichText(rich) if state.selectable() => state.sync(rich.text.clone()),
                    _ => {
                        self.text_edits.remove(id);
                        self.finished_editing.insert(id);
                        self.refresh_text_pseudo(id);
                    }
                }
            }
            let mut flags = PAINT_A11Y;
            flags.set(Dirty::LAYOUT, was_text || is_text);
            self.mark_dirty(id, flags);
        }
        Ok(changed)
    }
    pub fn set_root_language(&mut self, direction: Direction, locale: Option<SmolStr>) {
        let mut dirty = SmallVec::<[_; 4]>::new();
        if update(&mut self.root_direction, direction) {
            dirty.extend(self.layout.root_ids().filter_map(|id| {
                (self.styles[id].direction == LayoutDirection::Inherit)
                    .then_some((id, TEXT_LAYOUT | Dirty::HIT))
            }));
        }
        if update(&mut self.root_locale, locale) {
            dirty.extend(self.kinds.iter().filter_map(|(id, kind)| {
                let inherits = self
                    .text_style(id)
                    .is_none_or(|style| style.locale.is_none());
                (kind.text_content().is_some() && inherits).then_some((id, TEXT_LAYOUT))
            }));
        }
        for (id, flags) in dirty {
            self.mark_dirty(id, flags);
        }
    }

    /// Compares the retained style to determine which subsystems need an update.
    pub fn set_style(&mut self, id: NodeId, mut style: NodeStyle) -> Result<(), TreeError> {
        let old = self.styles.get_mut(id).ok_or(TreeError::MissingNode)?;
        self.motion.retarget_style(id, old, &mut style);
        let flags = old.changed_flags(&style);
        if !flags.is_empty() {
            let order_changed = old.paint_order_key() != style.paint_order_key();
            let hit_shape_changed = old.hit_shape_key() != style.hit_shape_key();
            *old = style;
            self.style_changed(id, flags, order_changed, hit_shape_changed);
        }
        Ok(())
    }

    /// Applies a declarative property with exact invalidation and respects active text edits.
    #[must_use]
    pub fn apply_property(&mut self, id: NodeId, prop: &str, value: &UiValue) -> bool {
        if prop == "value" && self.is_text_editing(id)
            || prop == "material" && self.text_edit(id).is_some_and(TextEditState::composing)
        {
            return false;
        }
        match self.edit_kind(id, |kind| kind.update_property(prop, value)) {
            Ok(Some(changed)) => return changed,
            Ok(None) => {}
            Err(_) => return false,
        }
        if prop == "disabled" {
            return self.set_local_pseudo(id, PseudoState::DISABLED, *value == UiValue::Bool(true));
        }
        if let Some(property) = MotionProperty::from_name(prop) {
            let changed = self.animate_property(id, property, value);
            if property.spatial() || changed {
                return changed;
            }
        }
        let style = &mut self.styles[id];
        let order = style.paint_order_key();
        let hit_shape = style.hit_shape_key();
        if let Some(flags) = style.update_property(prop, value) {
            let order_changed = order != style.paint_order_key();
            let hit_shape_changed = hit_shape != style.hit_shape_key();
            return self.style_changed(id, flags, order_changed, hit_shape_changed);
        }
        if self.kinds[id].text_content().is_none() {
            return false;
        }
        let mut default = None;
        let stored = self.text_styles.get_mut(id);
        let style = stored.unwrap_or_else(|| default.insert(TextStyle::default()));
        if style.update_property(prop, value) != Some(true) {
            return false;
        }
        if let Some(style) = default {
            self.text_styles.insert(id, style);
        }
        self.mark_dirty(id, TEXT_LAYOUT);
        true
    }
    fn style_changed(
        &mut self,
        id: NodeId,
        flags: DirtyFlags,
        order_changed: bool,
        hit_shape_changed: bool,
    ) -> bool {
        if order_changed {
            self.invalidate_paint_order();
        }
        if flags.contains(DirtyFlags::A11Y) {
            self.update_focus_candidate(id);
            if self.styles[id].display == Display::None {
                self.suspend_input(id);
            }
        }
        self.invalidate(id, flags, InvalidationCause::Property);
        if (order_changed || hit_shape_changed) && !self.layers.is_closed(id) {
            self.reconcile_active_pointer_hover();
        }
        !flags.is_empty()
    }
    pub(crate) fn invalidate(&mut self, id: NodeId, flags: DirtyFlags, cause: InvalidationCause) {
        if let Some((entry, index)) = self.dirty.get_mut(id).filter(|_| !flags.is_empty()) {
            if entry.is_empty() {
                *index = self.dirty_queue.len();
                self.dirty_queue.push(id);
            }
            entry.insert(flags);
            self.dirty_visuals |= flags.intersects(TEXT_LAYOUT);
            if flags.contains(DirtyFlags::A11Y)
                || flags.contains(TEXT_LAYOUT) && self.kinds[id].text_content().is_some()
            {
                self.mark_semantics(id);
            }
            self.layout.invalidate(id, flags);
            if flags.contains(DirtyFlags::HIT) {
                self.invalidate_pointer_geometry();
            }
            self.observe_invalidation(id, flags, cause);
        }
    }
}

fields_with_defaults! {
    /// A paint-only transform around a normalized origin within the node's layout rectangle.
    #[derive(Debug, Clone, Copy, PartialEq)]
    Transform2d {
        translate: [f32; 2] = [0.0; 2],
        scale: [f32; 2] = [1.0; 2],
        /// Clockwise radians in the logical Y-down plane.
        rotation: f32 = 0.0,
        origin: [f32; 2] = [0.5; 2],
    }
}

impl Transform2d {
    pub(crate) fn affine(self, bounds: Rect) -> Affine2d {
        let (s, c) = self.rotation.sin_cos();
        let [sx, sy] = self.scale;
        let [tx, ty] = self.translate;
        let [ox, oy] = self.origin;
        let pivot = [bounds.x + bounds.width * ox, bounds.y + bounds.height * oy];
        let x_axis = [c * sx, s * sx];
        let y_axis = [-s * sy, c * sy];
        let linear = Affine2d::from_cols(x_axis, y_axis, [0.0; 2]);
        let [x, y] = linear.point(pivot);
        Affine2d::from_cols(x_axis, y_axis, [pivot[0] - x + tx, pivot[1] - y + ty])
    }
}

impl UiTree {
    accessors! {
        pub(crate) fn write_transform(&mut self, id: NodeId, transform: Transform2d) -> bool = {
            let axes = [transform.translate, transform.scale, transform.origin];
            if !transform.rotation.is_finite() || !axes.into_iter().flatten().all(f32::is_finite) { return false; }
            let changed = if transform == Transform2d::default() {
                self.world_inv_affine.remove(id);
                self.transforms.remove(id).is_some()
            } else { self.transforms.insert(id, transform) != Some(transform) };
            self.spatial_changed(id, changed)
        };
        pub(crate) fn refresh_affines(&mut self) -> () = {
            if !self.affines_dirty { return; }
            for id in self.transforms.keys() { self.world_inv_affine.insert(id, self.node_inverse(id)); }
            self.affines_dirty = false;
            self.track_observation(|stats| stats.affine_refreshes += 1);
        };
        /// Maps the node's layout coordinates into its parent's unscrolled layout coordinates.
        pub fn local_affine(&self, id: NodeId) -> Option<Affine2d> = {
            let placement = self.placement_affine(id);
            let local = self.transform(id).map(|transform| transform.affine(self.bounds[id]));
            match (placement, local) {
                (Some(placement), Some(local)) => Some(placement.compose(local)),
                (placement, local) => placement.or(local),
            }
        };
        pub(crate) fn set_layer_offset(&mut self, id: NodeId, offset: [f32; 2]) -> () = {
            let changed = set_sparse(&mut self.layer_offsets, id, (offset != [0.0; 2]).then_some(offset));
            self.spatial_changed(id, changed);
        };
        pub fn set_transform(&mut self, id: NodeId, mut transform: Transform2d) -> Result<bool, TreeError> = {
            self.kind(id).ok_or(TreeError::MissingNode)?;
            let old = self.transform(id).unwrap_or_default();
            self.motion.retarget_transform(id, old, &mut transform);
            let changed = self.write_transform(id, transform);
            self.reconcile_active_pointer_hover();
            Ok(changed)
        };
        fn local_inverse(&self, id: NodeId) -> Option<Affine2d> = self.local_affine(id)
            .map_or(Some(Affine2d::IDENTITY), |affine| affine.inverse(1e-6));
        fn cached_inverse(&self, id: NodeId) -> Option<Option<Affine2d>> =
            (!self.affines_dirty).then(|| self.world_inv_affine.get(id).copied()).flatten();
        pub(crate) fn world_inverse(&self, id: NodeId, parent: Affine2d) -> Option<Affine2d> =
            self.cached_inverse(id).unwrap_or_else(|| Some(self.local_inverse(id)?.compose(parent)));
        pub(crate) fn node_to_surface(&self, id: NodeId) -> Option<Affine2d> = self.node_inverse(id)?.inverse(0.0);
        /// Converts a surface point to the coordinate space returned by [`Self::bounds`].
        pub fn layout_point(&self, id: NodeId, point: [f32; 2]) -> Option<[f32; 2]> = Some(self.node_inverse(id)?.point(point));
        pub fn visual_bounds(&self, id: NodeId) -> Option<Rect> =
            Some(self.node_to_surface(id)?.bounds(self.bounds(id)?));
        pub(crate) fn center(&self, id: NodeId) -> [f32; 2] = {
            let r = self.visual_bounds(id).unwrap_or_default();
            [r.x + r.width * 0.5, r.y + r.height * 0.5]
        };
        pub fn viewport_content_rect(&self, id: NodeId) -> Option<Rect> = {
            let bounds = self.bounds(id)?;
            if !matches!(self.kind(id)?, NodeKind::Viewport { .. }) { return None; }
            let Some(&[w, h]) = self.viewport_contents.get(id) else { return Some(bounds); };
            let scale = (bounds.width / w).min(bounds.height / h);
            let [width, height] = [w * scale, h * scale];
            let x = bounds.x + (bounds.width - width) * 0.5;
            let y = bounds.y + (bounds.height - height) * 0.5;
            Some(Rect::new(x, y, width, height))
        };
        /// Uses this aspect ratio to fit both the viewport image and its interactive region.
        pub fn set_viewport_content_size(&mut self, id: NodeId, size: Option<[f32; 2]>) -> () = {
            if !matches!(self.kind(id), Some(NodeKind::Viewport { .. })) { return; }
            let size = size.filter(|v| v.iter().all(|v| v.is_finite() && *v > 0.0));
            if set_sparse(&mut self.viewport_contents, id, size) { self.mark_dirty(id, PAINT_HIT); }
        };
    }
    pub(crate) fn node_inverse(&self, id: NodeId) -> Option<Affine2d> {
        let mut inverse = Affine2d::IDENTITY;
        for node in self.ancestors(id) {
            if node != id {
                let scroll = self.visual_scroll_offset(node);
                if scroll != [0.0; 2] {
                    inverse = inverse.compose(Affine2d::translation(scroll));
                }
            }
            if let Some(world) = self.cached_inverse(node) {
                return Some(inverse.compose(world?));
            }
            inverse = inverse.compose(self.local_inverse(node)?);
        }
        Some(inverse)
    }

    pub(crate) fn spatial_changed(&mut self, id: NodeId, changed: bool) -> bool {
        if changed {
            self.invalidate_affines();
            self.a11y_dirty
                .entry(id)
                .expect("live node")
                .or_insert(A11yChange::Transform);
            self.invalidate(id, PAINT_HIT, InvalidationCause::Transform);
        }
        changed
    }
}
