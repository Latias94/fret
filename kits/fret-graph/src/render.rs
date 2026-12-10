//! Extracts graph paint and vertex-pulled stroke batches into the shared `DrawList` ABI.

use std::num::NonZeroU32;

use fret_canvas::{
    CanvasCmd, GridAxis, Painter2D, PathBuilder, SdfCurveInstance, Stroke, StrokeBatch, StrokeMesh,
    StrokeOptions, StrokePaint, StrokeVertex, ViewPanner,
};
use fret_core::{
    NodeId, TreeId,
    text::{ResolvedTextStyle, TextLayoutCache, TextOverflow},
};
use fret_render::{
    BorderWidths, ClipShape, Color, Corners, DrawCmd, DrawList, MaterialId, QuadPaint, Rect,
    StrokeLineCap,
};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    ConnectionTarget, EdgeId, GraphController, GraphHit, GraphLodTier, GraphNodeId, GraphPoint,
    GraphSelectId, GroupId, PortRef, SelectionOverlay,
    geometry::{FLATNESS_PX, group_rect, node_rect, port_anchor, screen_rect, world_to_screen},
    model::valid_rect,
};

/// Append to `fret_render::QUAD_SHADER_PRELUDE` for a triangle-list material. Bind the
/// buffer from [`GraphRenderOutput::write_stroke_upload`] as read-only storage at group 1,
/// binding 0. Use premultiplied alpha blending and declare the material shader-clipped.
pub const STROKE_SHADER_WGSL: &str = include_str!("stroke.wgsl");

/// Wire rendering for one graph pane. Analytic cubics use the batchable quad ABI.
/// Arrowheads still use the registered feathered triangle-list material.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphWirePaint {
    Stroke(MaterialId),
    Analytic {
        curve: MaterialId,
        stroke: MaterialId,
    },
}

impl GraphWirePaint {
    fn stroke(self) -> MaterialId {
        match self {
            Self::Stroke(stroke) | Self::Analytic { stroke, .. } => stroke,
        }
    }
}

/// Detail projection between the graph underlay and overlay. Compute retained widget layout
/// from `card` only when this callback is run. Schematic frames skip the callback altogether.
#[derive(Debug, Clone, Copy)]
pub struct GraphWidgetLayer<'a> {
    pub labels: &'a [GraphLabel],
    pub opacity: f32,
    graph: &'a GraphController,
}

impl GraphWidgetLayer<'_> {
    pub fn card(&self, id: GraphNodeId) -> Option<Rect> {
        let snapshot = self.graph.snapshot();
        let bounds = self
            .graph
            .pane_geometry()
            .node(snapshot, snapshot.node(id)?)?;
        Some(bounds.bounds)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraphPaint {
    pub scale_factor: f32,
    pub show_grid: bool,
    pub background: Color,
    pub grid_minor: Color,
    pub grid_major: Color,
    pub group: Color,
    pub node: Color,
    pub header: Color,
    pub port: Color,
    pub selection: Color,
    pub connection_ok: Color,
    pub connection_rejected: Color,
    pub selection_fill: Color,
}

impl Default for GraphPaint {
    fn default() -> Self {
        Self {
            scale_factor: 1.0,
            show_grid: true,
            background: Color::from_srgb8(22, 26, 33, 255),
            grid_minor: Color::from_srgb8(34, 40, 50, 255),
            grid_major: Color::from_srgb8(47, 55, 67, 255),
            group: Color::from_srgb8(35, 42, 54, 215),
            node: Color::from_srgb8(44, 52, 65, 255),
            header: Color::from_srgb8(65, 78, 97, 255),
            port: Color::from_srgb8(169, 184, 204, 255),
            selection: Color::from_srgb8(105, 174, 255, 255),
            connection_ok: Color::from_srgb8(93, 221, 167, 255),
            connection_rejected: Color::from_srgb8(255, 110, 112, 255),
            selection_fill: Color::from_srgb8(105, 174, 255, 38),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GraphLabelKind {
    Node(GraphNodeId),
    Port(PortRef),
    Edge(EdgeId),
    Group(GroupId),
}

#[derive(Debug, Clone, PartialEq)]
pub struct GraphLabel {
    pub kind: GraphLabelKind,
    pub text: SmolStr,
    /// Surface-local text box in logical pixels.
    pub rect: Rect,
}

impl GraphLabel {
    /// Shapes a single line using the host's fonts and stable text cache key.
    /// Uses end ellipsis by default when the label exceeds the projected width.
    /// All text commands in `out` must share this cache's font scope.
    pub fn paint(
        &self,
        out: &mut DrawList,
        text: &mut TextLayoutCache,
        key: (TreeId, NodeId),
        mut style: ResolvedTextStyle<'_>,
        scale: f32,
        color: Color,
    ) {
        style.font_size = style.font_size.min(self.rect.height * 0.8);
        style.wrap = false;
        style.max_lines = Some(NonZeroU32::MIN);
        if style.text_overflow == TextOverflow::Clip {
            style.text_overflow = TextOverflow::Ellipsis;
        }
        let glyphs = text.shape_glyph_runs(key, &self.text, style, Some(self.rect.width), scale);
        if glyphs.is_empty() {
            return;
        }
        out.push(DrawCmd::PushClip(ClipShape::new(
            self.rect,
            Corners::default(),
        )));
        out.push_glyph_run_at(glyphs, color, (self.rect.x, self.rect.y));
        out.push(DrawCmd::PopClip);
        out.set_font_scope(text.font_scope());
    }
}

/// Reusable frame buffers. Geometry and label projection are available without a font atlas.
#[derive(Debug, Default)]
pub struct GraphRenderOutput {
    draw_list: DrawList,
    mesh: StrokeMesh,
    batches: SmallVec<[StrokeBatch; 3]>,
    labels: Vec<GraphLabel>,
    viewport: Rect,
    path: PathBuilder,
    painter: Painter2D,
    arrows: Vec<([GraphPoint; 3], Color)>,
}

impl GraphRenderOutput {
    pub fn draw_list(&self) -> &DrawList {
        &self.draw_list
    }
    pub fn wire_mesh(&self) -> &StrokeMesh {
        &self.mesh
    }
    pub fn wire_batches(&self) -> &[StrokeBatch] {
        &self.batches
    }
    pub fn labels(&self) -> &[GraphLabel] {
        &self.labels
    }

    /// Writes packed `StrokeVertex` words followed by `u32` indices. Material payload word 0
    /// is the absolute index-word offset for the draw. Indices address six-word vertices.
    pub fn write_stroke_upload(&self, bytes: &mut Vec<u8>) {
        bytes.clear();
        self.mesh.append_vertex_bytes(bytes);
        self.mesh.append_index_bytes(bytes);
    }

    /// Records the clipped wire, arrowhead, and live preview layers to a caller's draw list.
    /// Use [`build_graph_sandwich`] to integrate analytic wire draws and retained widgets.
    pub fn emit_wire_layer(&self, out: &mut DrawList, material: MaterialId) {
        if self.batches.is_empty() {
            return;
        }
        out.push(DrawCmd::PushClip(ClipShape::new(
            self.viewport,
            Corners::default(),
        )));
        emit_batches(&self.mesh, &self.batches, out, material);
        out.push(DrawCmd::PopClip);
    }
}

/// Extracts the pane in paint order. `wire_material` is the host's registered triangle-list
/// material for [`GraphRenderOutput::write_stroke_upload`]. Labels use [`GraphLabel::paint`].
pub fn build_graph_scene(
    graph: &GraphController,
    paint: &GraphPaint,
    wire_material: MaterialId,
    out: &mut GraphRenderOutput,
) {
    build_graph_sandwich(
        graph,
        paint,
        GraphWirePaint::Stroke(wire_material),
        out,
        |_, _| {},
    );
}

/// Records background, groups, wires and card silhouettes, then caller-owned retained
/// widgets, then ports, connection preview and editing feedback inside one pane clip.
/// Below the schematic threshold the underlay still paints and the widget callback is skipped.
pub fn build_graph_sandwich(
    graph: &GraphController,
    paint: &GraphPaint,
    wires: GraphWirePaint,
    out: &mut GraphRenderOutput,
    retained: impl FnOnce(&mut DrawList, GraphWidgetLayer<'_>),
) {
    let mut draw = std::mem::take(&mut out.draw_list);
    draw.clear();
    record_graph_sandwich(graph, paint, wires, out, &mut draw, retained);
    out.draw_list = draw;
}

/// Appends a clipped sandwich to an existing surface `DrawList`, sharing its side tables.
/// Use this variant from a retained `PaintOverlay` or another host paint seam.
pub fn record_graph_sandwich(
    graph: &GraphController,
    paint: &GraphPaint,
    wires: GraphWirePaint,
    out: &mut GraphRenderOutput,
    draw: &mut DrawList,
    retained: impl FnOnce(&mut DrawList, GraphWidgetLayer<'_>),
) {
    let viewport = graph.viewport();
    out.viewport = viewport;
    out.mesh.clear();
    out.batches.clear();
    out.labels.clear();
    out.painter.clear();
    out.arrows.clear();
    draw.push(DrawCmd::PushClip(ClipShape::new(
        viewport,
        Corners::default(),
    )));
    quad(draw, viewport, paint.background, Color::TRANSPARENT);
    if paint.show_grid {
        paint_grid(graph.view(), viewport, paint, draw);
    }
    paint_groups(graph, paint, out, draw);
    let (underlay_batches, preview) = build_wires(graph, paint, wires, out, draw);
    emit_batches(
        &out.mesh,
        &out.batches[..underlay_batches],
        draw,
        wires.stroke(),
    );
    paint_nodes(graph, paint, out, draw);
    let opacity = graph.detail_opacity();
    prepare_ports(graph, paint, out, opacity);
    if graph.lod() != GraphLodTier::Overview && opacity > 0.0 {
        retained(
            draw,
            GraphWidgetLayer {
                labels: &out.labels,
                opacity,
                graph,
            },
        );
    }
    match (wires, preview) {
        (GraphWirePaint::Analytic { curve, .. }, Some(preview)) => {
            preview.emit(draw, curve, paint.scale_factor);
        }
        _ => emit_batches(
            &out.mesh,
            &out.batches[underlay_batches..],
            draw,
            wires.stroke(),
        ),
    }
    out.painter.emit_draw_list(draw, FLATNESS_PX);
    out.painter.clear();
    paint_selection(graph, paint, draw);
    paint_edit_feedback(graph, paint, draw);
    draw.push(DrawCmd::PopClip);
}

fn paint_grid(view: &ViewPanner, viewport: Rect, paint: &GraphPaint, out: &mut DrawList) {
    for tick in view.grid_lines() {
        let line = match tick.axis {
            GridAxis::X => Rect::new(tick.screen as f32 - 0.5, viewport.y, 1.0, viewport.height),
            GridAxis::Y => Rect::new(viewport.x, tick.screen as f32 - 0.5, viewport.width, 1.0),
        };
        let color = if tick.major {
            paint.grid_major
        } else {
            paint.grid_minor
        };
        quad(out, line, color, Color::TRANSPARENT);
    }
}

fn paint_groups(
    graph: &GraphController,
    paint: &GraphPaint,
    out: &mut GraphRenderOutput,
    draw: &mut DrawList,
) {
    let pane = graph.pane_geometry();
    for (group, projected) in pane.groups(graph.snapshot(), pane.viewport) {
        let rect = group_rect(group);
        let header = pane.header(rect);
        let border = selection_border(graph, GraphSelectId::Group(group.id), paint);
        quad(draw, projected.bounds, paint.group, border);
        quad(draw, header, paint.header, Color::TRANSPARENT);
        if pane.tier != GraphLodTier::Overview {
            push_label(
                out,
                GraphLabelKind::Group(group.id),
                &group.title,
                label_inset(header),
            );
        }
    }
}

fn build_wires(
    graph: &GraphController,
    paint: &GraphPaint,
    renderer: GraphWirePaint,
    out: &mut GraphRenderOutput,
    draw: &mut DrawList,
) -> (usize, Option<SdfCurveInstance>) {
    let pane = graph.pane_geometry();
    let space = StrokeSpace {
        viewport: pane.viewport,
        scale: paint.scale_factor,
    };
    let preview = graph.connection_preview();
    let padding = match renderer {
        GraphWirePaint::Analytic { .. } if space.scale.is_finite() && space.scale > 0.0 => {
            2.0 / space.scale
        }
        _ => 2.0,
    };
    for (edge, wire) in graph.visible_wires(padding) {
        let id = edge.id;
        if preview.and_then(|preview| preview.replacing) == Some(id) {
            continue;
        }
        let color = if graph.splice_preview_edge() == Some(id) {
            paint.connection_ok
        } else if graph.selection().contains(GraphSelectId::Edge(id)) {
            paint.selection
        } else {
            edge.style.color
        };
        let projected = pane.wire(wire.cubic);
        let emitted = match renderer {
            GraphWirePaint::Analytic { curve, .. } => space
                .analytic(projected.cubic, color, edge.style.width)
                .is_some_and(|instance| instance.emit(draw, curve, space.scale)),
            GraphWirePaint::Stroke(_) => {
                projected.visible()
                    && space.append_cubic(out, projected.cubic, color, edge.style.width)
            }
        };
        if emitted {
            if edge.style.directed
                && let Some(points) = wire.arrowhead(pane.view, 11.0, 8.0)
            {
                out.arrows.push((points, color));
            }
            if graph.lod() != GraphLodTier::Overview && !edge.label.is_empty() {
                let cubic = projected.cubic;
                let [x, y] = std::array::from_fn(|axis| {
                    (cubic[0][axis] + 3.0 * cubic[1][axis] + 3.0 * cubic[2][axis] + cubic[3][axis])
                        / 8.0
                });
                push_label(
                    out,
                    GraphLabelKind::Edge(id),
                    &edge.label,
                    Rect::new(x - 54.0, y - 20.0, 108.0, 16.0),
                );
            }
        }
    }
    let wires = out.mesh.finish_batch();
    let mut stroke_preview = None;
    let mut analytic_preview = None;
    if let Some(preview) = preview {
        let color = match preview.target {
            Some(ConnectionTarget::Valid { .. }) => paint.connection_ok,
            Some(ConnectionTarget::Rejected { .. }) => paint.connection_rejected,
            None => paint.selection,
        };
        let projected = pane.wire(preview.cubic);
        match renderer {
            GraphWirePaint::Analytic { .. } => {
                analytic_preview = space.analytic(projected.cubic, color, 2.0)
            }
            GraphWirePaint::Stroke(_) if projected.visible() => {
                space.append_cubic(out, projected.cubic, color, 2.0);
                stroke_preview = out.mesh.finish_batch();
            }
            GraphWirePaint::Stroke(_) => {}
        }
    }
    out.batches.extend(wires);
    out.batches
        .extend(append_arrows(&mut out.mesh, &out.arrows));
    let underlay = out.batches.len();
    out.batches.extend(stroke_preview);
    (underlay, analytic_preview)
}

struct StrokeSpace {
    viewport: Rect,
    scale: f32,
}

impl StrokeSpace {
    fn analytic(
        &self,
        points: [GraphPoint; 4],
        color: Color,
        width: f32,
    ) -> Option<SdfCurveInstance> {
        let instance = SdfCurveInstance::new(points, width, StrokeLineCap::Round, color)?;
        instance.bounds(self.scale)?.intersection(self.viewport)?;
        Some(instance)
    }

    fn append_cubic(
        &self,
        out: &mut GraphRenderOutput,
        [start, first, second, end]: [GraphPoint; 4],
        color: Color,
        width: f32,
    ) -> bool {
        out.path.clear().move_to(start).cubic_to(first, second, end);
        let options = StrokeOptions {
            width,
            paint: StrokePaint::Solid(color),
            ..Default::default()
        };
        out.mesh.append_path(
            out.path.as_path(),
            options,
            self.scale,
            FLATNESS_PX,
            Some(self.viewport),
        )
    }
}

fn append_arrows(
    mesh: &mut StrokeMesh,
    arrows: &[([GraphPoint; 3], Color)],
) -> Option<StrokeBatch> {
    let start = u32::try_from(mesh.indices.len()).ok()?;
    let mut bounds: Option<Rect> = None;
    for &(points, color) in arrows {
        let Some(base) = u32::try_from(mesh.vertices.len())
            .ok()
            .filter(|&index| index <= u32::MAX - 2)
        else {
            break;
        };
        if mesh.indices.len() > u32::MAX as usize - 3 {
            break;
        }
        let alpha = color.a.clamp(0.0, 1.0);
        let color = [color.r * alpha, color.g * alpha, color.b * alpha, alpha];
        let [first, second, third] = points;
        let [x, y] = std::array::from_fn(|axis| first[axis].min(second[axis]).min(third[axis]));
        let [right, bottom] =
            std::array::from_fn(|axis| first[axis].max(second[axis]).max(third[axis]));
        let rect = Rect::new(x, y, right - x, bottom - y);
        let Some(merged) = bounds.map_or(Some(rect), |bounds| bounds.bounding_union(rect)) else {
            continue;
        };
        bounds = Some(merged);
        mesh.vertices
            .extend(points.map(|position| StrokeVertex { position, color }));
        mesh.indices.extend([base, base + 1, base + 2]);
    }
    let bounds = bounds?;
    mesh.bounds = mesh
        .bounds
        .and_then(|other| other.bounding_union(bounds))
        .or(Some(bounds));
    Some(StrokeBatch {
        indices: start..u32::try_from(mesh.indices.len()).ok()?,
        bounds,
    })
}

fn emit_batches(
    mesh: &StrokeMesh,
    batches: &[StrokeBatch],
    out: &mut DrawList,
    material: MaterialId,
) {
    if let Some(offset) = mesh
        .vertices
        .len()
        .checked_mul(StrokeVertex::BYTE_SIZE / size_of::<u32>())
        .and_then(|words| u32::try_from(words).ok())
    {
        for batch in batches {
            batch.emit_vertex_pulled_material(out, material, offset, 1.0);
        }
    }
}

fn paint_nodes(
    graph: &GraphController,
    paint: &GraphPaint,
    out: &mut GraphRenderOutput,
    draw: &mut DrawList,
) {
    let pane = graph.pane_geometry();
    for (node, screen) in graph.visible_nodes() {
        let header = pane.header(node_rect(node));
        quad(draw, screen, paint.node, Color::TRANSPARENT);
        quad(draw, header, paint.header, Color::TRANSPARENT);
        let border = selection_border(graph, GraphSelectId::Node(node.id), paint);
        if border.a > 0.0 {
            quad(draw, screen, Color::TRANSPARENT, border);
        }
        if pane.tier != GraphLodTier::Overview {
            push_label(
                out,
                GraphLabelKind::Node(node.id),
                &node.title,
                label_inset(header),
            );
        }
    }
}

fn prepare_ports(
    graph: &GraphController,
    paint: &GraphPaint,
    out: &mut GraphRenderOutput,
    opacity: f32,
) {
    let snapshot = graph.snapshot();
    let pane = graph.pane_geometry();
    let target = graph
        .connection_preview()
        .and_then(|preview| preview.target.as_ref());
    let radius = pane.port_radius;
    if !pane.port_details_visible {
        // Keyboard ports remain visible when the camera is too far out for pointer port targets.
        for (reference, color) in graph
            .focused_port()
            .map(|port| (port, paint.selection))
            .into_iter()
            .chain(target.map(|target| (target.port(), paint.connection_ok)))
        {
            if let Some((node, port)) = snapshot.node(reference.node).zip(snapshot.port(reference))
            {
                out.painter.push(CanvasCmd::Circle {
                    center: world_to_screen(pane.view, port_anchor(node, port).point),
                    radius,
                    fill_color: color,
                    stroke: None,
                });
            }
        }
        return;
    }
    let mut feedback = None;
    for (node, port, anchor) in graph.visible_ports() {
        let reference = PortRef::new(node.id, port.key);
        let [x, y] = anchor.point;
        let active = target.filter(|target| target.port() == reference);
        let color = match active {
            Some(ConnectionTarget::Valid { .. }) => paint.connection_ok,
            Some(ConnectionTarget::Rejected { .. }) => paint.connection_rejected,
            None if graph.focused_port() == Some(reference)
                || graph.hover() == GraphHit::Port(reference) =>
            {
                paint.selection
            }
            None => Color {
                a: paint.port.a * opacity,
                ..paint.port
            },
        };
        let marker = CanvasCmd::Circle {
            center: anchor.point,
            radius,
            fill_color: color,
            stroke: None,
        };
        if pane.tier == GraphLodTier::Compact && active.is_some() {
            feedback = Some(marker);
        } else {
            out.painter.push(marker);
        }
        if pane.tier == GraphLodTier::Full {
            let card = screen_rect(pane.view, node_rect(node));
            let room = (card.width * 0.5 - radius - 6.0).max(0.0);
            let left = if anchor.normal[0] > 0.0 {
                x - radius - 4.0 - room
            } else {
                x + radius + 4.0
            };
            let label = Rect::new(left, y - 7.0, room, 14.0);
            if let Some(rect) = label.intersection(card) {
                push_label(out, GraphLabelKind::Port(reference), &port.label, rect);
            }
        }
    }
    if let Some(marker) = feedback {
        out.painter.push(marker);
    }
}

fn paint_selection(graph: &GraphController, paint: &GraphPaint, draw: &mut DrawList) {
    match graph.selection_overlay() {
        Some(SelectionOverlay::Marquee(rect)) => quad(
            draw,
            screen_rect(graph.view(), rect),
            paint.selection_fill,
            paint.selection,
        ),
        Some(SelectionOverlay::Lasso(points)) => {
            let segments =
                points
                    .iter()
                    .zip(points.iter().cycle().skip(1))
                    .map(|(&start, &end)| {
                        [start, end].map(|point| world_to_screen(graph.view(), point))
                    });
            Painter2D::emit_segments(
                draw,
                segments,
                Stroke {
                    width: 1.0,
                    color: paint.selection,
                },
            );
        }
        None => {}
    }
}

fn paint_edit_feedback(graph: &GraphController, paint: &GraphPaint, draw: &mut DrawList) {
    Painter2D::emit_segments(
        draw,
        graph.alignment_guides().iter().map(|guide| {
            guide
                .segment
                .map(|point| world_to_screen(graph.view(), point))
        }),
        Stroke {
            width: 1.0,
            color: paint.selection,
        },
    );
    Painter2D::emit_segments(
        draw,
        graph.knife_path().windows(2).map(|pair| [pair[0], pair[1]]),
        Stroke {
            width: 2.0,
            color: paint.connection_rejected,
        },
    );
    for grip in graph.resize_grips() {
        let color = if graph.hover()
            == (GraphHit::Resize {
                target: grip.target,
                handle: grip.handle,
            }) {
            paint.selection
        } else {
            paint.background
        };
        quad(draw, grip.rect, color, paint.selection);
    }
}

fn selection_border(graph: &GraphController, id: GraphSelectId, paint: &GraphPaint) -> Color {
    if graph.selection().contains(id) {
        paint.selection
    } else {
        Color::TRANSPARENT
    }
}

fn label_inset(rect: Rect) -> Rect {
    let padding = (rect.height * 0.23).min(rect.width * 0.25);
    Rect::new(
        rect.x + padding,
        rect.y,
        rect.width - padding * 2.0,
        rect.height,
    )
}

fn push_label(out: &mut GraphRenderOutput, kind: GraphLabelKind, text: &SmolStr, rect: Rect) {
    if !text.is_empty() && valid_rect(rect) && rect.intersection(out.viewport).is_some() {
        out.labels.push(GraphLabel {
            kind,
            text: text.clone(),
            rect,
        });
    }
}

fn quad(out: &mut DrawList, rect: Rect, fill: Color, border: Color) {
    if valid_rect(rect) {
        out.push_quad(
            rect,
            fill,
            BorderWidths::all(if border.a > 0.0 { 1.0 } else { 0.0 }),
            1.0,
            QuadPaint {
                border_color: border,
                ..Default::default()
            },
        );
    }
}
