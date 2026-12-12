# Fret companion kits

This workspace contains 15 opt-in companion crates for Fret.
Table and grid are hostless and expose their data and layout results to `.fret` skins or
caller-owned views. [Companion workspace manifest](Cargo.toml) · [Root workspace manifest](../Cargo.toml)

| Crate | Purpose |
| --- | --- |
| `fret-bindgen` | Generate host path and action handles from `.fret` modules and manifests. |
| `fret-cli` | Check, format, build, preview, stress-test, and patch `@fret(1)` projects, convert tokens, and validate Fluent catalogs. |
| `fret-datetime` | Civil calendar and date-range models backed by `jiff` (outside `crates/`). |
| `fret-derive` | Derive inspector schemas and typed field get/set bridges from Rust structs. |
| `fret-dockspace` | Multi-pane docking layout and tab-group persistence for studio workbenches. |
| `fret-fluent` | Resolve localizer bindings against Fluent messages and attributes. |
| `fret-game` | Game-oriented HUD, inventory, cooldown, and optional node-graph helpers. |
| `fret-graph` | Retained node-graph canvas, wiring, and minimap interactions. |
| `fret-grid` | Virtualize responsive lanes or a dual-axis matrix with sticky categories and typed item transfers. |
| `fret-lsp` | Language Server Protocol daemon with diagnostics, hover, completion, and catalog reload. |
| `fret-table` | Filter, sort, group, and expand records, then virtualize and pin rows and columns. |
| `fret-test` | Pump a deterministic clock, drive real Fret input, inspect semantics and actions, and capture sRGB PNG fixtures. |
| `fret-timeline` | Keyframe tracks, scrubber, and range selection for timeline editors. |
| `fret-tooling` | Shared diagnostics, formatting, preview oracles, project catalogs, and AI patch planning. |
| `fret-ui-assets` | Embed the official `@fret_ui/*` App, Studio, Game, HUD recipe, icon, and story registries. |

## Virtualization

Both kits use `fret_base::VirtualAxis` for fractional sizes, lanes, sticky headers,
pinned indices, and scroll anchors. Row keys and selection follow `fret_core::behaviors`; recycled
nodes follow the same input, focus, and semantics lifecycle as the rest of the retained tree.

```bash
cargo test --manifest-path kits/Cargo.toml --workspace
cargo clippy --manifest-path kits/Cargo.toml --workspace --all-targets -- -D warnings
cargo check --manifest-path kits/Cargo.toml --target wasm32-unknown-unknown -p fret-table -p fret-grid
```

## Headless testing

`FretTester::mount` uses the production `.fret` reconciler. `pump` settles data bindings, advances
virtual time, and runs the retained layout and paint passes. `Finder` can combine key, test ID,
role, label, and ancestor queries. Hit-tested gestures report intercepted or out-of-viewport
targets before sending events. `take_output` exposes the action and cue channels independently.
`Budget` checks frame counters and caller measurements. The `allocations` feature adds a
thread-local allocation counter that installs a process-global allocator.

The opt-in `golden` feature uses a native offscreen `wgpu` adapter. Tests with this feature need a
hardware or software adapter. `FRET_UPDATE_GOLDENS=1` recaptures PNG fixtures explicitly. On a
pixel mismatch, `match_golden` saves the expected, actual, and difference images to a diagnostics
directory. The harness always drives the Base controls attached to its mounts.

The standalone DragNumber and CurveEditor tests use the same public input, semantic, and
material APIs available to external widget authors. The CPU-only build exercises the external controllers and
their session behavior. The `golden` feature adds CurveEditor rendering checks.

```bash
cargo test --manifest-path kits/Cargo.toml --no-default-features -p fret-test
cargo test --manifest-path kits/Cargo.toml --no-default-features --features golden -p fret-test
```
