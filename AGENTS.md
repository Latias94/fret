# Fret Agent Instructions

## Verification

Run these commands before committing to `main` (root `--workspace` excludes `kits/` and `fuzz/`):

```bash
cargo test --workspace
cargo test --manifest-path kits/Cargo.toml --workspace
cargo test --manifest-path fuzz/Cargo.toml --locked --test corpus
python3 tools/check_boundaries.py
python3 tools/check_docs.py
```

- Match [CI](.github/workflows/ci.yml) gates across all three workspaces: `cargo fmt --check` (root, `kits/Cargo.toml`, `fuzz/Cargo.toml`), Clippy (`-D warnings`), `wasm32-unknown-unknown`, `RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps`, and `python3 -m unittest tools/test_check_boundaries.py` when changing boundary rules (pass `CARGO_NET_OFFLINE=true` for offline `tools/check_boundaries.py`).
- **Fix Once, Ratchet Forever.** Lock systemic authoring, styling, layout, ABI, or boundary fixes into a matching `fret check` lint, `fret fmt --check` rule, `fret semver-check` gate, `fret preview --check` oracle, `check_boundaries.py` check, or `fret-test` matrix case in the same change.
- Mirror every add, edit, or delete across `registries/{fret-ui-app,fret-ui-studio,fret-ui-icons,fret-ui-game,recipes/hud,stories}` byte-for-byte into `kits/fret-ui-assets/assets/`, then run `cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --test parity`.
- For layout or Taffy changes, run `cargo test -p fret-core --test taffy_invariants_canary`; for rendering or skin changes, run [CI](.github/workflows/ci.yml)'s real-GPU `gpu-goldens` checks (`cargo test --locked -p fret-wgpu --test pixel_tests`, `cargo test --locked --manifest-path kits/Cargo.toml -p fret-ui-assets --features registry-goldens --test pixel_goldens`, plus `wave5c_upload_scroll` and `wave6_plan15a`), inspect rendered PNGs and diffs visually, and verify heap, allocation, and ABI budgets.
- Consolidate mount and reload options into typed config structs consumed via exhaustive destructuring on reload/rebuild paths, and cover every security or budget tightening helper with monotonicity tests.

## Boundaries

- Inject time and assets into hostless and renderer crates; keep ambient clocks, filesystem I/O, windows, event loops, and native accessibility adapters in the host.
- Keep one `@fret(1)` v1 pipeline (`fret-syntax` -> `fret-compiler` -> zero-`unsafe` `fret-loader` `.fretb`/`.fretpak` verification -> `fret-data`), one headless control contract (`CONTROL_TAGS` / `BaseRuntime`), and one `DrawList` ABI for CPU and GPU; reload assets in place using canonical `v1` names without legacy or cross-version compatibility forks.
- Enforce `#![forbid(unsafe_code)]` and zero panics across core runtime, compiler, and binary loader paths (guard untrusted inputs and non-finite floats explicitly). Mutate retained SoA state in place with `0 B` global heap allocation on warmed steady-state frames (reuse scratch arenas / `StrRef` rather than per-node `HashMap`/`String` or whole-tree scans).
- Enforce the two-level `Secret<T>` firewall end to end: prevent outer-secret values from driving control flow, public actions/writes, Mod packages, or intrinsic text-layout geometry.
- Keep interaction in headless controllers; express visual styling via pure-static `skin` + single-node `O(1)` `when` predicates, `as export part` capability masks, and `@theme` scopes over read-only visual projections; route domain engines and stylized shaders through host extension seams.
- Encapsulate `taffy = "=0.16.1"` strictly inside `fret-core` (minimal features, no `taffy_tree` or `block_layout`); expose zero `taffy::*` types in public Rust, C++, or FFI APIs (use `fret_core::Direction`).
- Keep datetime libraries out of `crates/` and `chrono` out of all Fret workspaces (`crates/`, `kits/`, `fuzz/`); reserve `jiff` (`default-features = false`) for civil dates in `kits/fret-datetime`.
- Treat `repo-ref/` as read-only reference material outside the Cargo dependency graph.

## Read for the Change

- **Runtime APIs, ABI budgets, or lifecycle changes**: read [Core Contracts](docs/contracts.md).
- **Layering, subsystem topology, or ownership**: read [Architecture](docs/architecture.md) and the owning [ADR](docs/adr/README.md).
- **Controls, skins, or capability placement**: read [ADR-0002](docs/adr/0002-capability-placement.md) and [ADR-0012](docs/adr/0012-skin-agnostic-controls.md).
- **Component UX defaults, visual/style debugging, or per-component audits**: read [Component Craft Standards](docs/component-craft-standards.md) and follow [the component craft skill](.agents/skills/fret-component-craft/SKILL.md); record systemic authoring or styling traps as DSL lint/oracle candidates in Section 5.
- **Editing or validating `.fret` files**: read the frozen [`@fret(1)` language specification](docs/fret-language-spec.md) and the [authoring skill](.agents/skills/fret-authoring/SKILL.md).
- **Package manifests (`fret.toml`), `.fretb`/`.fretpak` binary ABI, or Mod sandboxing**: read the frozen [Package & Binary ABI Specification](docs/fret-pkg-abi-spec.md).
- **Planned tracks and acceptance criteria**: read the [plan index](docs/plans/README.md).
