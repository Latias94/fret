# Plan `W4` (Post-`0.2.0` Roadmap): Performance Benchmarks, Headless `Table`/`Grid` & Official `.fret` Component Registries (`fret-ui-app` + `fret-ui-studio`)

- **Status**: `[ROADMAP]` (executes after `0.2.0` ships; external kits & cross-framework benches live **outside** the frozen 6-crate core workspace)
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md)

---

## Core Strategy

Do **not** rush engine-specific adapters (`fret-nara`, `fret-bevy`, `fret-spine`) before the core infrastructure is battle-tested and performance-proven. Instead, prioritize three high-leverage foundations right after `0.2.0`:
1. **Profile-driven performance polish & reproducible cross-framework benchmarks** against Rust UI peers;
2. **Modern headless data engines (`fret-table` & `fret-grid`)** inspired by TanStack Table / TanStack Virtual;
3. **Official declarative `.fret` component registries (`fret-ui-app` & `fret-ui-studio`)** inspired by **`coss ui`**'s 3-layer architecture (Base UI + Particles + Copy/Import ownership) and high-density pro-editor systems (Linear / Zed / Figma / Blender / Rerun `re_ui`), built strictly on Fret's ≤ 12 core primitives and 36 Canonical Semantic Tokens.

---

## Milestone `P1`: Cross-Framework Benchmark Suite & Data-Driven Performance Polish

Run in an isolated sibling workspace (`fret-bench`, so peer framework crates never enter Fret's dependency graph):

### 1. Head-to-Head Peer Frameworks
- **`egui`** (immediate-mode Rust standard for tools & embedded game UI);
- **`gpui`** (Zed's retained `wgpu` + `taffy` + `BoundsTree` benchmark peer);
- **`slint`** (declarative asset + Rust retained UI peer);
- *(Optional secondary peers)*: **`floem`**, **`iced`**, and **`RmlUi`** (C++ game UI paradigm peer).

### 2. Seven Standardized Workloads (`B1`–`B7`)
Measured identically (median/p95 CPU, Rust heap allocations, GPU draw calls, uploaded bytes, resident RSS, plus cold & incremental compile time / binary size):
- **`B1` 10k nodes + 2k text — 1 local paint update** (baseline retained efficiency & 0-alloc gate);
- **`B2` 10k nodes + 2k text — contained text edit + glyph reshape + batch reorder**;
- **`B3` 10k-row list — selection move (`row[i] -> row[j]`)** (O(1) 2-node selector fanout vs O(N) rebuilds);
- **`B4` 100k-row variable-height list / multi-column table / 2D grid continuous scroll** (constant resident `NodePool` + 120fps frame times);
- **`B5` 500-node nested Flex/Grid + wrapped text viewport resize** (incremental `taffy` + `parley` cache hit rate);
- **`B6` 1,000-node deep diamond reactive DAG flush** (glitch-free topological `rank` + equality cutoff);
- **`B7` 500-node live `.fret` hot-reload latency** (parse + reconcile preserving focus/scroll/drafts).

### 3. Profile-Driven Core Optimizations (Only Where Benchmarks Prove a Bottleneck)
- Replace full `StoreState::clone()` in `DataStore::draft()` with a lightweight delta/overlay journal if `B6`/`B7` profiles show store-clone cost at scale;
- 2–4 slot `glyph_pins` ring in `fret-wgpu` to guarantee 0 steady-frame allocations under pipelined multi-frame GPU submissions (without `device.poll(Wait)`);
- Remove unnecessary `Pipeline::External` batch barrier when `ExternalTexture` shares standard premultiplied shader clipping;
- Targeted hot-path allocation / cache-locality polish validated directly against `B1`–`B7`.

---

## Milestone `P2`: Modern Headless Data Engines (`fret-table`, `fret-grid`) & DX Kits

1. **`fret-table`** (inspired by **TanStack Table** "Brain vs Body" pipeline):
   - Pure headless functional row-model pipeline: `Raw Data -> Filter -> Sort -> Group / Tree Expand -> Pin -> Visible Window`.
   - Column defs (`size`, `min/max`, interactive divider resize via `PointerCapture`, visibility toggle, left/right column pinning), multi-column sorting, row/cell selection (backed by `SelectionModel`), and **dual-axis virtualization** (row `VirtualAxis` + column `VirtualAxis` + keyed `NodePool` over Fret's non-subtractive `SegmentTree`).
   - Zero visual styling baked into Rust — renders into any `.fret` template (`fret-ui-studio` or `fret-ui-app`).
2. **`fret-grid`** (2D virtualized asset browser / game inventory grid):
   - Uniform lane grid (`lanes = viewport_w / tile_w`) and arbitrary `R × C` dual-axis grid with `DragSession` item transfer, marquee selection, and sticky category headers.
3. **Foundational DX Companion Crates** (strictly outside core 6 crates):
   - **`fret-test`**: Standalone `[dev-dependencies]` Flutter-grade headless `FretTester` + L1–L4 sRGB golden PNG runner + `ddmin` shrinker.
   - **`fret-derive`** (`#[derive(UiReflect)]`) & **`fret-bindgen`** (manifest-only `PathKey<T>`/`ActionId` handle generator preserving 0ms hot-reload).
   - **`fret-fluent`** (`fluent-rs` zero-alloc `Localizer` adapter).

---

## Milestone `P3`: Official Declarative `.fret` Component Registries (`fret-ui-app` + `fret-ui-studio`)

Follow **`coss ui`**'s 3-layer separation cleanly mapped onto Fret:

| Layer | Web (`coss ui`) | Fret Equivalent |
| --- | --- | --- |
| **Layer 1: Unstyled Primitives** | Base UI (a11y, focus, keyboard, popovers) | **Fret Core** (`fret-core::behaviors` + `semantics` + `≤ 12` primitives in `fret-widgets`, permanently frozen & style-free) |
| **Layer 2: Styled Particles** | Tailwind wrappers copied into project | **Official `.fret` Registries** (pure `.fret` templates + styles bound strictly to the **36 Canonical Semantic Tokens**; 0 Rust bloat, 0ms hot-reload, import via `@fret-ui/...` OR copy locally to customize & let AI edit natively) |
| **Layer 3: Compound Patterns** | Settings blocks, DataTables, Command menus | **Composable Templates** combining `fret-table`/`fret-grid` + `UiReflect` + `LayerStack` + `Keymap` |

### Two Official Styled Registries (Same 12 Primitives, Same 36 Semantic Tokens)
1. **`fret-ui-app`** (Modern Crisp Tool & App UI — 3-layer particle design inspired by `coss ui` / Base UI):
   - Refined surface elevation (`surface.base/raised/elevated/overlay`), crisp translucent borders + subtle bottom shadows, tactile `:focus-visible` rings, Light/Dark/High-Contrast themes.
   - Core particle set: `Button`, `Badge`, `Card`, `Field`/`Input`/`NumberField`, `Checkbox`/`Switch`, `Select`/`Combobox`, `Dialog`/`AlertDialog`/`Sheet`, `Popover`/`Tooltip`/`Menu`, `Tabs`/`Accordion`, `Toast`, `CommandPalette`, `DataTable`/`DataGrid` skins.
2. **`fret-ui-studio`** (High-Density Pro-Editor / DCC / Engine UI — inspired by **Blender / Figma / Linear / Zed / Rerun `re_ui`**):
   - Dense 22–26px rows, 1px hairline dividers, tabular `font.mono` numeric readouts, collapsible Inspector sections, scrubbable `DragNumber` strips, multi-column `TreeTable` outliner, asset thumbnail `Grid`, streaming log console, dock tab bars, and status/tool bars.
3. *(Future / On-Demand — Not Rushed)*:
   - **`fret-ui-hud`** (console/gamepad HUD theme pack), **`fret-nodes`** (node/shader graph), **`fret-mcp`** (AI agent server), and downstream engine adapters (`fret-nara`, `fret-bevy`, `fret-spine`) once the core + benchmarks + official registries are rock-solid.
