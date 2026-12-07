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
