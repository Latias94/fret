# Plan 19: Public API Hardening, Typed Action Schemas & Downstream Ecosystem Bridges

- **Priority**: P1 (executes strictly after Plan 18 clears all architectural and state-machine debt).
- **Status**: Planned ([execution index](README.md#plan-index-by-priority))
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-runtime.md), [ADR-0002](../adr/0002-capability-placement.md), [ADR-0003](../adr/0003-fret-source-model.md), [ADR-0006](../adr/0006-reactive-state.md), [ADR-0011](../adr/0011-host-settled-edits.md), [ADR-0021](../adr/0021-shared-drawlist.md), [ADR-0024](../adr/0024-validated-tooling.md)
- **Crates & Paths**: All root `crates/*`, `kits/fret-derive`, `kits/fret-bindgen`, `kits/fret-tooling`, `kits/fret-cli`, `kits/fret-lsp`, `docs/contracts.md`, `docs/engine-integration.md` (plus separate external bridge repositories)

---

## Goal

Lock down Fret's public Rust APIs, `.fret` grammar/ABI, and `DrawList` binary layout after Plan 18's debt clearance, add optional strongly-typed Action Payload Schemas to `fret-bindgen`, and prove Fret end-to-end through real external downstream ecosystem bridges (`fret-bevy` and a real volunteer downstream application/editor integration receipt).

---

## 1. Execution Tracks

### Track `19a` — Public API Surface Audit, `compile_fail` Boundary Guards & Safety Sign-Off
- Audit every `pub` type, trait, method, and re-export across `fret-render`, `fret-core`, `fret-data`, `fret-base`, `fret-wgpu`, `fret-cpu`, `fret-canvas`, `fret-inspector`, `fret-devtools`, `fret-a11y`, and `fret-host`.
- Demote accidental internal exports to `pub(crate)` / private, add `#[non_exhaustive]` on evolving enums/structs, enforce `#![warn(missing_docs)]` on public core crates, and add **`compile_fail` boundary contract doctests** (mirroring `dockspace::public_boundary_contracts`) ensuring internal reducers, patch internals, and private arena details stay inaccessible under all feature combinations.
- Complete a human-verified line-by-line core audit confirming `#![forbid(unsafe_code)]`, ABI layout tests (`DrawList`, `QuadInstance`, `GlyphInstance`, `GpuClip`), and Native `.fret` `@fret(1)` grammar/CST stability (keeping `@fret(N)` strictly scoped to grammar revisions decoupled from crate/registry releases, preserving lossless CST indexing on unknown future `@fret(N)` headers while rejecting strict compilation and publication, and reserving grammar revision bumps exclusively for breaking syntax changes).
- **Public contract & schema unification (before freeze)**:
  1. Unify `host_slot` public identity strictly on non-empty literal `key` across descriptor, validator, `fret-bindgen`, and `fret-tooling` (removing `id` fallback on `host_slot` while preserving `render_slot`'s numeric `id`).
  2. Migrate all remaining `"#id"` string semantic relations in official skins to lexical `NodeRef` (and typed ordered containers for multi-target relations), removing legacy `#` and whitespace splitting from `semantics.rs`, and tighten legacy raw `part` attribute spelling strictly at native node entry points.
  3. Tighten public wire/format boundaries: require explicit `reason` on `UiAction::SetPath` (defining the exact mapping from `14a-core` `EditProposal` to `SetPath` while preserving authored payload shapes and bounding legacy replay cleanly), confine legacy DTCG raw string color `$value: "#rrggbb"` strictly to migration importers, and consolidate `DataStore::bind_defaults`, `style_fact_type`, and `virtual_item_key` against verified downstream contracts.
  4. Publish one canonical author type-name table shared across source lowering, descriptors, and `fret-bindgen` (resolving `I64/U64/F64` vs `Int/u64/Number` duality), and promote `try_set_field -> Result<(), FieldRejection>` as the primary reflection write seam.
  5. Share wire-value validation and JSON key-order/escaping primitives across `fret-data` and `fret-bindgen`; generate expression intrinsic docs and VS Code tag highlights from the single authoritative compiler/catalog metadata; make `@story` the single source of story identity (removing duplicate JSON comment metadata).

### Track `19b` — Typed Action Wire Envelopes, Bindgen Decoders & Optional `UiViewModel` Derive (`kits/fret-bindgen`, `kits/fret-derive`, `kits/fret-lsp`)
- Harden Native `.fret` typed `action` declarations and the exact `ActionWireEnvelope` contract (`NoPayload` vs `Payload(Null)` vs `Payload(value)` + schema-guided `{"$u64": "..."}` exact unsigned wire encoding + typed `Map<T>` wire codecs + explicit JS/WASM host 53-bit `Int` precision guardrails so web hosts never lose integer precision through bare `JSON.parse`) end-to-end across `fret-data`, `fret-tooling`, `fret-lsp`, and `kits/fret-bindgen`.
- Maintain a curated **zero-shot AI authoring evaluation corpus** alongside `skills/fret-authoring/SKILL.md` and `fret-lsp` quick-fixes to measure and minimize first-attempt `.fret` authoring errors by Coding Agents.
- Generate strongly-typed zero-overhead Rust decoders, dispatch enums, and grouped single-source ViewModel path binders in `kits/fret-bindgen` (preventing large-app glue-code explosion across 500+ fields and eliminating incentives to bypass typed paths with raw JSON strings) while preserving 100% dynamic `UiValue` host interoperability and identifier collision diagnostics.
- Preserve the strict three-tier reflection boundary — neutral `UiSchema`/`UiReflect` contract in `fret-data`, optional proc-macros in `kits/fret-derive`, and external engine reflection bridges (e.g., `bevy_reflect` in `fret-bevy`, never coupling engine ECS components to Fret macros) — and complement `.fret -> Rust` `fret-bindgen` with a **separate** optional `#[derive(UiViewModel)]` macro in `kits/fret-derive` (kept strictly distinct from `#[derive(UiReflect)]` so HUDs and fixed panels never pay dynamic Inspector `UiSchema`/`FieldMeta` overhead): generating prefix-scoped `sync_to_store` batch binders over `UiValueCodec`/`PathKey<T>` with value-equality short-circuiting / per-field dirty checks (so per-frame game HUD calls incur zero downstream propagation or recomputation on unchanged fields) and exporting a static `extern` schema manifest verifiable by `fret check` and `fret-lsp`.

### Track `19c` — Non-`wgpu` C ABI (`fret-ffi`) & External Downstream Ecosystem Bridges
- **Non-`wgpu` engine embedding (`fret-ffi` dedicated C ABI boundary crate over DX12 / Vulkan / RDG)**:
  - Keep the root Fret workspace permanently `#![forbid(unsafe_code)]` exposing safe Rust slice APIs; isolate all C ABI exports, `extern "C"` symbols, and external pointer lifetime validation strictly inside a dedicated boundary crate (`fret-ffi`, explicitly scoped outside the root workspace's hostless `forbid(unsafe_code)` set).
  - Derive the stateless 4-slice `FretRenderPacket` directly from the same canonical `DrawList` (zero OOP callbacks, RenderGraph Setup/Execute friendly): (1) shelf-merged `FretAtlasOp[]` with DX12 256-byte aligned `row_pitch` staging bytes; (2) `FretTransientDesc[]` with `[first_pass_idx, last_pass_idx]` aliasing lifetimes; (3) flat `FretPassDesc[]` separating `FRET_PASS_COPY_RECT` outside `FRET_PASS_GRAPHICS` + in-pass `FRET_CMD_HOST_RENDER_SLOT` 3D sandwich; (4) single `instance_ssbo` + build-time `naga` cross-compiled HLSL/SPIR-V/MSL module headers.
  - Expose 3-channel 120Hz zero-copy FFI sync: Channel A `#[repr(C)]` shared telemetry + SIMD cache-line diff + `0.05px` deadzone routing `Transform2d` updates through the tree's geometry invalidation entry (preventing render/hit divergence while still bypassing Taffy layout); Channel B windowed virtual-row pull (`pull_virtual_rows`); Channel C binary TLV patch tape + 3-tier strings (`SymbolId(u32)` / Fret-formatted numbers / `simdutf8` + 64-bit hash short-circuit + `FrameStringArena`) + zero-alloc `Vec<FretActionPod>` + `action_str_tape` verified to preserve relative edits, rejection receipts, and replay parity identically between Rust and C hosts.
- **Separate-repo `fret-bevy` bridge**: Build in an external repository depending strictly downward on Fret's public crates — sharing Bevy's `wgpu::Device`, `wgpu::Queue`, and HDR/MSAA targets with zero readback, bridging asset hot reload and reflection, and publishing an explicit adjacent-`wgpu` compatibility matrix.
- **Public downstream trial, glue-code audit & README positioning**: Integrate Fret into a real non-trivial downstream application/workbench (outside Fret's repo), exercising first embed, custom controls, asset hot reload, `fret drive` verification, and a transactional Native CST `fret upgrade` — publishing an honest engineering receipt including quantitative glue-code ergonomics (files touched and boilerplate lines per new Undo-capable field) and aligning `README.md` around Fret's hostless engine positioning (clear analogies, real `phantom_hud`/`editor` captures, and an explicit "When NOT to use Fret" section) while folding discovered fixes back into Fret.

---

## 2. Mandatory Acceptance Criteria

- Every public core crate passes `#![warn(missing_docs)]`, `compile_fail` internal-boundary tests across `--all-features`, and static `DrawList` / POD ABI layout verification.
- Typed `ActionWireEnvelope` schemas pass compile-time mismatch diagnostics in `fret check` / `fret-lsp`, round-trip `fret-bindgen` typed decode tests (including `NoPayload`, `Payload(Null)`, and `u64`), and dynamic `UiValue` interoperability tests.
- `fret-ffi` stateless `FretRenderPacket` & 3-channel 120Hz sync ABI pass C-header layout, DX12 256B row-pitch alignment, and zero-alloc telemetry tests; external `fret-bevy` bridge and real downstream integration receipt demonstrate clean downward-only dependency usage with zero private internals required.
- All [shared plan checks](README.md#shared-non-negotiable-invariants-every-plan) and full `--locked` packaging smoke pass 100%.
