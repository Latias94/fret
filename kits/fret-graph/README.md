# fret-graph

Hostless node graph and animation state machine shell built directly over `fret-canvas`, `fret-core`, and `fret-base`.


Route `GraphInput::Key` while the canvas owns keyboard focus. Tab and Shift+Tab cycle visible
nodes. Arrow keys move the selected unlocked nodes by ten world units, or one with Shift.
Held arrows share a transaction that settles when the last arrow is released. Escape rolls back
an active gesture. Delete and Backspace propose removal of selected nodes and edges, including
the incident edges of removed nodes. F frames the selection or the whole graph when the
selection is empty, and Shift+F always frames the whole graph.

Press `[` or `]` to focus a port on the selected node. Enter starts a wire at that port, defaulting
to the first output or bidirectional port and then the first input. Tab and Shift+Tab cycle
compatible destinations. Enter commits and Escape cancels.

`SelectionTool::Knife` takes a primary-pointer stroke and proposes one `DisconnectEdges` edit.
Route `GraphInput::InsertReroute` from a canvas command at the pointer to insert at the nearest
point on the picked wire. A single eligible node dragged over a compatible wire previews a
splice. The move and splice settle in one `GraphEdit::Batch`. The transaction sink owns document
validation, new keys, and Undo. Once it accepts a topology edit, publish the result through
`GraphController::replace_snapshot`.

`SnapConfig` enables world-grid snapping and screen-space alignment magnets. A single selected
expanded node or group exposes corner and edge grips. A node grip respects the parent group's
content bounds, and a group grip retains its member nodes inside those bounds. Move and resize
samples are cumulative from `Begin`. The read-only projections for guides, the knife stroke,
splice feedback, and resize grips feed `build_graph_scene` and are available to custom painters.

Use `build_graph_sandwich` for a standalone pane, or `record_graph_sandwich` to append the same
paint to a surface `DrawList`. The graph records its background, wires, and card silhouettes
before calling the host to paint retained widgets. Ports and editing feedback follow the widgets.
Cull card layout to `GraphWidgetLayer::card` and apply its opacity to the widget output. With the
default zoom tiers, widget opacity fades through `0.45x` to `0.35x`. Schematic frames below that
range keep silhouettes and wires while skipping the widget callback and label projection.

For GPU analytic wires, register a batchable, shader-clipped triangle strip by appending
`fret_canvas::CURVE_SDF_SHADER_WGSL` to `fret_render::QUAD_SHADER_PRELUDE`. Pass its material to
`GraphWirePaint::Analytic` along with the existing vertex-pulled stroke material for directed
arrowheads. Each cubic has a 48-byte payload. `build_graph_scene` retains the vertex-pulled stroke
path for callers already using it. Both paths query the headless `jellyflow` spatial index before
projecting visible geometry.

`GraphController::solve_layout` sends immutable node bounds and edges to a `GraphLayoutSolver`.
`LayeredLayoutSolver` assigns topological ranks with deterministic key ordering. Apply returned
placements through the same document transaction path as other graph edits.
