# Fret cross-framework workload results

macOS-27.0-arm64-arm-64bit-Mach-O · Apple M4 · rustc 1.100.0 (0ef1bc386 2026-11-09)

128 samples and 16 warmup frames per process. Cargo build job limit 4. See [method and reproduction commands](README.md).

| Framework | Workload | Median ms | p95 ms | p99 ms | Allocations median / max | Draws max | Upload B max | RSS MiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| fret 0.2.0 | B1 | 0.4043 | 0.4661 | 0.6021 | 0 / 0 | 2 | 1344000 | 86.7 |
| fret 0.2.0 | B2 | 4.2449 | 4.9002 | 5.0354 | 4 / 4 | 2 | 1344112 | 84.7 |
| fret 0.2.0 | B3 | 0.0003 | 0.0005 | 0.0005 | 0 / 0 | — | — | 53.6 |
| fret 0.2.0 | B4 | 0.2836 | 0.2992 | 0.3030 | 46 / 48 | — | — | 12.5 |
| fret 0.2.0 | B5 | 0.3198 | 0.3440 | 0.3480 | 1,927 / 1,927 | — | — | 11.9 |
| fret 0.2.0 | B6 | 0.0003 | 0.0419 | 0.0420 | 0 / 0 | — | — | 9.3 |
| fret 0.2.0 | B7 | 14.1385 | 15.1942 | 15.9267 | 368,951 / 368,951 | — | — | 19.1 |
| egui 0.37.0 | B1 | 1.0404 | 1.0613 | 1.0797 | 57 / 57 | — | — | 14.9 |
| egui 0.37.0 | B2 | 1.0423 | 1.0731 | 1.1080 | 57 / 78 | — | — | 15.0 |
| egui 0.37.0 | B3 | 0.7981 | 0.8303 | 0.8520 | 37 / 37 | — | — | 11.7 |
| egui 0.37.0 | B4 | 0.0425 | 0.0445 | 0.0457 | 92 / 92 | — | — | 4.8 |
| egui 0.37.0 | B5 | 0.2020 | 0.2146 | 0.2168 | 2,315 / 2,318 | — | — | 6.5 |
| egui 0.37.0 | B6 | Skip | — | — | — | — | — | — |
| egui 0.37.0 | B7 | 0.3592 | 0.3847 | 0.3864 | 4,180 / 4,180 | — | — | 6.5 |
| slint 1.15.1 | B1 | 5.6222 | 5.6866 | 5.7844 | 60,020 / 60,020 | — | — | 88.3 |
| slint 1.15.1 | B2 | 5.6984 | 5.7736 | 5.8340 | 60,056 / 60,056 | — | — | 87.9 |
| slint 1.15.1 | B3 | 4.1673 | 4.2715 | 4.3084 | 40,056 / 40,056 | — | — | 41.4 |
| slint 1.15.1 | B4 | 2.5343 | 2.9321 | 3.1928 | 18,361 / 36,159 | — | — | 39.2 |
| slint 1.15.1 | B5 | 6.2134 | 6.2952 | 6.3514 | 52,081 / 52,081 | — | — | 32.4 |
| slint 1.15.1 | B6 | 0.1876 | 0.1906 | 0.1915 | 1,332 / 1,332 | — | — | 21.2 |
| slint 1.15.1 | B7 | 17.9725 | 18.2683 | 18.4185 | 102,731 / 102,742 | — | — | 42.0 |
| gpui 0.2.2 | B1 | 23.0109 | 23.5946 | 23.7732 | 489 / 489 | — | — | 98.7 |
| gpui 0.2.2 | B2 | 23.6272 | 26.8919 | 30.6696 | 489 / 497 | — | — | 97.7 |
| gpui 0.2.2 | B3 | 11.4077 | 17.7530 | 20.3785 | 10,023 / 10,023 | — | — | 80.2 |
| gpui 0.2.2 | B4 | 0.4913 | 0.5316 | 0.5433 | 734 / 757 | — | — | 51.3 |
| gpui 0.2.2 | B5 | 2.5524 | 4.1001 | 5.0300 | 8,579 / 8,579 | — | — | 15.6 |
| gpui 0.2.2 | B6 | Skip | — | — | — | — | — | — |
| gpui 0.2.2 | B7 | 0.6641 | 0.6718 | 0.6776 | 545 / 547 | — | — | 12.9 |

## Build and edit costs

| Framework | Cold release s | One-line Rust edit s | Stripped release bytes |
| --- | ---: | ---: | ---: |
| fret | 47.72 | 0.77 | 9,303,392 |
| egui | 27.53 | 0.49 | 4,279,840 |
| slint | 65.77 | 0.79 | 12,613,376 |
| gpui | 97.73 | 1.19 | 4,329,680 |

## Measured phases

- fret B1 · Local fill binding, layout, extraction and wgpu prepare/staging. Synchronous offscreen encoding, submission and wait outside the sample
- fret B2 · Contained A/AA binding, layout, extraction and wgpu prepare/staging. Synchronous offscreen encoding, submission and wait outside the sample
- fret B3 · Selection write and selector flush over 10,000 retained rows
- fret B4 · Window planning, NodePool, layout and draw extraction for both a 100,000-row variable list and a dual-axis grid
- fret B5 · Taffy layout and draw extraction with Parley text wraps across 500 nested Flex/Grid nodes
- fret B6 · Writes alternate full propagation and first-fork equality cutoff in a 1,000-path diamond DAG
- fret B7 · KDL parse and in-place blueprint patch of one color rule across 500 keyed authored nodes
- egui B1 · 100 × 100 tile UI pass with one fill update, 2,000 labels and CPU tessellation
- egui B2 · 100 × 100 tile UI pass with one clipped A/AA edit, native text layout and CPU tessellation
- egui B3 · 10,000-row immediate layout and selection move with CPU tessellation of visible rows
- egui B4 · Two 960 × 768 scroll panes with 100,000 variable-height rows each. Visible list and 2D grid painting and CPU tessellation
- egui B5 · 960/992 × 768 resize through 500 nested grid, column and label elements. Native text wrap and CPU tessellation
- egui B6 skipped. egui has no native reactive DAG API
- egui B7 · 500 editable rows rebuilt by the native UI pass after one background change. CPU tessellation and no source parsing
- slint B1 · 10k tiles and 2k labels; interpreter fill binding update and partial software raster
- slint B2 · 10k tiles and 2k labels; interpreter A/AA edit, clipped text shaping and partial software raster
- slint B3 · 10k retained interpreter rows; two visible VecModel row updates and partial software raster
- slint B4 · Two 960 x 768 ListViews with 100k variable-height rows each; list and 100-column grid scroll plus software raster; vertical virtualization only
- slint B5 · 960/992 x 768 resize; 500 interpreter box-layout, grid and system-font wrapped text nodes; software raster
- slint B6 · 1,000 Slint property nodes in 333 diamonds; final fork values stay equal; interpreter input write and lazy terminal read
- slint B7 · 500 authored Slint nodes (Flickable and 499 TextInputs); one color literal edit, runtime parse and compile, create and replace the instance with fresh UI state
- gpui B1 · One tile fill change with GPUI row view caching, CPU layout and scene construction; mock text and no GPU submission.
- gpui B2 · One clipped A/AA edit with GPUI row view caching, CPU layout and scene construction; mock text metrics, zero glyph raster bounds, and no GPU submission.
- gpui B3 · Move selection between two visible rows of a non-virtualized 10,000-row view; rebuild elements, lay out and record the CPU scene.
- gpui B4 · Scroll a 100,000-row variable-height list and a 100,000 by 100 grid in 960 by 768 panes. GPUI ListState measures rows lazily and the grid culls columns explicitly. CPU layout and scene construction.
- gpui B5 · Simulated 960/992 by 768 resize through the GPUI window callback; 500 nested Flex/Grid nodes and mock-metric wrapped text. CPU layout and scene construction.
- gpui B6 skipped. GPUI has no declarative reactive diamond DAG with an equality cutoff.
- gpui B7 · One fill property edit and GPUI root replacement, rebuilding 500 children through CPU layout and scene construction. Runtime baseline with no source parser or view state reconciliation.
