# fret-timeline

`TimelineController` owns one `TimelineSnapshot`, selection, and edit session. `DopeSheet`
and `CurveEditor` borrow that controller and project through the same `TimeAxisTransform` in
surface-local pixels. The host supplies playback positions, evaluates its clip, routes pointer
capture, and owns Undo history.

## Model and gestures

Supply tracks in presentation order, with each parent group before its descendants. Numeric
tracks take a `fret_canvas::BezierCurve` and keep its key identities. Event tracks take stable
`EventKey` IDs and sort by time. Both keep `f64` times through editing and projection. Use
`BezierCurve::add_key_f64` for subframe numeric timestamps and `TimelineTrack::sample_curve_f64`
to sample them. The expanded track order is indexed by `VirtualAxis`. Supply the laid-out
height with `set_track_viewport_height` before scrolling and whenever the viewport resizes.
The controller then stores a clamped offset for the next scroll delta.

Use `DopeSheet::hit_test` or `CurveEditor::hit_key` to resolve a pointer before beginning a drag.
Both panes show Live edits immediately. Translation snaps the grabbed key and applies its time
delta to the selection, preserving spacing. Scale snaps the moving edge and anchors the opposite
edge. A time edit that would cross a neighbor or exceed the curve's domain retains the last
valid Live state across the affected tracks.

`commit_edit` submits a single changed `TimelineTransaction` to the host's `TransactionSink`.
Escape, capture loss, and sink rejection restore the Begin state. Apply a new proposal with
`TimelineSnapshot::apply_transaction`, which rejects the batch if any affected track is locked.
Use `TimelineSnapshot::replay_transaction` in either direction for Undo and Redo. When the host
canonicalizes a proposal or replaces the document, pass the resulting
snapshot and its increasing document revision to `sync_authoritative_snapshot`. This keeps
the axes, group expansion, reading position, and surviving selections. A newer snapshot can
be retried after a busy gesture ends. Scrubbing returns `ScrubEvent` phases for the host
transport. The event carries the same transaction ID through Begin, Live, and its terminal phase.

Aligned tangents use Canvas's `Linked` mode. Constant interpolation holds the starting key's
value for its outgoing segment. `TimelineTrack::sample_curve` includes that hold when a host
needs to sample a numeric channel.

## Keyboard authoring

Route the focused pane's `TimelineKeyInput` through `handle_key`. The controller returns
seek, framing, clipboard, cancellation, and commit outcomes. Route `Playhead` times to the
host transport. `Home` and `End` seek to the bounds of the key selection. `F` frames those
keys, including their value range in the curve pane. With no selected keys in that pane,
navigation uses the entire time extent of the curves it displays, including keys outside the
current horizontal window. The DopeSheet falls back to the expanded tracks. Arrow keys
step on the frame grid, with Shift stepping ten frames.

`I` and `Insert` add a key at the playhead on each selected editable track. A selected key
also identifies its track. New numeric keys sample the curve at the playhead. New event keys
start with the track label. Delete and Backspace remove selected editable keys. Ctrl/Cmd+C
copies key data, and Ctrl/Cmd+V pastes to the stored track IDs with the earliest key at the
current playhead. Ctrl/Cmd+D duplicates at the playhead. If the playhead is at the selection
start, duplication begins one frame after the last selected key.

Paste and duplicate create fresh key IDs and keep relative times, event labels, and curve
interpolation metadata. Canvas enforces alignment when restoring linked tangents. Hosts can
pass `TimelineClipboard` values between controllers whose destination track IDs agree.
Each key command submits one document transaction. A missing paste target or an invalid or
occupied numeric time rejects the full edit. Undo and Redo retain surviving selected IDs.

Pass `TimelinePane::CurveEditor` to `select_marquee` for a time and value box. In a split view,
provide the track pane's layout height with `set_track_viewport_height`. Apply `ValueSnapMode`
to snap the grabbed key's value and translate the remaining selected curve keys by the same
delta. `zoom_curve_at` accepts independent time and value factors anchored at one cursor.

## Range, loop, and marker gestures

Set a `TimeRangeBar` with the clip extent and minimum visible duration. Read
`time_range_bar_view` and hit-test its physical x fractions against the bar rectangle. Pass
the resolved part, bar span, and timeline pane to `begin_range_drag`. `drag_transport`
updates the shared time axis from the Begin geometry. The middle pans the view, and each
edge adjusts zoom while anchoring the opposite edge. Commit settles the viewport locally.

Seek and scrub clamp to the enabled `LoopRegion`, including its end. Supply preview times
to `preview_playback` to wrap in either direction through the half-open loop interval. Seed
loop data and stable marker IDs on the snapshot. Use `begin_loop_drag` or `begin_marker_drag`
for pointer edits. `set_loop_region`, `set_marker`, and `remove_marker` issue atomic document
commands for controls such as an enable toggle or a cue label field.

Finish transport drags with `commit_transport` or cancel through the usual capture-loss and
Escape routes. Loop and marker commits enter the host's Undo history when accepted. The
latest gesture phase, including cancellation on rejection, is available from `transport_gesture`.
`loop_region_view` and `marker_views` expose clipped, read-only geometry.

## Fret integration

Register `TIMELINE_TAGS` alongside the host's Base tags. `TimelineMount::publish` seeds the
skin's read-only externs before mounting. Pass the laid-out DopeSheet content rectangle to
`TimelineMount::flush` to refresh the keyed row window and ruler alongside playhead, zoom,
selection count, and view mode. Ruler `tick.x` offsets are physical. Set `direction: .ltr`
on the ruler stack and place each tick with `anchor: .top_start` and `offset_x: tick.x`.
The fixture shows the row and ruler schemas, a vertical `headless::SplitPane` skin, and
container-responsive chrome. [Split-pane fixture](tests/fixtures/split_pane.fret)

Transport skins can declare these additional read-only paths under the mount namespace.

| Path | Read-only fields |
| --- | --- |
| `range_bar` | Optional record with `domain_start`, `domain_end`, `start`, `end`, `start_fraction`, and `end_fraction` as numbers |
| `loop_region` | Optional record with `start` and `end` as numbers, `enabled`, `visible`, `start_handle`, and `end_handle` as booleans, and `start_x` and `end_x` as lengths |
| `markers` | List of visible marker records with string fields `id` and `label`, numeric `time`, length `x`, and boolean `dragging` |
| `transport_gesture` | Optional record with string fields `id`, `target`, and `phase`, and optional strings `part` and `marker_id` |

`target` is `RangeBar`, `Loop`, or `Marker`. Handle parts are `Pan`, `Start`, and `End`.
`phase` is `Begin`, `Live`, `Commit`, or `Cancel`. Gesture and marker IDs use decimal strings
so skins retain full identities. Geometry uses physical offsets from the pane's left edge.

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
