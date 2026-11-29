# Cross-framework workloads

Run from the repository root with Python 3.11 or newer and a Rust toolchain compatible with the
bench lockfile. egui 0.37 requires Rust 1.95 or newer. Fret uses a native wgpu adapter. GPUI uses
`test-support` and needs Xcode with the Metal toolchain installed on macOS. Slint uses the runtime
interpreter and software renderer. The isolated lockfile pins the measured versions.

```bash
python3 benches/fret-bench/run.py --samples 128 --warmup 16 --jobs 4
```

The command runs one executable at a time, with a fresh process for each workload. It writes
[`RESULTS.json`](RESULTS.json) and [`RESULTS.md`](RESULTS.md). For a quicker smoke run:

```bash
python3 benches/fret-bench/run.py --reuse --framework egui --samples 4 --output target/egui-smoke
```

| Case | Operation |
| --- | --- |
| B1 | Update one tile's fill in a 100 × 100 grid with a label on every fifth tile. |
| B2 | Alternate `A` / `AA` in one contained cell of the same grid. |
| B3 | Move one selection in a list of 10,000 rows. |
| B4 | Continuously scroll 100,000 variable-height rows and a 2D grid. |
| B5 | Alternate viewport width between 960 and 992 with 500 nested Flex/Grid nodes and wrapped text. |
| B6 | Flush a 1,000-node reactive diamond graph with an equality cutoff. |
| B7 | Make a one-line authoring edit in a 500-node view and apply it to the live UI. |

Wall-clock CPU values use nearest-rank quantiles over the timed phase of each frame. The Rust
allocator counts allocations on the sampling thread within that phase. Draws and uploads are
maxima per sample from GPU-capable adapters. A dash indicates counters unavailable in the timed
phase. RSS is the whole process after the last sample. Phase descriptions explain which backends
perform layout, rendering, or host work, so the timings can be compared on that basis.

Build metrics use a fresh target directory per framework, warmed dependency downloads, release
optimization, symbol stripping, and Cargo incremental compilation enabled in both builds. The
second build changes the same one-line revision constant used by each executable's JSON output.
B7 measures runtime authoring and UI update latency independently of the Rust build timings.

Fret B1 exercises the existing synchronous staging path and checks zero allocations on every
sampled frame. The B6 sequence alternates full propagation with an early cutoff. Its tail
percentiles show the full propagation cost. B7 reports combined parsing and reconciliation.
Tuning GPU pin lifetime, external texture batch breaks, or draft cloning requires measurements
that isolate those costs under [ADR-0010](../../docs/adr/0010-performance-registries-and-non-goals.md).
