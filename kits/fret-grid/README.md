# fret-grid

A headless asset browser and inventory grid. Responsive sections pack tiles into
`max(1, floor(viewport_width / tile_width))` lanes. A matrix pairs independent row
and column sizes with sparse item storage. Each frame lays out the intersecting
bands, overscan, and individually pinned cells.

## `data_grid` skin contract

Compile with `UiBlueprint::compile(&[DATA_GRID_TAG])` and set `MountOptions::track_changes`
when mounting. Pass each mount, binding, or patch delta to `GridMounts::apply_delta`. Use its removal
callback to release slot subscriptions, for example `|tree, node| store.unsubscribe_node(tree.id(), node)`.
The host provides content, viewport dimensions, scroll offsets, and the visual skin.

| Property | Type | Meaning |
| --- | --- | --- |
| `tile-width`, `tile-height` | `Length` | Positive logical pixel sizes required in responsive mode. |
| `header-height` | `Length` | Positive logical pixel size for category headers. Defaults to `tile-height`. |
| `row-heights`, `column-widths` | `List` | Supply both for matrix mode. Entries are positive logical pixels (`I64`, `F64`, or pixel lengths). List lengths set the dimensions. |
| `overscan` | `I64` | Nonnegative number of extra bands at each end of both windows. Defaults to `1`. |
| `sticky-headers` | `Bool` | Enables responsive category push-off. Defaults to `true`. |
| `anchor-end` | `Bool` | Follows the vertical end during extent changes when already at the end. Defaults to `false`. |

```kdl
template AssetGrid {
    data_grid id=assets class=asset-grid tile-width=96 tile-height=80 header-height=24 overflow=clip {
        slot "default"
    }
}
```

Configure the viewport size on the skin's box and give an empty drop target
`pointer-events=auto`. Use `GridMounts::get_mut` with its `NodeId`, then call
`Grid::set_sections` with `GridSection` values for the asset list. Each section
can carry a `GridCategory { key, label }`. Use `Grid::insert_cell` for matrix items.

Call `set_viewport` and `scroll_to` with `[x, y]` axis order, then `sync_nodes`
before Fret layout. On `PoolChange::Bind`, attach the skin content for the slot
and replace any content left by `previous`. `GridSlot::Item(key)` identifies an
item and `GridSlot::Header(key)` identifies a category. `PoolChange::Remove`
allows the skin to release node-specific state. Pass cells returned by `cell_of`
as pins to keep focused or dragged items resident when they leave the window.

`Grid::select_marquee` accepts two content-space points. Add the current
`scroll_offset` to viewport-local pointer coordinates to include scrolling in
the gesture. Selection follows item keys through reflow and recycling.

Use `allows_drop_from` in `UiTree::dispatch_input_with_drop`, alongside any
application policy. A host can carry a `DragSession` to another tree with
`take_drag_session` and `resume_drag_session`. Drain the resulting `UiAction`
and call `apply_drop` before syncing the slots again. The receiver checks the
item, target, and both layouts before moving the item. A responsive item accepts
insertion before or after it, a header appends to its category, and an empty
responsive grid accepts a drop on its root. Matrix transfers require an empty
cell. A reorder within one matrix can also swap occupied cells.

For grids registered in one `GridMounts`, call `GridMounts::apply_drop` with the
origin and destination root nodes.

## Upstream `0.4.0` evaluation

| Gate | Released implementation and coverage |
| --- | --- |
| Safety and portability | Both crate roots have `#![forbid(unsafe_code)]`. The upstream crates can run with `no_std` and `alloc`. The kits workspace verifies `wasm32-unknown-unknown` separately. |
| Resize math | `Virtualizer` stores `u32` sizes and uses `u64` Fenwick prefixes. The gate checks strict boundaries, exact sums through repeated grow/shrink at multiple indexes, and lookup on each side of a boundary. Grid delegates ordinary integral matrix windows and positions to this engine. |
| Lanes | `Rect::cross` carries viewport metadata. The upstream range still describes one axis, so responsive packing uses Fret's `VirtualAxis`. |
| Sticky headers and pins | `RangeExtractor` and `IndexEmitter::emit_pinned` keep arbitrary indexes in the output at their natural positions. Grid uses Fret for push-off and when treating pins as explicit cells across two axes. |
| End anchoring | The adapter captures a key and offset for the first visible item. `Align::End` performs a single alignment. Grid uses Fret for persistent tail following and the adapter for ordinary integer resize compensation. |

Fractional measurements, large prefixes that cannot be represented exactly as
`f64` integers, and the special window plans use Fret geometry. The upstream
behavior tests are in `tests/upstream_gate.rs`.
