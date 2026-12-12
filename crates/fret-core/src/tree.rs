//! Structure-of-Arrays retained [`UiTree`] with `O(dirty)` invalidation tracking.

use std::{
    iter::successors,
    ops::{Index, IndexMut},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use bitflags::bitflags;
use fret_render::{
    Affine2d, Color, ColorMatrix, Corners, Icon, MaterialId, NineSliceInsets, NineSliceStyle, Rect,
    SpriteRadialFill, StrokeLineCap, StrokeLineJoin, TextureFit, TextureId, TexturePaint, UvRect,
    map_sprite_local_to_uv,
};
use rustc_hash::FxHashSet;
use slotmap::{Key, SecondaryMap, SlotMap, SparseSecondaryMap, new_key_type};
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};
use thiserror::Error;

use crate::behaviors::{FocusState, LayerStack, MotionProperty, MotionState, ScopeTree};
use crate::input::{CursorIcon, InputState};
use crate::layout::{Direction, Display, LayoutDirection, LayoutState};
use crate::lifecycle::Transition;
use crate::observe::{InvalidationCause, Observation};
use crate::removals::Removals;
use crate::semantics::{A11yChange, A11yChanges, SemanticsNode};
use crate::state::{DiagnosticBuffer, OccupantTable};
pub use crate::state::{PseudoChange, PseudoState};
use crate::{
    spatial::{SpatialCache, multiply_matrices},
    text::{
        RichText, TextContent, TextEditState, TextPresentation, TextStyle, TextVerticalAlign,
        VisibleCharsMode,
    },
    value::{UiValue, update, update_str},
};

new_key_type! {
    /// Stable generational identifier for a retained UI node.
    pub struct NodeId;
}

/// Process-unique identity for the tree that owns a set of node IDs.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct TreeId(u64);

static NEXT_IDENTITY: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_identity() -> u64 {
    let mut id = NEXT_IDENTITY.load(Ordering::Relaxed);
    loop {
        assert!(id < u64::MAX, "identity space exhausted");
        let next = id + 1;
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
        /// Authored or derived style needs recomputing.
        const STYLE  = 1 << 0;
        /// Geometry may have changed and requires layout.
        const LAYOUT = 1 << 1;
        /// Paint extraction must refresh the node's draw output.
        const PAINT  = 1 << 2;
        /// Hit testing must refresh its geometry or routing state.
        const HIT    = 1 << 3;
        /// Semantic consumers need to refresh the node's projection.
        const A11Y   = 1 << 4;
        /// All currently defined invalidations.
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
    #[repr(u8)]
    /// Governs the routes that may move focus to a node.
    pub enum FocusMode {
        /// Excludes the node from focus.
        #[default]
        None,
        /// Admits pointer focus outside sequential navigation.
        Click,
        /// Admits pointer, keyboard, gamepad, and accessibility focus.
        All,
        /// Reserves focus for accessibility and explicit focus requests.
        Accessibility,
    }
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    /// Picking and propagation policy for pointer routes through a node.
    pub enum PointerFilter {
        /// Allows normal picking and propagation.
        #[default] Pass,
        /// Omits the node from picking while allowing its descendants to be picked.
        IgnoreSelf,
        /// Omits the node and its descendants from picking.
        IgnoreTree,
        /// Stops non-scroll pointer input from bubbling to outer nodes.
        Stop,
        /// Stops wheel and trackpad input from bubbling to outer nodes.
        StopScroll,
    }
    #[derive(Clone, PartialEq)]
    /// Compact node kind distinguishing rendering and interaction semantics.
    pub enum NodeKind {
        /// Layout and decoration primitive without an intrinsic payload.
        Box,
        /// Plain UTF-8 text.
        Text(SmolStr),
        /// Text with styling spans and optional in-flow inline boxes.
        RichText(Arc<RichText>),
        /// A monochrome vector icon fitted to the content box and painted with `color`.
        Icon(Icon),
        /// Texture image with optional nine-slice scaling.
        Sprite {
            /// Host-resolved texture handle.
            texture: TextureId,
            /// Subrectangle sampled from the texture.
            uv: UvRect,
            /// Slice boundaries used to preserve edges when the image is resized.
            nine_slice: Option<NineSliceInsets>,
        },
        /// Region for externally produced imagery and optional content-local input.
        Viewport {
            /// Current content texture, if one has been supplied.
            texture: Option<TextureId>,
            /// Subrectangle sampled from the assigned texture.
            uv: UvRect,
            /// Enables viewport hit reports for admitted pointer input.
            interactive: bool,
            /// Mapping of content into the viewport's box.
            fit: TextureFit,
        },
        /// An insertion point for caller-owned draws in the active render pass.
        RenderSlot {
            /// Numeric slot token interpreted by the presenter.
            id: u32,
        },
        /// Draw using a host-registered material.
        Custom {
            /// Material requested by this node.
            material: MaterialId,
            /// Number of vertices to draw. Zero skips extraction.
            vertex_count: u32,
        },
    }
}

impl From<bool> for FocusMode {
    fn from(focusable: bool) -> Self {
        if focusable { Self::All } else { Self::None }
    }
}

const _: () = assert!(std::mem::size_of::<NodeKind>() <= 48);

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

    /// Creates a viewport with aspect-preserving contain fit.
    pub const fn viewport(texture: Option<TextureId>, uv: UvRect, interactive: bool) -> Self {
        Self::Viewport {
            texture,
            uv,
            interactive,
            fit: TextureFit::Contain,
        }
    }

    accessors! {
        /// Applies a property to a compatible primitive.
        #[must_use]
        pub fn apply_property(&mut self, name: &str, value: &UiValue) -> bool = self.update_property(name, value).is_some();
        /// Borrows the payload of a plain or rich text primitive.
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
                V::U64(value) => update(text, format_smolstr!("{value}")),
                V::F64(value) => update(text, format_smolstr!("{value}")),
                V::Bool(value) => update(text, format_smolstr!("{value}")),
                _ => update(text, SmolStr::default()),
            },
            ("texture", Self::Sprite { texture, .. }) => update(
                texture,
                if *value == V::Null {
                    TextureId(0)
                } else {
                    typed_value!(value, Texture)?
                },
            ),
            ("texture", Self::Viewport { texture, .. }) => update(
                texture,
                if *value == V::Null {
                    None
                } else {
                    Some(typed_value!(value, Texture)?).filter(|id| id.0 != 0)
                },
            ),
            ("uv", Self::Sprite { uv, .. } | Self::Viewport { uv, .. }) => {
                if *value == V::Null {
                    return Some(update(uv, UvRect::FULL));
                }
                let [u0, v0, u1, v1] = typed_value!(value, Vec4)?;
                update(uv, UvRect { u0, v0, u1, v1 })
            }
            ("nine-slice", Self::Sprite { nine_slice, .. }) => {
                let widths = if *value == V::Null {
                    [0.0; 4]
                } else {
                    value.as_vec4()?
                };
                let mut insets = NineSliceInsets::from_array(widths);
                insets.inset_scale = nine_slice.unwrap_or_default().inset_scale;
                update(
                    nine_slice,
                    (insets != NineSliceInsets::default()).then_some(insets),
                )
            }
            ("inset-scale", Self::Sprite { nine_slice, .. }) => {
                let mut insets = nine_slice.unwrap_or_default();
                insets.inset_scale = if *value == V::Null {
                    NineSliceInsets::default().inset_scale
                } else {
                    let scale = value.pixel_scalar()?;
                    if scale <= 0.0 {
                        return None;
                    }
                    scale
                };
                update(
                    nine_slice,
                    (insets != NineSliceInsets::default()).then_some(insets),
                )
            }
            ("interactive", Self::Viewport { interactive, .. }) => update(
                interactive,
                if *value == V::Null {
                    false
                } else {
                    typed_value!(value, Bool)?
                },
            ),
            ("fit", Self::Viewport { fit, .. }) => {
                update(fit, texture_fit(value, TextureFit::Contain)?)
            }
            ("id", Self::RenderSlot { id }) => update(
                id,
                if *value == V::Null {
                    0
                } else {
                    u32::try_from(typed_value!(value, I64)?).ok()?
                },
            ),
            ("icon-path", Self::Icon(icon)) => match value {
                V::Null => icon.set_path_data(std::iter::empty()),
                V::Str(path) => icon.set_path_data(std::iter::once(path.as_ref())),
                V::List(paths) if paths.iter().all(|path| matches!(path, V::Str(_))) => {
                    icon.set_path_data(paths.iter().filter_map(V::as_str))
                }
                _ => return None,
            },
            ("view-box", Self::Icon(icon)) => icon.set_view_box(icon_view_box(value)?),
            ("stroke-width", Self::Icon(icon)) => {
                let width = if *value == V::Null {
                    0.0
                } else {
                    value.pixel_scalar()?
                };
                icon.set_stroke_width(width)
            }
            ("stroke-linecap", Self::Icon(icon)) => {
                let cap = match (value, value.as_str()) {
                    (V::Null, _) | (_, Some("round")) => StrokeLineCap::Round,
                    (_, Some("butt")) => StrokeLineCap::Butt,
                    (_, Some("square")) => StrokeLineCap::Square,
                    _ => return None,
                };
                icon.set_stroke_line_cap(cap)
            }
            ("stroke-linejoin", Self::Icon(icon)) => {
                let join = match (value, value.as_str()) {
                    (V::Null, _) | (_, Some("round")) => StrokeLineJoin::Round,
                    (_, Some("bevel")) => StrokeLineJoin::Bevel,
                    (_, Some("miter")) => StrokeLineJoin::Miter,
                    _ => return None,
                };
                icon.set_stroke_line_join(join)
            }
            ("fill-rule", Self::Icon(icon)) => {
                let even_odd = match (value, value.as_str()) {
                    (V::Null, _) | (_, Some("nonzero")) => false,
                    (_, Some("evenodd")) => true,
                    _ => return None,
                };
                icon.set_even_odd_fill(even_odd)
            }
            ("material", kind) => {
                let material = MaterialId(if *value == V::Null {
                    if !matches!(kind, Self::Custom { .. }) {
                        return Some(false);
                    }
                    0
                } else {
                    typed_value!(value, I64)?.try_into().ok()?
                });
                match kind {
                    Self::Custom {
                        material: current, ..
                    } => update(current, material),
                    _ => update(kind, Self::custom(material)),
                }
            }
            ("vertex-count", Self::Custom { vertex_count, .. }) => update(
                vertex_count,
                if *value == V::Null {
                    4
                } else {
                    typed_value!(value, I64)?.try_into().ok()?
                },
            ),
            _ => return None,
        })
    }
}

fn icon_view_box(value: &UiValue) -> Option<Rect> {
    let [x, y, width, height] = match value {
        UiValue::Null => return Some(Icon::DEFAULT_VIEW_BOX),
        UiValue::Vec4(coords) => *coords,
        UiValue::Str(text) => {
            let mut coords = text
                .split(|c: char| c.is_ascii_whitespace() || c == ',')
                .filter(|c| !c.is_empty());
            let mut view_box = [0.0; 4];
            for component in &mut view_box {
                *component = coords.next()?.parse().ok()?;
            }
            if coords.next().is_some() {
                return None;
            }
            view_box
        }
        _ => return None,
    };
    (width > 0.0
        && height > 0.0
        && [x, y, x + width, y + height]
            .into_iter()
            .all(f32::is_finite))
    .then_some(Rect::new(x, y, width, height))
}

macro_rules! fields_with_defaults {
    ($(#[$meta:meta])* $name:ident { $($(#[$doc:meta])* $field:ident: $ty:ty = $default:expr,)+ }) => {
        $(#[$meta])* pub struct $name { $($(#[$doc])* pub $field: $ty,)+ }
        impl Default for $name {
            fn default() -> Self { Self { $($field: $default,)+ } }
        }
    };
}

macro_rules! parse_enum {
    ($value:ident, $ty:ident, $($name:pat => $variant:ident),+ $(,)?) => {
        match $value.as_str()? { $($name => $ty::$variant,)+ _ => return None }
    };
}

pub(crate) use parse_enum;

mod exit;
pub use exit::{PanelExit, PanelPresence};
mod mod_runtime;
mod node;
mod paint_slots;
mod text_scratch;
pub(crate) mod theme_scope;
pub use mod_runtime::{ModFrameDiagnostic, ModFrameUsage, ModRuntimeId};
pub use paint_slots::ThemedBackground;
pub use theme_scope::{ThemeLayoutProperty, ThemeMetricValue, ThemeScopeDiff};
pub(crate) mod style;
pub use node::NodeMut;
use style::StyleColumns;
pub use style::{ClipPath, NodeStyle};

records! {
    #[derive(Clone, Default)]
    pub(crate) struct NodeLinks { pub(crate) parent: Option<NodeId> }
    #[derive(Clone, Copy)]
    #[derive(PartialEq)]
    pub(crate) struct MaterialParameters { pub bytes: [u8; 64], pub len: u8 }
    #[derive(Error, PartialEq, Eq)]
    #[non_exhaustive]
    /// Errors produced by tree mutations.
    pub enum TreeError {
        /// A layer could not resolve its anchor, parent, or presenting surface.
        #[error("invalid layer anchor, parent, or surface")] InvalidLayer,
        /// A container query registration violates its bounds or layout scope.
        #[error("invalid container query registration")] InvalidContainerQuery,
        /// The mount reached the supplied maximum number of overlays.
        #[error("mount overlay limit of {0} exceeded")] MountOverlayLimit(usize),
        /// The mount reached the supplied maximum number of timers.
        #[error("mount timer limit of {0} exceeded")] MountTimerLimit(usize),
        /// The mount's interaction scope no longer admits new work.
        #[error("mount interaction scope has retired")] MountRetired,
        /// An operation received a registry associated with another tree.
        #[error("widget registry belongs to a different tree")] ForeignTree,
        /// A supplied node ID does not identify a live retained node.
        #[error("node does not exist")] MissingNode,
        /// Reparenting would create a cycle.
        #[error("cannot reparent a node beneath itself or its descendant")] CycleDetected,
        /// Reparenting would combine subtrees owned by different Mod mounts.
        #[error("cannot reparent across Mod ownership")] ModOwnershipConflict,
        /// The proposed ordering does not contain exactly the current children.
        #[error("children must be a permutation of the existing child list")] InvalidChildOrder,
        /// A material parameter block exceeds the inline payload capacity.
        #[error("material parameters exceed 64 bytes")] MaterialParametersTooLarge,
        /// The requested operation requires a custom material primitive.
        #[error("node does not use a custom material")] NotCustomMaterial,
        /// The requested operation requires a sprite primitive.
        #[error("node is not a sprite")] NotSprite,
        /// A packed atlas region failed validation.
        #[error("invalid packed atlas region")] InvalidAtlasRegion,
        /// The requested operation requires a viewport primitive.
        #[error("node is not a viewport")] NotViewport,
        /// The supplied color matrix contains a non-finite coefficient.
        #[error("color matrix coefficients must be finite")] InvalidColorMatrix,
        /// Coordinates were non-finite or the viewport's content extent was non-positive.
        #[error("node geometry must be finite and viewport extents must be positive")] InvalidGeometry,
        /// The operation requires the editor to settle or cancel its IME composition first.
        #[error("text is composing")] TextComposing,
    }
}

type NodeMap<T> = SecondaryMap<NodeId, T>;

/// A dense column written on each insertion into `links`. Callers validate generations
/// against the owning slot map before looking up an ID received from outside the tree.
#[derive(Debug)]
pub(crate) struct DenseColumn<T>(Vec<T>);

impl<T> Default for DenseColumn<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> DenseColumn<T> {
    pub(crate) fn get(&self, id: NodeId) -> Option<&T> {
        self.0.get(slot_index(id))
    }

    pub(crate) fn get_mut(&mut self, id: NodeId) -> Option<&mut T> {
        self.0.get_mut(slot_index(id))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        self.0.iter()
    }

    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.0.iter_mut()
    }
}

impl<T: Copy> DenseColumn<T> {
    pub(crate) fn insert(&mut self, id: NodeId, value: T) {
        self.insert_with_fill(id, value, value);
    }

    pub(crate) fn insert_with_fill(&mut self, id: NodeId, value: T, fill: T) {
        let index = slot_index(id);
        if index >= self.0.len() {
            let capacity = self.0.capacity();
            if index >= capacity {
                let next = (capacity + (capacity / 4).max(8)).max(index + 1);
                self.0.reserve_exact(next - self.0.len());
            }
            self.0.resize(index + 1, fill);
        }
        self.0[index] = value;
    }
}

impl<T> Index<NodeId> for DenseColumn<T> {
    type Output = T;

    fn index(&self, id: NodeId) -> &T {
        &self.0[slot_index(id)]
    }
}

impl<T> IndexMut<NodeId> for DenseColumn<T> {
    fn index_mut(&mut self, id: NodeId) -> &mut T {
        &mut self.0[slot_index(id)]
    }
}

fn slot_index(id: NodeId) -> usize {
    id.data().as_ffi() as u32 as usize
}

/// Boxes have no payload. Other kinds are packed by row, with a slot-indexed
/// lookup that is allocated only when the tree first stores a payload.
#[derive(Debug, Default)]
pub(crate) struct KindColumn {
    indices: DenseColumn<u32>,
    payloads: Vec<(NodeId, NodeKind)>,
    text_leaves: SparseSecondaryMap<NodeId, text_scratch::TextLeaf>,
}

impl KindColumn {
    fn row(&self, id: NodeId) -> Option<usize> {
        let row = *self.indices.get(id)? as usize;
        let (owner, _) = self.payloads.get(row)?;
        (*owner == id).then_some(row)
    }

    pub(crate) fn get(&self, id: NodeId) -> Option<&NodeKind> {
        Some(&self.payloads[self.row(id)?].1)
    }

    pub(crate) fn get_mut(&mut self, id: NodeId) -> Option<&mut NodeKind> {
        let row = self.row(id)?;
        Some(&mut self.payloads[row].1)
    }

    fn insert_payload(&mut self, id: NodeId, kind: NodeKind) {
        debug_assert!(!matches!(kind, NodeKind::Box));
        assert!(
            self.payloads.len() < u32::MAX as usize,
            "node kind column exhausted"
        );
        let row = self.payloads.len() as u32;
        self.indices.insert_with_fill(id, row, u32::MAX);
        self.payloads.push((id, kind));
    }

    fn remove(&mut self, id: NodeId) {
        self.text_leaves.remove(id);
        if let Some(row) = self.row(id) {
            self.indices[id] = u32::MAX;
            self.payloads.swap_remove(row);
            if let Some((moved, _)) = self.payloads.get(row) {
                self.indices[*moved] = row as u32;
            }
        }
    }

    fn edit<R>(&mut self, id: NodeId, edit: impl FnOnce(&mut NodeKind) -> R) -> R {
        if let Some(kind) = self.get_mut(id) {
            let result = edit(kind);
            if matches!(kind, NodeKind::Box) {
                self.remove(id);
            }
            return result;
        }
        let mut kind = NodeKind::Box;
        let result = edit(&mut kind);
        if !matches!(kind, NodeKind::Box) {
            self.insert_payload(id, kind);
        }
        result
    }

    fn iter(&self) -> impl Iterator<Item = (NodeId, &NodeKind)> {
        self.payloads.iter().map(|(id, kind)| (*id, kind))
    }
}

impl Index<NodeId> for KindColumn {
    type Output = NodeKind;

    fn index(&self, id: NodeId) -> &NodeKind {
        self.get(id).unwrap_or(&NodeKind::Box)
    }
}

pub(crate) fn release_column<T>(
    record: &mut dyn FnMut(&'static str, &mut dyn FnMut()),
    name: &'static str,
    column: T,
) {
    let mut column = Some(column);
    record(name, &mut || drop(column.take()));
}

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
            $(=> $doc:literal $get:ident -> $out:ty $([$($method:ident),+])?)?,)* }
        sets { $($set_vis:vis $set:ident,)* }
        fields { $($field_vis:vis $field:ident: $ty:ty,)* }
        groups { $($group_vis:vis $group:ident: $group_ty:ty,)* }
    ) => {
        /// Retained nodes and interaction state for one hostless UI tree.
        ///
        /// Use [`NodeMut`] to edit live nodes and [`UiTree::dispatch`] to route input on
        /// a presenting root. The caller supplies layout constraints, assets, and time.
        #[derive(Debug)]
        pub struct UiTree {
            id: TreeId,
            $($map_vis $map: $value,)*
            $($set_vis $set: FxHashSet<NodeId>,)*
            $($field_vis $field: $ty,)*
            $($group_vis $group: $group_ty,)*
        }
        impl Default for UiTree {
            fn default() -> Self {
                Self {
                    id: TreeId(next_identity()),
                    $($map: Default::default(),)*
                    $($set: Default::default(),)*
                    $($field: Default::default(),)*
                    $($group: Default::default(),)*
                }
            }
        }
        impl UiTree {
            $($(#[doc = $doc] pub fn $get(&self, id: NodeId) -> $out { self.$map.get(id)$($(.$method())+)? })?)*
            fn clear_columns(&mut self, id: NodeId) {
                self.styles.remove(id);
                $(self.$map.remove(id);)*
                $(self.$set.remove(&id);)*
            }

            /// Drains an owned tree one column at a time for allocator diagnostics. Call `release`
            /// inside the allocation sample for each column. Shared allocations are charged when
            /// the final retained owner is released.
            #[doc(hidden)]
            pub fn release_heap_columns(self, mut record: impl FnMut(&'static str, &mut dyn FnMut())) {
                $(release_column(&mut record, stringify!($map), self.$map);)*
                $(release_column(&mut record, stringify!($set), self.$set);)*
                $(release_column(&mut record, stringify!($field), self.$field);)*
                $(self.$group.release_heap_columns(&mut record);)*
            }
        }
    };
}

tree_columns! {
    maps {
        pub(crate) kinds: KindColumn,
        keys: SparseSecondaryMap<NodeId, SmolStr>,
        pub(crate) child_lists: SparseSecondaryMap<NodeId, SmallVec<[NodeId; 4]>>,
        pub(crate) text_styles: SparseSecondaryMap<NodeId, TextStyle>
            => "Borrows the node's explicit text style, when one is set." text_style -> Option<&TextStyle>,
        pub(crate) text_alignments: SparseSecondaryMap<NodeId, TextVerticalAlign>,
        pub(crate) material_parameters: SparseSecondaryMap<NodeId, MaterialParameters>,
        pub(crate) material_paint_leases: SparseSecondaryMap<NodeId, crate::MaterialPaintLease>,
        pub(crate) pseudo: NodeMap<PseudoState>
            => "Returns the node's effective pseudo state, including inherited state." pseudo_state -> PseudoState [copied, unwrap_or_default],
        pub(crate) local_pseudo: SparseSecondaryMap<NodeId, PseudoState>,
        pub(crate) pseudo_watches: SparseSecondaryMap<NodeId, crate::state::PseudoWatch>,
        pub(crate) state_attrs: SparseSecondaryMap<NodeId, crate::state::StateAttrs>,
        pub(crate) state_attr_watches: SparseSecondaryMap<NodeId, crate::state::StateAttrWatch>,
        pub(crate) focus_within: SparseSecondaryMap<NodeId, crate::state::FocusWithin>,
        pub(crate) transforms: SparseSecondaryMap<NodeId, Transform2d>
            => "Returns the current retained visual transform, when present." transform -> Option<Transform2d> [copied],
        transform_origin_sources: SparseSecondaryMap<NodeId, TransformOriginSources>,
        pub(crate) layer_projections: SparseSecondaryMap<NodeId, LayerProjection>,
        nonzero_z_children: SparseSecondaryMap<NodeId, usize>,
        pub(crate) scroll_offsets: SparseSecondaryMap<NodeId, [f64; 2]>
            => "Returns the horizontal and vertical logical scroll offsets at full precision." scroll_offset_f64 -> [f64; 2] [copied, unwrap_or_default],
        pub(crate) scroll_scene_origins: SparseSecondaryMap<NodeId, [f64; 2]>,
        pub(crate) scroll_content_extents: SparseSecondaryMap<NodeId, [f32; 2]>,
        viewport_contents: SparseSecondaryMap<NodeId, [f32; 2]>,
        viewport_shrink: SparseSecondaryMap<NodeId, f32>,
        sprite_fits: SparseSecondaryMap<NodeId, TextureFit>
            => "Returns the sprite fit, or the default fit when no override is stored." sprite_fit -> TextureFit [copied, unwrap_or_default],
        nine_slice_styles: SparseSecondaryMap<NodeId, NineSliceStyle>
            => "Returns the sprite's nine-slice painting policy or its default." nine_slice_style -> NineSliceStyle [copied, unwrap_or_default],
        sprite_radial_fills: SparseSecondaryMap<NodeId, SpriteRadialFill>
            => "Returns the optional radial mask used to paint the sprite." sprite_radial_fill -> Option<SpriteRadialFill> [copied],
        pub(crate) color_matrices: SparseSecondaryMap<NodeId, ColorMatrix>
            => "Borrows the node's explicit color filter, when one is installed." color_matrix -> Option<&ColorMatrix>,
        backdrop_saturations: SparseSecondaryMap<NodeId, f32>,
        pub(crate) texture_resources: SparseSecondaryMap<NodeId, crate::TextureResource>,
        pub(crate) atlas_regions: SparseSecondaryMap<NodeId, crate::resource::SpriteAtlasBinding>,
        pub(crate) semantics: SparseSecondaryMap<NodeId, SemanticsNode>,
        pub(crate) inline_text_alt: SparseSecondaryMap<NodeId, SmolStr>,
        pub(crate) control_semantics: SparseSecondaryMap<NodeId, crate::semantics::ControlSemantics>,
        pub(crate) control_semantic_feedback: SparseSecondaryMap<NodeId, crate::semantics::SemanticFeedback>,
        control_display: SparseSecondaryMap<NodeId, Display>,
        pub(crate) parked_panels: SparseSecondaryMap<NodeId, crate::OccupantEpoch>,
        pub(crate) text_edits: SparseSecondaryMap<NodeId, TextEditState>,
        themed_backgrounds: SparseSecondaryMap<NodeId, ThemedBackground>,
        frozen_backgrounds: SparseSecondaryMap<NodeId, paint_slots::FrozenBackground>,
    }
    sets { pub(crate) pseudo_dirty, pub(crate) state_attr_dirty, pub(crate) finished_editing, pub(crate) text_effect_nodes, anim_frame_requests, }
    fields {
        pub(crate) links: SlotMap<NodeId, NodeLinks>,
        frame_scratch: crate::runtime::FrameScratchBytes,
        pub(crate) theme_scopes: theme_scope::ThemeScopes,
        exit_snapshots: exit::ExitSnapshots,
        dirty: DenseColumn<(Dirty, u32)>,
        dirty_queue: Vec<NodeId>,
        subtree_paint_rev: DenseColumn<u64>,
        paint_mutation_rev: u64,
        paint_rev_observed: std::sync::atomic::AtomicBool,
        global_paint_rev: u64,
        pub(crate) state_attr_names: crate::state::StateAttrNames,
        pub(crate) visual_links: crate::state::VisualLinks,
        paint_order_revision: u64,
        pub(crate) root_direction: Direction,
        pub(crate) root_locale: Option<SmolStr>,
        pub(crate) focus: FocusState,
        pub(crate) scope_tree: ScopeTree,
        pub(crate) input: InputState,
        pub(crate) motion: MotionState,
        pub(crate) wake_registry: crate::WakeRegistry,
        pub(crate) frame_monotonic_ns: Option<u64>,
        pub(crate) scroll_motion: crate::layout::scroll::ScrollMotion,
        pub(crate) tooltips: crate::behaviors::tooltip::TooltipState,
        pub(crate) observation: Option<Observation>,
        pub(crate) observer_deferrals: usize,
        pub(crate) diagnostics: Option<DiagnosticBuffer>,
        pub(crate) removals: Removals,
        pub(crate) a11y_changes: A11yChanges,
        pub(crate) occupants: OccupantTable,
        pub(crate) dirty_visuals: bool,
        mod_runtime: mod_runtime::ModRuntime,
        paint_slots: paint_slots::PaintSlots,
    }
    groups {
        pub(crate) layers: LayerStack,
        pub(crate) styles: StyleColumns,
        pub(crate) layout: LayoutState,
        pub(crate) spatial: SpatialCache,
    }
}

pub(crate) fn update_sparse<T: PartialEq>(
    column: &mut SparseSecondaryMap<NodeId, T>,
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
    pub(crate) fn text_semantics_dirty(
        &self,
        id: NodeId,
        old: Option<&SemanticsNode>,
        new: Option<&SemanticsNode>,
    ) -> DirtyFlags {
        if self.text_content(id).is_none() {
            return DirtyFlags::empty();
        }
        let edit = self.text_edit(id);
        let align = |semantics| self.text_alignment(id, edit, semantics);
        let presentation = |own| {
            TextPresentation::resolve(id, &self.links, &self.semantics, own, edit, || {
                self.has_layout_children(id)
            })
        };
        let previous = presentation(old);
        let next = presentation(new);
        let changed = previous != next
            || align(old) != align(new)
            || previous.layout_placeholder(edit, old) != next.layout_placeholder(edit, new);
        if changed {
            TEXT_LAYOUT
        } else {
            DirtyFlags::empty()
        }
    }

    /// Schedules a paint-only redraw for a live node on the next frame.
    /// Requests coalesce across nodes and survive layout, motion ticks, and `clear_dirty`.
    /// This does not dirty the current frame; use `mark_dirty(id, DirtyFlags::PAINT)` for that.
    pub fn request_anim_frame(&mut self, id: NodeId) {
        if self.links.contains_key(id) {
            self.anim_frame_requests.insert(id);
        }
    }

    pub(crate) fn retire_anim_frame_request(&mut self, id: NodeId) {
        self.anim_frame_requests.remove(&id);
    }

    /// Reports pending external frame work separately from retained animations.
    pub fn has_anim_frame_request(&self) -> bool {
        !self.anim_frame_requests.is_empty()
    }

    pub(crate) fn anim_frame_requests_on(&self, root: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.anim_frame_requests
            .iter()
            .copied()
            .filter(move |&node| self.is_presented_on(root, node))
    }

    /// Consumes this surface's pending redraw requests at frame admission.
    /// Requests produced later in the frame remain queued for the next admission.
    pub fn admit_anim_frame_requests(&mut self, surface_root: NodeId) -> bool {
        self.consume_anim_frame_requests(|tree, node| tree.is_presented_on(surface_root, node))
    }

    /// Consumes pending requests and dirties their nodes for the next extraction.
    /// Call after presenting the current frame, and schedule one redraw if this returns `true`.
    /// Continuous external animation must request again each frame.
    #[must_use]
    pub fn take_anim_frame_request(&mut self) -> bool {
        self.consume_anim_frame_requests(|_, _| true)
    }

    fn consume_anim_frame_requests(&mut self, matches: impl Fn(&Self, NodeId) -> bool) -> bool {
        if !self.has_anim_frame_request() {
            return false;
        }
        let mut requests = std::mem::take(&mut self.anim_frame_requests);
        let old_len = requests.len();
        requests.retain(|&node| {
            if matches(self, node) {
                self.mark_dirty(node, DirtyFlags::PAINT);
                false
            } else {
                true
            }
        });
        let consumed = requests.len() != old_len;
        self.anim_frame_requests = requests;
        consumed
    }

    accessors! {
        /// Creates an empty retained tree with a fresh identity.
        pub fn new() -> Self = Self::default();
        /// Returns the identity used to qualify this tree's node IDs.
        pub fn id(&self) -> TreeId = self.id;
        /// Borrows the logical tree of input, focus, and overlay scopes.
        pub fn scope_tree(&self) -> &ScopeTree = &self.scope_tree;
        /// Counts all live nodes, including detached roots and parked rows.
        pub fn len(&self) -> usize = self.links.len();
        /// Reports whether the tree contains any live nodes.
        pub fn is_empty(&self) -> bool = self.links.is_empty();
        /// Enumerates retained nodes, including detached roots and parked rows.
        pub fn node_ids(&self) -> impl Iterator<Item = NodeId> + '_ = self.links.keys();
        /// Borrows the logical children in sibling order. A missing node yields an empty slice.
        pub fn children(&self, id: NodeId) -> &[NodeId] = self.child_lists.get(id).map_or(&[], SmallVec::as_slice);
        /// Returns a live node's logical parent, if any.
        pub fn parent(&self, id: NodeId) -> Option<NodeId> = self.links.get(id).and_then(|l| l.parent);
        /// Returns the node's parent for layout. Placed layers solve as independent roots.
        pub fn layout_parent(&self, id: NodeId) -> Option<NodeId> = self.layout.parent(id);
        /// Enumerates nodes solved independently of their logical parents.
        pub fn layout_roots(&self) -> impl Iterator<Item = NodeId> + '_ = self.layout.root_ids();
        /// Returns the authored layout direction before inheritance.
        pub fn authored_layout_direction(&self, id: NodeId) -> Option<LayoutDirection> =
            self.links.contains_key(id).then(|| self.styles.layout[id].direction);
        /// Returns the node's raw `display` field (excluding `set_control_hidden` masking)
        /// without cloning its full style snapshot.
        pub fn layout_display(&self, id: NodeId) -> Option<Display> =
            self.links.contains_key(id).then(|| {
                self.control_display
                    .get(id)
                    .copied()
                    .unwrap_or(self.styles.flags[id].display)
            });
        /// Borrows the key stored on this node, if a key was assigned.
        pub fn key(&self, id: NodeId) -> Option<&str> = self.keys.get(id).map(SmolStr::as_str);
        /// Copies an authored style value from the retained columns.
        pub fn style(&self, id: NodeId) -> Option<NodeStyle> = {
            let mut style = self.styles.snapshot(id)?;
            if let Some(&display) = self.control_display.get(id) { style.display = display; }
            Some(style)
        };
        /// Returns the default layout direction inherited by presenting roots.
        pub fn root_direction(&self) -> Direction = self.root_direction;
        /// Returns the default locale used to resolve inherited text language.
        pub fn root_locale(&self) -> Option<&str> = self.root_locale.as_deref();
        /// Borrows the nodes with pending invalidation since the last [`Self::clear_dirty`].
        pub fn dirty_nodes(&self) -> &[NodeId] = &self.dirty_queue;
        /// Returns pending invalidation bits. A missing node yields empty flags.
        pub fn dirty_flags(&self, id: NodeId) -> DirtyFlags =
            if self.links.contains_key(id) { self.dirty[id].0 } else { DirtyFlags::default() };
        /// Reports whether the draw list needs rebuilding since the last `clear_dirty`.
        pub fn has_dirty_visuals(&self) -> bool = self.dirty_visuals || !self.state_attr_dirty.is_empty();
        pub(crate) fn mark_semantics(&mut self, id: NodeId) -> () =
            self.a11y_changes.record(id, A11yChange::Full);
        pub(crate) fn mark_semantic_geometry(&mut self, id: NodeId) -> () =
            self.a11y_changes.record(id, A11yChange::Transform);
        /// Borrows the retained editor state associated with the node, when present.
        pub fn text_edit(&self, id: NodeId) -> Option<&TextEditState> = self.text_edits.get(id);
        /// Reports whether the current occupant has an active edit.
        pub fn is_text_editing(&self, id: NodeId) -> bool = self.current_text_edit(id).is_some_and(TextEditState::is_editing);
        /// Drains the matching nodes with pending pseudo-state changes.
        pub fn drain_pseudo_dirty(&mut self, matches: impl FnMut(&NodeId) -> bool) -> impl Iterator<Item = NodeId> =
            self.drain_pseudo_changes(matches).map(|(id, _)| id);
        /// Reports whether the supplied owner has pending pseudo or attribute matches.
        #[doc(hidden)]
        pub fn has_pending_selector_changes(&self, matches: impl FnMut(&NodeId) -> bool) -> bool =
            self.pseudo_dirty.iter().chain(self.state_attr_dirty.iter()).any(matches);
        /// Drains dirty nodes and their watched state changes in order within each node.
        pub fn drain_pseudo_changes(&mut self, matches: impl FnMut(&NodeId) -> bool) -> impl Iterator<Item = (NodeId, SmallVec<[PseudoChange; 2]>)> = {
            let watches = &mut self.pseudo_watches;
            self.pseudo_dirty.extract_if(matches).map(move |id| {
                let pending = watches.get_mut(id).map_or_else(SmallVec::new, |watch| std::mem::take(&mut watch.pending));
                (id, pending)
            })
        };
        /// Drains nodes whose value bindings may resume after an edit.
        pub fn drain_finished_text_edits(&mut self, matches: impl FnMut(&NodeId) -> bool) -> impl Iterator<Item = NodeId> =
            self.finished_editing.extract_if(matches);
        pub(crate) fn reset_scroll(&mut self, id: NodeId) -> () = {
            self.stop_scroll_motion(id);
            let scrolled = self.scroll_offsets.remove(id).is_some() | self.scroll_scene_origins.remove(id).is_some();
            self.scroll_geometry_changed(id, scrolled);
        };
        /// Invalidates text measurements when the caller changes the font database.
        pub fn invalidate_text_measurements(&mut self) -> () = {
            let nodes: SmallVec<[_; 16]> = self.kinds.iter()
                .filter_map(|(id, kind)| kind.text_content().is_some().then_some(id)).collect();
            for id in nodes {
                if let Some(edit) = self.text_edits.get_mut(id) { edit.invalidate_geometry(); }
                self.mark_dirty(id, TEXT_LAYOUT | Dirty::A11Y);
            }
        };
        pub(crate) fn invalidate_text_presentation(&mut self, root: NodeId) -> () = {
            let mut pending: SmallVec<[NodeId; 16]> = smallvec::smallvec![root];
            while let Some(id) = pending.pop() {
                if self.kinds[id].text_content().is_some() {
                    let secret = self.text_edits.contains_key(id) && self.text_presentation(id).is_masked();
                    if let Some(edit) = self.text_edits.get_mut(id) {
                        if secret { edit.protect_shared_text(); }
                        edit.invalidate_geometry();
                    }
                    self.mark_dirty(id, TEXT_LAYOUT);
                }
                pending.extend_from_slice(self.children(id));
            }
        };
        /// Adds invalidation for a live node and updates the affected retained caches.
        pub fn mark_dirty(&mut self, id: NodeId, flags: DirtyFlags) -> () = self.invalidate(id, flags, InvalidationCause::Mutation);
        pub(crate) fn set_text(&mut self, id: NodeId, text: impl Into<SmolStr>) -> Result<(), TreeError> = self.set_text_authoritative(id, text);
        /// Replaces a node's text and retires its current composition and undo branch,
        /// including when the draft already has the supplied bytes.
        pub fn set_text_authoritative(&mut self, id: NodeId, text: impl Into<SmolStr>) -> Result<(), TreeError> =
            self.set_kind(id, NodeKind::Text(text.into()));
        pub(crate) fn has_visual_transforms(&self) -> bool = !self.transforms.is_empty() || !self.scroll_offsets.is_empty() || !self.scroll_scene_origins.is_empty() || !self.layer_projections.is_empty() || self.has_sticky_nodes() || self.scroll_motion.has_overshoot() || self.motion.flips.running();
        pub(crate) fn paint_order_revision(&self) -> u64 = self.paint_order_revision;
        pub(crate) fn invalidate_paint_order(&mut self) -> () = {
            self.dirty_visuals = true;
            self.layout.dirty_all_surfaces();
            self.paint_order_revision = self.paint_order_revision.wrapping_add(1);
        };
        /// Overrides the default shaping properties for a text node.
        pub(crate) fn set_text_style(&mut self, id: NodeId, style: Option<TextStyle>) -> Result<(), TreeError> = {
            self.kind(id).ok_or(TreeError::MissingNode)?;
            let needs_layout = !TextStyle::defaulted(self.text_styles.get(id))
                .layout_equivalent(TextStyle::defaulted(style.as_ref()));
            let has_effect = style.as_ref().is_some_and(|style| style.text_effect.is_some());
            if update_sparse(&mut self.text_styles, id, style) {
                self.track_text_effect(id, has_effect);
                if needs_layout && let Some(edit) = self.text_edits.get_mut(id) { edit.invalidate_geometry(); }
                self.mark_dirty(id, if needs_layout { TEXT_LAYOUT | Dirty::A11Y } else { Dirty::PAINT });
            }
            Ok(())
        };
        /// Updates the inline payload used when extracting a custom material.
        pub(crate) fn set_material_parameters(&mut self, id: NodeId, payload: Option<&[u8]>) -> Result<(), TreeError> = {
            if !matches!(self.kind(id).ok_or(TreeError::MissingNode)?, NodeKind::Custom { .. }) {
                return Err(TreeError::NotCustomMaterial);
            }
            let parameters = if let Some(payload) = payload {
                let mut bytes = [0; 64];
                bytes.get_mut(..payload.len()).ok_or(TreeError::MaterialParametersTooLarge)?.copy_from_slice(payload);
                Some(MaterialParameters { bytes, len: payload.len() as u8 })
            } else { None };
            if self.update_animated_material_payload(id, parameters) {
                return Ok(());
            }
            if update_sparse(&mut self.material_parameters, id, parameters) { self.mark_dirty(id, Dirty::PAINT); }
            Ok(())
        };
        /// Sets the number of vertices emitted by a custom material. Zero skips the draw.
        pub(crate) fn set_custom_vertex_count(&mut self, id: NodeId, count: u32) -> Result<(), TreeError> = {
            self.links.get(id).ok_or(TreeError::MissingNode)?;
            let Some(NodeKind::Custom { vertex_count, .. }) = self.kinds.get_mut(id) else {
                return Err(TreeError::NotCustomMaterial);
            };
            if update(vertex_count, count) { self.mark_dirty(id, Dirty::PAINT); }
            Ok(())
        };
        /// Applies a style edit with the same invalidation as [`Self::set_style`].
        pub(crate) fn style_mut(&mut self, id: NodeId, edit: impl FnOnce(&mut NodeStyle)) -> Result<(), TreeError> = {
            let mut style = self.style(id).ok_or(TreeError::MissingNode)?;
            let authored_focus = style.focus_mode;
            let effective_focus = self.focus_mode(id);
            style.focus_mode = effective_focus;
            edit(&mut style);
            if style.focus_mode == effective_focus {
                style.focus_mode = authored_focus;
            } else {
                self.set_control_focus_mode(id, None);
            }
            self.write_style(id, style, false)
        };
        /// Updates the fill color with paint-only invalidation.
        pub(crate) fn set_background(&mut self, id: NodeId, background: Color) -> Result<(), TreeError> =
            self.set_paint_property(id, "background", UiValue::Color(background));
        pub(crate) fn set_text_color(&mut self, id: NodeId, color: Color) -> Result<(), TreeError> = {
            self.set_paint_property(id, "color", UiValue::Color(color))?;
            self.ensure_projected_foreground_color(id);
            Ok(())
        };
        pub(crate) fn set_opacity(&mut self, id: NodeId, opacity: f32) -> Result<(), TreeError> =
            self.set_paint_property(id, "opacity", UiValue::F64(0.0_f32.max(opacity).min(1.0) as f64));
        pub(crate) fn set_border(&mut self, id: NodeId, width: f32, color: Color) -> Result<(), TreeError> = {
            self.links.get(id).ok_or(TreeError::MissingNode)?;
            let visual = &mut self.styles.visual[id];
            if update(&mut visual.border_width, width.max(0.0)) {
                self.invalidate(id, STYLE_LAYOUT, InvalidationCause::Property);
                self.invalidate_pointer_geometry();
            }
            self.set_paint_property(id, "border-color", UiValue::Color(color))
        };
        pub(crate) fn set_corners(&mut self, id: NodeId, corners: Corners) -> Result<(), TreeError> = {
            self.links.get(id).ok_or(TreeError::MissingNode)?;
            let direction = self.layout.direction(id);
            let previous = self.styles.resolved_corners(id, direction);
            if self.styles.set_corners(id, corners) {
                if self.styles.resolved_corners(id, direction) != previous {
                    self.request_placement_refresh(id);
                }
                self.style_changed(id, PAINT_HIT, false, true);
            }
            Ok(())
        };
        pub(crate) fn set_bounds(&mut self, id: NodeId, rect: Rect) -> () = {
            let local = self.relative_bounds(id, rect);
            if self.write_local_bounds(id, local) {
                self.publish_manual_geometry(id);
                self.request_placement_refresh(id);
                self.dirty_visuals = true;
                self.layout.dirty_surface(id, &self.layers);
                self.invalidate_pointer_geometry();
                self.invalidate_affines();
            }
        };
        /// Clears dirty flags without freeing capacity. Pending layout solves are retained.
        pub fn clear_dirty(&mut self) -> () = {
            self.dirty_visuals = false;
            for id in self.dirty_queue.drain(..) { self.dirty[id].0 = Dirty::empty(); }
        };
    }
    /// Inserts a node without a logical parent, eligible to be laid out as a root.
    pub fn spawn(&mut self, kind: NodeKind, style: NodeStyle) -> NodeId {
        self.insert_node(None, kind, style)
    }

    /// Borrows the primitive payload of a live node. A stale ID yields `None`.
    pub fn kind(&self, id: NodeId) -> Option<&NodeKind> {
        self.links.get(id)?;
        Some(&self.kinds[id])
    }

    fn insert_node(&mut self, parent: Option<NodeId>, kind: NodeKind, style: NodeStyle) -> NodeId {
        let id = self.links.insert(NodeLinks { parent });
        self.dirty.insert(id, (DirtyFlags::empty(), 0));
        self.subtree_paint_rev.insert(id, 0);
        if !matches!(kind, NodeKind::Box) {
            self.kinds.insert_payload(id, kind);
        }
        self.styles.insert(id, style);
        self.spatial.insert(id);
        self.layout.spawn(id, parent);
        self.refresh_typography_node(id);
        self.sync_sticky_node(id);
        self.update_focus_candidate(id);
        self.track_observation(|stats| stats.spawned += 1);
        self.invalidate(id, DirtyFlags::ALL, InvalidationCause::Topology);
        if let Some(parent) = parent {
            self.push_child(parent, id);
            if self
                .pseudo_state(parent)
                .intersects(PseudoState::DISABLED | PseudoState::READ_ONLY)
            {
                self.refresh_pseudo_sources(id);
            }
            self.children_changed([parent]);
        }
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
        Ok(self.insert_node(Some(parent), kind, style))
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
    pub(crate) fn set_key(&mut self, id: NodeId, key: impl Into<SmolStr>) -> Result<(), TreeError> {
        self.kind(id).ok_or(TreeError::MissingNode)?;
        if update_sparse(&mut self.keys, id, Some(key.into())) {
            self.mark_semantics(id);
        }
        Ok(())
    }
    pub(crate) fn clear_key(&mut self, id: NodeId) -> Result<(), TreeError> {
        self.kind(id).ok_or(TreeError::MissingNode)?;
        if update_sparse(&mut self.keys, id, None) {
            self.mark_semantics(id);
        }
        Ok(())
    }
    /// Reparents a live node to the end of `parent`'s child list, rejecting cycles.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) -> Result<(), TreeError> {
        self.links.get(parent).ok_or(TreeError::MissingNode)?;
        let old = self.links.get(child).ok_or(TreeError::MissingNode)?.parent;
        if old == Some(parent) {
            return Ok(());
        }
        if successors(Some(parent), |&id| self.parent(id)).any(|id| id == child)
            || self.surface_ancestors(parent).any(|id| id == child)
        {
            return Err(TreeError::CycleDetected);
        }
        self.check_mod_reparent(child, parent)?;
        self.reparent(child, old, Some(parent));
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
            self.on_lifecycle_transition(Transition::NodeReparented {
                root: child, old_parent: old, new_parent: parent,
            });
        };
    }

    pub(crate) fn apply_reparent(
        &mut self,
        child: NodeId,
        old: Option<NodeId>,
        parent: Option<NodeId>,
    ) {
        let state_parent = self.state_parent(child);
        let bounds = self.bounds(child).unwrap_or_default();
        let inherited_direction_changed = self.styles.layout[child].direction
            == LayoutDirection::Inherit
            && self.lexical_layout_direction(old) != self.lexical_layout_direction(parent);
        self.unlink(child, old);
        self.links[child].parent = parent;
        if let Some(parent) = parent {
            self.push_child(parent, child);
        }
        if !self.layers.separates_layout(child) {
            self.layout.reparent(child, parent);
        }
        self.spatial
            .write(child, self.relative_bounds(child, bounds));
        self.invalidate_affines();
        self.state_parent_changed(child, state_parent);
        self.children_changed(old.into_iter().chain(parent));
        self.refresh_theme_subtree_if_used(child);
        self.mark_dirty(child, Dirty::ALL);
        if inherited_direction_changed {
            self.invalidate_inheriting_direction_descendants(child);
        }
        let masked = |id| self.text_presentation(id).is_masked();
        if !self.semantics.is_empty() && old.is_some_and(masked) != parent.is_some_and(masked) {
            self.invalidate_text_presentation(child);
        }
    }

    #[must_use]
    /// Retires a node and its descendants, invalidating their IDs and recording removals.
    /// Returns `false` when `id` is no longer live.
    pub fn remove_subtree(&mut self, id: NodeId) -> bool {
        if !self.links.contains_key(id) {
            return false;
        }
        self.on_lifecycle_transition(Transition::NodeRemoved(id));
        let parent = self.parent(id);
        self.unlink(id, parent);
        self.children_changed(parent);
        self.remove_detached_subtrees(smallvec::smallvec![id]);
        true
    }

    /// Removes every child subtree, returning the number of direct children removed.
    pub fn remove_children(&mut self, parent: NodeId) -> Result<usize, TreeError> {
        self.links.get(parent).ok_or(TreeError::MissingNode)?;
        let Some(children) = self.child_lists.get(parent).cloned() else {
            return Ok(0);
        };
        self.on_lifecycle_transition(Transition::NodesRemoved(&children));
        let remaining = self.child_lists.remove(parent).unwrap_or_default();
        self.nonzero_z_children.remove(parent);
        let removed = remaining.len();
        let mut stack = SmallVec::new();
        stack.extend(remaining);
        self.layout.reorder_children(parent, []);
        self.children_changed([parent]);
        self.remove_detached_subtrees(stack);
        Ok(removed)
    }

    fn remove_detached_subtrees(&mut self, mut stack: SmallVec<[NodeId; 16]>) {
        let record_removals = self.removals.begin();
        while let Some(curr) = stack.pop() {
            self.forget_mount_interaction_scope(curr);
            self.remove_visual_links(curr);
            self.retire_active_descendant(curr);
            self.retire_control_descriptions(curr);
            self.a11y_changes.remove_node(curr);
            self.wake_registry.retire_owner(curr);
            self.wake_registry.retire_surface(curr);
            self.remove_input_node(curr);
            self.remove_focus_node(curr);
            self.motion.remove(curr);
            self.invalidate_exit(curr);
            self.forget_exit_presentation(curr);
            self.parked_panels.remove(curr);
            self.remove_node_theme(curr);
            self.stop_scroll_motion(curr);
            self.layout.remove(curr);
            self.spatial.remove(curr);
            stack.extend(self.child_lists.remove(curr).into_iter().flatten());
            if self.observer().is_some()
                && let Some(owner) = self.occupant_id(curr)
            {
                self.observe_occupant_retired(owner);
            }
            self.occupants.remove(curr);
            self.clear_columns(curr);
            if record_removals {
                self.removals.push(curr);
            }
            self.track_observation(|stats| stats.removed += 1);
            self.links.remove(curr);
            let (flags, index) = self.dirty[curr];
            if !flags.is_empty() {
                self.dirty_queue.swap_remove(index as usize);
                if let Some(&moved) = self.dirty_queue.get(index as usize) {
                    self.dirty[moved].1 = index;
                }
            }
        }
        self.invalidate_affines();
    }
    pub(crate) fn reparent_layer_layout(&mut self, id: NodeId, parent: Option<NodeId>) {
        let Some(bounds) = self.bounds(id) else {
            return;
        };
        // Presentation can move independently of lexical ownership.
        self.layout.reparent(id, parent);
        self.spatial.write(id, self.relative_bounds(id, bounds));
        self.invalidate_affines();
        if let Some(owner) = self.parent(id) {
            self.sync_layout_child_order(owner);
            self.children_changed([owner]);
        }
        self.mark_dirty(id, Dirty::ALL);
    }

    pub(crate) fn sync_layout_child_order(&mut self, parent: NodeId) {
        self.layout.reorder_children(
            parent,
            self.child_lists
                .get(parent)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&id| !self.layers.separates_layout(id)),
        );
    }

    fn push_child(&mut self, parent: NodeId, child: NodeId) {
        let Some(entry) = self.child_lists.entry(parent) else {
            return;
        };
        entry.or_default().push(child);
        if self.styles.flags[child].z_index != 0 {
            self.update_child_z(parent, true);
        }
    }

    fn unlink(&mut self, child: NodeId, parent: Option<NodeId>) {
        if let Some(parent) = parent
            && let Some(children) = self.child_lists.get_mut(parent)
        {
            children.retain(|id| *id != child);
            if children.is_empty() {
                self.child_lists.remove(parent);
            }
            if self.styles.flags[child].z_index != 0 {
                self.update_child_z(parent, false);
            }
        }
    }
    fn update_child_z(&mut self, parent: NodeId, increment: bool) {
        if increment {
            if let Some(entry) = self.nonzero_z_children.entry(parent) {
                *entry.or_default() += 1;
            }
        } else if let Some(value) = self.nonzero_z_children.get_mut(parent) {
            *value -= 1;
            if *value == 0 {
                self.nonzero_z_children.remove(parent);
            }
        }
    }

    pub(crate) fn has_non_zero_z(&self, parent: NodeId) -> bool {
        self.nonzero_z_children.contains_key(parent)
    }
    fn children_changed(&mut self, parents: impl IntoIterator<Item = NodeId>) {
        self.invalidate_paint_order();
        for parent in parents {
            self.invalidate(parent, TOPOLOGY_DIRTY, InvalidationCause::Topology);
        }
    }

    /// Sets the sibling order while keeping all nodes attached to their current parent.
    pub fn reorder_children(&mut self, parent: NodeId, order: &[NodeId]) -> Result<(), TreeError> {
        self.links.get(parent).ok_or(TreeError::MissingNode)?;
        let children = self.children(parent);
        if children == order {
            return Ok(());
        }
        let mut ids: FxHashSet<_> = children.iter().copied().collect();
        if children.len() != order.len() || !order.iter().all(|id| ids.remove(id)) {
            return Err(TreeError::InvalidChildOrder);
        }
        self.child_lists[parent].copy_from_slice(order);
        self.layout.reorder_children(
            parent,
            order
                .iter()
                .copied()
                .filter(|&id| !self.layers.separates_layout(id)),
        );
        self.children_changed([parent]);
        Ok(())
    }
    /// Replaces plain, single-line decorative text in an independently sized clipped box.
    /// Every other text node follows the ordinary authoritative update and layout path.
    pub fn set_text_decorative_fixed(
        &mut self,
        id: NodeId,
        text: impl Into<SmolStr>,
    ) -> Result<(), TreeError> {
        use crate::layout::{AlignItems, AxisSizing, Length, Overflow};
        use crate::text::WhiteSpace;
        let text = text.into();
        use crate::text::TextContent;
        if self.kind(id).is_none() {
            return Err(TreeError::MissingNode);
        }
        let layout = &self.styles.layout[id];
        let flags = &self.styles.flags[id];
        let style = TextStyle::defaulted(self.text_styles.get(id));
        let capped_to_one_line = self.node_text_leaf_options(id).map_or_else(
            || style.max_lines.is_some_and(|lines| lines.get() == 1),
            |leaf| leaf.max_lines.is_some_and(|lines| lines.get() == 1),
        );
        let fixed_len =
            |length| matches!(length, Length::Px(value) if value.is_finite() && value >= 0.0);
        let fixed_axis = |sizing: Option<AxisSizing>, legacy: Length| match sizing {
            Some(AxisSizing::Fixed(length) | AxisSizing::Length(length)) => fixed_len(length),
            Some(AxisSizing::Clamp { min, value, max }) => {
                fixed_len(value)
                    && (min == Length::Auto || fixed_len(min))
                    && (max == Length::Auto || fixed_len(max))
            }
            Some(_) => false,
            None => fixed_len(legacy),
        };
        let [w, h] = self.styles.sizing.get(id);
        let single_line = |value: &str| {
            !value.contains([
                '\n', '\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}',
            ])
        };
        // An ancestor can forward its first child's baseline into a baseline-aligned row.
        let baseline = successors(Some(id), |&node| self.layout_parent(node)).any(|node| {
            let align = self.styles.layout[node].align_self.or_else(|| {
                self.layout_parent(node)
                    .map(|parent| self.styles.layout[parent].align_items)
            });
            align == Some(AlignItems::BASELINE)
        });
        let hides_axis = |axis| {
            matches!(axis, Overflow::Hidden | Overflow::Clip)
                || (axis == Overflow::Visible && flags.clip_children())
        };
        if !matches!(self.text_content(id), Some(TextContent::Plain(old)) if single_line(old))
            || !single_line(&text)
            || !fixed_axis(w, layout.width)
            || !fixed_axis(h, layout.height)
            || !hides_axis(flags.overflow_x)
            || !hides_axis(flags.overflow_y)
            || !capped_to_one_line
                && style.wrap
                && !matches!(style.white_space, WhiteSpace::NoWrap | WhiteSpace::Pre)
            || baseline
            || self.text_edits.contains_key(id)
            || !self.children(id).is_empty()
            || flags.display() == Display::Contents
        {
            return self.set_text_authoritative(id, text);
        }
        if matches!(self.text_content(id), Some(TextContent::Plain(old)) if old == text.as_str()) {
            return Ok(());
        }
        self.kinds.clear_cached_text(id);
        let Some(NodeKind::Text(current)) = self.kinds.get_mut(id) else {
            unreachable!()
        };
        *current = text;
        let mut dirty = Dirty::PAINT;
        dirty.set(Dirty::A11Y, self.eligibility(id).is_a11y_projected());
        self.mark_dirty(id, dirty);
        Ok(())
    }

    pub(crate) fn set_kind(&mut self, id: NodeId, kind: NodeKind) -> Result<(), TreeError> {
        self.refresh_text_occupant(id);
        if let NodeKind::Text(text) = &kind {
            if !self.kinds.has_cached_text(id) && self.kind(id) == Some(&kind) {
                if let Some(edit) = self.text_edits.get_mut(id) {
                    edit.sync_external_authoritative(text.clone());
                    self.sync_text_draft(id);
                }
                return Ok(());
            }
        } else if self
            .current_text_edit(id)
            .is_some_and(TextEditState::composing)
        {
            return Err(TreeError::TextComposing);
        }
        self.edit_kind(id, |current| {
            let same_icon_mask = matches!((&*current, &kind),
                (NodeKind::Icon(old), NodeKind::Icon(new)) if old.id() == new.id());
            Some(update(current, kind) && !same_icon_mask)
        })
        .map(|_| ())
    }
    fn edit_kind(
        &mut self,
        id: NodeId,
        edit: impl FnOnce(&mut NodeKind) -> Option<bool>,
    ) -> Result<Option<bool>, TreeError> {
        self.links.get(id).ok_or(TreeError::MissingNode)?;
        let (was_text, was_sprite, was_viewport, mut changed, icon_metadata_changed) =
            self.kinds.edit(id, |kind| {
                let was_text = kind.text_content().is_some();
                let was_sprite = matches!(kind, NodeKind::Sprite { .. });
                let was_viewport = matches!(kind, NodeKind::Viewport { .. });
                let previous_icon = match kind {
                    NodeKind::Icon(icon) => Some(icon.clone()),
                    _ => None,
                };
                let changed = edit(kind);
                let icon_metadata_changed = changed == Some(false)
                    && matches!((previous_icon, kind), (Some(previous), NodeKind::Icon(current)) if previous != *current);
                (was_text, was_sprite, was_viewport, changed, icon_metadata_changed)
            });
        if changed.is_some() && self.kinds.clear_cached_text(id) {
            changed = Some(true);
        }
        if changed == Some(true) {
            let kind = &self.kinds[id];
            let is_text = kind.text_content().is_some();
            let is_sprite = matches!(kind, NodeKind::Sprite { .. });
            let is_viewport = matches!(kind, NodeKind::Viewport { .. });
            if was_sprite && !is_sprite {
                self.sprite_fits.remove(id);
                self.nine_slice_styles.remove(id);
                self.sprite_radial_fills.remove(id);
                self.atlas_regions.remove(id);
            }
            if was_sprite != is_sprite || was_viewport != is_viewport {
                self.texture_resources.remove(id);
            }
            if was_viewport && !is_viewport {
                self.viewport_contents.remove(id);
                self.viewport_shrink.remove(id);
            }
            if let Some(state) = self.text_edits.get_mut(id) {
                match kind {
                    NodeKind::Text(text) => {
                        state.sync_external_authoritative(text.clone());
                    }
                    NodeKind::RichText(rich) if state.selectable() => {
                        if state.draft() == rich.text.as_str() {
                            state.invalidate_geometry();
                        } else {
                            state.sync_external_authoritative(rich.text.clone());
                        }
                    }
                    _ => {
                        self.text_edits.remove(id);
                        self.finished_editing.insert(id);
                        self.refresh_text_pseudo(id);
                    }
                }
            }
            if was_text && !is_text {
                self.kinds.text_leaves.remove(id);
            }
            let mut flags = PAINT_A11Y;
            flags.set(Dirty::LAYOUT, was_text || is_text);
            flags.set(
                Dirty::HIT,
                was_viewport || is_viewport || was_sprite || is_sprite,
            );
            self.mark_dirty(id, flags);
        } else if icon_metadata_changed {
            // Draw lists retain the complete icon, including paint properties unused by its mask.
            self.mark_subtree_paint(id);
        }
        Ok(changed)
    }
    /// Sets the shared inherited layout direction and default text locale.
    pub fn set_root_language(&mut self, direction: Direction, locale: Option<SmolStr>) {
        let mut dirty = SmallVec::<[_; 4]>::new();
        let direction_changed = update(&mut self.root_direction, direction);
        let locale_changed = update(&mut self.root_locale, locale);
        if direction_changed || locale_changed {
            self.invalidate_global_paint();
        }
        if direction_changed {
            self.sync_root_direction(direction);
            dirty.extend(self.layout.root_ids().filter_map(|id| {
                (self.styles.layout[id].direction == LayoutDirection::Inherit)
                    .then_some((id, TEXT_LAYOUT | Dirty::HIT))
            }));
        }
        if locale_changed {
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
    pub(crate) fn set_style(&mut self, id: NodeId, style: NodeStyle) -> Result<(), TreeError> {
        self.write_style(id, style, true)
    }

    fn write_style(
        &mut self,
        id: NodeId,
        mut style: NodeStyle,
        replace: bool,
    ) -> Result<(), TreeError> {
        self.kind(id).ok_or(TreeError::MissingNode)?;
        if let Some(display) = self.control_display.get_mut(id) {
            *display = std::mem::replace(&mut style.display, Display::None);
        }
        self.motion
            .retarget_style(id, &mut self.styles, &mut style, replace);
        let clip_changed = self.styles.clip_path(id) != style.clip_path.as_ref();
        let old = self.styles.keys(id, self.layout.direction(id));
        let flags = self.styles.replace(id, style);
        if clip_changed {
            self.request_placement_refresh(id);
        }
        self.finish_style_change(id, old, flags);
        Ok(())
    }

    /// Suspends a controller-owned subtree while retaining its authored display and retained state.
    pub fn set_control_hidden(&mut self, id: NodeId, hidden: bool) {
        if hidden == self.control_display.contains_key(id) {
            return;
        }
        let Some(style) = self.style(id) else {
            return;
        };
        if hidden {
            self.control_display.insert(id, style.display);
        } else {
            self.control_display.remove(id);
        }
        let _ = self.write_style(id, style, false);
    }

    fn set_paint_property(
        &mut self,
        id: NodeId,
        name: &str,
        value: UiValue,
    ) -> Result<(), TreeError> {
        self.kind(id).ok_or(TreeError::MissingNode)?;
        let Some(property) = MotionProperty::from_name(name) else {
            return Ok(());
        };
        if !self.update_animation_base(id, property, &value)
            && !self.animate_property(id, property, &value)
            && let Some(flags) = self.styles.apply_property(id, name, &value)
        {
            if !flags.is_empty() && property == MotionProperty::TextColor {
                self.invalidate_projected_foreground(id);
            }
            self.style_changed(id, flags, false, false);
        }
        Ok(())
    }

    pub(crate) fn publish_query_display(
        &mut self,
        id: NodeId,
        display: Option<crate::runtime::DisplayMode>,
    ) {
        if self.kind(id).is_none() || self.is_exiting_snapshot(id) {
            return;
        }
        let old = self.styles.keys(id, self.layout.direction(id));
        if self.styles.set_query_display(id, display) {
            self.finish_style_change(id, old, PAINT_A11Y | DirtyFlags::HIT);
        }
    }

    fn finish_style_change(
        &mut self,
        id: NodeId,
        old: style::StyleKeys,
        flags: DirtyFlags,
    ) -> bool {
        if flags.is_empty() {
            return false;
        }
        let new = self.styles.keys(id, self.layout.direction(id));
        if old.foreground != new.foreground {
            self.invalidate_projected_foreground(id);
        }
        if (old.order.1 == 0) != (new.order.1 == 0)
            && let Some(parent) = self.parent(id)
        {
            self.update_child_z(parent, new.order.1 != 0);
        }
        if old.hit.1 != new.hit.1 {
            self.request_placement_refresh(id);
        }
        let changed = self.style_changed(id, flags, old.order != new.order, old.hit != new.hit);
        if (old.order.0 == Display::None) != (new.order.0 == Display::None) {
            self.refresh_motion_visibility(id);
        }
        if old.order.0 != Display::None && new.order.0 == Display::None {
            self.on_lifecycle_transition(Transition::NodeHidden(id));
        } else if (old.order.0 != Display::Contents && new.order.0 == Display::Contents)
            || (old.focus_mode != FocusMode::None
                && new.focus_mode == FocusMode::None
                && self.focus_mode(id) == FocusMode::None)
        {
            self.recover_focus_where(id, |_, focused| focused == id);
        }
        changed
    }

    fn apply_live_text_value(&mut self, id: NodeId, value: &UiValue) -> bool {
        let edit = &self.text_edits[id];
        let accepts_update = self.write_binding(id, "value").map_or_else(
            || edit.config().is_some() && !edit.composing() && edit.is_draft_unmodified(),
            |binding| binding.commit == crate::CommitPolicy::Change,
        );
        if !accepts_update {
            return false;
        }
        let mut next = NodeKind::Text(SmolStr::default());
        let _ = next.update_property("value", value);
        let NodeKind::Text(next) = next else {
            return false;
        };
        let edit = &mut self.text_edits[id];
        if edit.consume_controlled_text_echo(&next) {
            return false;
        }
        edit.sync_external_authoritative(next.clone());
        self.sync_text_draft_from(id, Some(&next));
        true
    }

    /// Applies a declarative property with exact invalidation and respects deferred text edits.
    #[must_use]
    pub(crate) fn apply_property(&mut self, id: NodeId, prop: &str, value: &UiValue) -> bool {
        if prop == "display" && self.control_display.contains_key(id) {
            let Some(mut style) = self.style(id) else {
                return false;
            };
            if !style.apply_property(prop, value) || style.display == self.control_display[id] {
                return false;
            }
            self.control_display[id] = style.display;
            return true;
        }
        if prop == "stretch-shrink" {
            let factor = if *value == UiValue::Null {
                Some(1.0)
            } else {
                value.pixel_scalar()
            };
            return factor.is_some_and(|factor| {
                self.set_viewport_stretch_shrink(id, factor)
                    .unwrap_or(false)
            });
        }
        if let Some(changed) = self.apply_material_property(id, prop, value) {
            return changed;
        }
        if prop == "fit" && matches!(self.kind(id), Some(NodeKind::Sprite { .. })) {
            return texture_fit(value, TextureFit::Fill)
                .is_some_and(|fit| self.set_sprite_fit(id, fit));
        }
        if prop == "value" {
            self.refresh_text_occupant(id);
            if self.is_text_editing(id) {
                return self.apply_live_text_value(id, value);
            }
        }
        if prop == "material"
            && self
                .current_text_edit(id)
                .is_some_and(TextEditState::composing)
        {
            return false;
        }
        match self.edit_kind(id, |kind| kind.update_property(prop, value)) {
            Ok(Some(changed)) => return changed,
            Ok(None) => {}
            Err(_) => return false,
        }
        let flag = match prop {
            "disabled" => PseudoState::DISABLED,
            "selected" => PseudoState::SELECTED,
            "checked" => PseudoState::CHECKED,
            "read-only" => PseudoState::READ_ONLY,
            _ => PseudoState::empty(),
        };
        if !flag.is_empty() {
            return self.set_local_pseudo(id, flag, *value == UiValue::Bool(true));
        }
        if prop == "box-shadow" && self.motion.has_node(id) {
            let mut changed = false;
            let _ = self.node_mut(id).and_then(|mut node| {
                node.edit_style(|style| {
                    changed = style.apply_property(prop, value);
                })
            });
            return changed;
        }
        if let Some(property) = MotionProperty::from_name(prop) {
            if self.update_animation_base(id, property, value) {
                return false;
            }
            let changed = self.animate_property(id, property, value);
            if property.spatial() || changed {
                return changed;
            }
        }
        let old = self.styles.keys(id, self.layout.direction(id));
        if let Some(flags) = self.styles.apply_property(id, prop, value) {
            if prop == "clip-path" && !flags.is_empty() {
                self.request_placement_refresh(id);
            }
            return self.finish_style_change(id, old, flags);
        }
        if self.kinds[id].text_content().is_none() {
            return false;
        }
        match prop {
            "vertical-align" => {
                let align = match (value, value.as_str()) {
                    (UiValue::Null, _) => None,
                    (_, Some("top")) => Some(TextVerticalAlign::Top),
                    (_, Some("center")) => Some(TextVerticalAlign::Center),
                    (_, Some("bottom")) => Some(TextVerticalAlign::Bottom),
                    _ => return false,
                };
                return self.set_text_vertical_align(id, align);
            }
            "placeholder" => {
                let hint = match value {
                    UiValue::Str(s) if !s.is_empty() => Some(SmolStr::from(s.clone())),
                    UiValue::Null | UiValue::Str(_) => None,
                    _ => return false,
                };
                return self.set_text_placeholder(id, hint);
            }
            _ => {}
        }
        let mut default = None;
        let stored = self.text_styles.get_mut(id);
        let style = stored.unwrap_or_else(|| default.insert(TextStyle::default()));
        let shapes_reveal = |style: &TextStyle| {
            style.visible_chars_mode == VisibleCharsMode::BeforeShaping
                && (style.visible_chars.is_some() || style.visible_ratio.is_some())
        };
        let old_reveal_shapes = shapes_reveal(style);
        if style.update_property(prop, value) != Some(true) {
            return false;
        }
        let flags = match prop {
            "caret-color" | "selection-color" | "placeholder-color" | "text-effect" => Dirty::PAINT,
            "visible-chars" | "visible-ratio" | "visible-chars-mode"
                if !old_reveal_shapes && !shapes_reveal(style) =>
            {
                Dirty::PAINT
            }
            "visible-chars" | "visible-ratio" | "visible-chars-mode" => TEXT_LAYOUT | Dirty::A11Y,
            _ => TEXT_LAYOUT,
        };
        let has_effect = style.text_effect.is_some();
        if let Some(style) = default {
            self.text_styles.insert(id, style);
        }
        if prop == "text-effect" {
            self.track_text_effect(id, has_effect);
        }
        if flags.contains(TEXT_LAYOUT)
            && let Some(edit) = self.text_edits.get_mut(id)
        {
            edit.invalidate_geometry();
        }
        self.mark_dirty(id, flags);
        true
    }

    fn track_text_effect(&mut self, id: NodeId, has_effect: bool) {
        if has_effect {
            self.text_effect_nodes.insert(id);
        } else if !self.text_effect_nodes.is_empty() {
            self.text_effect_nodes.remove(&id);
        }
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
        }
        if flags.contains(DirtyFlags::LAYOUT) {
            self.sync_sticky_node(id);
        }
        self.invalidate(id, flags, InvalidationCause::Property);
        if (order_changed || hit_shape_changed) && !self.layers.is_closed(id) {
            self.invalidate_pointer_geometry();
        }
        !flags.is_empty()
    }
    pub(crate) fn invalidate(&mut self, id: NodeId, flags: DirtyFlags, cause: InvalidationCause) {
        if !flags.is_empty() && self.links.contains_key(id) {
            let (entry, index) = &mut self.dirty[id];
            if entry.is_empty() {
                *index = self.dirty_queue.len() as u32;
                self.dirty_queue.push(id);
            }
            entry.insert(flags);
            if flags.intersects(Dirty::STYLE | TEXT_LAYOUT) {
                self.mark_subtree_paint(id);
            }
            if flags.intersects(TEXT_LAYOUT) {
                self.dirty_visuals = true;
                self.layout.dirty_surface(id, &self.layers);
            }
            if flags.contains(DirtyFlags::A11Y)
                || flags.contains(TEXT_LAYOUT) && self.kinds[id].text_content().is_some()
            {
                self.mark_semantics(id);
            }
            if flags.contains(Dirty::STYLE | Dirty::LAYOUT) {
                self.invalidate_authored_direction(id);
            }
            self.layout.invalidate(id, flags);
            if flags.contains(DirtyFlags::HIT) {
                self.invalidate_pointer_geometry();
            }
            self.observe_invalidation(id, flags, cause);
        }
    }

    pub(crate) fn subtree_paint_revision(&self, id: NodeId) -> u64 {
        self.paint_rev_observed.store(true, Ordering::Relaxed);
        self.subtree_paint_rev[id]
    }

    pub(crate) fn global_paint_revision(&self) -> u64 {
        self.global_paint_rev
    }

    /// Shared inputs such as lexical theme tables can affect disjoint paint branches.
    pub(crate) fn invalidate_global_paint(&mut self) {
        self.global_paint_rev = next_identity();
    }

    /// Retained paint stamps advance independently of the transient dirty queue.
    pub(crate) fn mark_subtree_paint(&mut self, id: NodeId) {
        if self.paint_mutation_rev == 0 || *self.paint_rev_observed.get_mut() {
            if self.paint_mutation_rev == u64::MAX {
                self.subtree_paint_rev.iter_mut().for_each(|rev| *rev = 0);
                self.paint_mutation_rev = 0;
                self.invalidate_global_paint();
            }
            self.paint_mutation_rev += 1;
            *self.paint_rev_observed.get_mut() = false;
        }
        let revision = self.paint_mutation_rev;
        let mut current = Some(id);
        while let Some(node) = current {
            let Some(links) = self.links.get(node) else {
                break;
            };
            let stamp = &mut self.subtree_paint_rev[node];
            if *stamp == revision {
                break;
            }
            *stamp = revision;
            current = links.parent;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LayerProjection {
    pub(crate) offset: [f32; 2],
    pub(crate) origin: [f32; 2],
}

bitflags! {
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    struct TransformOriginSources: u8 {
        const EXPLICIT = 1 << 0;
        const TRANSFORM = 1 << 1;
    }
}

fields_with_defaults! {
    /// A visual transform around a normalized origin within the node's layout rectangle.
    /// Paint and hit geometry follow the transform without reflowing the layout.
    #[derive(Debug, Clone, Copy, PartialEq)]
    Transform2d {
        /// Displacement on the x and y axes in logical pixels.
        translate: [f32; 2] = [0.0; 2],
        /// Horizontal and vertical scale factors about the origin.
        scale: [f32; 2] = [1.0; 2],
        /// Clockwise radians in the logical Y-down plane.
        rotation: f32 = 0.0,
        /// X and Y shear angles in radians.
        skew: [f32; 2] = [0.0; 2],
        /// Rotation around the X axis, in radians.
        rotate_x: f32 = 0.0,
        /// Rotation around the Y axis, in radians.
        rotate_y: f32 = 0.0,
        /// Translation toward the camera in logical pixels.
        translate_z: f32 = 0.0,
        /// Camera distance in logical pixels. A non-positive value disables perspective.
        perspective: f32 = 0.0,
        /// Pivot expressed as fractions of the box width and height.
        origin: [f32; 2] = [0.5; 2],
    }
}

impl Transform2d {
    fn is_finite(self) -> bool {
        [
            self.rotation,
            self.rotate_x,
            self.rotate_y,
            self.translate_z,
            self.perspective,
        ]
        .into_iter()
        .all(f32::is_finite)
            && [self.translate, self.scale, self.skew, self.origin]
                .into_iter()
                .flatten()
                .all(f32::is_finite)
            && (self.perspective <= 0.0 || self.perspective.recip().is_finite())
    }

    /// True when the transform leaves depth and homogeneous W unchanged.
    pub fn is_affine(self) -> bool {
        self.rotate_x == 0.0
            && self.rotate_y == 0.0
            && self.translate_z == 0.0
            && self.perspective <= 0.0
    }

    fn pivot(self, bounds: Rect) -> [f32; 2] {
        [
            bounds.x + bounds.width * self.origin[0],
            bounds.y + bounds.height * self.origin[1],
        ]
    }

    fn axes(self) -> [[f32; 2]; 2] {
        let (sin, cos) = self.rotation.sin_cos();
        let [scale_x, scale_y] = self.scale;
        if self.skew == [0.0; 2] {
            return [
                [cos * scale_x, sin * scale_x],
                [-sin * scale_y, cos * scale_y],
            ];
        }
        let [skew_x, skew_y] = self.skew.map(f32::tan);
        [
            [
                (cos - sin * skew_y) * scale_x,
                (sin + cos * skew_y) * scale_x,
            ],
            [
                (cos * skew_x - sin) * scale_y,
                (sin * skew_x + cos) * scale_y,
            ],
        ]
    }

    pub(crate) fn affine(self, bounds: Rect) -> Affine2d {
        let [tx, ty] = self.translate;
        let pivot = self.pivot(bounds);
        let [x_axis, y_axis] = self.axes();
        let linear = Affine2d::from_cols(x_axis, y_axis, [0.0; 2]);
        let [x, y] = linear.point(pivot);
        Affine2d::from_cols(x_axis, y_axis, [pivot[0] - x + tx, pivot[1] - y + ty])
    }

    /// Maps draw coordinates around the node's pivot, in column-major order.
    /// Positive Z approaches the camera and perspective sets `w = 1 - z / distance`.
    pub fn matrix4(self, bounds: Rect) -> [[f32; 4]; 4] {
        if self.is_affine() {
            return self.affine(bounds).matrix();
        }
        let pivot = self.pivot(bounds);
        let [x_axis, y_axis] = self.axes();
        let linear = Affine2d::from_cols(x_axis, y_axis, [0.0; 2]).matrix();
        let (sin_x, cos_x) = self.rotate_x.sin_cos();
        let (sin_y, cos_y) = self.rotate_y.sin_cos();
        let rotate_x = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, cos_x, sin_x, 0.0],
            [0.0, -sin_x, cos_x, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let rotate_y = [
            [cos_y, 0.0, -sin_y, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [sin_y, 0.0, cos_y, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let mut translate = Affine2d::translation(self.translate).matrix();
        translate[3][2] = self.translate_z;
        let mut perspective = Affine2d::IDENTITY.matrix();
        if self.perspective > 0.0 {
            perspective[2][3] = -self.perspective.recip();
        }
        [
            linear,
            rotate_y,
            rotate_x,
            translate,
            perspective,
            Affine2d::translation(pivot).matrix(),
        ]
        .into_iter()
        .fold(
            Affine2d::translation(pivot.map(|coord| -coord)).matrix(),
            |product, transform| multiply_matrices(transform, product),
        )
    }
}

fn texture_fit(value: &UiValue, default: TextureFit) -> Option<TextureFit> {
    Some(match (value, value.as_str()) {
        (UiValue::Null, _) => default,
        (_, Some("fill")) => TextureFit::Fill,
        (_, Some("contain")) => TextureFit::Contain,
        (_, Some("cover")) => TextureFit::Cover,
        (_, Some("scale-down" | "scale_down")) => TextureFit::ScaleDown,
        _ => return None,
    })
}

impl UiTree {
    /// Selects the node's existing normalized `origin-x` and `origin-y` channels over an
    /// automatic popup pivot. Use this for authored origins including an explicit center.
    /// Clearing this flag restores automatic placement unless `NodeMut::set_transform`
    /// provides a non-default origin. Automatic mode applies the channels' displacement
    /// from the default center to the placement pivot.
    pub fn set_transform_origin_explicit(
        &mut self,
        id: NodeId,
        explicit: bool,
    ) -> Result<bool, TreeError> {
        self.kind(id).ok_or(TreeError::MissingNode)?;
        Ok(self.set_transform_origin_source(id, TransformOriginSources::EXPLICIT, explicit))
    }

    fn set_transform_origin_source(
        &mut self,
        id: NodeId,
        source: TransformOriginSources,
        enabled: bool,
    ) -> bool {
        let previous = self
            .transform_origin_sources
            .get(id)
            .copied()
            .unwrap_or_default();
        let mut next = previous;
        next.set(source, enabled);
        let changed = update_sparse(
            &mut self.transform_origin_sources,
            id,
            (!next.is_empty()).then_some(next),
        );
        if previous.is_empty() != next.is_empty()
            && self
                .layer_projections
                .get(id)
                .is_some_and(|projection| projection.origin != Transform2d::default().origin)
            && let Some(transform) = self.transform(id)
        {
            self.transform_geometry_changed(id, true, !transform.is_affine());
        }
        changed
    }

    pub(crate) fn presentation_transform(
        &self,
        id: NodeId,
        projection: Option<&LayerProjection>,
    ) -> Option<Transform2d> {
        let mut transform = self.transform(id)?;
        if let Some(projection) = projection
            && !self.transform_origin_sources.contains_key(id)
        {
            let center = Transform2d::default().origin;
            transform.origin = std::array::from_fn(|axis| {
                projection.origin[axis] + (transform.origin[axis] - center[axis])
            });
        }
        Some(transform)
    }

    pub(crate) fn set_layer_projection(&mut self, id: NodeId, projection: Option<LayerProjection>) {
        let projection = projection.filter(|projection| {
            projection.offset != [0.0; 2] || projection.origin != Transform2d::default().origin
        });
        if update_sparse(&mut self.layer_projections, id, projection) {
            self.publish_spatial_change(id);
        }
    }

    fn transform_geometry_changed(&mut self, id: NodeId, changed: bool, projective: bool) -> bool {
        let updated = self.spatial_changed(id, changed);
        if updated {
            self.refresh_sticky_offsets();
            if projective {
                let mut stack: SmallVec<[NodeId; 16]> = self.children(id).iter().copied().collect();
                while let Some(child) = stack.pop() {
                    self.mark_semantic_geometry(child);
                    stack.extend(self.children(child).iter().copied());
                }
            }
        }
        updated
    }

    accessors! {
        pub(crate) fn write_transform(&mut self, id: NodeId, transform: Transform2d) -> bool = {
            if !transform.is_finite() { return false; }
            let was_projective = self.transform(id).is_some_and(|old| !old.is_affine());
            let changed = if transform == Transform2d::default() {
                self.clear_affine(id);
                self.transforms.remove(id).is_some()
            } else { self.transforms.insert(id, transform) != Some(transform) };
            self.transform_geometry_changed(id, changed, was_projective || !transform.is_affine())
        };
        pub(crate) fn set_transform(&mut self, id: NodeId, mut transform: Transform2d) -> Result<bool, TreeError> = {
            self.kind(id).ok_or(TreeError::MissingNode)?;
            if !transform.is_finite() { return Err(TreeError::InvalidGeometry); }
            let origin_changed = self.set_transform_origin_source(
                id, TransformOriginSources::TRANSFORM, transform.origin != Transform2d::default().origin,
            );
            let old = self.transform(id).unwrap_or_default();
            if self.interrupts_translation(id, transform.translate.map(Some)) {
                self.retain_glide_start(id);
            } else if self.translation_motion_endpoints(id).is_none() && !self.motion.flips.contains(id) {
                self.motion.glide_starts.remove(&id);
            }
            self.motion.retarget_transform(id, old, &mut transform);
            Ok(self.write_transform(id, transform) || origin_changed)
        };
        pub(crate) fn center(&self, id: NodeId) -> [f32; 2] = {
            let r = self.visual_bounds(id).unwrap_or_default();
            [r.x + r.width * 0.5, r.y + r.height * 0.5]
        };
        /// Returns the full fitted image in layout coordinates, before cropping Cover at the border box.
        pub fn viewport_content_rect(&self, id: NodeId) -> Option<Rect> =
            self.viewport_fit_rect(id, self.bounds(id)?);
        pub(crate) fn set_scroll_content_extent(&mut self, id: NodeId, extent: [f32; 2]) -> Result<(), TreeError> = {
            if extent.into_iter().any(|size| !size.is_finite() || size < 0.0) {
                return Err(TreeError::InvalidGeometry);
            }
            let extent = (extent != [0.0; 2]).then_some(extent);
            if update_sparse(&mut self.scroll_content_extents, id, extent) {
                self.mark_dirty(id, Dirty::LAYOUT | PAINT_HIT);
            }
            Ok(())
        };

        /// Uses this aspect ratio to fit both the viewport image and its interactive region.
        pub(crate) fn set_viewport_content_size(&mut self, id: NodeId, size: Option<[f32; 2]>) -> Result<(), TreeError> = {
            if !matches!(self.kind(id).ok_or(TreeError::MissingNode)?, NodeKind::Viewport { .. }) {
                return Err(TreeError::NotViewport);
            }
            if size.is_some_and(|size| size.into_iter().any(|extent| !extent.is_finite() || extent <= 0.0)) {
                return Err(TreeError::InvalidGeometry);
            }
            if update_sparse(&mut self.viewport_contents, id, size) { self.mark_dirty(id, PAINT_HIT); }
            Ok(())
        };
    }

    /// Changes how the viewport image fits its box. Returns whether its fit changed.
    pub fn set_viewport_fit(&mut self, id: NodeId, fit: TextureFit) -> Result<bool, TreeError> {
        self.links.get(id).ok_or(TreeError::MissingNode)?;
        let Some(NodeKind::Viewport { fit: current, .. }) = self.kinds.get_mut(id) else {
            return Err(TreeError::NotViewport);
        };
        let changed = update(current, fit);
        if changed {
            self.mark_dirty(id, PAINT_HIT);
        }
        Ok(changed)
    }

    /// Sets the divisor of a viewport's logical target size. Invalid factors reset it to one.
    pub fn set_viewport_stretch_shrink(
        &mut self,
        id: NodeId,
        factor: f32,
    ) -> Result<bool, TreeError> {
        if !matches!(
            self.kind(id).ok_or(TreeError::MissingNode)?,
            NodeKind::Viewport { .. }
        ) {
            return Err(TreeError::NotViewport);
        }
        let factor = if factor.is_finite() && factor > 0.0 {
            factor
        } else {
            1.0
        };
        let changed = update_sparse(
            &mut self.viewport_shrink,
            id,
            (factor != 1.0).then_some(factor),
        );
        if changed {
            self.mark_dirty(id, DirtyFlags::PAINT);
        }
        Ok(changed)
    }

    /// Reports a viewport's logical render target size before surface scaling and pixel rounding.
    pub fn viewport_target_size(&self, id: NodeId) -> Option<[f32; 2]> {
        let fitted = self.viewport_content_rect(id)?;
        let shrink = self.viewport_shrink.get(id).copied().unwrap_or(1.0);
        Some([fitted.width, fitted.height].map(|extent| (extent / shrink).min(f32::MAX)))
    }

    pub(crate) fn viewport_fit_rect(&self, id: NodeId, bounds: Rect) -> Option<Rect> {
        let NodeKind::Viewport { fit, .. } = self.kind(id)? else {
            return None;
        };
        Some(
            self.viewport_contents
                .get(id)
                .map_or(bounds, |&size| fit.fit_rect(bounds, size)),
        )
    }

    pub(crate) fn viewport_paint_rect(&self, id: NodeId, bounds: Rect) -> Option<Rect> {
        self.viewport_fit_rect(id, bounds)?.intersection(bounds)
    }

    /// Maps a node-local point (as supplied by `HitFilter`) to the viewport's texture UV.
    /// Returns `None` in letterbox bars and outside the visible viewport.
    pub fn viewport_point_to_uv(&self, id: NodeId, point: [f32; 2]) -> Option<[f32; 2]> {
        let NodeKind::Viewport { uv, .. } = self.kind(id)? else {
            return None;
        };
        let bounds = self.local_bounds(id)?;
        let bounds = Rect::new(0.0, 0.0, bounds.width, bounds.height);
        let (visible, uv) = self.viewport_paint_geometry(id, bounds, *uv)?;
        let visible = self.texture_hit_rect(id, visible);
        visible
            .contains(point[0], point[1])
            .then(|| viewport_uv(visible, uv, point))
    }

    pub(crate) fn viewport_paint_geometry(
        &self,
        id: NodeId,
        bounds: Rect,
        uv: UvRect,
    ) -> Option<(Rect, UvRect)> {
        let fitted = self.viewport_fit_rect(id, bounds)?;
        let visible = bounds.intersection(fitted)?;
        if visible == fitted {
            return Some((visible, uv));
        }
        let [u0, v0] = viewport_uv(fitted, uv, [visible.x, visible.y]);
        let [u1, v1] = viewport_uv(
            fitted,
            uv,
            [visible.x + visible.width, visible.y + visible.height],
        );
        Some((visible, UvRect { u0, v0, u1, v1 }))
    }

    /// Maps node-local hit coordinates to the sprite atlas UV using the painted fit and RTL direction.
    /// A nine-slice override supplies unrotated insets and their scale instead of the painted caps.
    pub fn sprite_point_to_uv(
        &self,
        id: NodeId,
        point: [f32; 2],
        texture_size: [f32; 2],
        nine_slice: Option<(NineSliceInsets, f32)>,
    ) -> Option<[f32; 2]> {
        let NodeKind::Sprite {
            texture,
            uv,
            nine_slice: retained,
        } = self.kind(id)?
        else {
            return None;
        };
        self.texture_for_paint(id, Some(*texture))?;
        let bounds = self.local_bounds(id)?;
        let bounds = Rect::new(0.0, 0.0, bounds.width, bounds.height);
        let fit = self.sprite_fit(id);
        let mirrored = crate::paint::mirror_rtl(self, id);
        let paint = TexturePaint {
            nine_slice: nine_slice
                .map(|(insets, inset_scale)| NineSliceInsets {
                    inset_scale,
                    ..insets
                })
                .or(*retained),
            nine_slice_style: self.nine_slice_style(id),
            radial_fill: self.sprite_radial_fill(id),
            ..Default::default()
        };
        if let Some(mut region) = self.resolved_atlas_region(id) {
            if nine_slice.is_some() {
                region.nine_slice = None;
            }
            let paint = TexturePaint {
                corners: self.styles.resolved_corners(id, self.layout.direction(id)),
                ..paint
            };
            return crate::paint::AtlasSpritePaint::new(region, bounds, fit, mirrored, paint)?
                .point_to_uv(self, id, point, texture_size);
        }
        map_sprite_local_to_uv(
            point,
            self.texture_hit_rect(id, bounds),
            *uv,
            fit,
            texture_size,
            paint,
            mirrored,
        )
    }

    fn texture_hit_rect(&self, id: NodeId, bounds: Rect) -> Rect {
        self.world_space(id)
            .and_then(|world| self.space_snap(id, world))
            .map_or(bounds, |snap| snap.rect(bounds))
    }

    pub(crate) fn texture_for_paint(
        &self,
        id: NodeId,
        direct: Option<TextureId>,
    ) -> Option<TextureId> {
        match self.texture_resource(id) {
            Some(resource) => resource.effective_texture(direct),
            None => direct.filter(|texture| texture.0 != 0),
        }
    }

    /// Changes a sprite's fit mode. Returns whether its paint changed.
    #[must_use]
    pub fn set_sprite_fit(&mut self, id: NodeId, fit: TextureFit) -> bool {
        if !matches!(self.kind(id), Some(NodeKind::Sprite { .. })) {
            return false;
        }
        let changed = update_sparse(
            &mut self.sprite_fits,
            id,
            (fit != TextureFit::Fill).then_some(fit),
        );
        if changed {
            self.mark_dirty(id, PAINT_HIT);
        }
        changed
    }

    /// Sets the middle-slice sampling modes without changing the authored insets.
    pub fn set_nine_slice_style(
        &mut self,
        id: NodeId,
        style: NineSliceStyle,
    ) -> Result<(), TreeError> {
        if !matches!(
            self.kind(id).ok_or(TreeError::MissingNode)?,
            NodeKind::Sprite { .. }
        ) {
            return Err(TreeError::NotSprite);
        }
        if update_sparse(
            &mut self.nine_slice_styles,
            id,
            (style != NineSliceStyle::default()).then_some(style),
        ) {
            self.mark_dirty(id, PAINT_HIT);
        }
        Ok(())
    }

    /// Sets the visible sweep for sprite painting and alpha hit testing.
    pub fn set_sprite_radial_fill(
        &mut self,
        id: NodeId,
        fill: Option<SpriteRadialFill>,
    ) -> Result<(), TreeError> {
        if !matches!(
            self.kind(id).ok_or(TreeError::MissingNode)?,
            NodeKind::Sprite { .. }
        ) {
            return Err(TreeError::NotSprite);
        }
        let fill = fill
            .map(SpriteRadialFill::sanitized)
            .filter(|fill| fill.amount < 1.0);
        if update_sparse(&mut self.sprite_radial_fills, id, fill) {
            self.mark_dirty(id, PAINT_HIT);
        }
        Ok(())
    }

    /// Filters the node's composited subtree in linear RGBA. Identity needs no isolated layer.
    pub fn set_color_matrix(
        &mut self,
        id: NodeId,
        matrix: Option<ColorMatrix>,
    ) -> Result<(), TreeError> {
        self.kind(id).ok_or(TreeError::MissingNode)?;
        if matrix.is_some_and(|matrix| !matrix.rows.iter().flatten().all(|value| value.is_finite()))
        {
            return Err(TreeError::InvalidColorMatrix);
        }
        let matrix = matrix.filter(|matrix| *matrix != ColorMatrix::IDENTITY);
        if update_sparse(&mut self.color_matrices, id, matrix) {
            self.mark_dirty(id, Dirty::PAINT);
        }
        Ok(())
    }

    /// Saturation of the blurred backdrop. One leaves its color unchanged.
    pub fn backdrop_saturation(&self, id: NodeId) -> f32 {
        self.backdrop_saturations.get(id).copied().unwrap_or(1.0)
    }

    /// Sets the saturation to apply to this node's backdrop blur.
    pub fn set_backdrop_saturation(
        &mut self,
        id: NodeId,
        saturation: f32,
    ) -> Result<(), TreeError> {
        self.kind(id).ok_or(TreeError::MissingNode)?;
        let saturation = if saturation.is_finite() {
            saturation.max(0.0)
        } else {
            1.0
        };
        if update_sparse(
            &mut self.backdrop_saturations,
            id,
            (saturation != 1.0).then_some(saturation),
        ) {
            self.mark_dirty(id, Dirty::PAINT);
        }
        Ok(())
    }

    pub(crate) fn spatial_changed(&mut self, id: NodeId, changed: bool) -> bool {
        if changed {
            self.request_placement_refresh(id);
            self.publish_spatial_change(id);
        }
        changed
    }

    pub(crate) fn publish_spatial_change(&mut self, id: NodeId) {
        self.invalidate_affines();
        self.mark_semantic_geometry(id);
        self.invalidate(id, PAINT_HIT, InvalidationCause::Transform);
    }
}

fn viewport_uv(bounds: Rect, uv: UvRect, [x, y]: [f32; 2]) -> [f32; 2] {
    [
        uv.u0 + (uv.u1 - uv.u0) * ((x - bounds.x) / bounds.width),
        uv.v0 + (uv.v1 - uv.v0) * ((y - bounds.y) / bounds.height),
    ]
}
