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

```fret
@fret(1)
extern key_time: Number
template Timeline {
    timeline &track {
        key: "track"
        width: 200px
        height: 100px
        bg: #202630
    }
}
```

The descriptor grants the track its layout and paint properties. `&track` is lexical and `key: "track"` supplies the public lookup and retained identity. [Component boundaries](fret-language-spec.md#32-component-boundaries-and-control-ports)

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

A color-only reload keeps the public track key, tag and write contract. The resulting property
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
[Lifecycle contract](adr/0013-retained-lifecycle.md)

## Extend the paint path

Use `DrawCmd::CustomMaterial` for shader-backed canvas geometry. The renderer owner registers the
pipeline and passes its `MaterialId` to the painter. `Painter2D::emit_material` can feed a
vertex-pulling pipeline with triangle payloads. For an external renderer that needs to draw in
paint order, emit `DrawCmd::RenderSlot` and handle its ID in `render_screen_with_slots` or
`render_with_projection_and_slots`. A slot runs in the root pass and receives a physical scissor.
[Renderer contracts](contracts.md) | [Slot recording example](../crates/fret-host/examples/phantom_hud/gpu.rs)

### Batch animated graph wires

Keep a `StrokeMesh`, `PathBuilder`, and upload byte buffer per canvas layer. Clear and reuse them
as the wires move. In this example the wire controls and stroke width are in data units. Use
`ViewPanner::visible_data_rect()` to cull. Pass a finite, positive `zoom × device_scale` so the
feather width is `1 / scale` in data units, or one physical pixel. The canvas transform maps the
data-space vertices into surface coordinates. Offscreen dash lengths advance the pattern phase
without counting toward the dash subdivision limit. If an append reaches that limit,
`mesh.dash_truncated()` reports it and the mesh retains the dashed prefix in path order.

```rust,ignore
let viewport = panner.visible_data_rect();
let scale = panner.zoom() as f32 * device_scale;
let tolerance = 0.25 / scale;
mesh.clear();
for &[start, first, second, end] in &wires {
    path.clear().move_to(start).cubic_to(first, second, end);
    mesh.append_path(path.as_path(), stroke, scale, tolerance, Some(viewport));
}
upload.clear();
mesh.append_vertex_bytes(&mut upload);
let base_index = u32::try_from(upload.len() / 4)?;
mesh.append_index_bytes(&mut upload);
mesh.emit_vertex_pulled_material(draw_list, wire_material, base_index, opacity);
```

Upload the bytes to a grow-only storage buffer in material group 1. Register a `TriangleList`
pipeline with `PREMULTIPLIED_ALPHA_BLENDING` and `shader_clipped: true`. Read `item.payload[0u].x`
as the starting word of the indices. Pull `indices[vertex_index]` from that offset and read the
vertex at `6 * index` in the same buffer. Each vertex has six tightly packed `f32` words for XY
and premultiplied linear RGBA. Build the position with `fret_vertex`, interpolate the color, and
multiply it by `fret_clip_coverage` and `fret_material_opacity` before `fret_target_color`. Emit
one draw inside the pane clip and data transform for each batch sharing that clip and transform.
For multiple layers, call `mesh.finish_batch()` at each layer boundary without clearing the mesh.
Upload the combined mesh once, then emit each `StrokeBatch` under its own clip and transform
using the same `base_index` for the uploaded index stream.

For picking, map the routed pointer through `panner.screen_to_data`, then pass the same cubic
and tolerance to `hit_test_cubic`. Convert the pick radius from logical pixels by dividing by
`panner.zoom()`. For transition arrows and labels, use `sample_cubic_at_arc_fraction` for the
anchor and tangent. The mesh bypasses glyph atlas rasterization and its `MAX_MASK_EXTENT = 1022`
mask downsampling. `Painter2D::emit_draw_list` remains available for small static and CPU shapes.
[Vertex-pulling test](../crates/fret-wgpu/tests/support/feathered_wires.rs)

## Run the headless tests

```sh
cargo test -p fret-canvas --test custom_control_cookbook
cargo test -p fret-devtools --test custom_control_lifecycle mount_
```

The Canvas target exercises drawing, hit testing, captured dragging, Undo phases, zoom, pan, and
4,097 removals. The DevTools integration target reuses the controller with `fret-data` to exercise
initial mount, hot reload during a live drag, session reset, and unmount.
