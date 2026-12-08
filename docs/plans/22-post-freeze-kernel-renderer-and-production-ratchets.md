# Plan 22: Post-Freeze Kernel, Renderer, DataStore & Production Ratchets

- **Priority**: P1 (executes cleanly after the `@fret(1)` Pre-Freeze Cutover and Plan 20 Phase 1 WASM showcase so every optimization ships with clean before/after benchmarks)
- **Status**: Planned ([execution index](README.md#plan-index-by-priority))
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-runtime.md), [ADR-0006](../adr/0006-reactive-state.md), [ADR-0014](../adr/0014-keyed-virtualization.md), [ADR-0021](../adr/0021-shared-drawlist.md), [ADR-0022](../adr/0022-caller-owned-gpu-pass.md), [ADR-0023](../adr/0023-measured-cache-admission.md), [ADR-0024](../adr/0024-validated-tooling.md)
- **Crates & Paths**: `crates/fret-core`, `crates/fret-data`, `crates/fret-wgpu`, `crates/fret-cpu`, `crates/fret-render`, `crates/fret-host`, `crates/fret-devtools`, `kits/fret-bindgen`, `kits/fret-tooling`, `kits/fret-test`, `kits/fret-cli`, `kits/fret-fluent`, `kits/fret-datetime`

---

## Goal

Capture zero-syntax, ABI-preserving performance breakthroughs and production failure-mode ratchets distilled from comparative audits of production vector/app runtimes (`rive-runtime`, `nsh`) and reactive-circuit / `.fretb` architecture analysis—without compromising Fret's core invariants (`DrawList` ABI `<= 64 B`, CPU/GPU parity, caller-owned `wgpu::RenderPass`, `#![forbid(unsafe_code)]`, non-VM static DAG soundness, `Secret` taint isolation, and `0 B` warmed-frame heap).

---

## 1. Execution Tracks

### Track `22a` (Wave 5A) — Renderer, Taffy Layout, Host Heuristics, Deterministic `--trace` & Production Ratchets
*(Zero `.fret` syntax change, zero `DrawCmd` ABI breakage)*

#### 1. GPU & CPU Renderer Hot-Path Wins (`fret-wgpu`, `fret-render`, `fret-cpu`, `fret-core`)
- **Eliminate double `collect()` in `preflight_compositing`** (`crates/fret-wgpu/src/renderer/prepare.rs`): skip redundant preflight geometry collection under unbounded `GpuAdmissionLimits` or replace it with a lightweight stack-only counter so mixed clip/layer + glyph/icon frames do not run `collect()` twice.
- **Planar `transform` & `scissor` batching** (`crates/fret-wgpu/src/batch.rs`): move planar 2D `transform` and `scissor` out of `BatchKey::segment_break` into `Key` (retaining hard segment breaks only for `barrier`, `scope`, and 3D non-planar transforms) to collapse fragmented draw calls with `0 B` ABI change.
- **Full-coverage baseline collapse in `BoundsTree`** (`crates/fret-wgpu/src/batch.rs`): when an opaque/full-surface scrim covers the root bounds, clear buried leaves and lift a scalar `baseline: Option<Key>` in `O(1)`; evaluate an optional 8-wide SIMD tiled intersection board under ADR-0023 for dense `ScreenOverlay` segments.
- **Fast cubic easing solver** (`crates/fret-core/src/behaviors/motion.rs`): upgrade `cubic_parameter()` from 16-step bisection to 4-step Newton-Raphson with slope-guarded bisection fallback (~3–4x fewer polynomial evaluations, identical `Copy` footprint).
- **Alpha-gated Interleaved Gradient Noise (IGN) dithering** (`sdf_quad.wgsl`, `external_texture.wgsl`, `fret-cpu` parity): 4-ALU dithering gated by `Globals.flags` and `alpha != 0` on 8-bit SDR targets to eliminate dark-mode shadow, OKLab gradient, and `Rgba16Float -> Rgba8UnormSrgb` Mach banding with zero noise on transparent pixels.
- **Low-VGPR fast fragment entry point in `sdf_quad.wgsl`** (`crates/fret-wgpu/src/shaders/sdf_quad.wgsl`, `crates/fret-wgpu/src/renderer/pipelines.rs`): even though `fs_main` already early-returns on `SIMPLE_PRIMITIVE_FLAG`, GPU compilers still allocate VGPRs for the worst-case live footprint of the entire entry point (8-stop OKLab gradients, elliptical borders, focus rings, shadow loops). Split out a minimal `@fragment fn fs_simple(...)` entry point *inside the existing `sdf_quad.wgsl`* (zero new files in `BUILTIN_WGSL_MANIFEST`), register it as a sortable `Pipeline` variant in `BoundsTree` (never a `segment_break`, so disjoint-AABB coalescing avoids per-row PSO ping-pong), and gate on before/after draw-call + GPU frame-time measurements.
- **Axis-aligned clip folding, CPU full-containment `clip_id = 0` short-circuit & WebGPU Compat interpolation** (`crates/fret-wgpu/src/renderer/clip.rs`, `crates/fret-render/src/quad_shader.rs`): intersect compatible nested axis-aligned box clips in local space instead of growing `shaped_chain`; collapse `clip_id` to `0` (`CLIP_NONE`) via 4 float comparisons whenever a primitive's AABB sits strictly inside the top clip's rounded-inset safe inner rect (avoiding 112 B `GpuClip` fetches on ~90% of visible items); when GPU `scroll_group_id` offsets push an item fully outside its clip, emit a degenerate zero-area triangle in the vertex shader instead of fragment `discard`; adopt `@interpolate(flat, either)` for constant-per-quad `instance: u32` once pinned `wgpu`/Naga supports it.
- **Hostless frame-windowed hysteresis resource trimming** (`crates/fret-wgpu/src/renderer/{resources.rs,uniforms.rs}`, `DrawList`): use a deterministic frame-counter window (zero ambient clock; e.g. every 300 prepares) to shrink capacities exceeding `1.5x` recent peak down to `1.25x`, bounding long-session Studio/Game RAM/VRAM after closing large views.
- **Per-column `UiTree` & full-stack heap ledger + hot-core surgery (`crates/fret-data/tests/heap_gate.rs`, `crates/fret-core/src/tree.rs`)**: print an exact per-column byte breakdown (and report full-stack `UiTree` + `DataStore` + `Mounted` + `CompiledIr` alongside `authored_tree_heap`), then eliminate the three confirmed structural taxes toward a `< 550 B/node` `UiTree` stretch target:
  1. Replace internal dense `NodeMap<T>` (`slotmap::SecondaryMap`, which duplicates a `4 B` `NonZeroU32` version + alignment padding per column) with slot-indexed flat `Vec` storage synchronized to the primary `links: SlotMap`.
  2. Add a dense `presence_bits: u64` cold-column bitmask on hot nodes to short-circuit empty `SparseSecondaryMap` (`hashbrown`) probes across cascade, extraction, and `clear_columns`.
  3. Store compact `LayoutCache` entries in a contiguous pooled `Vec` indexed by `cache_id: u32` (`u32::MAX` = uncached) — **never per-node `Box::new`** — eliminating allocator headers and pointer-chasing TLB misses.
- **Tabular-ASCII zero-`Parley` fast path, short-string dedup ring & animated-scale atlas quantization (`crates/fret-core/src/text/cache.rs`)**:
  - While `(TreeId, NodeId)` keying prevents dynamic counters from evicting static labels, 240 Hz formatted counters (`f"{ms:.2} ms"`, coordinates, cooldowns) still pay full `Parley` BiDi/shaping every frame. Add a fast path for pure ASCII tabular numeric strings (`0-9 . - + : % /` and simple unit suffixes, no complex shaping) reading pre-cached per-size glyph IDs & advances directly.
  - Add a tiny read-only short-string content dedup ring (`<= 64 B` plain text keyed by `(FontStyleKey, str_hash)` sharing `Arc<TextLayout>`) underneath node-keyed slots so repeated labels (`"px"`, `"Auto"`, `"0.00"`) and `@virtual` back-and-forth micro-scrolls hit `O(1)` lookup.
  - During active continuous `scale()` animations (where `size_px_q4 = (font_size * 16.0).round()` would otherwise spam intermediate raster keys), freeze subpixel phase bucketing and sample discrete/power-of-two size tiers (complementing Plan 15a's hybrid `EDT-SDF` atlas for `WorldSpace3D`). *(Note: offscreen layer `wgpu::Texture` bucketing is already implemented via `bucket_extent()` in `crates/fret-wgpu/src/renderer/layers.rs`.)*
- **3D RenderPass damage-model documentation (`docs/contracts.md`)**: explicitly document that inside caller-owned 3D passes (where the host clears the main color attachment every frame), `PrepareSignature` achieves `0 B` CPU collect/upload while the GPU replays visible UI draws directly without allocating a 66 MB 4K HDR offscreen cache.

#### 2. Taffy Layout Efficiency & Correctness Package (`crates/fret-core/src/layout/{solve.rs,layout.rs}`)
- **Compact pooled `LayoutCache`**: replace per-node `Box<taffy::Cache>` (`408 B` inline 9-slot array + heap header) with a compact growable cache stored inside a single contiguous `Vec` pool indexed by `cache_id: u32` (`0 B` when unused, typically 1–2 slots, capped at 9 with clock eviction) to reduce `authored_tree_heap` and eliminate pointer chasing.
- **Ephemeral `StyleId` scratch slot for 240 Hz drags (`solve.rs`)**: while `Interned<StyleId, Style>` already ref-counts and frees unused styles, continuous 240 Hz `SplitPanel`/animation resizing still hashes and inserts 100%-miss `taffy::Style` entries every frame. Reserve the high bit of `StyleId` for an ephemeral scratch array bypassing the interner hash table on continuously mutated nodes.
- **Parent-axis-independent cache keying (`reads_parent`)**: strip unreferenced parent axes before cache lookup so sibling height/width changes do not trigger cascading cache misses across fixed/auto children.
- **Leaf measure-stability short-circuit (`measures_as_before`)**: on text/leaf edits (e.g. live HUD counters, tickers, fixed-width truncated labels), re-run the leaf measure against recorded inputs and skip ancestor `LAYOUT` dirtying whenever outputs match.
- **Broader relayout boundaries (`is_boundary`)**: allow fixed-size absolute or non-shrinking flex items to re-solve locally and dirty their parent only when computed bounds change.
- **Taffy flexbox correctness & `baseline_nodes` counter**: fix `flex_grow > 0` shrink-to-fit and widened-column wrapped-text re-layout edge cases; skip first-baseline extraction whenever `baseline_nodes == 0`.

#### 3. Host Heuristics, Visual Craft, Single-Source Kit Metadata & Deterministic Testing (`fret-host`, `fret-core`, `kits/*`)
- **`fret-host` `wgpu` adapter & memory heuristics**: default standalone device creation to `wgpu::MemoryHints::MemoryUsage`, prefer `Backends::DX12` over Vulkan on Windows while deferring `DeviceType::Cpu` (WARP) to fallback, and enforce DX12 `max_non_sampler_bindings` caps.
- **Auto-inset clipped focus rings**: detect ancestor clip rects (using scroll content rect rather than viewport rect) and automatically flip outward focus rings/outlines inset so scroll views and rounded cards never slice focus indicators.
- **Single-source authoring descriptors (`kits/fret-tooling/src/kit_tags.rs`)**: eliminate duplicated `fret-graph`, `fret-timeline`, and `fret-game` authoring metadata copies so CLI, LSP, docs, bindgen, and host manifests validate against one canonical `TagDescriptor` source (keeping heavy runtime deps optional).
- **Deterministic `WorkCounts`, CLI `--trace`, Composable `Selector` & Public Benchmarks (`kits/fret-test`, `kits/fret-cli`)**:
  - Track cumulative `{ bindings_evaluated, style_recomputes, layout_passes, text_shapes, paint_extractions, draw_cmds, uploaded_bytes, warm_heap_allocs }` so regression tests assert exact per-step deltas without wall-clock flakiness (preserving `Secret` redaction on trace outputs).
  - Expose these counts directly via `fret preview --trace` and `fret stress --trace` (plus `--junit` XML output and composable string `Selector` queries `key:` / `id:` / `label:` / `role:button[Save]` / `part:owner::trigger` / `>>` / `nth=n` with bounded failure semantic snapshots).
  - Publish a reproducible benchmark suite highlighting Fret's end-to-end `O(W)` `@virtual` + `VirtualKeyOracle` (zero offscreen data reads/hashing), `<= 8.60 MB` @ 10k nodes, and `0 B` warmed-frame heap allocations.
- **Mainstream design token bridge (`kits/fret-cli`)**: add `fret tokens import --from shadcn <theme.json>` (paired with Plan 21a) converting `shadcn/ui` & `tweakcn` `cssVars` JSON (including OKLCH/HSL/hex colors) into valid `@fret(1)` `@tokens` / `@theme` assets for `@fret-ui/app`.

#### 4. Production Issue Ratchets (Hard Regression Gates)
1. **100-cycle mount/drop heap & slot-reuse stress test**: assert steady-state `DataStore` slot count, `UiTree` node/style arena counts, `TextLayoutCache` bytes, and `WgpuUiRenderer` bindings across 100 mount/drop cycles (paired with hysteresis trimming).
2. **Async texture `Pending -> Ready` & intrinsic resize test**: transition `sprite`/`nine_slice`/`viewport` textures from `Pending` to `Ready` (and mutate intrinsic dimensions) inside both nested flex boxes and fixed-size containers, asserting updated layout bounds and UV/fit matrices even when outer box dimensions stay unchanged.
3. **Ancestor opacity on custom drawables & external textures**: verify `CustomMaterial` and `ExternalTexture` under ancestor `opacity == 0.0` (culled/invisible) and `opacity == 0.5` (smoothly composited) on both `fret-cpu` and `fret-wgpu`.
4. **`text` vs `text_input` fallback color emoji parity**: assert identical COLR/bitmap color emoji rendering and caret advance across `text` and `text_input` when resolved via fallback fonts.
5. **Huge `dt` settlement resilience**: pass `dt = 5.0` and `dt = 60.0` to `tick_animations` across finite keyframes, looped animations, springs, and `choreography`, asserting zero runaway loops, exact terminal `to`/`100%` `emit` delivery, and bounded marker counts.
6. **In-place dynamic texture updates & premultiplied clear contract**: verify & document the zero-reallocation `queue.write_texture` + revision-bump path for 60fps spectrograms/minimaps, and audit/document the transparent-surface premultiplied-alpha clear convention across `fret-wgpu` and `fret-host`.

---

### Track `22b` (Wave 5B) — DataStore Bitset, Zero-Syntax `.fretb` / POD / ROM Baking & Heterogeneous Virtualization
*(Zero `.fret` syntax change; strict preservation of `@fret(1)` semantics and `Secret` taint)*

- **Stratified rank-bitset topological sweep, unboxed scalar columns & reusable `Fmt` string slots (`crates/fret-data/src/store.rs`, `crates/fret-data/src/value.rs`)**: once `replace_computed_internal` assigns static topological ranks, drain dirty derived slots via a stratified rank-bucket inline word bitset (`[BitVec; MAX_RANK]` + `trailing_zeros()`, zero `BinaryHeap` branch-misprediction churn), store hot scalar primitives (`f64` / `i64` / `bool` / `Color`) in unboxed typed columns, and reuse exclusive growable `String` buffers in place for high-frequency `f"..."` formatting slots (avoiding per-frame `Arc<str>` heap churn on 240 Hz telemetry > 24 B).
- **Chunked / coalesced dirty-range GPU instance upload, `scroll_group_id` offset table & scroll overscan hysteresis (`crates/fret-wgpu/src/renderer/prepare.rs`, `crates/fret-core/src/paint.rs`)**: eliminate `O(N)` tail write amplification when a single text label changes length (e.g. `"9.9s"` -> `"10.0s"` adding 1 `GlyphInstance`) by partitioning `buffers.instances` into chunked/slacked segments or dirty sub-range `queue.write_buffer` uploads with a **1–2 KB gap-coalescing threshold** (preventing fragmented `StagingBelt` `CopyBufferToBuffer` barrier storms). Pair with a tiny GPU **`scroll_group_id` offset table** + quantized **overscan hysteresis window (e.g. `+/- 256px`)** on non-virtual `scroll` views + vertex-shader offscreen clip degeneration so ~95% of smooth scroll frames perform `0` CPU extraction and upload only `8–16 B` of scroll offsets.
- **Direct-write scalar/layout fast path for trusted continuous drags (`crates/fret-data/src/patch/reconcile/publication.rs`)**: when a 240 Hz `SplitPanel`/slider drag performs pure scalar/layout updates with no structural topology edits or offscreen layer budget changes, bypass Phase A snapshot/journal cloning while retaining full atomic 2PC rollback for structural edits, hot reloads, and untrusted `.fretb` modules.
- **Mount-time `extern readonly` `pinned_constants` & dead-branch elimination**: allow the host mount API / offline `.fretb` specializer to supply a `pinned_constants` map for `extern readonly` inputs so the loader can legally constant-fold and prune dead `if`/`match` branches without adding new DSL modifiers or eroding `@bounded` link-time budgets.
- **Closed POD `extern readonly` `struct` Push-Constants fast path (`.fretb` / `fret-bindgen`)**: automatically lower closed `extern readonly` structs containing **zero `T?` nullable fields, zero `secret` taint, and only fixed-size scalars/vectors obeying §4.1 4/8/16-byte natural alignment** to a contiguous `#[repr(C)]` host block + `u64` dirty-field bitmask (zero `Null` discriminant overhead).
- **Compact binary `.fretb` payload + per-template TOC + static SoA ROM archetypes + cascade-result cache**:
  - Evolve `.fretb` from eager canonical JSON into a compact binary format with an upfront `Proof` summary and per-template byte-span table of contents (lazy template decoding on multi-screen game UIs while keeping full zero-trust SHA-256 + `Proof` verification).
  - Bake static subtrees into SoA ROM archetypes and add resolved cascade-result caching for homogeneous repeated rows to cut bulk mount times without bloating heap baselines.
- **Heterogeneous multi-template `VirtualRowPool` + latent-row virtual focus reveal** (`crates/fret-data/src/patch/row_pool.rs`, `crates/fret-core/src/behaviors/focus.rs`): partition pool free-lists by template key (mixed section headers, rows, cards) while preserving per-template zero-alloc topology and generational `OccupantEpoch` safety; add latent-row focus reveal so Tab/gamepad navigation smoothly realizes offscreen target rows.
- **Optional coalescing `StoreIngressQueue`, hybrid `DependentList` & `WriteAttribution`** (`fret-data`, `fret-devtools`): allow background ECS/network workers to submit coalesced canonical `PathId` writes outside `publish_frame`; keep `< 32` fanout inline and promote large shared-token fanout to open-addressed sets; expose causal *"why did path X change?"* provenance in `fret-devtools`.

---

### Track `22c` (Wave 5C) — Text & Motion Craft, Scroll Physics, Compact CLDR & Optional Ecosystem Crates

- **Batched per-glyph modulation & paint-only `TextModifierRange` (`fret-core`, `fret-render`, `fret-wgpu`, `fret-cpu`)**:
  - Add an optional parallel per-glyph modulation side-table on `DrawList` (keeping `size_of::<DrawCmd>() <= 64` and `GlyphInstance == 48 B`) to eliminate 1-`DrawCmd`-per-glyph fan-out on `Fade`/`Rainbow` effects.
  - Add paint-only progress-driven `TextModifierRange` (`[start, end, falloff, unit: char/word/line]` reading line spans directly from `parley::Layout::lines()` with zero re-shaping) and expose `font_variations`/`font_features` on `TextSpan`.
- **Motion solver & scrubbing refinements (`fret-core`, `fret-data`)**:
  - Sample `Curve::Spring` on keyframe tracks in elapsed seconds (`duration * progress`) and support optional per-stop `curve:`.
  - Evaluate pure declarative 1D scrubbed keyframes (waking strictly on dirty `DataStore` inputs—zero perpetual `KeepGoing` ticking—and obeying single-writer conflict checks) plus A/B retargetable value smoothing for rolling numeric HUD counters before text formatting.
- **Audio sub-frame timing & scroll feel (`fret-core`)**:
  - Add `subframe_offset_s` to `UiCue` for sample-accurate FMOD/Wwise/Kira scheduling inside variable `dt`.
  - Add velocity-preserving discrete wheel glide (`wheel_glide`), analytical fling-target snap projection, prepend anchor compensation, and frame-budgeted **discardable** overscan prewarming (explicitly measuring both p99 frame time and missed-frame counts so pacing never increases missed frames).
- **Compact tree-shakeable CLDR data pack (`kits/fret-fluent`, `kits/fret-datetime`)**: provide ~3–5 KB/locale formatting tables (decimal/grouping/currency/compact/list/relative-time + automatic `CalendarLocaleLabels`) without pulling multi-MB ICU4X blobs.
- **Optional backlog crates (demand-driven, strictly outside `crates/`)**:
  - Host-layer signed `.fretb` provenance & crash-safe OTA (`kits/fret-package`: Ed25519 root -> scoped release-key certificates, monotonic revocations, `verify() -> VerifiedFretb` split from `accept_receipt()`, fail-closed critical capability flags; keeping `crates/fret-data` crypto-free).
  - Dev-only loopback token-authenticated live inspect/preview (`fret dev <entry.fret> --limits ... --attach`) and optional pure-Rust structured document kernel (`kits/fret-rich-editor`).
  - Minimal C-ABI host FFI wrapper + Android 16 KB ELF page-size alignment (`-Wl,-z,max-page-size=16384`) when opening non-Rust engine embedding.

---

## 2. Acceptance Gates

1. Every Track `22a` / `22b` / `22c` item preserves all [shared non-negotiable invariants](README.md#shared-non-negotiable-invariants-every-plan) (`size_of::<DrawCmd>() <= 64`, `GpuClip == 112 B`, `GlyphInstance <= 48 B`, `0 B` warmed hot-path heap, `#![forbid(unsafe_code)]`, `wasm32-unknown-unknown` clean, CPU/GPU golden parity).
2. All 6 Track `22a` production issue ratchets run deterministically in CI (and real-GPU Metal goldens where rendering is exercised).
3. **Profiler-first hardware-counter gate**: Before landing each Track `22a`/`22b` micro-optimization, benchmark it against one canonical extreme stress fixture (`10,000 nodes + 240 Hz SplitPanel drag + smooth scroll + live numeric telemetry + 4K HDR`) with hardware-counter captures (`samply` CPU/cache misses + `Metal System Trace` / `RenderDoc` VGPR, PSO switches & bandwidth) alongside `fret preview --trace` / `fret stress --trace` `WorkCounts` receipts. Only merge optimizations that move measured numbers.
4. `cargo test --workspace`, `cargo test --manifest-path kits/Cargo.toml --workspace`, `cargo test --manifest-path fuzz/Cargo.toml --locked --test corpus`, Clippy (`-D warnings`), `wasm32` checks, and `python3 tools/check_boundaries.py` pass 100%.
