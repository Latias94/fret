# Fret companion kits

This workspace contains opt-in extensions for Fret 0.2. The root release builds the seven core
crates. Table and grid are hostless and expose their data/layout results to `.fret` skins or
caller-owned views.

| Crate | Purpose |
| --- | --- |
| `fret-table` | Filter, sort, group, and expand records, then virtualize and pin rows and columns. |
| `fret-grid` | Virtualize responsive lanes or a dual-axis matrix with sticky categories and typed item transfers. |
| `fret-test` | Pump a deterministic clock, drive real Fret input, inspect semantics and actions, and capture sRGB PNG fixtures. |
| `fret-derive` | Derive inspector schemas and typed field get/set bridges from Rust structs. |
| `fret-bindgen` | Generate host path and action handles from the `.fret` manifest. |
| `fret-fluent` | Resolve localizer bindings against Fluent messages and attributes. |

## Virtualization engine evaluation

The workspace pins `virtualizer` and `virtualizer-adapter` 0.4.0. Both published crates declare
`#![forbid(unsafe_code)]`. The WASM compile gate includes both through `fret-grid`. The repeated
point-resize test alternates between sizes of one pixel, intermediate values, and `u32::MAX`.
It checks exact `u64` prefixes and lookup at both sides of each row boundary on every resize.

| Capability | 0.4.0 behavior |
| --- | --- |
| Variable sizes | Exact integer `u32` sizes and `u64` offsets. Fractional Fret metrics use `VirtualAxis`. |
| Lanes | The cross extent is viewport metadata. Grouping entries into lanes uses Fret's `VirtualAxis`. |
| Sticky headers | The range extractor can include a header index. Its geometry remains at the natural offset. `VirtualAxis` handles sticky placement and push-off. |
| Pinned indices | `IndexEmitter::emit_pinned` retains indexes in the emitted window. Fret computes the pinned bands and their placement. |
| End anchor | `Align::End` is a scroll command. The adapter's saved anchor tracks the first visible key. `VirtualAxis` provides ongoing `ScrollAnchor::End` compensation during resize and growth. |

The table and grid combine upstream integer-axis virtualization with Fret geometry for the
remaining capabilities. The executable evidence is in
[`fret-grid/tests/upstream_gate.rs`](fret-grid/tests/upstream_gate.rs).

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

The default `golden` feature uses a native offscreen `wgpu` adapter. Tests with this feature need a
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
