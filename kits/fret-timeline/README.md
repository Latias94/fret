# fret-timeline

`TimelineController` owns one `TimelineSnapshot`, selection, and edit session. `DopeSheet`
and `CurveEditor` borrow that controller and project through the same `TimeAxisTransform` in
surface-local pixels. The host supplies playback positions, evaluates its clip, routes pointer
capture, and owns Undo history.

## Model and gestures

Supply tracks in presentation order, with each parent group before its descendants. Numeric
tracks take a `fret_canvas::BezierCurve` and keep its key identities. Event tracks take stable
`EventKey` IDs and sort by time. The expanded track order is indexed by `VirtualAxis`. A scroll
query visits the visible rows, and horizontal key queries seek into each row's sorted keys.

Use `DopeSheet::hit_test` or `CurveEditor::hit_key` to resolve a pointer before beginning a drag.
Both panes show Live edits immediately. Translation snaps the grabbed key and applies its time
delta to the selection, preserving spacing. Scale snaps the moving edge and anchors the opposite
edge. A time edit that would cross a neighbor or exceed the curve's domain retains the last
valid Live state across the affected tracks.

`commit_edit` submits a single changed `TimelineTransaction` to the host's `TransactionSink`.
Escape, capture loss, and sink rejection restore the Begin state. The host can apply a batch
with `TimelineSnapshot::apply_transaction` and replay it forwards or backwards for Undo and
Redo. Scrubbing returns `ScrubEvent` phases for the host transport. The event carries the same
transaction ID through Begin, Live, and its terminal phase.

Aligned tangents use Canvas's `Linked` mode. Constant interpolation holds the starting key's
value for its outgoing segment. `TimelineTrack::sample_curve` includes that hold when a host
needs to sample a numeric channel.

## Fret integration

Register `TIMELINE_TAGS` alongside the host's Base tags. `TimelineMount::publish` seeds the
skin's read-only externs before mounting. Pass the laid-out DopeSheet content rectangle to
`TimelineMount::flush` to refresh the keyed row window and ruler alongside playhead, zoom,
selection count, and view mode. See the [split-pane fixture](tests/fixtures/split_pane.fret)
for the extern schemas and a vertical `split_pane` with container-responsive chrome.

Bind the pane nodes with `TimelinePanes::bind` after mounting or reconciling. Pass
`TimelineRenderer::overlay` to `fret_core::paint::extract_draw_list_with_overlay`. Use the pane
bounds for pointer picking and invalidate paint when the controller changes. Cancel an active
gesture if the host loses capture or retires its pane. The stock overlay draws into `DrawList`.
`TimelineRenderer::curve_strokes` supplies grid and curve batches for hosts with a registered
vertex-pulled stroke material.

## Offscreen verification

The workspace tests cover input, projection, virtualization, curve geometry, and responsive
layout. The standalone pixel test renders the same fixture and complete overlay draw list
with `fret-cpu`. Run it with a scratch `CARGO_TARGET_DIR`.

```sh
cargo test --manifest-path kits/fret-timeline/tests/offscreen/Cargo.toml
```

Set `FRET_TIMELINE_ARTIFACT_DIR` to the destination and `FRET_UPDATE_GOLDENS=1` to save the
narrow and wide CPU PNGs.
