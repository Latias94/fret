//! Pane-local selection and gestures driven by routed input and caller-supplied time.

use fret_canvas::{SelectionLasso, SelectionMatch, SelectionRect, ViewPanner, cubic_wire};
use fret_core::{
    CollectionTopology, EditPhase, EditSession, ItemEligibility, Modifiers, PointerButton,
    PointerId, SeatId, SelectionCore, SelectionDelta, TransactionId, TransactionSink,
    behaviors::{SelectionMode, SelectionOp},
};
use fret_render::Rect;
use smallvec::{SmallVec, smallvec};

use crate::{
    ConnectionRejectReason, EdgeDraft, EdgeEnd, EdgeId, GraphEdge, GraphEdit, GraphGeometry,
    GraphHit, GraphLodConfig, GraphLodTier, GraphPoint, GraphSelectId, GraphSnapshot,
    GraphTransaction, GraphValidator, NodePosition, PortDirection, PortRef,
    geometry::{
        PaneGeometry, group_rect, node_visible, port_anchor, screen_rect, screen_to_world,
        world_to_screen,
    },
    model::finite,
    transaction::MoveBaseline,
};

const DRAG_SLOP: f32 = 3.0;
const MAX_AUTO_PAN_STEP: f64 = 0.05;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutoPan {
    /// Margin inside each viewport edge, in logical pixels. Zero disables auto-pan.
    pub margin: f32,
    /// Maximum logical pixels per second along either axis.
    pub speed: f32,
}

impl Default for AutoPan {
    fn default() -> Self {
        Self {
            margin: 32.0,
            speed: 420.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraphConfig {
    pub lod: GraphLodConfig,
    pub min_zoom: f64,
    pub max_zoom: f64,
    pub port_radius: f32,
    pub snap_radius: f32,
    pub wire_hit_radius: f32,
    pub auto_pan: AutoPan,
}

impl Default for GraphConfig {
    fn default() -> Self {
        Self {
            lod: GraphLodConfig::default(),
            min_zoom: 0.05,
            max_zoom: 4.0,
            port_radius: 5.0,
            snap_radius: 15.0,
            wire_hit_radius: 5.0,
            auto_pan: AutoPan::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectionTool {
    #[default]
    Marquee,
    Lasso,
}

/// Input already routed to this pane by the host. Captures accept events from their initiating pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GraphInput {
    Press {
        pointer: PointerId,
        button: PointerButton,
        position: GraphPoint,
        modifiers: Modifiers,
        space_held: bool,
        selection_tool: SelectionTool,
    },
    Move {
        pointer: PointerId,
        position: GraphPoint,
    },
    Release {
        pointer: PointerId,
        button: PointerButton,
        position: GraphPoint,
    },
    PointerCancel {
        pointer: PointerId,
    },
    Escape,
    /// Starts a primary-pointer drag of the specified endpoint of an existing edge.
    Reconnect {
        pointer: PointerId,
        position: GraphPoint,
        edge: EdgeId,
        end: EdgeEnd,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionTarget {
    Valid {
        port: PortRef,
        draft: EdgeDraft,
    },
    Rejected {
        port: PortRef,
        reason: ConnectionRejectReason,
    },
}

impl ConnectionTarget {
    pub fn port(&self) -> PortRef {
        match self {
            Self::Valid { port, .. } | Self::Rejected { port, .. } => *port,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionPreview {
    pub fixed: PortRef,
    pub replacing: Option<EdgeId>,
    pub cubic: [GraphPoint; 4],
    pub target: Option<ConnectionTarget>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SelectionOverlay<'a> {
    Marquee(Rect),
    Lasso(&'a [GraphPoint]),
}

#[derive(Debug)]
pub struct GraphSelection {
    core: SelectionCore<GraphSelectId>,
    delta: SelectionDelta<GraphSelectId>,
}

impl Default for GraphSelection {
    fn default() -> Self {
        Self {
            core: SelectionCore::new(SelectionMode::Multiple),
            delta: SelectionDelta::default(),
        }
    }
}

impl GraphSelection {
    pub fn contains(&self, key: GraphSelectId) -> bool {
        self.core.contains(&key)
    }

    pub fn iter(&self) -> impl Iterator<Item = GraphSelectId> + '_ {
        self.core.iter().copied()
    }

    pub fn len(&self) -> usize {
        self.core.len()
    }

    pub fn is_empty(&self) -> bool {
        self.core.is_empty()
    }

    fn click(&mut self, snapshot: &GraphSnapshot, key: GraphSelectId, toggle: bool) {
        let op = if toggle {
            SelectionOp::Toggle
        } else {
            SelectionOp::Replace
        };
        self.core
            .select(SeatId::PRIMARY, &key, op, snapshot, &mut self.delta);
    }

    fn area(
        &mut self,
        snapshot: &GraphSnapshot,
        keys: impl Iterator<Item = GraphSelectId>,
        toggle: bool,
    ) {
        if !toggle {
            self.core.clear(&mut self.delta);
        }
        for key in keys {
            if toggle && self.contains(key) {
                self.core.remove(&key, &mut self.delta);
            } else {
                self.core.add(&key, snapshot, &mut self.delta);
            }
        }
    }
}

impl CollectionTopology<GraphSelectId> for GraphSnapshot {
    fn eligibility(&self, key: &GraphSelectId) -> ItemEligibility {
        if self.contains(*key) {
            ItemEligibility::all()
        } else {
            ItemEligibility::empty()
        }
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a GraphSelectId>
    where
        GraphSelectId: 'a,
    {
        self.selection_keys.iter()
    }
}

#[derive(Debug)]
struct AreaDrag {
    tool: SelectionTool,
    toggle: bool,
    points: SmallVec<[GraphPoint; 8]>,
}

impl AreaDrag {
    fn update(&mut self, point: GraphPoint) {
        if self.points.last() == Some(&point) {
            return;
        }
        if self.tool == SelectionTool::Marquee && self.points.len() == 2 {
            self.points[1] = point;
        } else {
            self.points.push(point);
        }
    }

    fn overlay(&self) -> Option<SelectionOverlay<'_>> {
        let [start, next, ..] = self.points.as_slice() else {
            return None;
        };
        Some(match self.tool {
            SelectionTool::Marquee => SelectionOverlay::Marquee(Rect::new(
                start[0].min(next[0]),
                start[1].min(next[1]),
                (start[0] - next[0]).abs(),
                (start[1] - next[1]).abs(),
            )),
            SelectionTool::Lasso => SelectionOverlay::Lasso(&self.points),
        })
    }
}

#[derive(Debug)]
enum AreaShape {
    Rect(SelectionRect),
    Lasso(SelectionLasso),
}

impl AreaShape {
    fn new(view: &ViewPanner, overlay: SelectionOverlay<'_>) -> Option<Self> {
        let mode = SelectionMatch::Contains;
        match overlay {
            SelectionOverlay::Marquee(rect) => {
                SelectionRect::new(screen_rect(view, rect), mode).map(Self::Rect)
            }
            SelectionOverlay::Lasso(points) => SelectionLasso::new(
                points.iter().map(|&point| world_to_screen(view, point)),
                mode,
            )
            .map(Self::Lasso),
        }
    }

    fn matches(&self, rect: Rect) -> bool {
        match self {
            Self::Rect(selection) => selection.matches_rect(rect),
            Self::Lasso(selection) => selection.matches_rect(rect),
        }
    }

    fn intersects(&self, segment: [GraphPoint; 2]) -> bool {
        match self {
            Self::Rect(selection) => selection.intersects_polyline(&segment, false),
            Self::Lasso(selection) => selection.intersects_polyline(&segment, false),
        }
    }
}

#[derive(Debug)]
struct ConnectionStart {
    fixed: PortRef,
    free_end: EdgeEnd,
    try_reverse: bool,
    original: Option<GraphEdge>,
}

impl ConnectionStart {
    fn draft(&self, target: PortRef, free_end: EdgeEnd) -> EdgeDraft {
        let (from, to) = match free_end {
            EdgeEnd::From => (target, self.fixed),
            EdgeEnd::To => (self.fixed, target),
        };
        EdgeDraft {
            from,
            to,
            replacing: self.original.as_ref().map(|edge| edge.id),
        }
    }

    fn sample(
        &self,
        id: TransactionId,
        phase: EditPhase,
        candidate: Option<EdgeDraft>,
    ) -> GraphTransaction {
        GraphTransaction {
            id,
            phase,
            edit: GraphEdit::Connect {
                fixed: self.fixed,
                free_end: self.free_end,
                original: self.original.clone(),
                candidate,
            },
        }
    }
}

#[derive(Debug)]
struct ConnectionDrag {
    start_screen: GraphPoint,
    moved: bool,
    edit: EditSession<ConnectionStart, Option<EdgeDraft>>,
    preview: ConnectionPreview,
}

#[derive(Debug)]
enum DragAction {
    Press {
        key: GraphSelectId,
        toggle: bool,
        screen: GraphPoint,
        world: [f64; 2],
    },
    Move {
        origin: [f64; 2],
        edit: EditSession<MoveBaseline, GraphPoint>,
    },
    Area(AreaDrag),
    Connect(Box<ConnectionDrag>),
}

#[derive(Debug)]
struct Drag {
    pointer: PointerId,
    position: GraphPoint,
    action: DragAction,
}

/// A host-owned document's canvas projection, with one routed gesture per pane.
#[derive(Debug)]
pub struct GraphController {
    snapshot: GraphSnapshot,
    geometry: GraphGeometry,
    view: ViewPanner,
    viewport: Rect,
    config: GraphConfig,
    selection: GraphSelection,
    hover: GraphHit,
    drag: Option<Drag>,
}

impl GraphController {
    pub fn new(snapshot: GraphSnapshot, viewport: Rect, config: GraphConfig) -> Option<Self> {
        let view = ViewPanner::new(viewport, config.min_zoom, config.max_zoom)?;
        if ![
            config.port_radius,
            config.snap_radius,
            config.wire_hit_radius,
            config.auto_pan.margin,
            config.auto_pan.speed,
        ]
        .into_iter()
        .all(|value| value.is_finite() && value >= 0.0)
            || config.snap_radius < config.port_radius
        {
            return None;
        }
        Some(Self {
            geometry: GraphGeometry::new(&snapshot),
            snapshot,
            view,
            viewport,
            config,
            selection: GraphSelection::default(),
            hover: GraphHit::Canvas,
            drag: None,
        })
    }

    /// The displayed snapshot, including provisional move positions during a drag.
    pub fn snapshot(&self) -> &GraphSnapshot {
        &self.snapshot
    }
    pub fn geometry(&self) -> &GraphGeometry {
        &self.geometry
    }
    pub fn view(&self) -> &ViewPanner {
        &self.view
    }
    pub fn viewport(&self) -> Rect {
        self.viewport
    }
    pub fn selection(&self) -> &GraphSelection {
        &self.selection
    }
    pub fn hover(&self) -> GraphHit {
        self.hover
    }
    pub fn lod(&self) -> GraphLodTier {
        self.config.lod.tier(self.view.zoom())
    }
    pub fn port_radius(&self) -> f32 {
        self.config.port_radius
    }

    pub fn connection_preview(&self) -> Option<&ConnectionPreview> {
        match &self.drag.as_ref()?.action {
            DragAction::Connect(drag) => Some(&drag.preview),
            _ => None,
        }
    }

    pub fn selection_overlay(&self) -> Option<SelectionOverlay<'_>> {
        match &self.drag.as_ref()?.action {
            DragAction::Area(area) => area.overlay(),
            _ => None,
        }
    }

    pub fn hit_test(&self, screen: GraphPoint) -> GraphHit {
        self.geometry.hit_test(
            &self.snapshot,
            self.pane_geometry(),
            screen,
            self.config.wire_hit_radius,
        )
    }

    pub(crate) fn pane_geometry(&self) -> PaneGeometry<'_> {
        PaneGeometry {
            view: &self.view,
            viewport: self.viewport,
            tier: self.lod(),
            port_radius: self.config.port_radius,
        }
    }

    pub fn set_view(&mut self, center: [f64; 2], zoom: f64) -> bool {
        if self.drag.is_some() || !self.view.set_view(center, zoom) {
            return false;
        }
        self.hover = GraphHit::Canvas;
        true
    }

    pub fn set_viewport(&mut self, viewport: Rect) -> bool {
        if self.drag.is_some() || !self.view.set_pane(viewport) {
            return false;
        }
        self.viewport = viewport;
        self.hover = GraphHit::Canvas;
        true
    }

    pub fn zoom_at(&mut self, position: GraphPoint, factor: f64) -> bool {
        if self.drag.is_some() || !self.view.zoom_at(position.map(f64::from), factor) {
            return false;
        }
        self.hover = self.hit_test(position);
        true
    }

    pub fn cancel_gesture<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        self.cancel(None, sink)
    }

    /// Publishes an authoritative snapshot after topology edits or external document changes.
    /// A live gesture is retired before the new geometry becomes visible.
    pub fn replace_snapshot<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        snapshot: GraphSnapshot,
        sink: &mut S,
    ) -> Result<(), S::Rejection> {
        let outcome = self.cancel(None, sink);
        self.selection.core.retain_with_topology(
            &self.snapshot,
            &snapshot,
            &mut self.selection.delta,
            |_, _| true,
        );
        self.geometry = GraphGeometry::new(&snapshot);
        self.snapshot = snapshot;
        self.hover = GraphHit::Canvas;
        outcome.map(|_| ())
    }

    /// Delivers phased intents to the same sink throughout a captured gesture.
    /// A successful move keeps its proposed layout. The host publishes assigned edge keys,
    /// canonical values, and topology changes with [`Self::replace_snapshot`].
    pub fn handle_input<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        input: GraphInput,
        validator: &dyn GraphValidator,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        match input {
            GraphInput::Press {
                pointer,
                button,
                position,
                modifiers,
                space_held,
                selection_tool,
            } => {
                if self.drag.is_some()
                    || self.view.captured_pointer().is_some()
                    || !self.pane_geometry().contains(position)
                {
                    return Ok(false);
                }
                if self
                    .view
                    .begin_pan(pointer, button, position.map(f64::from), space_held)
                {
                    self.hover = GraphHit::Canvas;
                    return Ok(true);
                }
                if button != PointerButton::Primary {
                    return Ok(false);
                }
                self.press(pointer, position, modifiers, selection_tool, sink)
            }
            GraphInput::Move { pointer, position } => {
                self.move_pointer(pointer, position, validator, sink)
            }
            GraphInput::Release {
                pointer,
                button,
                position,
            } => self.release(pointer, button, position, validator, sink),
            GraphInput::PointerCancel { pointer } => self.cancel(Some(pointer), sink),
            GraphInput::Escape => self.cancel(None, sink),
            GraphInput::Reconnect {
                pointer,
                position,
                edge,
                end,
            } => {
                if self.drag.is_some()
                    || self.view.captured_pointer().is_some()
                    || !self.lod().shows_ports()
                    || !self.pane_geometry().contains(position)
                    || self.geometry.wire(edge).is_none()
                {
                    return Ok(false);
                }
                let Some(original) = self.snapshot.edge(edge).cloned() else {
                    return Ok(false);
                };
                let fixed = if end == EdgeEnd::From {
                    original.to()
                } else {
                    original.from()
                };
                self.begin_connection(
                    pointer,
                    position,
                    ConnectionStart {
                        fixed,
                        free_end: end,
                        try_reverse: false,
                        original: Some(original),
                    },
                    sink,
                )
            }
        }
    }

    /// Advances edge auto-pan and resamples the captured drag under the stationary pointer.
    pub fn advance_auto_pan<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        dt_secs: f64,
        validator: &dyn GraphValidator,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        let Some(drag) = &self.drag else {
            return Ok(false);
        };
        if matches!(drag.action, DragAction::Press { .. }) || !dt_secs.is_finite() || dt_secs <= 0.0
        {
            return Ok(false);
        }
        let AutoPan { margin, speed } = self.config.auto_pan;
        if margin == 0.0 || speed == 0.0 {
            return Ok(false);
        }
        let dt_secs = dt_secs.min(MAX_AUTO_PAN_STEP);
        let origin = [self.viewport.x, self.viewport.y];
        let size = [self.viewport.width, self.viewport.height];
        let zoom = self.view.zoom();
        let before = self.view.center();
        let center = std::array::from_fn(|axis| {
            let margin = margin.min(size[axis] * 0.5);
            let offset = drag.position[axis] - origin[axis];
            let left = (1.0 - offset / margin).clamp(0.0, 1.0);
            let right = (1.0 - (size[axis] - offset) / margin).clamp(0.0, 1.0);
            before[axis] + f64::from((right - left) * speed) * dt_secs / zoom
        });
        let (pointer, position) = (drag.pointer, drag.position);
        if !self.view.set_view(center, zoom) || self.view.center() == before {
            return Ok(false);
        }
        self.move_pointer(pointer, position, validator, sink)
    }

    fn press<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        pointer: PointerId,
        position: GraphPoint,
        modifiers: Modifiers,
        tool: SelectionTool,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        self.hover = self.hit_test(position);
        let toggle = modifiers.shift || modifiers.ctrl || modifiers.meta;
        let action = match self.hover {
            GraphHit::Port(fixed) => {
                let Some(port) = self.snapshot.port(fixed) else {
                    return Ok(false);
                };
                let free_end = if port.direction == PortDirection::Input {
                    EdgeEnd::From
                } else {
                    EdgeEnd::To
                };
                return self.begin_connection(
                    pointer,
                    position,
                    ConnectionStart {
                        fixed,
                        free_end,
                        try_reverse: port.direction == PortDirection::Bidirectional,
                        original: None,
                    },
                    sink,
                );
            }
            GraphHit::Canvas => DragAction::Area(AreaDrag {
                tool,
                toggle,
                points: smallvec![screen_to_world(&self.view, position)],
            }),
            hit => {
                let Some(key) = hit.selection() else {
                    return Ok(false);
                };
                if toggle || !self.selection.contains(key) {
                    self.selection.click(&self.snapshot, key, toggle);
                }
                DragAction::Press {
                    key,
                    toggle,
                    screen: position,
                    world: self.view.screen_to_data(position.map(f64::from)),
                }
            }
        };
        self.drag = Some(Drag {
            pointer,
            position,
            action,
        });
        Ok(true)
    }

    fn begin_connection<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        pointer: PointerId,
        position: GraphPoint,
        start: ConnectionStart,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        let Some(preview) = self.preview(&start, position, None) else {
            return Ok(false);
        };
        let id = TransactionId::allocate();
        sink.apply(start.sample(id, EditPhase::Begin, None))?;
        let mut edit = EditSession::default();
        edit.begin(id, start, None);
        self.drag = Some(Drag {
            pointer,
            position,
            action: DragAction::Connect(Box::new(ConnectionDrag {
                start_screen: position,
                moved: false,
                edit,
                preview,
            })),
        });
        Ok(true)
    }

    fn move_pointer<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        pointer: PointerId,
        position: GraphPoint,
        validator: &dyn GraphValidator,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        if !finite(position) {
            return Ok(false);
        }
        if let Some(owner) = self.view.captured_pointer() {
            return Ok(owner == pointer && self.view.update_pan(pointer, position.map(f64::from)));
        }
        if let Some(drag) = &self.drag {
            if drag.pointer != pointer {
                return Ok(false);
            }
        } else {
            self.hover = self.hit_test(position);
            return Ok(self.pane_geometry().contains(position));
        }
        let Some(mut drag) = self.drag.take() else {
            return Ok(false);
        };
        if let Err(error) = self.update_drag(&mut drag, position, validator, sink) {
            let _ = self.cancel_action(drag.action, sink);
            self.hover = self.hit_test(position);
            return Err(error);
        }
        drag.position = position;
        self.drag = Some(drag);
        Ok(true)
    }

    fn update_drag<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        drag: &mut Drag,
        position: GraphPoint,
        validator: &dyn GraphValidator,
        sink: &mut S,
    ) -> Result<(), S::Rejection> {
        if let DragAction::Press {
            key,
            toggle: false,
            screen,
            world,
        } = drag.action
            && exceeds_slop(screen, position)
            && let Some(baseline) = self.move_baseline(key)
        {
            let id = TransactionId::allocate();
            sink.apply(baseline.sample(id, EditPhase::Begin, [0.0; 2]))?;
            let mut edit = EditSession::default();
            edit.begin(id, baseline, [0.0; 2]);
            drag.action = DragAction::Move {
                origin: world,
                edit,
            };
        }
        match &mut drag.action {
            DragAction::Press { .. } => {}
            DragAction::Area(area) => area.update(screen_to_world(&self.view, position)),
            DragAction::Move { origin, edit } => {
                let world = self.view.screen_to_data(position.map(f64::from));
                let delta = std::array::from_fn(|axis| (world[axis] - origin[axis]) as f32);
                if let EditSession::Active {
                    tx,
                    baseline,
                    draft,
                    ..
                } = edit
                    && *draft != delta
                    && baseline.can_project(&self.snapshot, delta)
                {
                    let id = *tx;
                    sink.apply(baseline.sample(id, EditPhase::Live, delta))?;
                    self.project_move(baseline, delta);
                    edit.update_live(id, delta);
                }
            }
            DragAction::Connect(connection) => {
                self.update_connection(connection, position, validator, sink)?
            }
        }
        Ok(())
    }

    fn update_connection<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        connection: &mut ConnectionDrag,
        position: GraphPoint,
        validator: &dyn GraphValidator,
        sink: &mut S,
    ) -> Result<(), S::Rejection> {
        let EditSession::Active {
            tx,
            baseline,
            draft,
            ..
        } = &connection.edit
        else {
            return Ok(());
        };
        let id = *tx;
        connection.moved |= exceeds_slop(connection.start_screen, position);
        let target = if connection.moved && self.pane_geometry().contains(position) {
            self.snap_target(baseline, position, validator)
        } else {
            None
        };
        let candidate = match target {
            Some(ConnectionTarget::Valid { draft, .. }) => Some(draft),
            _ => None,
        };
        if let Some(preview) = self.preview(baseline, position, target) {
            connection.preview = preview;
        }
        self.hover = connection
            .preview
            .target
            .as_ref()
            .map_or(GraphHit::Canvas, |target| GraphHit::Port(target.port()));
        if *draft != candidate {
            sink.apply(baseline.sample(id, EditPhase::Live, candidate))?;
            connection.edit.update_live(id, candidate);
        }
        Ok(())
    }

    fn snap_target(
        &self,
        start: &ConnectionStart,
        position: GraphPoint,
        validator: &dyn GraphValidator,
    ) -> Option<ConnectionTarget> {
        let nearby = || {
            self.pane_geometry()
                .nearby_ports(&self.snapshot, position, self.config.snap_radius)
        };
        let (port, distance) = nearby().min_by(|left, right| left.1.total_cmp(&right.1))?;
        let closest = self.validate_target(start, port, validator);
        // A pointer on a marker is an explicit target, even when it rejects the edit.
        if matches!(closest, ConnectionTarget::Valid { .. })
            || distance <= self.config.port_radius.powi(2)
        {
            return Some(closest);
        }
        let mut best = closest;
        let mut best_distance = f32::INFINITY;
        for (candidate, distance) in nearby() {
            if candidate != port && distance < best_distance {
                let target = self.validate_target(start, candidate, validator);
                if matches!(target, ConnectionTarget::Valid { .. }) {
                    best = target;
                    best_distance = distance;
                }
            }
        }
        Some(best)
    }

    fn validate_target(
        &self,
        start: &ConnectionStart,
        port: PortRef,
        validator: &dyn GraphValidator,
    ) -> ConnectionTarget {
        let draft = start.draft(port, start.free_end);
        match validator.can_connect(&self.snapshot, draft) {
            Ok(()) => ConnectionTarget::Valid { port, draft },
            Err(reason) => {
                if start.try_reverse {
                    let draft = start.draft(port, start.free_end.opposite());
                    if validator.can_connect(&self.snapshot, draft).is_ok() {
                        return ConnectionTarget::Valid { port, draft };
                    }
                }
                ConnectionTarget::Rejected { port, reason }
            }
        }
    }

    fn preview(
        &self,
        start: &ConnectionStart,
        cursor: GraphPoint,
        target: Option<ConnectionTarget>,
    ) -> Option<ConnectionPreview> {
        let fixed = port_anchor(
            self.snapshot.node(start.fixed.node)?,
            self.snapshot.port(start.fixed)?,
        );
        let cubic = match &target {
            Some(ConnectionTarget::Valid { draft, .. }) => {
                self.geometry
                    .connection(&self.snapshot, draft.from, draft.to, draft.replacing)?
                    .cubic
            }
            _ => {
                let cursor = screen_to_world(&self.view, cursor);
                let opposite = fixed.normal.map(|axis| -axis);
                match start.free_end {
                    EdgeEnd::From => cubic_wire(cursor, fixed.point, opposite, fixed.normal, 0.5),
                    EdgeEnd::To => cubic_wire(fixed.point, cursor, fixed.normal, opposite, 0.5),
                }
            }
        };
        Some(ConnectionPreview {
            fixed: start.fixed,
            replacing: start.original.as_ref().map(|edge| edge.id),
            cubic,
            target,
        })
    }

    fn release<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        pointer: PointerId,
        button: PointerButton,
        position: GraphPoint,
        validator: &dyn GraphValidator,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        if self
            .view
            .finish_pan(pointer, button, position.map(f64::from))
        {
            self.hover = self.hit_test(position);
            return Ok(true);
        }
        if button != PointerButton::Primary
            || !self
                .drag
                .as_ref()
                .is_some_and(|drag| drag.pointer == pointer)
        {
            return Ok(false);
        }
        if !finite(position) {
            return self.cancel(Some(pointer), sink);
        }
        self.move_pointer(pointer, position, validator, sink)?;
        let Some(drag) = self.drag.take() else {
            return Ok(false);
        };
        let result = match drag.action {
            DragAction::Press {
                key,
                toggle,
                screen,
                ..
            } => {
                if !toggle && !exceeds_slop(screen, position) {
                    self.selection.click(&self.snapshot, key, false);
                }
                Ok(())
            }
            DragAction::Area(area) => {
                self.finish_area(&area);
                Ok(())
            }
            DragAction::Move { edit, .. } => self.finish_move(edit, sink),
            DragAction::Connect(connection) => Self::finish_connection(connection.edit, sink),
        };
        self.hover = self.hit_test(position);
        result.map(|()| true)
    }

    fn cancel<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        pointer: Option<PointerId>,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        if let Some(owner) = self.view.captured_pointer() {
            return Ok(pointer.is_none_or(|id| id == owner) && self.view.cancel_pan(owner));
        }
        if self
            .drag
            .as_ref()
            .is_some_and(|drag| pointer.is_none_or(|id| id == drag.pointer))
            && let Some(drag) = self.drag.take()
        {
            self.hover = GraphHit::Canvas;
            self.cancel_action(drag.action, sink)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn cancel_action<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        action: DragAction,
        sink: &mut S,
    ) -> Result<(), S::Rejection> {
        match action {
            DragAction::Move { mut edit, .. } => {
                if let Some(id) = edit.active_tx()
                    && let Some(baseline) = edit.cancel(id)
                {
                    self.project_move(&baseline, [0.0; 2]);
                    sink.apply(baseline.sample(id, EditPhase::Cancel, [0.0; 2]))?;
                }
            }
            DragAction::Connect(mut connection) => {
                if let Some(id) = connection.edit.active_tx()
                    && let Some(baseline) = connection.edit.cancel(id)
                {
                    sink.apply(baseline.sample(id, EditPhase::Cancel, None))?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn move_baseline(&self, key: GraphSelectId) -> Option<MoveBaseline> {
        let (nodes, group) = match key {
            GraphSelectId::Node(id) => {
                if self.snapshot.node(id)?.flags.locked {
                    return None;
                }
                let mut nodes: Vec<_> = self
                    .selection
                    .iter()
                    .filter_map(|key| match key {
                        GraphSelectId::Node(id) => self.snapshot.node(id),
                        _ => None,
                    })
                    .filter(|node| !node.flags.locked && node_visible(&self.snapshot, node))
                    .map(|node| NodePosition {
                        node: node.id,
                        before: node.position,
                    })
                    .collect();
                nodes.sort_unstable_by_key(|entry| entry.node);
                (nodes, None)
            }
            GraphSelectId::Group(id) => {
                let group = self.snapshot.group(id)?;
                let mut nodes = Vec::new();
                for node in self.snapshot.nodes().filter(|node| node.group == Some(id)) {
                    if node.flags.locked {
                        return None;
                    }
                    nodes.push(NodePosition {
                        node: node.id,
                        before: node.position,
                    });
                }
                (nodes, Some((id, group.rect)))
            }
            GraphSelectId::Edge(_) => return None,
        };
        Some(MoveBaseline {
            nodes: nodes.into(),
            group,
        })
    }

    fn project_move(&mut self, baseline: &MoveBaseline, delta: GraphPoint) {
        baseline.project(&mut self.snapshot, delta);
        self.geometry.refresh_nodes(
            &self.snapshot,
            baseline.nodes.iter().map(|entry| entry.node),
        );
    }

    fn finish_move<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        mut edit: EditSession<MoveBaseline, GraphPoint>,
        sink: &mut S,
    ) -> Result<(), S::Rejection> {
        let Some(id) = edit.active_tx() else {
            return Ok(());
        };
        let Some((baseline, delta)) = edit.commit(id) else {
            return Ok(());
        };
        let phase = if baseline.changed(delta) {
            EditPhase::Commit
        } else {
            EditPhase::Cancel
        };
        let result = sink.apply(baseline.sample(id, phase, delta));
        if result.is_err() || phase == EditPhase::Cancel {
            self.project_move(&baseline, [0.0; 2]);
        }
        result.map(|_| ())
    }

    fn finish_connection<S: TransactionSink<GraphTransaction> + ?Sized>(
        mut edit: EditSession<ConnectionStart, Option<EdgeDraft>>,
        sink: &mut S,
    ) -> Result<(), S::Rejection> {
        let Some(id) = edit.active_tx() else {
            return Ok(());
        };
        let Some((baseline, candidate)) = edit.commit(id) else {
            return Ok(());
        };
        let candidate = candidate.filter(|candidate| {
            baseline
                .original
                .as_ref()
                .is_none_or(|edge| candidate.from != edge.from() || candidate.to != edge.to())
        });
        let phase = if candidate.is_some() {
            EditPhase::Commit
        } else {
            EditPhase::Cancel
        };
        sink.apply(baseline.sample(id, phase, candidate))
            .map(|_| ())
    }

    fn finish_area(&mut self, area: &AreaDrag) {
        let shape = area
            .overlay()
            .and_then(|overlay| AreaShape::new(&self.view, overlay));
        let pane = PaneGeometry {
            view: &self.view,
            viewport: self.viewport,
            tier: self.lod(),
            port_radius: self.config.port_radius,
        };
        let snapshot = &self.snapshot;
        let geometry = &self.geometry;
        let keys = shape.iter().flat_map(|shape| {
            snapshot
                .nodes()
                .filter(|node| {
                    pane.node(snapshot, node)
                        .is_some_and(|rect| shape.matches(rect.clipped))
                })
                .map(|node| GraphSelectId::Node(node.id))
                .chain(
                    geometry
                        .wires()
                        .filter(|(_, wire)| {
                            pane.wire(wire.cubic)
                                .intersects(|segment| shape.intersects(segment))
                        })
                        .map(|(id, _)| GraphSelectId::Edge(id)),
                )
                .chain(
                    snapshot
                        .groups()
                        .filter(|group| {
                            pane.rect(group_rect(group))
                                .is_some_and(|rect| shape.matches(rect.clipped))
                        })
                        .map(|group| GraphSelectId::Group(group.id)),
                )
        });
        self.selection.area(snapshot, keys, area.toggle);
    }
}

fn exceeds_slop(start: GraphPoint, end: GraphPoint) -> bool {
    (start[0] - end[0]).powi(2) + (start[1] - end[1]).powi(2) >= DRAG_SLOP * DRAG_SLOP
}
