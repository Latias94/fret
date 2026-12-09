# Plan 23: Route Ω `@fret(1)` Language, Binary ABI (`v1.0-final`) and Runtime Cutover

> **Status**: Active (`feat/omega-v1`)
> **Authoritative Specs**:
> - [Core Language and Layout Specification (`v1.0-final`)](../fret-language-spec.md)
> - [Package Manifest, Binary Container ABI, and Mod Evolution Specification (`v1.0-final`)](../fret-pkg-abi-spec.md)

## Engineering Principles & Hard Gates

1. **Pragmatic Performance Tiering**:
   - **Hard Invariants**: `#![forbid(unsafe_code)]`, zero runtime panics, zero `NaN`/`±Inf` entering Taffy or `DrawList`, hot-column SoA + pooled indices (never per-node `HashMap`/`String`/pointer forests), single-pass layout, `O(1)` single-node style matching, two-level `Secret` firewall, zero-trust `.fretb` verification, and **zero global allocator calls (`malloc`/`free`) on warmed steady-state frames** (dynamic strings write via `core::fmt::Write` into reused `UiTree.frame_scratch_bytes` and pass `8 B` `Copy` `StrRef` handles; cold mount / peak growth / long text buffer growth may allocate normally).
   - **Benchmark-Guided Anti-Regression Guardrails**: `<= 8.35 MB / 8.60 MB` retained tree memory and `~200 KiB` Route Ω delta act as structural anti-regression guardrails—not micro-bit-packing dogma. Prefer clean lossless `f32` SoA columns where clarity and precision beat bit-packing unless L2/L3 benchmarks prove a win.
2. **Taffy Encapsulation & 6-Probe White-Box Canary Suite**:
   - Zero `taffy::*` re-exports in public host APIs (`ViewportMetrics.direction` uses `fret_core::Direction { Ltr = 0, Rtl = 1 }`).
   - Exact version pin `taffy = "=0.16.1"` with `default-features = false, features = ["std", "flexbox", "grid", "calc"]`.
   - Dedicated `crates/fret-core/tests/taffy_invariants_canary.rs` verifying all 6 white-box assumptions in `< 50 ms` on every CI run.
3. **Delegation & Boundary Discipline**:
   - Register every new crate (`crates/fret-loader`) in root `Cargo.toml` and `tools/check_boundaries.py`.
   - High-cyber binary/sandbox/crypto/security validation (`fret-loader`, two-level `Secret` audit) receives line-by-line review and adversarial regression tests; cohesive low-cyber waves execute via isolated worktrees (`--no-incremental --target-dir <worktree>/target`, keeping `sccache` active).

## Execution Waves

```mermaid
flowchart TD
  W0["Wave 0: English Specs & Plan Cutover (Done)"] --> W1A["Wave 1A: fret-syntax Route Omega Lexer & Typed CST"]
  W0 --> W1B["Wave 1B: crates/fret-loader Zero-Unsafe .fretb/.fretpak Verifier"]
  W1A --> W2["Wave 2: fret-data Manifest, Two-Level Secret Typechecker, Theme/Skin Compiler & .fretb Emitter"]
  W1B --> W2
  W2 --> W3["Wave 3: fret-core + fret-wgpu/fret-cpu (Direction, StrRef Scratch, ThemeScopePool, SSBO, 12-Pool Watermark, Taffy 6-Probe Canary)"]
  W3 --> W4["Wave 4: fret-base + kits/{fret-bindgen, fret-cli, fret-lsp, fret-tooling}"]
  W4 --> W5["Wave 5: Registries, Examples, GPU Goldens, Fuzz Corpus & Main Merge Gate"]
```

### Wave 1A — `crates/fret-syntax` (Route Ω `@fret(1)` Frontend)
- **Owned**: `crates/fret-syntax/`
- **Scope**:
  - Frozen lexical envelope (`§1.1`–`§1.2`): UTF-8 BOM, Bidi/zero-width/C0/C1 rejection, nested block comments (`HardNL` when multi-line in `Hard` mode, `E105`), closed 22 reserved words (`V`, `T`, `BindableV`, `SymId`, `MemberId`), whole-word `COLOR` (`E103`) and 16 closed numeric unit suffixes (`E104`), balanced-delimiter `f"..."` with `FMT_PRECISION`, `?.` maximal munch, `>=` / `>>=` angle-list splitting.
  - Complete self-contained 122-production lossless typed CST parser (`§1.3`–`§1.4`) obeying the 4-delimiter `nl_mode` stack and 9 exact LL(2) points, zero `Trees` token soup for `@fret(1)` (tolerant `TokenTree` only for unknown `@fret(N)`).
  - Full unit test matrix parsing all 3 production exemplars (`StudioWorkbench`, `InventoryTransfer` + `@mod override` + `StreamerLobbyBadge`, `PhantomHud`) round-trip losslessly, plus negative tests for `E103`/`E104`/`E105`/`E108` and lookahead boundaries.

### Wave 1B — `crates/fret-loader` (Zero-`unsafe` `.fretb` / `.fretpak` Container Verifier)
- **Owned**: `crates/fret-loader/` (+ workspace registration in `Cargo.toml` and `tools/check_boundaries.py`)
- **Scope**:
  - Hostless `#![forbid(unsafe_code)]`, zero-panic, zero-ambient-I/O crate depending solely on `core`/`std` (no `fret-syntax`, no `taffy`, no `wgpu`).
  - Full implementation of `docs/fret-pkg-abi-spec.md` `§3`–`§5`: `SafeBytes`, `verify_fretpak_envelope`, `verify_fretb_envelope`, `StaticAdmissionSummary::decode_48b`, `check_mod_admission_and_semver`, `verify_static_rgba_slot`, `verify_mod_motion_timing`, `InkSlotId` & `verify_and_relocate_rom_ink`, `TextStyleTokenSlots::decode_verify_and_relocate`, frozen `TypeId(0..=21)` & `builtin_coarse_ty`, `verify_type_table` (non-recursive `O(N+E)` acyclicity + fixed-point taint), `relocate_type_id`, `ImportedTokenSlotDesc` & `verify_imported_token_slot`, `verify_flat_expr_dag_directory`, `verify_single_flat_expr_dag` (all 32 opcodes `0x01..=0x20`, `ABI-R7-1`..`R7-4`, `ABI-F1`..`F4`), plus `0x0A HostBusBindings` 5-table parser (`EntryPortDesc`) and 12-pool `PoolRelocationBase`.
  - Complete adversarial test suite (including all round 1–7 & `ABI-F1`–`F4` penetration PoCs) + `wasm32-unknown-unknown` target check.

### Wave 2 — `crates/fret-data` (Manifest, Semantic Linker, Two-Level `Secret`, `.fretb` Emitter)
- `fret.toml` / `fret.lock` exact-case discovery (`E601`), `[exports]`/`[fonts]`/`[assets]`/`[i18n]`/`[lints]` (`E602`–`E607`), three-role `library|app|mod` checks (`E507`, `E615`, `E616`).
- Two-level `Secret<U>` / `ContainsSecret(τ)` monomorphized taint audit (`E501`, `E506`), expression-level `Theme` inheritance (`E409`, `E413`), pure-static `Skin`/`Keyframes` (`E504`, `E505`, `E416`, `E417`), three-state `inout` & HIR `<=>?` spine stripping (`E407`, `E414`, `E415`), `E410` slot cardinality & repetition, `E412` strict-subset forwarding, `HostSchemaHash` / `TargetPkgIdHash`, and deterministic `.fretb` / `.fretpak` emission validated round-trip by `fret-loader`.

### Wave 3 — `crates/fret-core`, `crates/fret-render`, `crates/fret-wgpu`, `crates/fret-cpu`
- Pin `taffy = "=0.16.1"`, introduce `fret_core::Direction` (zero `taffy::*` leakage), add `crates/fret-core/tests/taffy_invariants_canary.rs` (all 6 white-box probes).
- Land `StrRef` + `frame_scratch_bytes` zero-alloc steady-state string formatting, 8 B/node 11-property typography inheritance + leaf `TextLeafPayload`, four-state `InkSlotId`, `ThemeScopePool(u16)` + `LexicalScopeFrame` + `SUBTREE_USES_THEME_GEOM`, single-pass `@portal`/`@anchor_to` overlay plane, `split_scope` 9-slot anti-ghosting, `IS_EXITING_SNAPSHOT`, 12-pool Mod mount/rollback & `ModRuntimeLedger`, and `(TemplateId, ThemeContextId)` `PaintPayloadBuffer` SSBO in `fret-wgpu` / `fret-cpu`.

### Wave 4 & Wave 5 — `fret-base`, `kits/*`, `registries/`, `examples/`, and Full Gate
- Update `fret-base`, `fret-bindgen` (5-table `0x0A` including `EntryPortDesc`), `fret-cli`, `fret-lsp`, `fret-tooling`, and `fret-test` to Route Ω `@fret(1)` and `.fretb` ABI v1.
- Migrate `registries/`, `kits/fret-ui-assets`, and `examples/` to Route Ω `.fret`, run full workspace/kits/fuzz/GPU-golden/WASM/boundary/doc gates, and merge to `main`.
