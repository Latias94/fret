# Plan 18: Full-Stack Adversarial Cross-Audit, Blind-Spot Verification & Fearless Refactoring Gate

- **Priority**: P0 Gate (mandatory before Plan 19 public API freeze and downstream ecosystem bridges).
- **Status**: Planned ([execution index](README.md#plan-index-by-priority))
- **Owning ADRs**: All ADRs ([ADR Index](../adr/README.md))
- **Crates & Paths**: Entire root workspace (`crates/*`), entire `kits/*` workspace, `registries/*`, `tools/check_boundaries.py`, `fuzz/`, `docs/adr/`, `docs/contracts.md`

---

## Goal

Execute a **systematic, adversarial second-pass cross-audit** across the entire Fret stack — `fret-base`, all official skins, all `kits/*` vertical suites, and the core engine architecture — explicitly hunting for accumulated state-machine bugs, architectural blind spots, negative-case failure modes from prior ecosystem research, and hidden technical debt, then **fearlessly refactor every confirmed defect at the root** before freezing public APIs in Plan 19.

---

## 1. Mandatory Audit Dimensions (Parallel Multi-Perspective Investigation)

### Audit Track `18a` — Second-Pass Deep State-Machine Audit of `fret-base`, Official Skins & All `kits/*`
Because subtle interaction bugs inevitably accumulate as components and vertical suites expand across Plans 13–17, re-audit every control family and kit end-to-end:
- **State-machine & lifecycle invariants**: Controlled vs uncontrolled divergence, stale/late host receipts, mid-exit reopen races (`Presence` `transition_epoch`), nested `LayerStack` dismiss ordering, multi-seat focus restoration after node deletion/pool recycling, IME composition commit/cancel races during keyboard/pointer/focus interruption, and hover safe-corridor/touch/pen/gamepad modality transitions.
- **Official skin zero-leakage audit**: Verify `@fret-ui/app`, `@fret-ui/studio`, and `@fret-ui/game` contain zero private focus algorithms, shortcut state machines, dismiss logic, or CSS combinator workarounds; prove two structurally independent skins pass L1–L3 identically.
- **Vertical kits deep audit**: Stress-test `kits/fret-dockspace`, `kits/fret-table`, `kits/fret-grid`, `kits/fret-datetime`, `kits/fret-graph`, `kits/fret-timeline`, and `kits/fret-game` under adversarial inputs (empty/huge datasets, NaN/infinite coordinates, extreme zoom/pan, rapid undo/redo, hot reload mid-drag, `Escape` mid-gesture, 10,000-frame 40ms `ActivatableStack`/`Presence` interruption storms, concurrent keyboard+pointer+gamepad).
- **Expanded stateful oracle fuzzing**: Extend `fuzz/` (`UiOp` stateful oracle + AccessKit live consumer + clean-cache Taffy layout oracle) to cover every control and kit added in Plans 14–17, running sustained fuzz campaigns and pinning every discovered minimal reproducer into `fuzz/tests/corpus.rs`.

### Audit Track `18b` — Architectural Blind-Spot, Security Firewall & Negative-Finding Cross-Audit
Systematically challenge Fret's core architecture against every failure mode and blind spot identified across comparative UI-framework audits (Web/DOM, Unity UI Toolkit, NoesisGUI, RmlUi, egui, GPUI, Base UI, Godot, Blender):
- **Core SoA & runtime performance debt**: Audit `NodeKind`/`DrawCmd`/clip/instance sizes, cache locality, accidental per-frame heap allocations, O(N) hidden scans in layout/patch/semantics/hit-testing, and monolithic source files that grew overly tangled across plans.
- **Selector, reactivity & Native `.fret` authoring blind spots**: Verify instance-scoped visual part projection never drifted into CSS cascade/combinator complexity; audit Native `.fret` diagnostics, formatter stability, hot-reload state preservation (including `Secret` & draft retention), and expression DAG edge cases.
- **4-Layer `Sensitivity::Secret` Side-Channel Firewall & Hostile Mod Chaos Gate**: Verify `0.00px` sibling layout displacement across arbitrary password-length mutations, zero `Secret` leakage into snapshots/clipboard/A11y/DevTools, and zero glyph-atlas eviction side channels; run `pie-chaos-bench` with simultaneous Fill-Rate Bomb, Modal Hijacker, Atlas Poisoner, and Secret Side-Channel Mods proving `MountId` scoped modality and `SandboxRenderQuota` isolate host Studio & Game HUD at locked frame budgets.
- **Rendering, text & cross-backend parity blind spots**: Audit `fret-wgpu` vs `fret-cpu` visual/clip/blend parity, atlas eviction/thrash under dynamic CJK/emoji/icon churn, fractional-DPI rounding seams, `WorldSpace3D` edge cases, and `wasm32-unknown-unknown` parity.
- **Dependency, compile-time & packaging hygiene**: Audit transitive dependency graphs for minimal embedded hosts, `fret-host` feature isolation, `kits/*` isolation, `chrono` ban, zero `unsafe`, zero ambient clocks/`std::fs`, and offline `--locked` packaging smoke.

### Refactor Track `18c` — Fearless Root-Cause Refactoring & ADR Synchronization
- Triage every finding from `18a` and `18b` into **P0 / P1 / P2** with exact `file:line` and concrete reproduction tests.
- **Fix every P0 and P1 and all high-value architectural P2s cleanly at the root** — deleting dead code, collapsing duplicated helpers, splitting overgrown modules (>1,000 lines with mixed responsibilities), and adding permanent regression tests with zero legacy compatibility shims.
- Synchronize `docs/contracts.md`, `docs/architecture.md`, `docs/ui-semantics-matrix.md`, and affected ADRs in positive current-state prose so documentation matches the refactored code 100%.

---

## 2. Mandatory Acceptance Criteria

- Multi-perspective audit reports covering all of `18a` and `18b` are completed, triaged, and every confirmed P0/P1 (plus accepted structural P2) is resolved with failing-before/passing-after regression tests.
- Expanded stateful oracle fuzzing (`fuzz/`) covers all Plan 13–17 primitives, controls, and kits with zero crashes, zero AccessKit tree violations, zero layout-cache divergences, and fast pinned corpus execution (`< 5s`).
- Zero monolithic tangled modules remain in core/base/host without clear cohesive boundaries; all memory, allocation, draw-call, and binary-size budgets meet or beat baseline targets.
- All [shared plan checks](README.md#shared-non-negotiable-invariants-every-plan), real Metal GPU goldens, and full `--locked` packaging smoke pass 100%.
