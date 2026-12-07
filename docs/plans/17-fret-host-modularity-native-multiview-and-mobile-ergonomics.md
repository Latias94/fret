# Plan 17: `fret-host` Structural Modularity, Native OS Multiview (`dockspace`) & Mobile Ergonomics

- **Priority**: P2 (modularization track `17a` starts cleanly right after [Plan 14a-core](14-component-library-expansion-vertical-suites-catalog-and-dx.md#track-14a-core--core-mechanism-unification-gate-pre-14b14c14e) Host adapter handoff and is the sole owner of structural `session/window.rs` & `session/driver/drag.rs` decomposition; native OS multiview track `17b` executes when full desktop multiview is prioritized).
- **Status**: Planned ([execution index](README.md#plan-index-by-priority))
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-runtime.md), [ADR-0002](../adr/0002-capability-placement.md), [ADR-0018](../adr/0018-unified-input-routing.md), [ADR-0021](../adr/0021-shared-drawlist.md)
- **Crates & Paths**: `crates/fret-host`, `kits/fret-dockspace`, `examples/settings-starter`, `tools/check_boundaries.py`

---

## Goal

Eliminate `fret-host`'s structural bloat and unconditional GPU linkage, decouple its OS windowing layer behind a clean internal `PlatformWindowSeam`, wire full native OS multi-viewport docking via `dockspace` (and a dedicated `winit` fork / `dockspace_winit` native seam when ready), and harden mobile/tablet keyboard occlusion & rotation.

---

## 1. Execution Tracks

### Track `17a` — `fret-host` Structural Refactor & Truly Optional `backend-wgpu`
- **Make `backend-wgpu` an optional (default-enabled) Cargo feature** in `crates/fret-host`:
  - Compiling with `--no-default-features --features backend-cpu` must strictly drop `wgpu`, `naga`, and `fret-wgpu` from the native dependency graph (verified via `tools/check_boundaries.py` transitive graph check and empirical stripped release binary size of `examples/settings-starter`).
- **Decompose monolithic host modules, decouple accessibility, upgrade to `winit 0.31.0-beta.4`, and harden clipboard/airspace contracts**:
  - **Sole owner of host module decomposition** (do not duplicate in Plan 18c): Split `crates/fret-host/src/session/window.rs` and `crates/fret-host/src/session/driver/drag.rs` into focused cohesive modules (`presenter`, `ime`, `clipboard`, `native_drop`, `window_seam`, `multiview_driver`) separated behind an explicit internal `PlatformWindowSeam` trait — normalizing device/source/sequence IDs, coordinates, phases, injected time, IME handoff, cursor/grab, and redraw/deadline requests (serialized cleanly with `14-motion` native redraw integration) so future windowing backend swaps or a custom `winit` fork never leak through session orchestration. Share the platform-safe file-open helper between `fret-host` and `fret-cli`.
  - **Decouple OS Accessibility from `winit` (`accesskit_xplat`)**: Replace `accesskit_winit` (which locks Accessibility to a specific `winit` release line) with the `winit`-version-agnostic `accesskit_xplat` adapter over `raw-window-handle` 0.6 (allowlisted in `tools/check_boundaries.py`, preserving `#![forbid(unsafe_code)]` in `fret-host`), so neither `winit 0.31` upgrades nor future multi-viewport `winit` forks break Windows UIA, macOS NSAccessibility, or Linux AT-SPI.
  - **Upgrade `PlatformWindowSeam` to `winit 0.31.0-beta.4` (modular backend split)**: After isolating windowing behind `PlatformWindowSeam` and decoupling AccessKit, migrate the `winit` adapter from `0.30.x` to `0.31.0-beta.4` (`winit-core` + modular per-platform crates `winit-win32`, `winit-appkit`, `winit-wayland`, `winit-x11`). This brings in upstream `488c036a` (fixing Windows 11 mixed-DPI multi-monitor title-bar drag bounce-back), `ActiveEventLoop::start_drag`, and `Ime::DeleteSurrounding`, and prepares clean per-platform backend seams for `17b` multiview patches. Track `winit#4721` (explicit `InnerSizeWriter` size overrides during `WM_DPICHANGED`) and graduate to stable `winit 0.31.0` before a non-prerelease `crates.io` release of `fret-host`.
  - Upgrade the host `clipboard` seam beyond plain text to multi-MIME negotiation (`text/plain`, `text/html`, `image/*`, size-capped lazy retrieval) while preserving grapheme-safe truncation for text inputs.
  - Document and enforce Fret's explicit **Airspace Firewall** for embedding external native content (WebView, hardware video decoders, 3D/map SDKs): composite through offscreen `TextureId` / `render_slot` / `Viewport` surfaces rather than injecting native OS child HWNDs inside retained UI layers, preventing unclippable z-order occlusion over menus, popovers, and toasts.

### Track `17b` — Full Native OS Multi-Viewport Plumbing (`dockspace` + `winit 0.31` Native Fork/Seam) & Native Popups
- Wire `dockspace::host::native` (`NativeEffectOutbox`, `NativeWindowRequest`, `DockspaceClosePlan`, quiescence & recovery targets) to the dedicated `winit 0.31` per-platform backend fork (`winit-win32` / `winit-appkit` / `winit-wayland` / `winit-x11`, carrying any required `winit#4721` explicit DPI size-override or native multiview patches) / `dockspace_winit` native-host seam when prioritized, while keeping OS accessibility decoupled via `accesskit_xplat`:
  - Explicit `SurfaceId` / `WindowId` split sharing one `wgpu::Device`, `GlyphAtlas`, and `TextSystem` across all host windows with zero cross-window asset duplication.
  - Distinguish `TransientChild` native popups (menus/tooltips/selects that extend outside main-window chrome, validating every hop of `Q -> P -> M` against `(presented, tree/surface, logical opener, mount/occupant, opening_generation)` credentials from `14a-core`) from `IndependentHost` torn-off dock windows, backed by a per-window `HitTestCache`.
  - Dual-tier workbench shortcuts capturing authorization once from the active window and committed Document/Utility context, plus clean single-cleanup sequence retirement on tear-out, dock-back, reattach, and modal lock (late `Up`, momentum, or native `IME::Commit` never transfer to a newly focused target).
  - Cross-window z-order occlusion proofs (`PointerClearance::Unobstructed` / `Obstructed` — eliminating `Unknown` fallback on supported platforms).
  - Reliable cross-window pointer passthrough, ghost tear-off preview during outer-window drag moves without cursor/focus thrash, and atomic cross-window state/draft transfer.
  - Capability-branched multi-monitor DPI & pointer tracking: verify physical global cursor tracking across 100%, 125%, 150%, and 200% mixed-DPI monitors on platforms exposing global window origins (macOS, Windows, X11); on Wayland (where compositors omit top-level global origins per [Core Contracts](../contracts.md)), verify compositor-delivered surface-local events, drag ownership, single terminal state, and post-map fractional-scale synchronization without requiring unportable global coordinates.
  - Exact IME candidate rect + focus + first-frame preservation across tear-out and dock-back moves, and persistent multi-window workspace restore & monitor-clamp recovery across disconnected displays.

### Track `17c` — Mobile / Tablet Keyboard Occlusion & WebGPU / WASM Browser Host Synchronization
- **Mobile / tablet keyboard occlusion, touch ergonomics & rotation**: Provide a clean host recipe injecting virtual keyboard occlusion insets and orientation changes directly into `SurfaceMapping` safe-area geometry; verify keyboard show/hide and 90-degree rotation during active IME preedit (zero preedit corruption, immediate reflow, automatic scroll-into-view of the focused text input); add `60ms` touch tap-highlight delay inside scrollable containers (cancelled cleanly when touch scroll claims the gesture).
- **WebGPU / WASM browser host (`fret-web` synchronization guardrails, sharing the browser input adapter with [Plan 14d](14-component-library-expansion-vertical-suites-catalog-and-dx.md#track-14d--browser-playground-transactional-native-cst-fret-difffret-upgrade--zero-prior-ai-tooling))**:
  - **IME proxy**: Transparent `position: fixed` `textarea` placed at CSS logical caret rect (no `dpr` multiply, includes `visualViewport`, iOS `font-size: 16px` anti-zoom); synchronous `fret.hit_test` inside `pointerdown` to call `preventDefault() + focus({ preventScroll: true })` solely on text targets; 64-grapheme surrounding mirror + Safari `compositionend` trailing-Enter swallow lock; printable chars ingested solely from `beforeinput` / `input` / `composition*` (never `keydown`).
  - **Dual-track Clipboard**: Native DOM `copy` / `paste` / `cut` events for keyboard shortcuts (zero browser permission prompt) + synchronous single-step Fret dispatch inside `pointerup` / `keydown` while `navigator.userActivation.isActive` holds.
  - **Lazy ARIA Shadow DOM**: Zero DOM nodes materialized until `Tab` / assistive sentinel focus; real CSS `translate3d` geometry with `pointer-events: none` for mobile touch-explore; `is_reconciling_focus` re-entrancy guard merging TextField ARIA onto the IME `textarea`; stable `(container_id, stable_item_key)` virtual DOM rows.

---

## 2. Mandatory Acceptance Criteria

- `examples/settings-starter` built with `--no-default-features --features backend-cpu` has zero `wgpu`/`naga` crates in its resolved `cargo metadata` graph and demonstrates measurable stripped binary reduction recorded in `benches/fret-bench/RESULTS.md`.
- `fret-host` windowing, IME, native drop-target, and redraw scheduling logic are isolated behind `PlatformWindowSeam` with verified fake-platform seam tests and unidirectional dependency boundaries (file LOC is measured only, never an enforced quota).
- OS accessibility runs through `winit`-agnostic `accesskit_xplat` with `#![forbid(unsafe_code)]` preserved, passing live AccessKit tree/action checks on macOS and Windows; `winit 0.31.0-beta.4` builds and passes workspace/example tests on macOS and Windows 11 with smooth mixed-DPI multi-monitor title-bar dragging (zero bounce-back oscillation).
- Native multiview tear-out, dock-back, mixed-DPI drag, close/defer/cancel/recovery, and cross-window IME handoff pass automated harness tests and real-window physical checks on macOS, Windows, and Wayland.
- Mobile keyboard occlusion/rotation tests and WebGPU/WASM browser host IME/clipboard/lazy-ARIA tests pass with active IME preedit preserved, Safari `compositionend` trailing-Enter guarded, and focused caret kept inside the unobscured viewport.
- All [shared plan checks](README.md#shared-non-negotiable-invariants-every-plan) pass 100%.
