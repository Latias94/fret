# Fret

<p align="center">
  <img src="https://raw.githubusercontent.com/Latias94/fret/main/assets/fret-icon.svg" width="112" height="112" alt="Fret icon" />
</p>

<p align="center">
  <strong>Hostless, data-driven retained UI in pure safe Rust for <code>wgpu</code> game engines and zero-copy 3D editors.</strong>
</p>

<p align="center">
  <code>v0.2.0</code> | <code>7 core crates</code> | <code>0 unsafe</code> | <code>0 core proc-macros</code> | <code>5 built-in WGSL</code> | <code>Desktop + WASM/WebGPU</code>
</p>

**Fret** brings the **Unity UI Toolkit / NoesisGUI / RmlUi** paradigm to pure Rust: a single persistent SoA scene graph (`UiTree`), declarative `.fret` (KDL v2) assets, static-DAG reactive bindings (`DataStore`), and a lean `wgpu` instanced renderer that plugs straight into your engine's existing `wgpu::RenderPass` — or runs standalone with multi-window `dockspace` via optional `fret-host`.

One core runtime powers both:
- **In-engine / in-game UI**: HUDs, complex inventories, 9-slice sprite atlases (`tex-packer`), batchable custom WGSL materials & vertex-pulled UI particles, `WorldSpace3D` diegetic panels with depth-sorted raycast arbitration, gamepad `SpatialNav`, separate `UiCue` audio/haptic queues, and WASM/WebGPU.
- **Zero-copy `wgpu` editors & GPU tools**: reflection-driven inspectors (`UiReflect`) with single-step Undo coalescing, `SegmentTree`-backed 100k virtualized trees/consoles, zero-copy `ExternalTextureDesc` 3D/2D viewports, optional `--features vello` vector pre-passes, incremental `accesskit`, self-hosted Visual UI Inspector, and multi-viewport docking (`dockspace`).

---

## Why Fret? (Measured Highlights)

> Deep dive on design philosophy, the 5-layer performance stack, and honest comparisons with `egui`, `gpui`, `slint`, `iced`, `bevy_ui`, Godot, Unreal, and Blender: **[Read `docs/why-fret.md`](https://github.com/Latias94/fret/blob/main/docs/why-fret.md)**.

- **True Single-Model Retained SoA**: Permanent `NodeId`s in compact `slotmap` SoA columns + 1:1 retained layout caches (`taffy 0.16`) + 2-tier `parley 0.13` text cache + `O(1)` selector-bucket lookup (`O(k)` target fanout). Zero closures on the UI tree and zero cross-frame replay machinery.
- **Measured Performance** *(Apple M4 / Metal, 128 samples; [full results and measured phases](benches/fret-bench/RESULTS.md))*:
  - **B1 — 10k boxes + 2k labels, local fill update through GPU staging:** 0.639 ms median / 0.731 ms p95, 2 draws, 736,144 bytes uploaded, and 0 Rust allocations. Submission and GPU wait are outside the timed phase.
  - **B3 — selection move in 10k clipped rows, through draw extraction:** 0.210 ms median / 0.246 ms p95, 0 Rust allocations.
  - **B4 — 100k-row list and dual-axis grid, including the completed offscreen GPU frame:** 1.065 ms median / 1.365 ms p95, 2 draws.
  - **B7 — parse and apply a one-line `.fret` edit to 500 keyed nodes:** 0.569 ms median / 0.814 ms p95. Invalid source edits leave the live UI intact.
- **Three First-Class `UiSurface` Modes**: `ScreenOverlay`, `Offscreen` (bidirectional RenderTextures / curved 3D meshes), and `WorldSpace3D` (standard-Z `LessEqual` and Reverse-Z `GreaterEqual` depth occlusion, XR multi-eye stereo) — supporting 4× MSAA, HDR `Rgba16Float`, and zero-upload steady frames out of the box.
- **Mechanically Enforced Core Discipline**: seven core crates with advisory LOC targets, ≤ 5 built-in WGSL shaders, `unsafe_code = "forbid"`, and zero direct `syn`/`quote`/`proc-macro2` in core. [Boundary check](https://github.com/Latias94/fret/blob/main/tools/check_boundaries.py)

### Official `.fret` Registries (Zero Rust Design-System Code)

App and Studio share the same color-scheme preference in one window without sharing control
density. These are offscreen captures of the [dual-registry fixture](registries/coexistence.fret).

<table>
  <tr>
    <td align="center" width="50%">
      <img src="kits/fret-test/tests/goldens/dual-dark.png" alt="Dark App Project Settings dialog inside a dense Studio editor" />
      <br /><sub>Dark scheme</sub>
    </td>
    <td align="center" width="50%">
      <img src="kits/fret-test/tests/goldens/dual-light.png" alt="The same App dialog and Studio editor in the light scheme" />
      <br /><sub>Light scheme</sub>
    </td>
  </tr>
</table>

[App gallery](kits/fret-test/tests/goldens/app-dark.png) ·
[Studio gallery](kits/fret-test/tests/goldens/studio-dark.png) ·
[Registry authoring and integration](registries/README.md)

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
  Tree -->|"layout(LayoutPass) + extract_draw_list"| DrawList["Reusable DrawList"]
  DrawList -->|"renderer.prepare_with_resolver"| PassState["Per-Surface UiPassState"]
  PassState -->|"renderer.render_screen / renderer.render_with_projection"| Pass["Engine wgpu::RenderPass"]
```

Your game engine keeps full ownership of the window, event loop, fixed-timestep simulation, MSAA/HDR render graph, and 3D picking arbitration (`PointerEvents` / `WorldUiHit`).
Keep a `fret_core::paint::PaintCache` with the retained draw list and text cache to reuse paint order across frames.

---

## Workspace Topology

| Crate | Advisory LOC Target | Responsibility |
| --- | --- | --- |
| [`fret-render`](https://github.com/Latias94/fret/tree/main/crates/fret-render) | ~2,000 LOC | Backend-neutral `DrawList`, `UiSurface`, atlas/9-slice/material/viewport contracts |
| [`fret-core`](https://github.com/Latias94/fret/tree/main/crates/fret-core) | ~6,000 LOC | SoA `UiTree`, incremental `taffy 0.16` layout + RTL, `parley 0.13` text/IME/RichText, 2D & 3D-ray hit-test, headless behaviors, semantics & `observe` |
| [`fret-data`](https://github.com/Latias94/fret/tree/main/crates/fret-data) | ~5,000 LOC | `.fret` KDL v2 parser, mount-scoped `DataStore` declarations, static-DAG bindings, localization, assets, reflection, sandboxed patches and hot-reload |
| [`fret-wgpu`](https://github.com/Latias94/fret/tree/main/crates/fret-wgpu) | ~6,000 LOC | Hostless `wgpu` backend with per-surface instance reuse, five built-in shaders, overlap-aware batching, shared glyph atlas, MSAA/HDR, and optional `vello` |
| [`fret-widgets`](https://github.com/Latias94/fret/tree/main/crates/fret-widgets) | ~5,000 LOC | ~12 orthogonal unstyled primitives, `SegmentTree` `VirtualAxis` + `NodePool`, reflection Inspector & self-hosted Visual UI Inspector |
| [`fret-a11y`](https://github.com/Latias94/fret/tree/main/crates/fret-a11y) | ~2,000 LOC | Hostless incremental AccessKit projection, logical surface grafts, and semantic action routing |
| [`fret-host`](https://github.com/Latias94/fret/tree/main/crates/fret-host) | ~3,500 LOC | Optional `winit` multi-window shell, atomic tear-out docking, native accessibility adapter, and hot-reload watcher |

Use the `.fret` app and studio packs for themed components and the companion kits for headless
tables, asset grids, testing, reflection derives, binding generation, and Fluent localization:
[Component registries](https://github.com/Latias94/fret/tree/main/registries) | [Companion kits](https://github.com/Latias94/fret/tree/main/kits)

The isolated benchmark workspace compares seven workloads across Fret, egui, Slint, and GPUI.
[Results and reproduction commands](https://github.com/Latias94/fret/tree/main/benches/fret-bench)

---

## When to Use Fret (and When Not To)

| Use Case | Recommendation | Why |
| --- | --- | --- |
| Custom `wgpu` game HUDs, inventories, 3D diegetic UI, gamepad menus | **Use Fret** | Hostless `RenderPass` guest, MSAA/HDR/3D, custom WGSL particles, compiler-free `.fret` hot-reload, sandboxed mods |
| 3D scene editors, DCCs, engine tooling with live viewports & 100k lists | **Use Fret** | One stack for editor + runtime: `UiReflect` inspector, `dockspace` tear-out, O(changed) retained updates |
| AI-assisted / plugin-extensible native UI with atomic rollback | **Use Fret** | Declarative `.fret` + `PatchOp` shadow drafts + `SandboxPolicy` with zero JS VM |
| 10-line throwaway debug overlay or quick algorithm slider window | **Use `egui`** | Immediate mode has lower boilerplate for ad-hoc scratch panels |
| Conventional SaaS CRUD desktop apps relying on Web/JS widgets | **Use Tauri / Web** | Existing browser ecosystem beats rebuilding web widgets natively |
| GPU-less / low-RAM embedded MCU displays | **Use `Slint` / LVGL** | Fret targets modern `wgpu` (Metal, Vulkan, DX12, WebGPU) |

---

## Try It & Verify Locally

| Showcase | Run from the repository root |
| --- | --- |
| Official App (18) + Studio (10) component gallery (Dark/Light/HC/RTL) | `cargo run --release -p fret-host --example gallery` |
| Game HUD, custom glow and particles, and a depth-tested 3D panel | `cargo run -p fret-wgpu --example embedded_3d_sandbox` |
| Live `.fret` editing and F12 Visual UI Inspector | `cargo run --release -p fret-host --example live_hud` |
| Zero-copy 3D viewport, reflected editing, and tear-out console | `cargo run --release -p fret-host --example editor` |
| Editor with offscreen vector curves | `cargo run --release -p fret-host --features vello --example editor` |

See the [Examples Guide](https://github.com/Latias94/fret/blob/main/examples/README.md) for scripted headless runs and WebGPU build instructions, and the [Engine Integration Guide](https://github.com/Latias94/fret/blob/main/docs/engine-integration.md) for input routing, rendering, RenderTextures, and extension kits.

```bash
# Run the 10k-node local update benchmark
cargo bench -p fret-wgpu --bench local_update_10k

# Workspace checks (see the development plan for the full release matrix)
cargo fmt --all -- --check
cargo fmt --manifest-path kits/Cargo.toml --all -- --check
cargo test --workspace
cargo test -p fret-wgpu --features vello
cargo test -p fret-host --features vello
cargo test -p fret-core --features complex-scripts
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p fret-wgpu --all-targets --features vello -- -D warnings
cargo clippy -p fret-host --all-targets --features vello -- -D warnings
python3 tools/check_boundaries.py
cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets -p fret-a11y
cargo check --target wasm32-unknown-unknown -p fret-wgpu --features vello
cargo check --target wasm32-unknown-unknown -p fret-wgpu --example embedded_3d_sandbox
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo test --manifest-path kits/Cargo.toml --workspace
cargo test --manifest-path kits/Cargo.toml --no-default-features -p fret-test
cargo test --manifest-path kits/Cargo.toml --no-default-features --features golden -p fret-test
cargo clippy --manifest-path kits/Cargo.toml --workspace --all-targets -- -D warnings
cargo test --manifest-path kits/Cargo.toml -p fret-grid --features registry-goldens
cargo run --manifest-path benches/fret-bench/Cargo.toml --release --features fret --bin fret
cargo package --workspace --locked --no-verify --target-dir "$package_target_dir"
python3 tools/check_package.py "$package_target_dir/package"
```

## Documentation

- **[Why Fret? Philosophy, Performance Stack & Framework Comparison](https://github.com/Latias94/fret/blob/main/docs/why-fret.md)**
- **[`.fret` Language Reference (KDL v2)](https://github.com/Latias94/fret/blob/main/docs/fret-language-spec.md)** | **[AI Agent Skill (`fret-authoring`)](https://github.com/Latias94/fret/blob/main/skills/fret-authoring/SKILL.md)**
- [Architecture Overview](https://github.com/Latias94/fret/blob/main/docs/architecture.md)
- [Core Contracts (0.x — Pre-1.0)](https://github.com/Latias94/fret/blob/main/docs/contracts.md)
- [Engine Integration Guide](https://github.com/Latias94/fret/blob/main/docs/engine-integration.md)
- [Architecture Decision Records (ADRs)](https://github.com/Latias94/fret/blob/main/docs/adr/README.md)
- [Changelog](CHANGELOG.md)
- [Development Plan & Roadmap](https://github.com/Latias94/fret/blob/main/docs/development-plan.md)
- [Examples & Validation Guide](https://github.com/Latias94/fret/blob/main/examples/README.md)

## License

Dual-licensed under [MIT](https://github.com/Latias94/fret/blob/main/LICENSE-MIT) or [Apache-2.0](https://github.com/Latias94/fret/blob/main/LICENSE-APACHE).
