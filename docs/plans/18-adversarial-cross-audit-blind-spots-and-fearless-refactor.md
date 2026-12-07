# Plan 18: Full-Stack Adversarial Cross-Audit, Blind-Spot Verification & Fearless Refactoring Gate

- **Priority**: P0 Gate (mandatory before Plan 19 public API freeze and downstream ecosystem bridges).
- **Status**: Planned ([execution index](README.md#plan-index-by-priority))
- **Owning ADRs**: All ADRs ([ADR Index](../adr/README.md))
- **Crates & Paths**: Entire root workspace (`crates/*`), entire `kits/*` workspace, `registries/*`, `tools/check_boundaries.py`, `fuzz/`, `docs/adr/`, `docs/contracts.md`

---

## Goal

Execute a **systematic, adversarial second-pass cross-audit** joining all completed Plan 14 (`14a-core`, `14-motion`, `14b`, `14c`, `14d`, `14e`), Plan 15, Plan 16, and Plan 17 tracks across the entire Fret stack — `fret-base`, all official skins, all `kits/*` vertical suites, and the core engine architecture — explicitly hunting for accumulated state-machine bugs, architectural blind spots, negative-case failure modes from prior ecosystem research, and hidden technical debt, then **fearlessly refactor every confirmed defect at the root** before freezing public APIs in Plan 19.

---

## 1. Mandatory Audit Dimensions (Parallel Multi-Perspective Investigation)

### Audit Track `18a` — Second-Pass Deep State-Machine Audit of `fret-base`, Official Skins & All `kits/*`
Because subtle interaction bugs inevitably accumulate as components and vertical suites expand across Plans 13–17, re-audit every control family and kit end-to-end:
- **State-machine & lifecycle invariants**: Controlled vs uncontrolled divergence, stale/late host receipts, mid-exit reopen races (`Presence` `transition_epoch`), nested `LayerStack` dismiss ordering, multi-seat focus restoration after node deletion/pool recycling, IME composition commit/cancel races during keyboard/pointer/focus interruption, and hover safe-corridor/touch/pen/gamepad modality transitions.
- **Official skin zero-leakage audit**: Verify `@fret-ui/app`, `@fret-ui/studio`, and `@fret-ui/game` contain zero private focus algorithms, shortcut state machines, dismiss logic, or CSS combinator workarounds; prove two structurally independent skins pass L1–L3 identically.
- **Vertical kits & combined convergence deep audit**: Stress-test `kits/fret-dockspace`, `kits/fret-table`, `kits/fret-grid`, `kits/fret-datetime`, `kits/fret-graph`, `kits/fret-timeline`, and `kits/fret-game` under adversarial inputs (empty/huge datasets, NaN/infinite coordinates, extreme zoom/pan, rapid undo/redo, hot reload mid-drag, `Escape` mid-gesture, 10,000-frame 40ms `ActivatableStack`/`Presence` interruption storms, concurrent keyboard+pointer+gamepad), including the combined `14c + 14e` single-tree HUD dual-touch `VirtualStick` + `ActivatableStack` + `NodeGraph` port drag convergence test and verifying `15b` reuses `WorldPointerRouter`'s single depth comparison path.
- **Expanded stateful oracle fuzzing**: Extend `fuzz/` (`UiOp` stateful oracle + AccessKit live consumer + clean-cache Taffy layout oracle) to cover every control and kit added in Plans 14–17, running sustained fuzz campaigns and pinning every discovered minimal reproducer into `fuzz/tests/corpus.rs`.

### Audit Track `18b` — Architectural Blind-Spot, Security Firewall & Negative-Finding Cross-Audit
Systematically challenge Fret's core architecture against every failure mode and blind spot identified across comparative UI-framework audits (Web/DOM, Unity UI Toolkit, NoesisGUI, RmlUi, egui, GPUI, Base UI, Godot, Blender):
- **Core SoA & runtime performance debt**: Audit `NodeKind`/`DrawCmd`/clip/instance sizes, cache locality, accidental per-frame heap allocations, O(N) hidden scans in layout/patch/semantics/hit-testing, and monolithic source files that grew overly tangled across plans.
- **Selector, reactivity, `@container` & Native `.fret` authoring blind spots**: Verify instance-scoped visual part projection never drifted into CSS cascade/combinator complexity; audit official stories and kits for `DataStore` visual-noise leakage (transient hover/animation state bypassing pseudo-states/`@visual-from`) and one-way `:` bindings to writable `inout` ports; run differential audits of settled `@container` / `$(self.width)` fixtures against a clean Taffy layout solve across resize sweeps, fractional DPI, and auto-gutter transitions (including verifying `GpuAdmissionLimits` accounts for offscreen/blur resources activated during same-frame `settle_container_metrics` correction passes); audit Native `.fret` diagnostics, formatter stability, hot-reload state preservation (including `Secret` & draft retention), and expression DAG edge cases.
- **4-Layer `Sensitivity::Secret` Side-Channel Firewall & Hostile Mod Chaos Gate**: Verify `0.00px` sibling layout displacement across arbitrary password-length mutations, **geometric size-containment taint truncation** (contained secret editors never leak hit/layout taint onto public sibling buttons, while uncontained content-sized secret nodes are statically rejected), zero `Secret` leakage into snapshots/clipboard/A11y/DevTools, and zero glyph-atlas eviction side channels; run `pie-chaos-bench` with simultaneous Fill-Rate Bomb, Modal Hijacker, Atlas Poisoner, and Secret Side-Channel Mods proving `MountId` scoped modality and `SandboxRenderQuota` isolate host Studio & Game HUD at locked frame budgets.
- **Rendering, text & cross-backend parity blind spots**: Audit `fret-wgpu` vs `fret-cpu` visual/clip/blend parity, `RenderSlot` × `prepare_layers` / `backdrop-blur` pass-boundary ergonomics for embedded 3D hosts, atlas eviction/thrash under dynamic CJK/emoji/icon churn, fractional-DPI rounding seams, `WorldSpace3D` edge cases, and `wasm32-unknown-unknown` parity.
- **Dependency, compile-time & packaging hygiene**: Audit transitive dependency graphs for minimal embedded hosts, `fret-host` feature isolation, `kits/*` isolation, `chrono` ban, zero `unsafe`, zero ambient clocks/`std::fs`, and offline `--locked` packaging smoke.

### Refactor Track `18c` — Fearless Root-Cause Refactoring & ADR Synchronization
- Triage every finding from `18a` and `18b` into **P0 / P1 / P2** with exact `file:line` and concrete reproduction tests.
- **Fix every P0 and P1 and all high-value architectural P2s cleanly at the root** — deleting dead code, collapsing duplicated helpers, splitting overgrown modules (>1,000 lines with mixed responsibilities), and adding permanent regression tests with zero legacy compatibility shims.
- **Confirmed structural refactoring backlog (land as clean, focused PRs, with zero duplication against `14a-core` and `17a`)**:
  1. **Combined-stress verification of early `14a-core` publication & mount-isolation contracts (`fret-data`, `fret-base`)**: Cross-mount part ownership isolation, lost-root retirement, occupant retirement, and single-transaction Phase A/B publication land upfront in `14a-core`; `18a`/`18c` re-verify them under combined multi-mount diamond, rejection-rollback, hot-reload, and nested `host_slot` stress and close any residual cross-mount Phase A edge cases.
  2. **Remaining iterative traversal & monolith splitting for 2 MiB default stack headroom (`fret-data`, `fret-base`)**: `14a-core` fixes all recursive paths blocking the 2 MiB debug-stack gate on real workbenches and max legal depth, while `17a` solely owns splitting `fret-host/src/session/window.rs` and `driver/drag.rs` behind `PlatformWindowSeam`. `18c` completes any remaining recursive-to-iterative conversions (`expand.rs`, `reconcile.rs`, `store.rs` `project_row` chains, `menus.rs` post-order retirement, `form.rs` discovery) and splits oversized mixed-responsibility modules into cohesive submodules.
  3. **Virtualization & TreeView admission convergence (`fret-data`, `fret-base`)**: Retain `tree_view.rs`'s existing failed-capacity plan recording and input-change retry recovery (with regression tests proving zero no-progress redraw loops), and unify eager snapshot and revisioned window virtual-row admission onto one budgeted selector that reuses admission results within a candidate pass.
  4. **Binary `.fretb` decoupling from `fret-syntax` & compile-time `hot-reload` stripping (`fret-data`)**: Isolate CST-free IR types, proof verifier (including `@container` axis proofs), and mounter behind optional `source` and `hot-reload` Cargo features (default-on for dev; disableable in shipping `.fretb` builds to physically strip `fret-syntax`, `PatchImpactReport`, survivor-map tables, and `@anchor` diff bookkeeping while always keeping `< 1ns` `OccupantEpoch` checks intact), and support portable bundling for multi-file modules loaded via `AssetLoader`.
  5. **Hot-reload config parity & explicit host mount policy (`fret-data`, `fret-host`)**: Preserve initial `AssetLoader` parse limits, localization profile, and strict catalog across `LiveBlueprint::reload`, and make unmapped workspace package fallback an explicit host policy.
  6. **Typed `Length::Calc` without internal string round-trips (`fret-data`, `fret-core`)**: Pass typed length operands across expression/style boundaries and allocate local `CalcId` on application so pure layout arithmetic never consumes string byte budgets.
  7. **Mechanical infrastructure deduplication**: Unify SHA-256 across asset build/dev paths, extract shared raw RGBA GPU texture readback helper between `fret-cli` preview and `fret-test` goldens, and share B1 benchmark budget definitions between Rust and Python harnesses.
- Synchronize `docs/contracts.md`, `docs/architecture.md`, `docs/ui-semantics-matrix.md`, and affected ADRs in positive current-state prose so documentation matches the refactored code 100%.

---

## 2. Mandatory Acceptance Criteria

- Multi-perspective audit reports covering all of `18a` and `18b` are completed, triaged, and every confirmed P0/P1 (plus accepted structural P2) is resolved with failing-before/passing-after regression tests.
- Expanded stateful oracle fuzzing (`fuzz/`) covers all Plan 13–17 primitives, controls, and kits with zero crashes, zero AccessKit tree violations, zero layout-cache divergences, and fast pinned corpus execution (`< 5s`).
- Zero monolithic tangled modules remain in core/base/host without clear cohesive boundaries; all memory, allocation, draw-call, and binary-size budgets meet or beat baseline targets.
- All [shared plan checks](README.md#shared-non-negotiable-invariants-every-plan), real Metal GPU goldens, and full `--locked` packaging smoke pass 100%.
