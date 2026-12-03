# AGENTS.md — Fret Engineering Rules

Fret is a pure-Rust, **hostless (`wgpu`-embeddable), data-driven retained UI framework** (Unity UI
Toolkit / NoesisGUI / RmlUi paradigm).

Start with the [architecture and documentation map](docs/architecture.md). Read the [core contracts](docs/contracts.md) and [owning ADRs](docs/adr/README.md) before editing code. Find active work in the [implementation plan index](docs/plans/README.md) and future tracks in the [roadmap](docs/roadmap.md).

---

## Non-Negotiable Architecture Laws

1. **Hostless core**: Keep `fret-render`, `fret-core`, `fret-data`, `fret-base`, `fret-dock`, `fret-canvas`, `fret-inspector`, and `fret-devtools` independent of GPU, OS windowing, accessibility adapter, and game engine SDKs.
2. **Pure renderer boundary**: `fret-wgpu` depends ONLY on `fret-render` and `wgpu` (plus small atlas/buffer helpers and optional `vello_gpu` behind `--features vello`). It never creates windows or owns an event loop; callers supply `wgpu::Device`, `wgpu::Queue`, and `wgpu::RenderPass`.
3. **Data-first, zero generic explosion**: Keep retained UI state in compact SoA arenas (`slotmap`) + interned `PathId(u32)` bindings + static-DAG `CompiledExpr` + serializable `UiAction` queues. Never introduce closure-heavy generic builder trees, `Entity<V>` dual models, `unsafe` code (`unsafe_code = "forbid"`), or binary hot-patching (`Subsecond`).
4. **Headless controls** use `fret_base::CONTROL_TAGS` as the canonical catalog and `BaseRuntime` as the shared attachment runtime. Use the built-in `scroll_view` for native scrolling. Keep themes and styled components in external `.fret` assets.
5. **Modular crate layering & shader discipline**: Obey all unidirectional dependency boundaries, zero-proc-macro core rules, and explicit built-in WGSL manifest checks enforced mechanically by `tools/check_boundaries.py`. Following Goodhart's Law (ADR-0004 / ADR-0013), there are NO arbitrary numeric count caps on crates, controls, or `.wgsl` files — create focused new workspace crates or register universal renderer shader modules when responsibility and measurable cost justify them, and register every boundary/manifest entry in `tools/check_boundaries.py`.
6. **Hostless accessibility**: `fret-a11y` depends only on `fret-core`, `fret-render`, and `accesskit`. The application owns the native adapter and chooses which surface to project.

## Hard Anti-Pattern Prohibitions

Never introduce any of the following regressions:

1. **No whole-window cloning or per-phase validation scans**: Mutate SoA arenas in place. Never clone unchanged subtrees on partial updates or run full-tree inventory/ancestry proof walks during layout, input, or paint.
2. **No speculative GPU chunk caches before profiling**: Upload compact POD instance streams into a single grow-only `wgpu` storage buffer. Never build persistent GPU geometry allocators or chunk-reassembly caches without a frozen benchmark proving upload bandwidth is the bottleneck.
3. **No shader permutation explosion.** Keep built-in shaders in `crates/fret-wgpu` strictly static, allowlisted in `tools/check_boundaries.py`, lazily compiled on optional paths, sharing `@group(0)` ABI, and limited to universal renderer primitives (ADR-0004). Use caller-registered `MaterialId` pipelines or the optional `vello_gpu` offscreen seam for stylized or domain-specific visual effects.
4. **No dual generations or telemetry mega-crates.** Keep one authoring model and one shared `DrawList` ABI for `fret-wgpu` and optional `fret-cpu`, with zero legacy `Compat` fallbacks. Keep frame metrics in `FrameStats` and the lightweight `UiSnapshot` observer hook.
5. **No re-implementing upstream layout/shaping or breaking batching**: Delegate layout to `taffy` and line-breaking/bidi/shaping directly to `parley::Layout::break_all_lines`. Clip ordinary quads/glyphs via per-instance shader `clip_rect` — never emit per-label hardware `set_scissor_rect` or per-label paint bindings.

## Layering & Automated Checks

| Crate | Allowed Internal Deps | Notes |
| --- | --- | --- |
| `fret-render` | none | Pure backend-neutral render ABI |
| `fret-core` | `fret-render` | Hostless retained UI tree, layout, text, input, semantics |
| `fret-data` | `fret-core`, `fret-render` | `.fret` parser/compiler, reactive store, themes, i18n, reflection |
| `fret-wgpu` | `fret-render` | Pure `wgpu` renderer (explicit built-in `.wgsl` manifest, zero permutation explosion) |
| `fret-cpu` | `fret-render` | Software rendering into caller-owned buffers |
| `fret-base` | `fret-core`, `fret-data`, `fret-render` | Shared headless controls and virtualization |
| `fret-dock` | none | Docking graph and presentation protocol |
| `fret-canvas` | `fret-core`, `fret-render` | Vector painting and canvas interaction |
| `fret-inspector` | `fret-base`, `fret-canvas`, `fret-core`, `fret-data`, `fret-render` | Reflection-driven editing and document transactions |
| `fret-devtools` | `fret-base`, `fret-canvas`, `fret-core`, `fret-data`, `fret-render` | On-demand runtime inspection |
| `fret-a11y` | `fret-core`, `fret-render` | Hostless AccessKit projection |
| `fret-host` | `fret-a11y`, `fret-base`, `fret-core`, `fret-cpu`, `fret-data`, `fret-devtools`, `fret-dock`, `fret-render`, `fret-wgpu` | Optional desktop/multi-window shell |

New focused crates can be added to the workspace whenever a subsystem warrants isolation; declare each new crate's allowed/forbidden dependency rules in `tools/check_boundaries.py`.

## Agent / Codex Workflow

1. **Trunk-based development**: Work directly on `main`. Do not create feature branches or worktrees unless explicitly requested.
2. Implement **one plan unit or roadmap track at a time** from the [implementation plan index](docs/plans/README.md) or the [roadmap](docs/roadmap.md).
3. Read the owning ADR(s) and keep edits cohesive, cleanly layered, and free of legacy compatibility shims (pre-1.0).
4. Write focused unit/integration tests verifying every acceptance criterion in that unit.
5. Enforce unidirectional hostless layering in `tools/check_boundaries.py` along with formatting, clippy, and Rust safety lints.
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
