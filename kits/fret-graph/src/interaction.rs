//! Pane-local selection and gestures driven by routed input and caller-supplied time.

mod keyboard;

use fret_canvas::{SelectionLasso, SelectionMatch, SelectionRect, ViewPanner, cubic_wire};
use fret_core::{
    CollectionTopology, EditPhase, EditSession, InputDeviceId, ItemEligibility, KeyCode, Modifiers,
    PointerButton, PointerId, SeatId, SelectionCore, SelectionDelta, TransactionId,
    TransactionSink,
    behaviors::{SelectionMode, SelectionOp},
};
use fret_render::Rect;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::{SmallVec, smallvec};

use crate::{
    AlignmentGuide, ConnectionRejectReason, EdgeDraft, EdgeEnd, EdgeId, GraphEdge, GraphEdit,
    GraphGeometry, GraphHit, GraphLodConfig, GraphLodTier, GraphNode, GraphPoint, GraphSelectId,
    GraphSnapshot, GraphTransaction, GraphValidator, NodePosition, PortAnchor, PortDirection,
    PortRef, PortSpec, ResizeGrip, ResizeHandle, ResizeTarget, SnapConfig, WireGeometry,
    bridge::{auto_pan_velocity, screen_distance},
    geometry::{
        PaneGeometry, group_rect, node_rect, node_visible, port_anchor, screen_rect,
        screen_to_world, world_to_screen,
    },
    model::{finite, padded, valid_node_bounds},
    placement::ResizeBaseline,
    transaction::MoveBaseline,
};
use keyboard::{KeyboardEdit, KeyboardOwner};

const DRAG_SLOP: f32 = 3.0;
const MAX_AUTO_PAN_STEP: f64 = 0.05;
const RESIZE_GRIP_SIZE: f32 = 8.0;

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
    pub snap: SnapConfig,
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
            snap: SnapConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectionTool {
    #[default]
    Marquee,
    Lasso,
    /// Slash wires instead of starting a selection or moving nodes.
    Knife,
}

/// Input already routed to this pane by the host.
///
/// [`GraphController::handle_input`] uses the default device and primary seat. Use
/// [`GraphController::handle_input_for_seat`] when routing input with both identities.
#[derive(Debug, Clone, PartialEq)]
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
    /// Route key-down (including repeats) and key-up with the same device and seat.
    Key {
        key: KeyCode,
        modifiers: Modifiers,
        pressed: bool,
    },
    /// Insert a host-assigned reroute at the closest point of the hit wire.
    InsertReroute {
        position: GraphPoint,
    },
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

    fn click(&mut self, seat: SeatId, snapshot: &GraphSnapshot, key: GraphSelectId, toggle: bool) {
        let op = if toggle {
            SelectionOp::Toggle
        } else {
            SelectionOp::Replace
        };
        self.core.select(seat, &key, op, snapshot, &mut self.delta);
    }

    fn area(
        &mut self,
        seat: SeatId,
        snapshot: &GraphSnapshot,
        keys: impl Iterator<Item = GraphSelectId>,
        toggle: bool,
    ) {
        if !toggle {
            self.core.set_cursor(seat, Default::default());
            let selected: SmallVec<[_; 16]> = self.iter().collect();
            for key in selected {
                self.core.remove(&key, &mut self.delta);
            }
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
            SelectionTool::Knife => return None,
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
    fn new(fixed: PortRef, direction: PortDirection) -> Self {
        Self {
            fixed,
            free_end: if direction == PortDirection::Input {
                EdgeEnd::From
            } else {
                EdgeEnd::To
            },
            try_reverse: direction == PortDirection::Bidirectional,
            original: None,
        }
    }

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
struct ConnectionGesture {
    edit: EditSession<ConnectionStart, Option<EdgeDraft>>,
    preview: ConnectionPreview,
}

#[derive(Debug)]
struct ConnectionDrag {
    start_screen: GraphPoint,
    moved: bool,
    gesture: ConnectionGesture,
}

#[derive(Debug)]
struct MoveDrag {
    origin: [f64; 2],
    edit: EditSession<MoveBaseline, GraphPoint>,
    guides: SmallVec<[AlignmentGuide; 2]>,
    splice: Option<GraphEdit>,
}

#[derive(Debug)]
struct ResizeDrag {
    origin: [f64; 2],
    handle: ResizeHandle,
    edit: EditSession<ResizeBaseline, Rect>,
}

#[derive(Debug)]
enum DragAction {
    Press {
        key: GraphSelectId,
        toggle: bool,
        screen: GraphPoint,
        world: [f64; 2],
    },
    Move(Box<MoveDrag>),
    Resize(Box<ResizeDrag>),
    Area(AreaDrag),
    Knife(SmallVec<[GraphPoint; 8]>),
    Connect(Box<ConnectionDrag>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GraphPointer {
    device: InputDeviceId,
    pointer: PointerId,
    seat: SeatId,
}

#[derive(Debug)]
struct Drag {
    owner: GraphPointer,
    position: GraphPoint,
    action: DragAction,
}

/// A host-owned document's canvas projection, with one routed gesture per pane.
#[derive(Debug)]
pub struct GraphController {
    snapshot: GraphSnapshot,
    geometry: GraphGeometry,
    view: ViewPanner,
    pan_owner: KeyboardOwner,
    viewport: Rect,
    config: GraphConfig,
    selection: GraphSelection,
    hover: GraphHit,
    drag: Option<Drag>,
    keyboard: Option<KeyboardEdit>,
    keyboard_ports: FxHashMap<SeatId, PortRef>,
    held_wire_keys: FxHashSet<(KeyboardOwner, KeyCode)>,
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
            || !config.snap.valid()
        {
            return None;
        }
        Some(Self {
            geometry: GraphGeometry::new(&snapshot),
            snapshot,
            view,
            pan_owner: KeyboardOwner {
                device: InputDeviceId::DEFAULT,
                seat: SeatId::PRIMARY,
            },
            viewport,
            config,
            selection: GraphSelection::default(),
            hover: GraphHit::Canvas,
            drag: None,
            keyboard: None,
            keyboard_ports: FxHashMap::default(),
            held_wire_keys: FxHashSet::default(),
        })
    }

    /// The displayed snapshot, including provisional positions and sizes.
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
    pub fn detail_opacity(&self) -> f32 {
        self.config.lod.detail_opacity(self.view.zoom())
    }
    pub fn port_radius(&self) -> f32 {
        self.config.port_radius
    }

    /// Cards intersecting the pane in paint order, with unclipped screen bounds.
    pub fn visible_nodes(&self) -> impl DoubleEndedIterator<Item = (&GraphNode, Rect)> + '_ {
        self.pane_geometry()
            .nodes(&self.snapshot, self.viewport)
            .map(|(node, rect)| (node, rect.bounds))
    }

    /// World-space control hulls intersecting the pane in paint order, with half the stroke
    /// width and extra `padding_px` in logical pixels included in the cull.
    pub fn visible_wires(
        &self,
        padding_px: f32,
    ) -> impl DoubleEndedIterator<Item = (&GraphEdge, &WireGeometry)> + '_ {
        self.pane_geometry()
            .wires(&self.snapshot, self.viewport, padding_px)
    }

    /// Visible port markers in paint order, with screen-space points and world normals.
    pub fn visible_ports(
        &self,
    ) -> impl DoubleEndedIterator<Item = (&GraphNode, &PortSpec, PortAnchor)> + '_ {
        self.pane_geometry().ports(&self.snapshot)
    }

    pub fn connection_preview(&self) -> Option<&ConnectionPreview> {
        if let Some(preview) = self.keyboard_connection_preview() {
            return Some(preview);
        }
        match &self.drag.as_ref()?.action {
            DragAction::Connect(drag) => Some(&drag.gesture.preview),
            _ => None,
        }
    }

    pub fn focused_port(&self) -> Option<PortRef> {
        self.focused_port_for_seat(SeatId::PRIMARY)
    }

    pub fn focused_port_for_seat(&self, seat: SeatId) -> Option<PortRef> {
        self.keyboard_ports.get(&seat).copied()
    }

    pub(crate) fn active_node(&self) -> Option<&GraphNode> {
        self.active_node_for_seat(SeatId::PRIMARY)
    }

    pub fn active_node_for_seat(&self, seat: SeatId) -> Option<&GraphNode> {
        let key = self.selection.core.cursor(seat)?.range_head?;
        match key {
            GraphSelectId::Node(id) => self
                .snapshot
                .node(id)
                .filter(|node| node_visible(&self.snapshot, node)),
            _ => None,
        }
    }

    pub(crate) fn active_port(&self) -> Option<PortRef> {
        self.keyboard
            .as_ref()
            .and_then(|edit| match edit {
                KeyboardEdit::Connect { owner, gesture } if owner.seat == SeatId::PRIMARY => {
                    gesture.preview.target.as_ref().map(ConnectionTarget::port)
                }
                _ => None,
            })
            .or(self.focused_port())
            .filter(|reference| {
                self.snapshot.node(reference.node).is_some_and(|node| {
                    !node.collapsed
                        && node_visible(&self.snapshot, node)
                        && self.snapshot.port(*reference).is_some()
                })
            })
    }

    pub fn set_snap_config(&mut self, snap: SnapConfig) -> bool {
        if !snap.valid() || self.config.snap == snap {
            return false;
        }
        self.config.snap = snap;
        true
    }

    pub fn alignment_guides(&self) -> &[AlignmentGuide] {
        match self.drag.as_ref().map(|drag| &drag.action) {
            Some(DragAction::Move(movement)) => &movement.guides,
            _ => &[],
        }
    }

    /// Screen coordinates in gesture order.
    pub fn knife_path(&self) -> &[GraphPoint] {
        match self.drag.as_ref().map(|drag| &drag.action) {
            Some(DragAction::Knife(points)) => points,
            _ => &[],
        }
    }

    pub fn splice_preview_edge(&self) -> Option<EdgeId> {
        match &self.drag.as_ref()?.action {
            DragAction::Move(movement) => match movement.splice.as_ref()? {
                GraphEdit::SpliceNodeOnEdge { edge, .. } => Some(*edge),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn resize_grips(&self) -> impl Iterator<Item = ResizeGrip> + '_ {
        self.selection
            .iter()
            .next()
            .filter(|_| self.selection.len() == 1)
            .and_then(ResizeTarget::from_selection)
            .and_then(|target| {
                target
                    .bounds(&self.snapshot)
                    .map(|(rect, padding)| (target, padded(rect, padding)))
            })
            .and_then(|(target, rect)| {
                self.pane_geometry()
                    .rect(rect)
                    .map(|rect| (target, rect.bounds))
            })
            .into_iter()
            .flat_map(move |(target, rect)| {
                ResizeHandle::ALL.into_iter().filter_map(move |handle| {
                    let [x, y] = handle.position(padded(rect, 10.0));
                    let half = RESIZE_GRIP_SIZE * 0.5;
                    let rect = Rect::new(x - half, y - half, RESIZE_GRIP_SIZE, RESIZE_GRIP_SIZE);
                    rect.intersection(self.viewport).map(|_| ResizeGrip {
                        target,
                        handle,
                        rect,
                    })
                })
            })
    }

    pub fn selection_overlay(&self) -> Option<SelectionOverlay<'_>> {
        match &self.drag.as_ref()?.action {
            DragAction::Area(area) => area.overlay(),
            _ => None,
        }
    }

    pub fn hit_test(&self, screen: GraphPoint) -> GraphHit {
        if self.pane_geometry().contains(screen)
            && let Some(grip) = self
                .resize_grips()
                .find(|grip| grip.rect.contains(screen[0], screen[1]))
        {
            return GraphHit::Resize {
                target: grip.target,
                handle: grip.handle,
            };
        }
        self.pane_geometry()
            .hit_test(&self.snapshot, screen, self.config.wire_hit_radius)
    }

    pub(crate) fn pane_geometry(&self) -> PaneGeometry<'_> {
        PaneGeometry {
            view: &self.view,
            geometry: &self.geometry,
            viewport: self.viewport,
            tier: self.lod(),
            port_details_visible: self.detail_opacity() > 0.0,
            port_radius: self.config.port_radius,
        }
    }

    fn is_busy(&self) -> bool {
        self.drag.is_some() || self.keyboard.is_some() || self.view.captured_pointer().is_some()
    }

    pub fn set_view(&mut self, center: [f64; 2], zoom: f64) -> bool {
        if self.is_busy() || !self.view.set_view(center, zoom) {
            return false;
        }
        self.hover = GraphHit::Canvas;
        true
    }

    pub fn set_viewport(&mut self, viewport: Rect) -> bool {
        if self.is_busy() || !self.view.set_pane(viewport) {
            return false;
        }
        self.viewport = viewport;
        self.hover = GraphHit::Canvas;
        true
    }

    pub fn zoom_at(&mut self, position: GraphPoint, factor: f64) -> bool {
        if self.is_busy() || !self.view.zoom_at(position.map(f64::from), factor) {
            return false;
        }
        self.hover = self.hit_test(position);
        true
    }

    pub fn cancel_gesture<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        self.held_wire_keys.clear();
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
        self.keyboard_ports.clear();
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
        self.handle_input_for_device(InputDeviceId::DEFAULT, input, validator, sink)
    }

    /// Routes input from a physical device on the primary seat.
    pub fn handle_input_for_device<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        device: InputDeviceId,
        input: GraphInput,
        validator: &dyn GraphValidator,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        self.handle_input_for_seat(device, SeatId::PRIMARY, input, validator, sink)
    }

    /// Pointer captures accept samples from their initiating device and pointer. Keyboard
    /// edits accept keys from their initiating device and seat. Cancel the pane's gesture
    /// on focus loss or when retiring the owning seat.
    pub fn handle_input_for_seat<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        device: InputDeviceId,
        seat: SeatId,
        input: GraphInput,
        validator: &dyn GraphValidator,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        let owner = |pointer| GraphPointer {
            device,
            pointer,
            seat,
        };
        match input {
            GraphInput::Press {
                pointer,
                button,
                position,
                modifiers,
                space_held,
                selection_tool,
            } => {
                if self.is_busy() || !self.pane_geometry().contains(position) {
                    return Ok(false);
                }
                if self
                    .view
                    .begin_pan(pointer, button, position.map(f64::from), space_held)
                {
                    self.pan_owner = KeyboardOwner { device, seat };
                    self.hover = GraphHit::Canvas;
                    return Ok(true);
                }
                if button != PointerButton::Primary {
                    return Ok(false);
                }
                self.press(owner(pointer), position, modifiers, selection_tool, sink)
            }
            GraphInput::Move { pointer, position } => {
                self.move_pointer(owner(pointer), position, validator, sink)
            }
            GraphInput::Release {
                pointer,
                button,
                position,
            } => self.release(owner(pointer), button, position, validator, sink),
            GraphInput::PointerCancel { pointer } => self.cancel(Some(owner(pointer)), sink),
            GraphInput::Key {
                key,
                modifiers,
                pressed,
            } => self.handle_key(
                KeyboardOwner { device, seat },
                &key,
                modifiers,
                pressed,
                validator,
                sink,
            ),
            GraphInput::InsertReroute { position } => self.insert_reroute(position, sink),
            GraphInput::Reconnect {
                pointer,
                position,
                edge,
                end,
            } => {
                let pane = self.pane_geometry();
                if self.is_busy()
                    || !pane.port_details_visible
                    || !pane.contains(position)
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
                    owner(pointer),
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
        if matches!(drag.action, DragAction::Press { .. } | DragAction::Knife(_))
            || !dt_secs.is_finite()
            || dt_secs <= 0.0
        {
            return Ok(false);
        }
        let dt_secs = dt_secs.min(MAX_AUTO_PAN_STEP);
        let velocity = auto_pan_velocity(self.viewport, drag.position, self.config.auto_pan);
        let zoom = self.view.zoom();
        let before = self.view.center();
        let center =
            std::array::from_fn(|axis| before[axis] + f64::from(velocity[axis]) * dt_secs / zoom);
        let (owner, position) = (drag.owner, drag.position);
        if !self.view.set_view(center, zoom) || self.view.center() == before {
            return Ok(false);
        }
        self.move_pointer(owner, position, validator, sink)
    }

    fn press<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        owner: GraphPointer,
        position: GraphPoint,
        modifiers: Modifiers,
        tool: SelectionTool,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        self.keyboard_ports.remove(&owner.seat);
        if tool == SelectionTool::Knife {
            self.drag = Some(Drag {
                owner,
                position,
                action: DragAction::Knife(smallvec![position]),
            });
            return Ok(true);
        }
        self.hover = self.hit_test(position);
        let toggle = modifiers.shift || modifiers.ctrl || modifiers.meta;
        let action = match self.hover {
            GraphHit::Resize { target, handle } => {
                let Some(baseline) = ResizeBaseline::new(&self.snapshot, target) else {
                    return Ok(false);
                };
                let before = baseline.before;
                let id = TransactionId::allocate();
                sink.apply(GraphTransaction {
                    id,
                    phase: EditPhase::Begin,
                    edit: baseline.edit(before),
                })?;
                let mut edit = EditSession::default();
                edit.begin(id, baseline, before);
                DragAction::Resize(Box::new(ResizeDrag {
                    origin: self.view.screen_to_data(position.map(f64::from)),
                    handle,
                    edit,
                }))
            }
            GraphHit::Port(fixed) => {
                let Some(port) = self.snapshot.port(fixed) else {
                    return Ok(false);
                };
                return self.begin_connection(
                    owner,
                    position,
                    ConnectionStart::new(fixed, port.direction),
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
                    self.selection
                        .click(owner.seat, &self.snapshot, key, toggle);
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
            owner,
            position,
            action,
        });
        Ok(true)
    }

    fn begin_connection<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        owner: GraphPointer,
        position: GraphPoint,
        start: ConnectionStart,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        let Some(gesture) = self.start_connection(position, start, sink)? else {
            return Ok(false);
        };
        self.drag = Some(Drag {
            owner,
            position,
            action: DragAction::Connect(Box::new(ConnectionDrag {
                start_screen: position,
                moved: false,
                gesture,
            })),
        });
        Ok(true)
    }

    fn start_connection<S: TransactionSink<GraphTransaction> + ?Sized>(
        &self,
        position: GraphPoint,
        start: ConnectionStart,
        sink: &mut S,
    ) -> Result<Option<ConnectionGesture>, S::Rejection> {
        let Some(preview) = self.preview(&start, position, None) else {
            return Ok(None);
        };
        let id = TransactionId::allocate();
        sink.apply(start.sample(id, EditPhase::Begin, None))?;
        let mut edit = EditSession::default();
        edit.begin(id, start, None);
        Ok(Some(ConnectionGesture { edit, preview }))
    }

    fn move_pointer<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        owner: GraphPointer,
        position: GraphPoint,
        validator: &dyn GraphValidator,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        if !finite(position) {
            return Ok(false);
        }
        if self.view.captured_pointer().is_some() {
            return Ok(self.owns_pan(owner)
                && self.view.update_pan(owner.pointer, position.map(f64::from)));
        }
        if let Some(drag) = &self.drag {
            if drag.owner != owner {
                return Ok(false);
            }
        } else if self.keyboard.is_none() {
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
            drag.action = DragAction::Move(Box::new(MoveDrag {
                origin: world,
                edit,
                guides: SmallVec::new(),
                splice: None,
            }));
        }
        match &mut drag.action {
            DragAction::Press { .. } => {}
            DragAction::Area(area) => area.update(screen_to_world(&self.view, position)),
            DragAction::Knife(points) => {
                if points.last() != Some(&position) {
                    points.push(position);
                }
            }
            DragAction::Move(movement) => {
                let world = self.view.screen_to_data(position.map(f64::from));
                let raw = std::array::from_fn(|axis| (world[axis] - movement.origin[axis]) as f32);
                if let EditSession::Active {
                    tx,
                    baseline,
                    draft,
                    ..
                } = &movement.edit
                {
                    let (delta, guides) =
                        self.config
                            .snap
                            .apply(&self.snapshot, baseline, raw, self.view.zoom());
                    if baseline.can_project(&self.snapshot, delta) {
                        movement.guides = guides;
                        if *draft != delta {
                            let id = *tx;
                            sink.apply(baseline.sample(id, EditPhase::Live, delta))?;
                            self.project_move(baseline, delta);
                            movement.splice = self.splice_candidate(baseline, delta, validator);
                            movement.edit.update_live(id, delta);
                        }
                    }
                }
            }
            DragAction::Resize(resize) => self.update_resize(resize, position, sink)?,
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
        let Some(baseline) = connection.gesture.edit.baseline() else {
            return Ok(());
        };
        connection.moved |= exceeds_slop(connection.start_screen, position);
        let target = if connection.moved && self.pane_geometry().contains(position) {
            self.snap_target(baseline, position, validator)
        } else {
            None
        };
        self.publish_connection_target(&mut connection.gesture, position, target, sink)?;
        self.hover = connection
            .gesture
            .preview
            .target
            .as_ref()
            .map_or(GraphHit::Canvas, |target| GraphHit::Port(target.port()));
        Ok(())
    }

    fn publish_connection_target<S: TransactionSink<GraphTransaction> + ?Sized>(
        &self,
        gesture: &mut ConnectionGesture,
        position: GraphPoint,
        target: Option<ConnectionTarget>,
        sink: &mut S,
    ) -> Result<(), S::Rejection> {
        if let EditSession::Active {
            tx,
            baseline,
            draft,
            ..
        } = &gesture.edit
        {
            let candidate = match target {
                Some(ConnectionTarget::Valid { draft, .. }) => Some(draft),
                _ => None,
            };
            if let Some(preview) = self.preview(baseline, position, target) {
                gesture.preview = preview;
            }
            if *draft != candidate {
                let id = *tx;
                sink.apply(baseline.sample(id, EditPhase::Live, candidate))?;
                gesture.edit.update_live(id, candidate);
            }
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
        if matches!(closest, ConnectionTarget::Valid { .. }) || distance <= self.config.port_radius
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
        let check = |draft: EdgeDraft| {
            let from = self
                .snapshot
                .port(draft.from)
                .ok_or(ConnectionRejectReason::Direction)?;
            let to = self
                .snapshot
                .port(draft.to)
                .ok_or(ConnectionRejectReason::Direction)?;
            if from.direction == PortDirection::Input || to.direction == PortDirection::Output {
                return Err(ConnectionRejectReason::Direction);
            }
            validator.can_connect(&self.snapshot, draft)
        };
        let draft = start.draft(port, start.free_end);
        match check(draft) {
            Ok(()) => ConnectionTarget::Valid { port, draft },
            Err(reason) => {
                if start.try_reverse {
                    let draft = start.draft(port, start.free_end.opposite());
                    if check(draft).is_ok() {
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
        owner: GraphPointer,
        button: PointerButton,
        position: GraphPoint,
        validator: &dyn GraphValidator,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        if self.owns_pan(owner)
            && self
                .view
                .finish_pan(owner.pointer, button, position.map(f64::from))
        {
            self.hover = self.hit_test(position);
            return Ok(true);
        }
        if button != PointerButton::Primary
            || !self.drag.as_ref().is_some_and(|drag| drag.owner == owner)
        {
            return Ok(false);
        }
        if !finite(position) {
            return self.cancel(Some(owner), sink);
        }
        self.move_pointer(owner, position, validator, sink)?;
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
                    self.selection.click(owner.seat, &self.snapshot, key, false);
                }
                Ok(())
            }
            DragAction::Area(area) => {
                self.finish_area(owner.seat, &area);
                Ok(())
            }
            DragAction::Move(movement) => {
                let splice = movement
                    .splice
                    .filter(|candidate| self.splice_valid(candidate, validator));
                self.finish_move(movement.edit, splice, sink)
            }
            DragAction::Resize(resize) => self.finish_resize(resize.edit, sink),
            DragAction::Connect(connection) => {
                self.finish_connection(connection.gesture.edit, validator, sink)
            }
            DragAction::Knife(points) => {
                let pane = self.pane_geometry();
                let edges: Vec<_> = pane
                    .wires(&self.snapshot, self.viewport, 0.0)
                    .filter(|(_, wire)| pane.wire(wire.cubic).crosses(&points))
                    .map(|(edge, _)| edge.id)
                    .collect();
                if edges.is_empty() {
                    Ok(())
                } else {
                    submit_edit(GraphEdit::DisconnectEdges(edges), sink)
                }
            }
        };
        self.hover = self.hit_test(position);
        result.map(|()| true)
    }

    fn cancel<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        owner: Option<GraphPointer>,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        if owner.is_none()
            && let Some(keyboard) = self.keyboard.take()
        {
            self.cancel_keyboard(keyboard, sink)?;
            return Ok(true);
        }
        if let Some(pointer) = self.view.captured_pointer() {
            return Ok(
                owner.is_none_or(|owner| self.owns_pan(owner) && owner.pointer == pointer)
                    && self.view.cancel_pan(pointer),
            );
        }
        if self
            .drag
            .as_ref()
            .is_some_and(|drag| owner.is_none_or(|owner| owner == drag.owner))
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
            DragAction::Move(movement) => self.cancel_move(movement.edit, sink)?,
            DragAction::Connect(connection) => {
                Self::cancel_connection(connection.gesture.edit, sink)?
            }
            DragAction::Resize(mut resize) => {
                if let Some(id) = resize.edit.active_tx()
                    && let Some(baseline) = resize.edit.cancel(id)
                {
                    self.project_resize(&baseline, baseline.before);
                    sink.apply(GraphTransaction {
                        id,
                        phase: EditPhase::Cancel,
                        edit: baseline.edit(baseline.before),
                    })?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn move_baseline(&self, key: GraphSelectId) -> Option<MoveBaseline> {
        let (nodes, group, anchor, bounds) = match key {
            GraphSelectId::Node(id) => {
                let node = self.snapshot.node(id)?;
                if node.flags.locked || !node_visible(&self.snapshot, node) {
                    return None;
                }
                let mut bounds = node_rect(node);
                let mut nodes = Vec::new();
                for node in self.selected_movable_nodes() {
                    bounds = bounds.bounding_union(node_rect(node))?;
                    nodes.push(NodePosition {
                        node: node.id,
                        before: node.position,
                    });
                }
                nodes.sort_unstable_by_key(|entry| entry.node);
                (nodes, None, node.position, bounds)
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
                (
                    nodes,
                    Some((id, group.rect)),
                    [group.rect.x, group.rect.y],
                    group_rect(group),
                )
            }
            GraphSelectId::Edge(_) => return None,
        };
        Some(MoveBaseline {
            nodes: nodes.into(),
            group,
            anchor,
            bounds,
        })
    }

    fn selected_movable_nodes(&self) -> impl Iterator<Item = &crate::GraphNode> {
        self.selection
            .iter()
            .filter_map(|key| match key {
                GraphSelectId::Node(id) => self.snapshot.node(id),
                _ => None,
            })
            .filter(|node| !node.flags.locked && node_visible(&self.snapshot, node))
    }

    fn project_move(&mut self, baseline: &MoveBaseline, delta: GraphPoint) {
        baseline.project(&mut self.snapshot, delta);
        self.geometry.refresh_nodes(
            &self.snapshot,
            baseline.nodes.iter().map(|entry| entry.node),
        );
        if let Some((id, _)) = baseline.group
            && let Some(group) = self.snapshot.group(id)
        {
            self.geometry.refresh_group(group);
        }
    }

    fn finish_move<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        mut edit: EditSession<MoveBaseline, GraphPoint>,
        splice: Option<GraphEdit>,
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
        let mut transaction = baseline.sample(id, phase, delta);
        if let Some(splice) = splice.filter(|_| phase == EditPhase::Commit) {
            transaction.edit = GraphEdit::Batch(vec![transaction.edit, splice]);
        }
        let result = sink.apply(transaction);
        if result.is_err() || phase == EditPhase::Cancel {
            self.project_move(&baseline, [0.0; 2]);
        }
        result.map(|_| ())
    }

    fn cancel_move<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        mut edit: EditSession<MoveBaseline, GraphPoint>,
        sink: &mut S,
    ) -> Result<(), S::Rejection> {
        if let Some(id) = edit.active_tx()
            && let Some(baseline) = edit.cancel(id)
        {
            self.project_move(&baseline, [0.0; 2]);
            sink.apply(baseline.sample(id, EditPhase::Cancel, [0.0; 2]))?;
        }
        Ok(())
    }

    fn cancel_connection<S: TransactionSink<GraphTransaction> + ?Sized>(
        mut edit: EditSession<ConnectionStart, Option<EdgeDraft>>,
        sink: &mut S,
    ) -> Result<(), S::Rejection> {
        if let Some(id) = edit.active_tx()
            && let Some(baseline) = edit.cancel(id)
        {
            sink.apply(baseline.sample(id, EditPhase::Cancel, None))?;
        }
        Ok(())
    }

    fn owns_pan(&self, owner: GraphPointer) -> bool {
        self.pan_owner.device == owner.device && self.pan_owner.seat == owner.seat
    }

    fn finish_connection<S: TransactionSink<GraphTransaction> + ?Sized>(
        &self,
        mut edit: EditSession<ConnectionStart, Option<EdgeDraft>>,
        validator: &dyn GraphValidator,
        sink: &mut S,
    ) -> Result<(), S::Rejection> {
        let Some(id) = edit.active_tx() else {
            return Ok(());
        };
        let Some((baseline, candidate)) = edit.commit(id) else {
            return Ok(());
        };
        let candidate = candidate.filter(|candidate| {
            validator.can_connect(&self.snapshot, *candidate).is_ok()
                && baseline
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

    fn finish_area(&mut self, seat: SeatId, area: &AreaDrag) {
        let shape = area
            .overlay()
            .and_then(|overlay| AreaShape::new(&self.view, overlay));
        let pane = PaneGeometry {
            view: &self.view,
            geometry: &self.geometry,
            viewport: self.viewport,
            tier: self.lod(),
            port_details_visible: self.detail_opacity() > 0.0,
            port_radius: self.config.port_radius,
        };
        let snapshot = &self.snapshot;
        let keys = shape.iter().flat_map(|shape| {
            pane.nodes(snapshot, pane.viewport)
                .filter(|(_, rect)| shape.matches(rect.clipped))
                .map(|(node, _)| GraphSelectId::Node(node.id))
                .chain(
                    pane.wires(snapshot, pane.viewport, 0.0)
                        .filter(|(_, wire)| {
                            pane.wire(wire.cubic)
                                .intersects(|segment| shape.intersects(segment))
                        })
                        .map(|(edge, _)| GraphSelectId::Edge(edge.id)),
                )
                .chain(
                    pane.groups(snapshot, pane.viewport)
                        .filter(|(_, rect)| shape.matches(rect.clipped))
                        .map(|(group, _)| GraphSelectId::Group(group.id)),
                )
        });
        self.selection.area(seat, snapshot, keys, area.toggle);
    }

    fn update_resize<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        resize: &mut ResizeDrag,
        position: GraphPoint,
        sink: &mut S,
    ) -> Result<(), S::Rejection> {
        let world = self.view.screen_to_data(position.map(f64::from));
        let shift = std::array::from_fn(|axis| world[axis] - resize.origin[axis]);
        if let EditSession::Active {
            tx,
            baseline,
            draft,
            ..
        } = &resize.edit
            && let Some(after) = baseline.resized(resize.handle, shift)
            && *draft != after
            && match baseline.target {
                ResizeTarget::Node(node) => self
                    .snapshot
                    .node(node)
                    .is_some_and(|node| valid_node_bounds(node, after)),
                ResizeTarget::Group(_) => true,
            }
        {
            let id = *tx;
            sink.apply(GraphTransaction {
                id,
                phase: EditPhase::Live,
                edit: baseline.edit(after),
            })?;
            self.project_resize(baseline, after);
            resize.edit.update_live(id, after);
        }
        Ok(())
    }

    fn project_resize(&mut self, baseline: &ResizeBaseline, rect: Rect) {
        match baseline.target {
            ResizeTarget::Node(id) => {
                if let Some(node) = self.snapshot.node_mut(id) {
                    node.position = [rect.x, rect.y];
                    node.size = [rect.width, rect.height];
                    self.geometry.refresh_nodes(&self.snapshot, [id]);
                }
            }
            ResizeTarget::Group(id) => {
                if let Some(group) = self.snapshot.group_mut(id) {
                    group.rect = rect;
                    self.geometry.refresh_group(group);
                }
            }
        }
    }

    fn finish_resize<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        mut edit: EditSession<ResizeBaseline, Rect>,
        sink: &mut S,
    ) -> Result<(), S::Rejection> {
        let Some(id) = edit.active_tx() else {
            return Ok(());
        };
        let Some((baseline, after)) = edit.commit(id) else {
            return Ok(());
        };
        let phase = if after == baseline.before {
            EditPhase::Cancel
        } else {
            EditPhase::Commit
        };
        let result = sink.apply(GraphTransaction {
            id,
            phase,
            edit: baseline.edit(after),
        });
        if result.is_err() {
            self.project_resize(&baseline, baseline.before);
        }
        result.map(|_| ())
    }

    fn insert_reroute<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        position: GraphPoint,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        if self.is_busy() {
            return Ok(false);
        }
        let GraphHit::Edge(edge) = self.hit_test(position) else {
            return Ok(false);
        };
        let Some((edge, nearest)) = self
            .snapshot
            .edge(edge)
            .zip(self.geometry.wire(edge))
            .and_then(|(edge, wire)| {
                self.pane_geometry()
                    .wire(wire.cubic)
                    .nearest(
                        position,
                        self.config.wire_hit_radius.max(edge.style.width * 0.5),
                    )
                    .map(|(point, _)| (edge.id, point))
            })
        else {
            return Ok(false);
        };
        let position = screen_to_world(&self.view, nearest);
        if !finite(position) {
            return Ok(false);
        }
        submit_edit(GraphEdit::InsertReroute { edge, position }, sink)?;
        Ok(true)
    }

    fn splice_valid(&self, candidate: &GraphEdit, validator: &dyn GraphValidator) -> bool {
        let GraphEdit::SpliceNodeOnEdge {
            node,
            edge,
            in_port,
            out_port,
        } = *candidate
        else {
            return false;
        };
        let Some(original) = self.snapshot.edge(edge) else {
            return false;
        };
        [
            (original.from(), PortRef::new(node, in_port)),
            (PortRef::new(node, out_port), original.to()),
        ]
        .into_iter()
        .all(|(from, to)| {
            validator
                .can_connect(
                    &self.snapshot,
                    EdgeDraft {
                        from,
                        to,
                        replacing: Some(edge),
                    },
                )
                .is_ok()
        })
    }

    fn splice_candidate(
        &self,
        baseline: &MoveBaseline,
        delta: GraphPoint,
        validator: &dyn GraphValidator,
    ) -> Option<GraphEdit> {
        let [moved] = baseline.nodes.as_ref() else {
            return None;
        };
        if baseline.group.is_some() || !baseline.changed(delta) {
            return None;
        }
        let node = self.snapshot.node(moved.node)?;
        if node.collapsed || node.ports.len() < 2 {
            return None;
        }
        let pane = self.pane_geometry();
        let bounds = pane.node(&self.snapshot, node)?.clipped;
        let region = SelectionRect::new(bounds, SelectionMatch::Intersects)?;
        let center = [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ];
        pane.wires(&self.snapshot, bounds, 0.0)
            .filter_map(|(edge, wire)| {
                let id = edge.id;
                if edge.from_node == node.id || edge.to_node == node.id {
                    return None;
                }
                let wire = pane.wire(wire.cubic);
                if !wire.intersects(|segment| region.intersects_polyline(&segment, false)) {
                    return None;
                }
                let (_, distance) = wire.nearest(center, bounds.width.hypot(bounds.height))?;
                for input in node
                    .ports
                    .iter()
                    .filter(|port| port.direction != PortDirection::Output)
                {
                    let incoming = EdgeDraft {
                        from: edge.from(),
                        to: PortRef::new(node.id, input.key),
                        replacing: Some(id),
                    };
                    if validator.can_connect(&self.snapshot, incoming).is_err() {
                        continue;
                    }
                    if let Some(output) = node
                        .ports
                        .iter()
                        .filter(|port| {
                            port.key != input.key && port.direction != PortDirection::Input
                        })
                        .find(|port| {
                            validator
                                .can_connect(
                                    &self.snapshot,
                                    EdgeDraft {
                                        from: PortRef::new(node.id, port.key),
                                        to: edge.to(),
                                        replacing: Some(id),
                                    },
                                )
                                .is_ok()
                        })
                    {
                        return Some((
                            distance,
                            GraphEdit::SpliceNodeOnEdge {
                                node: node.id,
                                edge: id,
                                in_port: input.key,
                                out_port: output.key,
                            },
                        ));
                    }
                }
                None
            })
            .min_by(|left, right| left.0.total_cmp(&right.0))
            .map(|(_, edit)| edit)
    }
}

fn submit_edit<S: TransactionSink<GraphTransaction> + ?Sized>(
    edit: GraphEdit,
    sink: &mut S,
) -> Result<(), S::Rejection> {
    let id = TransactionId::allocate();
    sink.apply(GraphTransaction {
        id,
        phase: EditPhase::Begin,
        edit: edit.clone(),
    })?;
    sink.apply(GraphTransaction {
        id,
        phase: EditPhase::Commit,
        edit,
    })
    .map(|_| ())
}

fn exceeds_slop(start: GraphPoint, end: GraphPoint) -> bool {
    screen_distance(start, end) >= DRAG_SLOP
}
