# Plan 20: Official Website & Interactive WASM Showcase (GitHub Pages)

- **Priority**: P2 (runs in parallel alongside Plans 15–17; zero runtime-kernel or workspace dependency coupling)
- **Status**: In Progress ([execution index](README.md#plan-index-by-priority))
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-runtime.md), [ADR-0021](../adr/0021-shared-drawlist.md), [ADR-0022](../adr/0022-caller-owned-gpu-pass.md)
- **Paths**: `site/`, `.github/workflows/pages.yml`, `docs/media/`

## Goal

Ship a fast, zero-bloat GitHub Pages site (`https://<org>.github.io/fret/`) with two clean route tiers:
1. **Level 1 (`/`) — Official Engineering Landing Page**: 10-second niche pitch (*NoesisGUI / Unity UI Toolkit / Unreal Slate in pure Rust*), hero link to the live WebGPU Safe Game UI Mod Playground + 15-line Rust host snippet, explicit **MIT OR Apache-2.0 commercial reassurance** (zero-VM/zero-JIT `.fretb` safe for closed-source consoles, iOS OTA & VST3) and **Tier 1 (Frozen) vs Tier 2 (`0.x`) stability promise**, enforced runtime budgets (`docs/contracts.md`), candid `When NOT to Use Fret`, crate topology, and L1/L2/L3 verification matrix.
2. **Level 2 (`/demos/`) — Interactive WASM Showcase Hub**: Clickable demo cards with explicit backend capability badges (`Canvas2D` universal fallback via `fret-cpu` vs `WebGPU` 3D pipeline via `fret-wgpu`) and lazy per-demo `.wasm` loading under `/demos/<slug>/`.

## Architectural Guardrails

- **Zero `.wasm` binaries committed to Git**: All `.wasm` artifacts and `wasm-bindgen` glue are built on CI in `.github/workflows/pages.yml` (`wasm32-unknown-unknown --release` + pinned `wasm-bindgen-cli` matching `Cargo.lock` + `wasm-opt -Oz`) and deployed via `actions/upload-pages-artifact` / `actions/deploy-pages`.
- **Zero workspace pollution**: Browser-specific WASM demo entrypoints live outside the root Cargo workspace (`site/wasm-demos/`, excluded from `Cargo.toml`) or reuse existing `wasm32`-ready examples (`fret-wgpu/examples/embedded_3d_sandbox.rs`), preserving `tools/check_boundaries.py` and published crate tarballs.
- **Universal browser reach (Graceful degradation)**:
  - **Shared Core WASM Player (`fret_web_player.wasm`) for Playground & Gallery (`Auto` Dual-Backend)**: Build **one** shared core WASM player (`fret-core` + `fret-data` + `fret-base` + `fret-wgpu` + `fret-cpu` + `fret-syntax`) parameterized by query/hash (`?demo=gallery|playground|story`, `?theme=dark|light|hc`, `?backend=auto|wgpu|cpu`) that fetches tiny `.fret`/`.fretb`/`.wgsl`/`.ttf` assets on demand. Default to **`fret-wgpu` (WebGPU)** when `navigator.gpu` succeeds (unlocking `BackdropBlur`, 2.5D transforms, HDR/OKLCH shaders), automatically fall back to **`fret-cpu` (Canvas2D)** when WebGPU is unavailable, handle `device.lost` and page-visibility resume cleanly with zero uncaught JS exceptions, and expose a live **`WebGPU ⇄ Canvas2D`** toolbar toggle proving one shared retained `UiTree` + `DrawList` ABI across both backends!
  - **3D Engine Demos (`sandbox`, `phantom-hud`, `studio`, `three-kingdoms`)**: Keep heavy 3D/game demos cleanly separated or lazy-loaded; target `fret-wgpu` (WebGPU) directly and display an explicit capability banner + high-res real-GPU showcase GIF when WebGPU is unavailable (never a silent black canvas).
- **AI-First Documentation Endpoints**: Ship `/llms.txt` (structured index), `/llms-full.txt` (complete English docs in reading order + single-page `@fret(1)` EBNF quickref), and raw `.md` endpoints alongside the site so Coding Agents can ingest `@fret(1)` in one clean context load.
- **Relative paths everywhere**: All asset, stylesheet, script, and sub-route links resolve relative to the current page so the site works identically under `http://127.0.0.1:8000/`, custom domains, and `https://<user>.github.io/fret/`.

## Phased Delivery

### Phase 1: Site Architecture, CI Pipeline & First 3 Live Demos
- **`site/` static architecture**:
  - `site/index.html` (`/`) — Official site landing page.
  - `site/demos/index.html` (`/demos/`) — Interactive showcase directory with backend filter (`All`, `Canvas2D`, `WebGPU`) and preview cards.
  - `site/demos/sandbox/index.html` (`/demos/sandbox/`) — Live **3D Embedded Sandbox** (`WebGPU`), wired directly to `crates/fret-wgpu/examples/embedded_3d_sandbox.rs` (Reverse-Z 3D occluder, world-space UI ray picking, custom WGSL shaders, Hebrew RTL toggle, Gamepad API).
  - `site/demos/playground/index.html` (`/demos/playground/`) — Live **`.fret` Hot-Reload Playground** (**`Auto` Dual-Backend: `fret-wgpu` WebGPU default + `fret-cpu` Canvas2D automatic fallback & live toggle**, works in every desktop/mobile browser):
    - Edit `.fret` source on the left, live retained `fret-core` + `fret-data` + `fret-base` + (`fret-wgpu` / `fret-cpu`) execution on the right with millisecond in-place hot-reload and live **`WebGPU ⇄ Canvas2D`** backend toggle.
    - Syntax highlighting & byte-exact diagnostics powered directly by `fret-syntax` inside the WASM bundle (zero regex drift).
    - Live **Survivor Map (`PatchImpactReport`)** inspector panel showing preserved focus, scroll, and edit drafts across structural edits.
    - **Flagship 30-second interactive showcase — `Safe Game UI Mod Sandbox`** (alongside `Focus & Draft Hot-Reload`, `OKLCH & BackdropBlur`, `App/Studio Dual-Skin`, `Virtual List`), with 4 one-click fault/sabotage buttons proving guarantees no VM/DOM playground can replicate:
      1. *Live-Reskin Under Active Focus/IME*: rearrange raid/battle HUD bars while preserving in-progress IME preedit & focus (`Survivor Map` + Phase B swap).
      2. *Inject VRAM Bandwidth Bomb*: attempt 16 nested fullscreen `backdrop-blur` layers → Phase A `GpuAdmissionLimits` rejects the bad mod atomically with zero frame drops or flicker.
      3. *Inject `Secret` Side-Channel Exploit*: attempt `width: secret_boss_val * 1px` or secret `if` branch → zero-trust data/control/geometry taint proof blocks it before mount.
      4. *Inject `0 / 0` Telemetry Storm*: drop shield-max to `0` & invert `clamp` bounds → localized `Fault` fallback (`recover` / `last-good`) without disturbing sibling combat cues or inputs.
    - **Live WASM Hardware-Truth Telemetry Bar**: wrap the WASM demo binary in a tiny custom `#[global_allocator]` atomic counter measuring exact `session.tick()` allocation deltas (never noisy JS `performance.memory`) and display live `Tick CPU (µs)`, **`Steady-State Rust Heap Alloc: 0 B`**, `DrawCalls / PSO Switches`, and `Last Patch: Preserved N | Reset 0`.
    - Zero-dependency shareable URL hash (`#code=<deflate-raw + base64url>` via browser `CompressionStream`), `localStorage` autosave, `postMessage({ theme })` zero-reload theme synchronization, and Mobile/Desktop viewport toggle.
  - `site/demos/gallery/index.html` (`/demos/gallery/`) — Live **App & Studio Component Gallery** (`Auto`: `fret-wgpu` WebGPU + `fret-cpu` Canvas2D fallback): interactive `@fret-ui/app` + `@fret-ui/studio` stories with live Dark / Light / High-Contrast / RTL theme switching.
- **`.github/workflows/pages.yml`**: Automated Pages build & deploy workflow triggered on pushes to `main` (touching `site/`, `examples/`, `docs/media/`, or `crates/`) and manual `workflow_dispatch`.

### Phase 2: Full Flagship Demo Coverage
- **`/demos/phantom-hud/` (`WebGPU`)**: Thin browser canvas wrapper around hostless `phantom_hud::{Hud, Gpu}` (Reverse-Z 3D arena `RenderSlot`, `BackdropBlur` cut-in, radial cooldown, `RadialMenu`).
- **`/demos/three-kingdoms/` (`Canvas2D` / `WebGPU`)**: Thin browser wrapper around `three_kingdoms_menu` with lazy-fetched compressed sprites and CJK subset font.
- **`/demos/studio/` (`WebGPU`)**: Thin browser wrapper around `editor` (3D Studio Workbench + `dockspace` + virtualized outliner + reflected inspector).

### Phase 3 (Pre-Launch Priority — Wave 5B/6): `tree-sitter-fret` Grammar & Zero-Config Multi-Editor Highlighting
- Ship ahead of public announcement (now unblocked by frozen `@fret(1)`!) so GitHub snippets, Zed, Neovim, Helix, and VS Code highlight `.fret` cleanly out of the box with zero manual LSP JSON setup:
  - Author a clean `tree-sitter-fret` grammar (`editors/tree-sitter-fret/`, publishable as standalone `tree-sitter-fret` repo for Zed/Neovim/Helix/GitHub Linguist) directly derived from the post-`14f` finalized `@fret(1)` spec:
  - `grammar.js` + minimal `src/scanner.c` for nested `/* ... */` block comments, raw strings `r#"..."#`, and `f"..."` format interpolation frames.
  - Full query suite: `queries/highlights.scm`, `queries/indents.scm`, `queries/folds.scm`, `queries/brackets.scm`, and `queries/outline.scm`.
  - Corpus verification gate parsing 100% of `registries/fret-ui-{app,studio,icons}/**/*.fret` and `examples/*.fret` with zero `ERROR` nodes.
  - Wire `[grammars.fret]` and `editors/zed/languages/fret/highlights.scm` into the Zed extension (`editors/zed/extension.toml`), publish zero-config VS Code Marketplace extension (bundled highlighting + auto-launched prebuilt `fret-lsp` + sidebar `fret-cpu` live preview), plus Neovim (`nvim-treesitter`) and Helix setup guides.

## Acceptance Gates

1. Hard built-site CI verification (`python3 site/verify_site.py --dist <out> --require-wasm`) validates every relative `<a href>`, `#anchor`, `<img src>`, `/llms.txt`, `/llms-full.txt`, built `.wasm`/`.fret` assets, and **WASM payload size budgets** (keeping fonts/`.fret` assets externally fetched; enforcing `<= 1.5 MB` compressed for the pure `.fretb` production runtime profile and a tracked ceiling for the full compiler+dual-backend Playground bundle) in `.github/workflows/pages.yml`, and local static preview renders cleanly at desktop (`1440px`) and mobile (`390px`) widths with zero console errors.
2. `cargo build --target wasm32-unknown-unknown --release` succeeds for `embedded_3d_sandbox` and `site/wasm-demos` with pinned `wasm-bindgen-cli` version matching `Cargo.lock`.
3. Every Phase 1 demo (`/demos/sandbox/`, `/demos/playground/`, `/demos/gallery/`) passes interactive browser smoke verification (live canvas render, pointer/keyboard input, zero uncaught exceptions).
4. `python3 tools/check_boundaries.py` and workspace CI checks stay 100% green with zero `.wasm` artifacts tracked in Git.
