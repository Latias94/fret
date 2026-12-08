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
| `multiple` | `Bool` | Enables range and additive selection. Defaults to `false` on mounted grids. |
| `selection` | `Value?` | An optional `RowKey` or `null` in single mode, or a list of `RowKey`s in multiple mode. Signed integers, unsigned integers, and strings are distinct keys. |

```fret
@fret(1)

template AssetGrid {
    data_grid {
        key: "assets"
        class: "asset-grid"
        tile-width: 96px
        tile-height: 80px
        header-height: 24px
        clip-children: true
        focusable: true
        slot default
    }
}
```

Configure the viewport size on the skin's box. Use `GridMounts::get_mut` with its `NodeId`, then call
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

For mounted selection, call `GridMounts::handle_selection_input` after
`UiTree::dispatch`. An omitted `selection` belongs to the grid. A one-way binding
keeps host membership and routes one `select(value)` request per change. A
two-way binding settles selection through its connected path. Use
`selection_edit_key` and `acknowledge_selection_write` to
settle a host write, and continue delivering mount deltas for external updates.
An independently constructed grid can call `Grid::handle_selection_input`
and then sync its nodes. Click replaces the selection, Shift extends it in
row-major order, and Ctrl or Command toggles it. Make the grid root focusable so
Tab can establish the first active item without selecting it. Arrows move by
occupied item, Home and End go to the current row's edges, and Ctrl+Home and
Ctrl+End go to the grid's edges. Page Up and Page Down move by the viewport height
while keeping the preferred column. Space selects the active item and accepts
the same selection modifiers as a click. During an active typeahead query, plain
Space adds a space to the query. Shift extends the range during movement and
Ctrl or Command alone moves only the cursor.
Hosts with custom routing can call `select_item` and `move_selection` directly.
`Grid::select_marquee` accepts two content-space points. Add the current
`scroll_offset` to viewport-local pointer coordinates to include scrolling in
the gesture. Selection and the logical cursor follow item keys through reflow
and recycling. When the active item is recycled, its active-descendant relation
clears until the item returns. Keyboard movement still starts from its logical key.

## Studio AssetGrid

The default Studio `AssetGrid` branch uses `GridMounts`. The `virtualized: true`
branch uses a Base `listbox` (`assets-listbox`) as its single collection Tab stop.
Both forward `multiple` and `selection`, and one-way callers can handle
`AssetGrid`'s `select` request from keyboard or pointer input. Arrow keys move
the active item. Click or Space chooses an item in single mode and toggles it
in multiple mode. Shift extends a multiple selection across presentation order.
`AssetTile` provides a keyed virtual option when used in the default slot.
Supply a unique `asset_key` per tile. The standalone `AssetTile` retains its pointer event.

For a host-owned window, leave the default slot empty and call
`BaseRuntime::set_collection_items` on `assets-listbox` with the full ordered
model. `BaseRuntime::reconcile_collection_window` binds a `VirtualRowPool` to
`assets-content`. Use `assets-scroll` for the physical scroll offset and
consume the collection's `pending_focus_index` to reveal a requested offscreen
option before supplying the next window. This publishes full-model set size and
positions on resident options instead of numbering just the current slice.

Use `allows_drop_from` in `UiTree::dispatch` via `DispatchOptions::drop_allowed`, alongside any
application policy. A host can carry a `DragSession` to another tree with
`take_drag_session` and `resume_drag_session`. Drain the resulting `UiAction`
and call `apply_drop` before rebinding the destination slots. The receiver checks
the model key, target, and both layouts before moving the item. Responsive items
offer Before, Inside, and After in horizontal thirds; Inside inserts after the
item. A header appends to its category. An empty responsive grid accepts a drop
through a dedicated destination in the viewport. Matrix transfers require an
empty cell. A reorder within one matrix can also swap occupied cells.

For grids registered in one `GridMounts`, call `GridMounts::apply_drop` with the
origin and destination root nodes.
