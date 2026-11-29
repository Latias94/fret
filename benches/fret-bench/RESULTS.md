# Fret cross-framework workload results

macOS-27.0-arm64-arm-64bit-Mach-O · Apple M4 · rustc 1.100.0 (0ef1bc386 2026-11-09)

128 samples and 16 warmup frames per process. Cargo build job limit 4. See [method and reproduction commands](README.md).

Times are wall-clock durations for the reported phases. Rust allocations are counted on the sampling thread. GPU draws and instance and atlas uploads are available for Fret B1, B2, and B4 with an adapter. A dash denotes an unavailable measurement.

| Framework | Workload | Median ms | p95 ms | p99 ms | Rust allocations median / max | GPU draws max | Instance + atlas upload B max | RSS MiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| fret 0.2.0 | B1 | 0.4816 | 0.7126 | 0.8308 | 0 / 0 | 2 | 1344000 | 86.1 |
| fret 0.2.0 | B2 | 4.6769 | 5.0620 | 5.4124 | 4 / 4 | 2 | 1344112 | 85.1 |
| fret 0.2.0 | B3 | 0.0002 | 0.0003 | 0.0003 | 0 / 0 | — | — | 54.2 |
| fret 0.2.0 | B4 | 0.7133 | 1.1706 | 1.3642 | 98 / 98 | 2 | 45696 | 25.8 |
| fret 0.2.0 | B5 | 0.3254 | 0.4472 | 0.5721 | 1,927 / 1,927 | — | — | 11.9 |
| fret 0.2.0 | B6 | 0.0413 | 0.0429 | 0.0445 | 0 / 0 | — | — | 9.4 |
| fret 0.2.0 | B7 | 14.7059 | 15.1366 | 15.3105 | 368,951 / 368,951 | — | — | 19.3 |
| egui 0.37.0 | B1 | 1.0735 | 1.5936 | 1.9827 | 57 / 57 | — | — | 20.1 |
| egui 0.37.0 | B2 | 1.0447 | 1.1083 | 1.2480 | 57 / 78 | — | — | 15.1 |
| egui 0.37.0 | B3 | 0.7943 | 0.8408 | 1.0653 | 37 / 37 | — | — | 11.7 |
| egui 0.37.0 | B4 | 0.0421 | 0.0453 | 0.0652 | 92 / 92 | — | — | 4.9 |
| egui 0.37.0 | B5 | 0.2100 | 0.2286 | 0.2487 | 2,315 / 2,318 | — | — | 6.7 |
| egui 0.37.0 | B6 | Skip | — | — | — | — | — | — |
| egui 0.37.0 | B7 | 0.3605 | 0.3842 | 0.4183 | 4,180 / 4,180 | — | — | 6.6 |
| slint 1.15.1 | B1 | 5.6467 | 6.0266 | 6.3211 | 60,020 / 60,020 | — | — | 88.3 |
| slint 1.15.1 | B2 | 5.7779 | 6.2262 | 6.3529 | 60,056 / 60,056 | — | — | 87.8 |
| slint 1.15.1 | B3 | 4.2052 | 4.5190 | 4.6738 | 40,056 / 40,056 | — | — | 41.5 |
| slint 1.15.1 | B4 | 2.6210 | 3.6339 | 4.3825 | 18,361 / 36,159 | — | — | 39.6 |
| slint 1.15.1 | B5 | 6.2903 | 6.6645 | 6.8274 | 52,081 / 52,081 | — | — | 32.2 |
| slint 1.15.1 | B6 | 0.1868 | 0.1910 | 0.1994 | 1,332 / 1,332 | — | — | 21.2 |
| slint 1.15.1 | B7 | 19.0575 | 20.6214 | 22.5389 | 102,730 / 102,742 | — | — | 44.2 |
| gpui 0.2.2 | B1 | 23.2801 | 23.8854 | 24.3682 | 489 / 489 | — | — | 98.2 |
| gpui 0.2.2 | B2 | 24.3257 | 26.7457 | 32.4635 | 489 / 497 | — | — | 98.2 |
| gpui 0.2.2 | B3 | 10.6303 | 11.8983 | 13.2693 | 10,023 / 10,023 | — | — | 77.2 |
| gpui 0.2.2 | B4 | 0.4407 | 0.6659 | 0.7188 | 734 / 757 | — | — | 51.6 |
| gpui 0.2.2 | B5 | 2.3896 | 2.7335 | 2.8139 | 8,579 / 8,579 | — | — | 15.7 |
| gpui 0.2.2 | B6 | Skip | — | — | — | — | — | — |
| gpui 0.2.2 | B7 | 0.6483 | 0.7118 | 0.9019 | 545 / 547 | — | — | 13.2 |

## Build and edit costs

| Framework | Cold release s | One-line Rust edit s | Stripped release bytes |
| --- | ---: | ---: | ---: |
| fret | 63.16 | 0.89 | 9,535,648 |
| egui | 21.80 | 0.38 | 4,279,856 |
| slint | 70.78 | 1.18 | 12,613,408 |
| gpui | 137.72 | 1.18 | 4,329,696 |

## Fret B5 cache probes

| Untimed probe | Text leaf measurements requested by layout | Positioned glyph cache hits |
| --- | ---: | ---: |
| changed width | 332 | 0 / 332 (0%) |
| retained width | 0 | 332 / 332 (100%) |

## Measured phases

- fret B1 · Local fill binding, layout, extraction and wgpu prepare/staging. Render-pass recording, submission and GPU wait outside the sample
- fret B2 · Contained A/AA binding, layout, extraction and wgpu prepare/staging. Render-pass recording, submission and GPU wait outside the sample
- fret B3 · Selection write and selector flush over 10,000 retained rows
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
- slint B5 · 960/992 x 768 resize; 500 interpreter box-layout, grid and system-font wrapped text nodes; software raster
- slint B6 · Interpreter seed write and lazy terminal read through all 333 diamonds in the 1,000-property DAG
- slint B7 · 500 authored Slint nodes (Flickable and 499 TextInputs); one color literal edit, runtime parse and compile, create and replace the instance with fresh UI state
- gpui B1 · One tile fill change with GPUI row view caching, CPU layout and scene construction; mock text and no GPU submission.
- gpui B2 · One clipped A/AA edit with GPUI row view caching, CPU layout and scene construction; mock text metrics, zero glyph raster bounds, and no GPU submission.
- gpui B3 · Move selection between two visible rows of a non-virtualized 10,000-row view; rebuild elements, lay out and record the CPU scene.
- gpui B4 · Scroll a 100,000-row variable-height list and a 100,000 by 100 grid in 960 by 768 panes. GPUI ListState measures rows lazily and the grid culls columns explicitly. CPU layout and scene construction.
- gpui B5 · Simulated 960/992 by 768 resize through the GPUI window callback; 500 nested Flex/Grid nodes and mock-metric wrapped text. CPU layout and scene construction.
- gpui B6 · skipped. GPUI has no declarative reactive diamond DAG with an equality cutoff.
- gpui B7 · One fill property edit and GPUI root replacement, rebuilding 500 children through CPU layout and scene construction. Runtime baseline with no source parser or view state reconciliation.
