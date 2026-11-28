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
cargo clippy --workspace --all-targets -- -D warnings
cargo check --target wasm32-unknown-unknown -p fret-render -p fret-core -p fret-data -p fret-wgpu -p fret-widgets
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
| `M2` | *(Implemented at `fafab26`)* | `[REVIEWED -> M2-Fix]` | Reactive `DataStore`, KDL v2 grammar, themes, `Localizer`, `AssetProvider`, hot-reload |
| **`M2-Fix`** | [`docs/plan/m2-fixes-and-compression.md`](./plan/m2-fixes-and-compression.md) | **`[NEXT]`** | **Fix 7 P0 + P1 review findings, fix layering, compress `fret-data` (`4,991 -> <=3,600`) & `fret-core`** |
| `M3` | [`docs/plan/m3-input-behaviors-wgpu.md`](./plan/m3-input-behaviors-wgpu.md) | `[PENDING]` | Unified input/Keymap/UiCue, behaviors, `observe`, `macro_rules!`/`MountDelta`, multi-window/MSAA/particle `fret-wgpu` |
| `M4` | [`docs/plan/m4-text-widgets-virtual.md`](./plan/m4-text-widgets-virtual.md) | `[PENDING]` | Text editing, UTF-16 CJK IME, pure-data `RichText`, typed `DragSession`, 12 primitives, Fenwick `VirtualAxis`, `UiReflect` |
| `M5` | [`docs/plan/m5-host-dockspace-a11y.md`](./plan/m5-host-dockspace-a11y.md) | `[PENDING]` | `SemanticsNode` + incremental `accesskit`, multi-window `winit` host, full `dockspace` tear-out, 3D editor slice |
| `M6` | [`docs/plan/m6-vello-inspector-sandbox.md`](./plan/m6-vello-inspector-sandbox.md) | `[PENDING]` | Optional `--features vello`, self-hosted Visual Inspector, sandboxed streaming `PatchOp`, L4 golden harness |
| `M7` | [`docs/plan/m7-showcase-and-release.md`](./plan/m7-showcase-and-release.md) | `[PENDING]` | 3 flagship demos (Native + WebGPU), `docs/engine-integration.md`, `0.2.0` release gate |
