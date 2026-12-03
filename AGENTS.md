# AGENTS.md — Fret Engineering Rules

Fret is a pure-Rust, **hostless (`wgpu`-embeddable + optional pure-CPU), data-driven retained UI framework** (Unity UI Toolkit / NoesisGUI / RmlUi paradigm) serving standalone desktop/companion apps, 3D editors/workbenches, and in-game HUDs.

Start with the [architecture and documentation map](docs/architecture.md). Read the [core contracts](docs/contracts.md) and [owning ADRs](docs/adr/README.md) before editing code. Find active execution in the [implementation plan index](docs/plans/README.md), future tracks in the [roadmap](docs/roadmap.md), and `.fret` authoring rules in [skills/fret-authoring/SKILL.md](skills/fret-authoring/SKILL.md).

---

## Non-Negotiable Architecture Laws

1. **Hostless core & deterministic clocks**: Keep `fret-render`, `fret-core`, `fret-data`, `fret-base`, `fret-canvas`, `fret-inspector`, `fret-devtools`, and hostless `kits/*` independent of GPU, OS windowing, accessibility adapters, game engine SDKs, `std::fs`, and ambient OS clocks (`Instant::now()`, `SystemTime::now()`). All hostless + `fret-wgpu` + `fret-cpu` crates must compile for `wasm32-unknown-unknown`.
2. **Pure renderer boundary**: `fret-wgpu` depends ONLY on `fret-render` and `wgpu` (plus small atlas/buffer helpers and optional `vello_gpu` behind `--features vello`); `fret-cpu` renders the same `DrawList` ABI into caller-owned CPU buffers. Neither creates windows or owns an event loop.
3. **Data-first, zero generic explosion, zero `unsafe`**: Keep retained UI state in compact SoA arenas (`slotmap`) + interned `PathId(u32)` bindings + static-DAG `CompiledExpr` + serializable `UiAction` queues. Never introduce closure-heavy generic builder trees, `Entity<V>` dual models, `unsafe` code (`unsafe_code = "forbid"`), core UI proc-macros, or binary hot-patching.
4. **Five auditable scope & ownership gates (ADR-0013)**:
   - **Anti-half-baked floor (10 mandatory core/base contracts)**: Text editing & IME, focus trapping & restoration, overlay positioning & dismiss `LayerStack`, hover safe-corridor, multimodal focus visibility, type-safe `Select`/`Combobox`, numeric scrubbing, virtualized lists & trees, form validation timing, and AccessKit semantic projection belong strictly in `fret-core`/`fret-base` — never outsourced to app code.
   - **Anti-monolith admission**: Any primitive entering `fret-base` must be high-frequency across at least two verticals (App / Studio / Game HUD) or a canonical WAI-ARIA composite pattern, with external interfaces expressed purely via `ValuePort`, `UiAction`, and scalars/slices (zero host ECS/Undo/async-runtime coupling).
   - **Zero skin behavior leakage**: Official registries (`@fret-ui/app`, `@fret-ui/studio`, `registries/recipes/hud/*`) must NEVER embed private focus algorithms, shortcut state machines, or dismiss logic; any needed visual hook must be a skin-agnostic state/part projection in `fret-core`/`fret-base` verified by L1–L3 dual-skin parity.
   - **Dependency & compile-time hygiene**: Keep direct and transitive core dependencies minimal; isolate optional tool suites (`kits/*`), examples, and `fuzz/` into separate companion workspaces. **`chrono` is strictly forbidden** everywhere — keep `crates/` datetime-library-free and use `jiff` (`default-features = false` civil dates only) solely inside optional `kits/fret-datetime`.
   - **Sub-application engine rejection line**: Code-editor AST/lexers, rich-text CRDTs, DAG/shader/animation evaluators, statistical charting engines, TZDB/non-Gregorian calendars, and game-engine SDK bridges (e.g. `fret-bevy`) live outside Fret; Fret supports them strictly via first-class seams (`fret-canvas`, `CustomMaterial`/`RenderSlot`, `VirtualAxis`/`NodePool`, `ValuePort`, `UiAction`).
5. **Anti-Goodhart modularity & shader discipline (ADR-0004 / ADR-0013)**: Never invent arbitrary numeric caps on crates, controls, or `.wgsl` files. Split focused crates or add universal renderer shaders only when responsibility and measurable cost justify them, and register every crate boundary and built-in `.wgsl` file in `tools/check_boundaries.py`.
6. **Hostless accessibility**: `fret-a11y` depends only on `fret-core`, `fret-render`, and `accesskit`; the host owns the native adapter and surface selection.

## Hard Anti-Pattern Prohibitions

Never introduce any of the following regressions:

1. **No whole-window cloning or per-phase validation scans**: Mutate SoA arenas in place. Never clone unchanged subtrees on partial updates or run full-tree inventory/ancestry proof walks during layout, input, or paint.
2. **No CSS cascade/combinator creep**: Keep selectors strictly single-node plus instance-scoped read-only visual part projection. Never introduce `:has()`, descendant/sibling combinators, or writebacks from visual projections into `DataStore`.
3. **No speculative GPU chunk caches before profiling**: Upload compact POD instance streams into a single grow-only `wgpu` storage buffer unless a frozen benchmark proves upload bandwidth is the bottleneck.
4. **No shader permutation explosion**: Built-in shaders in `crates/fret-wgpu` stay static, allowlisted in `BUILTIN_WGSL_MANIFEST` (`tools/check_boundaries.py`), lazily compiled on optional paths, sharing `@group(0)` ABI, and limited to universal primitives. Use caller-registered `MaterialId` pipelines or optional `vello_gpu` for stylized/domain effects.
5. **No dual generations, legacy shims, or version-milestone framing**: Keep one authoring model (`fret_base::CONTROL_TAGS` + `BaseRuntime`) and one shared `DrawList` ABI across `fret-wgpu` and `fret-cpu`, with zero `Compat` fallbacks. Organize plans and docs by architectural dependency DAG, not artificial release-version labels.
6. **No re-implementing upstream layout/shaping or breaking batching**: Delegate layout to `taffy` and line-breaking/bidi/shaping directly to `parley::Layout::break_all_lines`. Clip ordinary quads/glyphs via per-instance shader `clip_rect` — never emit per-label `set_scissor_rect` or per-label bindings.

## Workspace Layering & Ownership

### Root Workspace (`crates/`)
| Crate | Allowed Internal Deps | Notes |
| --- | --- | --- |
| `fret-render` | none | Backend-neutral `DrawList` POD ABI (`DrawCmd <= 64 B`, `GpuClip == 112 B`) |
| `fret-core` | `fret-render` | Hostless retained SoA UI tree, layout, text, input, `Presence`, `LayerStack`, semantics |
| `fret-data` | `fret-core`, `fret-render` | `.fret` KDL v2 parser/compiler, reactive `DataStore`, themes, i18n, reflection, `NodePool` |
| `fret-wgpu` | `fret-render` | Pure `wgpu` renderer (allowlisted `BUILTIN_WGSL_MANIFEST`, optional `vello`) |
| `fret-cpu` | `fret-render` | Deterministic pure-CPU software renderer + damage tracking |
| `fret-base` | `fret-core`, `fret-data`, `fret-render` | Canonical headless controls (`CONTROL_TAGS`, `BaseRuntime`) and virtualization |
| `fret-canvas` | `fret-core`, `fret-render` | Hostless 2D vector painting, feathered `StrokeMesh`, curves, hit-testing, pan/zoom/selection |
| `fret-dock` | none | Legacy docking prototype — scheduled for retirement in Plan 14a in favor of `dockspace` + `kits/fret-dockspace` |
| `fret-inspector` | `fret-base`, `fret-canvas`, `fret-core`, `fret-data`, `fret-render` | Reflection-driven editing and document transactions |
| `fret-devtools` | `fret-base`, `fret-canvas`, `fret-core`, `fret-data`, `fret-render` | On-demand runtime inspection (`UiSnapshot`, pick, pseudo-state preview) |
| `fret-a11y` | `fret-core`, `fret-render` | Hostless AccessKit projection |
| `fret-host` | `fret-a11y`, `fret-base`, `fret-core`, `fret-cpu`, `fret-data`, `fret-devtools`, `fret-dock`, `fret-render`, `fret-wgpu` | Optional desktop/multi-window `winit` shell |

### Companion Workspaces & Assets (`kits/`, `fuzz/`, `registries/`)
- **`kits/`** (separate Cargo workspace depending downward on `crates/`):
  - Runtime/vertical kits (hostless, `wasm32`-clean): `fret-table`, `fret-grid`, `fret-fluent`, `fret-ui-assets`, plus Plan 14 kits (`fret-dockspace` over `dockspace`, `fret-datetime` over `jiff` civil dates, `fret-graph`, `fret-timeline`).
  - Tooling/authoring/test kits: `fret-tooling` (`wasm32`-clean), `fret-cli` (`check`/`fmt`/`docs`/`preview`/`patch`/`add`/`mcp`), `fret-lsp`, `fret-bindgen`, `fret-derive`, `fret-test`.
- **`fuzz/`**: Shared `Arbitrary` `UiOp` stateful oracle fuzzer + pinned `< 5s` corpus (`fuzz/tests/corpus.rs`) verifying `FretTester` invariants, live `accesskit_consumer::Tree`, and clean-cache Taffy equivalence.
- **`registries/`**: Canonical `.fret` assets (`registries/fret-ui-{app,studio,icons}` and `registries/recipes/`). Any edit to `registries/fret-ui-{app,studio,icons}` MUST stay byte-identical with `kits/fret-ui-assets/assets/fret-ui-{app,studio,icons}`.

Every new crate in `crates/` or `kits/` MUST register its allowed/forbidden dependency edges in `tools/check_boundaries.py`.

## Agent / Codex Workflow & Required Gates

1. **Trunk-based landing with safe parallelism**: Land cohesive, fully verified plan units directly onto `main` (never leave half-finished commits or push speculative branches). Parallel disjoint tracks should run in isolated ephemeral worktrees with dedicated `CARGO_TARGET_DIR` (never share one `CARGO_TARGET_DIR` across concurrent active branches) and cherry-pick/merge cleanly onto `main`.
2. **Research before large plans**: Before implementing a complex plan unit, audit the relevant `repo-ref/` references and owning ADRs so the design is concrete, idiomatic, and free of architectural drift.
3. **Visual & real-host verification**: For rendering, layout, or skin changes, run real GPU goldens and visually inspect generated/diff PNGs. Keep memory/allocation/ABI budgets green (`authored_tree_heap <= 8.35 MB` pre-layout / `<= 8.60 MB` post-layout, warmed `B1`/`B3` `0` allocs).
4. **Mandatory verification suite before committing on `main`**:

```bash
cargo fmt --all -- --check
cargo test --workspace
cargo test --manifest-path kits/Cargo.toml --workspace
cargo test --manifest-path fuzz/Cargo.toml --test corpus
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --manifest-path kits/Cargo.toml --all-targets -- -D warnings
python3 tools/check_boundaries.py
```

Also verify `wasm32-unknown-unknown` compilation for all hostless + `fret-wgpu` + `fret-cpu` crates and `diff -rq` byte parity across `registries/fret-ui-*` and `kits/fret-ui-assets/assets/fret-ui-*` whenever touched.

## Reference Policy (`repo-ref/`)

`repo-ref/` is local gitignored upstream reference material (never a Cargo dependency, except separately published crates explicitly allowlisted like `dockspace`). Study algorithms and cleanly re-implement to fit Fret's safe, minimal SoA invariants:

- **Rendering, Text & Vector**: `zed` (`gpui_wgpu`, `bounds_tree.rs`), `vello` (`vello_gpu`, `glifo`), `parley`, `egui` (`epaint`), `wgpu`.
- **Headless Controls, Semantics & Design Systems**: `base-ui`, `aria-practices`, `vercel-ui`, `coss-ui`, `ui` (shadcn), `floating-ui`, `cmdk`, `sonner`, `virtual`, `react-day-picker`, `tailwindcss`, `loopui`, `accesskit`.
- **Retained State, Expressions & Virtualization**: `nsh` (`nsh-core`), `json-render`, `xilem`, `floem`, `slint`.
- **Studio Workbenches, Docking & Node/Timeline Canvas**: `dockspace`, `godot`, `egui-snarl`, `xyflow`, `gpui-component`, `imgui`, `egui_plot`.
- **Game HUD & Spatial UI**: `bevy`, `RmlUi`, `godot`.
