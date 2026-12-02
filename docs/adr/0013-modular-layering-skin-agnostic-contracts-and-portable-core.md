# ADR-0013: Unbound Modular Layering, Skin-Agnostic Contracts & Portable Core

- **Status**: Accepted
- **Date**: 2026-12-02
- **Supersedes**:
  - [ADR-0001](./0001-hostless-topology-and-budgets.md) Clauses 1 & 4 (fixed crate count, per-crate LOC targets, and advisory ADR count)
  - [ADR-0006](./0006-headless-behaviors-widgets-and-reflection.md) monolithic widget crate and fixed primitive-count ceiling
  - [ADR-0009](./0009-extension-boundaries-testing-macros-and-ecosystem.md) fixed crate-count and LOC-cap clauses
  - [ADR-0012](./0012-foundation-contracts-overlays-and-local-actions.md) fixed crate-count and primitive-count cap clauses

## Context

Fixed crate counts, advisory per-crate line ceilings, fixed headless primitive limits, and hardcoded package-count assertions were originally useful to prevent premature framework sprawl. Over time, however, artificial numeric ceilings create architectural inversions: unrelated subsystems get forced into one crate, hostless features get trapped alongside native windowing code, and build-time libraries pull in runtime dependencies.

At the same time, Fret must retain strict structural guardrails so it never drifts into an opinionated web-framework mega-bundle or leaks platform/engine dependencies into its core.

## Decision

### 1. Structural Invariants Over Artificial Numeric Caps
- **No fixed crate-count, LOC, primitive-count, or ADR-count caps**: Crate granularity is governed by compile-time hygiene and dependency isolation rather than arbitrary numeric ceilings.
- **Preserved non-negotiable structural invariants**:
  1. **Hostless core & headless SDK**: Core runtime, data, headless control, reflection, docking, 2D canvas, and devtools crates NEVER depend on `wgpu`, `winit`, `accesskit`, OS windowing SDKs, or any game engine.
  2. **Pure renderer boundary**: The `wgpu` renderer crate depends only on the backend-neutral render ABI and `wgpu` (plus small atlas/buffer helpers and optional vector-layer features), and keeps built-in WGSL shaders strictly capped at `<= 5` `.wgsl` files.
  3. **Memory safety & zero core UI proc-macros**: `unsafe_code = "forbid"` applies workspace-wide; runtime crates do not introduce custom UI/RSX proc-macros.
- **Lean boundary checks**: Automated boundary verification enforces only these permanent invariants (unidirectional layering, hostless isolation, built-in shader cap, and safety lints) without hardcoding workspace package counts.

### 2. Skin-Agnostic Runtime & Tooling Contracts
- Rust runtime controllers — including headless primitives, reflection inspectors, docking engines, 2D canvas controllers, and runtime devtools — MUST NEVER hardcode design-system registry names, template names, CSS class prefixes, skin-namespaced action IDs, or palette hex values.
- All binding between Rust logic and `.fret` presentation flows exclusively through custom tag specs, semantic `part` names, `DataStore` paths, and caller-configured contracts. Any controller must be verifiable against a minimal, independently named test skin.

### 3. Five-Gate Admission Rubric & Core vs. External Ecosystem
Every proposed capability passes five ordered architectural gates:
1. **Kernel Invariant** — requires direct inspection by layout, text, hit-testing, paint, or accessibility -> hostless core / render / a11y crates.
2. **Pure Declarative Visuals** — expressible in `.fret` over existing primitives -> official or user `.fret` registries (zero Rust code).
3. **Universal Unstyled Behavior** — reusable stateful interaction, accessibility, or virtualization logic shared across multiple verticals, with zero visual or reflection assumptions -> unstyled headless layer.
4. **Specialized Hostless Subsystem or External Ecosystem** — domain-specific editor/canvas/docking engines, heavy data visualizations, calendar/date engines, node graphs, scripting bridges, or IDE tooling -> dedicated modular crates or separate official ecosystem repositories outside the core workspace.
5. **Application / Engine Domain (Permanent Non-Goal)** — code editors, rich word/PDF document engines, web marketing/chat suites, media decoders, 3D gizmos, or game-specific mechanics -> remains in user applications and engines behind Fret's hostless seams.

### 4. Deterministic-Clock & Cross-Target Portability
- Hostless runtime and GPU renderer crates MUST avoid ambient OS clocks (`Instant::now()`, `SystemTime::now()`), ambient filesystem I/O, and OS windowing/threading assumptions; all time progression flows through caller-supplied durations.
- All hostless and GPU renderer crates remain portable across native desktop hosts, embedded 3D engines, and WebAssembly (`wasm32-unknown-unknown` with WebGPU as the primary browser GPU target).

## Consequences

- Workspace crates can evolve freely as subsystems grow or consolidate without requiring ADR churn or fighting artificial count limits.
- Embedded engines and WebAssembly targets compile only the layers they need without pulling in native windowing, reflection inspectors, or devtools.
- Official and third-party `.fret` design systems remain fully swappable without modifying Rust controllers.
