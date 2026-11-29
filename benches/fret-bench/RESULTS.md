# Fret cross-framework workload results

macOS-27.0-arm64-arm-64bit-Mach-O · Apple M4 · rustc 1.100.0 (0ef1bc386 2026-11-09)

128 samples and 16 warmup frames per process. Cargo build job limit 4. See [method and reproduction commands](README.md).

Times are wall-clock durations for the reported phases. Rust allocations are counted on the sampling thread. GPU draws and instance and atlas uploads are available for Fret B1, B2, and B4 with an adapter. A dash denotes an unavailable measurement.

| Framework | Workload | Median ms | p95 ms | p99 ms | Rust allocations median / max | GPU draws max | Instance + atlas upload B max | RSS MiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| fret 0.2.0 | B1 | 0.4836 | 0.5407 | 0.5444 | 0 / 0 | 2 | 1344000 | 86.3 |
| fret 0.2.0 | B2 | 4.4634 | 4.8684 | 6.0345 | 4 / 4 | 2 | 1344112 | 84.9 |
| fret 0.2.0 | B3 | 0.0575 | 0.0650 | 0.0710 | 0 / 0 | — | — | 57.0 |
| fret 0.2.0 | B4 | 0.6700 | 0.7566 | 0.7629 | 98 / 98 | 2 | 45696 | 25.9 |
| fret 0.2.0 | B5 | 0.3084 | 0.3347 | 0.3392 | 1,927 / 1,927 | — | — | 12.1 |
| fret 0.2.0 | B6 | 0.0415 | 0.0455 | 0.0468 | 0 / 0 | — | — | 9.1 |
| fret 0.2.0 | B7 | 14.0953 | 14.2425 | 14.3409 | 368,951 / 368,951 | — | — | 19.4 |
| egui 0.37.0 | B1 | 1.0334 | 1.4795 | 1.5930 | 57 / 57 | — | — | 20.1 |
| egui 0.37.0 | B2 | 1.0342 | 1.0495 | 1.0670 | 57 / 78 | — | — | 15.0 |
| egui 0.37.0 | B3 | 0.3285 | 0.3339 | 0.3424 | 37 / 37 | — | — | 3.8 |
| egui 0.37.0 | B4 | 0.0436 | 0.0449 | 0.0459 | 92 / 92 | — | — | 4.8 |
| egui 0.37.0 | B5 | 0.2037 | 0.2156 | 0.2163 | 2,315 / 2,318 | — | — | 6.7 |
| egui 0.37.0 | B6 | Skip | — | — | — | — | — | — |
| egui 0.37.0 | B7 | 0.3599 | 0.3820 | 0.3884 | 4,180 / 4,180 | — | — | 6.6 |
| slint 1.15.1 | B1 | 5.6356 | 5.7620 | 5.8245 | 60,020 / 60,020 | — | — | 88.7 |
| slint 1.15.1 | B2 | 5.6699 | 5.7266 | 5.8281 | 60,056 / 60,056 | — | — | 88.2 |
| slint 1.15.1 | B3 | 4.2988 | 4.4050 | 4.4338 | 40,056 / 40,056 | — | — | 41.6 |
| slint 1.15.1 | B4 | 2.4984 | 2.9061 | 3.1887 | 18,361 / 36,159 | — | — | 39.3 |
| slint 1.15.1 | B5 | 6.0423 | 6.2169 | 6.2523 | 53,403 / 53,403 | — | — | 24.2 |
| slint 1.15.1 | B6 | 0.1842 | 0.1882 | 0.1966 | 1,332 / 1,332 | — | — | 21.2 |
| slint 1.15.1 | B7 | 17.4176 | 17.6906 | 17.9728 | 102,730 / 102,744 | — | — | 42.0 |
| gpui 0.2.2 | B1 | 22.6802 | 23.0374 | 23.1550 | 489 / 489 | — | — | 101.2 |
| gpui 0.2.2 | B2 | 22.9773 | 23.9132 | 29.8851 | 489 / 497 | — | — | 97.6 |
| gpui 0.2.2 | B3 | 9.8298 | 10.1520 | 10.1929 | 10,023 / 10,023 | — | — | 74.8 |
| gpui 0.2.2 | B4 | 0.4364 | 0.4550 | 0.4617 | 734 / 757 | — | — | 51.3 |
| gpui 0.2.2 | B5 | 2.3628 | 2.3822 | 2.4107 | 8,579 / 8,579 | — | — | 15.6 |
| gpui 0.2.2 | B6 | Skip | — | — | — | — | — | — |
| gpui 0.2.2 | B7 | 0.6463 | 0.6565 | 0.6605 | 545 / 547 | — | — | 13.0 |

## Build and edit costs

| Framework | Cold release s | One-line Rust edit s | Stripped release bytes |
| --- | ---: | ---: | ---: |
| fret | 50.73 | 0.80 | 9,732,416 |
| egui | 19.20 | 0.35 | 4,279,760 |
| slint | 63.27 | 0.63 | 12,712,784 |
| gpui | 94.86 | 0.71 | 4,412,496 |

Binary sizes cover these benchmark executables and their selected backends. Fret includes native wgpu, egui stops at CPU tessellation, Slint includes the software renderer and runtime interpreter, and GPUI uses its headless test platform.

## Fret B5 cache probes

| Untimed probe | Text leaf measurements requested by layout | Positioned glyph cache hits |
| --- | ---: | ---: |
| changed width | 332 | 0 / 332 (0%) |
| retained width | 0 | 332 / 332 (100%) |

## Measured phases

- fret B1 · Local fill binding, layout, extraction and wgpu prepare/staging. Render-pass recording, submission and GPU wait outside the sample
- fret B2 · Contained A/AA binding, layout, extraction and wgpu prepare/staging. Render-pass recording, submission and GPU wait outside the sample
- fret B3 · Two visible fill updates in a 960 × 768 clipped ScrollView with 10,000 fixed-height rows; selector flush, layout and visible draw extraction
- fret B4 · Window planning, NodePool, layout, extraction, and completed wgpu offscreen frame for a 100,000-row list and a dual-axis grid
- fret B5 · Taffy layout and draw extraction with Parley text wraps across 500 nested Flex/Grid nodes
- fret B6 · Seed write and eager flush through the 1,000-path DAG with 999 derived evaluations per sample. First-fork equality cutoff checked before warmup
- fret B7 · KDL parse and in-place blueprint patch of one color rule across 500 keyed authored nodes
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
