# Fret cross-framework workload results

macOS-27.0-arm64-arm-64bit-Mach-O · Apple M4 · rustc 1.100.0 (0ef1bc386 2026-11-09)

128 samples and 16 warmup frames per process. Cargo build job limit 4. See [method and reproduction commands](README.md).

Times are wall-clock durations for the reported phases. Rust allocations are counted on the sampling thread. GPU draws and instance and atlas uploads are available for Fret B1, B2, and B4 with an adapter. A dash denotes an unavailable measurement.

| Framework | Workload | Median ms | p95 ms | p99 ms | Rust allocations median / max | GPU draws max | Instance + atlas upload B max | RSS MiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| fret 0.2.0 | B1 | 0.6392 | 0.7313 | 0.7633 | 0 / 0 | 2 | 736144 | 65.5 |
| fret 0.2.0 | B2 | 5.5125 | 6.6865 | 8.0408 | 4 / 4 | 2 | 736192 | 65.4 |
| fret 0.2.0 | B3 | 0.2102 | 0.2459 | 0.2988 | 0 / 0 | — | — | 33.7 |
| fret 0.2.0 | B4 | 1.0649 | 1.3650 | 1.5378 | 133 / 140 | 2 | 26336 | 26.5 |
| fret 0.2.0 | B5 | 0.4399 | 0.5163 | 0.5755 | 1,934 / 1,934 | — | — | 12.2 |
| fret 0.2.0 | B6 | 0.0512 | 0.0542 | 0.0550 | 0 / 0 | — | — | 9.4 |
| fret 0.2.0 | B7 | 0.5689 | 0.8141 | 0.9025 | 2,566 / 2,566 | — | — | 18.3 |
| egui 0.37.0 | B1 | 1.0893 | 1.3713 | 1.6144 | 57 / 57 | — | — | 18.7 |
| egui 0.37.0 | B2 | 1.0990 | 1.6462 | 1.9902 | 57 / 78 | — | — | 17.5 |
| egui 0.37.0 | B3 | 0.3292 | 0.3925 | 0.4370 | 37 / 37 | — | — | 3.9 |
| egui 0.37.0 | B4 | 0.0414 | 0.0437 | 0.0503 | 92 / 92 | — | — | 4.8 |
| egui 0.37.0 | B5 | 0.2095 | 0.2225 | 0.2649 | 2,315 / 2,318 | — | — | 6.5 |
| egui 0.37.0 | B6 | Skip | — | — | — | — | — | — |
| egui 0.37.0 | B7 | 0.3697 | 0.4837 | 0.7492 | 4,180 / 4,180 | — | — | 6.6 |
| slint 1.15.1 | B1 | 6.2162 | 6.8863 | 7.3435 | 60,020 / 60,020 | — | — | 88.1 |
| slint 1.15.1 | B2 | 5.9906 | 6.4385 | 6.9794 | 60,056 / 60,056 | — | — | 88.2 |
| slint 1.15.1 | B3 | 4.4877 | 4.9736 | 5.1972 | 40,056 / 40,056 | — | — | 41.5 |
| slint 1.15.1 | B4 | 2.7849 | 3.4254 | 3.8127 | 18,361 / 36,159 | — | — | 39.2 |
| slint 1.15.1 | B5 | 6.6192 | 7.7610 | 7.9951 | 53,403 / 53,403 | — | — | 24.3 |
| slint 1.15.1 | B6 | 0.1929 | 0.2209 | 0.2515 | 1,332 / 1,332 | — | — | 21.3 |
| slint 1.15.1 | B7 | 20.5998 | 23.2652 | 26.4323 | 102,731 / 102,744 | — | — | 43.1 |
| gpui 0.2.2 | B1 | 23.5400 | 25.8210 | 26.6777 | 489 / 489 | — | — | 97.5 |
| gpui 0.2.2 | B2 | 24.3802 | 25.8159 | 26.0054 | 489 / 497 | — | — | 97.5 |
| gpui 0.2.2 | B3 | 10.3975 | 10.9785 | 11.5109 | 10,023 / 10,023 | — | — | 76.5 |
| gpui 0.2.2 | B4 | 0.4441 | 0.5093 | 0.5343 | 734 / 757 | — | — | 60.3 |
| gpui 0.2.2 | B5 | 2.4142 | 2.5955 | 2.7088 | 8,579 / 8,579 | — | — | 15.6 |
| gpui 0.2.2 | B6 | Skip | — | — | — | — | — | — |
| gpui 0.2.2 | B7 | 0.6483 | 0.7223 | 0.7615 | 545 / 547 | — | — | 12.9 |

## Build and edit costs

| Framework | Cold release s | One-line Rust edit s | Stripped release bytes |
| --- | ---: | ---: | ---: |
| fret | 57.56 | 0.88 | 10,590,240 |
| egui | 21.13 | 0.44 | 4,279,760 |
| slint | 71.10 | 0.75 | 12,712,800 |
| gpui | 103.13 | 0.82 | 4,412,496 |

Binary sizes cover these benchmark executables and their selected backends. Fret includes native wgpu, egui stops at CPU tessellation, Slint includes the software renderer and runtime interpreter, and GPUI uses its headless test platform.

## Fret B5 cache probes

| Untimed probe | Text leaf measurements requested by layout | Positioned glyph cache hits |
| --- | ---: | ---: |
| changed width | 2,716 | 0 / 332 (0%) |
| retained width | 0 | 332 / 332 (100%) |

## Measured phases

- fret B1 · Local fill binding, layout, extraction and wgpu prepare/staging. Render-pass recording, submission and GPU wait outside the sample
- fret B2 · Contained A/AA binding, layout, extraction and wgpu prepare/staging. Render-pass recording, submission and GPU wait outside the sample
- fret B3 · Two visible fill updates in a 960 × 768 clipped ScrollView with 10,000 fixed-height rows; selector flush, layout and visible draw extraction
- fret B4 · Window planning, NodePool, layout, extraction, and completed wgpu offscreen frame for a 100,000-row list and a dual-axis grid
- fret B5 · Taffy layout and draw extraction with Parley text wraps across 500 nested Flex/Grid nodes
- fret B6 · Seed write and eager flush through the 1,000-path DAG with 999 derived evaluations per sample. First-fork equality cutoff checked before warmup
- fret B7 parses the document and patches one color rule in place across 500 keyed authored nodes
- egui B1 · 100 × 100 tile UI pass with one fill update, 2,000 labels and CPU tessellation
- egui B2 · 100 × 100 tile UI pass with one clipped A/AA edit, native text layout and CPU tessellation
- egui B3 · 10,000-row immediate layout and selection move with CPU tessellation of visible rows
- egui B4 · Two 960 × 768 scroll panes with 100,000 variable-height rows each. Visible list and 2D grid painting and CPU tessellation
- egui B5 · 960/992 × 768 resize through 500 nested grid, column and label elements. Native text wrap and CPU tessellation
- egui B6 · skipped. egui has no native reactive DAG API
- egui B7 · The precompiled Rust view changes one background, rebuilds 500 editable rows and tessellates on the CPU
- slint B1 · 10k tiles and 2k labels; interpreter fill binding update and partial software raster
- slint B2 · 10k tiles and 2k labels; interpreter A/AA edit, clipped text shaping and partial software raster
- slint B3 · 10k retained interpreter rows; two visible VecModel row updates and partial software raster
- slint B4 · Two 960 x 768 ListViews with 100k variable-height rows each; list and 100-column grid scroll plus software raster; vertical virtualization only
- slint B5 · 960/992 × 768 resize; 500 interpreter box-layout, grid and Ahem wrapped text nodes; software raster
- slint B6 · Interpreter seed write and lazy terminal read through all 333 diamonds in the 1,000-property DAG
- slint B7 · 500 authored Slint nodes (Flickable and 499 TextInputs); one color literal edit, runtime parse and compile, create and replace the instance with fresh UI state
- gpui B1 · One tile fill change with GPUI row view caching, CPU layout and scene construction; mock text and no GPU submission.
- gpui B2 · One clipped A/AA edit with GPUI row view caching, CPU layout and scene construction; mock text metrics, zero glyph raster bounds, and no GPU submission.
- gpui B3 · Move selection between two visible rows of a non-virtualized 10,000-row view; rebuild elements, lay out and record the CPU scene.
- gpui B4 · Scroll a 100,000-row variable-height list and a 100,000 by 100 grid in 960 by 768 panes. GPUI ListState measures rows lazily and the grid culls columns explicitly. CPU layout and scene construction.
- gpui B5 · Simulated 960/992 by 768 resize through the GPUI window callback; 500 nested Flex/Grid nodes and mock-metric wrapped text. CPU layout and scene construction.
- gpui B6 · skipped. GPUI has no declarative reactive diamond DAG with an equality cutoff.
- gpui B7 · One fill property edit and GPUI root replacement, rebuilding 500 children through CPU layout and scene construction. Runtime baseline with no source parser or view state reconciliation.

## Settings starter stripped release size

Measured on macOS arm64 with `rustc 1.100.0` and `winit 0.31.0-beta.4`. Each
build used `cargo build --locked --release --no-default-features --features <feature>`
from `examples/settings-starter`. Both builds included system fonts, bundled fonts,
and hot reload. Executable sizes were measured after `/usr/bin/strip`.

| Feature | Stripped release bytes | MiB |
| --- | ---: | ---: |
| `backend-cpu` | 24,678,232 | 23.53 |
| `backend-wgpu` | 29,132,488 | 27.78 |

The CPU-only build saves **4,454,256 bytes (15.29%)**. Its resolved dependency
closure excludes `wgpu`, `naga`, and `fret-wgpu`.

## Historical companion CPU vs GPU baseline (`examples/settings-starter`)

Measured at commit `5fd4164` on macOS 27.2.1 (arm64, Apple M4, Metal 4), `rustc 1.100.0 (0ef1bc386 2026-11-09)`, copied outside the Fret checkout with `[patch.crates-io]` pointing at local `0.2.0` workspace crates.

- **Authored & bundled assets**: `ui/settings.fret` = `997 B`, `ui/preview.json` = `36 B`, bundled `ttf-noto-sans` (4 faces: Regular/Bold/Italic/BoldItalic) = `828,828 B`.
- **Release binaries (stripped)**:
  - Default WGPU build (`cargo build --release`, features: `fret-host/bundled-fonts,hot-reload`): **`15,983,880 B`** (15.24 MiB)
  - CPU presentation build (`cargo build --release --no-default-features --features backend-cpu`): **`16,153,288 B`** (15.40 MiB)
  - **Dependency caveat**: Native `fret-host` unconditionally links `fret-wgpu` / `wgpu` in both builds; enabling `backend-cpu` adds `fret-cpu` + `softbuffer` (`+169,408 B` stripped) rather than stripping GPU dependencies.
- **Offscreen first-frame presentation (`420x260`, scale `1.0`, same `ui/settings.fret` + `ui/preview.json` + bundled Noto Sans, 3-run median via `/usr/bin/time -l` with release `fret preview --check`)**:

| Backend | Adapter | Cold 1st run wall s | Warm median wall s (3 runs) | Median Max RSS MiB | Median Peak Footprint MiB | Retired instructions (median) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `fret-cpu` (`--backend cpu`) | CPU software | 0.01 | 0.00 (< 10 ms) | 16.2 (`16,990,208 B`) | 5.0 (`5,259,744 B`) | 86,113,090 |
| `fret-wgpu` (`--backend gpu`) | Apple M4 (Metal 4) | 0.78 | 0.03 (30 ms) | 30.9 (`32,391,168 B`) | 113.5 (`119,046,768 B`) | 252,260,373 |

Note: Headless macOS test host has no attached display, so latency and RSS measure offscreen first-frame presentation through `fret preview --check` rather than windowed Aqua startup.

## Fret AI-loop A/B baseline

Measured at commit `5fd4164` using pinned model tier `sol` across the three CI-pinned standalone fixtures from `skills/fret-authoring/SKILL.md` (`hud.fret`, `inspector.fret`, `settings.fret`), all pre-verified with `fret check --builtin --deny-warnings` and `fret preview --builtin --check --backend cpu` before editing. Both arms were scored by the exact same post-edit `fret check --builtin --deny-warnings`, `fret preview --builtin --check --backend cpu --format json`, and target source/preview assertions.

- **Arm A (`raw`)**: Direct text edit of the `.fret` file with no access to `fret` CLI or `SKILL.md`.
- **Arm B (`loop`)**: Transactional `SKILL.md` + `fret docs` -> `fret patch --sandbox` -> `fret patch --commit` -> `fret check --deny-warnings` -> `fret preview --check` loop (`0` raw text edits across all three tasks).

| Task | Arm | Pass | Tool calls (exec / edit) | Turns | Cumulative input tokens | Output tokens | Reasoning tokens | Wall s |
| --- | --- | :---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Game HUD (`hud.fret`) | `raw` | Pass | 3 (3 / 0) | 4 | 81,618 | 2,318 | 1,702 | 46.45 |
| Game HUD (`hud.fret`) | `loop` | Pass | 34 (34 / 0) | 21 | 596,604 | 7,157 | 2,321 | 137.16 |
| Studio Inspector (`inspector.fret`) | `raw` | Pass | 2 (2 / 0) | 3 | 60,122 | 1,543 | 876 | 33.02 |
| Studio Inspector (`inspector.fret`) | `loop` | Pass | 26 (26 / 0) | 18 | 529,892 | 7,804 | 2,536 | 140.63 |
| App Settings (`settings.fret`) | `raw` | Pass | 4 (3 / 1) | 5 | 99,364 | 1,121 | 511 | 29.11 |
| App Settings (`settings.fret`) | `loop` | Pass | 17 (17 / 0) | 19 | 585,355 | 10,714 | 4,070 | 186.09 |

**Summary**: On simple targeted state/property edits to already-valid small fixtures, both arms achieved 3/3 (100%) pass rate; raw editing was 3–6x faster with 5–9x lower token overhead, while the full `docs -> PatchOp -> preview` CLI loop performed zero manual text edits and verified layout/semantics against live preview before publishing. In an earlier unprimed run where fixtures contained unfamiliar `extern` grammar errors, raw editing failed 0/3 silently whereas `fret check` immediately detected and fixed the schema error.
