# Custom controls cookbook

This keyframe timeline paints a draggable keyframe over an authored track. The horizontal wheel
pans and the vertical wheel zooms about the pointer. A primary-button drag moves the keyframe
and produces one document edit. The controller lives beside the retained tree and borrows it
for input, mount updates, and paint.
[Timeline source](../crates/fret-canvas/tests/custom_control_cookbook.rs)

## Mount a track

Register `CustomTagSpec::new("timeline", &[])` when compiling the blueprint. Seed the host-owned
`key_time` path in `DataStore`, then pass its `PathId` and current value to the controller. Create
one controller per tree and enable `MountOptions::track_changes` on the mount.

```kdl
extern key_time f64
template Timeline {
    timeline id=track width=200 height=100 bg="#202630"
}
```

After the initial mount, take its `MountDelta` and attach a `ViewPanner` for each spawned
`timeline` node. The integration test calls `MountedBlueprint::take_delta` after mounting,
reloading, and resetting state. Its `receive` helper handles those deltas and the one returned
by `MountedBlueprint::unmount`. Run the receiver before layout. With `fret-base` or `fret-host`,
you can also call the receiver from a `flush_with_mount_deltas` callback.
[Mount lifecycle test](../crates/fret-devtools/tests/custom_control_lifecycle.rs)

```rust,ignore
let tracks = delta.spawned.iter().copied().filter(|&node| mount.tag(node) == Some("timeline"));
timeline.reconcile(tree, &delta.removed, &delta.sessions_reset, tracks);
```

## Draw and route input

Pass the controller as a `PaintOverlay` to `extract_draw_list_with_overlay`, or lend it through
`HostApp::paint_overlay`. The overlay paints after the node's inline children. Use
`PaintOverlayContext::bounds` as the pane in pre-transform logical pixels. The overlay inherits
the node transform, ancestor clips, and group compositing. The example pushes a pane clip to
contain the keyframe and applies the supplied opacity to its color. Mark paint dirty after
changing the viewport or updating the displayed document value.
[Paint contract](contracts.md#contract-3-unified-input-cues-semantics--dock-host-fret-core-fret-a11y-fret-host)

Dispatch input through `UiTree` first and route its target to the controller. Convert the surface
point with `UiTree::layout_point` so hit testing uses the same space as `Painter2D`. Use
`ViewPanner::data_to_screen` for both the drawn center and the keyframe's radius test. Claim
controller edit capture on a hit and keep the grab offset in timeline units. Core releases the
capture on pointer-up. The routed target still identifies the owner on that event, even beyond
the pane, so the controller can commit at the release position. Escape or capture loss cancels.

On desktop, route the event and its `InputResponse` to the controller from
`HostApp::on_actions`. The host calls it after input routing, with access to the active
`HostedSurface` and the session clipboard.

Emit path edits with `UiTree::emit_path_edit`. The resulting `UiAction::SetPath` carries the
same transaction, seat and surface from `Begin` through `Live` and `Commit` or `Cancel`. Drain
through `DataStore::drain_actions` and handle the extern write in the document. Keep the old
time on `Begin`, update the preview on `Live`, record a single before-and-after Undo entry on
`Commit`, and restore the old time on `Cancel`. Publish the accepted time back to the store and
feed it to the controller for painting.
[State and edit contracts](contracts.md)

## Reload and retire

A color-only reload keeps the explicit track ID, tag and write contract. The resulting property
delta reuses the same `NodeId`, so attachment keeps the pan, zoom and drag in progress. When a delta
reports `sessions_reset`, cancel the affected gesture before rebinding and keep the retained view.
Remove the entries in `removed`, including those reported by `MountedBlueprint::unmount`. The core
retires capture and closes any path edit it still owns. Explicit controller cancellation also
works when capture disappears while the node remains live.

Use the removal journal for raw tree removals and other retirements outside the mount callback.
Call `prune_removals` before routing input or painting after such mutations.
Keep one `RemovalCursor` per subscriber and store view state in `NodeStateMap<T>`, Fret's
`SecondaryMap<NodeId, T>` alias. Drain recorded IDs incrementally. When the cursor falls more
than 4,096 removals behind, `RemovalLagged` advances it to the current tail. Retain only the
controller's entries whose IDs still resolve in `UiTree`, then resume incremental drains.
[Lifecycle contract](adr/0017-retained-sync-invariants-lifecycle-primitives-and-stateful-verification.md)

## Extend the paint path

Use `DrawCmd::CustomMaterial` for shader-backed canvas geometry. The renderer owner registers the
pipeline and passes its `MaterialId` to the painter. `Painter2D::emit_material` can feed a
vertex-pulling pipeline with triangle payloads. For an external renderer that needs to draw in
paint order, emit `DrawCmd::RenderSlot` and handle its ID in `render_screen_with_slots` or
`render_with_projection_and_slots`. A slot runs in the root pass and receives a physical scissor.
[Renderer contracts](contracts.md) · [Slot recording example](../crates/fret-host/examples/phantom_hud/gpu.rs)

## Run the headless tests

```sh
cargo test -p fret-canvas --test custom_control_cookbook
cargo test -p fret-devtools --test custom_control_lifecycle mount_
```

The Canvas target exercises drawing, hit testing, captured dragging, Undo phases, zoom, pan, and
4,097 removals. The DevTools integration target reuses the controller with `fret-data` to exercise
initial mount, hot reload during a live drag, session reset, and unmount.
