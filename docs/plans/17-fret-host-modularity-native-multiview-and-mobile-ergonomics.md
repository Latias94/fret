# Plan 17: `fret-host` Structural Modularity, Native OS Multiview (`dockspace`) & Mobile Ergonomics

- **Priority**: P2 (modularization track `17a` can be pulled forward independently; native OS multiview track `17b` executes when full desktop multiview is prioritized).
- **Status**: Planned ([execution index](README.md#plan-index-by-priority))
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0013](../adr/0013-modular-layering-skin-agnostic-contracts-and-portable-core.md), [ADR-0015](../adr/0015-cpu-software-backend-and-damage-tracking.md)
- **Crates & Paths**: `crates/fret-host`, `kits/fret-dockspace`, `examples/settings-starter`, `tools/check_boundaries.py`

---

## Goal

Eliminate `fret-host`'s structural bloat and unconditional GPU linkage, decouple its OS windowing layer behind a clean internal `PlatformWindowSeam`, wire full native OS multi-viewport docking via `dockspace` (and a dedicated `winit` fork / `dockspace_winit` native seam when ready), and harden mobile/tablet keyboard occlusion & rotation.

---

## 1. Execution Tracks

### Track `17a` — `fret-host` Structural Refactor & Truly Optional `backend-wgpu`
- **Make `backend-wgpu` an optional (default-enabled) Cargo feature** in `crates/fret-host`:
  - Compiling with `--no-default-features --features backend-cpu` must strictly drop `wgpu`, `naga`, and `fret-wgpu` from the native dependency graph (verified via `tools/check_boundaries.py` transitive graph check and empirical stripped release binary size of `examples/settings-starter`).
- **Decompose monolithic host modules**:
  - Split `crates/fret-host/src/session/window.rs` (1,200+ lines) and `driver/drag.rs` (700+ lines) into focused cohesive modules (`presenter`, `ime`, `clipboard`, `window_seam`, `multiview_driver`) separated behind an explicit internal `PlatformWindowSeam` trait so future windowing backend swaps or a custom `winit` fork never leak through session orchestration.

### Track `17b` — Full Native OS Multi-Viewport Plumbing (`dockspace` + `winit` Native Seam)
- Wire `dockspace::host::native` (`NativeEffectOutbox`, `NativeWindowRequest`, `DockspaceClosePlan`, quiescence & recovery targets) to the dedicated `winit` fork / `dockspace_winit` native-host seam when prioritized:
  - Cross-window z-order occlusion proofs (`PointerClearance::Unobstructed` / `Obstructed` — eliminating `Unknown` fallback on supported platforms).
  - Reliable cross-window pointer passthrough and live outer-window drag moves without cursor/focus thrash.
  - Global cursor tracking across 100%, 125%, 150%, and 200% mixed-DPI monitors on macOS, Windows, X11, and Wayland.
  - Wayland post-map fractional-scale synchronization and exact IME candidate rect + focus + first-frame preservation across tear-out and dock-back moves.
  - Persistent multi-window workspace restore & monitor-clamp recovery across disconnected displays.

### Track `17c` — Mobile / Tablet Keyboard Occlusion & Rotation
- Provide a clean host recipe injecting virtual keyboard occlusion insets and orientation changes directly into `SurfaceMapping` safe-area geometry.
- Verify keyboard show/hide and 90-degree rotation during active IME preedit: zero preedit corruption, immediate reflow, and automatic scroll-into-view of the focused text input.

---

## 2. Mandatory Acceptance Criteria

- `examples/settings-starter` built with `--no-default-features --features backend-cpu` has zero `wgpu`/`naga` crates in its resolved `cargo metadata` graph and demonstrates measurable stripped binary reduction recorded in `benches/fret-bench/RESULTS.md`.
- `fret-host` windowing logic is isolated behind `PlatformWindowSeam` with zero monolithic >600-line orchestration files.
- Native multiview tear-out, dock-back, mixed-DPI drag, close/defer/cancel/recovery, and cross-window IME handoff pass automated harness tests and real-window physical checks on macOS (`macbook`), Windows, and Wayland.
- Mobile keyboard occlusion and rotation tests pass with active IME preedit preserved and focused caret kept inside the unobscured viewport.
- All [shared plan checks](README.md#shared-non-negotiable-invariants-every-plan) pass 100%.
