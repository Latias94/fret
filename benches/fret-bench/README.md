# Cross-framework workloads

Run from the repository root with Python 3.11 or newer and a Rust toolchain compatible with the
bench lockfile. egui 0.37 requires Rust 1.95 or newer. Fret uses a native wgpu adapter. GPUI uses
`test-support` and needs Xcode with the Metal toolchain installed on macOS. Slint uses the runtime
interpreter for B1–B7 and rasterizes B1–B5 in software. The isolated lockfile pins the measured versions.

```bash
python3 benches/fret-bench/run.py --framework fret --samples 128 --warmup 16 --jobs 4
```

The command runs one executable at a time, with a fresh process for each workload. It writes
[`RESULTS.json`](RESULTS.json) and [`RESULTS.md`](RESULTS.md) using the verbatim scope emitted by
each executable. Sign-off requires all seven workloads, the full sample count, and GPU draws for
Fret B1, B2, and B4. Use `--allow-skips` for exploratory comparisons with reported skips or
CPU-only Fret B4 results. For a quicker smoke run:

```bash
python3 benches/fret-bench/run.py --reuse --framework egui --allow-skips --samples 4 --output target/egui-smoke
```

| Case | Operation |
| --- | --- |
| B1 | Update one tile's fill in a 100 × 100 grid with a label on every fifth tile. |
| B2 | Alternate `A` / `AA` in one contained cell of the same grid. |
| B3 | Move selection between two visible rows in a 960 × 768 clipped list of 10,000 filled 20 px rows. |
| B4 | Scroll a 100,000-row variable-height list and grid vertically by 29 px per step. Advance the grid horizontally by 37 px per step, reflecting at the horizontal limits. |
| B5 | Alternate viewport width between 960 and 992 with 500 nested Flex/Grid nodes and wrapped text. |
| B6 | Change the input of a 1,000-node reactive diamond graph and evaluate the changed terminal value. |
| B7 | Make a one-line authoring edit in a 500-node view and apply it to the live UI. |

Wall-clock durations use nearest-rank quantiles over each executable's reported phase. The Rust
allocator counts allocations on the sampling thread within that phase. RSS is for the whole
workload process after the last sample. Compare timings with their reported phases in view.

GPU columns report the maximum per sample for Fret B1, B2, and B4 when a native adapter is available.
Draws come from the prepared renderer batches. Upload bytes sum instance and atlas uploads and
exclude uniforms. The JSON also records instance uploads separately. A dash marks an unavailable
counter. Fret B1 requires one or two GPU draws, at most 736,144 instance upload bytes, and zero Rust
allocations through staging after warmup. Replay applies the same cap to total uploads when an
older archive only records the combined counter.
Render-pass recording, submission and the synchronous GPU wait are outside the allocation
check and timing window. Fret B3 checks the exact visible DrawList command count and zero
Rust allocations after warmup through CPU selector flush, layout and draw extraction.

Fret B4 checks that the node pool stays fixed after the first iteration. Its timing includes
windowing, layout, extraction, and a synchronous offscreen submit and GPU wait when available.
A 120 Hz target gives its two panes an 8.33 ms frame budget. GPUI drives vertical scrolling
through its lazily measured `ListState`. After timing Fret B5, a changed-width probe
and a repeated-width probe count layout's text leaf measurements and check the positioned-glyph
cache at the paint width before extraction. The probe uses Fret's public cache lookup and leaves
internal Taffy cache traffic and Parley shaping time outside the counts.

Build metrics use a fresh target directory per framework under the system's temporary directory
and warmed dependency downloads. Set `TMPDIR` to choose its location on Unix. Compiler wrappers
are disabled in the measured builds so a shared cache cannot turn a cold build into a warm one.
The cold build, runtime samples and stripped binary sizes use the standard release profile
with incremental compilation disabled. A separate untimed build enables Cargo incremental
compilation before timing an edit to the one-line revision constant in each executable's JSON output.
B7 measures runtime authoring and UI update latency independently of the Rust build timings.

The runner writes both reports from one measurement set. The archived cross-framework run
includes reported skips. Replaying it adds the non-sign-off marker to both reports.
Fresh samples reflect timing and RSS variation.

```bash
python3 benches/fret-bench/run.py --allow-skips --replay benches/fret-bench/RESULTS.json --output target/fret-bench-replay
```

B6 uses the same 333 chained diamonds and alternates seeds `1` and `0` for Fret and Slint. Each
sample changes the value at every derived node. Fret verifies 999 evaluations per sample, and
Slint reads and checks the lazy terminal value. Fret verifies first-fork equality cutoff before
warmup. The Fret B7 timing includes parsing and reconciliation. Tuning GPU pin lifetime,
external texture batch breaks, or draft cloning requires measurements
that isolate those costs under [ADR-0010](../../docs/adr/0010-performance-registries-and-non-goals.md).
