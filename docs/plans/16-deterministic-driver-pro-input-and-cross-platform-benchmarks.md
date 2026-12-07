# Plan 16: Deterministic Driver (`fret drive`), Pro Input/Table Ergonomics & Cross-Platform Benchmarks

- **Priority**: P1. Runs after Plan 14 (and can overlap in disjoint crates with Plan 15).
- **Status**: Planned ([execution index](README.md#plan-index-by-priority))
- **Owning ADRs**: [ADR-0014](../adr/0014-keyed-virtualization.md), [ADR-0017](../adr/0017-semantic-projection.md), [ADR-0018](../adr/0018-unified-input-routing.md), [ADR-0023](../adr/0023-measured-cache-admission.md), [ADR-0024](../adr/0024-validated-tooling.md)
- **Crates & Paths**: `kits/fret-test`, `kits/fret-cli`, `kits/fret-tooling`, `kits/fret-table`, `crates/fret-core`, `crates/fret-base`, `benches/fret-bench`, `docs/testing.md`

---

## Goal

Make Fret deterministically observable and verifiable by both humans and AI agents via a unified **`fret drive` / `.fret-test` / `fret mcp` automation protocol** (informed by `cua-driver` and `egui_kittest`), polish high-frequency Studio/App input and table ergonomics, and lock in real cross-OS visual/DPI verification and cross-framework empirical benchmarks.

---

## 1. Execution Tracks

### Track `16a` — `fret drive` & `cua-driver`-Inspired Unified Observation / Action Protocol
Design a hostless, background-safe automation driver shared identically across `kits/fret-test`, `fret drive` CLI, scriptable `.fret-test` scenarios, and `fret mcp` (zero runtime cost in core crates, zero OS cursor/focus hijacking):
- **Unified atomic observation (`get_surface_state`)**: Return a single epoch-stamped snapshot bundling:
  1. The live semantic/AccessKit projection tree with stable per-snapshot `element_token`s (role, label, state bits, bounds, scroll offsets, `active_descendant`).
  2. Ground-truth offscreen rendered pixels (CPU or GPU) from that exact frame.
  3. A single-use / epoch-bound **`capture_id`** so stale coordinate or token actions fail fast with `StaleCapture` instead of acting on shifted geometry.
- **Hierarchical Action Ladder with native verification**:
  1. **Rung 1 (Structural / `element_token`, self-verifiable)**: Invoke semantic actions (`invoke`, `set_value`, `focus`, `expand`, `select`, `scroll_into_view`) via real `SemanticsProjection` / `BaseRuntime` paths and return structured post-action verification.
  2. **Rung 2 (Coordinate / InputEvent fallback, `capture_id`-guarded)**: Dispatch real `InputEvent`s (`click`, `drag`, `type_text`, `press_key`, `hotkey`, `scroll`, `ime_compose`) gated by a valid `capture_id`.
- **Fail-fast targeting, `RoutingTrace` & full-page interaction invariant oracles**:
  - Reject ambiguous/malformed targets before dispatch.
  - Provide a zero-overhead opt-in `RoutingTrace` in `fret-core` (shared with `14b` DevTools Why-Not Inspector and `fret drive`) emitting exact decision chains (`hit -> scroll_target -> scroll_limit -> blockedBy/reason`) for Pointer, Wheel, Key, and Focus dispatch, plus motion settlement diagnostics (`settled`, `reasons`) and deterministic work-count budgets (layout runs, text shaping calls, atlas rasterizations).
  - Run **8 Full-Page Interaction Invariant Oracles** automatically across every visible node in real Stories (`gallery`, `editor`) and upgrade the stateful fuzzer (`kits/fret-test` / `fuzz/`) from single controls to full-page chaos fuzzing with auto-shrinking: (1) zero-overflow non-overlay wheel passthrough, (2) mid-gesture trackpad non-hijack across nested scrollers, (3) clean pointer/drag/modifier/IME reset on `WindowBlur`, (4) IME preedit key protection and zero cross-input commit, (5) grapheme/BiDi/font-fallback zero vertical baseline jitter plus mixed RTL/LTR BiDi discontinuous multi-rect visual selection and logical-vs-visual arrow-key caret tests, (6) `overflow: auto` 1px boundary sweep zero-oscillation, (7) `fret-cpu` dirty-rect vs full-clear zero pixel diff on shadow/blur animations plus rapid rare-CJK/Emoji glyph-atlas eviction zero-flicker checks, and (8) modal focus trap/restore + static-pointer hover resync after scroll/mutation.
- **Startup-locked bounded permission manifests**:
  - Lock capability & write scope at startup (`--permission-mode inspect-only | bounded | full` + static capability manifest for `fret drive` / `fret mcp`) — enforcing `Secret` redaction, surface/store allowlists, and zero runtime privilege escalation.

### Track `16b` — Pro Input, Shortcut Catalog, Keyed Table Scroll Anchors & 100k-Row Desktop A11y Anti-Freeze
- **One-axis wheel delta folding**: Automatically fold perpendicular wheel deltas onto the active axis of single-axis `scroll_view` containers (horizontal timelines, tab strips, asset shelves) without interfering with 2D scroll containers.
- **Stylus / Pen dynamics & DCC modal operator seams**: Extend hostless pointer events with optional pen dynamics (`pressure`, `tilt_x`, `tilt_y`, `twist`, `eraser`) plus coalesced 240Hz+ stroke samples for sculpting and weight-painting viewports; expose visible viewport cursor-wrap (`ContinuousGrab`) requests alongside `PointerLock` and a host-agnostic modal numeric-entry buffer seam (Blender-style `G -> X -> -12.5 -> Enter` without hijacking ordinary text focus).
- **Unified keymap collision catalog & platform-native `Kbd`**: Merge built-in editing/navigation shortcuts with application `CommandRegistry` bindings to report deterministic chord collisions in `fret check` / DevTools, and render platform-native key legends in `Kbd`.
- **End-to-end variable-height row measurement & keyed `TableRowKey` scroll anchor stability (`kits/fret-table`)**: Build directly on Fret's existing `VirtualAxis` `SegmentTree` and `ReadingAnchor` (do not prematurely migrate to a `SumTree` unless measured high-frequency prepend benchmarks breach budget). Record per-row natural resident measurements tagged with content revision, width/typography revision, and `occupant_generation` (dropping stale reports); capture the first visible scrollable row and its intra-row offset `u` before applying height/order updates and submit one compensated scroll offset through a single scroll owner (opting out of Core's node-based `overflow-anchor` on keyed virtual viewports to prevent double compensation, while honoring higher-priority active user scroll/navigation). Verify against a naive prefix-sum oracle across prepend, expand, sort/filter, anchor shrink, sticky push-off, width reflow, and same-frame user scroll at 10k/100k rows.
- **Long-text editing latency benchmark (measured storage admission)**: Measure byte movement, segmented shaping, and extraction on `64 KiB` and `1 MiB` mixed-script documents over the `14a-core` `TextDocument`/`DocRevision` contract. Retain `SmolStr` + the 64-entry / 64 KiB Undo cap while within product latency budgets; admit GapBuffer or paragraph-level shaping only when empirical attribution proves a breach.
- **Sole-owner viewport-windowed 100k-row AccessKit anti-freeze & 4-lane `A11yThrottleScheduler`** (shared directly with [Plan 15c](15-embedded-3d-engine-and-game-runtime-production-depth.md#track-15c--modular-wgslwesl-shaders--31-orthogonal-procedural-stress-test-suite) `citadel-stash`):
  - Never materialize `> 500` skeleton stubs (preventing VoiceOver `NSArray` freezes, Linux AT-SPI D-Bus floods, and silent Windows `WM_GETOBJECT` wakeups).
  - Stabilize virtualized A11y via: (1) bounded `(container, logical_key, exposure_generation)` logical AccessKit IDs (never recycled physical `VirtualRowPool` `NodeId`s; continuous exposure preserves ID while retired `A -> B -> A` mints a fresh ID); (2) 10–15 row overscan sentinels triggering boundary auto-scroll on `Action::Focus` / `ScrollIntoView`; (3) pinned offscreen `a11y_focused_item` + container total-count description; (4) single container `Node::transform` update during smooth scroll with `0` descendant `TextRun` re-emission, `0` GPU submissions on semantics-only flushes, and `DocRevision`-verified `SetTextSelection` / rotated run IDs when byte-to-cluster mapping changes.
  - Drive all AT emission through an external-`dt` 4-lane `A11yThrottleScheduler` coalescing intent and emitting a valid `TreeUpdate` from the latest committed tree: Lane 0 focus/discrete/retirement/privacy revocation `0ms`; Lane 1 scroll `10Hz` + final settle flush; Lane 2 telemetry default `OnFocusOnly` (`0` unfocused IPC) and progress/scrub `4Hz` or `5%` step + exact commit/cancel flush; Lane 3 single hidden `LivePoliteSummary` (`1000ms` collapse, `400ms` assertive) instead of per-row `Live::Polite`. Feed every incremental batch to a live `accesskit_consumer::Tree` and diff against full snapshots.

### Track `16c` — Real Cross-OS Visual/DPI Verification & Cross-Framework Benchmark Matrix
- **Cross-OS real-host verification**:
  - Real macOS Retina window visual verification (hi-DPI rendering, fractional scale, trackpad/scroll, IME).
  - Real Windows verification (DX12/Vulkan headless + 100%/125%/150% DPI small-glyph legibility comparison against DirectWrite/ClearType on light, dark, and translucent surfaces before tuning gamma/stem darkening).
  - Linux X11/Wayland CI verification.
  - **Real-display interactive verification checklist** (for OS behaviors headless suites cannot substitute): verify live IME candidate window physical coordinates across mixed-DPI multi-monitor setups and window moves, native OS cursor shape handoff (`text` -> `ew-resize`/`ns-resize` -> `default` -> `pointer`), and real hardware trackpad momentum/rubber-band feel across nested scrollers.
- **Reproducible cross-framework benchmark suite (`benches/fret-bench`)**:
  - Publish reproducible apples-to-apples comparisons against `egui` (both with and without AccessKit) and `bevy_ui` across retained tree heap, steady-frame allocs, 10k virtual list scroll, 1,000-wire canvas, stripped release binary size, and a **Measured-only `PageSwitchCold` benchmark** (unpooled complex page mount + `DataStore` path linking + first Taffy layout + first Parley shaping, establishing an empirical baseline before deciding whether template prewarming or inactive-page retention is needed).
  - **A11y-enabled zero-regression, `fixed`-subtree folding & 2PC `ScalarDirect` fast-path benchmarks (ADR-0023)**: Benchmark `AccessKit` enabled vs disabled steady-frame CPU/allocs and 100k-row scroll latency to verify zero-degradation live accessibility (including rich text + `parley::InlineBox` reading order), measure whether pre-folding purely `fixed` subtrees in `CompiledIr`/`.fretb` improves `PageSwitchCold`, and profile Phase A 2PC staging overhead on 240Hz scalar HUD/scrub frames before admitting a compile-time `ScalarDirect` in-place fast-path for trusted non-structural updates.
  - **Empirical timing & hardware receipt discipline**: Every latency, frame-rate, or hardware claim (`< 0.5ms` a11y peak, `120Hz`, Windows MSVC/DX12, Apple Silicon Metal 4) must record the exact machine, GPU adapter, build profile, and sampling window in `benches/fret-bench/RESULTS.md` (generic CI runners report observed measurements rather than claiming hardware-specific tiers like Metal 4, and warmed `B1`/`B3` results never substitute for `B4`/HUD/1M-row allocation gates).
  - **External GUI Bench suite integration & parity**: Implement a Fret harness matching the headless 144Hz `GUI Bench` methodology ([Benchmarking GUI Frameworks](https://blog.zortax.de/posts/benchmarking-gui-frameworks) and [GUI Bench results dashboard](https://huacnlee.github.io/gui-bench/)) to benchmark Fret directly beside Rust GUI frameworks, Slint, Qt, NSH, and Tauri across:
    1. Cold startup to first rendered content frame.
    2. Idle resource footprint (RAM, VRAM, CPU time / wakeups after 3s idle).
    3. End-to-end input-to-visual response latency (hover, click/sort/filter/menu, keyboard input, page navigation) under scaling non-virtualized element counts.
    4. Smoothness and frame pacing at 144Hz (trackpad/wheel fling scrolling, live 640x480 -> 1200x800 resize settle, and 10Hz continuous background metric updates).

---

## 2. Mandatory Acceptance Criteria

- `fret drive` / `.fret-test` / `fret mcp` pass end-to-end observation + Action Ladder + `StaleCapture` rejection + `Secret`-redaction + startup-locked permission-manifest tests with zero overhead in core crates.
- Structured routing telemetry (`blockedBy`, `moved_target`, `clipped_target`), motion settlement (`settled`, `reasons`), and deterministic work-count budgets are verified against real App, Studio, and HUD scenarios.
- Single-axis wheel folding, keymap collision detection, `TableRowKey` prepend/sort/group anchor retention, and 100k-row viewport-windowed AccessKit + 4-lane `A11yThrottleScheduler` (`< 0.5ms` sync peak, zero `>500`-stub freeze) pass deterministic unit and stateful fuzz tests.
- Real cross-OS glyph/DPI comparison receipts and reproducible cross-framework benchmark results are recorded in `benches/fret-bench/RESULTS.md`.
- All [shared plan checks](README.md#shared-non-negotiable-invariants-every-plan) pass 100%.
