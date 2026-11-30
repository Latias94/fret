# Fret Development Plan (Index & Execution Protocol)

This document is the lightweight index for **Fret**'s roadmap through its production-grade **`v0.1.0`** public release.
Each milestone lives in its own focused file under [`docs/plan/`](./plan/) so every Codex session
loads only the active unit's scope, contracts, and acceptance criteria. Because Fret is pre-release,
refactor fearlessly to canonical types with zero backwards-compatibility shims.

---

## Codex Execution Protocol

- **Trunk-based workflow**: Implement directly on `main` (no feature branches or worktrees unless requested).
- **One Unit per session**: Open the single active file in `docs/plan/`, read its cited ADRs and `AGENTS.md`, stay strictly inside crate LOC/shader/ADR budgets, and verify all required checks before committing:

```bash
cargo fmt --all -- --check
cargo fmt --manifest-path kits/Cargo.toml --all -- --check
cargo test --workspace
cargo test -p fret-data --features atlas
cargo test -p fret-wgpu --features vello
cargo test -p fret-host --features vello
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p fret-data --all-targets --features atlas -- -D warnings
cargo clippy -p fret-wgpu --all-targets --features vello -- -D warnings
cargo clippy -p fret-host --all-targets --features vello -- -D warnings
cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-a11y -p fret-data -p fret-wgpu -p fret-widgets
cargo check --target wasm32-unknown-unknown -p fret-data --features atlas
cargo check --target wasm32-unknown-unknown -p fret-wgpu --features vello
cargo run -p fret-wgpu --example embedded_3d_sandbox -- --headless
cargo run -p fret-host --example editor --features vello -- --headless
cargo run --release -p fret-host --example live_hud -- --headless
python3 tools/check_boundaries.py
```

Prompt template:

> Implement **`<UNIT-ID>`** directly on `main` strictly according to `docs/plan/<file>.md`,
> the cited ADRs in `docs/adr/`, and all rules in `AGENTS.md`. Refactor fearlessly with zero
> backwards-compatibility shims, stay within crate LOC and shader caps, do not add workspace
> crates or weaken lints, and verify all 4 required checks plus `wasm32-unknown-unknown` pass
> before finishing.

---

## Roadmap Status

| Unit | Plan File | Status | Scope Summary |
| --- | --- | --- | --- |
| `P1-U1` | *(Foundation)* | `[DONE]` | Incremental 1:1 `taffy` layout bridge (`fret-core/src/{layout,tree}.rs`) |
| `P1-U2` | *(Foundation)* | `[DONE]` | Native `parley` shaping & two-tier cache (`fret-core/src/text.rs`) |
| `M1` | *(Foundation)* | `[DONE]` | Hostless `fret-wgpu` pipeline, balanced R-tree `BoundsTree`, 3D sandbox & 10k perf gate |
| `M2` | *(Implemented at `fafab26`)* | `[DONE]` | Reactive `DataStore`, KDL v2 grammar, themes, `Localizer`, `AssetProvider`, hot-reload |
| `M2-Fix` | [`docs/plan/m2-fixes-and-compression.md`](./plan/m2-fixes-and-compression.md) | `[DONE]` | P0/P1 review fixes, value type layering, and production budgets (`fret-data` ≤ 3,600 LOC, `fret-core` ≤ 2,900 LOC) |
| `M3` | [`docs/plan/m3-input-behaviors-wgpu.md`](./plan/m3-input-behaviors-wgpu.md) | `[DONE]` | Unified input/Keymap/UiCue, behaviors, `observe`, `macro_rules!`/`MountDelta`, multi-window/MSAA/particle `fret-wgpu` |
| `W1` (`M3-Fix + M4`) | [`docs/plan/w1-hardening-text-widgets.md`](./plan/w1-hardening-text-widgets.md) | `[DONE]` | Fix 6 P0 + P1 M3 bugs, compress `fret-core`/`fret-data`/`fret-wgpu`, Text/IME/RichText, Typed DnD, 12 Primitives, `SegmentTree` `VirtualAxis`, `UiReflect` |
| `W2` (`W1-Fix + M5 + M6`) | [`docs/plan/w2-host-dockspace-vello-sandbox.md`](./plan/w2-host-dockspace-vello-sandbox.md) | `[DONE]` | W1 Part 0 hardening, `SemanticsNode` + incremental `accesskit`, multi-window `winit` + full `dockspace`, 3D editor slice, `--features vello`, self-hosted Visual Inspector, sandboxed `PatchOp` & golden harness |
| `W3` (`W2-Fix + M7`) | [`docs/plan/w3-showcase-and-release.md`](./plan/w3-showcase-and-release.md) | `[DONE]` | Four P0 regressions and W2 hardening, three crate LOC targets, three native and WebGPU showcases, engine integration guide, `0.2.0` release gates |
| `W4` (`W3-Polish + P1–P3`) | [`docs/plan/w4-polish-bench-and-ecosystem.md`](./plan/w4-polish-bench-and-ecosystem.md) | `[DONE]` | Host and engine integration fixes, verified `0.2.0` package contents, isolated `B1`–`B7` benchmarks, `virtualizer`-backed table/grid and DX kits, and official app/studio `.fret` registries |
| `W4-Fix` (`Pre-v0.2.0 Final`) | [`docs/plan/w4-fix.md`](./plan/w4-fix.md) | `[DONE]` | Clipped paint extraction, crate-root exports, LOC headroom, `.app-*` classes, full-frame B3, and host, kit, and registry review fixes |
| `W5` (`Architecture Hardening`) | [`docs/plan/w5-architecture-hardening.md`](./plan/w5-architecture-hardening.md) | `[DONE]` | Keyed session migration, explicit `.fret` and Rust tree ownership, `TreeId`-scoped subscriptions, shared glyph atlas font namespaces, and independent external widget tests |
| `W6` (`Runtime Invariants & Scaling`) | [`docs/plan/w6-runtime-invariants-and-scaling.md`](./plan/w6-runtime-invariants-and-scaling.md) | `[DONE]` | Session migration and semantic routing, mount isolation and sandbox limits, unified input eligibility, incremental store and AccessKit updates, and per-surface GPU reuse |
| `W6-Fix` (`W6 Closure & Topology`) | [`docs/plan/w6-fix-and-topology.md`](./plan/w6-fix-and-topology.md) | `[DONE]` | Closed 4 P0 and 17 P1 findings, extracted hostless `fret-a11y` as the seventh core crate, and split 6 source files into internal modules |
| `W7-Prep` (`v0.1.0 API Foundation`) | [`docs/plan/w7-prep-api-foundation.md`](./plan/w7-prep-api-foundation.md) | `[DONE]` | W6-Fix review closure (Linux CI cfg, `interaction_root`, anchored-layer reset, recursive `max_string_bytes`), `DataStore`/`MountedBlueprint` `Send + Sync`, WASM-safe `RemovalCursor`/lock-free `UiObserver`/`TextureLease`, `#[non_exhaustive]`/`#[must_use]`, unified `Length::Percent`/UTF-16/typed APIs, `layout_tree_with_text`/`UiSurfaceRuntime`/`FontResolver`/`render_screen` |
| `W7` (`Input, Hover, DnD & Overlays`) | [`docs/plan/w7-input-hover-overlays.md`](./plan/w7-input-hover-overlays.md) | `[DONE]` | Stationary-cursor hover pass, HUD passthrough, capture phase, rounded/custom hit-testing and `hit_slop`, international keyboard and touch delta, cascading submenus, non-modal popovers, native overflow popups, headless tooltips, OS multi-file drops, and `SeatId` focus and cues |
| `W8` (`Text, Scroll, A11y & ARIA`) | [`docs/plan/w8-text-scroll-layout-a11y.md`](./plan/w8-text-scroll-layout-a11y.md) | `[DONE]` | W7/W7-Prep review closure (Part 0), password bullet masking, caret-into-view, BiDi visual caret/`Affinity`/multi-line `TextArea`, multi-click/Undo/window-blur preservation, `min/max`/`aspect_ratio`/`HostApp::measure`, scroll clamping/`overscroll-behavior`/touch inertia, `u16` `PseudoState` + cascading `:disabled`/`:focus-within` + `EditMode` relative/absolute + `.fret` A11y linking, full `fret-a11y` (stable `TextRun`s, `LiveRegion`, modal inertness), and WAI-ARIA primitives overhaul (`Slider`, `SplitPane`, `ScrollBar`, `ToastQueue`, true roving tabindex) |
| `W9` (`Render, Compositing & GPU`) | [`docs/plan/w9-render-atlas-gpu-resilience.md`](./plan/w9-render-atlas-gpu-resilience.md) | `[DONE]` | W8 review closure (Part 0), `fret-host` sRGB fix, shared-GPU injection & Device-Lost recovery, dynamic `1024²` `GlyphAtlas` + X-only subpixel + luminance-aware text gamma, fractional-DPI pixel snapping, rounded/oriented clips, rich shadows/rim/focus-ring/gradients & `NodeKind::Icon`, single-quad opacity & rotated/3D AA fixes, pre-pass isolated Group Opacity (`SaveLayer`), `ExternalTexture`/`BoundsTree` & `VelloLayerRenderer` hardening |
| `W9-Refactor` (`Mid-Layer Hardening`) | [`docs/plan/w9-refactor-architecture-hardening.md`](./plan/w9-refactor-architecture-hardening.md) | `[NEXT]` | Fearless mid-layer refactor closing all W9 review findings at the root: explicit `GpuOwnership::{Owned, External}` & Vulkan/DX12-safe `Surface`/`Instance` recreation (`fret-host`), explicit render contracts (`GlyphMaskKind`, perceptual sRGB lightness, strict SVG 1.1 parser, multi-pass `BackdropBlur` + parent-scene capture + coverage replacement, HDR `Screen`/`Multiply`, unified `ScreenSnapContext`, `dpdx(p)` thin-line AA, `Isolation::Auto` self-paint overlap, bounded `GlyphAtlas`, `renderer.rs` split, `Cargo.toml` exclude), and `fret-core` invariant hubs (`NodeEligibility` + `on_lifecycle_transition`) + residual W8 closure & adversarial matrix tests |
| `W10` (`.fret` Language, Motion & Assets`) | [`docs/plan/w10-fret-language-motion-assets.md`](./plan/w10-fret-language-motion-assets.md) | `[PLANNED]` | Dynamic color/length coercion, reactive `Null` reset, inline-vs-pseudo cascade & `class:*`, template `param` defaults, aliased `$token`/theme composition, expression overhaul (`$token-4`, `Length` math, `t()`, `{{}}`, short-circuit, `??`, formatting, `alpha`/`mix`, `for` two-way `bind:`, `on-*` args, lazy hidden subtrees), exit animations & physical velocity `Spring`, FSEvents/Windows-retry hot-reload, pending assets, RTL mirroring & `fret-bindgen` |
| `W11` (`Docking, Kits, Reflect & v0.1.0`) | [`docs/plan/w11-docking-kits-reflect-v010.md`](./plan/w11-docking-kits-reflect-v010.md) | `[PLANNED]` | Production multi-window `Dockspace` P0 fixes & `serde` workspace layout tree, live OS `ThemeChanged`/env sync, rich clipboard, reusable `EditHistory` Undo stack, `VisualInspector` wireframe/heatmap/batch overlay, `kits/` P0/P1 fixes (`fret-table`, `fret-grid`, `fret-test`, `fret-derive`), recursive `UiReflect` + multi-selection Mixed `BuiltInspector`, and final `v0.1.0` public launch |
