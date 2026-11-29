# Fret

<p align="center">
  <img src="https://raw.githubusercontent.com/Latias94/fret/main/assets/fret-icon.svg" width="112" height="112" alt="Fret icon" />
</p>

<p align="center">
  <strong>Hostless, data-driven retained UI in pure safe Rust for <code>wgpu</code> game engines and zero-copy 3D editors.</strong>
</p>

<p align="center">
  <code>~21k LOC</code> | <code>0 unsafe</code> | <code>0 core proc-macros</code> | <code>4 built-in WGSL</code> | <code>Desktop + WASM/WebGPU</code>
</p>

**Fret** brings the **Unity UI Toolkit / NoesisGUI / RmlUi** paradigm to pure Rust: a single persistent SoA scene graph (`UiTree`), declarative `.fret` (KDL v2) assets, static-DAG reactive bindings (`DataStore`), and a lean `wgpu` instanced renderer that plugs straight into your engine's existing `wgpu::RenderPass` — or runs standalone with multi-window `dockspace` via optional `fret-host`.

One core runtime powers both:
- **In-engine / in-game UI**: HUDs, complex inventories, 9-slice sprite atlases (`tex-packer`), batchable custom WGSL materials & vertex-pulled UI particles, `WorldSpace3D` diegetic panels with depth-sorted raycast arbitration, gamepad `SpatialNav`, separate `UiCue` audio/haptic queues, and WASM/WebGPU.
- **Zero-copy `wgpu` editors & GPU tools**: reflection-driven inspectors (`UiReflect`) with single-step Undo coalescing, `SegmentTree`-backed 100k virtualized trees/consoles, zero-copy `ExternalTextureDesc` 3D/2D viewports, optional `--features vello` vector pre-passes, incremental `accesskit`, self-hosted Visual UI Inspector, and multi-viewport docking (`dockspace`).

---

## Why Fret? (Measured Highlights)

> Deep dive on design philosophy, the 5-layer performance stack, and honest comparisons with `egui`, `gpui`, `slint`, `iced`, `bevy_ui`, Godot, Unreal, and Blender: **[Read `docs/why-fret.md`](https://github.com/Latias94/fret/blob/main/docs/why-fret.md)**.

- **True Single-Model Retained SoA**: Permanent `NodeId`s in compact `slotmap` SoA columns + 1:1 mirrored `TaffyTree` (`taffy 0.16`) + 2-tier `parley 0.13` text cache + O(1) `DataStore` selector fanout. Zero closures on the UI tree and zero cross-frame replay machinery.
- **5-Layer Performance Stack** *(Apple M4 / Metal measured)*:
  - **10,000 nodes + 2,000 text (local paint update)**: **~0.3 ms** CPU p95, **2 draw calls**, **0 Rust heap allocations** (balanced R-tree `BoundsTree` + per-instance shader clipping + single grow-only storage buffer + procedural `TriangleStrip 0..4` SDF).
  - **Live HUD hot-reload** (`.fret` / WGSL / theme / atlas save → first GPU submit): **≤ 2.76 ms** (< 16 ms budget), preserving focus, scroll, drafts & cooldown state. **500-node full `.fret` hot-reload**: **14.24 ms** p95. [B7 results](https://github.com/Latias94/fret/blob/main/benches/fret-bench/RESULTS.md)
- **Compiler-Free Hot-Reload & Sandboxing**: Editing `.fret` assets never invokes `rustc`, a linker, or binary hot-patching (`Subsecond`) — works identically across Debug, Release, WASM/WebGPU, game mods, and sandboxed AI `PatchOp` streaming with atomic shadow-draft rollback.
- **Three First-Class `UiSurface` Modes**: `ScreenOverlay`, `Offscreen` (bidirectional RenderTextures / curved 3D meshes), and `WorldSpace3D` (depth-tested 3D panels & XR multi-eye stereo) — supporting 4× MSAA and HDR `Rgba16Float` targets out of the box.
- The six core crates have a combined 27,500 LOC ceiling, a five-shader WGSL cap, and a 12 ADR cap. The workspace forbids `unsafe` and the core crates have no direct `syn`, `quote`, or `proc-macro2` dependency. [Boundary check](https://github.com/Latias94/fret/blob/main/tools/check_boundaries.py)

---

## Declarative `.fret` & Hostless Embedding

### 1. Declarative `.fret` (KDL v2)

See [`examples/hud.fret`](https://github.com/Latias94/fret/blob/main/examples/hud.fret), [`examples/editor.fret`](https://github.com/Latias94/fret/blob/main/examples/editor.fret), and the [`.fret` Language Reference](https://github.com/Latias94/fret/blob/main/docs/fret-language-spec.md):

```kdl
tokens {
    accent "#77f5df"
    surface "#132332"
}

style ".skill" {
    height 48
    radius 8
    bg $surface
    transition "bg" "160ms" "ease-out"
}
style ".skill:hover" { bg "#244154"; }

template "PlayerHud" {
    box class="hud-root" padding=16 {
        nine_slice id="panel" texture="{hud.atlas}" uv="{hud.panel_uv}" nine-slice="{hud.panel_insets}" padding=12 {
            text value="{player.name}" class="title"
            custom id="cooldown" material="hud_glow.wgsl" width=128 height=128
            button id="cast" class="skill" label="Cast" on-click="hud.cast"
        }
    }
}
```

### 2. Hostless `wgpu::RenderPass` Integration (No `fret-host` Required)

```mermaid
flowchart LR
  Input["InputEvent / 3D Ray"] --> Tree["UiTree + DataStore"]
  Tree -->|"layout_tree + extract_draw_list"| DrawList["Reusable DrawList"]
  DrawList -->|"renderer.prepare_with_fonts"| PassState["Per-Surface UiPassState"]
  PassState -->|"renderer.render(&mut pass)"| Pass["Engine wgpu::RenderPass"]
```

Your game engine keeps full ownership of the window, event loop, fixed-timestep simulation, MSAA/HDR render graph, and 3D picking arbitration (`PointerEvents` / `WorldUiHit`).

---

## Workspace Topology

| Crate | Budget | Responsibility |
| --- | --- | --- |
| [`fret-render`](https://github.com/Latias94/fret/tree/main/crates/fret-render) | ≤ 2,000 LOC | Backend-neutral `DrawList`, `UiSurface`, atlas/9-slice/material/viewport contracts |
| [`fret-core`](https://github.com/Latias94/fret/tree/main/crates/fret-core) | ≤ 6,000 LOC | SoA `UiTree`, incremental `taffy 0.16` layout + RTL, `parley 0.13` text/IME/RichText, 2D & 3D-ray hit-test, headless behaviors, semantics & `observe` |
| [`fret-data`](https://github.com/Latias94/fret/tree/main/crates/fret-data) | ≤ 5,000 LOC | `.fret` KDL v2 parser, `PathId` `DataStore`, static-DAG `CompiledExpr`, `Localizer`, Sans-IO `AssetProvider`, `UiSchema`/`UiReflect`, sandboxed `PatchOp` & hot-reload |
| [`fret-wgpu`](https://github.com/Latias94/fret/tree/main/crates/fret-wgpu) | ≤ 6,000 LOC | Bring-your-own-`wgpu` Extract/Prepare/Render backend (4 built-in WGSL, balanced R-tree `BoundsTree`, glyph atlas, MSAA/HDR, optional `--features vello`) |
| [`fret-widgets`](https://github.com/Latias94/fret/tree/main/crates/fret-widgets) | ≤ 5,000 LOC | ≤ 12 orthogonal unstyled primitives, `SegmentTree` `VirtualAxis` + `NodePool`, reflection Inspector & self-hosted Visual UI Inspector |
| [`fret-host`](https://github.com/Latias94/fret/tree/main/crates/fret-host) | ≤ 3,500 LOC | Optional standalone `winit` multi-window shell, `dockspace` atomic tear-out docking, incremental `accesskit`, live file/atlas hot-reload watcher |

Use the `.fret` app and studio packs for themed components and the companion kits for headless
tables, asset grids, testing, reflection derives, binding generation, and Fluent localization.
[Component registries](https://github.com/Latias94/fret/tree/main/registries) · [Companion kits](https://github.com/Latias94/fret/tree/main/kits)

The isolated benchmark workspace compares seven workloads across Fret, egui, Slint, and GPUI.
[Results and reproduction commands](https://github.com/Latias94/fret/tree/main/benches/fret-bench)

---

## When to Use Fret (and When Not To)

| Use Case | Recommendation | Why |
| --- | --- | --- |
| Custom `wgpu` game HUDs, inventories, 3D diegetic UI, gamepad menus | **Use Fret** | Hostless `RenderPass` guest, MSAA/HDR/3D, custom WGSL particles, 2 ms `.fret` artist hot-reload, sandboxed mods |
| 3D scene editors, DCCs, engine tooling with live viewports & 100k lists | **Use Fret** | One stack for editor + runtime: `UiReflect` inspector, `dockspace` tear-out, O(changed) retained updates |
| AI-assisted / plugin-extensible native UI with atomic rollback | **Use Fret** | Declarative `.fret` + `PatchOp` shadow drafts + `SandboxPolicy` with zero JS VM |
| 10-line throwaway debug overlay or quick algorithm slider window | **Use `egui`** | Immediate mode has lower boilerplate for ad-hoc scratch panels |
| Conventional SaaS CRUD desktop apps relying on Web/JS widgets | **Use Tauri / Web** | Existing browser ecosystem beats rebuilding web widgets natively |
| GPU-less / low-RAM embedded MCU displays | **Use `Slint` / LVGL** | Fret targets modern `wgpu` (Metal, Vulkan, DX12, WebGPU) |

---

## Try It & Verify Locally

| Showcase | Run from the repository root |
| --- | --- |
| Game HUD, custom glow and particles, and a depth-tested 3D panel | `cargo run -p fret-wgpu --example embedded_3d_sandbox` |
| Live `.fret` editing and F12 Visual UI Inspector | `cargo run --release -p fret-host --example live_hud` |
| Zero-copy 3D viewport, reflected editing, and tear-out console | `cargo run --release -p fret-host --example editor` |
| Editor with offscreen vector curves | `cargo run --release -p fret-host --features vello --example editor` |

See the [Examples Guide](https://github.com/Latias94/fret/blob/main/examples/README.md) for scripted headless runs and WebGPU build instructions, and the [Engine Integration Guide](https://github.com/Latias94/fret/blob/main/docs/engine-integration.md) for input routing, rendering, RenderTextures, and extension kits.

```bash
# Run the 10k-node local update benchmark
cargo bench -p fret-wgpu --bench local_update_10k

# Full quality, WASM & boundary gates
cargo fmt --all -- --check
cargo test --workspace
cargo test -p fret-wgpu --features vello
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p fret-wgpu --all-targets --features vello -- -D warnings
python3 tools/check_boundaries.py
cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets
cargo check --target wasm32-unknown-unknown -p fret-wgpu --features vello
cargo check --target wasm32-unknown-unknown -p fret-wgpu --example embedded_3d_sandbox
cargo doc --workspace --no-deps
cargo publish --workspace --dry-run
```

## Documentation

- **[Why Fret? Philosophy, Performance Stack & Framework Comparison](https://github.com/Latias94/fret/blob/main/docs/why-fret.md)**
- **[`.fret` Language Reference (KDL v2)](https://github.com/Latias94/fret/blob/main/docs/fret-language-spec.md)** | **[AI Agent Skill (`fret-authoring`)](https://github.com/Latias94/fret/blob/main/skills/fret-authoring/SKILL.md)**
- [Architecture Overview](https://github.com/Latias94/fret/blob/main/docs/architecture.md)
- [Frozen Core Contracts](https://github.com/Latias94/fret/blob/main/docs/contracts.md)
- [Engine Integration Guide](https://github.com/Latias94/fret/blob/main/docs/engine-integration.md)
- [Architecture Decision Records (ADRs)](https://github.com/Latias94/fret/blob/main/docs/adr/README.md)
- [Development Plan & Roadmap](https://github.com/Latias94/fret/blob/main/docs/development-plan.md)
- [Examples & Validation Guide](https://github.com/Latias94/fret/blob/main/examples/README.md)

## License

Dual-licensed under [MIT](https://github.com/Latias94/fret/blob/main/LICENSE-MIT) or [Apache-2.0](https://github.com/Latias94/fret/blob/main/LICENSE-APACHE).
