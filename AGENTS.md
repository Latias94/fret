# Fret agent instructions

## Read for the change

- Read the relevant [Core Contracts](docs/contracts.md) section for runtime APIs or lifecycle changes.
- For layering or ownership changes, use the [architecture map](docs/architecture.md) to find the owning [ADR](docs/adr/README.md).
- For controls or skins, read [ADR-0013](docs/adr/0013-modular-layering-skin-agnostic-contracts-and-portable-core.md) for admission and L1–L3 verification with independent skins.
- Before editing or validating `.fret` files, read the [authoring skill](skills/fret-authoring/SKILL.md).
- For planned work, use the owning [plan](docs/plans/README.md) for scope and acceptance criteria.

## Boundaries

- Inject time and assets into hostless and renderer runtime code. Keep ambient clocks, filesystem I/O, windows, event loops, and native accessibility adapters in the host.
- Keep one `.fret` authoring model (`CONTROL_TAGS` / `BaseRuntime`) and one `DrawList` ABI for CPU and GPU. Reload assets in place without compatibility forks or binary hot-patching.
- Mutate retained state in place without cloning unchanged subtrees or adding whole-tree validation scans to layout, input, or paint.
- Keep interaction in headless controllers. Skins match one node per selector and consume read-only visual projections. Domain engines and stylized shaders use host extension seams.
- Keep datetime libraries out of `crates/` and `chrono` out of all workspaces. Reserve `jiff` with default features disabled for civil dates in `kits/fret-datetime`.
- Treat `repo-ref/` as read-only reference material outside the Cargo dependency graph. Consult relevant upstream implementations for large plan units.

## Verification

- Root `--workspace` excludes `kits/` and `fuzz/`. Run affected kit tests with `cargo test --manifest-path kits/Cargo.toml --workspace`. For parser or retained-state changes, replay `cargo test --manifest-path fuzz/Cargo.toml --locked --test corpus`.
- Mirror edits, additions, and deletions in `registries/fret-ui-{app,studio,icons}` to the matching folders under `kits/fret-ui-assets/assets/`. Verify exact parity with `cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --test parity`.
- For rendering, layout, or skin changes, run the relevant `gpu-goldens` commands in [CI](.github/workflows/ci.yml) with a real GPU adapter. Inspect rendered PNGs and any diffs. Check the applicable heap, allocation, and ABI budgets.
- Before committing to `main`, run `cargo test --workspace`, the kits and corpus commands above, `python3 tools/check_boundaries.py`, and the format, Clippy, and WASM checks in [CI](.github/workflows/ci.yml).
