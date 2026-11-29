# AGENTS.md — Fret Engineering Rules

Fret is a pure-Rust, **hostless (`wgpu`-embeddable), data-driven retained UI framework** (Unity UI
Toolkit / NoesisGUI / RmlUi paradigm).

Start here before editing code:
- Architecture: `docs/architecture.md`
- Core Contracts (0.x — Pre-1.0): `docs/contracts.md`
- ADRs (advisory target ≤ 12): `docs/adr/README.md`
- Execution Roadmap & Work Units: `docs/development-plan.md`

---

## Non-Negotiable Architecture Laws

1. **Hostless core**: `fret-render`, `fret-core`, `fret-data`, and `fret-widgets` MUST NEVER depend on `wgpu`, `winit`, `accesskit`, OS windowing SDKs, or any game engine (`nara`, `bevy_*`).
2. **Pure renderer boundary**: `fret-wgpu` depends ONLY on `fret-render` and `wgpu` (plus small atlas/buffer helpers and optional `vello_gpu` behind `--features vello`). It never creates windows or owns an event loop; callers supply `wgpu::Device`, `wgpu::Queue`, and `wgpu::RenderPass`.
3. **Data-first, zero generic explosion**: Keep retained UI state in compact SoA arenas (`slotmap`) + interned `PathId(u32)` bindings + static-DAG `CompiledExpr` + serializable `UiAction` queues. Never introduce closure-heavy generic builder trees, `Entity<V>` dual models, `unsafe` code (`unsafe_code = "forbid"`), or binary hot-patching (`Subsecond`).
4. **No component-library bloat**: Do not hardcode `shadcn`, `Material 3`, or web marketing component suites in Rust. `fret-widgets` stays restricted to ≤ 12 orthogonal primitives plus virtualization and reflection-driven editor helpers; styled themes live in external `.fret` assets.
5. **Strict crate layering & shader caps (advisory LOC targets)**: Obey all dependency, zero-proc-macro, and WGSL caps enforced mechanically by `tools/check_boundaries.py`. Per-crate LOC numbers are advisory complexity targets — keep code clean and avoid bloat, but never sacrifice correctness, edge-case handling, or readability just to stay under a line count.
6. **Hostless accessibility**: `fret-a11y` depends only on `fret-core`, `fret-render`, and `accesskit`. The application owns the native adapter and chooses which surface to project.

## Hard Anti-Pattern Prohibitions

Never introduce any of the following regressions:

1. **No whole-window cloning or per-phase validation scans**: Mutate SoA arenas in place. Never clone unchanged subtrees on partial updates or run full-tree inventory/ancestry proof walks during layout, input, or paint.
2. **No speculative GPU chunk caches before profiling**: Upload compact POD instance streams into a single grow-only `wgpu` storage buffer. Never build persistent GPU geometry allocators or chunk-reassembly caches without a frozen benchmark proving upload bandwidth is the bottleneck.
3. **No shader permutation explosion**: Built-in shaders in `crates/fret-wgpu/src/shaders/` are hard-capped at **≤ 5 `.wgsl` files**. Custom visual effects belong strictly to caller-registered `MaterialId` pipelines or the optional `vello_gpu` offscreen seam.
4. **No dual generations or telemetry mega-crates**: Keep strictly one authoring model and one render path (zero `Compat` fallbacks). Keep frame metrics to `FrameStats` plus the lightweight `UiSnapshot` observer hook — never create a standalone diagnostics crate.
5. **No re-implementing upstream layout/shaping or breaking batching**: Delegate layout to `taffy` and line-breaking/bidi/shaping directly to `parley::Layout::break_all_lines`. Clip ordinary quads/glyphs via per-instance shader `clip_rect` — never emit per-label hardware `set_scissor_rect` or per-label paint bindings.

## Layering & Automated Checks

| Crate | Advisory LOC Target | Allowed Internal Deps |
| --- | --- | --- |
| `fret-render` | ~2,000 | none |
| `fret-core` | ~6,000 | `fret-render` |
| `fret-data` | ~5,000 | `fret-core`, `fret-render` |
| `fret-wgpu` | ~6,000 (hard cap ≤ 5 `.wgsl`) | `fret-render` |
| `fret-widgets` | ~5,000 | `fret-core`, `fret-data`, `fret-render` |
| `fret-a11y` | ~2,000 | `fret-core`, `fret-render` |
| `fret-host` | ~3,500 | `fret-a11y`, `fret-core`, `fret-data`, `fret-render`, `fret-wgpu`, `fret-widgets` |

## Agent / Codex Workflow

1. **Trunk-based development**: Work directly on `main`. Do not create feature branches or worktrees unless explicitly requested.
2. Implement **one Milestone Unit at a time** from `docs/development-plan.md` (e.g., `M1`, `M2`).
3. Read the owning ADR(s) and stay strictly within the unit's declared target files and LOC delta.
4. Write focused unit/integration tests verifying every acceptance criterion in that unit.
5. Keep the seven-crate topology in ADR-0001 and enforce the clippy, Rust, and boundary lints.
6. Run all 4 required checks before finishing:

```bash
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
python3 tools/check_boundaries.py
```

## Reference Policy (`repo-ref/`)

`repo-ref/` is local gitignored upstream reference material (never a Cargo dependency):
- `repo-ref/zed/crates/gpui_wgpu` & `gpui/src/bounds_tree.rs`: storage-buffer SDF/glyph shaders, `BoundsTree` overlap-aware batching.
- `repo-ref/vercel-ui/packages/core/src/foundation/`: O(1) `selects` fanout, `live` vs structural updates, `ChangeSource`/`EditPhase`, composable headless behaviors (`RovingFocus`, `SelectionModel`, `LayerStack`, `position`, `spring`).
- `repo-ref/json-render/packages/core/src/`: declarative data-driven expressions and serializable actions.
- `repo-ref/nsh/crates/nsh-core/src/`: keyed `flow` list reconciliation, swap-remove reverse subscriptions, virtual list windowing.
- `repo-ref/vello/vello_gpu` & `glifo`: pre-pass offscreen vector rendering and glyph atlas LRU cache.
- `repo-ref/parley`: native line breaking and shaping.

Study algorithms and cleanly re-implement them to fit Fret's safe, minimal SoA invariants.
