# Fret

**A pure-Rust, hostless, data-driven retained UI engine for game HUDs and 3D/GPU studio tools.**
Embed Fret in your own `wgpu::RenderPass`, or use the same retained runtime with the optional
`fret-cpu` software backend for 2D UI. Your engine owns the window, event loop and render graph.

## Showcases

### Phantom // Rift, a stylized 3D game HUD

`RenderSlot` places a live Reverse-Z arena between the background HUD and foreground overlays
in one caller-owned pass. The HUD layers 2.5D perspective, `DstIn` alpha cut-ins over
`BackdropBlur`, and radial cooldown fills. `AlphaHitMask` lets transparent icon corners pass
input through, while eight-way gamepad navigation drives a `RadialMenu` and `HoldButton`.
The warmed combat and dialogue test measures **11.4–18.9 µs per CPU update and extraction
with zero heap allocations**. [HUD source](examples/phantom_hud.fret) |
[Frame test](crates/fret-host/tests/phantom_hud.rs) |
[Recorded result and scope](docs/why-fret.md#game-hud-and-studio-workbench)

### Studio, a 3D/GPU workbench

The `editor` example uses `@fret-ui/studio` around a live 3D viewport. `fret-dock` supplies
five-way docking and native tear-out. A virtualized `TreeOutliner` navigates the scene and a
virtualized console handles 100,000 log entries. `fret-inspector` supports multi-selection
scrubbing, an HDR/OKHSL color picker, four keyframe states and Undo. `fret-canvas` supplies
interactive 1D curves and gradient ramps. The five-tab `fret-devtools` panel samples only
while open. The Apple M4 offscreen scene run recorded **4.3 ms p95 through submission and GPU
wait**, below the **8.33 ms** frame budget at 120 Hz. The workbench peaked at **25 draws** and
**950 resident UI nodes**. [Editor source](crates/fret-host/examples/editor) |
[Studio registry](registries/fret-ui-studio) |
[Recorded result and scope](docs/why-fret.md#3d-and-gpu-studio-workbench)

## Try it

Run from a checkout with a current stable Rust toolchain and a native `wgpu` adapter.

| Example | Command |
| --- | --- |
| Phantom // Rift HUD | `cargo run --release -p fret-host --example phantom_hud` |
| Studio workbench | `cargo run --release -p fret-host --example editor` |
| App and Studio component gallery | `cargo run --release -p fret-host --example gallery` |

Layouts, themes and bindings live in `.fret` assets and can reload while the app runs.
[Engine integration guide](docs/engine-integration.md) |
[Native and WebGPU embedding example](examples/README.md#game-hud-and-diegetic-3d-ui) |
[`.fret` language reference](docs/fret-language-spec.md)

## Native desktop with the same engine

Use `@fret-ui/app` with `fret-host` for launchers, settings and account dialogs, crash reporters,
and lightweight companion utilities. These windows use the same `.fret` authoring model,
bindings and controls as the HUD or editor. Pair App with optional `fret-cpu` for 2D software
rendering without a GPU driver. `DamageRegion` tracks up to three dirty rectangles. The warmed
800 × 600 incremental redraw measured **73.7 µs median**. `HostBackend::Auto` offers a Canvas2D
fallback when WebGPU initialization fails.
[App and Studio registries](registries/README.md) | [Software backend](crates/fret-cpu/README.md) |
[CPU host setup](crates/fret-host/README.md#software-rendering)

![App Project Settings dialog over the Studio workspace in the dual-registry fixture](kits/fret-test/tests/goldens/dual-dark.png)

## Architecture at a glance

| Layer | Crates and assets |
| --- | --- |
| Retained runtime | `fret-core` owns the structure-of-arrays `UiTree`, layout, text, input and semantics. `fret-data` compiles KDL v2 `.fret` files, bindings and themes. |
| Controls and workbench subsystems | `fret-base` provides headless controls and virtualization. `fret-dock`, `fret-canvas`, `fret-inspector` and `fret-devtools` handle specialized workflows. |
| Rendering | `fret-render` defines the shared `DrawList`. `fret-wgpu` records into caller-owned passes with a cap of five built-in WGSL files. `fret-cpu` rasterizes into caller-owned pixel buffers. |
| Optional integrations | `fret-a11y` projects semantics to AccessKit. `fret-host` supplies a native `winit` shell. [Companion kits](kits/README.md) provide assets, testing, binding generation and more. |

The workspace enforces `unsafe_code = "forbid"`. The retained core reuses layout, text and
paint storage, and the warmed HUD path verifies allocation-free extraction.
[Full architecture and Plan 10 migration](docs/architecture.md) |
[Why Fret and how it compares with Rust peers](docs/why-fret.md)

## Verify locally

```bash
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
python3 tools/check_boundaries.py
```

[Showcase checks](docs/why-fret.md#reproduce-the-showcases) |
[Benchmark results and measured phases](benches/fret-bench/RESULTS.md) |
[Development and release checks](docs/development-plan.md) | [Changelog](CHANGELOG.md)

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
