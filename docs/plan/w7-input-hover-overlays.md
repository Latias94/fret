# Plan `W7`: Production Input Physics, Stationary Hover Pass, International Keyboard, OS File DnD, Multi-Seat & Full Overlay / Tooltip Stack

- **Status**: `[DONE]`
- **Prerequisite**: `W7-Prep` (`[DONE]`)
- **Owning ADRs**: [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0011](../adr/0011-design-system-ui-state-and-composability.md)
- **Reference Patterns**: `repo-ref/godot` (`viewport.cpp`, `control.cpp`, `popup_menu.cpp`), `repo-ref/RmlUi` (`Context.cpp`, `Element.cpp`), `repo-ref/xilem/masonry_core` (`passes/update.rs`), `repo-ref/Avalonia` (`EventRoute.cs`, `ManagedPopupPositioner.cs`), `repo-ref/zed/crates/gpui` (`keystroke.rs`, `anchored.rs`), `repo-ref/bevy` (`bevy_window/src/event.rs`)

> [!IMPORTANT]
> Execute cleanly `Part 1 -> Part 6` on `main`, landing **one clean, independently verified commit per Part**.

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
   - `PointerPhase::Wheel`: return `consumed = true` ONLY when a `ScrollView` actually consumed non-zero scroll delta, an explicit `EventKind::Wheel` listener/capture handled it, or a blocking overlay shield intercepted it (scrolling over passive HUD text or a `ScrollView` at its scroll limit returns `consumed = false` so 3D camera zoom works!).
   - Non-primary `PointerDown` (`Secondary`/`Middle`) over passive `Box`/`Text` with no listener/context-menu/shield returns `consumed = false`, and non-primary clicks do NOT steal keyboard focus.
   - Allow `.fret` root / container declaration of `pointer-events="box-none"` / `stop-propagation` (matching Godot `MOUSE_FILTER_STOP | PASS | IGNORE`) so HUD overlays never need Rust boilerplate to let gameplay clicks pass through empty layout space.
2. **Composite button `:active` & release semantics + gesture polish**:
   - Propagate `PseudoState::ACTIVE` along the pressed activation ancestor chain (not only leaf `target`), and verify click release against the shared activation owner so pressing on an icon child and releasing on a sibling label child inside the same `on-click` button reliably fires `EventKind::Click`.
   - Allow `PointerDown(Secondary)` (right-click) to cancel an in-flight `DragSession` and built-in/external `DragNumber` scrub cleanly.
   - Make drag/scrub slop configurable with separate sensible defaults for mouse (`4px`) vs touch (`8px`).
3. **3D `Viewport` & spatial focus fixes**:
   - Protect a focused `NodeKind::Viewport { interactive: true }` from losing focus on Arrow keys (`spatial_focus` must not rip focus off an active 3D viewport; only explicit `Tab`/`Escape`/unfocus or pointer click outside transfers focus), and include focused interactive viewports in `wants_keyboard(root)`.
   - Intersect spatial-nav candidate bounds with ancestor `clips_children()` rects so `spatial_focus` never jumps into scrolled-off-screen clipped items inside sibling `ScrollView`s; walk nested `ScrollView` ancestors when revealing a newly focused node.
   - Clicking empty non-focusable background canvas blurs non-text focused widgets (e.g., `TreeView`) cleanly when appropriate.
4. **Tests**: Unhandled wheel & right-click pass through HUD (`consumed == false`); composite button press-icon/release-label fires `Click` and styles `:active`; right-click cancels active drag & `DragNumber` scrub; Arrow keys inside focused `Viewport` keep focus; `spatial_focus` skips off-screen clipped rows in sibling `ScrollView`.

---

## Part 3: Data-Driven Capture / Tunnel Phase & Rounded / Custom Hit-Testing (`fret-core`)

1. **Subtree-scoped Capture / Tunnel phase (zero closures on `UiTree`)**:
   - Add a lightweight, data-driven **Capture (root -> target)** phase before Target/Bubble in `input/`:
     - Nodes can register declarative capture flags / filters (e.g., `CaptureIntercept::Pointer`, `CaptureIntercept::Key`, `CaptureIntercept::Wheel`, or delay-for-slop touch-scroll disambiguation) and emit capture-phase `UiAction`s or intercept before descendants consume the event.
     - Keep `UiTree` 100% pure SoA data (zero closures) while giving parent dock panes, pannable canvases, touch `ScrollView`s, and shortcut scopes first claim before children.
2. **Rounded-rect SDF, `hit_slop` & custom hit-test hook**:
   - Add **`NodeStyle::hit_slop: EdgeInsets`** (per [ADR-0011](../adr/0011-design-system-ui-state-and-composability.md)) expanding pointer hit bounds without affecting Taffy layout or visual paint — enabling `1px` visual / `6px` hit splitters, `6px` visual / `12px` hit scrollbars, and `24×24px` minimum hit targets on compact icons and graph ports!
   - Respect `style.corners` radii inside `hit_branch` so transparent outer corners of circular/pill buttons do not register false hits.
   - Add `UiTree::hit_test_with` / `dispatch_input_with_hit_filter` accepting an optional caller predicate `Fn(NodeId, [f32; 2]) -> bool` (local coordinates) for radial HUD menus, Bezier wires, and alpha-masked sprites.
3. **Tests**: Parent capture intercepts pointer/key before child; touch slop disambiguates scroll vs child button click; a `1px` visual divider with `hit_slop: 2.5px` hits cleanly across a `6px` band without changing layout bounds; clicking outside the corner radius of a circular `radius=50` button misses while clicking inside hits; custom hit-filter shapes a triangle/ring node accurately.

---

## Part 4: International Keyboard, `Primary` Modifier, Touch Delta & Input-Frame Sync (`fret-core` + `fret-host`)

1. **Physical key, Shift-case normalization, dead keys, `AltGr` & `Primary` modifier**:
   - Carry `physical_key: Option<PhysicalKey>` alongside logical `key: KeyCode` on `KeyEvent` and `Keymap` bindings (supporting physical-key bindings for non-Latin shortcuts & WASD fly-cam plus ASCII fallback via `key_without_modifiers()`).
   - Add `Modifiers::PRIMARY` (resolving to `Meta`/`Cmd` on macOS and `Ctrl` on Windows/Linux) and stop conflating `ctrl`/`meta`/`alt` across OSes in `text/` and `session/` (`Ctrl+A`/`Ctrl+C` no longer hijack macOS; `Win+C` no longer copies on Windows).
   - Normalize `KeyCode::Character` case in `Keymap::resolve` so `Ctrl+Shift+Z` (where `winit` reports `"Z"`) reliably matches `"z"` + `SHIFT`.
   - Fix `NativeKey::dispatch` (`session/input.rs`) so Windows/Linux `AltGr` (`Ctrl+Alt` or `Alt` producing printable text) commits characters (`@`, `€`, `{`, `}`, `[`, `]`, `\`, `|`, `~`), and dead keys (`Key::Dead(_)`) can still match dead-key shortcuts (e.g., ``Ctrl+` ``) when modifiers are held.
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

## Part 6: OS External File Drag-and-Drop & Multi-Seat Focus Foundation (`fret-core` + `fret-host`)

1. **OS external file drag-and-drop (`fret-core` + `fret-host/src/session/driver.rs`)**:
   - Add `InputEvent::ExternalFileHover { paths: Vec<PathBuf>, x: f32, y: f32 }`, `ExternalFileDrop { paths: Vec<PathBuf>, x: f32, y: f32 }`, and `ExternalFileLeave` (with target drop-zone hit-testing, hover visual feedback, and serializable `UiAction::ExternalFileDrop { target, paths }`!).
   - Wire `winit::event::WindowEvent::{HoveredFile, DroppedFile, HoveredFileCancelled}` in `fret-host/src/session/driver.rs` (accumulating multi-file drops cleanly and routing through logical surface coordinates).
2. **Multi-seat focus & gamepad input (`fret-core`)**:
   - Key `FocusState` and per-seat `ActiveInputDevice` by `SeatId(u32)` (default seat `0` keeping zero overhead for single-seat apps!) and carry `seat: SeatId` on `InputEvent::{Navigate, Confirm, Cancel}` so two gamepads in a local co-op lobby or split-screen HUD navigate simultaneously without clobbering each other's focus, `:focus-visible`, or `UiCue.seat`!
   - Expand `CueTrigger` with `{ ValueChange, Open, Close, DragStart, Drop, Boundary }` for richer game-feel audio/haptics.
3. **Tests**: External file hover highlights drop zone, leave clears highlight, drop emits `UiAction::ExternalFileDrop` with target and paths; two seats (`SeatId(0)` and `SeatId(1)`) navigate independent panels simultaneously in one `UiTree` with distinct `UiCue.seat` emissions.

---

## Verification Gates

Run all workspace, `fret-a11y`, `vello`, `complex-scripts`, `clippy`, `rustdoc`, `wasm32` (including `-p fret-a11y`), `kits`, `benches/fret-bench`, and `python3 tools/check_boundaries.py` gates, then mark `W7` `[DONE]` in `docs/development-plan.md`.
