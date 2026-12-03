# Plan 16: Deterministic Driver (`fret drive`), Pro Input/Table Ergonomics & Cross-Platform Benchmarks

- **Priority**: P1. Runs after Plan 14 (and can overlap in disjoint crates with Plan 15).
- **Status**: Planned ([execution index](README.md#plan-index-by-priority))
- **Owning ADRs**: [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md), [ADR-0016](../adr/0016-cross-boundary-tooling-ai-loop-and-open-registries.md), [ADR-0017](../adr/0017-retained-sync-invariants-lifecycle-primitives-and-stateful-verification.md)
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
- **Fail-fast targeting & structured diagnostics**:
  - Reject ambiguous/malformed targets before dispatch.
  - Emit structured input-routing telemetry (`blockedBy`, `moved_target`, `clipped_target`), motion settlement diagnostics (`settled`, `reasons`), and deterministic work-count budgets (layout runs, text shaping calls, atlas rasterizations).
- **Startup-locked bounded permission manifests**:
  - Lock capability & write scope at startup (`--permission-mode inspect-only | bounded | full` + static capability manifest for `fret drive` / `fret mcp`) — enforcing `Secret` redaction, surface/store allowlists, and zero runtime privilege escalation.

### Track `16b` — Pro Input, Shortcut Catalog & Keyed Table Scroll Anchors
- **One-axis wheel delta folding**: Automatically fold perpendicular wheel deltas onto the active axis of single-axis `scroll_view` containers (horizontal timelines, tab strips, asset shelves) without interfering with 2D scroll containers.
- **Unified keymap collision catalog & platform-native `Kbd`**: Merge built-in editing/navigation shortcuts with application `CommandRegistry` bindings to report deterministic chord collisions in `fret check` / DevTools, and render platform-native key legends in `Kbd`.
- **Keyed `TableRowKey` scroll anchor stability (`kits/fret-table`)**: Preserve the first visible row and its exact intra-row pixel offset across prepend, sort, filter, and grouping mutations, with a tested deterministic fallback when the anchored key disappears.

### Track `16c` — Real Cross-OS Visual/DPI Verification & Cross-Framework Benchmark Matrix
- **Cross-OS real-host verification**:
  - Real macOS Retina window visual verification (hi-DPI rendering, fractional scale, trackpad/scroll, IME).
  - Real Windows verification (DX12/Vulkan headless + 100%/125%/150% DPI small-glyph legibility comparison against DirectWrite/ClearType on light, dark, and translucent surfaces before tuning gamma/stem darkening).
  - Linux X11/Wayland CI verification.
- **Reproducible cross-framework benchmark suite (`benches/fret-bench`)**:
  - Publish reproducible apples-to-apples comparisons against `egui` (both with and without AccessKit) and `bevy_ui` across retained tree heap, steady-frame allocs, 10k virtual list scroll, 1,000-wire canvas, and stripped release binary size.

---

## 2. Mandatory Acceptance Criteria

- `fret drive` / `.fret-test` / `fret mcp` pass end-to-end observation + Action Ladder + `StaleCapture` rejection + `Secret`-redaction + startup-locked permission-manifest tests with zero overhead in core crates.
- Structured routing telemetry (`blockedBy`, `moved_target`, `clipped_target`), motion settlement (`settled`, `reasons`), and deterministic work-count budgets are verified against real App, Studio, and HUD scenarios.
- Single-axis wheel folding, keymap collision detection, and `TableRowKey` prepend/sort/group anchor retention pass deterministic unit and stateful fuzz tests.
- Real cross-OS glyph/DPI comparison receipts and reproducible cross-framework benchmark results are recorded in `benches/fret-bench/RESULTS.md`.
- All [shared plan checks](README.md#shared-non-negotiable-invariants-every-plan) pass 100%.
