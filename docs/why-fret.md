# Why Fret? Design Philosophy, Performance Stack & Framework Comparison

Fret is a pure-Rust, **hostless (`wgpu`-embeddable), data-driven retained UI framework** built to serve two demanding worlds with one retained runtime:
- **In-engine / in-game UI** (HUDs, complex RPG inventories, 3D diegetic panels, gamepad navigation, custom WGSL VFX/particles, sandboxed mods, WASM/WebGPU);
- **Zero-copy `wgpu` editors & DCC tools** (reflection-driven inspectors, 100k-row virtualized trees/consoles, live 3D viewports, multi-window docking).

This document explains **how Fret works**, **why it is fast** (spoiler: storage buffers are only one of five layers), **how it compares honestly** to Rust UI peers and battle-tested game/DCC engines (Godot, Unreal, Blender, Unity UI Toolkit, NoesisGUI, RmlUi), and **when you should choose a different tool**.

---

## 1. Core Philosophy: Single-Model Data-Driven Retained SoA

Most UI frameworks fall into one of three architectures:

1. **Immediate Mode (`egui`, Dear ImGui, Blender `uiBlock`)**: User code walks and submits every visible widget every frame. Minimal setup, great for ad-hoc debug tools, but CPU traversal and geometry tessellation scale with `O(N)` widgets every frame, and styling/layout/IME/designer workflows hit hard ceilings at shipping-game or commercial-editor scale.
2. **View-Retained / Element-Immediate Hybrid (`gpui`, React/VDOM-style)**: Persistent stateful Views re-execute Rust/JS `render()` functions to allocate transient element trees + boxed closures into a per-frame arena, then rely on intricate cross-frame replay caches (`reuse_prepaint`, `reuse_paint`, `PathHash` layout pools) to skip unchanged subtrees.
3. **Single-Model Data-Driven Retained SoA (Fret)**:
   - **Persistent SoA Scene Graph (`UiTree`)**: Every UI node owns a permanent `NodeId` (`slotmap`) storing styles, 1:1 Taffy layout caches, hit bounds, clip state, focus/IME/animation state, and sparse `SemanticsNode` in place — never reconstructed per frame.
   - **Zero Closures on the Tree (`DataStore` + `CompiledExpr` + `UiAction`)**: State lives in an interned `PathId(u32)` store; declarative bindings compile once to a static topological DAG; user interactions emit serializable `UiAction`s (and separate sensory `UiCue`s).
   - **Code / Data Separation (`.fret` KDL v2)**: Layout, styling, semantic tokens, animations, and bindings are pure data assets — not opaque compiled Rust closures.

### Compiler-Free Hot-Reload
Editing a `.fret` file parses a KDL v2 asset, compiles its expressions, and reconciles live `UiTree` nodes in place. Compatible keyed nodes can keep focus, scroll, and drafts. Invalid edits leave the live UI intact.

Because it invokes **no `rustc`, no linker, no `dlopen`, and no executable memory patching**:
- On Apple M4, B7 parsed and reconciled a one-line change across 500 keyed nodes in **0.569 ms median / 0.814 ms p95** without rendering. This measures a runtime source edit, not a Rust incremental build or time to presentation.
- `.fret` reload does not replace Rust code and does not depend on Rust struct layout or the binary ABI. Changes to native application logic still require a rebuild.
- Native and WASM builds use the same parser and reconciler. The host supplies the source bytes and decides when to reload them.

---

## 2. Why Fret Is Fast: The 5-Layer Performance Stack

A `wgpu` storage buffer only helps after the runtime has produced the instance stream. Reactive fanout, retained layout, virtualization, extraction, and GPU batching address different costs:

```mermaid
flowchart LR
  L1["1. Reactive O(changed)\nDataStore DAG + O(1) selects"] --> L2["2. Incremental Layout & Text\n1:1 Taffy caches + Contain + 2-tier Parley"]
  L2 --> L3["3. Virtualization\nSegmentTree VirtualAxis + NodePool"]
  L3 --> L4["4. Zero-Alloc Extract & Batch\nFlat SoA + Shader Clip + R-tree BoundsTree"]
  L4 --> L5["5. Procedural GPU Submit\nSingle Storage Buffer + Strip 0..4 + SDF"]
```

1. **Layer 1 — Scoped Reactive Fanout**: Value-indexed `selects` buckets locate old and new subscriber lists in `O(1)` and patch only those `k` affected targets (`O(k)`), while static-DAG expressions evaluate in topological `rank` order with equality cutoff.
2. **Layer 2 — Incremental Layout (`taffy 0.16`) & Two-Tier Text (`parley 0.13`)**: `DirtyFlags::LAYOUT` invalidates the affected retained layout caches; `Contain` prevents local text edits from reflowing the whole window; `parley` separates cheap intrinsic measurement from glyph shaping and caches shaped runs.
3. **Layer 3 — Constant-Node Virtualization (`SegmentTree` + `NodePool`)**: A 100,000-row outliner, table, or chat log maintains `O(log N)` variable-height offsets while keeping only the ~40–60 visible `NodeId`s alive in `UiTree`.
4. **Layer 4 — Zero-Alloc Flat Extraction + Clip Culling + Balanced `BoundsTree` + Shader Clipping**:
   - Reusable `DrawList` and `PaintCache` avoid Rust heap allocations in the B1 and B3 steady paths. Clipped `ScrollView`s cull off-screen subtrees during extraction;
   - Ordinary clipping references the shared clip table from each instance instead of breaking GPU batches with hardware scissors;
   - A balanced R-tree `BoundsTree` safely reorders non-overlapping quads/glyphs across Z-order, collapsing 10,000 elements + 2,000 labels into **2 draw calls**.
5. **Layer 5 — Single Grow-Only Storage Buffer + Procedural `TriangleStrip 0..4` + Analytical SDF**:
   - Fret uploads compact draw instances, draws quads via `draw(0..4, start..end)` without vertex buffers, and evaluates rounded borders, shadows and nine-slice sampling in **five built-in WGSL files**.
   - Custom VFX (`CustomMaterial`) and vertex-pulled UI particles (`vertex_count != 4`) plug directly into the same Z-ordered batch pipeline without splitting the pass.

---

## 3. Comparison with Rust UI Frameworks

See the [full B1–B7 results](../benches/fret-bench/RESULTS.md) for phase boundaries, allocations, RSS and build costs. On Apple M4, B1 uploads 736,144 instance and atlas bytes and prepares two draws. B3 measures CPU extraction without submission; B4 includes a completed offscreen GPU frame for Fret, but the peer implementations do not time an equivalent GPU phase.

| Dimension | **Fret** | `egui` | `gpui` | `slint` | `iced` / `floem` | `bevy_ui` |
| --- | --- | --- | --- | --- | --- | --- |
| **Core Model** | Data-driven Retained SoA + Static DAG | Immediate Mode (ImGui) | View-Retained + Element-Immediate | Declarative AOT + Interpreter | Elm / Reactive Retained | ECS Retained |
| **Hostless `wgpu` Embedding** | **First-class (`&mut RenderPass`)** | First-class | Owns app/window | App-host primary | App-host primary | Coupled to Bevy ECS |
| **3D / MSAA / HDR / Offscreen RT** | **Screen / Offscreen / 3D World first-class** | 2D overlay primary | Desktop 2D | 2D / Embedded MCU | Desktop 2D | In-engine 2D/3D |
| **10k-Node Local Update** | **B1 0.639 ms through staging / B3 0.210 ms through extraction** | CPU layout and tessellation | CPU layout and scene construction | Interpreter and software raster | Subtree diff / signals | ECS system scans |
| **Hot-Reload & Sandbox** | **Compiler-free `.fret` (B7 0.814 ms p95, parse and reconcile)** | Rust recompile | Rust recompile / binary hot patch | Separate interpreter path | Rust recompile | External asset tooling |
| **Layout & Text** | `taffy 0.16` (Flex+Grid+RTL) + `parley 0.13` | Single-pass custom | `taffy` + platform/cosmic text | Custom constraint solver | Custom / `taffy` + `cosmic-text` | `taffy` + `cosmic-text` |
| **Core Footprint & Safety** | **Seven core crates / 0 `unsafe` / 0 direct core proc-macros** | Small–medium | Large (Zed stack) | Large (compiler + runtime) | Medium–large | Full Bevy ECS |

**Key takeaway vs `gpui`**: The difference is not merely platform independence. Because GPUI discards its element arena and `Frame` buffers every draw, it requires complex cross-frame replay caches (`reuse_prepaint`, `reuse_paint`, tombstone slots, `PathHash` Taffy eviction). Fret's permanent SoA `NodeId` model eliminates that replay machinery entirely while unlocking compiler-free hot-reload and hostless 3D engine embedding.

**Key takeaway vs `egui`**: `egui` remains unbeatable for throwing together a 10-line internal debug window. Fret trades that ad-hoc zero-boilerplate convenience for retained `O(changed)` scalability, zero-flicker Flexbox/Grid + CJK IME/RTL/a11y, custom WGSL/particle batching, and artist-authored `.fret` hot-reload.

---

## 4. Comparison with Game Engine & Pro-Tool UI Architectures

Developers coming from mature engines often ask how Fret relates to **Godot**, **Unreal**, **Blender**, **Unity UI Toolkit**, **NoesisGUI**, and **RmlUi**:

| Engine / Tool UI | Shared Genes with Fret | Key Architectural Differences |
| --- | --- | --- |
| **NoesisGUI (C++ / XAML)** & **RmlUi (C++ / HTML+CSS)** | **Closest architectural siblings**: hostless engine embedding, retained scene graph, declarative text assets, data binding, zero browser/JS VM. | NoesisGUI is commercial; RmlUi exposes an HTML/CSS-style tree. Fret uses a safe Rust SoA tree, native `wgpu` instancing and `.fret` assets. |
| **Unity UI Toolkit (UXML/USS)** | **Unified Editor + Runtime UI** on one retained Flex layout engine with declarative assets and data bindings. | Tightly bound to Unity engine and C# GC; Fret is hostless and engine-agnostic. |
| **Godot (`Control` + `.tscn`/`.tres`)** | **Same unified Editor + Game dogfooding philosophy** (Godot's editor is built in Godot UI), retained tree, declarative text assets, bidirectional `SubViewport` RenderTextures, gamepad focus. | Heap-allocated C++ OOP `Object` hierarchy + signal callbacks + GDScript; anchor/container layout (no CSS Grid `taffy`) and tightly coupled to Godot's `SceneTree`/`RenderingServer`. |
| **Unreal (`Slate` + `UMG`)** | Retained tree + layer-sorted draw list (`FSlateDrawElement` batching) + unified 3D Editor & AAA Game UI + multi-window docking + 3D WorldSpace widgets. | Split into two heavy layers (`Slate` C++ macro DSL for editor + UObject-GC `UMG` Blueprint wrapper for games, often needing a separate MVVM plugin); Fret unifies both into one pure-data SoA core with zero GC and fast compiles. |
| **Blender (`RNA` + `uiLayout`)** | **Direct inspiration for Fret's data-path reflection & pro-editor density**: `layout.prop(obj, "path")` ↔ Fret's `PathId` + `UiReflect` + `DragNumber` Undo coalescing (`Begin..Live..Commit`) + compact `fret-ui-studio` styling. | Blender's `Panel::draw()` acts like an immediate-mode `uiBlock` rebuild per redraw and is built strictly for Blender's own DCC editor, not shipping 60–120fps game HUDs, 3D diegetic panels, or hostless embedding. |

---

## 5. Honest Trade-Offs & Non-Goals

See [ADR-0010](./adr/0010-performance-registries-and-non-goals.md) for the binding contract. Fret intentionally accepts these trade-offs:

1. **Load-time vs compile-time binding checks**: `.fret` paths (`"player.hp"`) validate on load/mount rather than Rust compile time. `CompiledModule::manifest` reports dependencies for an entry, and `fret-bindgen` generates typed, access-aware Rust handles. State mutations route through `UiAction -> DataStore` rather than inline closures.
2. **Higher minimum ceremony than `egui`**: A 10-line throwaway debug slider is faster to type in `egui`.
3. **Explicit Non-Goals**:
   - Not a Word/Notion rich-document layout engine or full Web HTML/CSS/SVG browser engine;
   - Not a replacement for Tauri/WebView when building Web-ecosystem SaaS CRUD apps;
   - Not a GPU-less software-rasterized microcontroller HMI (`Slint` MCU / LVGL);
   - `fret-ui-app` and `fret-ui-studio` live outside the core workspace as hot-reloadable `.fret` registries built over the unstyled primitives and 36 semantic tokens. [Core Contracts (0.x — Pre-1.0)](contracts.md)
