# Fret companion kits

This workspace contains opt-in extensions for Fret 0.2.0. The root release builds the seven core
crates. Table and grid are hostless and expose their data/layout results to `.fret` skins or
caller-owned views.

| Crate | Purpose |
| --- | --- |
| `fret-table` | Filter, sort, group, and expand records, then virtualize and pin rows and columns. |
| `fret-grid` | Virtualize responsive lanes or a dual-axis matrix with sticky categories and typed item transfers. |
| `fret-test` | Pump a deterministic clock, drive real Fret input, inspect semantics and actions, and capture sRGB PNG fixtures. |
| `fret-derive` | Derive inspector schemas and typed field get/set bridges from Rust structs. |
| `fret-bindgen` | Generate host path and action handles from the `.fret` manifest. |
| `fret-cli` | Check `.fret` projects, generate handles, convert tokens, and validate Fluent catalogs. |
| `fret-fluent` | Resolve localizer bindings against Fluent messages and attributes. |
| `fret-ui-assets` | Embed the official App, Studio, and icon registries. |

## Virtualization

Both kits use `fret_widgets::virtual_list::VirtualAxis` for fractional sizes, lanes, sticky headers,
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
directory. Enable `widgets` to include the optional built-in widget driver.

The standalone DragNumber and CurveEditor tests use the same public input, semantic, and
material APIs available to external widget authors. The `golden`-only build renders CurveEditor
without a `fret-widgets` dependency. The CPU-only build exercises the external controllers and
their session behavior.

```bash
cargo test --manifest-path kits/Cargo.toml --no-default-features -p fret-test
cargo test --manifest-path kits/Cargo.toml --no-default-features --features golden -p fret-test
```
