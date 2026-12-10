# fret-datetime

Hostless Gregorian calendar, date picker, and time picker controllers for Fret. The kit uses
`jiff` civil dates and times with default features disabled. The host supplies the initial month,
optional `today`, and the skin.

`CalendarLocaleLabels::for_locale` supplies CLDR weekday, month, era and meridiem labels.
Use `CalendarOptions::for_locale` to start the grid on the locale's weekday. Both accept a
case-insensitive primary language and fall back to `en-US`. The default `all-locales` feature
includes `en-US`, `zh-CN`, `ja-JP`, `de-DE`, `fr-FR`, `es-ES`, and `ar-EG`. Set
`default-features = false` for `en-US` alone and add features such as `locale-ja-jp` as needed.
The calendar data is a generated projection of the CLDR 48.0.0 tables in `fret-fluent`.
[Data license](LICENSE-UNICODE)

## Controllers

- `CalendarState` projects a six-week or exact `MonthGrid`. `CalendarOptions` configures the week
  start, date bounds, disabled dates, and single or range selection. `DateRange::new` orders its
  two inclusive endpoints. `RejectCrossing` applies to range preview, endpoint eligibility, and
  selection. `DateFilter::Set` and `DateFilter::Interval` support long ranges without probing
  each day. `MonthGrid::active_date()` identifies the visible, selectable cell that Enter or
  Space activates. The grid keeps empty column slots at the limits of the civil date type.
- `DatePickerState` uses a `CalendarState` and `DateFormatSpec`. Pass the whole editor draft to
  `input`, `paste`, or `commit_composition`. Enter reports an invalid draft and keeps it editable.
  A valid correction clears the error immediately. Blur commits valid input or restores the
  accepted value. An empty draft clears the selection. Range text uses `start – end`. Pasting
  accepts ISO dates, including signed six-digit years such as `-002024-03-10`.
- `TimePickerState` exposes `TimeSegment` values in 12- or 24-hour mode. Minute and second steps
  carry into adjacent clock fields. Unbounded wrapping crosses midnight and bounded wrapping goes
  to the opposite limit. Slot intervals are anchored at midnight and suggestions honor the
  inclusive time bounds.

Both pickers return typed `PickerEdit` intents from `PickerUpdate::edits()`. Each transaction
retains its Begin baseline through live updates and issues one terminal Commit or Cancel. By
default, Commit applies the local value synchronously. A host can replace the baseline with
`sync_external`, which retires current transactions. DatePicker keeps focused raw text and
active composition across that reset.

For asynchronous host settlement, call `DateTimeMount::bind_date_picker_edits` or
`bind_time_picker_edits` before routing input and again whenever `DateTimeMount::sync` reports a
changed binding. Forward any Cancel from that rebind to the host. Each Commit then carries a
`PickerEditKey`. The committed proposal stays visible while `value()` reports the last accepted
value. Apply the proposal in the host's model and deliver a typed `fret_base::WriteOutcome` with
`settle_date_picker` or `settle_time_picker`. An accepted or conflicting receipt publishes its
canonical value at the host revision. A rejection releases the proposal's preview when it still
owns the display. Receipts are consumed once and a newer local draft takes precedence. Use
`observe_date_picker` or `observe_time_picker` to publish independent readback revisions for the
current binding. Revisions start at zero for each binding.

## Skin binding

Compile with `mount::DATETIME_TAGS` alongside any built-in `fret_base::CONTROL_TAGS` the skin
uses. In `@fret(1)`, use `wraps headless::Calendar`, `wraps headless::DatePicker`, or the
corresponding controller name and mark each behavioral endpoint with `as part`. Enable
`MountOptions::track_changes` and attach the compiled mount to `BaseRuntime`. `DateTimeMount::bind`
finds the authored parts for one controller instance.

| Tag | Parts |
| --- | --- |
| `calendar` | `grid` contains `week` rows and `day` cells. Put optional `previous_month`, `next_month`, `previous_year`, `next_year`, and `drill_up` buttons beside the grid. |
| `date_picker` | `input` is a `text_input`. An optional `dialog` can contain a separate calendar component. An optional `trigger` opens the calendar. |
| `date_field` | `year`, `month`, and `date_day` are required. An optional `error` part describes invalid input. |
| `time_picker` | `hour` and `minute` are required. Add `second` or `meridiem` for the formats that display them. |
| `date_time_picker` | Combines the date and time segments with calendar parts. `date_error` and `time_error` describe invalid input for their respective subfields. |

Use the `publish_*` functions to populate caller-owned `PathId`s. A skin can consume the records
through `extern readonly` declarations and lexical `let` bindings. Use each calendar row's `key`
and each cell's ISO `date` as the matching `item_key`. The projected `column` is zero-based and
preserves the position of a date next to empty boundary slots.

Gate an anchored `@portal` on the published open value to let Presence own exit and reopen. For
host-managed layer dismissal, configure a `Layer` with `UiTree::open_layer` and resolve its requests
with `DateTimeMount::settle_date_picker_dismissal`.

Publish view data, flush with `BaseRuntime::flush_with_mount_deltas`, and sync each `DateTimeMount`
before applying its `project_*` method. This publishes visual state and accessibility on the same
retained parts. Deliver controller keys from the focused part, and use `calendar_target` for
calendar pointer interaction. Use `editor_text` after Core text events to feed the picker before
projecting back into the editor. The host manages focus between the input and grid and forwards
validated semantic requests to the matching mount helper.
Edits from assistive technology commit atomically when the target lacks keyboard focus.

The integration fixture shows the record shapes and a working live mount with keyboard, IME,
pointer geometry, and AccessKit. [Mounted integration tests](tests/mounted_semantics.rs)
