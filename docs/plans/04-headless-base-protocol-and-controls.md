# Plan 04: Skin-Agnostic Headless Base Protocol & Control Catalog (`fret-base`)

- **Priority**: P0 (Gate `04a` Serial after Plan 03; `04b` Parallel with Plans 05 & 06)
- **Status**: In Progress (Stage `04a` Done; Stage `04b` In Progress)
- **Owning ADRs**: [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0011](../adr/0011-design-system-ui-state-and-composability.md), [ADR-0013](../adr/0013-modular-layering-skin-agnostic-contracts-and-portable-core.md)
- **Crate**: `crates/fret-base` (hostless; depends ONLY on `fret-core`, `fret-data`, `fret-render`; zero `wgpu`/`winit`/`accesskit`/skin strings; registered in `tools/check_boundaries.py`)

---

## Stage `04a` (Serial Gate): Unified State Ownership, `ControlSpec` & Single-Projector Core

Freeze and verify the shared control foundation **before** migrating the full catalog:

1. **Static `ControlSpec` + Incremental `PartDelta` / `PortDelta`**:
   - Define static descriptors (`ControlSpec { tag, kind, parts, ports, projections }`) shared across the `.fret` compiler, static validator, `fret-bindgen`, and `fret-base` runtime attachment.
   - Validate required/optional parts and cardinality (`0..=1`, `1`, `0..N`) before publishing candidate mounts (rejecting invalid reloads while retaining the previous valid attachment).
   - Maintain a reverse `part -> owner` index emitting incremental `PartDelta` and `PortDelta` instead of rescanning control subtrees on every `props_changed`.
2. **Declaration-Driven `ValuePort` & `WriteOutcome` Receipt Protocol**:
   - Determine control mode strictly by `.fret` declaration shape (never by whether a runtime value happens to evaluate to `Null`!):
     - `ValuePort::Local(LocalSlotId)` (`default-*` seeds once on instance creation; compatible hot-reload preserves value);
     - `ValuePort::Controlled { read, request }` (read-only external value + change intent; never mutates authoritative value locally);
     - `ValuePort::TwoWay { read, write }` (`bind:` routes local targets atomically and host targets through typed `EditKey { control, generation, seat, tx }` transactions).
   - Standardize `WriteOutcome::{Accepted { canonical, revision }, Rejected(WriteRejection { code, message }), Conflict { current, revision }}`.
   - Separate **immediate feedback** (hover, press, highlight, scrub preview) from **accepted-state side effects** (suspending/unmounting `Tabs` panels, closing `Select`/`Menu` popups, success cues) so host rejection never leaves destroyed drafts, lost focus, or closed popups.
   - Implement `settleDraft` (retaining submitted draft until the next `DataStore::flush` or 1-frame timeout to eliminate controlled snapback flicker) and `in_flight_writes` echo attribution (preserving `ChangeSource` and avoiding false conflict warnings on expected host readbacks).
   - Separate system retirement (`requested_open` vs `presented` when anchor detaches or node unmounts) from atomic user dismissal (`DismissAttempt`).
3. **Single-Projector Ownership**:
   - One projector updates `PseudoState`, channel-owned `StateAttrs`, and `Semantics` from accepted controller state; skins never duplicate `aria-expanded` or mutate pseudo-state bits via author classes.
4. **Gate `04a` Verification (Before Starting `04b` / Plans 05 & 06)**:
   - Validate `ValuePort`, `WriteOutcome`, `settleDraft`, `PartDelta`, and single-projector ownership end-to-end on **`Toggle`**, **`Tabs`**, and **`DragNumber`** covering: host rejection, identical-value acceptance, canonical clamping, external modification during draft, dual-seat editing, IME composition, compatible hot-reload preserving drafts, and `bind:` path swap cancelling only the previous session once.

---

## Stage `04b` (Parallel): Complete Skin-Agnostic Control Catalog (`fret-base`)

Build all universal unstyled WAI-ARIA control state machines on top of `04a` (retiring `crates/fret-widgets` once Plans 04 & 05 land):

| Family | Controls in `fret-base` | Required Behavior & State Contract |
| --- | --- | --- |
| **Triggers & Choices** | `Button` (core activation adapter), `HoldButton`, `Toggle`, `ToggleGroup`, `Checkbox`, `CheckboxGroup`, `Switch`, `RadioGroup` | `HoldButton`: caller-clocked `progress: 0..1` + cancel threshold (zero `Instant::now()`). `ChoiceGroup`: unified roving selection (`RadioGroup` arrow-selects with single Tab stop, `ToggleGroup` single/multi, `CheckboxGroup` parent-child `:indeterminate`). `Switch` exposes `on/off` only (never `mixed`). |
| **Form, Numeric & Range** | `Field`, `Fieldset`, `Form`, Pro `DragNumber`, Multi-Thumb `Slider`, `SplitPane`, `ScrollBar` / `ScrollArea` | `Field`/`Form`: 6 orthogonal states (`dirty`, `touched`, `filled`, `valid: Option<bool>`, `focused`, `disabled`), suppress `valueMissing` until dirty/submit, preserve external errors when disabled, first-invalid focus lock, `WriteRejection` display retaining draft. Pro `DragNumber`: split soft (`soft_min/soft_max`) vs hard (`min/max`) bounds, RMB cancels active scrub and consumes that context menu (idle RMB still opens menu), `Ctrl` snap, `Shift` `0.1x` fine, guarded wheel nudge (focused or modifier held; passive trackpad stays on parent scroller), strictly-positive log scale (rejecting cross-zero), inline arithmetic (`128*2`), relative multi-select. Multi-thumb `Slider`: `push`/`swap`/`none` thumb collision + `min_steps_between_values`. `ScrollArea`: dual-axis optional scrollbars + overflow-edge `StateAttrs` (`data-overflow-start`/`end`). |
| **Selection & Command** | `Listbox`, `Select`, `Combobox` / `Autocomplete`, `CommandPalette` | `Select`/`Listbox`: single/multi, groups, disabled skip, typeahead, `VirtualRowPool`. `Combobox`/`Autocomplete`: editor retains physical focus & IME while option highlight projects as `aria-activedescendant`; separate temporary `inline_input_value` from `filter_query`; `Autocomplete` allows free text; `Combobox` commits options. `CommandPalette`: fuzzy scorer producing grapheme match ranges + stable tie-break, `CommandRegistry` integration (displaying `CommandAvailability::Disabled { reason }` and real shortcuts; IME `Enter` never fires command). |
| **Disclosure, Tabs & Menus** | `Collapsible`, `Accordion`, `Tabs` + `Tabs.Indicator`, `Menu`, `MenuBar`, `ContextMenu`, `Toolbar`, `RadialMenu` | `Collapsible`/`Accordion`: single/multi-open, `aria-expanded`/`controls`, focus recovery on collapse, drives `ClipReveal` height. `Tabs`: stable key, MRU fallback, `KeepLifecycle`, `Indicator` layout-vs-transformed geometry projection (RTL, vertical, scrolling, mid-flight reversal). `Menu`/`MenuBar`/`ContextMenu`: unified state machine with `MenuItemCheckbox`, `MenuItemRadio`, top-level `Left`/`Right` & hover-switch, `SafeCorridor`, `Shift+F10`/RMB same context, disabled items focusable for discovery. `Toolbar`: single Tab stop + arrow roving + remembered focus. `RadialMenu`: polar angle + deadzone release for Studio/Game HUD. |
| **Overlays & Feedback** | `Dialog`, `AlertDialog`, `Sheet`, `Drawer`, `Popover`, unified `Tooltip` & `HoverCard`, `ToastViewport` Deck, `Meter` | `Dialog`/`AlertDialog`/`Sheet`: unified layer lifecycle, `AlertDialog` defaults focus to safe action and blocks outside-click confirmation, `Drawer` adds swipe-to-dismiss with cancel/capture-loss recovery. Unified `Tooltip`/`HoverCard`: replaces hardcoded string-only `fret-core::behaviors::tooltip`; shares warm-group grace (`400ms`), `0ms` `:focus-visible`, `PATIENT_CLICK` (`500ms`), `SafeCorridor`, `follow_cursor`. `ToastViewport`: bounded queue, collapsed peek geometry, hover/focus/blur `paused` vs `suspended` timers (caller `Duration`), swipe dismiss, non-auto-dismiss for actionable/urgent toasts, hidden stack cards non-hittable/non-tabbable. `Meter`: range semantics + threshold state attrs. |
| **Virtualized Collections** | `VirtualAxis`, `SegmentTree`, `TreeView` (+ `IndentGuides` + inline `F2` rename) | Built directly on `VirtualRowPool` (eliminating `style-prototype` hacks!): exposes visible row depth, ancestor guide spans, sticky parent info (without duplicate focusable a11y rows), search filter (retaining hits + ancestors, grapheme match ranges, temporary expand restored on clear), inline `F2` rename (pinning active row + IME), drop zones (`Before`/`After`/`Inside` + cycle guard + `500ms` auto-expand). |

## Mandatory Acceptance Criteria
- **Zero skin coupling**: `grep` confirms zero `@fret-ui/app`, `@fret-ui/studio`, template names, `.app-`/`.studio-` prefixes, or palette hex values in `crates/fret-base/`.
- **Second-skin replacement test**: Run the core interaction, focus, `UiAction`, and `accesskit_consumer::Tree` suite against a **minimal non-App/Studio test skin** with completely different template names, node IDs, classes, and structure; missing required `part` produces a clear diagnostic without fallback.
- **No regressions**: `VirtualRowPool` 10k scroll test passes with zero sub-mount recreations and stale-generation rejection; all 4 mandatory checks + `wasm32-unknown-unknown` green.
