# Plan `W7`: `W6-Fix` Closure + Production Input Physics, Stationary Hover Pass, International Keyboard & Full Overlay / Tooltip Stack

- **Status**: `[NEXT]`
- **Prerequisite**: `W6-Fix` (`[DONE]`)
- **Owning ADRs**: [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)
- **Reference Patterns**: `repo-ref/godot` (`viewport.cpp`, `control.cpp`, `popup_menu.cpp`), `repo-ref/RmlUi` (`Context.cpp`, `Element.cpp`), `repo-ref/xilem/masonry_core` (`passes/update.rs`), `repo-ref/Avalonia` (`EventRoute.cs`, `ManagedPopupPositioner.cs`), `repo-ref/zed/crates/gpui` (`keystroke.rs`, `anchored.rs`)

> [!IMPORTANT]
> Execute cleanly `Part 0 -> Part 5` on `main`, landing **one clean, independently verified commit per Part**.

---

## Part 0: `W6-Fix` Review Closure (2 `[P0]` + 7 `[P1]`)

Close every defect found in the adversarial review of `W6-Fix` (`7f77672..06e2911`) before adding new `W7` input/overlay mechanics:

1. **`[P0]` Linux CI `unused_imports` build failure (`crates/fret-host/src/session/window.rs:12`)**:
   - Gate `use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};` with `#[cfg(any(target_os = "macos", target_os = "windows"))]` so `cargo clippy --workspace --all-targets -- -D warnings` passes on Linux CI (`ubuntu-latest`).
2. **`[P0]` Fix `interaction_root(id)` making `self.input.root` inert (`crates/fret-core/src/behaviors/{focus.rs,layers.rs}`, `crates/fret-core/src/{tree.rs,paint.rs}`, `crates/fret-core/src/input/{mod.rs,pointer.rs,keyboard.rs}`, `crates/fret-core/src/text/{cache.rs,edit.rs,ime.rs}`)**:
   - **Root bug**: `interaction_root(id)` falls back to `self.ancestors(id).last()` whenever `!is_within(id, self.input.root)`, making `reachable |= node == root` unconditionally `true` and regressing: (a) `close_layer_at` restoring focus/editing onto a detached node, (b) `reparent` into an off-tree detached container `stash` failing to clear focus/editing/captures/drags, and (c) open layers bypassing a `DISABLED`/`HIDDEN` surface `root`.
   - **Fix**:
     - Thread the explicit `root: NodeId` directly through `TextLayoutCache::paint`, `pointer` (`focus_in`), `activate`, `dispatch_keys`, `preedit_text`, `commit_text`, and `edit_text_key`;
     - Record the originating surface root alongside `layers.open`'s saved focus target so `close_layer_at` validates the saved target against its real originating surface root (rejecting detached targets!) and checks surface-root availability for open layers;
     - In `reparent`, when `old_root != new_root` (moving a branch out of the active surface root into a detached off-tree container), cancel focus, editing, captures, and drags on the moved branch.
   - **Tests**: Detached `open_layer` return target is NOT restored on `close_layer`; reparenting a focused/editing/captured branch into an off-tree detached container clears focus/editing/captures; open layer over a `DISABLED`/`HIDDEN` surface root rejects `set_focus`/`capture_pointer`/`set_text_editing`/`TextLayoutCache::paint` consistently.
3. **`[P1]` Fix `reset_interactive_subtrees` anchored-layer focus recovery & unfocused lower blocking layer (`crates/fret-core/src/behaviors/layers.rs:180-224`)**:
   - Preserve saved return-focus targets when closing anchored/detached layers inside `reset_interactive_subtrees` instead of discarding them and falling back to an unsatisfiable `restore_focus(..., popup)` scope; also re-focus a newly exposed lower blocking layer (`Modal1`) even when the closing top layer (`Modal2`) had `focused == None`.
4. **`[P1]` Fix `wants_keyboard`, trapped `Popover` over `Modal`, recursive `max_string_bytes`, and unfocused `READ_ONLY`/`DISABLED`/`HIDDEN` edits**:
   - `wants_keyboard(root)` (`input/keyboard.rs:66-68`): check `[input_scope, focused_editor]` rather than short-circuiting on a `DISABLED`/`HIDDEN` blocking layer underneath an active `Popover { block_shortcuts: false }`.
   - `focus_trap_in` (`behaviors/focus.rs:209-234`): honor a topmost `Popover { block_shortcuts: false }`'s own `FocusScope { trap: true }` even when a `Modal`/`Menu` sits beneath it.
   - Sandbox `max_string_bytes` (`input/mod.rs:332-340`, `store.rs:593-597`): validate string lengths recursively inside `UiValue::List` and `UiValue::Object` keys/values (matching `sandbox.rs:270-280`), not just top-level `UiValue::Str`.
   - Cancel unfocused programmatic text edits (`is_text_editing == true`) in `set_semantics(READ_ONLY)` (`semantics.rs:124`) AND when reparenting under `DISABLED`/`HIDDEN` ancestors (`tree.rs:581,594-609`), not only `READ_ONLY`.
5. **`[P1]` `fret-host` eager `a11y.update` & stale 6-crate docs (`crates/fret-host/src/session/driver.rs:382-385`, `README.md`, `docs/adr/0008`, `docs/adr/0009`, `kits/README.md`)**:
   - Guard `window.a11y.update(...)` inside `window.accesskit.update_if_active(|| ...)` (or ensure `ui.tree.a11y_dirty()` is NOT cleared / deltas dropped if the native adapter deactivated asynchronously);
   - Update stale 6-crate references in `README.md:12,34,158` (add `-p fret-a11y` to the local WASM check command), `docs/adr/0008-theming-i18n-assets-and-sandbox.md:9,51,56`, `docs/adr/0009-extension-boundaries-testing-macros-and-ecosystem.md:9,56`, and `kits/README.md:3`, plus `crates/fret-a11y/src/lib.rs:64` wording and `pub use accesskit;`.

---

## Part 1: Synthetic Pointer / Hover / Cursor / Capture Reconciliation Pass (`fret-core` + `fret-host`)

1. **Retain last pointer state & add `UiTree::reconcile_pointer_hover(root)`**:
   - Store the last known surface position per active non-touch `PointerId` in `InputState` (cleared on `PointerLeave`).
   - Implement `UiTree::reconcile_pointer_hover(root)` to re-run hit-testing at cached pointer coordinates, update `:hover` chains (emitting accurate enter/leave transitions without firing spurious clicks), refresh the resolved `CursorIcon`, and cancel captures/drags that became occluded/hidden/disabled.
2. **Invoke automatically across all geometry/visibility transitions**:
   - After `PointerPhase::Wheel` scrolling, `layout_tree` when bounds moved, `tick_animations` when transforms/layout moved, `Display::None`/`PointerEvents`/`DISABLED` style changes, and `open_layer` / `close_layer_at` (replacing the blind `clear_pointer_hovers()` that stripped `:hover` from hover-tooltip triggers!).
   - In `fret-host`, sync `window.set_cursor(...)` after `Wheel` and after post-layout / post-animation reconciliation (not only on `PointerMove`).
3. **Tests**: Scrolling rows past a stationary cursor updates `:hover` and `cursor_icon`; animating or hiding a hovered node updates `:hover` immediately without mouse movement; opening a hover-driven tooltip layer preserves `:hover` on its trigger button; closing a menu immediately restores `:hover` on the underlying button.

---

## Part 2: Game HUD Passthrough, Composite Controls & 3D `Viewport` Focus Integrity (`fret-core` + `fret-data` + `fret-widgets`)

1. **Exact `consumed` semantics for 3D gameplay passthrough**:
   - `PointerPhase::Wheel`: return `consumed = true` ONLY when a `ScrollView` actually consumed non-zero scroll delta, an explicit `"wheel"` listener/capture handled it, or a blocking overlay shield intercepted it (scrolling over passive HUD text or a `ScrollView` at its scroll limit returns `consumed = false` so 3D camera zoom works!).
   - Non-primary `PointerDown` (`Secondary`/`Middle`) over passive `Box`/`Text` with no listener/context-menu/shield returns `consumed = false`, and non-primary clicks do NOT steal keyboard focus.
   - Allow `.fret` root / container declaration of `pointer-events="box-none"` / `stop-propagation` (matching Godot `MOUSE_FILTER_STOP | PASS | IGNORE`) so HUD overlays never need Rust boilerplate to let gameplay clicks pass through empty layout space.
2. **Composite button `:active` & release semantics + gesture polish**:
   - Propagate `PseudoState::ACTIVE` along the pressed activation ancestor chain (not only leaf `target`), and verify click release against the shared activation owner so pressing on an icon child and releasing on a sibling label child inside the same `on-click` button reliably fires `"click"`.
   - Allow `PointerDown(Secondary)` (right-click) to cancel an in-flight `DragSession` and built-in/external `DragNumber` scrub cleanly.
   - Make drag/scrub slop configurable with sensible separate defaults for mouse (`4px`) vs touch (`8px`).
3. **3D `Viewport` & spatial focus fixes**:
   - Protect a focused `NodeKind::Viewport { interactive: true }` from losing focus on Arrow keys (`spatial_focus` must not rip focus off an active 3D viewport; only explicit `Tab`/`Escape`/unfocus or pointer click outside transfers focus), and include focused interactive viewports in `wants_keyboard(root)`.
   - Intersect spatial-nav candidate bounds with ancestor `clips_children()` rects so `spatial_focus` never jumps into scrolled-off-screen clipped items inside sibling `ScrollView`s; walk nested `ScrollView` ancestors when revealing a newly focused node.
   - Clicking empty non-focusable background canvas blurs non-text focused widgets (e.g., `TreeView`) cleanly when appropriate.
4. **Tests**: Unhandled wheel & right-click pass through HUD (`consumed == false`); composite button press-icon/release-label fires `"click"` and styles `:active`; right-click cancels active drag & `DragNumber` scrub; Arrow keys inside focused `Viewport` keep focus; `spatial_focus` skips off-screen clipped rows in sibling `ScrollView`.

---

## Part 3: Data-Driven Capture / Tunnel Phase & Rounded / Custom Hit-Testing (`fret-core`)

1. **Subtree-scoped Capture / Tunnel phase (zero closures on `UiTree`)**:
   - Add a lightweight, data-driven **Capture (root -> target)** phase before Target/Bubble in `input/`:
     - Nodes can register declarative capture flags / filters (e.g., `CaptureIntercept::Pointer`, `CaptureIntercept::Key`, `CaptureIntercept::Wheel`, or delay-for-slop touch-scroll disambiguation) and emit capture-phase `UiAction`s or intercept before descendants consume the event.
     - Keep `UiTree` 100% pure SoA data (zero closures) while giving parent dock panes, pannable canvases, touch `ScrollView`s, and shortcut scopes first claim before children.
2. **Rounded-rect SDF & custom hit-test hook**:
   - Respect `style.corners` radii inside `hit_branch` so transparent outer corners of circular/pill buttons do not register false hits.
   - Add `UiTree::hit_test_with` / `dispatch_input_with_hit_filter` accepting an optional caller predicate `Fn(NodeId, [f32; 2]) -> bool` (local coordinates) for radial HUD menus, Bezier wires, and alpha-masked sprites.
3. **Tests**: Parent capture intercepts pointer/key before child; touch slop disambiguates scroll vs child button click; clicking outside the corner radius of a circular `radius=50` button misses while clicking inside hits; custom hit-filter shapes a triangle/ring node accurately.

---

## Part 4: International Keyboard, `Primary` Modifier, Touch Delta & Input-Frame Sync (`fret-core` + `fret-host`)

1. **Physical key, Shift-case normalization, dead keys, `AltGr` & `Primary` modifier**:
   - Carry `physical_key: Option<PhysicalKey>` alongside logical `key: KeyCode` on `KeyEvent` and `Keymap` bindings (supporting physical-key bindings for non-Latin shortcuts & WASD fly-cam plus ASCII fallback via `key_without_modifiers()`).
   - Add `Modifiers::PRIMARY` (resolving to `Meta`/`Cmd` on macOS and `Ctrl` on Windows/Linux) and stop conflating `ctrl`/`meta`/`alt` across OSes in `text.rs` and `session.rs` (`Ctrl+A`/`Ctrl+C` no longer hijack macOS; `Win+C` no longer copies on Windows).
   - Normalize `KeyCode::Character` case in `Keymap::resolve` so `Ctrl+Shift+Z` (where `winit` reports `"Z"`) reliably matches `"z"` + `SHIFT`.
   - Fix `NativeKey::dispatch` (`session.rs`) so Windows/Linux `AltGr` (`Ctrl+Alt` or `Alt` producing printable text) commits characters (`@`, `€`, `{`, `}`, `[`, `]`, `\`, `|`, `~`), and dead keys (`Key::Dead(_)`) can still match dead-key shortcuts (e.g., ``Ctrl+` ``) when modifiers are held.
2. **Fix `fret-host` touch delta & input-frame layout sync**:
   - Track per-`Touch` last position in `fret-host` so `TouchPhase::Moved` emits real non-zero `delta` (fixing touch `DragNumber` scrubbing!).
   - Refresh dirty layout before hit-testing in `fret-host` when `Resized`/`ScaleFactorChanged`/widget mutations invalidated bounds since the last frame so rapid input events never hit stale geometry.
3. **Tests**: `Ctrl+Shift+Z` matches `Keymap` lowercase `"z"` + `SHIFT`; non-Latin logical key with Latin physical key triggers `Primary+C`/`V`/`A`/`Z`; Windows/Linux `AltGr` commits `@`/`€`; touch move emits exact delta and scrubs `DragNumber`; `Resized` followed immediately by `PointerDown` hits updated layout bounds.

---

## Part 5: Cascading Popups, Non-Modal Popovers, Live Anchoring, Native Overflow Popups & Tooltips (`fret-core` + `fret-widgets` + `fret-host`)

1. **Full `LayerStack` overlay routing**:
   - Distinguish modal/blocking `LayerKind::Modal` and `Menu` from true non-modal `LayerKind::Popover` (no full-screen click shield; optional `light_dismiss`).
   - Support **cascading submenus** (`parent_layer` link): pointer hover/click over an ancestor menu in the same menu group passes through instead of hitting a full-screen shield, with safe-triangle/group dismissal (1 click outside closes the entire cascading stack!).
   - Support configurable `click_through_dismiss: bool` (dismiss popup AND route click to target underneath in one click), wheel-outside-dismiss, and automatic `light_dismiss` closure on `WindowFocus(false)`.
2. **Live `Layer.anchor` tracking & native borderless overflow popups**:
   - Upgrade `compute_placement` with 2-axis `Flip` / `Slide` / `Resize` + cross-axis alignment (`Start | Center | End`) + viewport margin, using real measured popup bounds (not heuristic row-count estimates!) and re-computing automatically whenever the anchor scrolls, moves, or the viewport resizes.
   - Add a native borderless popup surface seam in `fret-host` so popups/dropdowns opened inside small floating tool/inspector windows can overflow beyond the tool window's bounds onto the monitor's `WorkingArea`.
3. **First-class headless `Tooltip` subsystem**:
   - Add a headless tooltip manager (in `fret-core::behaviors::tooltip` + optional widget helper) with configurable hover dwell timer (e.g., 450ms), `5px` jitter guard, instant warm-transfer between adjacent tooltips, pointer-passthrough layer kind (`LayerKind::Tooltip`), viewport-clamped anchor positioning, and immediate cancel on pointer press, wheel, key press, or Escape.
4. **Tests**: 3-deep cascading submenu lets pointer move back to parent menu and closes all 3 layers in 1 outside click; non-modal popover allows background clicks; `click_through_dismiss` activates a sibling button on the dismissing click; `WindowFocus(false)` closes `light_dismiss` menus; scrolled anchor repositions its open popover; tooltip respects dwell delay, jitter, and press/Escape cancellation without stealing `:hover` from its trigger.

---

## Verification Gates

Run all standard workspace, `vello`, `complex-scripts`, `clippy`, `rustdoc`, `wasm32`, `kits`, `benches/fret-bench`, and `python3 tools/check_boundaries.py` gates, then mark `W7` `[DONE]` in `docs/development-plan.md`.
