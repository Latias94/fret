# Fret

<p align="center">
  <img src="assets/fret-icon.svg" width="112" height="112" alt="Fret icon" />
</p>

**Fret** is a pure-Rust, **hostless (`wgpu`-embeddable), data-driven retained UI framework** — inspired by Unity UI Toolkit, NoesisGUI, and RmlUi.

One core runtime powers both:
- **In-engine / in-game UI**: HUDs, menus, 9-slice sprite atlases (`tex-packer`), custom WGSL UI materials, 3D world-space / diegetic UI, gamepad spatial navigation, and WASM/WebGPU.
- **Zero-copy `wgpu` editors & GPU tools**: reflection-driven inspectors, `SegmentTree`-backed virtualized trees/consoles, embedded zero-copy 3D/2D `wgpu::TextureView` viewports, optional `--features vello` vector layers, and multi-viewport docking (`dockspace`).

## Design Principles

1. **Hostless First**: `fret-core`, `fret-data`, `fret-render`, and `fret-widgets` never own the event loop or GPU device. Standalone multi-window hosting lives strictly in optional `fret-host`.
2. **Data-First, Zero Generic Explosion**: Retained state lives in compact SoA arenas (`slotmap`), declarative `.fret` KDL v2 assets, interned `PathId(u32)` bindings with static-DAG expressions and O(1) selector fanout, and serializable `UiAction` queues.
3. **0ms In-Place Hot-Reload**: Editing `.fret` templates/styles or custom WGSL shaders updates live UI in place while preserving focus, scroll offsets, text drafts, and local state — no binary hot-patching and no JS VM.
4. **One Pipeline for Runtime & Editor**: `ScreenOverlay`, `Offscreen`, and `WorldSpace3D` share one layout (`taffy`), text (`parley`), hit-test (2D + 3D raycast), and single-storage-buffer `wgpu` pipeline.
5. **Strict Complexity Budgets**: Enforced by [`tools/check_boundaries.py`](./tools/check_boundaries.py) (6 core crates, ≤ 27.5k total LOC cap, ≤ 5 built-in WGSL files, ≤ 12 ADRs, `unsafe_code = "forbid"`).

## Workspace Topology

| Crate | Budget | Responsibility |
| --- | --- | --- |
| [`fret-render`](./crates/fret-render) | ≤ 2,000 LOC | Backend-neutral `DrawList`, `UiSurface`, atlas/9-slice/material/viewport contracts |
| [`fret-core`](./crates/fret-core) | ≤ 6,000 LOC | SoA `UiTree`, incremental `taffy` layout, `parley` text/IME, 2D & 3D-ray hit-test, headless behaviors, semantics |
| [`fret-data`](./crates/fret-data) | ≤ 5,000 LOC | `.fret` KDL v2 parser, `PathId` `DataStore`, static-DAG `CompiledExpr`, `UiSchema`/`UiReflect`, in-place live patch |
| [`fret-wgpu`](./crates/fret-wgpu) | ≤ 6,000 LOC | Bring-your-own-`wgpu` Extract/Prepare/Render backend (≤ 5 WGSL, `BoundsTree` batching, glyph atlas, optional `vello_gpu`) |
| [`fret-widgets`](./crates/fret-widgets) | ≤ 5,000 LOC | ≤ 12 orthogonal primitives, pooled `VirtualList`, reflection-driven Inspector builder |
| [`fret-host`](./crates/fret-host) | ≤ 3,500 LOC | Optional standalone `winit` multi-window shell, `dockspace` port, incremental `accesskit`, hot-reload watcher |

## Declarative `.fret` Preview

See [`examples/hud.fret`](./examples/hud.fret) and [`examples/editor.fret`](./examples/editor.fret):

```kdl
style ".bar-fill" {
    height 14
    radius 4
    material "shaders/health_bar_glow.wgsl"
}

template "PlayerHud" {
    box class="hud-root" padding=16 {
        nine_slice atlas="ui_pack" sprite="panel_frame" padding=12 {
            text value="{player.name}" class="title"
            box class="bar-fill" width="{player.hp_ratio}"
            button label="Cast" focus-nav="auto" on-click="cast_skill"
        }
    }
}
```

## When to Use Fret (and When Not To)

| Use Case | Fit | Notes |
| --- | --- | --- |
| Custom `wgpu` game HUDs, inventories, 3D diegetic UI, gamepad menus | **Ideal** | Hostless `RenderPass` guest, MSAA/HDR/3D, custom WGSL particles, 2 ms `.fret` artist hot-reload, sandboxed mods |
| 3D scene editors, DCCs, engine tooling with live viewports & 100k lists | **Ideal** | One stack for editor + runtime: `UiReflect` inspector, `dockspace` tear-out, O(changed) retained updates |
| AI-assisted / plugin-extensible native UI with atomic rollback | **Strong** | Declarative `.fret` + `PatchOp` shadow drafts + `SandboxPolicy` with zero JS VM |
| 10-line throwaway debug overlay or quick algorithm slider window | **Use `egui`** | Immediate mode has lower boilerplate for ad-hoc scratch panels |
| Conventional SaaS CRUD desktop apps relying on Web/JS widgets | **Use Tauri / Web** | Existing browser ecosystem beats rebuilding web widgets natively |
| GPU-less / low-RAM embedded MCU displays | **Use `Slint` / LVGL** | Fret targets modern `wgpu` (Metal, Vulkan, DX12, WebGPU) |

See [ADR-0010](./docs/adr/0010-performance-registries-and-non-goals.md) for the full cache discipline, component registry strategy, and trade-offs.

## Verify Locally

```bash
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
python3 tools/check_boundaries.py
```

## Documentation

- [Architecture Overview](./docs/architecture.md)
- [Frozen Core Contracts](./docs/contracts.md)
- [Architecture Decision Records (ADRs)](./docs/adr/README.md)
- [Development Plan (Work Units)](./docs/development-plan.md)

## License

Dual-licensed under [MIT](./LICENSE-MIT) or [Apache-2.0](./LICENSE-APACHE).
