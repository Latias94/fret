# Plan 20: Official Website & Interactive WASM Showcase (GitHub Pages)

- **Priority**: P2 (runs in parallel alongside Plans 15–17; zero runtime-kernel or workspace dependency coupling)
- **Status**: In Progress ([execution index](README.md#plan-index-by-priority))
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-runtime.md), [ADR-0021](../adr/0021-shared-drawlist.md), [ADR-0022](../adr/0022-caller-owned-gpu-pass.md)
- **Paths**: `site/`, `.github/workflows/pages.yml`, `docs/media/`

## Goal

Ship a fast, zero-bloat GitHub Pages site (`https://<org>.github.io/fret/`) with two clean route tiers:
1. **Level 1 (`/`) — Official Engineering Landing Page**: 10-second niche pitch (*NoesisGUI / Unity UI Toolkit / Unreal Slate in pure Rust*), crisp visual showcases with one-click demo launches, enforced runtime budgets (`docs/contracts.md`), interactive `.fret` + Rust Host loop preview, candid `When NOT to Use Fret`, crate topology, and L1/L2/L3 verification matrix.
2. **Level 2 (`/demos/`) — Interactive WASM Showcase Hub**: Clickable demo cards with explicit backend capability badges (`Canvas2D` universal fallback via `fret-cpu` vs `WebGPU` 3D pipeline via `fret-wgpu`) and lazy per-demo `.wasm` loading under `/demos/<slug>/`.

## Architectural Guardrails

- **Zero `.wasm` binaries committed to Git**: All `.wasm` artifacts and `wasm-bindgen` glue are built on CI in `.github/workflows/pages.yml` (`wasm32-unknown-unknown --release` + pinned `wasm-bindgen-cli` matching `Cargo.lock` + `wasm-opt -Oz`) and deployed via `actions/upload-pages-artifact` / `actions/deploy-pages`.
- **Zero workspace pollution**: Browser-specific WASM demo entrypoints live outside the root Cargo workspace (`site/wasm-demos/`, excluded from `Cargo.toml`) or reuse existing `wasm32`-ready examples (`fret-wgpu/examples/embedded_3d_sandbox.rs`), preserving `tools/check_boundaries.py` and published crate tarballs.
- **Universal browser reach (Graceful degradation)**:
  - 2D demos (`playground`, `gallery`, `three-kingdoms`) target `fret-cpu` → Canvas2D (and optionally `WebGPU`) so every desktop/mobile browser works immediately with zero WebGPU gate.
  - 3D WebGPU demos (`sandbox`, `phantom-hud`, `studio`) probe `navigator.gpu` cleanly and display an explicit capability banner + high-res real-GPU showcase GIF when WebGPU is unavailable (never a silent black canvas).
- **Relative paths everywhere**: All asset, stylesheet, script, and sub-route links resolve relative to the current page so the site works identically under `http://127.0.0.1:8000/`, custom domains, and `https://<user>.github.io/fret/`.

## Phased Delivery

### Phase 1: Site Architecture, CI Pipeline & First 3 Live Demos
- **`site/` static architecture**:
  - `site/index.html` (`/`) — Official site landing page.
  - `site/demos/index.html` (`/demos/`) — Interactive showcase directory with backend filter (`All`, `Canvas2D`, `WebGPU`) and preview cards.
  - `site/demos/sandbox/index.html` (`/demos/sandbox/`) — Live **3D Embedded Sandbox** (`WebGPU`), wired directly to `crates/fret-wgpu/examples/embedded_3d_sandbox.rs` (Reverse-Z 3D occluder, world-space UI ray picking, custom WGSL shaders, Hebrew RTL toggle, Gamepad API).
  - `site/demos/playground/index.html` (`/demos/playground/`) — Live **`.fret` Hot-Reload Playground** (`Canvas2D` via `fret-cpu`): edit `.fret` source on the left, see live retained Fret execution on the right with millisecond in-place hot-reload, preserved focus/drafts, and a live `PatchImpactReport` survivor trace.
  - `site/demos/gallery/index.html` (`/demos/gallery/`) — Live **App & Studio Component Gallery** (`Canvas2D` via `fret-cpu`): interactive `@fret-ui/app` + `@fret-ui/studio` stories with live Dark / Light / High-Contrast / RTL theme switching.
- **`.github/workflows/pages.yml`**: Automated Pages build & deploy workflow triggered on pushes to `main` (touching `site/`, `examples/`, `docs/media/`, or `crates/`) and manual `workflow_dispatch`.

### Phase 2: Full Flagship Demo Coverage
- **`/demos/phantom-hud/` (`WebGPU`)**: Thin browser canvas wrapper around hostless `phantom_hud::{Hud, Gpu}` (Reverse-Z 3D arena `RenderSlot`, `BackdropBlur` cut-in, radial cooldown, `RadialMenu`).
- **`/demos/three-kingdoms/` (`Canvas2D` / `WebGPU`)**: Thin browser wrapper around `three_kingdoms_menu` with lazy-fetched compressed sprites and CJK subset font.
- **`/demos/studio/` (`WebGPU`)**: Thin browser wrapper around `editor` (3D Studio Workbench + `dockspace` + virtualized outliner + reflected inspector).

## Acceptance Gates

1. Local static preview (`python3 -m http.server`) renders `/` and `/demos/` cleanly at desktop (`1440px`) and mobile (`390px`) widths with zero console errors, zero broken relative links, and verified visual inspection.
2. `cargo build --target wasm32-unknown-unknown --release` succeeds for `embedded_3d_sandbox` and `site/wasm-demos` with pinned `wasm-bindgen-cli` version matching `Cargo.lock`.
3. Every Phase 1 demo (`/demos/sandbox/`, `/demos/playground/`, `/demos/gallery/`) passes interactive browser smoke verification (live canvas render, pointer/keyboard input, zero uncaught exceptions).
4. `python3 tools/check_boundaries.py` and workspace CI checks stay 100% green with zero `.wasm` artifacts tracked in Git.
