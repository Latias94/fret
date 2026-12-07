# Fret Inspector

`InspectorController` reads reflected fields through `InspectorTargets`. Model-driven skins register
`ModelInspectorParts::TAG_SPEC` and attach with `ModelInspectorParts::attach`. Bind `model` to
an `InspectorModel` encoded with `to_value`. Call `publish` after the mounted input changes, a
document closes, or the host accepts a write. The `rows` output exposes `List<InspectorRow>`. Use
`&inspector.rows` in a keyed loop and iterate `row.channels` by `channel.id` inside it. Vector and
color components appear in schema order. Each channel has `label`, `value: Consensus<Number>`,
`driven`, `editable`, and `read_only_reason`. Scalar and channel records expose a nullable
`draft` with `mode`, `value`, and an optional validation `issue`.

Bind `edit-request` to a declared `Action<InspectorEditRequest>` to enable edits. A skin can emit
that action with `{ channel: channel.id, value: number }` from a descendant of `sections`. Forward
the published action to `ModelInspectorParts::handle_action` with the document transaction sink.
For Base edits, `BaseRuntime::proposal_for_action` supplies the `EditProposal` metadata that
travels with the authored payload through publication. Numeric scrubs apply their delta to every
selected target, and typed input sets the same value on each target. A read-only skin can omit
`edit-request`.

Restore a host's ordered field paths for each `SchemaId` with `InspectorController::set_favorites`
and save them with `favorites`. `InspectorView::favorites` follows the current selection and filter.
Both row models place favorites before the regular fields. `favorite` marks a saved path and
`in_favorites` identifies its pinned occurrence. Each occurrence has its own row ID and shares
the reflected field, draft, and transaction with the canonical row.

## Inspector skins with local row state

Skins with local row state register `InspectorParts::TAG_SPEC` with the compiler, then use
`InspectorParts::attach`. Register `parts.rows` with `DataStore::register_transactional_row_source`
so reflected row edits reach the document sink. Call `DataStore::publish_frame` and pass the
published actions to `InspectorParts::handle_published_action`. Forward `InspectorAction::Forward`
to the rest of the application. After an applied settlement for the filter editor, read
`parts.query` and pass it to `InspectorController::set_filter`. Call `InspectorParts::publish`
after refreshing the reflected state or handling input.

- The controller's template declares the local sources `state query: String = ""` and `state rows: List<InspectorFieldRow>? = null`.
- The `text_input` marked `@part(filter)` binds `value <=> query using change`.
- The node marked `@part(sections)` contains a keyed loop `for row in (rows) key (row.id)`.
- Every row exposes an opaque `id` for action payloads and a `role`. `section` rows expose `label`
  and `expanded`. `field` and `channel` rows expose `path`, `label`, `depth`, `state`, `value`,
  `editor`, `read_only`, `reason`, `error_code`, and `error`. `state` distinguishes `same`, `mixed`,
  and `unavailable`. `value` carries a typed value. `editor` retains raw textual input on rejection.
- Field rows also expose `kind`, `unit`, `precision`, `step`, `tooltip`, `options`, `widget`,
  `keyframe`, `override`, `optional`, `present`, `presence_state`, `list_item`, and
  `read_only_reason`. Use `widget` to select a custom editor and `depth` to style nested fields.
- A `map-key` row exposes its committed `label`, draft `editor`, and validation error. Give key
  editors a stable keyed loop and bind them to `row.editor` to retain focus through a rejected or
  successful rename. Bind typed controls to `row.value` and text inputs to `row.editor`.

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
