use fret_canvas::{
    BezierCurve, CanvasCmd, CurveKeyId, CurveSnapshot, EditTransaction, GradientInterpolation,
    GradientRamp, GradientSnapshot, GradientStop, GradientStopId, Painter2D, Stroke, TangentMode,
    TangentSide, ViewPanner,
};
use fret_core::{
    DirtyFlags, InputDeviceId, InputEvent, KeyCode, NavDirection, NodeId, NodeStyle, PointerButton,
    PointerId, TransactionSink, UiTree,
    behaviors::Interaction,
    input::{KeyStroke, PointerCapture, PointerLockCursor},
    paint::{PaintOverlay, PaintOverlayContext},
};
use fret_render::{
    BorderWidths, ClipShape, Color, DrawCmd, DrawList, Gradient, GradientColorSpace,
    GradientStop as PaintStop, QuadDecoration, QuadPaint, Rect,
};

const INSET: f32 = 10.0;
const HIT_RADIUS: f32 = 8.0;
const MAX_EDITS: usize = 64;

#[derive(Debug)]
pub(super) struct CanvasEditors {
    curve_plot: NodeId,
    gradient_ramp: NodeId,
    pub(super) curve: BezierCurve,
    pub(super) gradient: GradientRamp,
    view: CurveView,
    curve_selection: Option<CurvePoint>,
    stop_selection: Option<GradientStopId>,
    capture: Option<Capture>,
    curve_history: History<CurveSnapshot>,
    gradient_history: History<GradientSnapshot>,
    painter: Painter2D,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pane {
    Curve,
    Gradient,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CurvePoint {
    Key(CurveKeyId),
    Handle(CurveKeyId, TangentSide),
}

impl CurvePoint {
    fn key(self) -> CurveKeyId {
        match self {
            Self::Key(id) | Self::Handle(id, _) => id,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Drag {
    Curve(CurvePoint, [f64; 2]),
    Gradient(GradientStopId, f32),
    Pan,
}

impl Drag {
    fn pane(self) -> Pane {
        match self {
            Self::Curve(..) | Self::Pan => Pane::Curve,
            Self::Gradient(..) => Pane::Gradient,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Capture {
    device: InputDeviceId,
    id: PointerId,
    button: PointerButton,
    drag: Drag,
}

impl CanvasEditors {
    pub(super) fn new(curve_plot: NodeId, gradient_ramp: NodeId) -> Self {
        let mut curve = BezierCurve::new(0.0..=1.0, 0.0..=1.0).expect("valid curve ranges");
        let start = curve.add_key([0.0, 0.12]).expect("unique key");
        let middle = curve.add_key([0.48, 0.60]).expect("unique key");
        let end = curve.add_key([1.0, 0.88]).expect("unique key");
        curve.set_tangent_mode(start, TangentMode::Broken);
        curve.drag_tangent(start, TangentSide::Out, [0.19, 0.0]);
        curve.set_tangent_mode(end, TangentMode::Broken);
        curve.drag_tangent(end, TangentSide::In, [-0.17, 0.0]);

        // The initial gradient is editable document content. The skin supplies the chrome.
        let mut gradient = GradientRamp::new(
            Color::from_srgb8(51, 91, 179, 255),
            Color::from_srgb8(250, 184, 94, 255),
        )
        .expect("valid ramp colors");
        let stop = gradient.add_stop(0.46).expect("finite stop offset");
        gradient.set_color(stop, Color::from_srgb8(180, 91, 151, 255));
        gradient.set_interpolation(GradientInterpolation::Oklab);

        Self {
            curve_plot,
            gradient_ramp,
            curve,
            gradient,
            view: CurveView::default(),
            curve_selection: Some(CurvePoint::Key(middle)),
            stop_selection: Some(stop),
            capture: None,
            curve_history: History::default(),
            gradient_history: History::default(),
            painter: Painter2D::new(),
        }
    }

    /// Call from the host's pre-dispatch hook. An owned gesture continues outside the pane.
    pub(super) fn input(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        device: InputDeviceId,
        event: &InputEvent,
    ) -> Option<NodeId> {
        if self.lost_capture(tree) {
            let node = self.end_drag(tree, false);
            if let Some(node) = node {
                tree.mark_dirty(node, DirtyFlags::PAINT);
            }
        }
        let node = if let Some(capture) = self.capture {
            self.captured_input(tree, device, event, capture)
        } else {
            match *event {
                InputEvent::PointerDown { id, button, point } => {
                    self.begin_drag(tree, root, device, id, button, point)
                }
                InputEvent::Wheel { id, point, .. }
                | InputEvent::TrackpadScroll { id, point, .. } => {
                    let point = self.curve_pointer(tree, root, device, id, point)?;
                    let [_, delta] = event.scroll_delta()?;
                    (delta != 0.0
                        && self
                            .view
                            .panner
                            .zoom_wheel(point.map(f64::from), -f64::from(delta)))
                    .then_some(self.curve_plot)
                }
                InputEvent::Pinch {
                    pointer,
                    position,
                    delta,
                    ..
                } => {
                    let point = self.curve_pointer(tree, root, device, pointer, position)?;
                    self.view
                        .panner
                        .zoom_pinch(point.map(f64::from), delta)
                        .then_some(self.curve_plot)
                }
                InputEvent::KeyDown { ref stroke, repeat } => {
                    let node = tree.focused()?;
                    let pane = self.pane(node)?;
                    if !tree.can_interact_in(root, node, Interaction::Edit) {
                        return None;
                    }
                    self.keyboard(tree, pane, stroke, repeat).then_some(node)
                }
                _ => None,
            }
        }?;
        tree.mark_dirty(node, DirtyFlags::PAINT);
        Some(node)
    }

    fn node(&self, pane: Pane) -> NodeId {
        match pane {
            Pane::Curve => self.curve_plot,
            Pane::Gradient => self.gradient_ramp,
        }
    }

    fn pane(&self, node: NodeId) -> Option<Pane> {
        if node == self.curve_plot {
            Some(Pane::Curve)
        } else if node == self.gradient_ramp {
            Some(Pane::Gradient)
        } else {
            None
        }
    }

    fn curve_pointer(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        device: InputDeviceId,
        id: PointerId,
        point: [f32; 2],
    ) -> Option<[f32; 2]> {
        let node = self.curve_plot;
        if tree.pointer_capture_for_device(device, id).is_some()
            || tree.drag_session().is_some_and(|drag| drag.pointer() == id)
            || tree.hit_test(root, point) != Some(node)
            || !tree.can_interact_in(root, node, Interaction::Pointer)
        {
            return None;
        }
        let (bounds, local) = pane_point(tree, node, point)?;
        self.view.resize(bounds);
        Some(local)
    }

    fn begin_drag(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        device: InputDeviceId,
        id: PointerId,
        button: PointerButton,
        point: [f32; 2],
    ) -> Option<NodeId> {
        let node = tree.hit_test(root, point)?;
        let pane = self.pane(node)?;
        let (bounds, local) = pane_point(tree, node, point)?;
        if tree.pointer_capture_for_device(device, id).is_some()
            || !(button == PointerButton::Primary
                || button == PointerButton::Middle && pane == Pane::Curve)
            || !tree.capture_controller_edit_pointer_for_device(
                device,
                PointerCapture {
                    id,
                    button,
                    target: node,
                    pointer_lock: false,
                    cancel_on_escape: true,
                },
                PointerLockCursor::Hidden,
            )
        {
            return None;
        }
        let _ = tree.set_focus_in(root, node);
        let drag = match (pane, button) {
            (Pane::Curve, PointerButton::Middle) => {
                self.view.resize(bounds);
                self.view
                    .panner
                    .begin_pan_for_device(device, id, button, local.map(f64::from), false)
                    .then_some(Drag::Pan)
            }
            (Pane::Curve, _) => {
                self.view.resize(bounds);
                self.start_curve_edit(local)
            }
            (Pane::Gradient, _) => self.start_gradient_edit(bounds, local),
        };
        if let Some(drag) = drag {
            self.capture = Some(Capture {
                device,
                id,
                button,
                drag,
            });
        } else {
            let _ = tree.release_pointer_capture_for_device(device, id, node);
        }
        Some(node)
    }

    fn start_curve_edit(&mut self, point: [f32; 2]) -> Option<Drag> {
        let position = self.view.data(point);
        let hit = curve_points(&self.curve, self.curve_selection)
            .filter_map(|(target, data)| {
                let distance = distance(self.view.point(data), point);
                (distance <= HIT_RADIUS).then_some((target, data, distance))
            })
            .min_by(|a, b| a.2.total_cmp(&b.2));
        if !self.curve.begin_gesture() {
            return None;
        }
        let target = if let Some((target, data, _)) = hit {
            Some((
                target,
                std::array::from_fn(|axis| data[axis] - position[axis]),
            ))
        } else {
            self.curve
                .add_key(position.map(|value| value as f32))
                .map(|id| (CurvePoint::Key(id), [0.0; 2]))
        };
        let Some((target, offset)) = target else {
            self.curve.rollback_gesture();
            return None;
        };
        self.curve_selection = Some(target);
        Some(Drag::Curve(target, offset))
    }

    fn start_gradient_edit(&mut self, bounds: Rect, point: [f32; 2]) -> Option<Drag> {
        let track = gradient_track(bounds);
        let offset = gradient_offset(track, point[0]);
        let stops = self.gradient.stops();
        let selected = stops
            .iter()
            .find(|stop| Some(stop.id) == self.stop_selection);
        let hit = selected
            .into_iter()
            .chain(stops.iter().rev())
            .filter(|stop| (stop_x(track, stop.offset) - point[0]).abs() <= HIT_RADIUS)
            .min_by(|a, b| {
                let distance = |position| (stop_x(track, position) - point[0]).abs();
                distance(a.offset).total_cmp(&distance(b.offset))
            })
            .copied();
        if !self.gradient.begin_gesture() {
            return None;
        }
        let target = if let Some(stop) = hit {
            Some((stop.id, stop.offset - offset))
        } else {
            self.gradient.add_stop(offset).map(|id| (id, 0.0))
        };
        let Some((target, offset)) = target else {
            self.gradient.rollback_gesture();
            return None;
        };
        self.stop_selection = Some(target);
        Some(Drag::Gradient(target, offset))
    }

    fn captured_input(
        &mut self,
        tree: &mut UiTree,
        device: InputDeviceId,
        event: &InputEvent,
        capture: Capture,
    ) -> Option<NodeId> {
        let node = self.node(capture.drag.pane());
        let owns = |id| (capture.device, capture.id) == (device, id);
        match *event {
            InputEvent::PointerMove { id, point, .. } if owns(id) => {
                self.update_drag(tree, node, capture.drag, point);
                Some(node)
            }
            InputEvent::PointerUp { id, button, point } if owns(id) && button == capture.button => {
                self.update_drag(tree, node, capture.drag, point);
                self.end_drag(tree, true)
            }
            InputEvent::PointerDown {
                id,
                button: PointerButton::Secondary,
                ..
            }
            | InputEvent::PointerCancel { id }
                if owns(id) =>
            {
                self.end_drag(tree, false)
            }
            InputEvent::KeyDown { ref stroke, .. } if stroke.key == KeyCode::Escape => {
                self.end_drag(tree, false)
            }
            InputEvent::WindowFocus(false) => {
                self.end_drag(tree, false);
                tree.mark_dirty(node, DirtyFlags::PAINT);
                None
            }
            _ => None,
        }
    }

    fn update_drag(&mut self, tree: &UiTree, node: NodeId, drag: Drag, point: [f32; 2]) {
        let Some((bounds, point)) = pane_point(tree, node, point) else {
            return;
        };
        match drag {
            Drag::Curve(target, offset) => {
                self.view.resize(bounds);
                let data = self.view.data(point);
                self.move_curve_point(
                    target,
                    std::array::from_fn(|axis| data[axis] + offset[axis]),
                );
            }
            Drag::Gradient(id, offset) => {
                self.gradient.set_offset(
                    id,
                    gradient_offset(gradient_track(bounds), point[0]) + offset,
                );
            }
            Drag::Pan => {
                if let Some(capture) = self.capture {
                    self.view.panner.update_pan_for_device(
                        capture.device,
                        capture.id,
                        point.map(f64::from),
                    );
                }
            }
        }
    }

    fn move_curve_point(&mut self, target: CurvePoint, position: [f64; 2]) -> bool {
        match target {
            CurvePoint::Key(id) => self.curve.drag_key(id, position.map(|value| value as f32)),
            CurvePoint::Handle(id, side) => {
                let Some(key) = self.curve.keys().iter().find(|key| key.id == id).copied() else {
                    return false;
                };
                let Some(handle) =
                    curve_handles(&self.curve, id)[usize::from(side == TangentSide::Out)]
                else {
                    return false;
                };
                let position = [position[0].clamp(0.0, 1.0), position[1].clamp(-0.5, 1.5)];
                if (position[0] - handle[0])
                    .abs()
                    .max((position[1] - handle[1]).abs())
                    < 1e-6
                {
                    return false;
                }
                if matches!(key.mode, TangentMode::Auto | TangentMode::Linear) {
                    self.curve.set_tangent_mode(id, TangentMode::Broken);
                }
                let offset =
                    std::array::from_fn(|axis| position[axis] - f64::from(key.position[axis]));
                self.curve.drag_tangent(id, side, offset)
            }
        }
    }

    fn lost_capture(&self, tree: &UiTree) -> bool {
        self.capture.is_some_and(|capture| {
            tree.pointer_capture_for_device(capture.device, capture.id)
                .is_none_or(|owner| owner.target != self.node(capture.drag.pane()))
        })
    }

    fn end_drag(&mut self, tree: &mut UiTree, commit: bool) -> Option<NodeId> {
        let capture = self.capture?;
        let node = self.node(capture.drag.pane());
        let _ = tree.release_pointer_capture_for_device(capture.device, capture.id, node);
        self.finish_drag(commit);
        Some(node)
    }

    fn finish_drag(&mut self, commit: bool) {
        let Some(capture) = self.capture.take() else {
            return;
        };
        match (capture.drag, commit) {
            (Drag::Curve(..), _) => self.settle_curve_edit(commit),
            (Drag::Gradient(..), _) => self.settle_gradient_edit(commit),
            (Drag::Pan, true) => {
                self.view
                    .panner
                    .end_pan_for_device(capture.device, capture.id, capture.button);
            }
            (Drag::Pan, false) => {
                self.view
                    .panner
                    .cancel_pan_for_device(capture.device, capture.id);
            }
        }
        self.reconcile_selection();
    }

    fn settle_curve_edit(&mut self, commit: bool) {
        if commit
            && self
                .curve
                .pending_transaction()
                .is_none_or(|edit| self.curve_history.apply(edit).is_ok())
        {
            self.curve.finalize_gesture();
        } else {
            self.curve.rollback_gesture();
        }
    }

    fn settle_gradient_edit(&mut self, commit: bool) {
        if commit
            && self
                .gradient
                .pending_transaction()
                .is_none_or(|edit| self.gradient_history.apply(edit).is_ok())
        {
            self.gradient.finalize_gesture();
        } else {
            self.gradient.rollback_gesture();
        }
    }

    fn reconcile_selection(&mut self) {
        self.curve_selection = self
            .curve_selection
            .filter(|target| self.curve.keys().iter().any(|key| key.id == target.key()))
            .or_else(|| self.curve.keys().first().map(|key| CurvePoint::Key(key.id)));
        self.stop_selection = self
            .stop_selection
            .filter(|&id| self.gradient.stops().iter().any(|stop| stop.id == id))
            .or_else(|| self.gradient.stops().first().map(|stop| stop.id));
    }

    fn keyboard(&mut self, tree: &UiTree, pane: Pane, stroke: &KeyStroke, repeat: bool) -> bool {
        let modifiers = stroke.modifiers;
        if tree.shortcut_platform().is_primary(modifiers) && character(&stroke.key, "z") {
            match pane {
                Pane::Curve => {
                    if let Some(snapshot) = self.curve_history.step(modifiers.shift) {
                        self.curve.restore(snapshot);
                    }
                }
                Pane::Gradient => {
                    if let Some(snapshot) = self.gradient_history.step(modifiers.shift) {
                        self.gradient.restore(snapshot);
                    }
                }
            }
            self.reconcile_selection();
            return true;
        }
        if modifiers.ctrl || modifiers.meta || modifiers.alt {
            return false;
        }
        let step = if modifiers.shift { 0.05 } else { 0.01 };
        let handled = match pane {
            Pane::Curve => {
                if let Some(bounds) = tree.bounds(self.curve_plot) {
                    self.view.resize(bounds);
                }
                self.curve_keyboard(&stroke.key, step, repeat)
            }
            Pane::Gradient => self.gradient_keyboard(&stroke.key, step, repeat),
        };
        self.reconcile_selection();
        handled
    }

    fn curve_keyboard(&mut self, key: &KeyCode, step: f64, repeat: bool) -> bool {
        if self
            .view
            .panner
            .fit_on_key(key, Some(self.view.data_bounds()), 0.0)
        {
            return true;
        }
        if let Some(next) = step_selection(
            key,
            self.curve.keys().iter().map(|key| key.id),
            self.curve_selection.map(CurvePoint::key),
        ) {
            self.curve_selection = Some(CurvePoint::Key(next));
            return true;
        }
        let delta = arrow_delta(key);
        if delta.is_none()
            && (repeat || !matches!(key, KeyCode::Insert | KeyCode::Delete) && !character(key, "m"))
        {
            return false;
        }
        if !self.curve.begin_gesture() {
            return false;
        }
        if let Some(delta) = delta {
            let selected = curve_points(&self.curve, self.curve_selection)
                .find(|(target, _)| Some(*target) == self.curve_selection);
            if let Some((target, position)) = selected {
                self.move_curve_point(
                    target,
                    std::array::from_fn(|axis| position[axis] + delta[axis] * step),
                );
            }
        } else if *key == KeyCode::Insert {
            let x = self
                .curve
                .keys()
                .windows(2)
                .max_by(|a, b| {
                    (a[1].position[0] - a[0].position[0])
                        .total_cmp(&(b[1].position[0] - b[0].position[0]))
                })
                .map_or(0.5, |pair| {
                    pair[0].position[0].midpoint(pair[1].position[0])
                });
            self.curve_selection = self
                .curve
                .add_key([x, self.curve.sample(x)])
                .map(CurvePoint::Key)
                .or(self.curve_selection);
        } else if let Some(id) = self.curve_selection.map(CurvePoint::key) {
            if *key == KeyCode::Delete && self.curve.keys().len() > 2 {
                self.curve.delete_key(id);
            } else if character(key, "m")
                && let Some(key) = self.curve.keys().iter().find(|key| key.id == id)
            {
                let mode = match key.mode {
                    TangentMode::Auto => TangentMode::Linked,
                    TangentMode::Linked => TangentMode::Broken,
                    TangentMode::Broken => TangentMode::Linear,
                    TangentMode::Linear => TangentMode::Auto,
                };
                self.curve.set_tangent_mode(id, mode);
            }
        }
        self.settle_curve_edit(true);
        true
    }

    fn gradient_keyboard(&mut self, key: &KeyCode, step: f64, repeat: bool) -> bool {
        if let Some(next) = step_selection(
            key,
            self.gradient.stops().iter().map(|stop| stop.id),
            self.stop_selection,
        ) {
            self.stop_selection = Some(next);
            return true;
        }
        let delta = arrow_delta(key)
            .map(|delta| delta[0])
            .filter(|delta| *delta != 0.0);
        if delta.is_none()
            && (repeat || !matches!(key, KeyCode::Insert | KeyCode::Delete) && !character(key, "i"))
        {
            return false;
        }
        if !self.gradient.begin_gesture() {
            return false;
        }
        if let Some(delta) = delta {
            if let Some(stop) = self
                .gradient
                .stops()
                .iter()
                .find(|stop| Some(stop.id) == self.stop_selection)
            {
                self.gradient
                    .set_offset(stop.id, stop.offset + (delta * step) as f32);
            }
        } else if *key == KeyCode::Insert {
            let offset = self
                .gradient
                .stops()
                .windows(2)
                .max_by(|a, b| (a[1].offset - a[0].offset).total_cmp(&(b[1].offset - b[0].offset)))
                .map_or(0.5, |pair| pair[0].offset.midpoint(pair[1].offset));
            self.stop_selection = self.gradient.add_stop(offset).or(self.stop_selection);
        } else if *key == KeyCode::Delete {
            if let Some(id) = self.stop_selection {
                self.gradient.delete_stop(id);
            }
        } else if character(key, "i") {
            let mode = match self.gradient.interpolation() {
                GradientInterpolation::LinearRgb => GradientInterpolation::Oklab,
                GradientInterpolation::Oklab => GradientInterpolation::Step,
                GradientInterpolation::Step => GradientInterpolation::LinearRgb,
            };
            self.gradient.set_interpolation(mode);
        }
        self.settle_gradient_edit(true);
        true
    }
}

impl PaintOverlay for CanvasEditors {
    fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
        (self.pane(node).is_some() && bounds.width > 2.0 * INSET && bounds.height > 2.0 * INSET)
            .then_some(bounds)
    }

    fn paint(&mut self, tree: &UiTree, context: PaintOverlayContext, out: &mut DrawList) {
        let Some(pane) = self.pane(context.node) else {
            return;
        };
        let Some(style) = tree.style(context.node) else {
            return;
        };
        let bounds = context.bounds;
        if self.bounds(context.node, bounds).is_none() {
            return;
        }
        if self.lost_capture(tree) {
            self.finish_drag(false);
        }
        self.painter.clear();
        let inner = Rect::new(
            bounds.x + 1.0,
            bounds.y + 1.0,
            bounds.width - 2.0,
            bounds.height - 2.0,
        );
        out.push(DrawCmd::PushClip(ClipShape::rect(inner)));
        match pane {
            Pane::Curve => self.paint_curve(bounds, &style, context.opacity),
            Pane::Gradient => self.paint_ramp(bounds, &style, context.opacity, out),
        }
        self.painter.emit_draw_list(out, 0.35);
        out.push(DrawCmd::PopClip);
    }
}

impl CanvasEditors {
    fn paint_curve(&mut self, bounds: Rect, style: &NodeStyle, opacity: f32) {
        self.view.resize(bounds);
        let origin = [bounds.x, bounds.y];
        let point = |data| translate(self.view.point(data), origin);
        let plot = self.view.plot;
        let zoom = self.view.panner.zoom() as f32;
        let ink = style.text_color.modulate_alpha(opacity);
        let neutral = style.border_color.modulate_alpha(opacity);
        self.painter.push(CanvasCmd::Grid {
            rect: plot.translated(origin),
            spacing_x: plot.width * zoom / 4.0,
            spacing_y: plot.height * zoom / 4.0,
            origin: point([0.0, 1.0]),
            major_every: 4,
            minor_color: neutral.modulate_alpha(0.55),
            major_color: neutral,
            line_width: 1.0,
        });
        for key in self.curve.keys() {
            if let Some(segment) = self.curve.segment(key.id) {
                let [p0, p1, p2, p3] = segment.map(point);
                self.painter.push(CanvasCmd::CubicBezier {
                    p0,
                    p1,
                    p2,
                    p3,
                    stroke_width: 2.0,
                    color: ink,
                });
            }
        }
        if let Some(selected) = self.curve_selection
            && let Some(key) = self
                .curve
                .keys()
                .iter()
                .find(|key| key.id == selected.key())
        {
            let base = point(key.position.map(f64::from));
            for (side, handle) in [TangentSide::In, TangentSide::Out]
                .into_iter()
                .zip(curve_handles(&self.curve, key.id))
            {
                if let Some(handle) = handle {
                    let center = point(handle);
                    line(&mut self.painter, [base, center], ink.modulate_alpha(0.7));
                    marker(
                        &mut self.painter,
                        center,
                        3.0,
                        style.background.modulate_alpha(opacity),
                        ink,
                        selected == CurvePoint::Handle(key.id, side),
                    );
                }
            }
        }
        for key in self.curve.keys() {
            let selected = self
                .curve_selection
                .is_some_and(|target| target.key() == key.id);
            marker(
                &mut self.painter,
                point(key.position.map(f64::from)),
                4.0,
                style.background.modulate_alpha(opacity),
                ink,
                selected,
            );
        }
    }

    fn paint_ramp(&mut self, bounds: Rect, style: &NodeStyle, opacity: f32, out: &mut DrawList) {
        let track = gradient_track(bounds).translated([bounds.x, bounds.y]);
        let ink = style.text_color.modulate_alpha(opacity);
        draw_gradient(out, &self.gradient, track, opacity);
        let bottom = track.y + track.height;
        let draw_stop = |painter: &mut Painter2D, stop: &GradientStop| {
            let center = [stop_x(track, stop.offset), bottom + 8.0];
            let selected = self.stop_selection == Some(stop.id);
            line(painter, [[center[0], bottom - 2.0], center], ink);
            marker(
                painter,
                center,
                4.0,
                stop.color.modulate_alpha(opacity),
                ink,
                selected,
            );
        };
        let mut selected = None;
        for stop in self.gradient.stops() {
            if self.stop_selection == Some(stop.id) {
                selected = Some(stop);
            } else {
                draw_stop(&mut self.painter, stop);
            }
        }
        if let Some(stop) = selected {
            draw_stop(&mut self.painter, stop);
        }
    }
}

fn draw_gradient(out: &mut DrawList, gradient: &GradientRamp, track: Rect, opacity: f32) {
    let stops = gradient.stops();
    let mode = gradient.interpolation();
    let color_space = match mode {
        GradientInterpolation::LinearRgb | GradientInterpolation::Step => {
            GradientColorSpace::Linear
        }
        GradientInterpolation::Oklab => GradientColorSpace::Oklab,
    };
    let mut previous = (0.0, stops[0].color);
    let end = (1.0, stops[stops.len() - 1].color);
    // A quad per interval preserves hard edges at coincident stops and works beyond the
    // stock quad's single-gradient stop limit.
    for next in stops
        .iter()
        .map(|stop| (stop.offset, stop.color))
        .chain(std::iter::once(end))
    {
        let (start, first) = previous;
        let (end, last) = next;
        previous = next;
        let x = stop_x(track, start);
        let width = stop_x(track, end) - x;
        if width <= 0.0 {
            continue;
        }
        let decoration = (first != last && mode != GradientInterpolation::Step).then(|| {
            out.push_decoration(&QuadDecoration {
                gradient: Some(Gradient::Linear {
                    angle: 0.0,
                    stops: [
                        PaintStop {
                            color: first,
                            offset: 0.0,
                        },
                        PaintStop {
                            color: last,
                            offset: 1.0,
                        },
                    ]
                    .into_iter()
                    .collect(),
                    color_space,
                }),
                ..QuadDecoration::default()
            })
        });
        out.push_quad(
            Rect::new(x, track.y, width, track.height),
            first,
            BorderWidths::default(),
            opacity,
            QuadPaint {
                decoration,
                ..QuadPaint::default()
            },
        );
    }
}

#[derive(Debug)]
struct CurveView {
    plot: Rect,
    panner: ViewPanner,
}

impl Default for CurveView {
    fn default() -> Self {
        let plot = Rect::new(INSET, INSET, 1.0, 1.0);
        let mut panner = ViewPanner::new(plot, 0.75, 16.0).expect("valid curve viewport");
        panner.set_view([0.5; 2], 1.0);
        Self { plot, panner }
    }
}

impl CurveView {
    fn resize(&mut self, bounds: Rect) {
        let plot = Rect::new(
            INSET,
            INSET,
            bounds.width - 2.0 * INSET,
            bounds.height - 2.0 * INSET,
        );
        if self.plot != plot && self.panner.set_pane(plot) {
            let [x, y] = self.panner.center();
            let zoom = self.panner.zoom();
            let center = [
                x * f64::from(plot.width / self.plot.width),
                y * f64::from(plot.height / self.plot.height),
            ];
            self.plot = plot;
            self.panner.set_pan_bounds(Some(self.data_bounds()));
            self.panner.set_view(center, zoom);
        }
    }

    fn data_bounds(&self) -> Rect {
        Rect::new(0.0, 0.0, self.plot.width, self.plot.height)
    }

    fn point(&self, [x, y]: [f64; 2]) -> [f32; 2] {
        self.panner
            .data_to_screen([
                x * f64::from(self.plot.width),
                (1.0 - y) * f64::from(self.plot.height),
            ])
            .map(|value| value as f32)
    }

    fn data(&self, point: [f32; 2]) -> [f64; 2] {
        let [x, y] = self.panner.screen_to_data(point.map(f64::from));
        [
            x / f64::from(self.plot.width),
            1.0 - y / f64::from(self.plot.height),
        ]
    }
}

#[derive(Debug)]
struct History<T> {
    edits: Vec<EditTransaction<T>>,
    cursor: usize,
}

impl<T> Default for History<T> {
    fn default() -> Self {
        Self {
            edits: Vec::new(),
            cursor: 0,
        }
    }
}

impl<T: PartialEq> TransactionSink<EditTransaction<T>> for History<T> {
    type Receipt = ();
    type Rejection = ();

    fn apply(&mut self, edit: EditTransaction<T>) -> Result<(), ()> {
        let current = if self.cursor == 0 {
            self.edits.first().map(|first| &first.before)
        } else {
            Some(&self.edits[self.cursor - 1].after)
        };
        if current.is_some_and(|current| current != &edit.before) {
            return Err(());
        }

        self.edits.truncate(self.cursor);
        if self.edits.len() == MAX_EDITS {
            self.edits.remove(0);
        }
        self.edits.push(edit);
        self.cursor = self.edits.len();
        Ok(())
    }
}

impl<T> History<T> {
    fn step(&mut self, redo: bool) -> Option<&T> {
        if redo {
            let edit = self.edits.get(self.cursor)?;
            self.cursor += 1;
            Some(&edit.after)
        } else {
            self.cursor = self.cursor.checked_sub(1)?;
            Some(&self.edits[self.cursor].before)
        }
    }
}

fn curve_handles(curve: &BezierCurve, id: CurveKeyId) -> [Option<[f64; 2]>; 2] {
    let Some(index) = curve.keys().iter().position(|key| key.id == id) else {
        return [None; 2];
    };
    let incoming = index
        .checked_sub(1)
        .and_then(|left| curve.segment(curve.keys()[left].id))
        .map(|segment| segment[2]);
    let outgoing = curve.segment(id).map(|segment| segment[1]);
    [incoming, outgoing]
}

fn curve_points(
    curve: &BezierCurve,
    selection: Option<CurvePoint>,
) -> impl Iterator<Item = (CurvePoint, [f64; 2])> + '_ {
    let handles = selection.into_iter().flat_map(|selection| {
        let id = selection.key();
        [TangentSide::In, TangentSide::Out]
            .into_iter()
            .zip(curve_handles(curve, id))
            .filter_map(move |(side, position)| Some((CurvePoint::Handle(id, side), position?)))
    });
    curve
        .keys()
        .iter()
        .map(|key| (CurvePoint::Key(key.id), key.position.map(f64::from)))
        .chain(handles)
}

fn pane_point(tree: &UiTree, node: NodeId, point: [f32; 2]) -> Option<(Rect, [f32; 2])> {
    let bounds = tree.bounds(node)?;
    if bounds.width <= 2.0 * INSET || bounds.height <= 2.0 * INSET {
        return None;
    }
    let [x, y] = tree.layout_point(node, point)?;
    Some((bounds, [x - bounds.x, y - bounds.y]))
}

fn gradient_track(bounds: Rect) -> Rect {
    let height = (bounds.height - 2.0 * INSET).min(28.0);
    Rect::new(
        INSET,
        (bounds.height - height - 10.0) * 0.5,
        bounds.width - 2.0 * INSET,
        height,
    )
}

fn gradient_offset(track: Rect, x: f32) -> f32 {
    (x - track.x) / track.width
}
fn stop_x(track: Rect, offset: f32) -> f32 {
    track.x + offset * track.width
}
fn translate([x, y]: [f32; 2], [dx, dy]: [f32; 2]) -> [f32; 2] {
    [x + dx, y + dy]
}
fn distance([x, y]: [f32; 2], [a, b]: [f32; 2]) -> f32 {
    (x - a).hypot(y - b)
}

fn line(painter: &mut Painter2D, points: [[f32; 2]; 2], color: Color) {
    painter.push(CanvasCmd::Polyline {
        points: points.into(),
        stroke_width: 1.0,
        color,
        closed: false,
    });
}

fn marker(
    painter: &mut Painter2D,
    center: [f32; 2],
    radius: f32,
    fill: Color,
    ink: Color,
    selected: bool,
) {
    painter.push(CanvasCmd::Circle {
        center,
        radius: if selected { radius + 1.0 } else { radius },
        fill_color: fill,
        stroke: Some(Stroke {
            width: if selected { 2.0 } else { 1.0 },
            color: ink,
        }),
    });
}

fn character(key: &KeyCode, name: &str) -> bool {
    matches!(key, KeyCode::Character(value) if value.eq_ignore_ascii_case(name))
}

fn arrow_delta(key: &KeyCode) -> Option<[f64; 2]> {
    match key {
        KeyCode::Arrow(NavDirection::Left) => Some([-1.0, 0.0]),
        KeyCode::Arrow(NavDirection::Right) => Some([1.0, 0.0]),
        KeyCode::Arrow(NavDirection::Down) => Some([0.0, -1.0]),
        KeyCode::Arrow(NavDirection::Up) => Some([0.0, 1.0]),
        _ => None,
    }
}

fn step_selection<T: Copy + Eq>(
    key: &KeyCode,
    mut ids: impl DoubleEndedIterator<Item = T>,
    selected: Option<T>,
) -> Option<T> {
    match key {
        KeyCode::Home => ids.next(),
        KeyCode::End => ids.next_back(),
        KeyCode::PageUp => ids
            .rev()
            .skip_while(|&id| Some(id) != selected)
            .nth(1)
            .or(selected),
        KeyCode::PageDown => ids
            .skip_while(|&id| Some(id) != selected)
            .nth(1)
            .or(selected),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::{
        input::{Modifiers, PointerPhase},
        layout::{LayoutPass, ViewportMetrics},
        paint::{PaintCache, extract_draw_list_with_overlay},
        text::TextLayoutCache,
    };
    use fret_data::{DataStore, parse_blueprint, patch::mount_blueprint};

    struct Scene {
        tree: UiTree,
        root: NodeId,
        canvas: CanvasEditors,
    }

    impl Scene {
        fn new() -> Self {
            let mut tree = UiTree::new();
            let mount = mount_blueprint(
                &mut tree,
                &mut DataStore::new(),
                parse_blueprint(
                    r#"
                    @fret(1)

                    template CanvasScene {
                        box {
                            width: 420px
                            height: 112px
                            padding: 10px
                            gap: 10px
                            viewport &curve {
                                key: "curve"
                                width: 195px
                                height: 92px
                                interactive: true
                                focusable: true
                            }
                            viewport &gradient {
                                key: "gradient"
                                width: 195px
                                height: 92px
                                interactive: true
                                focusable: true
                            }
                        }
                    }
                    "#,
                )
                .unwrap(),
                "CanvasScene",
                None,
            )
            .unwrap();
            let root = mount.root();
            let curve = tree.find_by_key(root, "curve").unwrap();
            let gradient = tree.find_by_key(root, "gradient").unwrap();
            tree.layout(LayoutPass::new(ViewportMetrics::new([420.0, 112.0])));
            Self {
                tree,
                root,
                canvas: CanvasEditors::new(curve, gradient),
            }
        }

        fn pointer(&mut self, phase: PointerPhase, point: [f32; 2]) -> Option<NodeId> {
            self.canvas.input(
                &mut self.tree,
                self.root,
                InputDeviceId::DEFAULT,
                &phase.at(PointerId::Mouse, point),
            )
        }

        fn key(&mut self, key: KeyCode, modifiers: Modifiers) -> Option<NodeId> {
            self.canvas.input(
                &mut self.tree,
                self.root,
                InputDeviceId::DEFAULT,
                &InputEvent::KeyDown {
                    stroke: KeyStroke {
                        key,
                        modifiers,
                        physical_key: None,
                    },
                    repeat: false,
                },
            )
        }
    }

    #[test]
    fn curve_handle_drag_cancels_or_commits_one_undo_step() {
        let mut scene = Scene::new();
        let plot = scene.canvas.curve_plot;
        let bounds = scene.tree.bounds(plot).unwrap();
        scene.canvas.view.resize(bounds);
        let original = scene.canvas.curve.keys()[1];
        let handle = scene.canvas.curve.segment(original.id).unwrap()[1];
        let point = translate(scene.canvas.view.point(handle), [bounds.x, bounds.y]);
        let down = PointerPhase::Down(PointerButton::Primary);
        let up = PointerPhase::Up(PointerButton::Primary);

        assert_eq!(scene.pointer(down, point), Some(plot));
        assert_eq!(scene.tree.focused(), Some(plot));
        let moved = translate(point, [6.0, -14.0]);
        assert_eq!(
            scene.pointer(PointerPhase::Move([6.0, -14.0]), moved),
            Some(plot)
        );
        let changed = scene.canvas.curve.keys()[1];
        assert_eq!(changed.position, original.position);
        assert_eq!(changed.mode, TangentMode::Broken);
        assert_ne!(changed.out_tangent, original.out_tangent);
        assert_eq!(scene.key(KeyCode::Escape, Modifiers::default()), Some(plot));
        assert_eq!(scene.canvas.curve.keys()[1], original);
        assert!(scene.tree.pointer_capture(PointerId::Mouse).is_none());

        let outside = [point[0], bounds.y - 12.0];
        assert_eq!(scene.pointer(down, point), Some(plot));
        assert_eq!(
            scene.pointer(PointerPhase::Move([0.0, -16.0]), moved),
            Some(plot)
        );
        assert_eq!(scene.pointer(up, outside), Some(plot));
        assert_eq!(scene.canvas.curve_history.edits.len(), 1);
        assert!(scene.tree.pointer_capture(PointerId::Mouse).is_none());
        let committed = scene.canvas.curve.keys()[1];
        assert_ne!(committed.out_tangent, original.out_tangent);
        let undo = scene.tree.shortcut_platform().primary_modifiers();
        assert_eq!(scene.key(KeyCode::Character("z".into()), undo), Some(plot));
        assert_eq!(scene.canvas.curve.keys()[1], original);
        assert_eq!(
            scene.key(
                KeyCode::Character("z".into()),
                Modifiers {
                    shift: true,
                    ..undo
                }
            ),
            Some(plot)
        );
        assert_eq!(scene.canvas.curve.keys()[1], committed);
    }

    #[test]
    fn gradient_stop_keeps_its_identity_when_dragged_across_another_stop() {
        let mut scene = Scene::new();
        let ramp = scene.canvas.gradient_ramp;
        let bounds = scene.tree.bounds(ramp).unwrap();
        let track = gradient_track(bounds).translated([bounds.x, bounds.y]);
        let point = |offset| [stop_x(track, offset), track.y + track.height + 8.0];
        let down = PointerPhase::Down(PointerButton::Primary);
        let up = PointerPhase::Up(PointerButton::Primary);
        let original = scene.canvas.gradient.stops()[1];

        assert_eq!(scene.pointer(down, point(0.72)), Some(ramp));
        assert_eq!(scene.pointer(up, point(0.72)), Some(ramp));
        let added = scene.canvas.gradient.stops()[2];
        assert!((added.offset - 0.72).abs() < 1e-5);

        assert_eq!(scene.pointer(down, point(original.offset)), Some(ramp));
        assert_eq!(scene.pointer(up, point(0.88)), Some(ramp));
        assert_eq!(scene.canvas.gradient.stops()[1], added);
        let moved = scene.canvas.gradient.stops()[2];
        assert_eq!(moved.id, original.id);
        assert_eq!(moved.color, original.color);
        assert!((moved.offset - 0.88).abs() < 1e-5);

        assert_eq!(
            scene.key(KeyCode::Arrow(NavDirection::Left), Modifiers::default()),
            Some(ramp)
        );
        assert!((scene.canvas.gradient.stops()[2].offset - 0.87).abs() < 1e-5);
        let undo = scene.tree.shortcut_platform().primary_modifiers();
        scene.key(KeyCode::Character("z".into()), undo);
        assert_eq!(scene.canvas.gradient.stops()[2], moved);
        scene.key(KeyCode::Character("z".into()), undo);
        assert_eq!(scene.canvas.gradient.stops()[1], original);
        assert_eq!(scene.canvas.gradient.stops()[2], added);
    }

    #[test]
    fn rejected_gradient_drag_restores_begin_and_preserves_redo() {
        let mut scene = Scene::new();
        let ramp = scene.canvas.gradient_ramp;
        let bounds = scene.tree.bounds(ramp).unwrap();
        let track = gradient_track(bounds).translated([bounds.x, bounds.y]);
        let point = |offset| [stop_x(track, offset), track.y + track.height + 8.0];
        let down = PointerPhase::Down(PointerButton::Primary);
        let up = PointerPhase::Up(PointerButton::Primary);
        let start = point(scene.canvas.gradient.stops()[1].offset);
        let end = point(0.8);

        assert_eq!(scene.pointer(down, start), Some(ramp));
        assert_eq!(scene.pointer(up, end), Some(ramp));
        let accepted = scene.canvas.gradient.snapshot();
        let undo = scene.tree.shortcut_platform().primary_modifiers();
        assert_eq!(scene.key(KeyCode::Character("z".into()), undo), Some(ramp));

        scene
            .canvas
            .gradient
            .set_interpolation(GradientInterpolation::Step);
        let begin = scene.canvas.gradient.snapshot();
        assert_eq!(scene.pointer(down, start), Some(ramp));
        assert_eq!(
            scene.pointer(PointerPhase::Move([end[0] - start[0], 0.0]), end),
            Some(ramp)
        );
        assert_ne!(scene.canvas.gradient.snapshot(), begin);
        assert_eq!(scene.pointer(up, end), Some(ramp));
        assert_eq!(scene.canvas.gradient.snapshot(), begin);
        assert_eq!(scene.canvas.gradient_history.cursor, 0);
        assert_eq!(scene.canvas.gradient_history.edits.len(), 1);
        assert_eq!(scene.canvas.gradient_history.edits[0].after, accepted);
        assert!(scene.tree.pointer_capture(PointerId::Mouse).is_none());
    }

    #[test]
    fn both_editors_append_draws_inside_their_viewport_clip() {
        let mut scene = Scene::new();
        let mut out = DrawList::new();
        extract_draw_list_with_overlay(
            &scene.tree,
            scene.root,
            &mut TextLayoutCache::new(),
            &mut PaintCache::new(),
            1.0,
            &mut out,
            &mut scene.canvas,
        );
        for node in [scene.canvas.curve_plot, scene.canvas.gradient_ramp] {
            let bounds = scene.tree.bounds(node).unwrap();
            let clip = ClipShape::rect(Rect::new(
                bounds.x + 1.0,
                bounds.y + 1.0,
                bounds.width - 2.0,
                bounds.height - 2.0,
            ));
            let start = out
                .commands()
                .iter()
                .position(|command| command == &DrawCmd::PushClip(clip))
                .unwrap();
            let inside = &out.commands()[start + 1..];
            let end = inside
                .iter()
                .position(|command| *command == DrawCmd::PopClip)
                .unwrap();
            assert!(
                inside[..end]
                    .iter()
                    .any(|command| matches!(command, DrawCmd::SdfQuad { .. }))
            );
        }
    }
}
