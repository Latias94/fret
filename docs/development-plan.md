# Fret Development Plan (Index & Execution Protocol)

This document is the lightweight index for **Fret**'s roadmap through `0.2.0` release readiness.
Each milestone lives in its own focused file under [`docs/plan/`](./plan/) so every Codex session
loads only the active unit's scope, contracts, and acceptance criteria. Because Fret is pre-release,
refactor fearlessly to canonical types with zero backwards-compatibility shims.

---

## Codex Execution Protocol

- **Trunk-based workflow**: Implement directly on `main` (no feature branches or worktrees unless requested).
- **One Unit per session**: Open the single active file in `docs/plan/`, read its cited ADRs and `AGENTS.md`, stay strictly inside crate LOC/shader/ADR budgets, and verify all required checks before committing:

```bash
cargo fmt --all -- --check
cargo test --workspace
cargo test -p fret-wgpu --features vello
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p fret-wgpu --all-targets --features vello -- -D warnings
cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets
cargo check --target wasm32-unknown-unknown -p fret-wgpu --features vello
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
| **`W6`** (`Runtime Invariants & Scaling`) | [`docs/plan/w6-runtime-invariants-and-scaling.md`](./plan/w6-runtime-invariants-and-scaling.md) | **`[NEXT]`** | **W5-Fix (positional ancestor reset, non-reload preservation, external semantic routing, widget-free GPU `CurveEditor`), mount-scoped `computed`/`state`/`tokens` + persistent `extern` + sandbox DoS fixes, unified interaction authority (`READ_ONLY`/modal/clipboard/`reparent`), zero-clone `if`/`for` + sparse affines + AccessKit `set_transform`, per-surface `fret-wgpu` zero-upload invalidation + `next_font_namespace()`** |
