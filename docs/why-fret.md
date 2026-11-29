# Why Fret? Design Philosophy, Performance Stack & Framework Comparison

Fret is a pure-Rust, **hostless (`wgpu`-embeddable), data-driven retained UI framework** built to serve two demanding worlds with one ~21.1k-LOC core:
- **In-engine / in-game UI** (HUDs, complex RPG inventories, 3D diegetic panels, gamepad navigation, custom WGSL VFX/particles, sandboxed mods, WASM/WebGPU);
- **Zero-copy `wgpu` editors & DCC tools** (reflection-driven inspectors, 100k-row virtualized trees/consoles, live 3D viewports, multi-window docking).

This document explains **how Fret works**, **why it is fast** (spoiler: storage buffers are only one of five layers), **how it compares honestly** to Rust UI peers and battle-tested game/DCC engines (Godot, Unreal, Blender, Unity UI Toolkit, NoesisGUI, RmlUi), and **when you should choose a different tool**.

---

## 1. Core Philosophy: Single-Model Data-Driven Retained SoA

Most UI frameworks fall into one of three architectures:

1. **Immediate Mode (`egui`, Dear ImGui, Blender `uiBlock`)**: User code walks and submits every visible widget every frame. Minimal setup, great for ad-hoc debug tools, but CPU traversal and geometry tessellation scale with `O(N)` widgets every frame, and styling/layout/IME/designer workflows hit hard ceilings at shipping-game or commercial-editor scale.
2. **View-Retained / Element-Immediate Hybrid (`gpui`, React/VDOM-style)**: Persistent stateful Views re-execute Rust/JS `render()` functions to allocate transient element trees + boxed closures into a per-frame arena, then rely on intricate cross-frame replay caches (`reuse_prepaint`, `reuse_paint`, `PathHash` layout pools) to skip unchanged subtrees.
3. **Single-Model Data-Driven Retained SoA (Fret)**:
   - **Persistent SoA Scene Graph (`UiTree`)**: Every UI node owns a permanent `NodeId` (`slotmap`) storing styles, 1:1 mirrored `TaffyTree` layout handles, hit bounds, clip state, focus/IME/animation state, and sparse `SemanticsNode` in place — never reconstructed per frame.
   - **Zero Closures on the Tree (`DataStore` + `CompiledExpr` + `UiAction`)**: State lives in an interned `PathId(u32)` store; declarative bindings compile once to a static topological DAG; user interactions emit serializable `UiAction`s (and separate sensory `UiCue`s).
   - **Code / Data Separation (`.fret` KDL v2)**: Layout, styling, semantic tokens, animations, and bindings are pure data assets — not opaque compiled Rust closures.

### Why This Enables Deterministic 2–15 ms Hot-Reload (Where `Subsecond` Cannot)
Editing a `.fret` file parses a small KDL text asset, recompiles its static expression DAG, and reconciles live `UiTree` nodes in place — preserving focus, scroll offsets, IME caret, active cooldowns, and `DataStore` state (and rejecting invalid edits atomically without touching live pixels).

Because it invokes **no `rustc`, no linker, no `dlopen`, and no executable memory patching**:
- On Apple M4, live HUD saves reach GPU submit in **≤ 2.76 ms** and 500-node `.fret` reloads finish in **14.24 ms** p95 — vs hundreds of milliseconds to seconds for Rust incremental compile + link;
- It never breaks on struct-layout, enum-variant, or generic return-type changes (the hard ABI wall of binary hot-patching like `Subsecond`);
- It works identically in **Debug, Release, WASM/WebGPU, mobile, consoles**, and inside **shipped games for designers, modders, and sandboxed AI UI patches**.

---

## 2. Why Fret Is Fast: The 5-Layer Performance Stack

Using a `wgpu` storage buffer is **only the final 15–20%** of Fret's performance. Putting an `O(N)` CPU tree, uncached text shaping, or naive batching in front of a storage buffer would still be slow. Fret's speed comes from **five multiplicative layers** working together:

```mermaid
flowchart LR
  L1["1. Reactive O(changed)\nDataStore DAG + O(1) selects"] --> L2["2. Incremental Layout & Text\n1:1 TaffyTree + Contain + 2-tier Parley"]
  L2 --> L3["3. Virtualization\nSegmentTree VirtualAxis + NodePool"]
  L3 --> L4["4. Zero-Alloc Extract & Batch\nFlat SoA + Shader Clip + R-tree BoundsTree"]
  L4 --> L5["5. Procedural GPU Submit\nSingle Storage Buffer + Strip 0..4 + SDF"]
```

1. **Layer 1 — Scoped Reactive Fanout**: Value-indexed `selects` buckets locate old and new subscriber lists in `O(1)` and patch only those `k` affected targets (`O(k)`), while static-DAG expressions evaluate in topological `rank` order with equality cutoff.
2. **Layer 2 — Incremental Layout (`taffy 0.16`) & Two-Tier Text (`parley 0.13`)**: Only `DirtyFlags::LAYOUT` nodes sync to the persistent `TaffyTree`; `Contain` prevents local text edits from reflowing the whole window; `parley` separates cheap intrinsic measurement from glyph shaping and caches shaped runs.
3. **Layer 3 — Constant-Node Virtualization (`SegmentTree` + `NodePool`)**: A 100,000-row outliner, table, or chat log maintains `O(log N)` variable-height offsets while keeping only the ~40–60 visible `NodeId`s alive in `UiTree`.
4. **Layer 4 — Zero-Alloc Flat Extraction + Clip Culling + Balanced `BoundsTree` + Shader Clipping**:
   - Capacity-retaining `DrawList` and `PaintScratch` avoid steady-frame Rust heap allocations, and axis-aligned clipped `ScrollView`s cull off-screen subtrees during extraction;
   - Ordinary clipping passes per-instance `clip_rect: vec4<f32>` into the fragment shader instead of breaking GPU batches with hardware `set_scissor_rect`;
   - A balanced R-tree `BoundsTree` safely reorders non-overlapping quads/glyphs across Z-order, collapsing 10,000 elements + 2,000 labels into **2 draw calls**.
5. **Layer 5 — Single Grow-Only Storage Buffer + Procedural `TriangleStrip 0..4` + Analytical SDF**:
   - Instead of CPU-tessellating every rounded corner, border, and blurred shadow into dozens of triangles per box (millions of vertices at 10k nodes), Fret uploads **one compact POD instance struct per quad** into a single storage buffer, draws via vertex-bufferless `draw(0..4, start..end)`, and evaluates crisp rounded borders, analytical `erf7` shadows, and 9-slice in **4 built-in WGSL shaders** (hard cap ≤ 5).
   - Custom VFX (`CustomMaterial`) and vertex-pulled UI particles (`vertex_count != 4`) plug directly into the same Z-ordered batch pipeline without splitting the pass.

---

## 3. Comparison with Rust UI Frameworks

| Dimension | **Fret** | `egui` | `gpui` | `slint` | `iced` / `floem` | `bevy_ui` |
| --- | --- | --- | --- | --- | --- | --- |
| **Core Model** | Data-driven Retained SoA + Static DAG | Immediate Mode (ImGui) | View-Retained + Element-Immediate | Declarative AOT + Interpreter | Elm / Reactive Retained | ECS Retained |
| **Hostless `wgpu` Embedding** | **First-class (`&mut RenderPass`)** | First-class | Owns app/window | App-host primary | App-host primary | Coupled to Bevy ECS |
| **3D / MSAA / HDR / Offscreen RT** | **Screen / Offscreen / 3D World first-class** | 2D overlay primary | Desktop 2D | 2D / Embedded MCU | Desktop 2D | In-engine 2D/3D |
| **10k-Node Local Update** | **Stage-scoped (`B1` 0.48 ms / `B3` 0.058 ms / 0 alloc)** | `O(N)` rebuild & tessellate | Frame-replay cache (`22.7 ms` B1 / `9.8 ms` B3) | Interpreter/AOT retained | Subtree diff / signals | ECS system scans |
| **Hot-Reload & Sandbox** | **Compiler-free `.fret` (2.8–14.2 ms, Debug/Release/Mod/AI)** | Rust recompile | Rust recompile / fragile ABI patch | Separate interpreter path | Rust recompile | External asset tooling |
| **Layout & Text** | `taffy 0.16` (Flex+Grid+RTL) + `parley 0.13` | Single-pass custom | `taffy` + platform/cosmic text | Custom constraint solver | Custom / `taffy` + `cosmic-text` | `taffy` + `cosmic-text` |
| **Core Footprint & Safety** | **~21.1k LOC / 0 `unsafe` / 0 core proc-macros** | Small–medium | Large (Zed stack) | Large (compiler + runtime) | Medium–large | Full Bevy ECS |

**Key takeaway vs `gpui`**: The difference is not merely platform independence. Because GPUI discards its element arena and `Frame` buffers every draw, it requires complex cross-frame replay caches (`reuse_prepaint`, `reuse_paint`, tombstone slots, `PathHash` Taffy eviction). Fret's permanent SoA `NodeId` model eliminates that replay machinery entirely while unlocking compiler-free hot-reload and hostless 3D engine embedding.

**Key takeaway vs `egui`**: `egui` remains unbeatable for throwing together a 10-line internal debug window. Fret trades that ad-hoc zero-boilerplate convenience for retained `O(changed)` scalability, zero-flicker Flexbox/Grid + CJK IME/RTL/a11y, custom WGSL/particle batching, and artist-authored `.fret` hot-reload.

---

## 4. Comparison with Game Engine & Pro-Tool UI Architectures

Developers coming from mature engines often ask how Fret relates to **Godot**, **Unreal**, **Blender**, **Unity UI Toolkit**, **NoesisGUI**, and **RmlUi**:

| Engine / Tool UI | Shared Genes with Fret | Key Architectural Differences |
| --- | --- | --- |
| **NoesisGUI (C++ / XAML)** & **RmlUi (C++ / HTML+CSS)** | **Closest architectural siblings**: hostless engine embedding, retained scene graph, declarative text assets, data binding, zero browser/JS VM. | Closed/commercial (NoesisGUI) or heavy C++ OOP/DOM (RmlUi); Fret delivers a 21.1k-LOC safe-Rust SoA core with native `wgpu` instancing, `taffy`, `parley`, `accesskit`, and sandboxing. |
| **Unity UI Toolkit (UXML/USS)** | **Unified Editor + Runtime UI** on one retained Flex layout engine with declarative assets and data bindings. | Tightly bound to Unity engine and C# GC; Fret is hostless and engine-agnostic. |
| **Godot (`Control` + `.tscn`/`.tres`)** | **Same unified Editor + Game dogfooding philosophy** (Godot's editor is built in Godot UI), retained tree, declarative text assets, bidirectional `SubViewport` RenderTextures, gamepad focus. | Heap-allocated C++ OOP `Object` hierarchy + signal callbacks + GDScript; anchor/container layout (no CSS Grid `taffy`) and tightly coupled to Godot's `SceneTree`/`RenderingServer`. |
| **Unreal (`Slate` + `UMG`)** | Retained tree + layer-sorted draw list (`FSlateDrawElement` batching) + unified 3D Editor & AAA Game UI + multi-window docking + 3D WorldSpace widgets. | Split into two heavy layers (`Slate` C++ macro DSL for editor + UObject-GC `UMG` Blueprint wrapper for games, often needing a separate MVVM plugin); Fret unifies both into one pure-data SoA core with zero GC and fast compiles. |
| **Blender (`RNA` + `uiLayout`)** | **Direct inspiration for Fret's data-path reflection & pro-editor density**: `layout.prop(obj, "path")` ↔ Fret's `PathId` + `UiReflect` + `DragNumber` Undo coalescing (`Begin..Live..Commit`) + compact `fret-ui-studio` styling. | Blender's `Panel::draw()` acts like an immediate-mode `uiBlock` rebuild per redraw and is built strictly for Blender's own DCC editor, not shipping 60–120fps game HUDs, 3D diegetic panels, or hostless embedding. |

---

## 5. Honest Trade-Offs & Non-Goals

See [ADR-0010](./adr/0010-performance-registries-and-non-goals.md) for the binding contract. Fret intentionally accepts these trade-offs:

1. **Load-time vs compile-time binding checks**: `.fret` paths (`"player.hp"`) validate on load/mount rather than Rust compile time (mitigated by `UiBlueprint::extract_manifest()` and post-`0.2.0` `fret-bindgen` typed handles), and state mutations route through `UiAction -> DataStore` rather than inline closures.
2. **Higher minimum ceremony than `egui`**: A 10-line throwaway debug slider is faster to type in `egui`.
3. **Explicit Non-Goals**:
   - Not a Word/Notion rich-document layout engine or full Web HTML/CSS/SVG browser engine;
   - Not a replacement for Tauri/WebView when building Web-ecosystem SaaS CRUD apps;
   - Not a GPU-less software-rasterized microcontroller HMI (`Slint` MCU / LVGL);
   - No hardcoded styled component suites inside core (`fret-ui-app` and `fret-ui-studio` live strictly outside the 6 core crates as hot-reloadable `.fret` registries built over the frozen ≤ 12 primitives and 36 Canonical Semantic Tokens).
