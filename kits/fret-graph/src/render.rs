//! Extracts graph paint and vertex-pulled stroke batches into the shared `DrawList` ABI.

use std::num::NonZeroU32;

use fret_canvas::{
    CanvasCmd, GridAxis, Painter2D, PathBuilder, StrokeBatch, StrokeMesh, StrokeOptions,
    StrokePaint, StrokeVertex, ViewGrid, ViewPanner,
};
use fret_core::{
    NodeId, TreeId,
    text::{ResolvedTextStyle, TextLayoutCache, TextOverflow},
};
use fret_render::{
    BorderWidths, ClipShape, Color, Corners, DrawCmd, DrawList, MaterialId, QuadPaint, Rect,
};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    ConnectionTarget, EdgeId, GraphController, GraphHit, GraphLodTier, GraphNodeId, GraphPoint,
    GraphSelectId, GroupId, PortRef, SelectionOverlay,
    geometry::{
        FLATNESS_PX, group_rect, header_rect, node_rect, node_visible, port_anchor, screen_rect,
        world_length, world_to_screen,
    },
    model::valid_rect,
};

/// Append to `fret_render::QUAD_SHADER_PRELUDE` for a triangle-list material. Bind the
/// buffer from [`GraphRenderOutput::write_stroke_upload`] as read-only storage at group 1,
/// binding 0. Use premultiplied alpha blending and declare the material shader-clipped.
pub const STROKE_SHADER_WGSL: &str = include_str!("stroke.wgsl");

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
    let viewport = graph.viewport();
    out.viewport = viewport;
    out.draw_list.clear();
    out.mesh.clear();
    out.batches.clear();
    out.labels.clear();
    out.painter.clear();
    out.arrows.clear();
    out.draw_list.push(DrawCmd::PushClip(ClipShape::new(
        viewport,
        Corners::default(),
    )));
    quad(
        &mut out.draw_list,
        viewport,
        paint.background,
        Color::TRANSPARENT,
    );
    if paint.show_grid {
        paint_grid(graph.view().grid(), viewport, paint, &mut out.draw_list);
    }
    paint_groups(graph, paint, out);
    build_wires(graph, paint, out);
    emit_batches(&out.mesh, &out.batches, &mut out.draw_list, wire_material);
    paint_nodes(graph, paint, out);
    paint_selection(graph, paint, out);
    out.draw_list.push(DrawCmd::PopClip);
}

fn paint_grid(grid: ViewGrid, viewport: Rect, paint: &GraphPaint, out: &mut DrawList) {
    for tick in grid.ticks {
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

fn paint_groups(graph: &GraphController, paint: &GraphPaint, out: &mut GraphRenderOutput) {
    let visible = graph.view().visible_data_rect();
    for group in graph.snapshot().groups() {
        let rect = group_rect(group);
        if !overlaps(rect, visible) {
            continue;
        }
        let header = screen_rect(graph.view(), header_rect(rect));
        let border = selection_border(graph, GraphSelectId::Group(group.id), paint);
        quad(
            &mut out.draw_list,
            screen_rect(graph.view(), rect),
            paint.group,
            border,
        );
        quad(&mut out.draw_list, header, paint.header, Color::TRANSPARENT);
        push_label(
            out,
            GraphLabelKind::Group(group.id),
            &group.title,
            label_inset(header),
        );
    }
}

fn build_wires(graph: &GraphController, paint: &GraphPaint, out: &mut GraphRenderOutput) {
    let view = graph.view();
    let space = StrokeSpace {
        view,
        cull: view.visible_data_rect(),
        scale: (f64::from(paint.scale_factor) * view.zoom()) as f32,
        tolerance: world_length(view, FLATNESS_PX),
    };
    let preview = graph.connection_preview();
    for (id, wire) in graph.geometry().wires() {
        if preview.and_then(|preview| preview.replacing) == Some(id) {
            continue;
        }
        let Some(edge) = graph.snapshot().edge(id) else {
            continue;
        };
        let color = if graph.selection().contains(GraphSelectId::Edge(id)) {
            paint.selection
        } else {
            edge.style.color
        };
        if space.append_cubic(out, wire.cubic, color, edge.style.width) {
            if edge.style.directed
                && let Some(points) = wire.arrowhead(view, 11.0, 8.0)
            {
                out.arrows.push((points, color));
            }
            if graph.lod() != GraphLodTier::Overview && !edge.label.is_empty() {
                let cubic = wire.screen_cubic(view);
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
    let mut preview_batch = None;
    if let Some(preview) = preview {
        let color = match preview.target {
            Some(ConnectionTarget::Valid { .. }) => paint.connection_ok,
            Some(ConnectionTarget::Rejected { .. }) => paint.connection_rejected,
            None => paint.selection,
        };
        space.append_cubic(out, preview.cubic, color, 2.0);
        preview_batch = out.mesh.finish_batch();
    }
    for vertex in &mut out.mesh.vertices {
        vertex.position = world_to_screen(view, vertex.position);
    }
    out.mesh.bounds = out.mesh.bounds.map(|bounds| screen_rect(view, bounds));
    let screen_batch = |mut batch: StrokeBatch| {
        batch.bounds = screen_rect(view, batch.bounds);
        batch
    };
    out.batches.extend(wires.map(screen_batch));
    out.batches
        .extend(append_arrows(&mut out.mesh, &out.arrows));
    out.batches.extend(preview_batch.map(screen_batch));
}

struct StrokeSpace<'a> {
    view: &'a ViewPanner,
    cull: Rect,
    scale: f32,
    tolerance: f32,
}

impl StrokeSpace<'_> {
    fn append_cubic(
        &self,
        out: &mut GraphRenderOutput,
        [start, first, second, end]: [GraphPoint; 4],
        color: Color,
        width: f32,
    ) -> bool {
        out.path.clear().move_to(start).cubic_to(first, second, end);
        let options = StrokeOptions {
            width: world_length(self.view, width),
            paint: StrokePaint::Solid(color),
            ..Default::default()
        };
        out.mesh.append_path(
            out.path.as_path(),
            options,
            self.scale,
            self.tolerance,
            Some(self.cull),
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

fn paint_nodes(graph: &GraphController, paint: &GraphPaint, out: &mut GraphRenderOutput) {
    let snapshot = graph.snapshot();
    let view = graph.view();
    let visible = view.visible_data_rect();
    let nodes = || snapshot.nodes().filter(|node| node_visible(snapshot, node));
    for node in nodes() {
        let rect = node_rect(node);
        if !overlaps(rect, visible) {
            continue;
        }
        let screen = screen_rect(view, rect);
        let header = screen_rect(view, header_rect(rect));
        quad(&mut out.draw_list, screen, paint.node, Color::TRANSPARENT);
        quad(&mut out.draw_list, header, paint.header, Color::TRANSPARENT);
        let border = selection_border(graph, GraphSelectId::Node(node.id), paint);
        if border.a > 0.0 {
            quad(&mut out.draw_list, screen, Color::TRANSPARENT, border);
        }
        push_label(
            out,
            GraphLabelKind::Node(node.id),
            &node.title,
            label_inset(header),
        );
    }
    if !graph.lod().shows_ports() {
        return;
    }
    let radius = graph.port_radius();
    let target = graph
        .connection_preview()
        .and_then(|preview| preview.target.as_ref());
    for node in nodes().filter(|node| !node.collapsed) {
        let card = screen_rect(view, node_rect(node));
        for port in &node.ports {
            let reference = PortRef::new(node.id, port.key);
            let anchor = port_anchor(node, port);
            let [x, y] = world_to_screen(view, anchor.point);
            if !overlaps(
                Rect::new(x - radius, y - radius, radius * 2.0, radius * 2.0),
                out.viewport,
            ) {
                continue;
            }
            let color = match target {
                Some(ConnectionTarget::Valid { port, .. }) if *port == reference => {
                    paint.connection_ok
                }
                Some(ConnectionTarget::Rejected { port, .. }) if *port == reference => {
                    paint.connection_rejected
                }
                _ if graph.hover() == GraphHit::Port(reference) => paint.selection,
                _ => paint.port,
            };
            out.painter.push(CanvasCmd::Circle {
                center: [x, y],
                radius,
                fill_color: color,
                stroke: None,
            });
            if graph.lod() == GraphLodTier::Full {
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
    }
    out.painter.emit_draw_list(&mut out.draw_list, FLATNESS_PX);
    out.painter.clear();
}

fn paint_selection(graph: &GraphController, paint: &GraphPaint, out: &mut GraphRenderOutput) {
    match graph.selection_overlay() {
        Some(SelectionOverlay::Marquee(rect)) => quad(
            &mut out.draw_list,
            screen_rect(graph.view(), rect),
            paint.selection_fill,
            paint.selection,
        ),
        Some(SelectionOverlay::Lasso(points)) => {
            for (&start, &end) in points.iter().zip(points.iter().cycle().skip(1)) {
                out.painter.push(CanvasCmd::Polyline {
                    points: [start, end]
                        .map(|point| world_to_screen(graph.view(), point))
                        .into(),
                    stroke_width: 1.0,
                    color: paint.selection,
                    closed: false,
                });
            }
            out.painter.emit_draw_list(&mut out.draw_list, FLATNESS_PX);
        }
        None => {}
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
    if !text.is_empty() && valid_rect(rect) && overlaps(rect, out.viewport) {
        out.labels.push(GraphLabel {
            kind,
            text: text.clone(),
            rect,
        });
    }
}

fn overlaps(rect: Rect, viewport: Rect) -> bool {
    rect.x <= viewport.x + viewport.width
        && rect.x + rect.width >= viewport.x
        && rect.y <= viewport.y + viewport.height
        && rect.y + rect.height >= viewport.y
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
