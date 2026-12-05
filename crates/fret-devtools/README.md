# Fret DevTools

Compile a caller-authored `.fret` module with `DevToolsParts::TAGS`. Construct `DevToolsSkin`
with the names of the panel and element row templates, the logical row height, and the maximum
resident row count. Call `DevTools::open` at a frame boundary with the surface to inspect and the
node that should contain the panel. Call `close` before discarding an open controller so it can
restore the original observer, clear pseudo-state previews, and unmount its nodes.

Route authored triggers from `DataStore::drain_actions` through `DevTools::handle_action`.
Deliver pooled row actions immediately or stamp them with `guard_element_action` before deferring
them. Supply the live subject mounts to `sync` for cascade tracing and pseudo-state previews.
Call `sync` after flushing those mounts and again after layout or scrolling to update the element
row window.

At the host's existing dispatch boundaries, use `event_tap()` to record input, routing, actions,
and cues while the panel is open. The event ring stores identities and event metadata. Store
diagnostics redact private values and their computed and projected dependents. Use `perf_tap()`
before collecting timings. The host supplies frame ordinals and stage durations, including late
GPU results when available. Call `paint_perf` to append the visible series to a `Painter2D` and
submit those commands in the panel's logical coordinates. Use `overlay_descriptors` for inspection
marks and `wants_batch_trace` to gate collection of render batch geometry.

The Events view also provides Why-Not diagnostics. It enables core routing capture while
visible and unpaused, and `sync` drains it into a per-surface history bounded by the event
capacity. Closing the panel or leaving the view disables capture. Hosts can query the history
with `input_diagnostics` and query the picked node's current geometry with `layout_blame`.
`LayoutBlame::inspect` accepts any live node after layout.

## Skin contract

The `devtools_panel` tag declares five sibling or separately nested view parts. Each view has a
mount-local model initialized to `#null`. The controller sets `view` to the active view name.

| Part | Model | Authored controls |
| --- | --- | --- |
| `elements` | `elements` | Bind a text input to `element_query`. Place a vertical scrolling `host_slot` with `part=element-rows` inside this part. |
| `cascade` | `cascade` | Render `cascade.properties` with candidate declarations, winner indices, source spans, and token paths. |
| `store` | `store_model` | Bind text inputs to `store_query` and `store_draft`. Render path rows, selected value and graph edges, and validation feedback. |
| `events` | `events` | Render `events.rows` and expose pause, filter, and dropped-event status. Show Why-Not records from `events.input_trace` and the selected node's geometry and issues from `events.layout_blame`. |
| `perf` | `perf` | Put `part=perf-plot` inside this part. Use `perf.available` to show timing status. |

Declare the queries, draft, and `view` as string state. The `devtools_element` tag marks a pooled
row template with an `item` part and the locals `label`, `depth`, `branch`, `expanded`, and
`selected`. Bind its controls to `fret.devtools.select-element` and `fret.devtools.toggle-branch`.
The other neutral action names are exported from `fret_devtools::actions`. The panel accepts color
properties for overlays and sparklines. Bind those properties to the skin's Light, Dark, and
high-contrast theme tokens.

The standalone [Observatory skin](tests/fixtures/observatory.fret) shows the full mount contract.

Each input trace row includes the hit path, scroll candidates, final target, outcome, and
`blocked_by`, with the recorded `reason` and a readable `explanation`. Node IDs use the same
representation as the other models. Axis pairs are horizontal then vertical. A zero scroll
range can explain why a candidate passed the delta. Ctrl+Wheel can bypass default scrolling
without a node blocker. Layout bounds are `[x, y, width, height]` in logical layout pixels.
