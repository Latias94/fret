# Fret DevTools

Compile a caller-authored `@fret(1)` module with `DevToolsParts::TAGS`. Construct `DevToolsSkin`
with the names of the panel and element row components, the logical row height, and the maximum
resident row count. Call `DevTools::open` at a frame boundary with the surface to inspect and the
node that should contain the panel. Call `close` before discarding an open controller so it can
restore the original observer, clear pseudo-state previews, and unmount its nodes.

Route authored triggers from `DataStore::drain_actions` through `DevTools::handle_action`.
Deliver pooled row actions immediately or stamp them with `guard_element_action` before deferring
them. Supply the live subject mounts to `sync` for style tracing and pseudo-state previews.
Call `sync` after flushing those mounts and again after layout or scrolling to update the element
row window.

At the host's existing dispatch boundaries, use `event_tap()` to record input, routing, actions,
and cues while the panel is open. The event ring stores identities and event metadata. Store
diagnostics redact private names and values, including computed and projected dependents. Use `perf_tap()`
before collecting timings. The host supplies frame ordinals and stage durations, including late
GPU results when available. Call `paint_perf` to append the visible series to a `Painter2D` and
submit those commands in the panel's logical coordinates. Use `overlay_descriptors` for inspection
marks and `wants_batch_trace` to gate collection of render batch geometry.

The Events view also provides Why-Not diagnostics. It enables core routing capture while
visible and unpaused, and `sync` drains it into a per-surface history bounded by the event
capacity. Closing the panel or leaving the view disables capture. Hosts can query the history
with `input_diagnostics` and query the picked node's current geometry with `layout_blame` or
`container_diagnostics`. `LayoutBlame::inspect` accepts any live node after layout. The container
trace reports the node and its layout ancestors from nearest to farthest, including containing
content boxes, the settled `self.*` layout metrics, and issues attributed to each box.

`reactive_edges` traces a path toward its upstream sources and downstream dependents and node
subscriptions. `node_dependencies` starts the same traversal from the picked node's direct
subscriptions. Pass its live mount when available. The graphs carry path IDs and public names
and report `truncated` when their inspection budget is exhausted.

## Skin contract

The `devtools_panel` tag declares five sibling or separately nested view parts. Each view has a
nullable mount-local record initialized to `null`. The controller sets `view` to the active view name.

| Part | Model | Authored controls |
| --- | --- | --- |
| `elements` | `elements` | Bind a text input to `element_query`. Put `host_slot as part element_rows` directly inside a vertical `scroll_view` in this pane. |
| `style` | `style` | Each entry in `style.properties` has a property name, its active value, its origin (`skin`, `inline`, `caller`, or `mod`), and its reactive dependencies. |
| `store` | `store_model` | Bind text inputs to `store_query` and `store_draft`. Render path rows, selected value, `reactive_edges`, and validation feedback. |
| `events` | `events` | Render `events.rows` and expose pause, filter, and dropped-event status. Why-Not models include `input_trace`, `layout_blame`, `container_diagnostics`, and `node_dependencies`. |
| `perf` | `perf` | Put `as part perf_plot` inside this part. Use `perf.available` to show timing status. |

Declare the queries, draft, and `view` as string state. The `devtools_element` tag marks a pooled
row component with an `item` part and the state fields `label`, `depth`, `branch`, `expanded`, and
`selected`. Bind its controls to `fret.devtools.select-element` and `fret.devtools.toggle-branch`.
The other neutral action names are exported from `fret_devtools::actions`. The panel accepts color
properties for overlays and sparklines. Bind those properties to the skin's Light, Dark, and
high-contrast theme tokens.

The standalone [Observatory skin](tests/fixtures/observatory.fret) shows the full mount contract.

Each input trace row includes the hit path, scroll candidates, final target, outcome, and
`blocked_by`, with the recorded `reason` and an `explanation` based on the recorded decisions.
`blocker_exiting` separately marks recorded blockers and skipped hits in a currently exiting
branch. Node IDs use the same representation as the other models. Axis pairs are horizontal
then vertical. A zero scroll
range can explain why a candidate passed the delta. Ctrl+Wheel can bypass default scrolling
without a node blocker. Layout bounds are `[x, y, width, height]` in logical layout pixels.

## Code-first workbench

`workbench::mock::AutoMock` mounts a preview with its own store. Use `externs` and
`actions` to build the mock editor, `dispatch` to route input, and `frame` to publish and
settle edits. `ChaosBench::seed` captures the fault settings for replay with the same input
and frame samples. The event tap records input and edit phases as the frame publishes them.

`workbench::inspector::compile_inspector_package` produces the portable overlay and its
admission manifest. Mount them with `InspectorSession::from_fretb` and register the panel's
fonts. Route input to the session before the subject, then publish an `InspectorSnapshot`
with copied geometry after the subject's paint extraction. Composite the returned geometry
and panel streams after the subject using the inspector's font cache. F12 toggles inspection.
Call `record_rollback` when a reload rolls back and `clear_rollback` when one succeeds.

For literal scrubbing, build a `LiteralSite` from the latest CST and pass it to
`LiteralOverrideTable`. Read the preview value during `Live` and apply the single edit returned
by `commit` in one editor transaction. Process the lock and restore effects at the host's
pointer grab boundary. Give `preempt_shortcut` the first chance to handle Escape and Undo
during a drag. `SectionSync` tracks which open sections still need the latest revision.
