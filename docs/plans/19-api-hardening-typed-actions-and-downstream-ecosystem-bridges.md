# Plan 19: Public API Hardening, Typed Action Schemas & Downstream Ecosystem Bridges

- **Priority**: P1 (executes strictly after Plan 18 clears all architectural and state-machine debt).
- **Status**: Planned ([execution index](README.md#plan-index-by-priority))
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0002](../adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](../adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0004](../adr/0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0016](../adr/0016-cross-boundary-tooling-ai-loop-and-open-registries.md)
- **Crates & Paths**: All root `crates/*`, `kits/fret-bindgen`, `kits/fret-tooling`, `kits/fret-cli`, `kits/fret-lsp`, `docs/contracts.md`, `docs/engine-integration.md` (plus separate external bridge repositories)

---

## Goal

Lock down Fret's public Rust APIs, `.fret` grammar/ABI, and `DrawList` binary layout after Plan 18's debt clearance, add optional strongly-typed Action Payload Schemas to `fret-bindgen`, and prove Fret end-to-end through real external downstream ecosystem bridges (`fret-bevy` and a real volunteer downstream application/editor integration receipt).

---

## 1. Execution Tracks

### Track `19a` — Public API Surface Audit, `compile_fail` Boundary Guards & Safety Sign-Off
- Audit every `pub` type, trait, method, and re-export across `fret-render`, `fret-core`, `fret-data`, `fret-base`, `fret-wgpu`, `fret-cpu`, `fret-canvas`, `fret-inspector`, `fret-devtools`, `fret-a11y`, and `fret-host`.
- Demote accidental internal exports to `pub(crate)` / private, add `#[non_exhaustive]` on evolving enums/structs, enforce `#![warn(missing_docs)]` on public core crates, and add **`compile_fail` boundary contract doctests** (mirroring `dockspace::public_boundary_contracts`) ensuring internal reducers, patch internals, and private arena details stay inaccessible under all feature combinations.
- Complete a human-verified line-by-line core audit confirming `#![forbid(unsafe_code)]`, ABI layout tests (`DrawList`, `QuadInstance`, `GlyphInstance`, `GpuClip`), and `.fret` KDL v2 grammar stability.

### Track `19b` — Optional Typed Action Payload Schemas (`fret-bindgen` + `fret-lsp`)
- Allow `.fret` files to declare optional static payload schemas for named `Action`s.
- Validate statically known `arg` shapes at compile time in `fret-data` / `fret-tooling` / `fret-lsp`, and generate strongly-typed zero-overhead Rust decoders and dispatch enums in `kits/fret-bindgen` while keeping the underlying runtime `UiValue` ABI 100% compatible with dynamic hosts.

### Track `19c` — External Tier-1 Engine Bridges & Real Downstream Integration Receipt
- **Separate-repo `fret-bevy` bridge**: Build in an external repository depending strictly downward on Fret's public crates — sharing Bevy's `wgpu::Device`, `wgpu::Queue`, and HDR/MSAA targets with zero readback, bridging asset hot reload and reflection, and publishing an explicit adjacent-`wgpu` compatibility matrix.
- **Public downstream trial & upgrade receipt**: Integrate Fret into a real non-trivial downstream application/workbench (outside Fret's repo), exercising first embed, custom controls, asset hot reload, `fret drive` verification, and a transactional `fret upgrade` — publishing an honest engineering receipt of every friction point discovered and folding fixes back into Fret.

---

## 2. Mandatory Acceptance Criteria

- Every public core crate passes `#![warn(missing_docs)]`, `compile_fail` internal-boundary tests across `--all-features`, and static `DrawList` / POD ABI layout verification.
- Optional Action Payload Schemas pass compile-time mismatch diagnostics in `fret check` / `fret-lsp`, round-trip `fret-bindgen` typed decode tests, and dynamic `UiValue` interoperability tests.
- External `fret-bevy` bridge and real downstream integration receipt demonstrate clean downward-only dependency usage with zero private internals required.
- All [shared plan checks](README.md#shared-non-negotiable-invariants-every-plan) and full `--locked` packaging smoke pass 100%.
