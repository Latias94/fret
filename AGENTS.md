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

- Run the format, Clippy (`-D warnings`), and `wasm32-unknown-unknown` checks defined in [CI](.github/workflows/ci.yml) (set `CARGO_NET_OFFLINE=true` when running `tools/check_boundaries.py` offline).
- **Fix Once, Ratchet Forever.** Fix systemic authoring, styling, control-protocol, or boundary bugs with a matching `fret check` lint, `fret preview --check` oracle, `check_boundaries.py` rule, or `fret-test` matrix case in the same change.
- Mirror every add, edit, or delete across `registries/{fret-ui-app,fret-ui-studio,fret-ui-icons,fret-ui-game,recipes/hud,stories}` to the matching folder under `kits/fret-ui-assets/assets/`, then run `cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --test parity`.
- For rendering, layout, or skin changes, run the real-GPU tests in [CI](.github/workflows/ci.yml)'s `gpu-goldens` job (`cargo test --locked -p fret-wgpu --test pixel_tests`, `cargo test --locked --manifest-path kits/Cargo.toml -p fret-ui-assets --features registry-goldens --test pixel_goldens`, plus `fret-wgpu` upload/atlas/shader tests such as `wave5c_upload_scroll` and `wave6_plan15a`), inspect rendered PNGs and diffs visually, and check the applicable heap, allocation, and ABI budgets.
- Consolidate mount/reload options into typed config structs consumed via exhaustive destructuring on reload/rebuild paths, and cover every security or budget tightening helper with monotonicity tests.

## Boundaries

- Inject time and assets into hostless and renderer runtime code; keep ambient clocks, filesystem I/O, windows, event loops, and native accessibility adapters in the host.
- Keep one `.fret` authoring model (`CONTROL_TAGS` / `BaseRuntime`) and one `DrawList` ABI for CPU and GPU; reload assets in place without compatibility forks or binary hot-patching.
- Mutate retained state in place without cloning unchanged subtrees or adding whole-tree validation scans to layout, input, or paint.
- Keep interaction in headless controllers; skins match one node per selector and consume read-only visual projections; domain engines and stylized shaders use host extension seams.
- Keep datetime libraries out of `crates/` and `chrono` out of Fret workspaces (`crates/`, `kits/`, `fuzz/`); reserve `jiff` (`default-features = false`) for civil dates in `kits/fret-datetime`.
- Treat `repo-ref/` as read-only reference material outside the Cargo dependency graph.

## Read for the Change

- **Runtime APIs, ABI budgets, or lifecycle changes**: read [Core Contracts](docs/contracts.md).
- **Layering, subsystem topology, or ownership**: read [Architecture](docs/architecture.md) and the owning [ADR](docs/adr/README.md).
- **Controls, skins, or capability placement**: read [ADR-0002](docs/adr/0002-capability-placement.md) and [ADR-0012](docs/adr/0012-skin-agnostic-controls.md).
- **Component UX defaults, visual/style debugging, or per-component audits**: read [Component Craft Standards](docs/component-craft-standards.md) and follow [the component craft skill](.agents/skills/fret-component-craft/SKILL.md); record systemic authoring or styling traps as DSL lint/oracle candidates in Section 5.
- **Editing or validating `.fret` files**: read the frozen [`@fret(1)` language specification](docs/fret-language-spec.md) and the [authoring skill](.agents/skills/fret-authoring/SKILL.md).
- **Package manifests (`fret.toml`), `.fretb`/`.fretpak` binary ABI, or Mod sandboxing**: read the frozen [Package & Binary ABI Specification](docs/fret-pkg-abi-spec.md).
- **Planned tracks and acceptance criteria**: read the [plan index](docs/plans/README.md).
