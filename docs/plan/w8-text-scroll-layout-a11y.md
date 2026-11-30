# Plan `W8`: Production Text Editing, Multi-Line `TextArea`, Scroll & Layout Completeness, Full `fret-a11y` & WAI-ARIA Primitives Overhaul

- **Status**: `[DONE]`
- **Prerequisite**: `W7-Prep` (`[DONE]`), `W7` (`[DONE]`)
- **Owning ADRs**: [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0011](../adr/0011-design-system-ui-state-and-composability.md)
- **Reference Patterns**: `repo-ref/xilem/masonry` (`text_area.rs`, `portal.rs`, `text_accessibility.rs`), `repo-ref/slint/internal/core` (`items/text.rs`, `items/flickable.rs`, `accessibility/accesskit_tree.rs`), `repo-ref/godot` (`line_edit.cpp`, `text_edit.cpp`, `scroll_container.cpp`), `repo-ref/aria-practices`, `repo-ref/base-ui`

> [!IMPORTANT]
> Execute cleanly `Part 0 -> Part 5` on `main`, landing **one clean, independently verified commit per Part** (Part 0 closes all `[P0]`/`[P1]` findings from the `W7` + `W7-Prep` adversarial review before starting new `W8` features).

---

## Part 0: `W7` & `W7-Prep` Adversarial Review Closure (`fret-core` + `fret-data` + `fret-wgpu` + `fret-widgets` + `fret-host` + `fret-a11y` + `benches/` + `docs/`)

Close all verified `[P0]` blocking bugs and `[P1]` edge-case regressions found in the `1248af7..5d3f4a1` review before beginning Part 1:

1. **Input, Escape, AltGr & Dead Keys (`[P0]` ×2 + `[P1]` ×1)**:
   - Remove the `physical_key: None` restriction in `is_cancel` (`crates/fret-widgets/src/primitives/controls.rs:722-735`) and `VisualInspector::pick_input` (`crates/fret-widgets/src/inspector.rs:804-818`) so real hardware `Escape` (which sets `physical_key: Some(...)`) cancels `DragNumber` edits (emitting `EditPhase::Cancel`, not `Commit`) and cancels inspector picking.
   - Tighten Windows/Linux `AltGr` classification (`crates/fret-host/src/session/key.rs:60-87,127-140`): never classify `Key::Named(_)` (e.g. `Space`) as `alt_graph`; compare against unmodified `key_without_modifiers` without `.is_ascii()` so `Left Alt+Space`, `Left Alt+Shift+<digit/punct>`, `Left Alt+<non-ASCII>`, and `Left Ctrl+Left Alt+<digit/symbol>` keep their shortcut modifiers and never inject text into focused editors.
   - Prevent modified dead keys on macOS (`Option+e/u/i/n/\``) from immediately committing text (`key.rs:88-96,127-140`) and make `KeyCode::Dead` matching case-insensitive where appropriate (`crates/fret-core/src/input/keys.rs:102`).
2. **Surface Root Gating, Layer Cascade, Hover/Capture & Multi-Root Isolation (`[P0]` ×3 + `[P1]` ×4)**:
   - Gate open layers on surface root visibility/interactivity (`Display::None`, `SemanticsFlags::HIDDEN`, `DISABLED`) consistently across `layer_hit` (`crates/fret-core/src/input/hit.rs:135-175`), pointer/light-dismiss (`pointer.rs:307-365`), keyboard/focus-trap (`keyboard.rs:104,163-172,228`), paint (`paint.rs:57-76`), semantics (`semantics.rs:148-157`), and AccessKit (`crates/fret-a11y/src/lib.rs:190-194`).
   - Fix stationary hover & capture/drag handling (`crates/fret-core/src/input/hover.rs:52-84`, `drag.rs:304`, `input/mod.rs:682-688`): only cancel occluded captures when `capture.press.is_some()` (never kill explicit `pointer_lock: true` / `BoxNone` captures such as `DragNumber` scrubs), and skip `hover_at` updates while a pointer holds an active pointer capture or active drag session.
   - Fix `close_layers_where` (`crates/fret-core/src/behaviors/layers.rs:368-390`) to cascade-close any layer whose `root`, `anchor`, `parent_layer`, or `surface` is within (`self.is_within(id, layer)`) a closing layer; preserve `restore_focus` when a non-blocking parent closes after a child layer in the same batch (`layers.rs:211-278`); blur seats whose `focus_surface` is a sub-root of `surface` when opening a `Modal` (`layers.rs:163-176,193-197`); allow click-focusing a non-modal `Popover` while focus sits inside a non-modal `FocusScope { trap: true }` (`focus.rs:338-350`).
   - Resolve `UiTree::interaction_root` from each node's actual connected surface root instead of blindly returning `self.input.root` (`focus.rs:111-114`, `pointer.rs:41,212`, `layout.rs:589-591`, `hover.rs:24-33,154-163`, `layers.rs:208`), preventing cross-surface capture/drag cancellation in multi-root `UiTree`s; clean up focus/capture/drag/anchored layers on `UiTree::reparent` even when `old.is_none()` or when moving into a hidden/disabled sibling (`tree.rs:637-677`).
   - Enforce ancestor clip rects against `hit_slop` expansion so clipped-out scroll items cannot steal hits across the scroll viewport (`hit.rs:202-237`), and make `route_touch_scroll` respect `stop_propagation`, active captures, and active text editing (`pointer.rs:380-393`, `capture.rs:60-113`).
3. **Popup Sizing, NativePopup Lifecycle & Cross-Platform Host Hygiene (`[P1]` ×4)**:
   - Constrain anchored popup layout via available max size instead of locking both axes to unwrapped natural dimensions (`layout.rs:679-697`, `layout/solve.rs:53-58`) so wrapped text / flex-wrap popups size properly.
   - Preserve `KeepLifecycle::Keep`/`Release` in `close_popup_at` (`crates/fret-host/src/session/popup.rs:179`), dismiss/hide `AlwaysOnTop` native popups on owner minimize or focus loss (`popup.rs:281-324`), and remove the Windows `handle.hwnd.get() as _` identity cast (`popup.rs:373`, preventing `clippy::unnecessary_cast` under `-D warnings`).
   - Handle Linux Wayland `CursorLeft`-before-`DroppedFile` without silently dropping external files (`crates/fret-host/src/session/files.rs:48-56`, `driver.rs:772-817`) and clear `self.file_pointer_connection` on X11 IO error so subsequent drops can reconnect (`files.rs:98-102`).
4. **Memory Bounds, GPU Upload Safety, `.fret` Properties & `B7` Panic (`[P0]` ×1 + `[P1]` ×6)**:
   - Fix the guaranteed `B7` runtime panic in `benches/fret-bench/src/bin/fret.rs:345,380` by qualifying local `state field` via `&mount.namespace().qualify("field")`, and migrate remaining hand-rolled text measurement closures (`benches/fret-bench/src/bin/fret.rs:63-87,258-264`, `crates/fret-wgpu/benches/local_update_10k.rs:218-237`, `crates/fret-wgpu/tests/support/headless.rs:168-181`) to `layout_tree_with_text` / `available.width`.
   - Bound/compact `UiTree.removals.nodes` when cursors are undrained (`crates/fret-core/src/removals.rs:33-74`), prune in `Widgets::dispatch_input*`, and ensure `DataStore.mounts`/`watches`/`namespaces` do not leak permanently when `MountedBlueprint` drops without explicit `unmount` or `store.remove_tree` runs (`crates/fret-data/src/store.rs:53-56,498,550-561,716-718`, `reconcile.rs:108-113`).
   - Require `StagingUploadToken::submitted()` before `UiPassState::prepared` can be drawn (dropping the token without submitting must never draw stale/unsubmitted GPU buffers, `crates/fret-wgpu/src/renderer.rs:236-259,694-716,837-848,1206`), validate `WorldMaterialRequiresShaderClip` before skipping `vertex_count == 0` (`renderer.rs:1076-1103`), and fix the two `wasm32-unknown-unknown` warnings in `crates/fret-wgpu/examples/embedded_3d_sandbox.rs:22,188` (`DrawCmd` import & `particle_material` field).
   - Fix `apply_property` `"bottom-left"` alignment (`AlignItems::END`, `crates/fret-core/src/tree.rs:257-259` + `tests/public_api.rs:121-122`), ensure `"material"` applies before `"vertex-count"` in `refresh_node` (`crates/fret-data/src/patch/style.rs:309-316`, `crates/fret-core/src/tree.rs:169-180`), and avoid bumping `font_db_rev` in `TextLayoutCache::register_font_bytes` when 0 faces register (`crates/fret-core/src/text/cache.rs:303-317`).
   - Fix non-compiling snippets in `docs/engine-integration.md:156-162,190-228` (`ExternalTextureDesc::new`, `fluent_bundle::concurrent::FluentBundle`), update stale removed APIs in `README.md:89-91` (`layout_tree_with_text`, `prepare_with_resolver`, `render_screen`/`render_with_projection`), and add static `Send + Sync` assertions for `SurfaceFrame` and `UiSurfaceRuntime`.
5. **Tests**: Hardware `Escape` (with `physical_key: Some(...)`) cancels `DragNumber` and `VisualInspector`; Windows/Linux `Alt+Space` / `Alt+Shift+1` / `Alt+<non-ASCII>` / `Left Ctrl+Left Alt+<digit>` preserve shortcuts and emit zero text; hidden/disabled surface root blocks open layers across hit/input/paint/a11y; stationary hover does not thrash or cancel `pointer_lock` captures or drag sessions; closing a layer cascade-closes layers anchored to its descendants and preserves focus restoration; multi-root `UiTree` keeps captures/drags isolated across surfaces; clipped-out `hit_slop` node cannot steal hits; `box material=1 vertex-count=48` preserves `vertex_count == 48`; dropping `StagingUploadToken` without `.submitted()` fails cleanly instead of rendering stale data; `benches/fret-bench` `B7` reload runs cleanly; `wasm32` `embedded_3d_sandbox` builds with zero warnings.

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

1. **Complete CSS-box sizing, typography controls & custom node measurement**:
   - Add `min_width`, `max_width`, `min_height`, `max_height`, and `aspect_ratio` to `NodeStyle` (wiring directly into Taffy in `layout.rs`, no longer hardcoded to `auto()`), plus `cursor` (`pointer`, `ew-resize`, `text`, etc.) in `.fret` blueprints.
   - Extend `TextStyle` & Parley shaping (`crates/fret-core/src/text/{mod.rs,cache.rs}`) with **`line-height`**, **`letter-spacing`**, **`font-style: italic`**, **OpenType `tabular-nums` (`tnum`)**, and **`text-overflow: ellipsis` + `max-lines`** (per [`docs/design-system.md`](../design-system.md) — critical for crisp body copy, tight headings, and aligned Studio numeric readouts!).
   - Add a `HostApp::measure(...)` hook in `fret-host`'s `HostedSurface::layout` (backed by `layout_tree_with_text_and_measure` from `W7-Prep`) so third-party charts, aspect-ratio images, math, and custom canvases participate in intrinsic and height-for-width Taffy layout.
2. **Complete scroll physics & public scroll API**:
   - Automatically re-clamp `tree.scroll_offsets` against updated `scroll_limit` inside `layout_tree` whenever content shrinks or viewport grows (never stranding users in blank void!).
   - Expose public `UiTree::set_scroll_offset(id, [f32; 2])` and `UiTree::scroll_into_view(root, id)`.
   - Split `overflow` into per-axis `overflow_x` / `overflow_y`, add `overscroll_behavior: OverscrollBehavior::{Auto, Contain}` (stopping unwanted nested scroll chaining in dropdowns/inspector panels), carry `Modifiers` on `Wheel` for `Shift+Wheel` horizontal scrolling, and add touch drag scrolling with slop + spring/decay inertia on `ScrollView`.
3. **Orthogonal 16-bit `PseudoState`, Cascading `:disabled`, Relative/Absolute `EditMode` & Declarative `.fret` A11y Linking ([ADR-0011](../adr/0011-design-system-ui-state-and-composability.md))**:
   - Widen `PseudoState` from `u8` to **`u16`** adding orthogonal bits: **`FOCUS_WITHIN`**, **`INVALID`**, **`READ_ONLY`**, **`INDETERMINATE`** (mixed multi-selection), **`OPEN`**, and **`EXITING`** (so hover, selection, focus, validity, and presence never conflate or overwrite one another!).
   - Propagate effective `DISABLED` state to descendant cascade updates so disabling a form/container applies `:disabled` styles to descendant labels, icons, and child controls cleanly; update `FOCUS_WITHIN` incrementally along the focus ancestor chain.
   - Extend `UiAction::SetPath` / `EditPhase::{Begin, Live, Commit, Cancel}` with **`EditMode::{Absolute(UiValue), RelativeDelta(f64)}`** so dragging a mixed multi-selection field (`0.20` / `0.60` displaying `—`) applies relative deltas (`+0.10` -> `0.30` / `0.70`), while direct numeric typing applies an absolute unified value (`0.42` -> `0.42` / `0.42`), and `Escape` restores each object's start value!
   - Support non-destructive invalid input drafts (preserving invalid draft text like `"12..5"` or out-of-range `"1.20"` with `PseudoState::INVALID` + inline error message while keeping the model on its last valid value) and surface external-update conflicts over active drafts.
   - Add declarative **`labelled-by="#id"`**, **`described-by="#id"`**, **`aria-label="..."`**, **`aria-invalid="{...}"`**, and **`role="..."`** bindings in `.fret` (resolving `#id` within mount/template scope in `fret-data`) so official `Field` components wire AccessKit labels, descriptions, errors, and stepper names (`"Decrease Roughness"`) with zero host Rust glue!
4. **Tests**: `min/max_width` & `aspect_ratio` layout; `HostApp::measure` custom height-for-width widget; shrinking content re-clamps `scroll_offset`; `overscroll-behavior: contain` blocks outer scroll; `Shift+Wheel` scrolls horizontally; disabling a container styles descendant `:disabled` rules; focusing a child activates parent `:focus-within`; `u16` `PseudoState` keeps `SELECTED` + `FOCUSED` + `INVALID` independent; `.fret` `labelled-by`/`described-by`/`aria-label`/`aria-invalid` populate `SemanticsNode` accurately.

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
