# Fret

**A pure-Rust, hostless, data-driven retained UI engine for game HUDs and 3D/GPU studio tools.**
Embed Fret in your own `wgpu::RenderPass`, or use the same retained runtime with the optional
`fret-cpu` software backend for 2D UI. Your engine owns the window, event loop and render graph.

## Showcases

### Phantom // Rift, a stylized 3D game HUD

`RenderSlot` places a live Reverse-Z arena between the background HUD and foreground overlays
in one caller-owned pass. The HUD layers tilted panels, `DstIn` alpha cut-ins over `BackdropBlur`,
and radial cooldown fills. Transparent icon corners pass input through, and eight-way gamepad
navigation drives a `RadialMenu` and `HoldButton`.
[HUD source](examples/phantom_hud.fret) | [Frame measurements](docs/why-fret.md#phantom--rift)

### Studio, a 3D/GPU workbench

The `editor` example uses `@fret-ui/studio` around a live 3D viewport. The main window supports
split panes, tabs and floating panels. The workbench includes a virtualized outliner and log
console, multi-selection editing with Undo, interactive curves and gradient ramps, and on-demand
DevTools.
[Editor source](crates/fret-host/examples/editor) | [Studio registry](registries/fret-ui-studio) |
[Frame measurements](docs/why-fret.md#3d-and-gpu-studio-workbench)

## Try it

Run from a checkout with Rust 1.95 or newer and a native `wgpu` adapter.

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
and lightweight companion utilities. These windows share the `.fret` authoring model, bindings
and controls used by the HUD and editor. Enable `fret-host`'s `backend-cpu` feature for software
presentation through `softbuffer` on native desktop or Canvas2D in the browser. In the browser,
`HostBackend::Auto` selects Canvas2D if WebGPU initialization fails.
[App and Studio registries](registries/README.md) | [Software backend](crates/fret-cpu/README.md) |
[CPU host setup](crates/fret-host/README.md#software-rendering)

![App Project Settings dialog over the Studio workspace in the dual-registry fixture](kits/fret-test/tests/goldens/dual-dark.png)

## Architecture at a glance

| Layer | Crates and assets |
| --- | --- |
| Retained runtime | `fret-core` owns the structure-of-arrays `UiTree`, layout, text, input and semantics. `fret-data` compiles KDL v2 `.fret` files, bindings and themes. |
| Controls and workbench subsystems | `fret-base` provides headless controls and virtualization. `fret-canvas`, `fret-inspector` and `fret-devtools` handle specialized workflows. The optional hostless `fret-dockspace` kit adapts `dockspace` to Fret panes. |
| Rendering | `fret-render` defines the shared `DrawList`. `fret-wgpu` records into caller-owned passes with a cap of five built-in WGSL files. `fret-cpu` rasterizes into caller-owned pixel buffers. |
| Optional integrations | `fret-a11y` projects semantics to AccessKit. `fret-host` supplies a native `winit` shell. [Companion kits](kits/README.md) provide assets, testing, binding generation and more. |

The workspace enforces `unsafe_code = "forbid"`. The retained core reuses layout, text and
paint storage, and the warmed HUD path verifies allocation-free extraction.
[Architecture and documentation map](docs/architecture.md) |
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
[Implementation plans](docs/plans/README.md) | [Changelog](CHANGELOG.md)

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
