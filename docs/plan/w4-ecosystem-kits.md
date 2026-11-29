# Plan `W4` (Post-`0.2.0` Ecosystem Roadmap): Companion Kits & Real-World Adoption (`E1`–`E3`)

- **Status**: `[ROADMAP]` (executes **outside** the frozen 6-crate core workspace after `0.2.0` ships)
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md)

---

## Guiding Law

Fret's 6 core crates (`fret-render`, `fret-core`, `fret-data`, `fret-wgpu`, `fret-widgets`, `fret-host`) remain permanently lean (`≤ 27,500 LOC`, `≤ 5` WGSL, `≤ 12` primitives, zero `syn`/`quote`/`proc-macro2`, zero engine deps). Every milestone below ships as a **separate Tier-1 companion crate** built purely on Fret's public seams, with `wgpu` glue isolated in optional `*-wgpu` sub-crates so kits stay backend-independent.

---

## Milestone `E1`: Developer Ergonomics & Flutter-Grade Testing Kits

1. **`fret-derive`** (opt-in proc-macro crate):
   - `#[derive(UiReflect)]` supporting `#[fret(type_name, prefix, label, category, min, max, drag_speed, read_only, skip)]`, emitting `impl fret_data::UiReflect` with zero runtime overhead.
2. **`fret-bindgen`** (CLI + optional `build.rs` helper — **manifest-only**):
   - Reads `UiBlueprint::extract_manifest()` from `.fret` files and emits compact ~30-line `PathKey<T>` + `ActionId` handle structs.
   - Only rewrites generated `.rs` files when `extern`/`action` signature hashes change — layout/style/animation `.fret` edits keep **0ms hot-reload** with zero Rust recompiles.
3. **`fret-test`** (standalone `[dev-dependencies]` harness):
   - Promotes `crates/fret-wgpu/tests/support/{headless,golden}.rs` into a reusable downstream testing crate with deterministic virtual clock (`pump`, `pump_until_settled`), `Finder`, `warn_if_missed` hit-test verified clicks/drags, multi-device IME/Gamepad/3D-ray drivers, 4-level assertion pyramid (L1 semantics/a11y/stale-paint, L2 Undo/cue isolation, L3 CI counter/alloc/`batch_breaks` budgets, L4 optional `--features wgpu-goldens` PNG diffing), and an ~90-LOC `ddmin` repro shrinker.

---

## Milestone `E2`: Themes, Localization & AI/Automation Kits

4. **`fret-themes`** (pure `.fret` asset packs):
   - Canonical theme packs implementing all 36 tokens of the Canonical Semantic Token Contract (`ADR-0009`): `editor-dark`, `editor-light`, `high-contrast`, plus reusable game HUD presets (`hud-scifi`, `hud-rpg`) delivered via `AssetBytes::Static` / `@fret-themes/...` URIs.
5. **`fret-fluent`** (localization adapter):
   - Zero-alloc `impl fret_data::Localizer` backed by `fluent-rs` (`FluentBundle::write_pattern`), supporting CLDR plural rules, attributes, Unicode BiDi isolation marks, and `.ftl` hot-reload.
6. **`fret-mcp`** (AI Agent & DevTools bridge):
   - Thin ~250-LOC MCP / WebSocket server over `UiTree::snapshot(SnapshotMode::Agent)`, `UiAction` (`ChangeSource::Agent`), `SemanticsFlags::CONFIRM_REQUIRED` approval gates, and `BlueprintDraft` `PatchOp` streaming with `Vec<ValidationIssue>` self-repair loops.

---

## Milestone `E3`: Heavy Domain Canvases & Engine Adapters

7. **`fret-nodes`** (Node / Shader / Animation-State-Machine Graph):
   - Infinite pan/zoom canvas via sparse `Transform2d`, `.fret`-themed node cards & ports, zero-lag post-layout pin coordinates, and single-draw batchable `MaterialDesc` anti-aliased Bezier wires + procedural dot/grid background (`fret-nodes-wgpu` optional shader glue).
8. **`fret-table` & `fret-grid`** (Heavy Data Views):
   - Multi-column resizable/sortable `VirtualTreeTable` (frozen columns + sticky headers) and 2D virtualized asset/inventory `VirtualGrid`, built cleanly on `fret_widgets::virtual_list::{VirtualAxis, NodePool}` + `SelectionModel` + `DragSession`.
9. **Engine Adapters (`fret-nara`, `fret-bevy`, `fret-spine`)**:
   - Reference host adapters implementing `nara`'s `SharedGpuContext` + `WgpuImageOutput` leases + 4-stage click arbitration, Bevy ECS render/picking bridge, and offscreen/vertex-pulled Spine2D UI integration.
