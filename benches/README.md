# Fret Benchmarks

## Current Workspace Performance Gates (`0.2.0`)

- **`local_update_10k` (`crates/fret-wgpu/benches/local_update_10k.rs`)**:
  - **Paint-only (`cargo bench -p fret-wgpu --bench local_update_10k`)**: 10,000 visible boxes + 2,000 text nodes; mutate 1 bound color (`DataStore::set`). Gate: CPU p95 **< 0.5 ms**, GPU draw calls **< 10** (observed: 2), steady-frame Rust heap allocations **= 0**.
  - **Contained text edit (`-- --text-edit`)**: reshape 1 label inside a fixed clipping container, including `parley` shaping and full 12k-primitive balanced `BoundsTree` reordering (0 reorder heap allocations).
- **`selector_fanout_10k` (`crates/fret-data/tests/patch.rs`)**:
  - Move `selected_id` in a 10,000-row list. Gate: strictly **2 nodes dirtied** via O(1) value-indexed selector fanout.
- **`hot_reload_of_500_nodes` (`crates/fret-data/tests/patch.rs`)**:
  - Parse + in-place diff/patch of a 500-node `.fret` blueprint. Gate: **< 16 ms** in release with preserved `NodeId`, focus, scroll offset, and input draft.

## Cross-framework workloads

The independent [`fret-bench`](fret-bench/README.md) workspace runs Fret, egui, GPUI, and Slint
against seven workloads. The [measured results](fret-bench/RESULTS.md) include runtime and build
costs with the timed phases recorded for each backend.
