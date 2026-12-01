# fret-grid

A headless asset browser and inventory grid. Responsive sections pack tiles into
`max(1, floor(viewport_width / tile_width))` lanes. A matrix pairs independent row
and column sizes with sparse item storage. Each frame lays out the intersecting
bands, overscan, and individually pinned cells. Matrix bands and uniform tile runs
use Fret's `VirtualAxis`. Responsive flow stores one prefix per section, not one
entry per tile row.

## `data_grid` skin contract

Compile with `UiBlueprint::compile(&[DATA_GRID_TAG])` and set `MountOptions::track_changes`
when mounting. Pass each mount, binding, or patch delta to `GridMounts::apply_delta`
with `Some(&mounted)`; pass `None` with the final unmount delta. Collect retired
slot IDs in the removal callback, then release their subscriptions with
`store.unsubscribe_node(tree.id(), node)` after the call. The callback also
reports slot IDs whose nodes have already been removed.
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
    data_grid id=assets class=asset-grid tile-width=96 tile-height=80 header-height=24 clip-children=#true focusable=#true {
        slot "default"
    }
}
```

Configure the viewport size on the skin's box and give an empty drop target
`pointer-filter=pass`. Use `GridMounts::get_mut` with its `NodeId`, then call
`Grid::set_sections` with `GridSection` values for the asset list. Each section
can carry a `GridCategory { key, label }`. Use `Grid::insert_cell` for matrix items.
Items and categories use the shared `RowKey`; for example, use `"oak".into()`
as the key and `grid.node(&GridSlot::Item("oak".into()))` for its resident node.

Call `set_viewport` and `scroll_to` with `[x, y]` axis order, then `sync_nodes`
before Fret layout. On `PoolChange::Bind`, attach the skin content for the slot
and replace any content left by `previous`. `GridSlot::Item(key)` identifies an
item and `GridSlot::Header(key)` identifies a category. `PoolChange::Remove`
allows the skin to release node-specific state. Pass cells returned by `cell_of`
as pins to keep other items resident when they leave the window. Grid automatically
pins active drag sources, including those temporarily detached for transfer.
Within the same `z-index`, ordinary slots paint below the sticky header, which
paints below skin siblings such as the marquee and scrollbars.

For selection, call `Grid::handle_selection_input` after `UiTree::dispatch` and
then sync the nodes again. Click replaces the selection, Shift extends it in
row-major order, and Ctrl or Command toggles it. Arrows move and reveal the active
item without selecting empty cells or headers; modified arrows can extend the
range or move only the cursor. The grid root must be focusable for arrow input.
Hosts with custom routing can call `select_item` and `move_selection` directly.
`Grid::select_marquee` accepts two content-space points. Add the current
`scroll_offset` to viewport-local pointer coordinates to include scrolling in
the gesture. Selection follows item keys through reflow and recycling.

Use `allows_drop_from` in `UiTree::dispatch` via `DispatchOptions::drop_allowed`, alongside any
application policy. A host can carry a `DragSession` to another tree with
`take_drag_session` and `resume_drag_session`. Drain the resulting `UiAction`
and call `apply_drop` before rebinding the destination slots. The receiver checks
the model key, target, and both layouts before moving the item. Responsive items
offer Before, Inside, and After in horizontal thirds; Inside inserts after the
item. A header appends to its category, and an empty responsive grid accepts a
drop on its root. Matrix transfers require an empty cell. A reorder within one
matrix can also swap occupied cells.

For grids registered in one `GridMounts`, call `GridMounts::apply_drop` with the
origin and destination root nodes.

Registry image comparisons are opt-in with the `registry-goldens` feature.
A `.pixels.json` file next to a golden PNG lists changed pixels as pairs of
zero-based row-major indices and RGBA bytes. The comparator applies those
overrides to the fixture before comparing the entire image. Running with
`FRET_UPDATE_GOLDENS=1` refreshes an existing override file against its base PNG.
