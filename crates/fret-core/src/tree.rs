//! Structure-of-Arrays retained [`UiTree`] with `O(dirty)` invalidation tracking.

use std::sync::Mutex;

use bitflags::bitflags;
use fret_render::{Color, Corners, MaterialId, NineSliceInsets, Rect, TextureId, UvRect};
use rustc_hash::FxHashSet;
use slotmap::{SecondaryMap, SlotMap, new_key_type};
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};
use thiserror::Error;

use crate::input::{ActionId, ChangeSource, EditPhase, UiAction, UiValue, ValueEdit, WriteBinding};
use crate::layout::{
    AlignItems, AlignSelf, Direction, Display, EdgeInsets, FlexDirection, FlexWrap, GridTrack,
    JustifyContent, LayoutDirection, LayoutState, Length, Overflow, Position,
};
use crate::{paint::PaintScratch, text::TextStyle};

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
        match (name, &mut *self, value) {
            ("value", NodeKind::Text(text), _) => {
                *text = match value {
                    UiValue::Str(value) => SmolStr::new(value),
                    UiValue::I64(value) => format_smolstr!("{value}"),
                    UiValue::F64(value) => format_smolstr!("{value}"),
                    UiValue::Bool(value) => format_smolstr!("{value}"),
                    _ => SmolStr::default(),
                };
            }
            (
                "texture",
                NodeKind::Sprite { texture, .. } | NodeKind::Viewport { texture, .. },
                UiValue::Texture(id),
            ) => *texture = *id,
            ("uv", NodeKind::Sprite { uv, .. }, UiValue::Vec4([u0, v0, u1, v1])) => {
                *uv = UvRect {
                    u0: *u0,
                    v0: *v0,
                    u1: *u1,
                    v1: *v1,
                }
            }
            (
                "nine-slice",
                NodeKind::Sprite { nine_slice, .. },
                UiValue::Vec4([left, top, right, bottom]),
            ) => {
                *nine_slice = Some(NineSliceInsets {
                    left: *left,
                    top: *top,
                    right: *right,
                    bottom: *bottom,
                })
            }
            ("interactive", NodeKind::Viewport { interactive, .. }, UiValue::Bool(value)) => {
                *interactive = *value
            }
            ("material", _, UiValue::I64(material)) if u32::try_from(*material).is_ok() => {
                *self = NodeKind::Custom {
                    material: MaterialId(*material as u32),
                }
            }
            _ => return false,
        }
        true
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
    /// Applies a named style property shared by declarative and runtime updates.
    pub fn apply_property(&mut self, name: &str, original: &UiValue) -> bool {
        if let Some(value) = original.length() {
            match name {
                "width" => self.width = value,
                "height" => self.height = value,
                "gap" => self.gap = value,
                name => {
                    let (edges, side) = if let Some(side) = name.strip_prefix("padding") {
                        (&mut self.padding, side)
                    } else if let Some(side) = name.strip_prefix("margin") {
                        (&mut self.margin, side)
                    } else if let Some(side) = name.strip_prefix("inset") {
                        (&mut self.inset, side)
                    } else {
                        return self.apply_non_length(name, original);
                    };
                    match side {
                        "" => *edges = EdgeInsets::all(value),
                        "-start" => edges.start = value,
                        "-end" => edges.end = value,
                        "-top" => edges.top = value,
                        "-bottom" => edges.bottom = value,
                        "-left" => edges.left = Some(value),
                        "-right" => edges.right = Some(value),
                        _ => return false,
                    }
                }
            }
            return true;
        }
        self.apply_non_length(name, original)
    }

    fn apply_non_length(&mut self, name: &str, value: &UiValue) -> bool {
        match (name, value) {
            ("background", UiValue::Color(color)) => self.background = *color,
            ("border-color", UiValue::Color(color)) => self.border_color = *color,
            ("color" | "text-color", UiValue::Color(color)) => self.text_color = *color,
            ("tint", UiValue::Color(color)) => self.tint = *color,
            ("clip-children", UiValue::Bool(clip)) => self.clip_children = *clip,
            ("focusable", UiValue::Bool(focusable)) => self.focusable = *focusable,
            ("pointer-events", _) => {
                self.pointer_events = match value.as_str().unwrap_or_default() {
                    "auto" => PointerEvents::Auto,
                    "box-none" => PointerEvents::BoxNone,
                    "none" => PointerEvents::None,
                    _ => return false,
                }
            }
            ("direction", _) => {
                self.direction = match value.as_str().unwrap_or_default() {
                    "ltr" => LayoutDirection::Ltr,
                    "rtl" => LayoutDirection::Rtl,
                    "inherit" => LayoutDirection::Inherit,
                    _ => return false,
                }
            }
            ("position", _) => {
                self.position = match value.as_str().unwrap_or_default() {
                    "relative" => Position::Relative,
                    "absolute" => Position::Absolute,
                    _ => return false,
                }
            }
            ("display", _) => {
                self.display = match value.as_str().unwrap_or_default() {
                    "none" => Display::None,
                    "flex" => Display::Flex,
                    "grid" => Display::Grid,
                    _ => return false,
                }
            }
            ("overflow", _) => {
                self.overflow = match value.as_str().unwrap_or_default() {
                    "visible" => Overflow::Visible,
                    "clip" => Overflow::Clip,
                    "hidden" => Overflow::Hidden,
                    "scroll" => Overflow::Scroll,
                    _ => return false,
                }
            }
            ("flex-direction", _) => {
                self.flex_direction = match value.as_str().unwrap_or_default() {
                    "row" => FlexDirection::Row,
                    "column" => FlexDirection::Column,
                    "row-reverse" => FlexDirection::RowReverse,
                    "column-reverse" => FlexDirection::ColumnReverse,
                    _ => return false,
                }
            }
            ("flex-wrap", _) => {
                self.flex_wrap = match value.as_str().unwrap_or_default() {
                    "wrap" => FlexWrap::Wrap,
                    "no-wrap" => FlexWrap::NoWrap,
                    "wrap-reverse" => FlexWrap::WrapReverse,
                    _ => return false,
                }
            }
            ("align-items" | "align", _) => {
                self.align_items = match value.as_str().unwrap_or_default() {
                    "start" | "bottom-left" => AlignItems::START,
                    "center" => AlignItems::CENTER,
                    "end" => AlignItems::END,
                    "stretch" => AlignItems::STRETCH,
                    _ => return false,
                }
            }
            ("justify-content", _) => {
                self.justify_content = match value.as_str().unwrap_or_default() {
                    "start" => JustifyContent::START,
                    "center" => JustifyContent::CENTER,
                    "end" => JustifyContent::END,
                    "space-between" => JustifyContent::SPACE_BETWEEN,
                    "space-around" => JustifyContent::SPACE_AROUND,
                    "space-evenly" => JustifyContent::SPACE_EVENLY,
                    _ => return false,
                }
            }
            _ => {
                let Some(scalar) = value.pixel_scalar() else {
                    return false;
                };
                match name {
                    "opacity" => self.opacity = scalar.clamp(0.0, 1.0),
                    "border-width" => self.border_width = scalar.max(0.0),
                    "radius" => self.corners = Corners::all(scalar.max(0.0)),
                    "shadow-blur" => self.shadow_blur = scalar,
                    "z-index" => self.z_index = scalar as i32,
                    "tab-index" => self.tab_index = Some(scalar as i32),
                    "flex-grow" => self.flex_grow = scalar,
                    "flex-shrink" => self.flex_shrink = scalar,
                    _ => return false,
                }
            }
        }
        true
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
            padding: EdgeInsets::all(Length::Px(0.0)),
            margin: EdgeInsets::all(Length::Px(0.0)),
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

/// Structure-of-Arrays retained UI tree with `O(dirty)` invalidation tracking.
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
    dirty: SecondaryMap<NodeId, DirtyFlags>,
    a11y_dirty: FxHashSet<NodeId>,
    event_actions: SecondaryMap<NodeId, SmallVec<[(SmolStr, ActionId); 2]>>,
    write_bindings: SecondaryMap<NodeId, SmallVec<[(SmolStr, WriteBinding); 1]>>,
    pseudo: SecondaryMap<NodeId, PseudoState>,
    editing: FxHashSet<NodeId>,
    finished_editing: SmallVec<[NodeId; 1]>,
    inherited_locale: FxHashSet<NodeId>,
    pub(crate) root_direction: Direction,
    pub(crate) root_locale: Option<SmolStr>,
    dirty_queue: Vec<NodeId>,
    dirty_set: FxHashSet<NodeId>,
    focused: Option<NodeId>,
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

    pub fn spawn(&mut self, kind: NodeKind, style: NodeStyle) -> NodeId {
        let id = self.links.insert(NodeLinks::default());
        if matches!(kind, NodeKind::Text(_)) {
            self.inherited_locale.insert(id);
        }
        self.kinds.insert(id, kind);
        self.styles.insert(id, style);
        self.bounds.insert(id, Rect::default());
        self.layout.spawn(id);
        self.dirty.insert(id, DirtyFlags::empty());
        self.mark_dirty(id, DirtyFlags::ALL);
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
        if let Some(parent) = self.links[id].parent {
            if let Some(p_links) = self.links.get_mut(parent) {
                p_links.children.retain(|c| *c != id);
            }
            self.mark_dirty(
                parent,
                DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::A11Y,
            );
        }

        let mut stack = vec![id];
        while let Some(curr) = stack.pop() {
            if let Some(links) = self.links.remove(curr) {
                stack.extend(links.children);
            }
            self.layout.remove(curr);
            self.kinds.remove(curr);
            self.styles.remove(curr);
            self.bounds.remove(curr);
            self.text_styles.remove(curr);
            self.material_parameters.remove(curr);
            self.dirty.remove(curr);
            self.event_actions.remove(curr);
            self.write_bindings.remove(curr);
            self.pseudo.remove(curr);
            self.editing.remove(&curr);
            self.inherited_locale.remove(&curr);
            self.a11y_dirty.remove(&curr);
            self.dirty_set.remove(&curr);
            if self.focused == Some(curr) {
                self.focused = None;
            }
        }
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
        let is_text = matches!(kind, NodeKind::Text(_));
        *current = kind;
        if was_text != is_text {
            self.track_inherited_locale(id);
        }
        let mut flags = DirtyFlags::PAINT | DirtyFlags::A11Y;
        if was_text || is_text {
            flags |= DirtyFlags::LAYOUT;
        }
        self.mark_dirty(id, flags);
        Ok(())
    }

    pub fn is_text_editing(&self, id: NodeId) -> bool {
        self.editing.contains(&id)
    }

    pub fn set_text_editing(&mut self, id: NodeId, editing: bool) {
        if editing && matches!(self.kind(id), Some(NodeKind::Text(_))) {
            self.editing.insert(id);
        } else if self.editing.remove(&id) && !self.finished_editing.contains(&id) {
            self.finished_editing.push(id);
        }
    }

    /// Drains nodes whose value bindings may resume after an edit.
    pub fn drain_finished_text_edits(&mut self) -> impl Iterator<Item = NodeId> + '_ {
        self.finished_editing.drain(..)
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
            self.track_inherited_locale(id);
            self.mark_dirty(id, DirtyFlags::LAYOUT | DirtyFlags::PAINT);
        }
        Ok(())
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
    pub fn set_style(&mut self, id: NodeId, style: NodeStyle) -> Result<(), TreeError> {
        let old = self.styles.get_mut(id).ok_or(TreeError::MissingNode)?;
        if *old == style {
            return Ok(());
        }
        let order_changed = old.display != style.display
            || old.z_index != style.z_index
            || old.clip_children != style.clip_children;
        let mut flags = DirtyFlags::PAINT;
        if old.layout_changed(&style) {
            flags |= DirtyFlags::STYLE | DirtyFlags::LAYOUT | DirtyFlags::HIT;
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
        if order_changed {
            self.invalidate_paint_order();
        }
        self.mark_dirty(id, flags);
        Ok(())
    }

    /// Applies a declarative property with exact invalidation and respects active text edits.
    pub fn apply_property(&mut self, id: NodeId, prop: &str, value: &UiValue) -> bool {
        let Some(kind) = self.kind(id) else {
            return false;
        };
        if prop == "value" && self.is_text_editing(id) {
            return false;
        }
        let mut next_kind = kind.clone();
        if next_kind.apply_property(prop, value) && *kind != next_kind {
            return self.set_kind(id, next_kind).is_ok();
        }
        let Some(style) = self.style(id) else {
            return false;
        };
        let mut next_style = style.clone();
        if next_style.apply_property(prop, value) && *style != next_style {
            return self.set_style(id, next_style).is_ok();
        }
        if matches!(kind, NodeKind::Text(_)) {
            let style = self.text_style(id);
            let mut next = style.cloned().unwrap_or_default();
            if next.apply_property(prop, value) && style != Some(&next) {
                return self.set_text_style(id, next).is_ok();
            }
        }
        false
    }

    pub fn style_mut(&mut self, id: NodeId) -> Option<&mut NodeStyle> {
        if self.styles.contains_key(id) {
            self.invalidate_paint_order();
            self.mark_dirty(
                id,
                DirtyFlags::STYLE | DirtyFlags::LAYOUT | DirtyFlags::PAINT,
            );
            self.styles.get_mut(id)
        } else {
            None
        }
    }

    /// Updates the fill color with paint-only invalidation.
    pub fn set_background(&mut self, id: NodeId, background: Color) -> Result<(), TreeError> {
        let style = self.styles.get_mut(id).ok_or(TreeError::MissingNode)?;
        if style.background != background {
            style.background = background;
            self.mark_dirty(id, DirtyFlags::PAINT);
        }
        Ok(())
    }

    pub fn set_bounds(&mut self, id: NodeId, rect: Rect) {
        if let Some(slot) = self.bounds.get_mut(id) {
            *slot = rect;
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
        let action = self.event_actions.get(source).and_then(|actions| {
            actions
                .iter()
                .find(|(name, _)| name == event)
                .map(|(_, action)| *action)
        });
        if let Some(action) = action {
            self.emit_action(UiAction::Trigger {
                source,
                action,
                source_kind,
            });
        }
        action.is_some()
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

    pub fn pseudo_state(&self, id: NodeId) -> PseudoState {
        self.pseudo.get(id).copied().unwrap_or_default()
    }

    pub fn set_pseudo_state(&mut self, id: NodeId, flag: PseudoState, enabled: bool) {
        if !self.links.contains_key(id) {
            return;
        }
        let mut state = self.pseudo_state(id);
        let previous = state;
        state.set(flag, enabled);
        if state != previous {
            if state.is_empty() {
                self.pseudo.remove(id);
            } else {
                self.pseudo.insert(id, state);
            }
            let a11y = flag.intersects(PseudoState::DISABLED | PseudoState::FOCUSED);
            self.mark_dirty(
                id,
                DirtyFlags::PAINT
                    | if a11y {
                        DirtyFlags::A11Y
                    } else {
                        DirtyFlags::empty()
                    },
            );
        }
    }

    pub fn mark_dirty(&mut self, id: NodeId, flags: DirtyFlags) {
        if let Some(entry) = self.dirty.get_mut(id) {
            entry.insert(flags);
            if flags.contains(DirtyFlags::A11Y) {
                self.a11y_dirty.insert(id);
            }
            self.layout.invalidate(id, flags);
            self.record_dirty(id);
        }
    }

    pub fn dirty_flags(&self, id: NodeId) -> DirtyFlags {
        self.dirty.get(id).copied().unwrap_or(DirtyFlags::empty())
    }

    pub fn dirty_nodes(&self) -> &[NodeId] {
        &self.dirty_queue
    }

    /// Clears the pending dirty set after layout/paint synchronization without freeing capacity.
    /// Queued layout invalidations are retained until the layout pass consumes them.
    pub fn clear_dirty(&mut self) {
        for &id in &self.dirty_queue {
            if let Some(flags) = self.dirty.get_mut(id) {
                *flags = DirtyFlags::empty();
            }
        }
        self.dirty_queue.clear();
        self.dirty_set.clear();
    }

    pub fn a11y_dirty(&self) -> &FxHashSet<NodeId> {
        &self.a11y_dirty
    }

    pub fn clear_a11y_dirty(&mut self) {
        self.a11y_dirty.clear();
    }

    pub fn focused(&self) -> Option<NodeId> {
        self.focused
    }

    pub fn set_focus(&mut self, id: Option<NodeId>) {
        if let Some(node) = id
            && !self.links.contains_key(node)
        {
            return;
        }
        if self.focused == id {
            return;
        }
        if let Some(old) = self.focused {
            self.set_pseudo_state(
                old,
                PseudoState::FOCUSED | PseudoState::FOCUS_VISIBLE,
                false,
            );
        }
        self.focused = id;
        if let Some(id) = id {
            self.set_pseudo_state(id, PseudoState::FOCUSED, true);
        }
    }

    pub fn emit_action(&mut self, action: UiAction) {
        self.actions.push(action);
    }

    pub fn drain_actions(&mut self) -> std::vec::Drain<'_, UiAction> {
        self.actions.drain(..)
    }

    /// Hit-tests computed bounds (deepest matching child wins).
    pub fn hit_test(&self, root: NodeId, x: f32, y: f32) -> Option<NodeId> {
        let style = self.styles.get(root)?;
        if style.display == Display::None || style.pointer_events == PointerEvents::None {
            return None;
        }
        let inside = self.bounds.get(root)?.contains(x, y);
        if !inside && (style.clip_children || style.overflow != Overflow::Visible) {
            return None;
        }
        let mut top = None;
        for &child in self.children(root).iter().rev() {
            let z = self.styles[child].z_index;
            if top.is_none_or(|(best_z, _)| z > best_z)
                && let Some(hit) = self.hit_test(child, x, y)
            {
                top = Some((z, hit));
            }
        }
        top.map(|(_, hit)| hit)
            .or_else(|| (inside && style.pointer_events == PointerEvents::Auto).then_some(root))
    }

    /// Dispatches a click at `(x, y)` and enqueues the target node's bound [`ActionId`], if any.
    pub fn dispatch_click(&mut self, root: NodeId, x: f32, y: f32) -> Option<NodeId> {
        let target = self.hit_test(root, x, y)?;
        if self.pseudo_state(target).contains(PseudoState::DISABLED) {
            return Some(target);
        }
        let mut cursor = Some(target);
        while let Some(source) = cursor {
            if self.styles[source].focusable
                || self.styles[source]
                    .tab_index
                    .is_some_and(|index| index >= 0)
            {
                self.set_focus(Some(source));
            }
            if self.trigger(source, "click", ChangeSource::Mouse) || source == root {
                break;
            }
            cursor = self.parent(source);
        }
        Some(target)
    }

    fn record_dirty(&mut self, id: NodeId) {
        if self.dirty_set.insert(id) {
            self.dirty_queue.push(id);
        }
    }

    fn invalidate_paint_order(&mut self) {
        self.paint_scratch
            .get_mut()
            .expect("paint scratch lock poisoned")
            .invalidate_order();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_events_respect_unclipped_overflow_and_structure_dirties_a11y() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let child = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.set_bounds(root, Rect::new(0.0, 0.0, 10.0, 10.0));
        tree.set_bounds(child, Rect::new(12.0, 0.0, 10.0, 10.0));
        tree.clear_a11y_dirty();
        tree.append_child(root, child).unwrap();
        assert_eq!(tree.hit_test(root, 15.0, 5.0), Some(child));
        tree.clear_dirty();
        assert!(tree.a11y_dirty().contains(&root));
        let mut style = tree.style(root).unwrap().clone();
        style.pointer_events = PointerEvents::BoxNone;
        tree.set_style(root, style.clone()).unwrap();
        assert_eq!(tree.hit_test(root, 2.0, 5.0), None);
        assert_eq!(tree.hit_test(root, 15.0, 5.0), Some(child));
        style.pointer_events = PointerEvents::None;
        tree.set_style(root, style.clone()).unwrap();
        assert_eq!(tree.hit_test(root, 15.0, 5.0), None);
        style.pointer_events = PointerEvents::Auto;
        style.clip_children = true;
        tree.set_style(root, style).unwrap();
        assert_eq!(tree.hit_test(root, 15.0, 5.0), None);
        tree.clear_a11y_dirty();
        assert!(tree.remove_subtree(child));
        assert!(tree.a11y_dirty().contains(&root));
    }

    #[test]
    fn dirty_invalidation_stays_local_to_mutated_node() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let label_a = tree.spawn(NodeKind::Text("A".into()), NodeStyle::default());
        let label_b = tree.spawn(NodeKind::Text("B".into()), NodeStyle::default());
        tree.append_child(root, label_a).unwrap();
        tree.append_child(root, label_b).unwrap();
        tree.clear_dirty();

        assert!(tree.dirty_nodes().is_empty());

        tree.set_text(label_a, "A2").unwrap();
        assert_eq!(tree.dirty_nodes(), &[label_a]);
        assert!(tree.dirty_flags(label_b).is_empty());

        tree.clear_dirty();
        tree.set_text(label_a, "A2").unwrap();
        assert!(tree.dirty_nodes().is_empty());
    }

    #[test]
    fn background_updates_only_invalidate_paint() {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.clear_dirty();
        tree.set_background(node, Color::WHITE).unwrap();
        assert_eq!(tree.dirty_flags(node), DirtyFlags::PAINT);
        tree.clear_dirty();
        tree.set_background(node, Color::WHITE).unwrap();
        assert!(tree.dirty_nodes().is_empty());
    }

    #[test]
    fn hit_test_and_action_dispatch_work_without_closures() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let btn = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                focusable: true,
                ..Default::default()
            },
        );
        tree.append_child(root, btn).unwrap();
        tree.set_bounds(root, Rect::new(0.0, 0.0, 400.0, 300.0));
        tree.set_bounds(btn, Rect::new(20.0, 20.0, 120.0, 40.0));
        tree.set_click_action(btn, ActionId(7));

        let hit = tree.dispatch_click(root, 40.0, 35.0);
        assert_eq!(hit, Some(btn));
        assert_eq!(tree.focused(), Some(btn));
        let actions: Vec<_> = tree.drain_actions().collect();
        assert_eq!(actions.len(), 1);
        assert_eq!(
            actions[0],
            UiAction::Trigger {
                source: btn,
                action: ActionId(7),
                source_kind: ChangeSource::Mouse,
            }
        );
    }
}
