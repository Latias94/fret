# ADR-0007: Unified Input Routing, Multi-Device Focus, Keymaps & Drag-and-Drop

- **Status**: Accepted
- **Date**: 2026-11-28
- **References**: `repo-ref/RmlUi/Source/Core/{Context.cpp,EventDispatcher.cpp,ElementDocument.cpp}`, `repo-ref/bevy/crates/{bevy_picking,bevy_input_focus}`, `repo-ref/godot/scene/gui/{control.cpp,control.h}`, `repo-ref/zed/crates/gpui/src/{keymap.rs,key_dispatch.rs,window.rs}`, `repo-ref/vercel-ui/packages/core/src/foundation/`

## Context

In-game HUDs, 3D diegetic panels, desktop apps, and multi-viewport GPU editors fail when hit-testing, 3D click pass-through, scroll bubbling, pointer capture, gamepad spatial focus, keyboard shortcuts, and drag-and-drop are bolted on ad hoc. Fret needs one compact, closure-free, host-neutral input routing contract in `fret-core` across mouse, touch, pen, keyboard, gamepad, and 3D rays.

## Decision

### 1. Hit-Testing, `PointerFilter`, Passive Scroll Bubbling & 3D Pass-Through
- **`NodeStyle::pointer_filter: PointerFilter`** (`Pass`, `Stop`, `IgnoreSelf`, `IgnoreTree`):
  - `Pass` (default): Node and descendants hit-test; primary presses consume hits while unhandled non-primary presses and wheel/trackpad events pass through to enclosing scroll containers or the 3D scene.
  - `Stop`: Stops pointer activation and non-scroll bubbling without truncating wheel/trackpad scroll propagation to enclosing scroll containers unless the node scrolls, handles wheel input, sets `overscroll-behavior: contain`, or explicitly stops scroll.
  - `IgnoreSelf`: Node's own rect is transparent to hits while children still hit-test (full-screen HUD overlays passing empty clicks to the 3D scene).
  - `IgnoreTree`: O(1) subtree skip (drag previews, VFX overlays, exiting animations).
- **Per-axis scroll consumption**: A scroll container consumes only the scroll axis and delta it can apply (folding discrete single-axis wheel deltas onto horizontal-only scrollers when appropriate); `OverscrollBehavior::Contain` traps residual scroll cleanly.
- **Press-time 2D/3D ownership**: Resolve each fresh press against the HUD, eligible 3D world-space panels, and the nearest scene occluder, retaining that owner through release or cancellation. Active 3D captures project rays onto the panel's infinite plane until release, parallel ray, window blur, or surface destruction.
- **Single visual/hit order & transforms**: Hit-testing runs in reverse paint order (`Persistent` -> `Overlays/Modals` top-to-bottom -> `Main root`), sharing exact rounded-corner, convex-polygon, and 2.5D homography projection with paint. Unclipped containers always test children first; `hit_slop` expands local hit bounds inside ancestor clips without altering layout or paint. `sprite_point_to_uv` / `viewport_point_to_uv` + 1-bit `AlphaHitMask` enable cutout picking without retaining source pixels.
- **Modal & overlay occlusion**: Modal and menu shields consume outside presses and wheels. Active modals consume the initiating gesture through release even when a non-modal popover sits above them; backdrop dismissal triggers only on primary press/tap (never wheel) and has zero closing side effects until accepted. Non-modal popovers leave background input available; tooltips pass input through.
- **Capture-release non-leakage & interactive viewports**: Compute `consumed = was_captured || target.is_some()` before clearing capture on `PointerUp`. Hitting `NodeKind::Viewport { interactive: true, .. }` focuses the pane and returns content-local coordinates excluding letterbox margins.

### 2. Zero-Closure Dispatch, `PointerCapture` & Core vs Host Boundaries
Using a reusable `ancestor_path: SmallVec<[NodeId; 16]>` (zero closures, zero heap allocs):
1. **Framework Intercept**: `LayerStack` modal shield/light-dismiss -> active `DragSession` -> active `PointerCapture` (bypasses hit-test) -> `Keymap` / `FocusScope` (keyboard/gamepad).
2. **Capture phase**: `CaptureRule` walks root-to-target and can claim touch scrolling once travel exceeds touch slop.
3. **Target & Bubble phases**: Run primitive interaction and bubble focus, scroll, and actions until handled, stopped by `stop-propagation`, or hitting a layer boundary.
- **Core interaction ownership vs host OS I/O**:
  - `fret-core` owns pointer capture (`PointerId::{Mouse, Touch, Pen, Ray}`), edit-capture cancellation on `READ_ONLY`/`Escape`/`WindowBlur`/`remove_subtree`, clipboard edit intents, and pointer-lock intent requests.
  - The host/engine owns OS clipboard I/O and OS pointer-lock arbitration across engine camera/FPS modes and Fret widgets ([ADR-0009](./0009-extension-boundaries-testing-macros-and-ecosystem.md)).
- `NodeEligibility` and `UiTree::can_interact_in` unify visibility, picking, focus, modal scope, and read-only eligibility; lifecycle transitions retire scoped state atomically so stale releases or IME events never act on the next target.

### 3. Seamless Multi-Device Modality, `FocusMode`, `FocusScope` & `SpatialNav`
- `Navigate`, `Confirm`, and `Cancel` carry a `SeatId`, giving each seat independent focus, history, and active device (`SeatId::PRIMARY` owns native keyboard, pointer, IME, and accessibility focus).
- `ActiveInputDevice::{Mouse, Touch, Keyboard, Gamepad, Ray3D}` mirrors into `"ui.input.device"` (`PathOrigin::Token`); mouse switches modality only on press or motion `> 4.0 px` deadzone; modifier-only keys never flip modality; keyboard/gamepad activates `focus_visible` and suppresses stale visual `:hover`.
- `FocusMode` distinguishes non-focusable, click-focusable, full focus traversal, and accessibility-only targets.
- Sparse `FocusScope` records retain modal traps, roving members, optional tab order, `return_focus`, and deterministic `FocusRecovery` (explicit target -> nearest live focusable node to `last_focus_rect` inside scope -> `focus_history` -> `None`).
- Scoped `SpatialNav` resolves explicit neighbor links (`Auto | Block | Node | Key`, chaining up to depth 4 across disabled nodes) before directional geometric/radial scoring strictly inside the active scope and scrolling the target into view.

### 4. Pure-Data `Keymap`, Typed `DragSession` & Separate `UiCue` Queue
- **`Keymap`**: Sparse context tags and serializable multi-stroke `KeyChord` bindings using host-configured `Modifiers::PRIMARY` (never compile-time OS cfg). Bypassed during active IME preedit, gated below modal `block_shortcuts` layers, and respecting `TextEditState::is_editing`. Command context capture and hover/focus arbitration are governed by [ADR-0014](./0014-declarative-cascade-color-algebra-rendering-and-scoped-context.md).
- **Host-neutral `DragSession`**: Carries typed `DragPayload` (`Move | Copy | Link`), sparse `DropZone::{Inside, Before, After}`, live subtree preview, and `take_drag_session` / `resume_drag_session` handoff across floating/docking OS windows. Source removal or incompatible reuse invalidates transferred sessions. External OS file drops map into `ExternalFileHover` / `ExternalFileLeave` / `ExternalFileDrop` while the host owns all file I/O.
- **Hostless `UiCue`**: Opt-in bounded audio/haptic queue (`UiTree::drain_cues()`) carrying `SeatId`, strictly isolated from document editing and Undo.

### 5. Anchored Layers & Hover Corridors
- Cascading menus, popovers, tooltips, and hover cards share generalized hover `SafeCorridor` geometry, independent dismissal policies (`Escape`, backdrop, blur, `click_through_dismiss`), anchor placement (`flip`, `slide`, `resize`, `side`, `align`, arrow offset, available size), and caller-clocked tooltip dwell/warm transfer. Native desktop hosts may host popups in OS child surfaces where global window coordinates exist and fall back cleanly to in-tree popups otherwise.

## Consequences

- One unified, zero-allocation input pipeline handles 2D HUD click-through, passive scroll bubbling, 3D diegetic rays, multi-seat gamepad menus, numeric scrubbing, scoped shortcuts, and cross-window drag-and-drop.
