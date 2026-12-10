# <img src="assets/fret-icon.svg" width="36" align="absmiddle" alt="Fret logo"> Fret

**Hostless retained UI in pure Rust for game HUDs, 3D workbenches, and desktop tools.**

[Visit fret-ui.dev](https://fret-ui.dev) · [Open the live WebGPU Safe Game UI Mod Playground](https://fret-ui.dev/demos/playground/) to edit a HUD in place and see how Fret handles invalid mods while preserving the live UI.

Fret gives engines a retained UI layer in the vein of NoesisGUI, Unity UI Toolkit, and Unreal Slate. Author UI in `.fret` and supply state, time, input, and assets from your host. Record into an existing `wgpu::RenderPass`, rasterize into your own pixels with `fret-cpu`, or translate the C99 render packet in another engine. [C and C++ integration](ffi/fret-ffi/README.md) · [Bevy integration](bridges/fret-bevy/README.md)

### Embed in your Rust frame loop

This frame uses an existing mount, text cache, renderer, and caller-owned render pass.

```rust
use fret_base::UiSurfaceRuntime;
use fret_core::layout::ViewportMetrics;
use fret_data::frame::{SurfaceFrame, SurfaceFrameInput};
use fret_wgpu::UiRenderPass;

let input = SurfaceFrameInput::new(mount.root(), ViewportMetrics::new(logical_size), scale, dt);
let surface = input.render_surface();
let frame = SurfaceFrame {
    tree: &mut tree, store: &mut store, text: &mut text,
    paint_cache: &mut paint, draw_list: &mut draw_list,
};
UiSurfaceRuntime::new(frame, &mut controls).step(input, [&mut mount])?;
renderer.prepare_with_resolver(&mut state, &queue, &draw_list, target, surface, &text)?;
let mut pass = UiRenderPass::new(&mut engine_pass, attachment_size);
renderer.render_screen(&state, &mut pass)?;
```

The [egui coexistence sample](examples/egui-coexistence/) records an egui inspector and a Fret HUD into one render pass. The [downstream integration receipt](docs/downstream-integration-receipt.md) records the work needed to embed, test, and upgrade a host integration.

### Commercial use and stability

The Fret stack is **MIT OR Apache-2.0**, so you can ship it in closed-source console games and commercial VST3 plugins. The native runtime evaluates verified `.fretb` data with zero scripting VM and zero JIT. On iOS, data-only OTA updates can change UI within the behavior shipped in the App Store binary. [MIT](LICENSE-MIT) · [Apache-2.0](LICENSE-APACHE)

| Tier | Contract |
| --- | --- |
| **Tier 1 · Frozen** | The `@fret(1)` syntax envelope, the `.fretb` zero-trust verification contract, and the C99 `DrawList` packet POD layout in `fret.h` for ABI version 1. |
| **Tier 2 · `0.x` Evolving** | Rust host ergonomics in `fret-host`, Studio registry components, and integration APIs in `fret-graph` and `fret-bevy`. |

---

## Showcases

### Stylized RPG Menu — Three Kingdoms (`three_kingdoms_menu`)

Declarative diagonal masks, opening glass-shatter choreography, sprite-masked swallowtail banners, multi-character state switching, and CJK typography — authored in `.fret` and rendered in one GPU pass.

![Three Kingdoms stylized RPG menu showcase](docs/media/three_kingdoms_showcase.gif)

[Play Three Kingdoms](https://fret-ui.dev/demos/three-kingdoms/)

### Phantom // Rift — Stylized 3D Game HUD

`RenderSlot` interleaves a live Reverse-Z 3D arena between background HUD paint and foreground overlays inside a single caller-owned `wgpu::RenderPass`. Combines tilted 2.5D panels, `DstIn` alpha cut-ins over `BackdropBlur`, radial cooldown fills, pixel-accurate `AlphaHitMask` hit-testing, and eight-way gamepad navigation (`SpatialNav`, `RadialMenu`, `HoldButton`).

![Phantom // Rift stylized 3D game HUD showcase](docs/media/phantom_hud_showcase.gif)

[Run Phantom // Rift in your browser](https://fret-ui.dev/demos/phantom-hud/) | [HUD source](examples/phantom_hud.fret) | [Pass integration](crates/fret-host/examples/phantom_hud/gpu.rs) | [Frame measurements](docs/why-fret.md#phantom--rift)

### Studio — 3D / GPU Workbench

The `editor` example pairs the Studio registry with a live 3D viewport. It provides split panes, tabs, and floating panels via `dockspace`, a virtualized outliner and 100,000-row log console, reflected multi-selection editing with transactional Undo, interactive 1D curve and gradient ramp editors, and on-demand DevTools.

![Studio 3D and GPU workbench showcase](docs/media/studio_workbench_showcase.gif)

[Open the Studio browser workbench](https://fret-ui.dev/demos/studio/) | [Editor source](crates/fret-host/examples/editor) | [Studio registry](registries/fret-ui-studio) | [Frame measurements](docs/why-fret.md#3d-and-gpu-studio-workbench)

---

## Why Fret?

- **You own the loop, clock & render graph (Hostless by default):** Inject frame time, inputs, assets, and locales from your host. Record one shared `DrawList` ABI into your existing `wgpu::RenderPass` across `ScreenOverlay`, `Offscreen` render textures, or depth-tested, ray-picked `WorldSpace3D` panels (`RenderSlot` / `ExternalTexture`), or rasterize dirty rectangles with `fret-cpu`.
- **Enforced runtime budgets, not hype:**
  - **Retained memory:** `<= 8.35 MB` pre-layout (`8.32 MB` measured) and `<= 8.60 MB` post-layout (`8.49 MB` measured) for 10,000 authored nodes on 64-bit in a compact SoA `UiTree`.
  - **Warmed hot path:** `0 B` heap allocations and `0 B` GPU instance/atlas uploads on settled or no-op frames after warmup.
  - **Compact shared ABI:** `DrawCmd <= 64 B`, `QuadInstance <= 64 B`, `GlyphInstance <= 48 B`, `GpuClip == 112 B`; `fret-wgpu` stays capped at 5 built-in WGSL files.
  - **Bounded complexity:** `O(1)` single-node skin predicates and `O(W)` 1D/2D windowed virtualization with frozen headers.
- **Undo-ready host transactions & multi-selection (progressive complexity):** Local UI state stays a one-liner (`open <=> options_open`). When edits cross into your authoritative host model or a multi-select inspector — whether in a 3D editor, CAD/design tool, DAW, or workbench — native `Begin / Live / Commit / Cancel` edit leases and 4-state `Consensus<T>` (`Same`, `SameNull`, `Mixed`, `Unavailable`) keep your Undo stack as the single source of truth. Pairs with linear HDR & OKLCH colors, multi-seat gamepad/KBM routing (`@input_seat(.hud)`), and translator-ordered inline controller glyphs (`rich_text` + `input_prompt` via Parley `InlineBox`).
- **Safe, stateful hot-reload & zero-trust `.fretb` mounting:** Declarative `@fret(1)` assets link statically without a script VM or closures, computing an auditable **Survivor Map** (`PatchImpactReport`) that preserves focus, scroll anchors, edit drafts, and active IME preedit across structural edits (with atomic rollback on failure). Production builds can mount span-free `.fretb` binaries with **zero source parsing and zero `fret-syntax` dependency**, re-verifying types, write routes, `Secret` data/geometry taint, and physical `GpuAdmissionLimits` (offscreen megapixels, backdrop blurs, isolated layers) under active host grants before publishing a frame.

---

## Quick Taste: `.fret` + Rust Host

**1. Author the HUD in `src/hud.fret`.** Set it as the entry in your app's `fret.toml`. The cast button wraps a headless controller and exposes a paint part for reskinning. [Package specification](docs/fret-pkg-abi-spec.md)

```fret
@fret(1)

extern readonly mana: Int = "player.mana"
action cast(u64) = "hud.cast"

export tokens HudTokens as hud {
    button: Color = #244986
    hover: Color = #2e5da6
    focus: Color = #a6caff
}

export theme high_contrast for HudTokens {
    button = #000
    hover = #292929
    focus = #ffdf6b
}

skin CastButtonSkin {
    h: clamp(44dp, .fit, 72dp)
    pad_x: 14dp
    radius: 6dp
    bg: $hud.button
    color: #fff
    when .hover && !.disabled { bg: $hud.hover }
    when .focus_visible {
        outline: { width: 2dp, color: $hud.focus }
    }
    when .disabled { opacity: 0.5 }
}

component CastButton(label: String, disabled: Bool)
wraps headless::Button {
    event press()

    row(
        skin: CastButtonSkin,
        disabled: disabled,
        align_y: .center,
        a11y_label: label,
    ) as export part trigger: Skin<Paint> {
        text(label, selectable: false)
    }
}

export component SkillBar() {
    row @theme(
        apply: $env.prefers_high_contrast ?
            high_contrast : HudTokens,
    ) {
        CastButton &rift(
            label: f"Cast Rift ({mana} MP)",
            disabled: mana < 25,
        ) {
            export part cast_trigger = trigger
            on press => emit cast(1u64)
        }
    }
}
```

**2. Step state, settle typed intents, and record into your `wgpu::RenderPass` (`fret-bindgen` + `fret-wgpu`):**

```rust
use fret_base::UiSurfaceRuntime;
use fret_data::frame::SurfaceFrame;
use fret_wgpu::UiRenderPass;
use hud_ui::{Action, Bindings}; // generated by `fret-bindgen` — zero stringly-typed glue

// 1. Project host state through strongly-typed handles
let _ = bindings.paths.writer(&mut store).set_player_mana(player.mana);

// 2. Drain & settle UI intents against your own gameplay loop or Undo stack
for raw in store.drain_actions(&mut tree) {
    if let Some(Action::Cast(slot_id)) = bindings.decode_action(&raw) {
        game_world.try_cast(slot_id);
    }
}

// 3. Flush reactive bindings, lay out, extract DrawList, and record into your wgpu pass
UiSurfaceRuntime::new(
    SurfaceFrame { tree: &mut tree, store: &mut store, text: &mut text, paint_cache: &mut paint, draw_list: &mut draw_list },
    &mut base,
).step(frame_input, [&mut mount])?;

renderer.prepare_with_resolver(&mut pass_state, &queue, &draw_list, target, surface, &text)?;
let mut ui_pass = UiRenderPass::new(&mut caller_wgpu_rpass, attachment_size);
renderer.render_screen(&pass_state, &mut ui_pass)?;
```

---

## When NOT to Use Fret

- **10-line debug overlays or throwaway engine utilities:** If you want immediate-mode Rust directly reading and mutating `&mut state` with zero data-projection boundary, [`egui`](https://github.com/emilk/egui) is faster to write.
- **Window-first Rust desktop app frameworks:** If you want a batteries-included framework that owns native windows and application dispatch out of the box, look at [`GPUI`](https://www.gpui.rs/) or [`Iced`](https://iced.rs/).
- **Consumer mobile apps chasing platform-native chrome:** Fret does not attempt to mimic iOS Liquid Glass or Android system scroll physics. Use SwiftUI/UIKit or Jetpack Compose with a shared Rust core.
- **Arbitrary HTML/CSS web documents or Turing-complete frontend scripts:** Fret intentionally omits tree combinators, `:has()`, and embedded JS/Lua VMs to guarantee `O(1)` styling, bounded frame costs, and safe untrusted `.fretb` mounting. Use Blitz or a WebView when you need full web semantics.

---

## FAQ

**Why invent `.fret` instead of writing UI in Rust closures or embedding Lua?**
Three concrete requirements that Rust closures and dynamic scripts cannot satisfy together:
1. **Millisecond in-place hot-reload without `rustc` waits** — writable by artists, designers, and Coding Agents while preserving live focus, scroll, and IME state.
2. **Pre-mount static verification & sandboxing** — types, write routes, `Secret` taint, and physical GPU/layout admission budgets are checked *before* a frame runs (and `.fretb` ships with zero parser dependency).
3. **Statically analyzable reactivity** — explicit dependency paths and single-node styling prevent accidental whole-tree relayouts and cascade storms.

**Do I have to use `fret-host` (`winit`)?**
No. `fret-host` is an optional shell. Engines embed `fret-core` + `fret-data` + `fret-wgpu` (or `fret-cpu`) directly inside an existing window, event loop, and render pass.

---

## Native Desktop & Software Rendering

Use the App registry with `fret-host` for launchers, settings and account dialogs, crash reporters, and companion utilities. The App registry shares the binding model and headless controls used by the HUD and Studio workbench. Enable `fret-host`'s `backend-cpu` feature to rasterize through `softbuffer` on native desktop or Canvas2D on the web (`HostBackend::Auto` falls back to Canvas2D if WebGPU is unavailable).

[App and Studio registries](registries/README.md) | [Software backend](crates/fret-cpu/README.md) | [CPU host setup](crates/fret-host/README.md#software-rendering)

![App Project Settings dialog over the Studio workspace in the dual-registry fixture](kits/fret-test/tests/goldens/dual-dark.png)

---

## Architecture & Crate Topology

The root workspace enforces `unsafe_code = "forbid"`. The standalone C ABI crate owns pointer validation outside that workspace. Mounting `.fretb` in a runtime-only build needs zero `fret-syntax` dependency. `tools/check_boundaries.py` checks crate layering and the prohibition on `chrono`.

| Layer | Crates / Packages | Role |
| --- | --- | --- |
| **Hostless Kernel** | `fret-core`, `fret-data`, `fret-render` | Compact SoA `UiTree`, incremental `taffy` layout & `parley` text, 2PC `DataStore`, `.fretb` verifier, backend-neutral `DrawList` & `DamageRegion`. |
| **Controls & Workbench** | `fret-base`, `fret-inspector`, `fret-canvas`, `fret-devtools`, `fret-dockspace` | Skin-agnostic headless controls, `Consensus<T>` reflected property editors, 2D vector canvas, on-demand cascade/frame inspector, hostless `dockspace` adapter. |
| **Backends & A11y** | `fret-wgpu`, `fret-cpu`, `fret-a11y` | Caller-owned `wgpu` pass integration (optional `vello`), pure-Rust dirty-rect software rasterizer, incremental `AccessKit` projection. |
| **Optional Shell** | `fret-host` | Standalone `winit` desktop windowing, native accessibility, multi-MIME clipboard, Airspace Firewall, and live hot-reload watcher. |
| **External Bridges** | `fret-ffi`, `fret-bevy` | C99 packet recording for non-`wgpu` engines, and shared-device `wgpu` integration for Bevy. |
| **Language & ABI** | `fret-syntax`, `fret-compiler`, `fret-loader` | Lossless `@fret(1)` parsing, formatting, type checking, package compilation, and binary verification. |
| **Tooling & Kits** | `fret-lsp`, `fret-bindgen`, `fret-cli`, `fret-test` | IDE language server, static Rust codegen, conformance CLI, and stateful/golden harness. |
| **Open Registries** | App, Studio, Icons | `.fret` skins for desktop apps and dense 3D workbenches, plus shared icons. |

---

## Try It

Run from a checkout with Rust 1.100+ and a native `wgpu` adapter:

| Example | Command |
| --- | --- |
| Phantom // Rift 3D HUD | `cargo run --release -p fret-host --example phantom_hud` |
| Studio 3D workbench | `cargo run --release -p fret-host --example editor` |
| App & Studio component gallery | `cargo run --release -p fret-host --example gallery` |

Layouts, themes, and bindings live in `.fret` assets and reload in place while the application runs.

---

## Verification & Documentation

Every control family is tested across three orthogonal layers: **L1** dual-skin headless interaction tests (proving controls are skin-agnostic), **L2** live `accesskit_consumer::Tree` incremental accessibility & focus audits, and **L3** `ddmin`-shrunk stateful property fuzzing (comparing retained layout against clean-cache Taffy passes on every step), backed by exact CPU pixel baselines and real-adapter GPU goldens.

```bash
cargo fmt --all -- --check
cargo test --workspace
cargo test --manifest-path kits/Cargo.toml --workspace
cargo test --manifest-path fuzz/Cargo.toml --locked --test corpus
cargo clippy --workspace --all-targets -- -D warnings
python3 tools/check_boundaries.py
```

[Architecture Overview](docs/architecture.md) | [Core Runtime Contracts & Budgets](docs/contracts.md) | [The `.fret` Language Specification](docs/fret-language-spec.md) | [Engine Integration Guide](docs/engine-integration.md) | [Why Fret & Peer Comparison](docs/why-fret.md) | [Benchmark Results](benches/fret-bench/RESULTS.md) | [Implementation Plans](docs/plans/README.md) | [Changelog](CHANGELOG.md)

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
