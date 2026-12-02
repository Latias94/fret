# ADR-0007: Unified Input Routing, Multi-Device Focus, Keymaps & Drag-and-Drop

- **Status**: Extended by [ADR-0014](./0014-declarative-cascade-color-algebra-rendering-and-scoped-context.md) (passive scroll passthrough, hostless input & keyed scoped command context)
- **Date**: 2026-11-28
- **References**: `repo-ref/RmlUi/Source/Core/{Context.cpp,EventDispatcher.cpp,ElementDocument.cpp}`, `repo-ref/bevy/crates/{bevy_picking,bevy_input_focus}`, `repo-ref/godot/scene/gui/{control.cpp,control.h}`, `repo-ref/zed/crates/gpui/src/{keymap.rs,key_dispatch.rs,window.rs}`, `repo-ref/vercel-ui/packages/core/src/foundation/`, `repo-ref/dockspace/crates/dockspace/src/`

## Context

In-game HUDs, 3D diegetic panels, and multi-viewport GPU editors (`nara` + `dockspace`) all fail painfully when hit-testing, 3D click pass-through, pointer capture, gamepad spatial focus, keyboard shortcuts, and drag-and-drop are bolted on ad hoc. Fret needs one compact, closure-free, host-neutral input routing contract in `fret-core` that supports mouse, touch, keyboard, gamepad, and 3D rays seamlessly.

## Decision

### 1. Hit-Testing, `PointerFilter` & 3D Pass-Through (`InputResponse`)
- **`NodeStyle::pointer_filter: PointerFilter`** (4 variants: `Pass`, `Stop`, `IgnoreSelf`, `IgnoreTree`):
  - `Pass` (default): Node and descendants hit-test; primary presses consume hits while unhandled non-primary presses and wheel events pass through to enclosing scroll containers or the 3D scene.
  - `Stop`: Node stops pointer activation without truncating wheel/trackpad scroll bubbling unless the node handles scroll itself or explicitly opts into scroll stopping ([ADR-0014](./0014-declarative-cascade-color-algebra-rendering-and-scoped-context.md)).
  - `IgnoreSelf`: Node's own rect is transparent to hits while children still hit-test (essential for full-screen HUD overlays passing empty-space clicks through to the 3D scene).
  - `IgnoreTree`: O(1) subtree skip (essential for drag previews, VFX overlays, exiting animations).
- **Single Visual/Hit Order + Unclipped Overflow + Transforms**:
  - Hit-testing follows reverse paint order across `LayerStack`: **Persistent layers (toasts)** → **Active overlays/modals (top-to-bottom)** → **Main root tree**.
  - A parent skips child descent ONLY if it clips (`clip_children || overflow != Overflow::Visible`) AND the point lies outside its rect; unclipped containers always test children first (supporting floating badges/popups).
  - Transforms and authored polygon clips are sparse. Use the affine fast path until an ancestor introduces depth or perspective. Then compose the 4×4 transforms and invert the resulting 2D homography for picking. Test each clip in its own local plane.
- **`UiTree::dispatch(&mut self, root: NodeId, event: InputEvent, options: DispatchOptions<'_>) -> InputResponse`**:
  - Pointer positions and deltas use `[f32; 2]`. `InputResponse` reports `consumed`, `accepts_text`, `target`, `viewport_hit`, and `pointer_lock`. `UiTree::cursor_icon(pointer)` is the authoritative cursor after dispatch and controller updates.
  - **`InputEvent::PointerLeave { id: PointerId }`**: cleanly clears hover chains when a pointer exits a window or a 3D ray leaves a `WorldSpace3D` panel without faking off-screen coordinates.
  - Non-touch pointers retain their last surface-local positions until leave or cancel. Geometry and
    layer changes queue reconciliation at those positions. Layout or dispatch publishes the
    result, or the caller can explicitly reconcile before reading the cursor. `pointer-enter`
    and `pointer-leave` actions fire without synthesizing pointer movement or clicks.
  - **On-demand scheduling queries**: `UiTree::has_dirty_visuals(&self) -> bool` and `UiTree::has_active_animations(&self) -> bool` let standalone desktop/WebGPU/mobile hosts sleep cleanly at 0% GPU when idle.
  - A composite press marks its activation chain `:active`. Release over a different child of the same activation owner still clicks. Secondary press cancels drags and cancellable captures. Drag and scrub travel defaults to 4 logical pixels for mouse and 8 for touch.
  - **Capture-release non-leakage**: On `PointerUp`, compute `consumed = was_captured || target.is_some()` BEFORE clearing capture so releasing a UI drag never leaks a stray click into the 3D scene.
  - **Overlay occlusion**: Modal and menu shields consume outside presses and wheels. Non-modal popovers leave background input available. Persistent layers share ordinary hit-testing, and tooltips pass input through.
  - **Interactive `Viewport` handoff**: Hitting `NodeKind::Viewport { interactive: true, uv, .. }` focuses the pane and returns content-local `[x, y]` (excluding letterbox margins) so the host engine routes orbit/picking cleanly.

### 2. Zero-Closure Dispatch & `PointerCapture`
Using a reusable `ancestor_path: SmallVec<[NodeId; 16]>` (zero closures, zero heap allocs):
1. **Framework Intercept**: `LayerStack` modal shield/light-dismiss → active `DragSession` → active `PointerCapture` (bypasses hit-test!) → `Keymap` / `FocusScope` (for keyboard/gamepad).
2. **Capture phase.** `CaptureRule` walks the route from root to target and can emit actions or stop pointer, wheel, and key events. A touch scroll container can claim a pending press when travel exceeds touch slop and the scroller can move in that direction.
3. **Target phase.** Run built-in primitive interaction. Hover reconciliation tracks the visual route independently.
4. **Bubble phase.** Walk toward the root for focus acquisition, scroll, and actions until handled, stopped by `stop-propagation`, or reaching a layer boundary.

Hit-testing respects each corner radius. `NodeStyle::hit_slop` expands the local hit shape inside ancestor clips. It resolves percentages against the corresponding box dimension and leaves layout, paint, and visual inspection bounds unchanged. `hit_test_with` and `DispatchOptions::hit_filter` borrow a caller predicate that receives the original node-local coordinates. The dispatch can also borrow `DispatchOptions::drop_allowed` to veto a drop independently. Hosts supplying custom shapes can refresh them with `reconcile_pointer_hover_with_hit_filter` after geometry changes.
`UiTree::sprite_point_to_uv` and `viewport_point_to_uv` turn those coordinates into sampled UVs. A host can test them against an `AlphaHitMask`, a one-bit-per-texel thresholded copy of source alpha, without retaining the source pixels in the tree.

`NodeEligibility` defines local rules for visibility, geometric picking, focus, and semantics.
`UiTree::can_interact_in(root, id, intent)` adds routed reachability, ancestor availability,
modal and focus scopes, and read-only restrictions for edits. An open menu can allow semantic
activation of its own anchor to close it. Lifecycle transitions retire scoped input state together
so a stale release or IME event cannot act on the next target.
- **Multi-Touch & `PointerCapture`**:
  - `PointerId::{Mouse, Touch(u64), Pen(u64), Ray(u32)}` + `SmallVec<[PointerCapture; 4]>` and `pointer_hovers` stored directly on `UiTree`.
  - `PointerMove` carries both `(x, y)` and relative `delta: [f32; 2]` (enabling pointer-locked infinite `DragNumber` scrubbing and 3D viewport orbit).
  - After core dispatch, a controller can acquire explicit capture on the same `PointerDown`. The active explicit capture retains ownership against other node targets until release or cancellation. The host applies the final pointer lock request after controllers run.
  - An edit gesture uses `capture_edit_pointer`. Becoming read-only cancels that capture and consumes the matching late release without disturbing ordinary navigation or scene captures.
  - Auto-release captures on `PointerUp`, `PointerCancel`, `WindowBlur`, `Escape` (emitting `EditPhase::Cancel` if `cancel_on_escape`), and `UiTree::remove_subtree`.

### 3. Seamless Multi-Device Modality, `FocusScope` & `SpatialNav`
- `Navigate`, `Confirm`, and `Cancel` carry a `SeatId`. Each seat keeps its own focus, history, and active device. `SeatId::PRIMARY` uses inline state and owns native keyboard, pointer, IME, and accessibility focus. `set_focus_for_seat` can initialize focus inside each player's panel. Focus scopes and overlay return targets are resolved per seat. A node's `:focus` and `:focus-visible` reflect all seats currently focused there.
- **`ActiveInputDevice::{Mouse, Touch, Keyboard, Gamepad, Ray3D}`** + `focus_visible: bool` + `FocusCause::{Pointer, Navigated, Programmatic, Restored}`:
  - Switch to `Mouse` only on pointer press or pointer motion > `4.0 px` logical deadzone (prevents desk bumps from flickering console `[A]` prompts back to `[E]`); modifier-only keys never flip modality.
  - Mirror active device into `DataStore` path `"ui.input.device"` (`PathOrigin::Token`) so `.fret` HUDs reactively swap button prompts.
  - Switching to `Keyboard`/`Gamepad` sets `focus_visible = true` and suppresses stale `:hover`.
- **`FocusScope` & `FocusRecovery`**:
  - Sparse `FocusScope` records retain modal traps, optional tab order, and remembered focus alongside the `LayerStack`.
  - A roving scope contributes its active member to sequential navigation. It tracks that member per seat and falls back to the first eligible member when the active one becomes unavailable.
  - Deterministic recovery on `remove_subtree` / `Display::None` / `DISABLED`: explicit recovery target → nearest live focusable node to `last_focus_rect` inside the active `FocusScope` → `focus_history` → `None`.
- **Scoped `SpatialNav`**:
  - Sparse `nav_links: SecondaryMap<NodeId, NavNeighbors { up, down, left, right }>` (`NavTarget::{Auto, Block, Node(NodeId), Key(SmolStr)}`).
  - Resolution: explicit override first (`Block` halts fallback; chain up to depth 4 through disabled nodes) → strictly scoped to active `FocusScope` / trapping `LayerStack` (searching enclosing `ScrollView` first before widening) → geometric edge-distance + perpendicular band-overlap projection + reveal through each enclosing scroller. Candidates clipped by unrelated viewports are skipped. Focused interactive viewports retain focus during directional navigation.

### 4. Pure-Data Context `Keymap`, Typed `DragSession` & Separate `UiCue` Queue
- **`Keymap` (~250–350 LOC, zero `Box<dyn Action>`)**:
  - Sparse context tags and serializable `KeyBinding` with a nonempty `KeyChord`. A chord may contain several strokes and use the host's runtime primary modifier.
  - Logical character bindings compare case-insensitively. Use `KeyStroke::physical` for a USB HID key position and `Modifiers::PRIMARY` for Command on macOS or Control on Windows and Linux.
  - Native keyboard routing offers AltGr text to the editor and preserves modified dead keys for shortcuts. Native touch moves carry per-contact logical deltas. The host resolves pending layout before picking.
  - Automatically bypassed during active IME preedit (`marked_range.is_some()`), suppressed below modal `block_shortcuts` layers, and gated during `TextEditState::is_editing` for unmodified keys; scored by `(layer, context_depth, registration_index)`.
  - A retained `ControlKeys` declaration lets a focused controller claim individual navigation and command keys after the keymap. Text editing and input capture retain priority, and Tab remains in the core focus traversal.
- **Host-Neutral Transfer Drag-and-Drop (`DragSession`, M4/M5)**:
  - `DragPayload` carries a kind, ordered entity handles, an optional label, and a `Move`, `Copy`, or `Link` effect. Ctrl or Alt requests `Copy` and both request `Link`. The host can override the effect for the active session. Sparse drop targets resolve `DropZone::{Inside, Before, After}`. A `DragPreview` can paint a live source subtree through a pointer-transparent preview layer.
  - Detachable via `take_drag_session` / `resume_drag_session` so `fret-host` can hand an active drag seamlessly across `dockspace` tear-out OS windows.
  - The source tree keeps the drag's lifetime. Removing its source or resetting an incompatible reused source invalidates the transferred session and suppresses its pending drop.
  - Accepted drops emit `DragDrop` on the target surface and `DragEnd` on the source surface. Rejected or abandoned drags emit `DragCancel` on the source surface. A transferred subtree preview falls back to the payload preview while the source tree is unavailable in the receiver.
- **OS file drag-and-drop.** A `DropTarget` accepts file paths by including `DragKindId::EXTERNAL_FILES`. `ExternalFileHover` updates `:drag-over` at the local coordinates and `ExternalFileLeave` clears it. `ExternalFileDrop` picks the current eligible target and queues one `UiAction::ExternalFileDrop` with the complete path list. The application owns file IO. The desktop host groups winit notifications at the event batch boundary and converts the sampled client coordinates using the surface scale and zoom.
  Winit 0.30 supplies native file drag notifications on macOS, Windows, and X11. An embedding host can also translate platform file drag events directly into the hostless input API.
- **Hostless Audio & Haptic Cues (`UiCue`)**:
  - Cues are opt-in through `UiTree::set_cue_capacity`. `UiTree::drain_cues()` publishes the bounded queue separately from editing and Undo. Its `seat: SeatId` identifies the controller that caused a focus, activation, boundary, or other cue. `.fret` style and element `cue-*` rules configure sound and haptics. Controllers handling their own interactions pass the event's seat to `emit_cue`.

### 5. Anchored Layers and Tooltips

- Link cascading menus with `Layer::parent_layer`. Pointer routing can reach the ancestor menus in a group, and the hover corridor from a trigger to the near submenu edge preserves the trigger during diagonal movement. Escape, backdrop press or wheel, and window blur have independent dismissal policies. Backdrop and blur close the group and recover focus. `click_through_dismiss` routes the same press to the newly exposed target.
- A trapping layer can nominate an `initial_focus` descendant. An empty modal focuses its container and keeps sequential navigation inside the dialog until dismissal.
- `Layer::placement` measures the popup with Taffy outside the anchor's layout flow. Both axes support flip, slide, and resize, with a viewport margin and cross-axis alignment. The resulting offset follows anchor movement after scroll, transforms, and layout, and is shared by painting, hit-testing, and accessibility.
- `UiTree::set_tooltip` registers retained content for a hover trigger. `tick_tooltips` advances dwell for the specified surface using a caller-provided clock. Warm transfer shows the next tooltip immediately on that surface. Pointer press, wheel, key press, or blur clears only that surface's tooltip. Native hosts can use the animation scheduling hook to advance pending dwell.
- `fret-host` accepts a `NativePopup` with a distinct content surface and an owner anchor. It uses the anchor monitor's desktop working area and retires the popup when the owner surface or anchor goes away. Native positioning needs global window coordinates. Compositors such as Wayland can use the in-tree popup path when those coordinates are unavailable.

## Consequences

- One unified, zero-allocation input pipeline serves 2D HUD click-through, 3D diegetic rays, gamepad menus, `DragNumber` scrubbing, editor shortcuts, and cross-window `dockspace` drag-and-drop.
