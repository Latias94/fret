# Plan `W8`: Production Text Editing, Multi-Line `TextArea`, Scroll & Layout Completeness, Full `fret-a11y` & WAI-ARIA Primitives Overhaul

- **Status**: `[PLANNED]`
- **Prerequisite**: `W7` (`[DONE]`)
- **Owning ADRs**: [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)
- **Reference Patterns**: `repo-ref/xilem/masonry` (`text_area.rs`, `portal.rs`, `text_accessibility.rs`), `repo-ref/slint/internal/core` (`items/text.rs`, `items/flickable.rs`, `accessibility/accesskit_tree.rs`), `repo-ref/godot` (`line_edit.cpp`, `text_edit.cpp`, `scroll_container.cpp`), `repo-ref/aria-practices`, `repo-ref/base-ui`

> [!IMPORTANT]
> Execute cleanly `Part 1 -> Part 5` on `main`, landing **one clean, independently verified commit per Part**.

---

## Part 1: Visual Password Masking, Caret-Into-View, BiDi Caret & Multi-Line `TextArea` (`fret-core/src/text/`)

1. **Visual masking for `SemanticsFlags::SECRET` password fields**:
   - Shape and paint masked bullet glyphs (`\u{25cf}` / configurable mask char) whenever `SemanticsFlags::SECRET` is active, maintaining exact bidirectional byte-offset mapping between visual masked text and actual backing text for caret placement, selection rects, mouse hit-testing, and IME cursor area (zero plaintext pixels ever rendered!).
2. **Caret-into-view auto-scrolling**:
   - Add internal horizontal/vertical scroll offset (`edit_scroll: [f32; 2]`) to `TextEditState` so single-line `TextInput`s smoothly pan horizontally to keep the caret & selection visible when typing past the box width, and multi-line `TextArea`s pan vertically/horizontally.
   - Automatically scroll enclosing `ScrollView` ancestors to keep the active caret (and any newly focused node via `focus_with_cause` — keyboard, gamepad, programmatic `set_focus`, `Menu::open`, or `restore_focus`) in view.
3. **True BiDi / Parley visual caret, `Affinity`, sticky `preferred_x` & multi-line `TextArea`**:
   - Replace logical `step_text` on `Arrow(Left | Right)` with Parley visual BiDi cursor movement (`Selection::move_left` / `move_right`) so Arabic/Hebrew/mixed-direction editing moves visually as expected.
   - Store `Affinity` (`Upstream` / `Downstream`) on `TextEditState` so clicking or pressing `End` on a soft-wrapped line stays at the end of that visual line instead of snapping to the next line's start.
   - Retain sticky `preferred_x: Option<f32>` across consecutive `Arrow(Up | Down)` / `PageUp` / `PageDown` moves across short/empty lines.
   - Support multi-line `TextArea` mode (`multiline: bool` on `TextEditConfig` / `.fret` `text_area` or `multiline=#true`): `Enter` inserts `\n` (with optional `Primary+Enter` submit), `PageUp`/`PageDown`/`Ctrl+Home`/`Ctrl+End`/`Cmd+Backspace` work per platform conventions, and single-line inputs sanitize `\r`/`\n` on paste.
4. **Tests**: Secret password field emits only bullet glyph IDs with accurate hit-test/caret mapping; typing 80 chars into a 100px `TextInput` keeps caret inside visible bounds; RTL Arabic/Hebrew visual Left/Right arrow movement; soft-wrap `End` stays on visual line 0; Up/Down across empty line preserves column X; multi-line `Enter` inserts `\n` while single-line paste strips `\n`.

---

## Part 2: Desktop Text Editing Polish, Window-Blur Preservation & IME Stability (`fret-core/src/text/` + `fret-host`)

1. **Multi-click, `Shift+click`, selectable prose, per-editor Undo/Redo & caret blink**:
   - Track click count & DPI-scaled click radius/window in `InputState` to support double-click word selection, triple-click line/paragraph selection, and `Shift+click` selection extension in `TextInput`/`TextArea` (and emit double-click triggers for editor rows like `TreeView` rename/open).
   - Support selectable read-only `Text` / `RichText` prose (`selectable: true`, drag/double-click/copy without enabling mutation).
   - Add compact per-editor Undo/Redo history with typing/deletion coalescing (`Primary+Z`, `Primary+Shift+Z` / `Ctrl+Y`) inside `TextEditState`.
   - Expose a deterministic virtual-clock caret blink state (`UiTree::tick_caret(dt)`) respecting `reduced_motion` / steady reset on edits.
2. **Window blur & IME lifecycle fidelity**:
   - On `WindowFocus(false)` (e.g., Alt-Tabbing to copy text from another window), preserve the active text edit session and selection (visual inactive-selection state) instead of destroying the session/selection!
   - Distinguish focus-loss IME handling (commit pending preedit cleanly on pointer blur) vs `Escape` (cancel preedit without committing).
   - Cache `last_sent_ime_area` & `last_ime_allowed` in `fret-host`'s `HostedWindow::update_ime` so unchanged frames never re-invoke `window.set_ime_cursor_area(...)` (eliminating KDE/Wayland infinite redraw loops!).
3. **Tests**: Double-click selects word, triple-click selects line, `Shift+click` extends range; editor Undo/Redo coalesces typing runs; `WindowFocus(false)` preserves selection and edit session; blur commits CJK preedit while Escape cancels it; `update_ime` does not re-send identical IME cursor rects across steady frames.

---

## Part 3: Layout Constraints, Custom Measurement Hook, Scroll Completeness & Cascading Styles (`fret-core` + `fret-data` + `fret-host`)

1. **Complete CSS-box sizing & custom node measurement**:
   - Add `min_width`, `max_width`, `min_height`, `max_height`, and `aspect_ratio` to `NodeStyle` (wiring directly into Taffy in `layout.rs`, no longer hardcoded to `auto()`) and expose them in `.fret` blueprints.
   - Add a `HostApp::measure(...)` hook in `fret-host`'s `HostedSurface::layout` (backed by `layout_tree_with_text_and_measure` from `W7-Prep`) so third-party charts, aspect-ratio images, math, and custom canvases participate in intrinsic and height-for-width Taffy layout.
2. **Complete scroll physics & public scroll API**:
   - Automatically re-clamp `tree.scroll_offsets` against updated `scroll_limit` inside `layout_tree` whenever content shrinks or viewport grows (never stranding users in blank void!).
   - Expose public `UiTree::set_scroll_offset(id, [f32; 2])` and `UiTree::scroll_into_view(root, id)`.
   - Split `overflow` into per-axis `overflow_x` / `overflow_y`, add `overscroll_behavior: OverscrollBehavior::{Auto, Contain}` (stopping unwanted nested scroll chaining in dropdowns/inspector panels), carry `Modifiers` on `Wheel` for `Shift+Wheel` horizontal scrolling, and add touch drag scrolling with slop + spring/decay inertia on `ScrollView`.
3. **Cascading `:disabled` & `:focus-within` pseudo-states**:
   - Propagate effective `DISABLED` state to descendant cascade updates so disabling a form/container applies `:disabled` styles to descendant labels, icons, and child controls cleanly.
   - Add `PseudoState::FOCUS_WITHIN` (`:focus-within` selector in `.fret`) updated incrementally along the focus ancestor chain.
4. **Tests**: `min/max_width` & `aspect_ratio` layout; `HostApp::measure` custom height-for-width widget; shrinking content re-clamps `scroll_offset`; `overscroll-behavior: contain` blocks outer scroll; `Shift+Wheel` scrolls horizontally; disabling a container styles descendant `:disabled` rules; focusing a child activates parent `:focus-within`.

---

## Part 4: Full Screen-Reader `fret-a11y` Compliance & Modal Background Inertness (`fret-core` + `fret-a11y` + `fret-widgets` + `kits/`)

1. **Stable `TextRun` AccessKit IDs & complete character geometry**:
   - Reuse stable per-line/per-run `AccessId`s across edits on the same `UiTree` text node instead of minting fresh IDs on every keystroke (fixing NVDA/VoiceOver teardown/re-announcement!).
   - Populate `character_positions`, `character_widths`, per-run `text_direction` (LTR/RTL), exact per-run bounding rects (not full line width for every run), trailing hard-newline phantom line, and wrap-affinity in `PublishedText::position`.
2. **Live regions, virtualized collections, modal inertness & full ARIA roles**:
   - **Modal background inertness (`crates/fret-a11y/src/lib.rs:179-184`)**: when a `LayerKind::Modal` is open, omit or mark the occluded background surface `root` hidden/inert in AccessKit so screen-reader browse mode (NVDA/JAWS/VoiceOver virtual cursor) cannot escape behind the modal!
   - Extend `SemanticsNode` & `fret-a11y` with:
     - `live: Option<LiveRegion>` (`Polite` / `Assertive`);
     - `active_descendant: Option<NodeId>`, `position_in_set: Option<usize>`, `size_of_set: Option<usize>` (wired into `VirtualAxis`/`NodePool`, `fret-table`, `fret-grid`, and `Dropdown`!), `placeholder`, `orientation`, `has_popup`, `controls`, `owns`, `described_by`;
     - Roles: `ComboBox`, `MultilineTextInput`, `Switch`, `Slider`, `RadioButton`, `Table`, `Alert`, `Status` (upgrade `Dropdown` from plain `Button` to proper `has_popup` + `controls` link).
3. **Complete AccessKit actions, scroll bounds & OS focus gating**:
   - Add `ScrollIntoView`, `SetScrollOffset`, `ScrollUp/Down/Left/Right`, `ShowContextMenu`, `Blur`, and `ShowTooltip`/`HideTooltip` to `SemanticsActions` and `fret-a11y` routing.
   - Publish `scroll_x/y` + min/max bounds on `ScrollView` nodes, populate `Tree::toolkit_name = Some("Fret")` + `toolkit_version`, and gate published AccessKit focus on OS window activation (`window_has_focus`).
4. **Tests**: Typing 5 chars preserves `TextRun` `AccessId`s and updates `character_positions`/`character_widths`; opening `Modal` makes background inert in AccessKit tree; `LiveRegion::Polite` announcement; virtualized list reports `position_in_set`/`size_of_set`; AccessKit `ScrollIntoView`/`SetScrollOffset`/`Blur` work end-to-end; inactive OS window publishes `focus = ROOT`.

---

## Part 5: WAI-ARIA Primitives Overhaul & Missing Core Controls (`fret-core` + `fret-widgets`)

Stay strictly within `<= 12` orthogonal headless primitives in `fret-widgets` (styled themes stay in `.fret` registries!).

1. **Fix Roving Tabindex (eliminate Tab-stop explosion) & add `Home`/`End`/`PageUp`/`PageDown`**:
   - Implement true roving tabindex in `FocusScope` + `Tabs`, `Dropdown`/`Menu`, and `TreeView`: only ONE active item per composite widget participates in global `Tab` order (a 500-row `TreeView` is 1 Tab stop, not 500!), while arrow keys / `Home` / `End` / `PageUp` / `PageDown` navigate within the widget.
2. **Complete WAI-ARIA keyboard patterns for built-in primitives**:
   - **`TreeView`**: `Right` expands collapsed node OR moves to first child if expanded; `Left` collapses expanded node OR moves to parent row; `*` expands all siblings; `Shift+Arrow` extends multi-selection; `Primary+A` selects all; typeahead prefix search jumps to matching label.
   - **`Dropdown` / `Menu`**: typeahead search; `Down`/`Up`/`Alt+Down` opens closed dropdown trigger; rich `MenuItem` descriptor supporting disabled items, separators, checkable items, and nested submenus.
   - **`Tabs`**: vertical orientation (`Up`/`Down`), manual vs automatic activation mode, `Home`/`End`, and `closable` tab focus handoff to adjacent tab.
   - **`DragNumber` (`SpinButton`)**: keyboard `ArrowUp`/`ArrowDown` step, `PageUp`/`PageDown` 10x step, `Home`/`End` min/max, plus `Shift` (fine 0.1x) / `Alt` (coarse 10x) scrub precision modifiers.
   - **`Modal` / `Dialog`**: split `light_dismiss` into independent `dismiss_on_escape: bool` and `dismiss_on_backdrop: bool`, add `initial_focus: Option<NodeId>` (`autofocus`), and fall back to focusing the modal container itself when it has zero focusable children.
3. **Add missing orthogonal core primitives (`Slider`, `SplitPane`, interactive `ScrollBar`, headless `Toast` queue)**:
   - Continuous **`Slider`** (horizontal/vertical, track click-to-jump, thumb drag capture, `Left`/`Right`/`Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End`, AccessKit `Role::Slider`);
   - **`SplitPane`** (`windowsplitter`: draggable divider with min/max pane constraints, keyboard arrow resizing, double-click reset);
   - Interactive **`ScrollBar`** thumb/track behavior wired cleanly to `UiTree::set_scroll_offset` (drag thumb, track click-to-page, `ScrollView` keyboard `PageUp`/`PageDown`/`Home`/`End`);
   - Headless **`ToastQueue`** manager (stacking limit, auto-dismiss timeout, pause-on-hover, polite/assertive live-region priority).
4. **Tests**: 500-row `TreeView` is 1 Tab stop; `TreeView` `Right`->first-child / `Left`->parent / `Shift+Down` multi-select / typeahead; `Dropdown` typeahead & `Alt+Down`; `Tabs` vertical/manual/close handoff; `DragNumber` keyboard stepping & `Shift` fine scrub; continuous `Slider` drag/track-click/keys; `SplitPane` resize & min-clamp; `ScrollBar` thumb drag & track page; `Modal` independent Escape/backdrop & `initial_focus`.

---

## Verification Gates

Run all workspace, `fret-a11y`, `vello`, `complex-scripts`, `clippy`, `rustdoc`, `wasm32` (including `-p fret-a11y`), `kits`, `benches/fret-bench`, and `python3 tools/check_boundaries.py` gates, then mark `W8` `[DONE]` in `docs/development-plan.md`.
