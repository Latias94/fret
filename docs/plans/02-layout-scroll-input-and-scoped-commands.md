# Plan 02: Full Taffy Layout, Scroll Ergonomics, Multi-Modal Input & Scoped Command Context

- **Priority**: P0 (Foundation Spine 2/4 — Serial, after Plan 01)
- **Status**: Ready
- **Owning ADRs**: [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0014](../adr/0014-declarative-cascade-color-algebra-rendering-and-scoped-context.md)
- **Crates**: `fret-core` (`layout/`, `input/`, `behaviors/`, `tree/`), `fret-data` (`schema.rs`, `patch/`), `fret-host` (`session/`)

---

## 1. Layout, `ClipReveal`, Sticky Positioning & Scroll Ergonomics (`fret-core::layout`, `fret-data`)
1. **Full Taffy Grid & Flex + Composite Length Math**:
   - Expose `flex-basis`, `grid-column`, `grid-row`, `grid-auto-flow`, `grid-auto-rows`, `grid-auto-columns`, `repeat(auto-fill | auto-fit, ...)`, `justify-items`, `justify-self`, `align-content`, `Length::{MinContent, MaxContent}`, `"16 / 9"` `aspect-ratio` parsing, and `inset-x` / `inset-y` shorthands.
   - Store cold grid/placement fields in `SparseSecondaryMap` to keep dense `LayoutStyle` compact (`authored_tree_heap <= 8.35 MB`).
   - Support Taffy composite lengths: `calc(...)`, `min(...)`, `max(...)`, `clamp(...)` resolved cleanly through Taffy's length/calc facilities without custom layout solvers.
2. **Smooth Collapsible Layout (`ClipReveal`) & 1-Pass Cycle-Safe `$self.*`**:
   - Add sparse `reveal_height: Option<f32>` / `reveal_width: Option<f32>` (`0.0..=1.0`, `.fret`: `reveal-height`, `reveal-width`) that clamps the node's layout box against its measured content extent and clips overflow without squashing child geometry.
   - Expose 1-pass cycle-safe read-only `$self.width`, `$self.height`, `$self.content-height`, `$self.content-width` metrics from the previous/settled layout pass (guarded against oscillation cycles).
3. **`Position::Sticky`**:
   - Add `Position::Sticky` (`position "sticky"`) evaluated in a sparse post-layout offset pass against the nearest scroll ancestor's viewport and the sticky node's containing block, applied identically in paint, `SpatialCache`, hit-testing, and accessibility.
4. **Scroll Gutters, `overflow-anchor`, `Viewport::stretch_shrink` & Resize Notifications**:
   - Add `ScrollMode::{Auto, Always, Never, Reserve}` (`Reserve` reserves permanent scrollbar gutter space to prevent layout shift when overflow toggles).
   - Add `overflow-anchor` (`auto | none`) to preserve visual anchor position when items are prepended above the viewport (essential for logs/feeds).
   - Add `Viewport::stretch_shrink` factor and opt-in `UiTree::set_resize_observer(id, bool)` + `UiTree::drain_resized_nodes() -> Vec<(NodeId, Rect)>` (zero cost when unsubscribed).

## 2. Passive Scroll Passthrough, Generalized Hover Corridors & Drag-Edge Auto-Scroll (`fret-core::input`)
1. **Passive Scroll Passthrough Fix (`crates/fret-core/src/input/pointer.rs:600-606`)**:
   - Do **not** let `PointerFilter::Stop` truncate the ancestor hit path for `PointerPhase::Wheel` or `PointerPhase::TrackpadScroll`!
   - A `Stop` node stops pointer clicks/presses and non-scroll bubbling, while wheel/trackpad events continue bubbling to enclosing scroll containers unless the node itself scrolls, registers a wheel handler, sets `overscroll-behavior: contain`, or explicitly stops scroll (`stop_scroll`).
   - Verify both discrete `Wheel` and phased `TrackpadScroll` over interactive buttons/cards inside a `ScrollView` and inside disabled subtrees.
2. **One-Axis Wheel Delta Folding**:
   - When a discrete vertical wheel delta arrives at a horizontal-only scroll container (with no vertical scroller claiming it), fold `delta.y` onto the horizontal axis cleanly; ensure Shift+trackpad residual X checks don't stall horizontal scrolling.
3. **Generalized `SafeCorridor` (`crates/fret-core/src/input/submenu.rs`)**:
   - Decouple triangle hover-corridor tracking from nested `LayerKind::Menu` so `HoverCard`, interactive `Tooltip`, `Popover`, and root `Menu` share one reusable `SafeCorridor` mechanism (exit apex, `±8px` target pad, jitter tolerance, `300ms` caller-clocked rest timeout).
4. **Generalized Drag-Edge Auto-Scrolling & Capture Transfer**:
   - Provide reusable edge auto-scrolling when an active drag or pointer selection approaches the bounds of any scrollable ancestor (driven by caller `dt`).
   - Add `UiTree::transfer_pointer_capture(pointer, new_target)` for seamless drag/popup handoffs without dropping capture or leaking a spurious release.

## 3. Multi-Modal Input Completeness (`fret-core::input`, `fret-host::session`)
1. **Touchpad Gestures**:
   - Add `InputEvent::Pinch { pointer, position, delta, phase }`, `InputEvent::Rotate { pointer, position, delta, phase }`, and `InputEvent::DoubleTap { pointer, position }` in `fret-core`, and wire `winit` `PinchGesture` / `RotationGesture` / `DoubleTapGesture` in `crates/fret-host/src/session/driver/input.rs` (replacing the silent `_ => {}` drop).
2. **Complete `KeyCode`, `Modifiers` & Analog Gamepad / 8-Way Spatial Nav**:
   - Add `KeyCode::{Numpad0..Numpad9, NumpadAdd, NumpadSubtract, NumpadMultiply, NumpadDivide, NumpadDecimal, NumpadEnter, Insert, PrintScreen, MediaPlayPause, MediaStop, MediaNext, MediaPrev, VolumeUp, VolumeDown, VolumeMute, GamepadSouth, GamepadEast, GamepadWest, GamepadNorth, GamepadL1, GamepadR1, GamepadL2, GamepadR2, GamepadStart, GamepadSelect, GamepadL3, GamepadR3}` and map them in `fret-host/src/session/key.rs` and `.fret` `keymap`.
   - Add `Modifiers::{caps_lock: bool, num_lock: bool}` (wired from OS modifiers in `fret-host`).
   - Add analog gamepad stick/trigger axis events (`InputEvent::GamepadAxis`) and 8-way/radial/balloon directional spatial navigation scoring in `SpatialNav` (keeping exact explicit `nav-*` overrides first).
3. **4-Way `FocusMode` & `FocusScope` Extensions**:
   - Replace binary `focusable: bool` with 2-bit `FocusMode::{None, Click, All, Accessibility}` inside `NodeBits` (zero per-node memory growth; `.fret` accepts `focus-mode "none | click | all | accessibility"` alongside `focusable` shorthand).
   - Extend `FocusScope` with `return_focus: Option<NodeId>` and `trap_pointer: bool`.
4. **Hostless Clipboard Edit Intents, `LockOwner` & Complete `CursorIcon`**:
   - Move `Cmd/Ctrl+C/X/V` clipboard shortcut intent handling out of `crates/fret-host/src/session/input.rs:279-309` into hostless `fret-core::input` (emitting hostless clipboard intent / delegating OS clipboard I/O to host so embedded 3D engines & WASM get standard text clipboard shortcuts cleanly!).
   - Move pure-data `LockOwner` enum from `fret-host/src/session/window.rs` into `fret-core::input` (re-exporting in `fret-host`).
   - Complete `CursorIcon` enum (adding `None` for hidden cursor, `Wait`, `Progress`, `Help`, `Cell`, `ZoomIn`, `ZoomOut`, `Alias`, `Copy`, `NoDrop`, `ContextMenu`, `AllScroll`, diagonal resize variants) and wire to `winit` in `fret-host`.

## 4. Scoped Command Context & Routing (All 5 [ADR-0014](../adr/0014-declarative-cascade-color-algebra-rendering-and-scoped-context.md) Invariants)
Implement cleanly in `crates/fret-core/src/input/{commands.rs, keymap.rs, keyboard.rs}`:
1. **Sparse Keyed Context Slots**:
   - Add `ContextKeyId` / `ContextKey` and sparse `context_slots: SparseSecondaryMap<NodeId, SmallVec<[(ContextKey, ContextSlotValue); 2]>>` where `ContextSlotValue` distinguishes `Value(UiValue)` vs `Mask` (explicit blocking of ancestor/fallback inheritance for that key).
   - Retain a clean convenience accessor for legacy single-entity usage or migrate callers cleanly to named keys (e.g. `"entity"`, `"document"`, `"target"`, `"pane"`, `"field"`).
   - Per-key nearest-eligible-provider resolution along a single route; overlays/popups use their captured opening opener context rather than conflating layer-root event truncation with authored-parent lookup.
2. **One Route Per Invocation & `HoverThenFocus` Arbitration**:
   - Add `KeyRoutePolicy::{Focus, HoverThenFocus}` on `KeyBinding` (default `Focus`).
   - For `HoverThenFocus`: evaluate the active surface's eligible pointer hit using the **re-validated last pointer position** (even if keyboard modality cleared visual `:hover`).
   - Fall back to the focus route **only when no binding matches on the hover route**. If a command matches on the hover route and evaluates as `Disabled`, return/preserve that disabled outcome instead of silently falling through to mutate a different document under focus! Never move keyboard focus.
3. **Authorized, Ordered, Lifetime-Bounded Fallback Layers**:
   - Allow the host to attach/pass ordered fallback context layers (`ContextFallback`) for detached utility windows; only unmasked missing keys fall back in declared order.
   - Verify cross-key consistency and invalidate snapshots immediately on window close, mount unload, virtual row recycle (generation/semantic-identity check), or host target removal.
4. **Editing/Modal Precedence & Multi-Stroke Chord Locking**:
   - Ensure IME preedit, active text editing, modal `block_shortcuts`, unfocused windows, and active captures gate routing; lock multi-stroke chords (`PendingChord.context`) to the first stroke's snapshot and cancel if that scope becomes invalid.
5. **Structured `CommandAvailability` & `UndoPolicy` + Zero-Side-Effect Pre-Execution Re-Validation**:
   - Upgrade enablement to `CommandAvailability::{Enabled, Disabled { reason: Option<SmolStr> }, Hidden}` (with ergonomic helper for bool predicates) plus `UndoPolicy::{None, Push, Grouped { key: SmolStr, window_ms: u32 }}` metadata on `CommandDescriptor`.
   - Re-validate snapshot liveness, permissions, and target `Interaction::Restore` **before** closing any overlay, moving focus, or emitting `UiAction`, guaranteeing failed executions have zero side effects and valid executions publish once.

## Acceptance Criteria
- Unit tests for Taffy `grid-column`/`row`/`auto-fit`/`flex-basis`/`min-content`/`calc()`/`clamp()`, `ClipReveal` zero-child-squash layout + 1-pass `$self.*`, `Position::Sticky` paint + hit parity, `ScrollMode::Reserve`, `overflow-anchor`, and `drain_resized_nodes`.
- Regression tests for passive `PointerFilter::Stop` child inside a `ScrollView` passing both `Wheel` and `TrackpadScroll` to the enclosing scroller, one-axis wheel folding, generalized `SafeCorridor` on non-menu `Popover`/`HoverCard`, drag-edge auto-scroll, and `transfer_pointer_capture`.
- Unit tests for `Pinch`/`Rotate`/`DoubleTap`, `Numpad*`/`Gamepad*`/`CapsLock`, analog 8-way `SpatialNav`, 4-way `FocusMode`, hostless clipboard intents, and full `CursorIcon`.
- Comprehensive `commands.rs` test suite verifying all 5 ADR-0014 invariants: keyed slots without shadowing, explicit `Mask` blocking fallback, `HoverThenFocus` disabled-result preservation (never mutating focused document B when hovered document A's command is disabled!), keyboard-cleared-`:hover` re-validated pointer picking, popup opener context, detached utility window fallback, chord snapshot invalidation, and zero-side-effect pre-execution failure when `Interaction::Restore` fails.
- All 4 mandatory checks + `authored_tree_heap <= 8.35 MB` + `wasm32-unknown-unknown` green.
