use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, InputResponse, KeyCode, NavDirection, NodeId,
    NodeKind, NodeStyle, PathId, PointerButton, PointerFilter, PointerId, PseudoState, SeatId,
    TreeError, UiTree, UiValue,
    behaviors::Interaction,
    input::{ControlKeys, CursorIcon, PointerCapture},
    layout::{Display, EdgeInsets, FlexDirection, FlexWrap, LayoutDirection, Length, Position},
    semantics::{Orientation, SemanticsActions as A, SemanticsNumeric, SemanticsRole},
};
use fret_render::Rect;

use super::{Control, Widgets, emit};

const SCROLL_GUTTER: f32 = 14.0;
const SCROLL_THUMB_WIDTH: f32 = 7.0;
const SCROLL_MIN_THUMB: f32 = 48.0;
const SCROLL_MIN_TRAVEL: f32 = 8.0;
const SCROLL_IDLE_DELAY: f32 = 0.6;
const SCROLL_FADE_DURATION: f32 = 0.2;
const SCROLL_IDLE_HIDDEN: f32 = SCROLL_IDLE_DELAY + SCROLL_FADE_DURATION;

/// A continuous range. Style its track, fill, and thumb directly.
#[derive(Debug)]
pub struct Slider {
    pub value: f64,
    pub min: f64,
    pub max: f64,
    /// Arrow-key and accessibility step. Zero uses one hundredth of the range.
    pub step: f64,
    pub orientation: Orientation,
    pub path: Option<PathId>,
    pub track_style: NodeStyle,
    pub fill_style: NodeStyle,
    pub thumb_style: NodeStyle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SliderParts {
    pub track: NodeId,
    pub fill: Option<NodeId>,
    pub thumb: NodeId,
}

impl Slider {
    pub fn new(value: f64, min: f64, max: f64) -> Self {
        Self {
            value,
            min,
            max,
            step: 0.0,
            orientation: Orientation::Horizontal,
            path: None,
            track_style: fill_style(),
            fill_style: fill_style().with(|style| style.z_index = -1),
            thumb_style: NodeStyle::default().with(|style| {
                style.width = Length::Px(16.0);
                style.height = Length::Px(16.0);
            }),
        }
    }
}

/// A layout owner with three children in order: the primary pane, the focusable divider,
/// and the secondary pane. Attach content to the panes.
#[derive(Debug)]
pub struct SplitPane {
    /// Fraction of the space available to both panes taken by the primary pane.
    pub ratio: f64,
    pub reset_ratio: f64,
    /// Axis along which the panes resize.
    pub orientation: Orientation,
    /// Primary and secondary pane size constraints in logical pixels.
    pub min_sizes: [f32; 2],
    pub max_sizes: [f32; 2],
    /// Fraction of the available size moved by one arrow key.
    pub step: f64,
    pub path: Option<PathId>,
    /// Pane styles supply visual properties. The split controls main-axis sizing and limits.
    pub pane_styles: [NodeStyle; 2],
    pub divider_style: NodeStyle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitPaneParts {
    /// The primary and secondary panes, in logical order.
    pub panes: [NodeId; 2],
    pub divider: NodeId,
}

impl SplitPane {
    pub fn new(ratio: f64) -> Self {
        Self {
            ratio,
            reset_ratio: ratio,
            orientation: Orientation::Horizontal,
            min_sizes: [0.0; 2],
            max_sizes: [f32::INFINITY; 2],
            step: 0.05,
            path: None,
            pane_styles: std::array::from_fn(|_| NodeStyle::default()),
            divider_style: NodeStyle::default(),
        }
    }
}

/// The source of a scrollbar's geometry and offset along its configured axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScrollSource {
    Node(NodeId),
    Virtual {
        content_size: f64,
        viewport_size: f64,
        offset: f64,
        /// Optional store path receiving the virtual offset as `UiValue::F64`.
        path: Option<PathId>,
    },
}

impl From<NodeId> for ScrollSource {
    fn from(node: NodeId) -> Self {
        Self::Node(node)
    }
}

impl ScrollSource {
    pub fn path(self) -> Option<PathId> {
        match self {
            Self::Virtual { path, .. } => path,
            Self::Node(_) => None,
        }
    }

    fn target(self) -> Option<NodeId> {
        match self {
            Self::Node(target) => Some(target),
            Self::Virtual { .. } => None,
        }
    }

    fn normalized(self) -> Self {
        match self {
            Self::Virtual {
                content_size,
                viewport_size,
                offset,
                path,
            } => {
                let content_size = finite(content_size, 0.0).max(0.0);
                let viewport_size = finite(viewport_size, 0.0).max(0.0);
                let offset =
                    finite(offset, 0.0).clamp(0.0, (content_size - viewport_size).max(0.0));
                Self::Virtual {
                    content_size,
                    viewport_size,
                    offset,
                    path,
                }
            }
            Self::Node(_) => self,
        }
    }
}

/// An interactive scrollbar for a scroll viewport or a virtual axis.
#[derive(Debug)]
pub struct ScrollBar {
    pub source: ScrollSource,
    pub orientation: Orientation,
    pub min_thumb_length: f32,
    pub step: f64,
    pub track_style: NodeStyle,
    pub thumb_style: NodeStyle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollBarParts {
    pub track: NodeId,
    pub thumb: NodeId,
}

impl ScrollBar {
    pub fn new(source: impl Into<ScrollSource>, orientation: Orientation) -> Self {
        Self {
            source: source.into(),
            orientation,
            min_thumb_length: 16.0,
            step: 40.0,
            track_style: fill_style(),
            thumb_style: fill_style(),
        }
    }
}

#[derive(Debug)]
pub(super) enum RangeControl {
    Slider(Track, SemanticsNumeric, Option<PathId>),
    SplitPane(Split),
    ScrollBar(Track, Scroll),
}

#[derive(Debug)]
pub(super) struct Track {
    node: NodeId,
    thumb: NodeId,
    fill: Option<NodeId>,
    orientation: Orientation,
    drag: Option<Drag>,
}

#[derive(Debug)]
pub(super) struct Split {
    panes: [NodeId; 2],
    divider: NodeId,
    orientation: Orientation,
    ratio: f64,
    reset_ratio: f64,
    min: [f32; 2],
    max: [f32; 2],
    step: f64,
    path: Option<PathId>,
    drag: Option<Drag>,
}

#[derive(Debug)]
pub(super) struct Scroll {
    source: ScrollSource,
    min_thumb_length: f32,
    step: f64,
    overlay: Option<ScrollOverlay>,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum ScrollBarVisibility {
    Scrolling,
    Hover,
    Always,
}

#[derive(Debug)]
struct ScrollOverlay {
    visibility: ScrollBarVisibility,
    observed_offset: f64,
    idle: f32,
    held: bool,
}

#[derive(Debug, Clone, Copy)]
struct Drag {
    surface: NodeId,
    pointer: PointerId,
    start: [f32; 2],
    grab: Option<f32>,
    base: f64,
    base_indeterminate: bool,
    active: bool,
    double_click: bool,
}

impl RangeControl {
    pub(super) fn slider(
        tree: &mut UiTree,
        id: NodeId,
        mut config: Slider,
    ) -> Result<Self, TreeError> {
        let track = tree.spawn_child(id, NodeKind::Box, std::mem::take(&mut config.track_style))?;
        let thumb = tree.spawn_child(
            track,
            NodeKind::Box,
            std::mem::take(&mut config.thumb_style),
        )?;
        let fill =
            tree.spawn_child(track, NodeKind::Box, std::mem::take(&mut config.fill_style))?;
        Self::attach_slider(
            tree,
            id,
            SliderParts {
                track,
                fill: Some(fill),
                thumb,
            },
            config,
        )
    }

    /// Attaches to an authored track and either nested or sibling fill and thumb parts.
    pub(super) fn attach_slider(
        tree: &mut UiTree,
        id: NodeId,
        parts: SliderParts,
        config: Slider,
    ) -> Result<Self, TreeError> {
        let track = Track::attach(
            tree,
            id,
            id,
            config.orientation,
            parts.track,
            parts.thumb,
            parts.fill,
        )?;
        let numeric = slider_numeric(&config);
        let control = Self::Slider(track, numeric, config.path);
        control.sync_layout(tree, id);
        Ok(control)
    }

    pub(super) fn split_pane(
        tree: &mut UiTree,
        id: NodeId,
        mut config: SplitPane,
    ) -> Result<Self, TreeError> {
        let [first, second] = std::mem::take(&mut config.pane_styles);
        let first = tree.spawn_child(id, NodeKind::Box, first)?;
        let divider =
            tree.spawn_child(id, NodeKind::Box, std::mem::take(&mut config.divider_style))?;
        let second = tree.spawn_child(id, NodeKind::Box, second)?;
        Self::attach_split_pane(
            tree,
            id,
            SplitPaneParts {
                panes: [first, second],
                divider,
            },
            config,
        )
    }

    /// Attaches to two direct pane children with a divider between them.
    pub(super) fn attach_split_pane(
        tree: &mut UiTree,
        id: NodeId,
        parts: SplitPaneParts,
        config: SplitPane,
    ) -> Result<Self, TreeError> {
        let [first, second] = parts.panes;
        let divider = parts.divider;
        if first == second
            || first == divider
            || second == divider
            || ![first, divider, second]
                .into_iter()
                .all(|part| is_part(tree, id, part))
        {
            return Err(TreeError::MissingNode);
        }
        let vertical = config.orientation == Orientation::Vertical;
        tree.node_mut(id)?.edit_style(|style| {
            if style.display != Display::None {
                style.display = Display::Flex;
            }
            style.flex_direction = if vertical {
                FlexDirection::Column
            } else {
                FlexDirection::Row
            };
            style.flex_wrap = FlexWrap::NoWrap;
            style.focus_mode = fret_core::FocusMode::None;
            style.tab_index = None;
        })?;
        let ratio = finite(config.ratio, 0.5).clamp(0.0, 1.0);
        let min = config
            .min_sizes
            .map(|size| if size.is_finite() { size.max(0.0) } else { 0.0 });
        let max = std::array::from_fn(|index| {
            let size = config.max_sizes[index];
            if size.is_finite() {
                size.max(min[index])
            } else {
                f32::INFINITY
            }
        });
        let sizing = pane_sizing(ratio, max);
        for (index, pane) in parts.panes.into_iter().enumerate() {
            tree.node_mut(pane)?.edit_style(|style| {
                style.position = Position::Relative;
                let (size, grow) = sizing[index];
                style.flex_grow = grow;
                style.flex_shrink = 1.0;
                let max = if max[index].is_finite() {
                    Length::Px(max[index])
                } else {
                    Length::Auto
                };
                if vertical {
                    (style.height, style.min_height, style.max_height) =
                        (size, Length::Px(min[index]), max);
                } else {
                    (style.width, style.min_width, style.max_width) =
                        (size, Length::Px(min[index]), max);
                }
            })?;
        }
        tree.node_mut(divider)?.edit_style(|style| {
            style.position = Position::Relative;
            style.flex_grow = 0.0;
            style.flex_shrink = 0.0;
            style.focus_mode = fret_core::FocusMode::All;
            let size = axis_length_mut(style, config.orientation);
            if *size == Length::Auto {
                *size = Length::Px(6.0);
            }
            if style.cursor.is_none() {
                style.cursor = Some(if vertical {
                    CursorIcon::RowResize
                } else {
                    CursorIcon::ColResize
                });
            }
        })?;
        tree.set_control_activation(divider, true);
        tree.set_touch_drag(divider, true);
        let control = Self::SplitPane(Split {
            panes: parts.panes,
            divider,
            orientation: config.orientation,
            ratio,
            reset_ratio: finite(config.reset_ratio, ratio).clamp(0.0, 1.0),
            min,
            max,
            step: positive(config.step, 0.05).min(1.0),
            path: config.path,
            drag: None,
        });
        control.sync_layout(tree, id);
        Ok(control)
    }

    pub(super) fn scroll_bar(
        tree: &mut UiTree,
        id: NodeId,
        mut config: ScrollBar,
    ) -> Result<Self, TreeError> {
        let track = tree.spawn_child(id, NodeKind::Box, std::mem::take(&mut config.track_style))?;
        let thumb = tree.spawn_child(
            track,
            NodeKind::Box,
            std::mem::take(&mut config.thumb_style),
        )?;
        let control =
            Self::attach_scroll_bar(tree, id, ScrollBarParts { track, thumb }, config, None)?;
        control.sync_layout(tree, id);
        Ok(control)
    }

    pub(super) fn attach_scroll_bar(
        tree: &mut UiTree,
        id: NodeId,
        parts: ScrollBarParts,
        config: ScrollBar,
        visibility: Option<ScrollBarVisibility>,
    ) -> Result<Self, TreeError> {
        let target = config.source.target();
        if target.is_some_and(|target| tree.kind(target).is_none()) {
            return Err(TreeError::MissingNode);
        }
        let viewport = target.filter(|_| visibility.is_some());
        if visibility.is_some()
            && viewport.is_none_or(|viewport| {
                !is_part(tree, id, viewport)
                    || viewport == parts.track
                    || viewport == parts.thumb
                    || !tree.style(viewport).is_some_and(|style| style.scrolls())
            })
        {
            return Err(TreeError::InvalidChildOrder);
        }
        let focus = if viewport.is_some() { parts.track } else { id };
        let track = Track::attach(
            tree,
            id,
            focus,
            config.orientation,
            parts.track,
            parts.thumb,
            None,
        )?;
        if let Some(viewport) = viewport {
            tree.node_mut(id)?.edit_style(|style| {
                style.focus_mode = fret_core::FocusMode::None;
                style.tab_index = None;
            })?;
            tree.node_mut(parts.track)?.edit_style(|style| {
                style.position = Position::Absolute;
                style.z_index = 1;
            })?;
            tree.node_mut(parts.thumb)?
                .edit_style(|style| style.z_index = 2)?;
            tree.set_wheel_scroll_target(parts.track, Some(viewport));
            if tree.parent(parts.thumb) == Some(id) {
                tree.set_wheel_scroll_target(parts.thumb, Some(viewport));
            }
        }
        let minimum = if viewport.is_some() {
            SCROLL_MIN_THUMB
        } else {
            0.0
        };
        let requested = if config.min_thumb_length.is_finite() {
            config.min_thumb_length
        } else {
            16.0
        };
        Ok(Self::ScrollBar(
            track,
            Scroll {
                source: config.source.normalized(),
                min_thumb_length: requested.max(minimum),
                step: positive(config.step, 40.0),
                overlay: visibility.map(|visibility| ScrollOverlay {
                    visibility,
                    observed_offset: 0.0,
                    idle: SCROLL_IDLE_HIDDEN,
                    held: false,
                }),
            },
        ))
    }

    pub(super) fn inherit_scroll_activity(&mut self, previous: &Self) {
        if let (Self::ScrollBar(_, scroll), Self::ScrollBar(_, previous)) = (self, previous)
            && scroll.source == previous.source
            && let (Some(overlay), Some(previous)) = (&mut scroll.overlay, &previous.overlay)
        {
            overlay.observed_offset = previous.observed_offset;
            overlay.idle = previous.idle;
            overlay.held = previous.held;
        }
    }

    pub(super) fn detach_parts(&self, tree: &mut UiTree) {
        match self {
            Self::Slider(track, ..) => {
                tree.set_pseudo_state(track.thumb, PseudoState::FOCUS_VISIBLE, false);
            }
            Self::ScrollBar(track, scroll) if scroll.overlay.is_some() => {
                tree.set_pseudo_state(track.thumb, PseudoState::FOCUS_VISIBLE, false);
                tree.set_transitions_suspended(track.thumb, false);
                tree.set_wheel_scroll_target(track.node, None);
                tree.set_wheel_scroll_target(track.thumb, None);
            }
            _ => {}
        }
    }

    pub(super) fn path(&self) -> Option<PathId> {
        match self {
            Self::Slider(_, _, path) => *path,
            Self::SplitPane(split) => split.path,
            Self::ScrollBar(_, scroll) => scroll.source.path(),
        }
    }

    pub(super) fn sync_value(&mut self, tree: &mut UiTree, id: NodeId, value: &UiValue) -> bool {
        self.cancel_if_capture_lost(tree, id);
        if self.is_dragging() || !self.parts_present(tree, id) {
            return false;
        }
        if *value == UiValue::Null && matches!(self, Self::Slider(..)) {
            if !is_indeterminate(tree, id) {
                tree.set_pseudo_state(id, PseudoState::INDETERMINATE, true);
                self.sync_layout(tree, id);
            }
            return true;
        }
        let Some(value) = super::authored::scalar(value) else {
            return false;
        };
        self.write_value(tree, id, value);
        true
    }
}

fn slider_numeric(config: &Slider) -> SemanticsNumeric {
    let (mut min, mut max) = (finite(config.min, 0.0), finite(config.max, 1.0));
    if min > max {
        (min, max) = (max, min);
    }
    let span = max - min;
    let step = if span.is_finite() {
        span / 100.0
    } else {
        max / 100.0 - min / 100.0
    };
    SemanticsNumeric {
        value: finite(config.value, min).clamp(min, max),
        min,
        max,
        step: positive(config.step, step).min(span),
    }
}

impl RangeControl {
    pub(super) fn focus_target(&self, id: NodeId) -> NodeId {
        match self {
            Self::SplitPane(split) => split.divider,
            Self::ScrollBar(track, scroll) if scroll.overlay.is_some() => track.node,
            _ => id,
        }
    }

    fn sync_thumb_focus(&self, tree: &mut UiTree, id: NodeId) {
        let track = match self {
            Self::Slider(track, ..) => track,
            Self::ScrollBar(track, scroll) if scroll.overlay.is_some() => track,
            _ => return,
        };
        let visible = tree
            .pseudo_state(self.focus_target(id))
            .contains(PseudoState::FOCUS_VISIBLE)
            && track.attached(tree, id);
        tree.set_pseudo_state(track.thumb, PseudoState::FOCUS_VISIBLE, visible);
    }

    pub(super) fn is_dragging(&self) -> bool {
        match self {
            Self::Slider(track, _, _) | Self::ScrollBar(track, _) => track.drag.is_some(),
            Self::SplitPane(split) => split.drag.is_some(),
        }
    }

    /// Checks the controller and the linked viewport against the same input surface.
    pub(super) fn can_edit(&self, tree: &UiTree, root: NodeId, id: NodeId, seat: SeatId) -> bool {
        self.parts_present(tree, id)
            && tree.can_interact_for_seat(root, seat, self.focus_target(id), Interaction::Edit)
            && match self {
                Self::ScrollBar(_, scroll) => scroll.source.target().is_none_or(|target| {
                    tree.can_interact_for_seat(root, seat, target, Interaction::Restore)
                }),
                _ => true,
            }
    }

    pub(super) fn refresh_linked_scrollbar(&self, tree: &mut UiTree, id: NodeId) {
        if let Self::ScrollBar(track, scroll) = self
            && matches!(scroll.source, ScrollSource::Node(_))
            && tree
                .authored_semantics(self.focus_target(id))
                .and_then(|node| node.numeric)
                != Some(scroll.numeric(tree, track.orientation))
        {
            self.sync_layout(tree, id);
        }
    }

    /// Synchronizes geometry and semantics after layout and linked scroll changes.
    pub(super) fn sync_layout(&self, tree: &mut UiTree, id: NodeId) {
        if let Self::SplitPane(split) = self {
            split.sync_panes(tree, id);
        }
        self.sync_thumb_focus(tree, id);
        let focus = self.focus_target(id);
        if tree.kind(focus).is_none() {
            return;
        }
        let numeric = self.numeric(tree, id);
        let (role, orientation, related, keys) = match self {
            Self::Slider(track, _, _) => {
                let position = fraction(numeric);
                if track.attached(tree, id) {
                    let reversed = track.slider_reversed(tree);
                    track.place_thumb(tree, if reversed { 1.0 - position } else { position }, None);
                    let fill = if is_indeterminate(tree, id) {
                        0.0
                    } else {
                        position
                    };
                    track.place_fill(tree, fill, reversed);
                }
                (SemanticsRole::Slider, track.orientation, None, RANGE_KEYS)
            }
            Self::SplitPane(split) => {
                let orientation = match split.orientation {
                    Orientation::Horizontal => Orientation::Vertical,
                    Orientation::Vertical => Orientation::Horizontal,
                };
                let primary = split.panes[0];
                let linked = is_part(tree, id, split.divider) && is_part(tree, id, primary);
                (
                    SemanticsRole::Splitter,
                    orientation,
                    Some((primary, linked)),
                    arrow_keys(split.orientation) | ControlKeys::EDGES,
                )
            }
            Self::ScrollBar(track, scroll) => {
                let mut keys =
                    arrow_keys(track.orientation) | ControlKeys::EDGES | ControlKeys::PAGE;
                let page = scroll.page(tree, track.orientation);
                let visible = page / (page + (numeric.max - numeric.min));
                let visible = finite(visible, 1.0);
                if let Some(overlay) = &scroll.overlay {
                    keys |= ControlKeys::SPACE;
                    let viewport = scroll.source.target().filter(|&viewport| {
                        is_part(tree, id, viewport) && track.attached(tree, id)
                    });
                    let adjustable = viewport.is_some() && numeric.min < numeric.max;
                    let alpha = if adjustable {
                        overlay.opacity(tree, id, track, numeric.value)
                    } else {
                        0.0
                    };
                    track.sync_scroll_overlay(
                        tree,
                        viewport,
                        fraction(numeric),
                        (visible, scroll.min_thumb_length),
                        alpha,
                        adjustable,
                    );
                } else if track.attached(tree, id) {
                    track.place_thumb(
                        tree,
                        fraction(numeric),
                        Some((visible, scroll.min_thumb_length)),
                    );
                }
                (
                    SemanticsRole::ScrollBar,
                    track.orientation,
                    scroll.source.target().map(|target| {
                        let linked = if scroll.overlay.is_some() {
                            is_part(tree, id, target)
                        } else {
                            tree.kind(target).is_some()
                        };
                        (target, linked)
                    }),
                    keys,
                )
            }
        };
        let present = self.parts_present(tree, id);
        let adjustable = numeric.max > numeric.min && present;
        tree.set_control_keys(
            focus,
            if adjustable {
                keys
            } else {
                ControlKeys::empty()
            },
        );
        let numeric = (present || !matches!(self, Self::SplitPane(_))).then_some(numeric);
        let actions = A::SET_VALUE | A::INCREMENT | A::DECREMENT;
        let advertised = if adjustable { actions } else { A::empty() };
        let current = tree.authored_semantics(focus);
        if current.is_some_and(|node| {
            node.role == role
                && node.orientation == Some(orientation)
                && node.numeric == numeric
                && node.actions.intersection(actions) == advertised
                && related.is_none_or(|(target, linked)| node.controls.contains(&target) == linked)
        }) {
            return;
        }
        let mut semantics = current.cloned().unwrap_or_default();
        semantics.role = role;
        semantics.orientation = Some(orientation);
        semantics.numeric = numeric;
        semantics.actions.set(actions, adjustable);
        if let Some((target, linked)) = related {
            match (linked, semantics.controls.contains(&target)) {
                (true, false) => semantics.controls.push(target),
                (false, true) => semantics.controls.retain(|&node| node != target),
                _ => {}
            }
        }
        tree.node_mut(focus)
            .and_then(|mut node| node.set_semantics(Some(semantics)))
            .unwrap_or_default();
    }

    pub(super) fn cancel_if_capture_lost(&mut self, tree: &mut UiTree, id: NodeId) {
        let focus = self.focus_target(id);
        if let Some(drag) = *self.drag()
            && (tree
                .pointer_capture(drag.pointer)
                .is_none_or(|capture| capture.target != focus)
                || !self.can_edit(tree, drag.surface, id, SeatId::PRIMARY))
        {
            self.cancel_edit(tree, id);
        }
    }

    pub(super) fn semantic_value(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        action: A,
        value: Option<f64>,
    ) -> bool {
        self.cancel_if_capture_lost(tree, id);
        let value = match self {
            Self::ScrollBar(_, scroll)
                if matches!(scroll.source, ScrollSource::Node(_))
                    && matches!(action, A::INCREMENT | A::DECREMENT) =>
            {
                self.numeric(tree, id).action_value(action, None)
            }
            _ => value.filter(|value| value.is_finite()),
        };
        self.drag().is_none()
            && value.is_some_and(|value| self.commit(tree, id, value, ChangeSource::Programmatic))
    }

    pub(super) fn input(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        id: NodeId,
        event: &InputEvent,
        captured_before: bool,
        response: &mut InputResponse,
    ) {
        let focus = self.focus_target(id);
        if let Some(drag) = *self.drag()
            && drag.surface == root
            && captured_before
            && let InputEvent::PointerUp {
                id: pointer,
                button: PointerButton::Primary,
                point: [x, y],
            } = *event
            && pointer == drag.pointer
            && response.target == Some(focus)
            && tree.pointer_capture(pointer).is_none()
            && self.can_edit(tree, root, id, SeatId::PRIMARY)
        {
            *self.drag() = None;
            if drag.active {
                self.move_drag(tree, id, drag, [x, y]);
                self.set_active(tree, id, false);
                let value = self.numeric(tree, id).value;
                self.emit_value(tree, id, value, EditPhase::Commit, pointer.source());
            } else if drag.double_click
                && tree.input_activation() == Some(focus)
                && distance(drag.start, [x, y]) <= tree.gesture_slop(pointer)
                && let Self::SplitPane(split) = self
            {
                let reset = split.reset_ratio;
                self.commit(tree, id, reset, pointer.source());
            }
            response.consumed = true;
            return;
        }
        self.cancel_if_capture_lost(tree, id);
        if !self.can_edit(tree, root, id, event.seat()) {
            return;
        }
        match *event {
            InputEvent::PointerDown {
                id: pointer,
                button: PointerButton::Primary,
                point: [x, y],
            } if !captured_before && self.drag().is_none() => {
                if let Some(hit) = response
                    .target
                    .filter(|&hit| tree.can_interact_in(root, hit, Interaction::Edit))
                {
                    response.consumed |= self.press(tree, root, id, pointer, hit, [x, y]);
                }
            }
            InputEvent::PointerMove {
                id: pointer,
                point: [x, y],
                ..
            } if captured_before => {
                if let Some(mut drag) = *self.drag()
                    && drag.surface == root
                    && pointer == drag.pointer
                {
                    let point = [x, y];
                    if !drag.active
                        && distance(drag.start, point) > tree.gesture_slop(pointer)
                        && self.capture_drag_pointer(tree, focus, pointer)
                    {
                        drag.active = true;
                        *self.drag() = Some(drag);
                        self.begin_drag(tree, id, drag);
                    }
                    if drag.active {
                        self.move_drag(tree, id, drag, point);
                    }
                    response.consumed = true;
                }
            }
            _ if tree.input_control_key() == Some(focus)
                && tree.focused_for_seat(event.seat()) == Some(focus) =>
            {
                let value = match event {
                    InputEvent::KeyDown { stroke, .. } => {
                        self.key_value(tree, id, &stroke.key, stroke.modifiers.shift)
                    }
                    InputEvent::Navigate { direction, .. } => {
                        self.key_value(tree, id, &KeyCode::Arrow(*direction), false)
                    }
                    _ => None,
                };
                if let Some(value) = value
                    && self.drag().is_none()
                {
                    let source = tree.active_input_device_for_seat(event.seat()).source();
                    self.commit(tree, id, value, source);
                    response.consumed = true;
                }
            }
            _ => {}
        }
    }

    fn press(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: NodeId,
        pointer: PointerId,
        hit: NodeId,
        point: [f32; 2],
    ) -> bool {
        let implicit_press = tree.pointer_capture(pointer).is_some_and(|capture| {
            capture.target == hit
                && capture.button == PointerButton::Primary
                && !capture.cancel_on_escape
        });
        let numeric = self.numeric(tree, id);
        if !implicit_press || numeric.min == numeric.max {
            return false;
        }
        if let Self::ScrollBar(track, scroll) = self
            && (hit == track.node || hit == id)
        {
            let Some([start, length]) = track.thumb_segment(tree) else {
                return false;
            };
            let Some(coordinate) = track.coordinate(tree, point) else {
                return false;
            };
            let delta = if coordinate < start {
                -1.0
            } else if coordinate > start + length {
                1.0
            } else {
                0.0
            };
            if delta != 0.0 || scroll.overlay.is_none() {
                let value = numeric.value + delta * scroll.page(tree, track.orientation);
                self.commit(tree, id, value, pointer.source());
                return true;
            }
        }
        let focus = self.focus_target(id);
        let mut drag = Drag {
            surface,
            pointer,
            start: point,
            grab: None,
            base: numeric.value,
            base_indeterminate: matches!(self, Self::Slider(..)) && is_indeterminate(tree, id),
            active: false,
            double_click: false,
        };
        match self {
            Self::SplitPane(split) if hit == split.divider => {
                let Some(press) = tree.layout_point(id, point) else {
                    return false;
                };
                drag.grab = Some(press[axis(split.orientation)]);
                drag.double_click = tree.pointer_press_count(pointer) == Some(2);
            }
            Self::Slider(track, _, _) | Self::ScrollBar(track, _)
                if hit == id || hit == track.node || hit == track.thumb =>
            {
                let Some(coordinate) = track.coordinate(tree, point) else {
                    return false;
                };
                drag.grab = (hit == track.thumb || focus == track.node).then_some(coordinate);
                if !self.capture_drag_pointer(tree, focus, pointer) {
                    return false;
                }
                drag.active = true;
            }
            _ => return false,
        }
        *self.drag() = Some(drag);
        if drag.active {
            self.begin_drag(tree, id, drag);
            self.move_drag(tree, id, drag, point);
        }
        true
    }

    fn capture_drag_pointer(&self, tree: &mut UiTree, target: NodeId, pointer: PointerId) -> bool {
        let spec = PointerCapture {
            id: pointer,
            button: PointerButton::Primary,
            target,
            pointer_lock: false,
            cancel_on_escape: true,
        };
        match self {
            Self::ScrollBar(
                _,
                Scroll {
                    source: ScrollSource::Node(_),
                    ..
                },
            ) => tree.capture_pointer(spec),
            _ => tree.capture_controller_edit_pointer(spec),
        }
    }

    fn move_drag(&mut self, tree: &mut UiTree, id: NodeId, drag: Drag, point: [f32; 2]) {
        let numeric = self.numeric(tree, id);
        let value = match self {
            Self::SplitPane(split) => split.pointer_ratio(tree, id, point, drag),
            Self::Slider(track, _, _) => {
                track.pointer_value(tree, point, drag, numeric, track.slider_reversed(tree))
            }
            Self::ScrollBar(track, _) => track.pointer_value(tree, point, drag, numeric, false),
        };
        if value.is_some_and(|value| self.write_value(tree, id, value)) {
            let value = self.numeric(tree, id).value;
            self.emit_value(tree, id, value, EditPhase::Live, drag.pointer.source());
        }
    }

    fn begin_drag(&self, tree: &mut UiTree, id: NodeId, drag: Drag) {
        self.set_active(tree, id, true);
        self.emit_value(tree, id, drag.base, EditPhase::Begin, drag.pointer.source());
    }

    pub(super) fn cancel_edit(&mut self, tree: &mut UiTree, id: NodeId) {
        let Some(drag) = self.drag().take() else {
            return;
        };
        let focus = self.focus_target(id);
        let _ = tree.release_pointer_capture(drag.pointer, focus);
        if drag.active {
            self.set_active(tree, id, false);
            self.apply_value(tree, drag.base);
            if matches!(self, Self::Slider(..)) {
                tree.set_pseudo_state(id, PseudoState::INDETERMINATE, drag.base_indeterminate);
            }
            self.emit_value(
                tree,
                id,
                self.numeric(tree, id).value,
                EditPhase::Cancel,
                drag.pointer.source(),
            );
        }
        self.sync_layout(tree, id);
    }

    fn drag(&mut self) -> &mut Option<Drag> {
        match self {
            Self::Slider(track, _, _) | Self::ScrollBar(track, _) => &mut track.drag,
            Self::SplitPane(split) => &mut split.drag,
        }
    }

    fn parts_present(&self, tree: &UiTree, id: NodeId) -> bool {
        match self {
            Self::Slider(track, _, _) => track.attached(tree, id),
            Self::ScrollBar(track, scroll) => {
                track.attached(tree, id)
                    && scroll.source.target().is_none_or(|target| {
                        if scroll.overlay.is_some() {
                            is_part(tree, id, target)
                        } else {
                            tree.kind(target).is_some()
                        }
                    })
            }
            Self::SplitPane(split) => split
                .panes
                .into_iter()
                .chain([split.divider])
                .all(|part| is_part(tree, id, part)),
        }
    }

    fn set_active(&self, tree: &mut UiTree, id: NodeId, active: bool) {
        tree.set_pseudo_state(self.focus_target(id), PseudoState::ACTIVE, active);
        if let Self::Slider(track, _, _) | Self::ScrollBar(track, _) = self {
            tree.set_pseudo_state(track.thumb, PseudoState::ACTIVE, active);
        }
    }

    fn write_value(&mut self, tree: &mut UiTree, id: NodeId, value: f64) -> bool {
        if value.is_nan() || tree.kind(id).is_none() || !self.parts_present(tree, id) {
            return false;
        }
        let numeric = self.numeric(tree, id);
        let value = value.clamp(numeric.min, numeric.max);
        let was_indeterminate = matches!(self, Self::Slider(..)) && is_indeterminate(tree, id);
        if value == numeric.value && !was_indeterminate {
            return false;
        }
        let changed = self.apply_value(tree, value);
        if changed {
            if was_indeterminate {
                tree.set_pseudo_state(id, PseudoState::INDETERMINATE, false);
            }
            self.sync_layout(tree, id);
        }
        changed
    }

    fn apply_value(&mut self, tree: &mut UiTree, value: f64) -> bool {
        match self {
            Self::Slider(_, numeric, _) => {
                numeric.value = value;
                true
            }
            Self::SplitPane(split) => {
                split.ratio = value;
                true
            }
            Self::ScrollBar(track, scroll) => match &mut scroll.source {
                ScrollSource::Node(target) => {
                    let mut offset = tree.scroll_offset(*target);
                    offset[axis(track.orientation)] = value as f32;
                    tree.set_scroll_offset(*target, offset)
                }
                ScrollSource::Virtual {
                    offset,
                    content_size,
                    viewport_size,
                    ..
                } => {
                    *offset = value.clamp(0.0, (*content_size - *viewport_size).max(0.0));
                    true
                }
            },
        }
    }

    fn numeric(&self, tree: &UiTree, id: NodeId) -> SemanticsNumeric {
        match self {
            Self::Slider(_, numeric, _) => *numeric,
            Self::SplitPane(split) => split.numeric(tree, id),
            Self::ScrollBar(track, scroll) => scroll.numeric(tree, track.orientation),
        }
    }

    fn key_value(&self, tree: &UiTree, id: NodeId, key: &KeyCode, shift: bool) -> Option<f64> {
        use KeyCode::{Arrow, End, Home, PageDown, PageUp};
        use NavDirection::{Down, Left, Right, Up};
        let numeric = self.numeric(tree, id);
        if let Self::ScrollBar(track, scroll) = self
            && let Some(value) = key.scroll_page_offset(
                numeric.value,
                numeric.min + numeric.max,
                scroll.page(tree, track.orientation),
                shift,
            )
        {
            return Some(value);
        }
        let step = numeric.step;
        let delta = match (self, key) {
            (_, Home) => return Some(numeric.min),
            (_, End) => return Some(numeric.max),
            (Self::Slider(track, ..), Arrow(Left | Right)) => {
                let right = matches!(key, Arrow(Right));
                let rtl =
                    track.orientation == Orientation::Horizontal && track.slider_reversed(tree);
                if right != rtl { step } else { -step }
            }
            (Self::Slider(..), Arrow(Up)) => step,
            (Self::Slider(..), Arrow(Down)) => -step,
            (Self::Slider(..), PageUp) => 10.0 * step,
            (Self::Slider(..), PageDown) => -10.0 * step,
            (Self::SplitPane(split), Arrow(direction)) => {
                physical_step(split.orientation, *direction)? * step * split.direction(tree)
            }
            (Self::ScrollBar(track, _), Arrow(direction)) => {
                physical_step(track.orientation, *direction)? * step
            }
            _ => return None,
        };
        Some(numeric.value + delta)
    }

    fn commit(&mut self, tree: &mut UiTree, id: NodeId, value: f64, source: ChangeSource) -> bool {
        if self.write_value(tree, id, value) {
            let value = self.numeric(tree, id).value;
            self.emit_value(tree, id, value, EditPhase::Commit, source);
            true
        } else {
            false
        }
    }

    fn emit_value(
        &self,
        tree: &mut UiTree,
        id: NodeId,
        value: f64,
        phase: EditPhase,
        source: ChangeSource,
    ) {
        let value = if matches!(self, Self::Slider(..)) && is_indeterminate(tree, id) {
            UiValue::Null
        } else {
            UiValue::F64(value)
        };
        emit(
            tree,
            id,
            self.path(),
            EditMode::Absolute(value),
            phase,
            source,
        );
    }
}

impl Track {
    fn attach(
        tree: &mut UiTree,
        id: NodeId,
        focus: NodeId,
        orientation: Orientation,
        node: NodeId,
        thumb: NodeId,
        fill: Option<NodeId>,
    ) -> Result<Self, TreeError> {
        let track = Self {
            node,
            thumb,
            fill,
            orientation,
            drag: None,
        };
        if !track.attached(tree, id) {
            return Err(TreeError::MissingNode);
        }
        tree.set_control_activation(focus, true);
        tree.set_touch_drag(focus, true);
        let non_focusable = |style: &mut NodeStyle| {
            style.focus_mode = fret_core::FocusMode::None;
            style.tab_index = None;
        };
        tree.node_mut(node)?.edit_style(non_focusable)?;
        tree.node_mut(thumb)?.edit_style(|style| {
            non_focusable(style);
            style.position = Position::Absolute;
        })?;
        if let Some(fill) = fill {
            tree.node_mut(fill)?.edit_style(|style| {
                non_focusable(style);
                style.position = Position::Absolute;
                style.pointer_filter = PointerFilter::IgnoreTree;
            })?;
        }
        if focus == id {
            tree.node_mut(id)?
                .edit_style(|style| style.focus_mode = fret_core::FocusMode::All)?;
        }
        Ok(track)
    }

    fn attached(&self, tree: &UiTree, id: NodeId) -> bool {
        let belongs =
            |part| part != self.node && (is_part(tree, self.node, part) || is_part(tree, id, part));
        is_part(tree, id, self.node)
            && belongs(self.thumb)
            && self
                .fill
                .is_none_or(|fill| fill != self.thumb && belongs(fill))
    }

    fn slider_reversed(&self, tree: &UiTree) -> bool {
        if self.orientation == Orientation::Vertical {
            return true;
        }
        std::iter::successors(Some(self.node), |&node| {
            tree.layer_surface(node).or_else(|| tree.parent(node))
        })
        .find_map(|node| match tree.style(node)?.direction {
            LayoutDirection::Inherit => None,
            LayoutDirection::Ltr => Some(false),
            LayoutDirection::Rtl => Some(true),
        })
        .unwrap_or_else(|| tree.root_direction().is_rtl())
    }

    fn place_fill(&self, tree: &mut UiTree, fraction: f64, reversed: bool) {
        let Some(part) = self.fill else { return };
        let (Some(track), Some(fill)) = (tree.bounds(self.node), tree.bounds(part)) else {
            return;
        };
        let [start, extent] = segment(track, self.orientation);
        let length = extent * fraction as f32;
        let origin = if reversed {
            start + extent - length
        } else {
            start
        };
        let rect = self.part_rect(track, fill, origin, length);
        let _ = tree
            .node_mut(part)
            .and_then(|mut node| node.set_bounds(rect));
    }

    fn place_thumb(&self, tree: &mut UiTree, position: f64, proportional: Option<(f64, f32)>) {
        let (Some(track), Some(thumb)) = (tree.bounds(self.node), tree.bounds(self.thumb)) else {
            return;
        };
        let [start, extent] = segment(track, self.orientation);
        let [_, thumb_extent] = segment(thumb, self.orientation);
        let length = proportional.map_or(thumb_extent, |(visible, min)| {
            scroll_thumb_length(extent, visible, min)
        });
        let origin = (f64::from(start) + f64::from((extent - length).max(0.0)) * position) as f32;
        let rect = self.part_rect(track, thumb, origin, length);
        tree.node_mut(self.thumb)
            .and_then(|mut node| node.set_bounds(rect))
            .unwrap_or_default();
    }

    fn sync_scroll_overlay(
        &self,
        tree: &mut UiTree,
        viewport: Option<NodeId>,
        position: f64,
        (visible, minimum): (f64, f32),
        opacity: f32,
        adjustable: bool,
    ) {
        tree.set_transitions_suspended(self.thumb, opacity == 0.0);
        if !adjustable && tree.pseudo_state(self.node).contains(PseudoState::FOCUSED) {
            tree.suspend_input(self.node);
        }
        let hit = if opacity > 0.0 {
            PointerFilter::Pass
        } else {
            PointerFilter::IgnoreTree
        };
        if tree.style(self.node).is_some_and(|style| {
            style.opacity != opacity
                || style.focus_mode != adjustable.into()
                || style.pointer_filter != hit
        }) {
            let _ = tree.node_mut(self.node).and_then(|mut node| {
                node.edit_style(|style| {
                    style.opacity = opacity;
                    style.focus_mode = adjustable.into();
                    style.pointer_filter = hit;
                })
            });
        }

        let viewport = viewport
            .and_then(|viewport| {
                let parent = tree.parent(self.node);
                let origin = parent.and_then(|id| tree.bounds(id))?;
                let affine = tree.parent_affine(viewport, parent)?;
                let rect = tree.scroll_viewport_rect(viewport)?;
                Some(affine.bounds(rect).translated([origin.x, origin.y]))
            })
            .unwrap_or_default();
        let mut track = viewport;
        let mut thumb = Rect::default();
        let slop = match self.orientation {
            Orientation::Horizontal => {
                track.height = viewport.height.min(SCROLL_GUTTER);
                track.y += viewport.height - track.height;
                thumb.height = track.height.min(SCROLL_THUMB_WIDTH);
                let extra = Length::Px((track.height - thumb.height) * 0.5);
                EdgeInsets {
                    top: extra,
                    bottom: extra,
                    ..EdgeInsets::ZERO
                }
            }
            Orientation::Vertical => {
                track.width = viewport.width.min(SCROLL_GUTTER);
                track.x += viewport.width - track.width;
                thumb.width = track.width.min(SCROLL_THUMB_WIDTH);
                let extra = Length::Px((track.width - thumb.width) * 0.5);
                EdgeInsets {
                    left: Some(extra),
                    right: Some(extra),
                    ..EdgeInsets::ZERO
                }
            }
        };
        let [start, extent] = segment(track, self.orientation);
        let length = scroll_thumb_length(extent, visible, minimum);
        let origin = start + (extent - length) * position as f32;
        let thumb = self.part_rect(track, thumb, origin, length);
        let separate = tree.parent(self.thumb) != Some(self.node);
        if tree.style(self.thumb).is_some_and(|style| {
            style.hit_slop != slop
                || separate && (style.opacity != opacity || style.pointer_filter != hit)
        }) {
            let _ = tree.node_mut(self.thumb).and_then(|mut node| {
                node.edit_style(|style| {
                    style.hit_slop = slop;
                    if separate {
                        style.opacity = opacity;
                        style.pointer_filter = hit;
                    }
                })
            });
        }
        let _ = tree
            .node_mut(self.node)
            .and_then(|mut node| node.set_bounds(track));
        let _ = tree
            .node_mut(self.thumb)
            .and_then(|mut node| node.set_bounds(thumb));
    }

    fn part_rect(&self, track: Rect, part: Rect, origin: f32, length: f32) -> Rect {
        match self.orientation {
            Orientation::Horizontal => Rect::new(
                origin,
                track.y + (track.height - part.height) * 0.5,
                length,
                part.height,
            ),
            Orientation::Vertical => Rect::new(
                track.x + (track.width - part.width) * 0.5,
                origin,
                part.width,
                length,
            ),
        }
    }

    fn coordinate(&self, tree: &UiTree, point: [f32; 2]) -> Option<f32> {
        let value = tree.layout_point(self.node, point)?[axis(self.orientation)];
        value.is_finite().then_some(value)
    }

    fn thumb_segment(&self, tree: &UiTree) -> Option<[f32; 2]> {
        Some(segment(tree.bounds(self.thumb)?, self.orientation))
    }

    fn pointer_value(
        &self,
        tree: &UiTree,
        point: [f32; 2],
        drag: Drag,
        numeric: SemanticsNumeric,
        reverse: bool,
    ) -> Option<f64> {
        let coordinate = self.coordinate(tree, point)?;
        let [start, extent] = segment(tree.bounds(self.node)?, self.orientation);
        let [_, length] = self.thumb_segment(tree)?;
        let travel = f64::from(extent - length);
        (travel > 0.0).then(|| {
            let coordinate = f64::from(coordinate);
            let span = numeric.max - numeric.min;
            if let Some(grab) = drag.grab {
                let mut delta = (coordinate - f64::from(grab)) / travel;
                if reverse {
                    delta = -delta;
                }
                if delta == 0.0 {
                    return drag.base;
                }
                if span.is_finite() {
                    return drag.base + span * delta;
                }
                let base = fraction(SemanticsNumeric {
                    value: drag.base,
                    ..numeric
                });
                return interpolate(numeric, base + delta);
            }
            let mut fraction = (coordinate - f64::from(start) - f64::from(length) * 0.5) / travel;
            if reverse {
                fraction = 1.0 - fraction;
            }
            interpolate(numeric, fraction)
        })
    }
}

impl Split {
    fn extent(&self, tree: &UiTree, id: NodeId) -> f64 {
        let (Some(container), Some(divider)) = (tree.content_bounds(id), tree.bounds(self.divider))
        else {
            return 0.0;
        };
        let extent =
            segment(container, self.orientation)[1] - segment(divider, self.orientation)[1];
        f64::from(extent.max(0.0))
    }

    fn numeric(&self, tree: &UiTree, id: NodeId) -> SemanticsNumeric {
        let extent = self.extent(tree, id);
        let (min, max) = if extent.is_finite() && extent > 0.0 {
            let min = f64::from(self.min[0]).max(extent - f64::from(self.max[1]));
            let max = f64::from(self.max[0]).min(extent - f64::from(self.min[1]));
            let min = (min / extent).clamp(0.0, 1.0);
            (min, (max / extent).clamp(min, 1.0))
        } else {
            (0.0, 1.0)
        };
        SemanticsNumeric {
            min,
            max,
            value: self.ratio.clamp(min, max),
            step: self.step,
        }
    }

    fn direction(&self, tree: &UiTree) -> f64 {
        let [first, second] = self.panes.map(|pane| tree.bounds(pane).unwrap_or_default());
        if segment(first, self.orientation)[0] > segment(second, self.orientation)[0] {
            -1.0
        } else {
            1.0
        }
    }

    fn pointer_ratio(&self, tree: &UiTree, id: NodeId, point: [f32; 2], drag: Drag) -> Option<f64> {
        let p = tree.layout_point(id, point)?[axis(self.orientation)];
        let grab = drag.grab?;
        let extent = self.extent(tree, id);
        (p.is_finite() && extent.is_finite() && extent > 0.0)
            .then(|| drag.base + f64::from(p - grab) * self.direction(tree) / extent)
    }

    fn sync_panes(&self, tree: &mut UiTree, id: NodeId) {
        for (pane, (size, grow)) in self
            .panes
            .into_iter()
            .zip(pane_sizing(self.ratio, self.max))
        {
            let changed = tree.style(pane).is_some_and(|style| {
                let old_size = match self.orientation {
                    Orientation::Horizontal => style.width,
                    Orientation::Vertical => style.height,
                };
                old_size != size || style.flex_grow != grow
            });
            if changed && is_part(tree, id, pane) {
                let _ = tree.node_mut(pane).and_then(|mut node| {
                    node.edit_style(|style| {
                        *axis_length_mut(style, self.orientation) = size;
                        style.flex_grow = grow;
                    })
                });
            }
        }
    }
}

impl Scroll {
    fn page(&self, tree: &UiTree, orientation: Orientation) -> f64 {
        match self.source {
            ScrollSource::Node(target) => tree.scroll_viewport_rect(target).map_or(0.0, |rect| {
                f64::from(segment(rect, orientation)[1]).max(0.0)
            }),
            ScrollSource::Virtual { viewport_size, .. } => viewport_size,
        }
    }

    fn numeric(&self, tree: &UiTree, orientation: Orientation) -> SemanticsNumeric {
        match self.source {
            ScrollSource::Node(target) => tree.scroll_numeric(target, orientation, self.step),
            ScrollSource::Virtual {
                content_size,
                viewport_size,
                offset,
                ..
            } => SemanticsNumeric {
                value: offset,
                min: 0.0,
                max: (content_size - viewport_size).max(0.0),
                step: self.step,
            },
        }
    }
}

impl ScrollOverlay {
    fn held(&self, tree: &UiTree, id: NodeId, track: &Track) -> bool {
        track.drag.is_some()
            || tree
                .pseudo_state(track.node)
                .contains(PseudoState::FOCUS_VISIBLE)
            || match self.visibility {
                ScrollBarVisibility::Always => true,
                ScrollBarVisibility::Hover => tree.pseudo_state(id).contains(PseudoState::HOVERED),
                ScrollBarVisibility::Scrolling => false,
            }
    }

    fn idle_opacity(&self, reduced_motion: bool) -> f32 {
        if self.idle <= SCROLL_IDLE_DELAY {
            1.0
        } else if reduced_motion || self.idle >= SCROLL_IDLE_HIDDEN {
            0.0
        } else {
            (SCROLL_IDLE_HIDDEN - self.idle) / SCROLL_FADE_DURATION
        }
    }

    fn opacity(&self, tree: &UiTree, id: NodeId, track: &Track, offset: f64) -> f32 {
        if self.held(tree, id, track) || self.observed_offset != offset {
            1.0
        } else {
            self.idle_opacity(tree.reduced_motion())
        }
    }
}

impl Widgets {
    pub(crate) fn sync_range_focus(&self, tree: &mut UiTree) {
        if !self.owns_tree(tree) {
            return;
        }
        for &id in &self.ranges {
            if let Some(Control::Range(control)) = self.controls.get(&id) {
                control.sync_thumb_focus(tree, id);
            }
        }
    }

    /// Advances overlay scrollbar fades after layout, before syncing derived geometry.
    /// Returns whether a fade needs another frame.
    #[must_use]
    pub fn tick_scroll_overlays(&mut self, tree: &mut UiTree, delta_seconds: f32) -> bool {
        if !self.owns_tree(tree) {
            return false;
        }
        let dt = if delta_seconds.is_finite() {
            delta_seconds.max(0.0)
        } else {
            0.0
        };
        let reduced_motion = tree.reduced_motion();
        let mut fading = false;
        for &id in &self.ranges {
            let Some(Control::Range(RangeControl::ScrollBar(track, scroll))) =
                self.controls.get_mut(&id)
            else {
                continue;
            };
            let source = scroll.source;
            let numeric = scroll.numeric(tree, track.orientation);
            let Some(overlay) = &mut scroll.overlay else {
                continue;
            };
            let overflowing = numeric.min != numeric.max
                && source
                    .target()
                    .is_some_and(|viewport| is_part(tree, id, viewport))
                && track.attached(tree, id);
            let held = overflowing && overlay.held(tree, id, track);
            overlay.idle = if !overflowing {
                SCROLL_IDLE_HIDDEN
            } else if held || overlay.held || overlay.observed_offset != numeric.value {
                0.0
            } else {
                (overlay.idle + dt).min(SCROLL_IDLE_HIDDEN)
            };
            overlay.held = held;
            overlay.observed_offset = numeric.value;
            if overflowing && !held && overlay.idle_opacity(reduced_motion) > 0.0 {
                tree.request_anim_frame(track.node);
                fading = true;
            }
        }
        fading
    }

    pub fn slider_parts(&self, id: NodeId) -> Option<SliderParts> {
        let Control::Range(RangeControl::Slider(track, ..)) = self.controls.get(&id)? else {
            return None;
        };
        Some(SliderParts {
            track: track.node,
            fill: track.fill,
            thumb: track.thumb,
        })
    }

    pub fn split_pane_parts(&self, id: NodeId) -> Option<SplitPaneParts> {
        let Control::Range(RangeControl::SplitPane(split)) = self.controls.get(&id)? else {
            return None;
        };
        Some(SplitPaneParts {
            panes: split.panes,
            divider: split.divider,
        })
    }

    pub fn scroll_bar_parts(&self, id: NodeId) -> Option<ScrollBarParts> {
        let Control::Range(RangeControl::ScrollBar(track, _)) = self.controls.get(&id)? else {
            return None;
        };
        Some(ScrollBarParts {
            track: track.node,
            thumb: track.thumb,
        })
    }

    pub fn scroll_source(&self, id: NodeId) -> Option<ScrollSource> {
        let Control::Range(RangeControl::ScrollBar(_, scroll)) = self.controls.get(&id)? else {
            return None;
        };
        Some(scroll.source)
    }

    /// Updates a virtual scrollbar's geometry and clamps its current offset without emitting edits.
    pub fn set_virtual_scroll_metrics(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        content_size: f64,
        viewport_size: f64,
    ) -> bool {
        if !self.owns_tree(tree) || tree.kind(id).is_none() {
            return false;
        }
        let Some(Control::Range(control)) = self.controls.get_mut(&id) else {
            return false;
        };
        let RangeControl::ScrollBar(_, scroll) = control else {
            return false;
        };
        let ScrollSource::Virtual { offset, path, .. } = scroll.source else {
            return false;
        };
        let source = ScrollSource::Virtual {
            content_size,
            viewport_size,
            offset,
            path,
        }
        .normalized();
        if scroll.source == source {
            return false;
        }
        scroll.source = source;
        control.sync_layout(tree, id);
        true
    }
}

const RANGE_KEYS: ControlKeys = ControlKeys::HORIZONTAL
    .union(ControlKeys::VERTICAL)
    .union(ControlKeys::EDGES)
    .union(ControlKeys::PAGE);

fn fill_style() -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.width = Length::Percent(100.0);
        style.height = Length::Percent(100.0);
    })
}

fn finite(value: f64, fallback: f64) -> f64 {
    if value.is_finite() { value } else { fallback }
}

fn is_indeterminate(tree: &UiTree, id: NodeId) -> bool {
    tree.pseudo_state(id).contains(PseudoState::INDETERMINATE)
}

fn positive(value: f64, fallback: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        fallback
    }
}

fn is_part(tree: &UiTree, owner: NodeId, child: NodeId) -> bool {
    tree.parent(child) == Some(owner) && !tree.layers().is_layer_root(child)
}

fn pane_sizing(ratio: f64, max: [f32; 2]) -> [(Length, f32); 2] {
    let zero = Length::Px(0.0);
    let full = Length::Percent(100.0);
    // At an endpoint the full pane shrinks to fit the divider. If its maximum runs
    // out first, the other pane can grow into the remaining space in the same solve.
    if ratio == 0.0 && max[1].is_finite() {
        return [(zero, 1.0), (full, 1.0)];
    }
    if ratio == 1.0 && max[0].is_finite() {
        return [(full, 1.0), (zero, 1.0)];
    }
    // Keep the grow weights proportional when a constraint freezes one pane.
    let parts = [ratio as f32, (1.0 - ratio) as f32];
    let scale = 1.0 / parts[0].min(parts[1]).max(f32::EPSILON);
    parts.map(|part| (zero, part * scale))
}

fn fraction(numeric: SemanticsNumeric) -> f64 {
    let span = numeric.max - numeric.min;
    if span == 0.0 {
        0.0
    } else if span.is_finite() {
        (numeric.value - numeric.min) / span
    } else {
        (numeric.value * 0.5 - numeric.min * 0.5) / (numeric.max * 0.5 - numeric.min * 0.5)
    }
}

fn interpolate(numeric: SemanticsNumeric, fraction: f64) -> f64 {
    let fraction = fraction.clamp(0.0, 1.0);
    let span = numeric.max - numeric.min;
    if fraction == 0.0 {
        numeric.min
    } else if fraction == 1.0 {
        numeric.max
    } else if span.is_finite() {
        numeric.min + span * fraction
    } else {
        numeric.min * (1.0 - fraction) + numeric.max * fraction
    }
}

fn distance([x, y]: [f32; 2], [to_x, to_y]: [f32; 2]) -> f32 {
    (x - to_x).hypot(y - to_y)
}

fn axis(orientation: Orientation) -> usize {
    usize::from(orientation == Orientation::Vertical)
}

fn axis_length_mut(style: &mut NodeStyle, orientation: Orientation) -> &mut Length {
    match orientation {
        Orientation::Horizontal => &mut style.width,
        Orientation::Vertical => &mut style.height,
    }
}

fn segment(rect: Rect, orientation: Orientation) -> [f32; 2] {
    match orientation {
        Orientation::Horizontal => [rect.x, rect.width],
        Orientation::Vertical => [rect.y, rect.height],
    }
}

fn scroll_thumb_length(extent: f32, visible: f64, minimum: f32) -> f32 {
    if visible >= 1.0 {
        return extent;
    }
    let travel = SCROLL_MIN_TRAVEL.min(extent * 0.25);
    (extent * visible as f32).max(minimum).min(extent - travel)
}

fn arrow_keys(orientation: Orientation) -> ControlKeys {
    match orientation {
        Orientation::Horizontal => ControlKeys::HORIZONTAL,
        Orientation::Vertical => ControlKeys::VERTICAL,
    }
}

fn physical_step(orientation: Orientation, direction: NavDirection) -> Option<f64> {
    use NavDirection::{Down, Left, Right, Up};
    match (orientation, direction) {
        (Orientation::Horizontal, Right) | (Orientation::Vertical, Down) => Some(1.0),
        (Orientation::Horizontal, Left) | (Orientation::Vertical, Up) => Some(-1.0),
        _ => None,
    }
}
