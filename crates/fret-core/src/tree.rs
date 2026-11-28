//! Structure-of-Arrays retained [`UiTree`] with `O(dirty)` invalidation tracking.

use std::{iter::successors, sync::Mutex};

use bitflags::bitflags;
use fret_render::{Color, Corners, MaterialId, NineSliceInsets, Rect, TextureId, UvRect};
use rustc_hash::FxHashSet;
use slotmap::{SecondaryMap, SlotMap, new_key_type};
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};
use thiserror::Error;

use crate::behaviors::{FocusState, LayerStack, MotionProperty, MotionState};
use crate::input::{
    ActionId, ChangeSource, EditPhase, InputState, UiAction, ValueEdit, WriteBinding,
};
use crate::layout::{
    AlignItems, AlignSelf, Direction, Display, EdgeInsets, FlexDirection, FlexWrap, GridTrack,
    JustifyContent, LayoutDirection, LayoutState, Length, Overflow, Position,
};
use crate::observe::{InvalidationCause, Observation, Semantics};
use crate::{
    paint::PaintScratch,
    text::TextStyle,
    value::{UiValue, update, update_str},
};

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

const STYLE_LAYOUT: DirtyFlags = DirtyFlags::STYLE
    .union(DirtyFlags::LAYOUT)
    .union(DirtyFlags::PAINT)
    .union(DirtyFlags::HIT);
const PAINT_HIT: DirtyFlags = DirtyFlags::PAINT.union(DirtyFlags::HIT);
const PAINT_A11Y: DirtyFlags = DirtyFlags::PAINT.union(DirtyFlags::A11Y);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PointerEvents {
    #[default]
    Auto,
    BoxNone,
    None,
}

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct PseudoState: u8 {
        const HOVERED       = 1 << 0;
        const ACTIVE        = 1 << 1;
        const FOCUSED       = 1 << 2;
        const FOCUS_VISIBLE = 1 << 3;
        const DISABLED      = 1 << 4;
        const DRAG_OVER     = 1 << 5;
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

impl NodeKind {
    /// Applies a property to a compatible primitive.
    pub fn apply_property(&mut self, name: &str, value: &UiValue) -> bool {
        self.update_property(name, value).is_some()
    }

    fn update_property(&mut self, name: &str, value: &UiValue) -> Option<bool> {
        Some(match (name, self, value) {
            ("value", Self::Text(text), UiValue::Str(value)) => update_str(text, value),
            ("value", Self::Text(text), value) => update(
                text,
                match value {
                    UiValue::I64(value) => format_smolstr!("{value}"),
                    UiValue::F64(value) => format_smolstr!("{value}"),
                    UiValue::Bool(value) => format_smolstr!("{value}"),
                    _ => SmolStr::default(),
                },
            ),
            (
                "texture",
                Self::Sprite { texture, .. } | Self::Viewport { texture, .. },
                UiValue::Texture(id),
            ) => update(texture, *id),
            ("uv", Self::Sprite { uv, .. }, UiValue::Vec4([u0, v0, u1, v1])) => update(
                uv,
                UvRect {
                    u0: *u0,
                    v0: *v0,
                    u1: *u1,
                    v1: *v1,
                },
            ),
            (
                "nine-slice",
                Self::Sprite { nine_slice, .. },
                UiValue::Vec4([left, top, right, bottom]),
            ) => update(
                nine_slice,
                Some(NineSliceInsets {
                    left: *left,
                    top: *top,
                    right: *right,
                    bottom: *bottom,
                }),
            ),
            ("interactive", Self::Viewport { interactive, .. }, UiValue::Bool(value)) => {
                update(interactive, *value)
            }
            ("material", kind, UiValue::I64(material)) => update(
                kind,
                Self::Custom {
                    material: MaterialId(u32::try_from(*material).ok()?),
                },
            ),
            _ => return None,
        })
    }
}

/// Style payload stored in the SoA style column. Lengths are in logical pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeStyle {
    pub width: Length,
    pub height: Length,
    pub direction: LayoutDirection,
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
    pub inset: EdgeInsets,
    pub padding: EdgeInsets,
    pub margin: EdgeInsets,
    pub gap: Length,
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
    pub tab_index: Option<i32>,
    pub pointer_events: PointerEvents,
    pub opacity: f32,
    pub z_index: i32,
}

impl NodeStyle {
    pub fn clips_children(&self) -> bool {
        self.clip_children || self.overflow != Overflow::Visible
    }

    fn paint_order_key(&self) -> (Display, i32, bool) {
        (self.display, self.z_index, self.clips_children())
    }

    /// Applies a named style property shared by declarative and runtime updates.
    pub fn apply_property(&mut self, name: &str, value: &UiValue) -> bool {
        self.update_property(name, value).is_some()
    }

    fn update_property(&mut self, name: &str, value: &UiValue) -> Option<DirtyFlags> {
        macro_rules! field {
            ($field:ident, $value:expr) => {
                field!($field, $value, STYLE_LAYOUT)
            };
            ($field:ident, $value:expr, $flags:expr) => {
                if update(&mut self.$field, $value) {
                    $flags
                } else {
                    DirtyFlags::empty()
                }
            };
        }
        Some(match (name, value) {
            ("width", _) => field!(width, value.length()?),
            ("height", _) => field!(height, value.length()?),
            ("gap", _) => field!(gap, value.length()?),
            ("background" | "bg", UiValue::Color(color)) => {
                field!(background, *color, DirtyFlags::PAINT)
            }
            ("border-color", UiValue::Color(color)) => {
                field!(border_color, *color, DirtyFlags::PAINT)
            }
            ("color" | "text-color", UiValue::Color(color)) => {
                field!(text_color, *color, DirtyFlags::PAINT)
            }
            ("tint", UiValue::Color(color)) => field!(tint, *color, DirtyFlags::PAINT),
            ("clip-children", UiValue::Bool(clip)) => field!(clip_children, *clip),
            ("focusable", UiValue::Bool(focusable)) => field!(focusable, *focusable, PAINT_A11Y),
            ("pointer-events", _) => field!(
                pointer_events,
                match value.as_str()? {
                    "auto" => PointerEvents::Auto,
                    "box-none" => PointerEvents::BoxNone,
                    "none" => PointerEvents::None,
                    _ => return None,
                },
                PAINT_HIT
            ),
            ("direction", _) => field!(
                direction,
                match value.as_str()? {
                    "ltr" => LayoutDirection::Ltr,
                    "rtl" => LayoutDirection::Rtl,
                    "inherit" => LayoutDirection::Inherit,
                    _ => return None,
                }
            ),
            ("position", _) => field!(
                position,
                match value.as_str()? {
                    "relative" => Position::Relative,
                    "absolute" => Position::Absolute,
                    _ => return None,
                }
            ),
            ("display", _) => field!(
                display,
                match value.as_str()? {
                    "none" => Display::None,
                    "flex" => Display::Flex,
                    "grid" => Display::Grid,
                    _ => return None,
                },
                DirtyFlags::ALL
            ),
            ("overflow", _) => field!(
                overflow,
                match value.as_str()? {
                    "visible" => Overflow::Visible,
                    "clip" => Overflow::Clip,
                    "hidden" => Overflow::Hidden,
                    "scroll" => Overflow::Scroll,
                    _ => return None,
                }
            ),
            ("flex-direction", _) => field!(
                flex_direction,
                match value.as_str()? {
                    "row" => FlexDirection::Row,
                    "column" => FlexDirection::Column,
                    "row-reverse" => FlexDirection::RowReverse,
                    "column-reverse" => FlexDirection::ColumnReverse,
                    _ => return None,
                }
            ),
            ("flex-wrap", _) => field!(
                flex_wrap,
                match value.as_str()? {
                    "wrap" => FlexWrap::Wrap,
                    "no-wrap" => FlexWrap::NoWrap,
                    "wrap-reverse" => FlexWrap::WrapReverse,
                    _ => return None,
                }
            ),
            ("align-items" | "align", _) => field!(
                align_items,
                match value.as_str()? {
                    "start" | "bottom-left" => AlignItems::START,
                    "center" => AlignItems::CENTER,
                    "end" => AlignItems::END,
                    "stretch" => AlignItems::STRETCH,
                    _ => return None,
                }
            ),
            ("justify-content", _) => field!(
                justify_content,
                match value.as_str()? {
                    "start" => JustifyContent::START,
                    "center" => JustifyContent::CENTER,
                    "end" => JustifyContent::END,
                    "space-between" => JustifyContent::SPACE_BETWEEN,
                    "space-around" => JustifyContent::SPACE_AROUND,
                    "space-evenly" => JustifyContent::SPACE_EVENLY,
                    _ => return None,
                }
            ),
            ("opacity", _) => field!(
                opacity,
                value.pixel_scalar()?.clamp(0.0, 1.0),
                DirtyFlags::PAINT
            ),
            ("border-width", _) => field!(border_width, value.pixel_scalar()?.max(0.0)),
            ("radius", _) => field!(
                corners,
                Corners::all(value.pixel_scalar()?.max(0.0)),
                DirtyFlags::PAINT
            ),
            ("shadow-blur", _) => field!(shadow_blur, value.pixel_scalar()?, DirtyFlags::PAINT),
            ("z-index", _) => field!(z_index, value.pixel_scalar()? as i32, PAINT_HIT),
            ("tab-index", UiValue::Null) => field!(tab_index, None, PAINT_A11Y),
            ("tab-index", _) => field!(tab_index, Some(value.pixel_scalar()? as i32), PAINT_A11Y),
            ("flex-grow", _) => field!(flex_grow, value.pixel_scalar()?),
            ("flex-shrink", _) => field!(flex_shrink, value.pixel_scalar()?),
            _ => {
                if self.update_edges(name, value)? {
                    STYLE_LAYOUT
                } else {
                    DirtyFlags::empty()
                }
            }
        })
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

impl Default for NodeStyle {
    fn default() -> Self {
        Self {
            width: Length::Auto,
            height: Length::Auto,
            direction: LayoutDirection::Inherit,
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
            inset: EdgeInsets::default(),
            padding: EdgeInsets::ZERO,
            margin: EdgeInsets::ZERO,
            gap: Length::Px(0.0),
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
            tab_index: None,
            pointer_events: PointerEvents::Auto,
            opacity: 1.0,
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
    #[error("children must be a permutation of the existing child list")]
    InvalidChildOrder,
    #[error("material parameters exceed 64 bytes")]
    MaterialParametersTooLarge,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MaterialParameters {
    pub bytes: [u8; 64],
    pub len: u8,
}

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
    dirty: SecondaryMap<NodeId, (DirtyFlags, usize)>,
    a11y_dirty: FxHashSet<NodeId>,
    event_actions: SecondaryMap<NodeId, SmallVec<[(SmolStr, ActionId); 2]>>,
    write_bindings: SecondaryMap<NodeId, SmallVec<[(SmolStr, WriteBinding); 1]>>,
    pseudo: SecondaryMap<NodeId, PseudoState>,
    pseudo_dirty: FxHashSet<NodeId>,
    editing: FxHashSet<NodeId>,
    finished_editing: FxHashSet<NodeId>,
    inherited_locale: FxHashSet<NodeId>,
    pub(crate) root_direction: Direction,
    pub(crate) root_locale: Option<SmolStr>,
    dirty_queue: Vec<NodeId>,
    pub(crate) focus: FocusState,
    pub(crate) layers: LayerStack,
    pub(crate) input: InputState,
    pub(crate) motion: MotionState,
    transforms: SecondaryMap<NodeId, Transform2d>,
    world_inv_affine: SecondaryMap<NodeId, Option<Affine2>>,
    scroll_offsets: SecondaryMap<NodeId, [f32; 2]>,
    viewport_contents: SecondaryMap<NodeId, [f32; 2]>,
    pub(crate) semantics: SecondaryMap<NodeId, Semantics>,
    pub(crate) observation: Option<Mutex<Observation>>,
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

    pub(crate) fn roots(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.links
            .iter()
            .filter_map(|(id, link)| link.parent.is_none().then_some(id))
    }

    pub fn spawn(&mut self, kind: NodeKind, style: NodeStyle) -> NodeId {
        let id = self.links.insert(NodeLinks::default());
        if matches!(kind, NodeKind::Text(_)) {
            self.inherited_locale.insert(id);
        }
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
                DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::A11Y,
            );
        }

        self.links[child].parent = Some(parent);
        self.links[parent].children.push(child);
        self.layout.append_child(parent, child);
        self.invalidate_paint_order();
        self.refresh_affines();
        self.mark_dirty(
            parent,
            DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::A11Y,
        );
        self.mark_dirty(child, DirtyFlags::ALL);
        Ok(())
    }

    pub fn remove_subtree(&mut self, id: NodeId) -> bool {
        if !self.links.contains_key(id) {
            return false;
        }
        self.invalidate_paint_order();
        self.recover_focus(id);
        if let Some(parent) = self.links[id].parent {
            if let Some(p_links) = self.links.get_mut(parent) {
                p_links.children.retain(|c| *c != id);
            }
            self.mark_dirty(
                parent,
                DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::A11Y,
            );
        }

        let mut stack: SmallVec<[NodeId; 16]> = smallvec::smallvec![id];
        while let Some(curr) = stack.pop() {
            self.close_layer(curr);
            self.remove_input_node(curr);
            self.remove_focus_node(curr);
            self.motion.remove(curr);
            self.transforms.remove(curr);
            self.world_inv_affine.remove(curr);
            self.scroll_offsets.remove(curr);
            self.viewport_contents.remove(curr);
            self.semantics.remove(curr);
            self.track_observation(|stats| stats.removed += 1);
            if let Some(links) = self.links.remove(curr) {
                stack.extend(links.children);
            }
            self.layout.remove(curr);
            self.kinds.remove(curr);
            self.styles.remove(curr);
            self.bounds.remove(curr);
            self.text_styles.remove(curr);
            self.material_parameters.remove(curr);
            if let Some((_, index)) = self
                .dirty
                .remove(curr)
                .filter(|(flags, _)| !flags.is_empty())
            {
                self.dirty_queue.swap_remove(index);
                if let Some(&moved) = self.dirty_queue.get(index) {
                    self.dirty[moved].1 = index;
                }
            }
            self.event_actions.remove(curr);
            self.write_bindings.remove(curr);
            self.pseudo.remove(curr);
            self.pseudo_dirty.remove(&curr);
            self.editing.remove(&curr);
            self.finished_editing.remove(&curr);
            self.inherited_locale.remove(&curr);
            self.a11y_dirty.remove(&curr);
            if self.focused() == Some(curr) {
                self.focus.id = None;
            }
        }
        self.refresh_affines();
        true
    }

    /// Sets the sibling order while keeping all nodes attached to their current parent.
    pub fn reorder_children(
        &mut self,
        parent: NodeId,
        children: &[NodeId],
    ) -> Result<(), TreeError> {
        let links = self.links.get(parent).ok_or(TreeError::MissingNode)?;
        if links.children.as_slice() == children {
            return Ok(());
        }
        let ids: FxHashSet<_> = children.iter().copied().collect();
        if ids.len() != children.len()
            || ids.len() != links.children.len()
            || !links.children.iter().all(|id| ids.contains(id))
        {
            return Err(TreeError::InvalidChildOrder);
        }
        let order = &mut self.links[parent].children;
        order.clear();
        order.extend_from_slice(children);
        self.layout.reorder_children(parent, children);
        self.invalidate_paint_order();
        self.mark_dirty(
            parent,
            DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::A11Y,
        );
        Ok(())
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
        self.set_kind(id, NodeKind::Text(text.into()))
    }

    pub fn set_kind(&mut self, id: NodeId, kind: NodeKind) -> Result<(), TreeError> {
        let current = self.kinds.get_mut(id).ok_or(TreeError::MissingNode)?;
        if *current == kind {
            return Ok(());
        }
        let was_text = matches!(current, NodeKind::Text(_));
        *current = kind;
        self.kind_changed(id, was_text);
        Ok(())
    }

    fn kind_changed(&mut self, id: NodeId, was_text: bool) {
        let is_text = matches!(self.kinds[id], NodeKind::Text(_));
        if was_text != is_text {
            self.track_inherited_locale(id);
        }
        if was_text && !is_text {
            self.set_text_editing(id, false);
        }
        let mut flags = PAINT_A11Y;
        if was_text || is_text {
            flags |= DirtyFlags::LAYOUT;
        }
        self.mark_dirty(id, flags);
    }

    pub fn is_text_editing(&self, id: NodeId) -> bool {
        self.editing.contains(&id)
    }

    pub fn set_text_editing(&mut self, id: NodeId, editing: bool) {
        if editing && matches!(self.kind(id), Some(NodeKind::Text(_))) {
            self.editing.insert(id);
        } else if self.editing.remove(&id) {
            self.finished_editing.insert(id);
            if self.focused() == Some(id) {
                self.clear_preedit();
                self.reset_key_chord();
            }
        }
    }

    /// Drains nodes whose value bindings may resume after an edit.
    pub fn drain_finished_text_edits(&mut self) -> impl Iterator<Item = NodeId> + '_ {
        self.finished_editing.drain()
    }

    pub fn root_direction(&self) -> Direction {
        self.root_direction
    }

    pub fn root_locale(&self) -> Option<&str> {
        self.root_locale.as_deref()
    }

    pub fn set_root_language(&mut self, direction: Direction, locale: Option<SmolStr>) {
        if self.root_direction != direction {
            self.root_direction = direction;
            let affected: SmallVec<[_; 4]> = self
                .layout
                .root_ids()
                .filter(|&id| self.styles[id].direction == LayoutDirection::Inherit)
                .collect();
            for id in affected {
                self.mark_dirty(id, DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::HIT);
            }
        }
        if self.root_locale != locale {
            self.root_locale = locale;
            let inherited = std::mem::take(&mut self.inherited_locale);
            for &id in &inherited {
                self.mark_dirty(id, DirtyFlags::LAYOUT | DirtyFlags::PAINT);
            }
            self.inherited_locale = inherited;
        }
    }

    fn track_inherited_locale(&mut self, id: NodeId) {
        if matches!(self.kind(id), Some(NodeKind::Text(_)))
            && self
                .text_style(id)
                .is_none_or(|style| style.locale.is_none())
        {
            self.inherited_locale.insert(id);
        } else {
            self.inherited_locale.remove(&id);
        }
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
            self.text_style_changed(id);
        }
        Ok(())
    }

    fn text_style_changed(&mut self, id: NodeId) {
        self.track_inherited_locale(id);
        self.mark_dirty(id, DirtyFlags::LAYOUT | DirtyFlags::PAINT);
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

    /// Compares the retained style to determine which subsystems need an update.
    pub fn set_style(&mut self, id: NodeId, mut style: NodeStyle) -> Result<(), TreeError> {
        let old = self.styles.get_mut(id).ok_or(TreeError::MissingNode)?;
        self.motion.retarget_style(id, old, &mut style);
        if *old == style {
            return Ok(());
        }
        let order_changed = old.paint_order_key() != style.paint_order_key();
        let mut flags = DirtyFlags::PAINT;
        if old.layout_changed(&style) {
            flags |= STYLE_LAYOUT;
        }
        if old.pointer_events != style.pointer_events || order_changed {
            flags |= DirtyFlags::HIT;
        }
        if old.display != style.display
            || old.focusable != style.focusable
            || old.tab_index != style.tab_index
        {
            flags |= DirtyFlags::A11Y;
        }
        *old = style;
        self.update_focus_candidate(id);
        if self.styles[id].display == Display::None {
            self.recover_focus(id);
        }
        if order_changed {
            self.invalidate_paint_order();
        }
        self.mark_dirty(id, flags);
        Ok(())
    }

    /// Applies a declarative property with exact invalidation and respects active text edits.
    pub fn apply_property(&mut self, id: NodeId, prop: &str, value: &UiValue) -> bool {
        if prop == "value" && self.is_text_editing(id) {
            return false;
        }
        let Some(kind) = self.kinds.get_mut(id) else {
            return false;
        };
        let was_text = matches!(kind, NodeKind::Text(_));
        if let Some(changed) = kind.update_property(prop, value) {
            if changed {
                self.kind_changed(id, was_text);
            }
            return changed;
        }
        if let Some(property) = MotionProperty::from_name(prop) {
            if property.spatial() {
                return self.apply_spatial_property(id, property, value);
            }
            if self.animate_property(id, property, value) {
                return true;
            }
        }
        let style = &mut self.styles[id];
        let previous_order = style.paint_order_key();
        if let Some(flags) = style.update_property(prop, value) {
            if flags.is_empty() {
                return false;
            }
            if previous_order != style.paint_order_key() {
                self.invalidate_paint_order();
            }
            self.update_focus_candidate(id);
            if self.styles[id].display == Display::None {
                self.recover_focus(id);
            }
            self.invalidate(id, flags, InvalidationCause::Property);
            return true;
        }
        if !was_text {
            return false;
        }
        let changed = if let Some(style) = self.text_styles.get_mut(id) {
            style.update_property(prop, value) == Some(true)
        } else {
            let mut style = TextStyle::default();
            let changed = style.update_property(prop, value) == Some(true);
            if changed {
                self.text_styles.insert(id, style);
            }
            changed
        };
        if changed {
            self.text_style_changed(id);
        }
        changed
    }

    pub fn style_mut(&mut self, id: NodeId) -> Option<&mut NodeStyle> {
        if self.styles.contains_key(id) {
            self.invalidate_paint_order();
            self.mark_dirty(id, DirtyFlags::ALL);
            self.include_focus_candidate(id);
            self.styles.get_mut(id)
        } else {
            None
        }
    }

    /// Updates the fill color with paint-only invalidation.
    pub fn set_background(&mut self, id: NodeId, background: Color) -> Result<(), TreeError> {
        if !self.styles.contains_key(id) {
            return Err(TreeError::MissingNode);
        }
        self.apply_property(id, "background", &UiValue::Color(background));
        Ok(())
    }

    pub fn set_bounds(&mut self, id: NodeId, rect: Rect) {
        if let Some(slot) = self.bounds.get_mut(id).filter(|slot| **slot != rect) {
            *slot = rect;
            if self.transforms.contains_key(id) {
                self.refresh_affines();
            }
        }
    }

    pub fn bounds(&self, id: NodeId) -> Option<Rect> {
        self.bounds.get(id).copied()
    }

    pub fn set_click_action(&mut self, id: NodeId, action: ActionId) {
        if self.links.contains_key(id) {
            let actions = self
                .event_actions
                .entry(id)
                .expect("live node")
                .or_default();
            if let Some((_, previous)) = actions.iter_mut().find(|(name, _)| name == "click") {
                *previous = action;
            } else {
                actions.push(("click".into(), action));
            }
        }
    }

    pub fn set_event_actions(&mut self, id: NodeId, actions: &[(SmolStr, ActionId)]) {
        if actions.is_empty() {
            self.event_actions.remove(id);
        } else if self.links.contains_key(id) {
            self.event_actions
                .insert(id, actions.iter().cloned().collect());
        }
    }

    pub fn trigger(&mut self, source: NodeId, event: &str, source_kind: ChangeSource) -> bool {
        let Some(action) = self.event_action(source, event) else {
            return false;
        };
        self.emit_action(UiAction::Trigger {
            source,
            action,
            source_kind,
        });
        true
    }

    pub(crate) fn event_action(&self, source: NodeId, event: &str) -> Option<ActionId> {
        self.event_actions
            .get(source)?
            .iter()
            .find_map(|(name, action)| (name == event).then_some(*action))
    }

    pub fn set_write_bindings(&mut self, id: NodeId, bindings: &[(SmolStr, WriteBinding)]) {
        if bindings.is_empty() {
            self.write_bindings.remove(id);
        } else if self.links.contains_key(id) {
            self.write_bindings
                .insert(id, bindings.iter().cloned().collect());
        }
    }

    /// Emits the tagged two-way update if the node has a writable binding for the property.
    pub fn edit_bound_value(&mut self, source: NodeId, property: &str, edit: ValueEdit) -> bool {
        let binding = self.write_bindings.get(source).and_then(|bindings| {
            bindings
                .iter()
                .find(|(name, _)| name == property)
                .map(|(_, binding)| *binding)
        });
        let Some(binding) = binding else { return false };
        if edit.phase != EditPhase::Cancel && binding.commit != edit.trigger {
            return false;
        }
        self.emit_action(UiAction::SetPath {
            source,
            path: binding.path,
            value: edit.value,
            phase: edit.phase,
            source_kind: edit.source_kind,
        });
        true
    }

    pub(crate) fn cancel_bound_edits(&mut self, id: NodeId, source_kind: ChangeSource) {
        if let Some(bindings) = self.write_bindings.get(id) {
            self.actions
                .extend(bindings.iter().map(|(_, binding)| UiAction::SetPath {
                    source: id,
                    path: binding.path,
                    value: UiValue::Null,
                    phase: EditPhase::Cancel,
                    source_kind,
                }));
        }
    }

    pub fn pseudo_state(&self, id: NodeId) -> PseudoState {
        self.pseudo.get(id).copied().unwrap_or_default()
    }

    pub fn set_pseudo_state(&mut self, id: NodeId, flag: PseudoState, enabled: bool) {
        if !self.links.contains_key(id) {
            return;
        }
        let previous = self.pseudo_state(id);
        let mut state = previous;
        state.set(flag, enabled);
        let changed = state ^ previous;
        if changed.is_empty() {
            return;
        }
        if state.is_empty() {
            self.pseudo.remove(id);
        } else {
            self.pseudo.insert(id, state);
        }
        self.pseudo_dirty.insert(id);
        let a11y = changed.intersects(PseudoState::DISABLED | PseudoState::FOCUSED);
        self.invalidate(
            id,
            if a11y { PAINT_A11Y } else { DirtyFlags::PAINT },
            InvalidationCause::Interaction,
        );
        if changed.contains(PseudoState::DISABLED) && state.contains(PseudoState::DISABLED) {
            self.recover_focus(id);
        }
    }

    pub fn drain_pseudo_dirty(
        &mut self,
        matches: impl FnMut(&NodeId) -> bool,
    ) -> impl Iterator<Item = NodeId> {
        self.pseudo_dirty.extract_if(matches)
    }

    pub fn mark_dirty(&mut self, id: NodeId, flags: DirtyFlags) {
        self.invalidate(id, flags, InvalidationCause::Mutation);
    }

    pub(crate) fn invalidate(&mut self, id: NodeId, flags: DirtyFlags, cause: InvalidationCause) {
        if !flags.is_empty()
            && let Some((entry, index)) = self.dirty.get_mut(id)
        {
            if entry.is_empty() {
                *index = self.dirty_queue.len();
                self.dirty_queue.push(id);
            }
            entry.insert(flags);
            if flags.contains(DirtyFlags::A11Y) {
                self.a11y_dirty.insert(id);
            }
            self.layout.invalidate(id, flags);
            self.observe_invalidation(id, flags, cause);
        }
    }

    pub fn dirty_flags(&self, id: NodeId) -> DirtyFlags {
        self.dirty
            .get(id)
            .map_or(DirtyFlags::empty(), |entry| entry.0)
    }

    pub fn dirty_nodes(&self) -> &[NodeId] {
        &self.dirty_queue
    }

    /// Clears the pending dirty set after layout/paint synchronization without freeing capacity.
    /// Queued layout invalidations are retained until the layout pass consumes them.
    pub fn clear_dirty(&mut self) {
        for &id in &self.dirty_queue {
            self.dirty[id].0 = DirtyFlags::empty();
        }
        self.dirty_queue.clear();
    }

    pub fn a11y_dirty(&self) -> &FxHashSet<NodeId> {
        &self.a11y_dirty
    }

    pub fn clear_a11y_dirty(&mut self) {
        self.a11y_dirty.clear();
    }

    pub fn emit_action(&mut self, action: UiAction) {
        self.actions.push(action);
    }

    pub fn drain_actions(&mut self) -> std::vec::Drain<'_, UiAction> {
        self.actions.drain(..)
    }

    pub(crate) fn invalidate_paint_order(&mut self) {
        self.paint_scratch
            .get_mut()
            .expect("paint scratch lock poisoned")
            .invalidate_order();
    }
}

/// A paint-only transform around a normalized origin within the node's layout rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform2d {
    pub translate: [f32; 2],
    pub scale: [f32; 2],
    /// Clockwise radians in the logical Y-down plane.
    pub rotation: f32,
    pub origin: [f32; 2],
}

impl Default for Transform2d {
    fn default() -> Self {
        Self {
            translate: [0.0; 2],
            scale: [1.0; 2],
            rotation: 0.0,
            origin: [0.5; 2],
        }
    }
}

impl Transform2d {
    pub(crate) fn affine(self, bounds: Rect) -> Affine2 {
        let (s, c) = self.rotation.sin_cos();
        let [sx, sy] = self.scale;
        let [tx, ty] = self.translate;
        let pivot = [
            bounds.x + bounds.width * self.origin[0],
            bounds.y + bounds.height * self.origin[1],
        ];
        let mut affine = Affine2([[c * sx, s * sx], [-s * sy, c * sy], [0.0; 2]]);
        let [x, y] = affine.point(pivot);
        affine.0[2] = [pivot[0] - x + tx, pivot[1] - y + ty];
        affine
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Affine2([[f32; 2]; 3]);

impl Affine2 {
    pub const IDENTITY: Self = Self([[1.0, 0.0], [0.0, 1.0], [0.0; 2]]);

    pub fn translation(offset: [f32; 2]) -> Self {
        Self([Self::IDENTITY.0[0], Self::IDENTITY.0[1], offset])
    }

    pub fn point(self, [x, y]: [f32; 2]) -> [f32; 2] {
        let [[a, b], [c, d], [e, f]] = self.0;
        [a * x + c * y + e, b * x + d * y + f]
    }

    pub fn compose(self, rhs: Self) -> Self {
        let [[a, b], [c, d], _] = self.0;
        let [x, y, t] = rhs.0;
        let vector = |[x, y]: [f32; 2]| [a * x + c * y, b * x + d * y];
        Self([vector(x), vector(y), self.point(t)])
    }

    pub fn inverse(self) -> Option<Self> {
        let [[a, b], [c, d], t] = self.0;
        let det = (a * d - b * c).recip();
        if !det.is_finite() {
            return None;
        }
        let mut inverse = Self([[d * det, -b * det], [-c * det, a * det], [0.0; 2]]);
        inverse.0[2] = inverse.point(t.map(|f| -f));
        inverse
            .0
            .iter()
            .flatten()
            .all(|v| v.is_finite())
            .then_some(inverse)
    }

    pub fn bounds(self, r: Rect) -> Rect {
        let points = [
            [r.x, r.y],
            [r.x + r.width, r.y],
            [r.x, r.y + r.height],
            [r.x + r.width, r.y + r.height],
        ];
        let points = points.map(|p| self.point(p));
        let [lo_x, lo_y] = points
            .into_iter()
            .reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1])])
            .unwrap_or_default();
        let [hi_x, hi_y] = points
            .into_iter()
            .reduce(|a, b| [a[0].max(b[0]), a[1].max(b[1])])
            .unwrap_or_default();
        Rect::new(lo_x, lo_y, hi_x - lo_x, hi_y - lo_y)
    }

    pub fn matrix(self) -> [[f32; 4]; 4] {
        let [[a, b], [c, d], [e, f]] = self.0;
        [
            [a, b, 0.0, 0.0],
            [c, d, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [e, f, 0.0, 1.0],
        ]
    }
}

impl UiTree {
    pub fn transform(&self, id: NodeId) -> Option<Transform2d> {
        self.transforms.get(id).copied()
    }

    pub fn set_transform(
        &mut self,
        id: NodeId,
        mut transform: Transform2d,
    ) -> Result<bool, TreeError> {
        if self.kind(id).is_none() {
            return Err(TreeError::MissingNode);
        }
        let old = self.transform(id).unwrap_or_default();
        self.motion.retarget_transform(id, old, &mut transform);
        Ok(self.write_transform(id, transform))
    }

    pub(crate) fn write_transform(&mut self, id: NodeId, transform: Transform2d) -> bool {
        if transform == self.transform(id).unwrap_or_default()
            || ![
                transform.translate,
                transform.scale,
                transform.origin,
                [transform.rotation; 2],
            ]
            .iter()
            .flatten()
            .all(|v| v.is_finite())
        {
            return false;
        }
        if transform == Transform2d::default() {
            self.transforms.remove(id);
            self.world_inv_affine.remove(id);
        } else {
            self.transforms.insert(id, transform);
        }
        self.refresh_affines();
        self.invalidate(id, PAINT_HIT, InvalidationCause::Transform);
        true
    }

    pub(crate) fn refresh_affines(&mut self) {
        for (id, transform) in &self.transforms {
            let mut affine = transform.affine(self.bounds[id]);
            for parent in successors(self.route_parent(id), |&node| self.route_parent(node)) {
                let offset = self.scroll_offset(parent).map(|v| -v);
                affine = Affine2::translation(offset).compose(affine);
                if let Some(transform) = self.transform(parent) {
                    affine = transform.affine(self.bounds[parent]).compose(affine);
                }
            }
            self.world_inv_affine.insert(id, affine.inverse());
        }
    }

    pub(crate) fn world_inverse(&self, id: NodeId, parent: Affine2) -> Option<Affine2> {
        self.world_inv_affine
            .get(id)
            .copied()
            .unwrap_or(Some(parent))
    }

    pub(crate) fn node_inverse(&self, id: NodeId) -> Option<Affine2> {
        let mut shift = [0.0; 2];
        for node in successors(Some(id), |&node| self.route_parent(node)) {
            if node != id {
                let [dx, dy] = self.scroll_offset(node);
                shift[0] += dx;
                shift[1] += dy;
            }
            if let Some(&inverse) = self.world_inv_affine.get(node) {
                return Some(Affine2::translation(shift).compose(inverse?));
            }
        }
        Some(Affine2::translation(shift))
    }

    pub fn visual_bounds(&self, id: NodeId) -> Option<Rect> {
        Some(self.node_inverse(id)?.inverse()?.bounds(self.bounds(id)?))
    }

    pub(crate) fn center(&self, id: NodeId) -> [f32; 2] {
        let r = self.visual_bounds(id).unwrap_or_default();
        [r.x + r.width * 0.5, r.y + r.height * 0.5]
    }

    pub(crate) fn has_visual_transforms(&self) -> bool {
        !self.transforms.is_empty() || !self.scroll_offsets.is_empty()
    }

    pub fn scroll_offset(&self, id: NodeId) -> [f32; 2] {
        self.scroll_offsets.get(id).copied().unwrap_or_default()
    }

    pub(crate) fn scroll_by(&mut self, id: NodeId, delta: [f32; 2], reveal: bool) -> bool {
        let Some(bounds) = self.bounds(id) else {
            return false;
        };
        let [x, y] = self.scroll_offset(id);
        let limit = self.layout.scroll_limit(id, bounds).unwrap_or_else(|| {
            if reveal {
                [x + delta[0], y + delta[1]]
            } else {
                [x, y]
            }
        });
        let sum = [x + delta[0], y + delta[1]];
        let offset = std::array::from_fn(|i| sum[i].max(limit[i].min(0.0)).min(limit[i].max(0.0)));
        if [x, y] == offset {
            return false;
        }
        if offset == [0.0; 2] {
            self.scroll_offsets.remove(id);
        } else {
            self.scroll_offsets.insert(id, offset);
        }
        self.refresh_affines();
        self.invalidate(id, PAINT_HIT, InvalidationCause::Transform);
        true
    }

    /// Uses this aspect ratio to fit both the viewport image and its interactive region.
    pub fn set_viewport_content_size(&mut self, id: NodeId, size: Option<[f32; 2]>) {
        if !matches!(self.kind(id), Some(NodeKind::Viewport { .. })) {
            return;
        }
        let size = size.filter(|v| v.iter().all(|v| v.is_finite() && *v > 0.0));
        if self.viewport_contents.get(id).copied() == size {
            return;
        }
        if let Some(size) = size {
            self.viewport_contents.insert(id, size);
        } else {
            self.viewport_contents.remove(id);
        }
        self.mark_dirty(id, PAINT_HIT);
    }

    pub(crate) fn viewport_content_rect(&self, id: NodeId) -> Rect {
        let bounds = self.bounds[id];
        let Some(&[w, h]) = self.viewport_contents.get(id) else {
            return bounds;
        };
        let scale = (bounds.width / w).min(bounds.height / h);
        let [width, height] = [w * scale, h * scale];
        Rect::new(
            bounds.x + (bounds.width - width) * 0.5,
            bounds.y + (bounds.height - height) * 0.5,
            width,
            height,
        )
    }
}
