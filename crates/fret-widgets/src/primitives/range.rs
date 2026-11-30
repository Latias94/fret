use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, InputResponse, KeyCode, NavDirection, NodeId,
    NodeKind, NodeStyle, PathId, PointerButton, PointerId, PseudoState, SeatId, TreeError, UiTree,
    UiValue,
    behaviors::Interaction,
    input::{ControlKeys, CursorIcon, PointerCapture},
    layout::{Display, FlexDirection, FlexWrap, Length, Position},
    semantics::{Orientation, SemanticsActions as A, SemanticsNumeric, SemanticsRole},
};
use fret_render::Rect;

use super::emit;

/// A continuous range. Style the track and thumb through their retained `NodeId`s.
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
    pub thumb_style: NodeStyle,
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

/// An interactive scrollbar linked to an existing scroll viewport. The control owns a track
/// child with a thumb child. Thumb length follows the visible fraction of the scroll content.
#[derive(Debug)]
pub struct ScrollBar {
    pub target: NodeId,
    pub orientation: Orientation,
    pub min_thumb_length: f32,
    pub step: f64,
    pub track_style: NodeStyle,
    pub thumb_style: NodeStyle,
}

impl ScrollBar {
    pub fn new(target: NodeId, orientation: Orientation) -> Self {
        Self {
            target,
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
    target: NodeId,
    min_thumb_length: f32,
    step: f64,
}

#[derive(Debug, Clone, Copy)]
struct Drag {
    surface: NodeId,
    pointer: PointerId,
    start: [f32; 2],
    grab: Option<f32>,
    base: f64,
    active: bool,
    double_click: bool,
}

impl RangeControl {
    pub(super) fn slider(tree: &mut UiTree, id: NodeId, config: Slider) -> Result<Self, TreeError> {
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
        let numeric = SemanticsNumeric {
            value: finite(config.value, min).clamp(min, max),
            min,
            max,
            step: positive(config.step, step).min(span),
        };
        let track = Track::mount(
            tree,
            id,
            config.orientation,
            config.track_style,
            config.thumb_style,
        )?;
        let control = Self::Slider(track, numeric, config.path);
        control.sync_layout(tree, id);
        Ok(control)
    }

    pub(super) fn split_pane(
        tree: &mut UiTree,
        id: NodeId,
        config: SplitPane,
    ) -> Result<Self, TreeError> {
        let vertical = config.orientation == Orientation::Vertical;
        tree.node_mut(id).and_then(|mut node| {
            node.edit_style(|style| {
                if style.display != Display::None {
                    style.display = Display::Flex;
                }
                style.flex_direction = if vertical {
                    FlexDirection::Column
                } else {
                    FlexDirection::Row
                };
                style.flex_wrap = FlexWrap::NoWrap;
                style.focusable = false;
                style.tab_index = None;
            })
        })?;
        let ratio = finite(config.ratio, 0.5).clamp(0.0, 1.0);
        let min = config
            .min_sizes
            .map(|size| if size.is_finite() { size.max(0.0) } else { 0.0 });
        let max = std::array::from_fn(|i| {
            let size = config.max_sizes[i];
            if size.is_finite() {
                size.max(min[i])
            } else {
                f32::INFINITY
            }
        });
        let [first, second] = config.pane_styles;
        let sizing = pane_sizing(ratio, max);
        let pane_style = |index: usize, style: NodeStyle| {
            style.with(|style| {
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
            })
        };
        let first = tree.spawn_child(id, NodeKind::Box, pane_style(0, first))?;
        let divider = tree.spawn_child(
            id,
            NodeKind::Box,
            config.divider_style.with(|style| {
                style.position = Position::Relative;
                style.flex_grow = 0.0;
                style.flex_shrink = 0.0;
                style.focusable = true;
                let size = axis_length_mut(style, config.orientation);
                if *size == Length::Auto {
                    *size = Length::Px(6.0);
                }
            }),
        )?;
        let second = tree.spawn_child(id, NodeKind::Box, pane_style(1, second))?;
        tree.set_control_activation(divider, true);
        tree.set_touch_drag(divider, true);
        if tree
            .style(divider)
            .is_some_and(|style| style.cursor.is_none())
        {
            let cursor = if vertical {
                CursorIcon::RowResize
            } else {
                CursorIcon::ColResize
            };
            tree.node_mut(divider)
                .and_then(|mut node| node.set_cursor(Some(cursor)))
                .unwrap_or_default();
        }
        let control = Self::SplitPane(Split {
            panes: [first, second],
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
        config: ScrollBar,
    ) -> Result<Self, TreeError> {
        tree.kind(config.target).ok_or(TreeError::MissingNode)?;
        let track = Track::mount(
            tree,
            id,
            config.orientation,
            config.track_style,
            config.thumb_style,
        )?;
        let control = Self::ScrollBar(
            track,
            Scroll {
                target: config.target,
                min_thumb_length: if config.min_thumb_length.is_finite() {
                    config.min_thumb_length.max(0.0)
                } else {
                    16.0
                },
                step: positive(config.step, 40.0),
            },
        );
        control.sync_layout(tree, id);
        Ok(control)
    }

    pub(super) fn focus_target(&self, id: NodeId) -> NodeId {
        match self {
            Self::SplitPane(split) => split.divider,
            _ => id,
        }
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
                Self::ScrollBar(_, scroll) => {
                    tree.can_interact_for_seat(root, seat, scroll.target, Interaction::Restore)
                }
                _ => true,
            }
    }

    /// Synchronizes geometry and semantics after layout and linked scroll changes.
    pub(super) fn sync_layout(&self, tree: &mut UiTree, id: NodeId) {
        if let Self::SplitPane(split) = self {
            split.sync_panes(tree, id);
        }
        let focus = self.focus_target(id);
        if tree.kind(focus).is_none() {
            return;
        }
        let numeric = self.numeric(tree, id);
        let (role, orientation, related, keys) = match self {
            Self::Slider(track, _, _) => {
                let position = fraction(numeric);
                if track.attached(tree, id) {
                    track.place_thumb(
                        tree,
                        if track.orientation == Orientation::Vertical {
                            1.0 - position
                        } else {
                            position
                        },
                        None,
                    );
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
                let page = scroll.page(tree, track.orientation);
                let visible = page / (page + (numeric.max - numeric.min));
                let visible = finite(visible, 1.0);
                if track.attached(tree, id) {
                    track.place_thumb(
                        tree,
                        fraction(numeric),
                        Some((visible, scroll.min_thumb_length)),
                    );
                }
                (
                    SemanticsRole::ScrollBar,
                    track.orientation,
                    Some((scroll.target, tree.kind(scroll.target).is_some())),
                    arrow_keys(track.orientation) | ControlKeys::EDGES | ControlKeys::PAGE,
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
            self.cancel_drag(tree, id);
        }
    }

    pub(super) fn set_value(&mut self, tree: &mut UiTree, id: NodeId, value: f64) -> bool {
        self.cancel_if_capture_lost(tree, id);
        value.is_finite() && self.drag().is_none() && self.write_value(tree, id, value)
    }

    pub(super) fn semantic_value(&mut self, tree: &mut UiTree, id: NodeId, value: f64) -> bool {
        self.cancel_if_capture_lost(tree, id);
        value.is_finite()
            && self.drag().is_none()
            && self.commit(tree, id, value, ChangeSource::Programmatic)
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
                    InputEvent::KeyDown { stroke, .. } => self.key_value(tree, id, &stroke.key),
                    InputEvent::Navigate { direction, .. } => {
                        self.key_value(tree, id, &KeyCode::Arrow(*direction))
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
            let value = numeric.value + delta * scroll.page(tree, track.orientation);
            self.commit(tree, id, value, pointer.source());
            return true;
        }
        let mut drag = Drag {
            surface,
            pointer,
            start: point,
            grab: None,
            base: numeric.value,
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
                drag.grab = (hit == track.thumb).then_some(coordinate);
                if !self.capture_drag_pointer(tree, id, pointer) {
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
            Self::Slider(..) | Self::SplitPane(_) => tree.capture_edit_pointer(spec),
            Self::ScrollBar(..) => tree.capture_pointer(spec),
        }
    }

    fn move_drag(&mut self, tree: &mut UiTree, id: NodeId, drag: Drag, point: [f32; 2]) {
        let numeric = self.numeric(tree, id);
        let value = match self {
            Self::SplitPane(split) => split.pointer_ratio(tree, id, point, drag),
            Self::Slider(track, _, _) => track.pointer_value(
                tree,
                point,
                drag,
                numeric,
                track.orientation == Orientation::Vertical,
            ),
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

    fn cancel_drag(&mut self, tree: &mut UiTree, id: NodeId) {
        let Some(drag) = self.drag().take() else {
            return;
        };
        let focus = self.focus_target(id);
        let _ = tree.release_pointer_capture(drag.pointer, focus);
        if drag.active {
            self.set_active(tree, id, false);
            self.apply_value(tree, drag.base);
            self.emit_value(
                tree,
                id,
                drag.base,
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
                track.attached(tree, id) && tree.kind(scroll.target).is_some()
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
        if value == numeric.value {
            return false;
        }
        let changed = self.apply_value(tree, value);
        if changed {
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
            Self::ScrollBar(track, scroll) => {
                let mut offset = tree.scroll_offset(scroll.target);
                offset[axis(track.orientation)] = value as f32;
                tree.set_scroll_offset(scroll.target, offset)
            }
        }
    }

    fn numeric(&self, tree: &UiTree, id: NodeId) -> SemanticsNumeric {
        match self {
            Self::Slider(_, numeric, _) => *numeric,
            Self::SplitPane(split) => split.numeric(tree, id),
            Self::ScrollBar(track, scroll) => {
                let axis = axis(track.orientation);
                let limit = f64::from(tree.scroll_limit(scroll.target)[axis]);
                SemanticsNumeric {
                    value: f64::from(tree.scroll_offset(scroll.target)[axis])
                        .clamp(limit.min(0.0), limit.max(0.0)),
                    min: limit.min(0.0),
                    max: limit.max(0.0),
                    step: scroll.step,
                }
            }
        }
    }

    fn key_value(&self, tree: &UiTree, id: NodeId, key: &KeyCode) -> Option<f64> {
        use KeyCode::{Arrow, End, Home, PageDown, PageUp};
        use NavDirection::{Down, Left, Right, Up};
        let numeric = self.numeric(tree, id);
        let step = numeric.step;
        let delta = match (self, key) {
            (_, Home) => return Some(numeric.min),
            (_, End) => return Some(numeric.max),
            (Self::Slider(..), Arrow(Up | Right)) => step,
            (Self::Slider(..), Arrow(Down | Left)) => -step,
            (Self::Slider(..), PageUp) => 10.0 * step,
            (Self::Slider(..), PageDown) => -10.0 * step,
            (Self::SplitPane(split), Arrow(direction)) => {
                physical_step(split.orientation, *direction)? * step * split.direction(tree)
            }
            (Self::ScrollBar(track, _), Arrow(direction)) => {
                physical_step(track.orientation, *direction)? * step
            }
            (Self::ScrollBar(track, scroll), PageUp) => -scroll.page(tree, track.orientation),
            (Self::ScrollBar(track, scroll), PageDown) => scroll.page(tree, track.orientation),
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
        let path = match self {
            Self::Slider(_, _, path) => *path,
            Self::SplitPane(split) => split.path,
            Self::ScrollBar(..) => None,
        };
        emit(
            tree,
            id,
            path,
            EditMode::Absolute(UiValue::F64(value)),
            phase,
            source,
        );
    }
}

impl Track {
    fn mount(
        tree: &mut UiTree,
        id: NodeId,
        orientation: Orientation,
        track_style: NodeStyle,
        thumb_style: NodeStyle,
    ) -> Result<Self, TreeError> {
        tree.node_mut(id)
            .and_then(|mut node| node.edit_style(|style| style.focusable = true))?;
        tree.set_control_activation(id, true);
        tree.set_touch_drag(id, true);
        let non_focusable = |style: &mut NodeStyle| {
            style.focusable = false;
            style.tab_index = None;
        };
        let node = tree.spawn_child(id, NodeKind::Box, track_style.with(non_focusable))?;
        let thumb = tree.spawn_child(
            node,
            NodeKind::Box,
            thumb_style.with(|style| {
                non_focusable(style);
                style.position = Position::Absolute;
            }),
        )?;
        Ok(Self {
            node,
            thumb,
            orientation,
            drag: None,
        })
    }

    fn attached(&self, tree: &UiTree, id: NodeId) -> bool {
        is_part(tree, id, self.node) && is_part(tree, self.node, self.thumb)
    }

    fn place_thumb(&self, tree: &mut UiTree, position: f64, proportional: Option<(f64, f32)>) {
        let (Some(track), Some(thumb)) = (tree.bounds(self.node), tree.bounds(self.thumb)) else {
            return;
        };
        let [start, extent] = segment(track, self.orientation);
        let [_, thumb_extent] = segment(thumb, self.orientation);
        let length = proportional.map_or(thumb_extent, |(visible, min)| {
            (extent * visible as f32).max(min).min(extent)
        });
        let origin = (f64::from(start) + f64::from((extent - length).max(0.0)) * position) as f32;
        let rect = match self.orientation {
            Orientation::Horizontal => Rect::new(
                origin,
                track.y + (track.height - thumb.height) * 0.5,
                length,
                thumb.height,
            ),
            Orientation::Vertical => Rect::new(
                track.x + (track.width - thumb.width) * 0.5,
                origin,
                thumb.width,
                length,
            ),
        };
        // The thumb is absolute, so moving it never changes the surrounding layout.
        tree.node_mut(self.thumb)
            .and_then(|mut node| node.set_bounds(rect))
            .unwrap_or_default();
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
        tree.bounds(self.target).map_or(0.0, |rect| {
            f64::from(segment(rect, orientation)[1]).max(0.0)
        })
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
