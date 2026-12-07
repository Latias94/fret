# Why Fret?

Fret is a **pure-Rust, hostless, data-driven retained UI engine for game HUDs and 3D/GPU studio
tools**. Embed its `wgpu` renderer in a pass your engine already owns. The same retained model
also drives native desktop tools and 2D software surfaces through optional `fret-cpu`.

## Game HUD and studio workbench

### Phantom // Rift

The arena example records Reverse-Z 3D geometry in a `RenderSlot` between background HUD paint
and foreground UI in the same `wgpu::RenderPass`. Tilted 2.5D panels, `DstIn` alpha cut-ins over
`BackdropBlur`, and radial cooldown fills come from the authored HUD. `AlphaHitMask` passes input
through transparent sprite pixels. Eight-way gamepad `SpatialNav`, a right-stick `RadialMenu`,
and `HoldButton` cover directional selection and held confirmation.
[HUD asset](../examples/phantom_hud.fret) |
[Pass integration](../crates/fret-host/examples/phantom_hud/gpu.rs)

The warmed combat cooldown and dialogue reveal cases have mean CPU update and extraction times
of **11.4–18.9 µs** per frame, with **zero heap allocations** over 128 frames per case. The
GPU pass and presentation run outside this measurement.
[Timing and allocation test](../crates/fret-host/tests/phantom_hud.rs)

### 3D and GPU studio workbench

`@fret-ui/studio` supplies the dense `.fret` skin for `editor`. The example wires a live external
GPU texture into the viewport and uses the modular workbench APIs for everyday editing tasks.
[Editor layout](../examples/editor.fret) | [Studio registry](../registries/fret-ui-studio)

- `dockspace` provides tabs, split targets, and floating panes within the primary window.
  `fret-dockspace` connects the layout to retained Fret panes and text measurement.
- `TreeOutliner` supports filtering and inline rename. The virtualized `LogConsole` handles
  100,000 entries with recycled rows.
- `fret-inspector` provides reflected multi-select scrubbing, HDR/OKHSL color picking, four
  keyframe states and transaction-based Undo.
- `fret-canvas` backs the live 1D curve editor and multi-stop gradient ramp.
- `fret-devtools` offers Elements, Cascade, Store, Events and Perf tabs. Closing it removes its
  observer and stops frame sampling.

On Apple M4, the offscreen scene measured **4.3 ms p95** through CPU submission and GPU
completion, under the **8.33 ms** frame budget at 120 Hz. The workbench peaked at **25 renderer
draws** and **950 resident UI nodes**. The runner orbits the camera and scrolls the hierarchy
at 1280 × 760, with 16 warmup frames and 120 timed samples. It reports the scene and the
100,000-entry console separately.
[Offscreen runner](../crates/fret-host/examples/editor/headless.rs)

## How it fits in Rust

| Project | Typical fit and integration model |
| --- | --- |
| Fret | Retained `.fret` HUDs and GPU tools. The caller owns input routing, the device, render passes, windows and event loop. `RenderSlot` interleaves caller draws with UI in paint order. |
| `egui` | Immediate-mode panels, including in-engine debugging and prototyping. `egui-wgpu` can embed in a caller's `wgpu` pass. |
| `bevy_ui` | Retained ECS UI integrated with Bevy's app and render systems. |
| `gpui` and `iced` | General desktop UI. Their standard application APIs manage native windows and event dispatch. |

Fret combines direct pass integration with a persistent structure-of-arrays `UiTree` and authored
UI data. `NodeId`s and layout caches survive between frames. Interned `DataStore` paths feed a
static expression DAG, and interactions emit serializable `UiAction`s. Zero-recompile hot reload
reconciles keyed nodes in place and can preserve focus, scroll and drafts. The host supplies the
source bytes and controls when to reload. The offscreen live HUD check reports save-to-commit
and save-to-GPU-submit timings separately. It enforces a 16 ms save-to-submit budget for
blueprint, theme, atlas, and instance color changes and measures shader recompilation separately.
[Hot-reload ADR](adr/0005-keyed-reconciliation.md) |
[Live HUD reload checks](../examples/README.md#live-hud-and-visual-ui-inspector)

Fret's stateful fuzzer and property tests share an operation model for host receipts, reloads,
virtualized rows, and input. After each operation the harness compares retained layout against a
clean-cache Taffy pass and replays emitted updates into an AccessKit consumer. CI compares exact
CPU pixels across its OS matrix and runs GPU pixel and CPU/GPU parity checks on macOS with scene
tolerances and adapter metadata. A pixel mismatch saves `expected.png`, `actual.png`, `diff.png`,
and a side-by-side `report.html`. A missing or unreadable baseline saves `actual.png` and an
HTML error report.
[Stateful harness](../kits/fret-test/src/stateful/mod.rs) | [Pixel scenes](../kits/fret-ui-assets/tests/pixel_goldens.rs)

### When to pick something else

Architecture has no free lunch. Every core advantage above comes with a deliberate trade-off:

- **Ad-hoc debug panels and throwaway internal tools**: If you want ten lines of Rust reading and
  mutating `&mut state` directly with zero data-projection boilerplate, `egui` is a better fit.
- **Single-language pure-Rust refactoring.** The `.fret` and Rust boundary supports live skinning
  and sandboxed mods. Projecting Rust values into `UiValue` and generated `fret-bindgen` handles
  adds a step to host refactors. A code-driven Rust UI fits projects that want a single language.
- **Web-ecosystem SaaS desktop apps**: Teams centered on browser APIs, arbitrary CSS descendant
  selectors (`:has()`, `::before`), or existing web component ecosystems should stay on their web
  stack rather than adopting Fret's `O(1)` single-node selector model.

### Where frame work goes

| Stage | What Fret reuses |
| --- | --- |
| Bindings | Value-indexed selector buckets find subscribers in `O(1)` and fan out to the `k` matching targets. Derived expressions use equality cutoff. |
| Layout and text | Per-node Taffy caches and containment bound layout invalidation. Parley's measurement and shaping paths have separate caches. |
| Virtualization | `VirtualRowPool` recycles retained rows around the visible window. `VirtualAxis` supports variable-height offsets. |
| Extraction | A reusable `DrawList` and `PaintCache` retain storage. B1 and B3 report zero Rust allocations in their warmed paths. |
| GPU recording | Overlap-aware batching preserves visual order. Quads and glyphs use per-instance clipping, and `fret-wgpu` uses at most five built-in WGSL files. |

The Apple M4 workload results include a **0.731 ms p95** B1 local update through GPU staging
with two draws and a **0.246 ms p95** B3 selection update through CPU extraction. B4 includes
completion of a Fret offscreen GPU frame. Peer timings cover different phases, as documented
in the results. [B1–B7 timings and phase boundaries](../benches/fret-bench/RESULTS.md)

## Native desktop with `@fret-ui/app`

App is the same engine's native desktop layer for launchers, settings and account dialogs, crash
reporters, and lightweight companion utilities. It supplies themed `.fret` controls and can
share a window and color scheme with Studio while keeping its own spacing and typography.
Teams building SaaS desktop apps around browser widgets can use their existing web stack.
[App registry](../registries/fret-ui-app) | [App and Studio coexistence fixture](../registries/coexistence.fret)

Optional `fret-cpu` rasterizes the same `DrawList` into caller-owned pixel buffers without a
GPU driver. It redraws up to three dirty rectangles per `DamageRegion`. The warmed 800 × 600
single-node move measured **73.7 µs median** over 64 samples with zero heap allocations. That
timing includes the node update, draw extraction and software rasterization.
With `backend-cpu`, `fret-host` presents through `softbuffer` on desktop. In the browser,
`HostBackend::Auto` tries WebGPU and falls back to Canvas2D if initialization fails. 3D
`RenderSlot` interleaving and custom WGSL use `fret-wgpu`.
[CPU damage test](../crates/fret-cpu/tests/damage.rs) |
[CPU renderer](../crates/fret-cpu/README.md) | [Host backend selection](../crates/fret-host/README.md#software-rendering)

## Reproduce the showcases

Run from the repository root. The editor command uses an offscreen `wgpu` adapter.

```bash
cargo test --release -p fret-host --test phantom_hud warmed_frame_has_no_heap_allocations -- --nocapture
cargo run --release -p fret-host --example editor -- --headless
cargo test --release -p fret-cpu --test damage warmed_incremental_frame_allocates_nothing -- --nocapture
```

[Examples guide](../examples/README.md) | [Engine integration](engine-integration.md) |
[Architecture](architecture.md)
