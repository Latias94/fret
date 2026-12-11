# Cross-framework workloads

## Wave 6 Reproduction

Run from the repository root with Python 3.11+, Rust 1.97.1+ for Bevy, and `sccache`. Use a private
scratch directory for the build and reports. On a machine with a dedicated sccache server, export
its `SCCACHE_SERVER_PORT` first. The isolated lockfile pins the framework versions.

```bash
export BENCH_SCRATCH=/path/to/private/scratch/fret-bench
mkdir -p "$BENCH_SCRATCH"
export TMPDIR="$BENCH_SCRATCH" CARGO_TARGET_DIR="$BENCH_SCRATCH/target"
export CARGO_INCREMENTAL=0 RUSTC_WRAPPER="$(command -v sccache)"
cargo build --manifest-path benches/fret-bench/Cargo.toml --locked --release \
  --features fret --bin fret --bin gui-bench --bin fret-hud-bench
cargo build --manifest-path benches/fret-bench/Cargo.toml --locked --release --features egui --bin egui
cargo build --manifest-path benches/fret-bench/Cargo.toml --locked --release --features bevy_ui --bin bevy_ui
```

Define a shell helper to run one fresh process per workload with the existing release binaries.
Set `--machine` and `--cpu` if needed to identify the actual hardware. The runner writes JSON
and Markdown to the `--output` stem. Keep other compiles and benchmarks out of the timed window.

```bash
run_bench() {
  python3 benches/fret-bench/run.py --scratch "$BENCH_SCRATCH" \
    --binaries "$CARGO_TARGET_DIR/release" "$@"
}
run_bench --suite matrix --output "$BENCH_SCRATCH/matrix"
run_bench --suite gui --output "$BENCH_SCRATCH/gui"
run_bench --suite hud --output "$BENCH_SCRATCH/hud"
run_bench --fretb-only --output "$BENCH_SCRATCH/fretb"
```

On a headless host without a graphics adapter, build and select the software renderer explicitly.

```bash
cargo build --manifest-path benches/fret-bench/Cargo.toml --locked --release \
  --features gui_cpu --bin gui-bench
run_bench --suite gui --gui-backend cpu --output "$BENCH_SCRATCH/gui-cpu"
run_bench --suite gui --allow-skips --output "$BENCH_SCRATCH/gui-wgpu"
run_bench --suite hud --allow-skips --output "$BENCH_SCRATCH/hud"
```

`--suite wave6` runs the matrix, GUI and HUD in one invocation. Use separate runs to keep CPU
fallback and unavailable GPU workloads in separate receipts. The local measurements and budget
outcomes are in [`RESULTS.md`](RESULTS.md#wave-6-apple-m4).

Narrow a run with `--framework fret`, `--framework egui`, or `--framework bevy_ui` for the matrix,
and add any combination of the `--workload` IDs below. `--samples 16 --warmup 4` makes a smoke run.
The normal Wave 6 settings are 16 warmup frames and 1,024 samples per case. `GuiStartup` uses one
sample and zero warmups, and `HudTelemetry` uses 14,400 samples for a 60-second target window.
The reports include the actual elapsed window and sample count. P99.9 collapses to the maximum
with fewer than 1,000 samples. Use `--allow-skips` to record an unavailable adapter explicitly.

### Cross-Framework Matrix

The fixtures share viewport, row heights and labels, card count, or cubic control points as
applicable. Each implementation reaches its own CPU output boundary. Fret builds a `DrawList`,
egui tessellates shapes, and Bevy runs ECS UI layout and glyph positioning. The Bevy wires case
ends at a `GizmoBuffer` of 16-segment polylines. Preserve these phase boundaries when comparing
timings and stripped executable sizes. The egui memory receipt provides process RSS because
egui rebuilds widgets each frame. Bevy's retained-byte delta includes ECS entities and UI systems.

| `--workload` in `--suite matrix` | Measured operation |
| --- | --- |
| `PageSwitchCold` | Fresh 64-card page. Fret mounts an already verified ABI v1 `.fretb` archive into a new tree and `DataStore`, links 64 label paths, lays out with Taffy, shapes with Parley and extracts a `DrawList`. Verification and font loading are setup. Each sample has fresh page state and text caches. |
| `FixedFoldCold` | Fret-only A/B companion with width and fill pre-folded to literals in the archive. Label bindings and first layout remain. This estimates the savings from eliminating the selected fixed bindings. |
| `ScalarDirect`, `Scalar2PC` | Fret-only 240 Hz A/B with 32 identical changing `f64` width bindings. The two arms use `publish_frame` and `publish_mounts_with` with a unit controller. Samples cover writes and publication. Layout, extraction and width checks run for both arms after the timing frame. |
| `Retained10k` | Root, 99 row groups and 9,900 filled cells. Change one fill each frame. Fret and Bevy record net retained heap before and after the first layout. |
| `List10k` | 10k rows at 24 px in 960 × 768, 29 px per step. Both viewport edges have two rows of overscan where available. Fret uses `@virtual` and an analytical `VirtualKeyOracle`, egui uses `ScrollArea`, and Bevy's host supplies a sparse UI entity window. |
| `Wires1000` | Animate the same 1,000 cubic curves. Fret and egui tessellate 2 px strokes on CPU. Bevy produces centerline vertices for its gizmo render path. |
| `A11yIdleOff`, `A11yIdleOn` | Fret and egui change the same 32 × 16 fill under steady layout. Fret shapes and paints `Hold [Sp] to cast` using an `InlineBox` and keycap metadata. Its connected AccessKit consumer must read `Hold Space to cast` without layout placeholders. egui uses a plain label with the same accessible text. |
| `A11yScroll100kOff`, `A11yScroll100kOn` | Same sparse scroll workload at 100k rows. Fret injects 144 Hz time into its scheduler and counts sampled and settle updates, maximum update size and synchronous bridge plus consumer work. egui uses its default active AccessKit update cadence. Native adapters and IPC are outside the headless path. |

Fret's scalar cases record end-to-end deadline misses across layout and extraction. The publication
duration is a wall-clock cost for the public API. It includes any direct eligibility check and the
full 2PC transaction. It cannot attribute an internal Phase A duration by itself. The fixed-binding
probe uses a controlled pair of authored inputs, so its result describes those bindings and does
not establish a general-purpose subtree optimizer.

### 144 Hz GUI Bench

Use `--suite gui` with any `--workload` below. The default wgpu path renders to offscreen color
attachments at 1× and waits for GPU completion for each submission. The optional `--gui-backend cpu`
path passes the same frame output to single-threaded `fret-cpu` with full damage at 1× in an
RGBA8 sRGB buffer. It records CPU raster activity and keeps GPU metrics unset. Pacing tracks
missed deadlines against a 144 Hz wall-clock schedule. Use the real-display checklist for the
compositor, platform input pipeline, display presentation, and renderer-specific redraw and wakeup
behavior.

| `--workload` | Measured operation |
| --- | --- |
| `GuiStartup` | One process launch through the first completed 30-row frame at 1280 × 800. The process emits a marker on render completion, then measures whole-process CPU time and RSS across three seconds of idle. The JSON has a separate in-process setup time. OS wakeups and VRAM are unmeasured. |
| `GuiApp30`, `GuiApp300`, `GuiApp3000` | Real authored keyed `for` rows at 1280 × 800. Inject pointer hover and clicks on the Sort messages action. The host toggles the keyed order. Label updates follow an injected 10 Hz clock. The receipt includes sort-only p99 in addition to all sampled frames. |
| `GuiList10k`, `GuiList1m` | Authored `@virtual` sparse list. Inject touch pan start, move and release at 144 Hz, then step hostless inertia. Measure dispatch to completed offscreen rendering. Check materialized nodes, observed offset range, and frames that scroll after release. |
| `GuiResize` | Repeated 24-frame resize from 640 × 480 to 1200 × 800, hold, and return to the original size. Recreate the offscreen attachment and settle the layout of 3,000 non-virtual rows with 10 Hz background updates. Checks settled viewport width and reports endpoint-frame p99. |

The hostless GUI Bench track covers sort, hover, virtual scroll, resize and telemetry. Filtration,
menus, keyboard navigation, page negotiation, linked scroll groups, software `wl_shm`, and native
Wayland pacing remain external parity work.

### 240 Hz HUD Bench

Use `--suite hud` with any `--workload` below. The 240 Hz frame budget is 4.167 ms. Report the
observed p99.9, missed deadlines and allocator counts even when a budget fails. The allocation
counter hooks the global Rust allocator and counts requests from the benchmark thread during the
measured phase. Driver, native and other threads' allocations are outside its coverage.

| `--workload` | Measured operation |
| --- | --- |
| `HudTelemetry` | Update 16 numeric labels plus 128 `fret-game` damage slots, stepping motion and recycling one slot at 240 Hz. Time includes projection, layout's dirty gate and CPU extraction including text. The target is 14,400 samples and 0 B allocated per warmed sample. |
| `HudScene10k` | Fret changes one fill in a 10,000-node HUD and records it in the same wgpu color/depth pass as the caller's triangle. Measure scene-only and scene + UI submissions in alternating order and compute signed per-pair differences. The receipt records the tree heap against 8.60 MB. The pair's deadline count covers both submissions. |
| `HudReload5000` | Reconcile one changed fill in the live 5,000-node keyed page every 24 frames using pre-compiled, verified ABI v1 `.fretb` bundles. Compilation and verification run off-thread before the frame timer; the timed phase covers main-thread binary reload publication plus layout and draw extraction. Report publication p99 and maximum against 0.5 ms. |
| `HudRejectFretb` | Attempt to admit an isolated-layer ABI v1 `.fretb` module under a zero-layer budget. Assert the intended GPU admission error and that the existing HUD remains drawable with the same tree and data revision. This exercises rejected mount admission. |

Set `FRET_BENCH_CAPTURE_DIR` to an existing scratch directory to save offscreen PNGs for the GUI
cases, `HudTelemetry`, and `HudScene10k`. Capture runs after sampling and after the idle probe.
The telemetry capture requests a GPU device only for the image. A failed adapter request leaves
the CPU timing intact. The images use scale 1.0. `--suite gui --workload GuiApp3000` reproduces
the large eager list image with the selected backend.

### FRETB Build and Dependency Width

`--fretb-only` creates a standalone consumer with three direct dependencies and default features
off. The prebuilt `fret` executable exports the verified page `.fretb` asset and font into scratch.
The consumer embeds those assets, validates the archive, mounts it, and checks layout/DrawList
output. Cargo metadata counts unique host-resolved dependency packages by ID, including build
dependencies and excluding dev dependencies and the consumer itself. Cargo builds into a fresh
target using `--locked --release --timings`, `CARGO_INCREMENTAL=0` and `SCCACHE_RECACHE=1`. Keep the
printed `cargo-timing.html` path with the JSON receipt. The runner fails if the graph includes
`winit`; `--require-no-syntax` also fails when the graph includes `fret-syntax`. Replay can enforce
the gate without another build.

```bash
run_bench --fretb-only --require-no-syntax --output "$BENCH_SCRATCH/fretb-gated"
python3 benches/fret-bench/run.py --replay "$BENCH_SCRATCH/fretb.json" \
  --require-no-syntax --output "$BENCH_SCRATCH/fretb-replay"
```

The current `fret-data` manifest links `fret-syntax` unconditionally and public/internal source
types depend on it. A syntax-free profile needs the parser dependency and its dependent code paths
to be feature-gated, with the FRETB loader and its required model available independently.
The width receipt also reports the ICU packages selected by the current graph.

### Real-Display Interactive Verification Checklist

- macOS Retina. Open a real high-DPI window and move it between 1× and 2× displays if available. Record live scale, tiny glyph clarity, and resize settle. Test trackpad inertia, nested scroll handoff and rubber-banding.
- Windows. Test 100%, 125% and 150% DPI on DX12 and Vulkan where available. Compare small glyphs with DirectWrite/ClearType over light, dark and translucent backgrounds. Move a window across mixed-DPI monitors during IME composition.
- Linux Wayland. Run the community `gui-bench` compositor methodology on a real Wayland display. Measure startup to presentation, three-second CPU wakeups and buffer residency, click-sort, trackpad momentum and live resize. Verify the wgpu and software `wl_shm` paths when available. Record X11 independently when tested.
- All hosts. Record monitor scale and refresh rate, renderer adapter, OS and sampling window. Check physical IME candidate placement while moving or resizing the window, native cursor transitions between text, horizontal and vertical resize, default and pointer, and nested scroll momentum on real hardware.

## Legacy B1–B7

Run `--suite legacy` for the original workload matrix. GPUI uses `test-support` and needs Xcode
with the Metal toolchain on macOS. Slint uses the runtime interpreter and rasterizes B1–B5 in
software. The legacy archive remains in [`RESULTS.json`](RESULTS.json). Fret B1, B2, and B4 require
GPU draws for sign-off. `--allow-skips` permits explicitly skipped workloads and a CPU-only B4.

```bash
python3 benches/fret-bench/run.py --scratch "$BENCH_SCRATCH" --suite legacy --reuse \
  --framework fret --output "$BENCH_SCRATCH/legacy-fret"
python3 benches/fret-bench/run.py --allow-skips --replay benches/fret-bench/RESULTS.json \
  --output "$BENCH_SCRATCH/legacy-replay"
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

For framework build timings, omit `--binaries` and `--reuse`. This uses a fresh target per
framework with the configured sccache and measures a one-line Rust edit with incremental
compilation off. The older archive used a different cache and edit protocol. B7 measures runtime
authoring and UI update latency independently of the Rust build timings.

B6 uses the same 333 chained diamonds and alternates seeds `1` and `0` for Fret and Slint. Each
sample changes the value at every derived node. Fret verifies 999 evaluations per sample, and
Slint reads and checks the lazy terminal value. Fret verifies first-fork equality cutoff before
warmup. The Fret B7 timing includes parsing and reconciliation. Tuning GPU pin lifetime,
external texture batch breaks, or draft cloning requires measurements
that isolate those costs under [ADR-0023](../../docs/adr/0023-measured-cache-admission.md).
