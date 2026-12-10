# Fret Inspector

`InspectorController` reads reflected fields through `InspectorTargets`. For a model-driven
`@fret(1)` skin, register `ModelInspectorParts::TAG_SPEC` and bind `model` and `rows` to
`extern readonly` paths. Initialize the paths with `InspectorModel::to_value` and an empty
`List<InspectorRow>` before mounting. Call `ModelInspectorParts::attach`, then call `publish`
after the selection changes, a document closes, or the host accepts a write. Iterate the `rows`
source by `row.id` and `row.channels` by `channel.id`. Vector and color components appear in
schema order. Each channel has `label`, `value: Consensus<Number>`, `driven`, `editable`, and
`read_only_reason`. Scalar and channel records expose a nullable `draft` with `mode`, a typed
value field, and an optional validation `issue`.

Declare `action edit(InspectorEditRequest) = "inspector.edit"` and set
`edit_request: "inspector.edit"` to enable edits. A handler inside `as part sections` can emit
`edit({ channel: channel.id, number: value })`. Forward the published action to
`ModelInspectorParts::handle_action` with the document transaction sink. Base edit metadata
travels with the authored payload through publication. Numeric scrubs apply their delta to every
selected target, and typed input sets the same value on each target. A read-only skin can omit
`edit_request`.

Restore a host's ordered field paths for each `SchemaId` with `InspectorController::set_favorites`
and save them with `favorites`. `InspectorView::favorites` follows the current selection and filter.
Both row models place favorites before the regular fields. `favorite` marks a saved path and
`in_favorites` identifies its pinned occurrence. Each occurrence has its own row ID and shares
the reflected field, draft, and transaction with the canonical row.

## Inspector skins with editable rows

Register `InspectorParts::TAG_SPEC` and mount with `MountOptions::track_changes`. Initialize
a writable host `extern rows: List<InspectorFieldRow>` with an empty list before mounting, then
bind `reflection_inspector(rows: rows)` and call `InspectorParts::attach`. Call
`DataStore::publish_frame` and pass the published actions to `InspectorParts::handle_published_action`.
Forward `InspectorAction::Forward` to the rest of the application. After an applied settlement
for the filter editor, resolve `mount.state_path(Some(parts.root()), "query")` and pass its
value to `InspectorController::set_filter`. Call `InspectorParts::publish` after refreshing the
reflected state or handling input.

- The component declares `state query: String = ""`. Use
  `text_input(value <=> query using .change) as part filter` for its filter field.
- Place a keyed loop `for row, idx in rows key row.id` under `as part sections`.
- Every row exposes an opaque `id` for action payloads and a `role`. `section` rows expose `label`
  and `expanded`. `field` and `channel` rows expose `path`, `label`, `depth`, `state`,
  `editor`, `read_only`, `reason`, `error_code`, and `error`. `state` distinguishes `same`, `mixed`,
  and `unavailable`. Typed values use fields such as `value`, `number_value`, and `color_value`.
  `editor` retains raw textual input on rejection.
- Field rows also expose `kind`, `unit`, `precision`, `step`, `tooltip`, `options`, `widget`,
  `keyframe`, `override_state`, `optional`, `present`, `presence_state`, `list_item`, and
  `read_only_reason`. Use `widget` to select a custom editor and `depth` to style nested fields.
- A `map-key` row exposes its committed `label`, draft `editor`, and validation error. Bind text
  inputs with `value <=> rows[idx].editor using .change` and `inspector_row: row.id`. For typed
  controls, bind the matching typed field and set `inspector_column` to that field's name.

Declare and bind the controls your skin uses. Declare each action with a row ID payload and pass `row.id` to `emit`.

| Row | Action suffix after `fret.inspector.` |
| --- | --- |
| Section | `fold` |
| Optional field | `optional` |
| List | `list_add` |
| List member | `list_remove`, `list_up`, `list_down` |
| Map | `map_add` |
| Map key | `map_apply`, `map_cancel`, `map_remove` |
| Reflected field | `keyframe`, `revert` |

Reattach the parts after a skin remount and keep the same controller so fold preferences and
rejected drafts survive. Use `SectionFolds::folded` and `SectionFolds::set` to persist the pane's
fold preferences. `sync_command_context` reserves the pane's `target` and `document` slots. Call
it on pin changes and immediately when a document closes. Both slots carry decimal strings so the
entire `u64` handle range fits in a `UiValue`.

## Document edits

An authored edit stages its draft through the live phase and submits one `DocumentEdit` on commit.
The sink validates the captured targets and expected values and returns the canonical edit in an
`EditReceipt`. `ReflectedSink` uses `UiReflect::try_set_field` and replays prior writes on rejection.
Hosts with native document transactions can implement `TransactionSink` with their own atomic
commit. Wrap a sink with `EditHistory::recording` to retain canonical edits for undo and redo.
Reverting an override clears the local override so the reflected object exposes its inherited value.
For structural edits, expose optional absence as `UiValue::Null` and return aggregate list and map
snapshots from `UiReflect::get_field`. Their setters receive an updated aggregate, which lets undo
restore the collection in one transaction.

Route asset picker or drag assignments through `InspectorController::assign_asset`. Route picker
edits through `InspectorController::route_color_edit` or the application's own color sink.
After a successful Commit, call `ColorPickerController::accept_edit` with the edit's transaction ID
and the canonical color of the displayed target. Read back that target for no-op receipts and
multi-selection edits with per-target values. This acceptance records the Recent swatch. After
rejection, call `ColorPickerController::replace_color` with the authoritative value to restore
the picker. `commit_curve` and `commit_gradient` submit one edit per completed canvas gesture.
The host supplies a codec for its reflected curve and ramp representation. The field widget
registry maps kinds and custom tags to the skin's `widget` port.
