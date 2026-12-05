# Fret Future Roadmap (Version-Agnostic Backlog)

This roadmap groups product and ecosystem work by strategic track. Completed foundations give
context for what remains. The [implementation plan index](plans/README.md) owns active execution,
dependencies, and delivery status.

Every roadmap item MUST preserve Fret's non-negotiable core invariants ([`AGENTS.md`](../AGENTS.md), [`docs/architecture.md`](./architecture.md), [`docs/contracts.md`](./contracts.md)) and aligns with the living capability & layer-boundary matrix in [`docs/ui-semantics-matrix.md`](./ui-semantics-matrix.md):
- **Engine-First, Asset-Driven, Hostless Forever**: Unidirectional hostless crate layering (the UI kernel, `fret-base`, and the workbench crates are independent of graphics, windowing, and game engine SDKs). There is no artificial crate-count cap or per-crate LOC ceiling — split out focused new crates freely whenever a subsystem justifies clean isolation and register its boundaries in `tools/check_boundaries.py`.
- **Safe & Compact**: `unsafe_code = "forbid"`, zero core proc-macros, explicit allowlisted built-in `.wgsl` manifest (zero permutation explosion), zero legacy compatibility shims, and compact SoA arenas (`authored_tree_heap <= 8.35 MB`).
- **Anti-HTML/CSS Firewall**: Single-node selectors only, zero CSS cascade or combinator creep, and styled themes/kits live in external `.fret` assets or modular companion crates.

Status legend: `[DONE]` | `[IN PROGRESS]` | `[NEXT]` | `[PLANNED]` | `[EXPLORATORY]`

---

## Track 0 — Immediate Craft & Real-Window Ergonomics (Pre-Tag Polish)

Driven directly by live interactive desktop testing of `gallery` and `editor`:

- **`[DONE]` Core Scroll, Clip & Font Ergonomics (`fret-core`)**
  - Phased trackpad gesture scroll target locking (`ScrollPhase::Started -> Moved -> Ended/Cancelled`, including macOS momentum continuation, dominant-axis selection, zero-range re-routing, and `WHEEL` capture phase preservation) so nested lists never fling the outer page mid-gesture.
  - Self padding-box clipping for single-line / clipped text nodes and editable inputs via shader `clip_rect` (zero extra scissor breaks, without clipping multi-line `Overflow::Visible` selectable prose).
  - Clean native `system-ui` / `ui-monospace` resolution (`SF Pro`/`SF Mono` on macOS, `Segoe UI`/`Cascadia Mono` on Windows) with deterministic bundled fallback (and regional CJK precedence) in headless/golden tests.
- **`[DONE]` Real-Window Drag & Live-Resize Smoothness (`fret-host`, `editor`)**
  - Coalesce high-frequency `CursorMoved` (preserving drag-slop peak excursion) and locked `DeviceEvent::MouseMotion` bursts per event batch before layout/dispatch; skip redundant Taffy layout in `prepare_input_layout` when layout is clean.
  - Single-window fast path for transferable drags (skip synchronous OS WindowServer `native_drop_target` IPC when only 1 window is live).
  - Fix macOS Retina double-scaling on locked `DeviceEvent::MouseMotion` while honoring custom `SurfaceMapping::scale()`.
  - Coalesce `surface.configure()` during live window drag-resize into `redraw()` and drain post-flush pointer-lock unlocks immediately.
  - Request redraw on `editor` 3D camera orbit/zoom (`scene_dirty -> HostCommand::Redraw(SCENE)`).
- **`[DONE]` Reflection Inspector Skinning and `DragNumber` Range Fill (`fret-inspector`, `fret-base`, `@fret-ui/studio`)**
  - Skin every reflected `FieldKind` (`Bool` instant checkbox, `Int`, `Float`, `String`, `Enum`, `Vec2/3/4`, `Color` 4-channel + swatch, `Asset`, read-only) with real Studio components, smart default precision (`2` for floats), hard clipping, and Blender/ImGui-style inline range fill bars on bounded `ScrubNumber` controls (`fill` updates in place without orphaning locked cursor captures).
  - Replace the floating Inspector divider stub with an integrated draggable `PROPERTY | VALUE` header divider clamped to the 44% layout cap and clean section headers.
- **`[DONE]` `@fret-ui/app` & `@fret-ui/studio` Visual & Interaction Perfection**
  - Modernize `@fret-ui/app` Light & Dark design systems (Linear / shadcn v4 / LoopUI craft: subtle canvas/card elevation, refined resting control borders, recessed dark inputs, no inset bevels on light surfaces, instant `0ms` `:active` button/control press, `:invalid` preserved under `:hover` and `:focus-visible`, borderless `5px` `Slider`, symmetric `PasswordInput` inset, `overscroll=contain` nested lists) while keeping strict `>= 3:1` / `>= 7:1` guarantees on High-Contrast themes and focus/interactive indicators.
  - Elevate `@fret-ui/studio` to Blender 4.x / Godot 4 / Dear ImGui / Zed density and polish (`ScrubNumber`, `Vec3Row`, `PropertyRow`, virtualized `TreeOutliner` real row hover, `AssetGrid`, `DockTabBar`, `SplitPanel` 1px resting divider, `LogConsole`, `ColorPickerPopover`, `editor` seamless `#182129` viewport framing, `--dump-dir` screenshot exports).

---

## Track 1 — Engine Integration & Downstream Architecture Readiness

Distilled from real downstream 3D engine integration audits and Bevy/wgpu embedding patterns:

- **`[DONE]` Pluggable Inspector Undo Sink (`fret-inspector`)**
  - `InspectorController` submits document edits through `TransactionSink`, so the host can record reflected field edits alongside gizmo transforms and hierarchy changes in one Undo history.
- **`[DONE]` Structured Rejection Reasons & Draft-Preserving Inline Feedback (`fret-data`, `fret-base`, `fret-inspector`)**
  - Reflected writes report structured errors to the inspector skin. A rejected field edit retains the user's draft and exposes the reason for inline feedback.
- **`[NEXT]` Downstream Multi-Viewport and Commit Fixture**
  - Exercise the [tree and surface contract](contracts.md#tree-and-surface-ownership) with the
    same HUD at two interactive sizes, a Studio viewport, and an independent App surface.
    Use shared host data and verify that a rejected save leaves its confirmation modal open
    until the host accepts a later request and writes back the `extern` state.
- **`[DONE]` Optional `hot-reload` Feature on `fret-host`**
  - The default-enabled feature gates `notify`. Hosts with their own watchers can omit it.
- **`[NEXT]` Zero-Upload Static UI Regression Gate on 3D Viewport Refresh**
  - Warm `editor --headless`, then redraw only the scene texture. Assert changed scene pixels,
    no UI re-extraction, and zero `instance_upload_bytes` and `atlas_upload_bytes`. Exercise
    resize and view replacement to show the test sees fresh scene output.
- **`[PLANNED]` Optional Tier-1 `fret-bevy` Bridge Crate & Adjacent `wgpu` Compatibility Policy**
  - Place the Bevy bridge in a separate repository or standalone workspace. Share Bevy's
    device, queue, and HDR/MSAA targets without readback, and bridge asset reload and reflection.
  - Publish a compatibility matrix for adjacent `wgpu` versions that makes explicit
    which pairings share an actual device and queue.

---

## Track 2 — Pro 3D Editor & Studio Component Depth

Inspired by Blender 4.x, Godot 4 Editor, Dear ImGui, and Rerun:

- **`[NEXT]` Studio Inspector & Outliner Ergonomics**
  - Collapsible `PropertyGroup` sections with clean disclosure animation and remembered open state.
  - `TreeOutliner` subtle indentation guide lines, hover row highlights, and crisp drop-zone indicators (above / inside / below).
  - Enhanced `ColorPickerPopover`: saved swatches, HDR linear-vs-sRGB toggle, eyedropper hook, alpha checkerboard preview.
- **`[DONE]` `crates/fret-canvas` (`Painter2D` over `CustomMaterial` / `Viewport`)**
  - Reusable 2D immediate-vector/canvas seam for pro-editor widgets without bloating core primitives: animation curve & easing editors, gradient ramp editors, node-graph wires/minimap, audio waveforms, and performance flamegraphs / timeline scrubbers.
- **`[PLANNED]` Input & Shortcut Polish**
  - One-axis wheel delta folding: automatically fold horizontal/vertical wheel deltas onto the active axis of single-axis scroll views (e.g., horizontal timelines / tab strips).
  - Unified keymap collision catalog merging built-in editing/navigation shortcuts with application command bindings, plus platform-native chord rendering in `Kbd`.
  - Automated WCAG contrast guardrails for custom accent tokens in `fret tokens`.
- **`[PLANNED]` Native OS Multi-Viewport Plumbing & Multi-Monitor HiDPI Polish (`fret-host` + `dockspace`)**
  - The desktop host uses `dockspace` and `fret-dockspace` for contained floating in the primary window. Independent application windows and popups use stock `winit` 0.30.
  - [Plan 17b](plans/17-fret-host-modularity-native-multiview-and-mobile-ergonomics.md) covers native pane tear-out and docking across windows, cross-window occlusion, pointer passthrough, live window moves, mixed-DPI cursor tracking, Wayland fractional-scale sync, and IME candidate positioning after a move.
- **`[PLANNED]` Keyed Table Scroll Anchors**
  - Add an explicit `TableRowKey` anchor policy to `fret-table` that preserves the first visible
    row and its intra-row offset across prepend, sort, and grouping changes. Define and test a
    deterministic fallback when that key disappears.

---

## Track 3 — Game Runtime & In-World 3D HUD Production Polish

Addressing the real-world "last 10%" runtime gaps highlighted by Unity UI Toolkit, NoesisGUI, and RmlUi production teams, anchored by an extreme stylized showcase:

- **`[DONE]` Extreme Stylized Game UI Stress-Test Showcase (`phantom_hud`, P5R-Inspired Original Art)**
  - Runnable, 100% original-IP stylized RPG battle & pause HUD showcase over a live 3D arena (`wgpu` zero-copy embed) exercising angled/sheared command menus (`skew-x` / `skew-y` on `Affine2d`), animated halftone & jagged slash shaders (`material-param.*`), per-glyph rotated/inverted typography with hard shadows, polygon/Vello Cut-in masking, spring choreography with `UiCue` audio hooks, and controller-first navigation.
- **`[DONE]` HUD Input and Resource Foundations**
  - Directional `nav-up`, `nav-down`, `nav-left`, `nav-right`, and `nav-trap`, plus
    `pointer-filter=ignore-self` and host-wired `AlphaHitMask` in a `HitFilter`.
  - Scheme-aware `AssetProvider` and host-published texture resolution for sprites and
    viewports. Bundled registries have a SHA-256 asset manifest.
- **`[PLANNED]` Crisp `WorldSpace3D` MSDF Text & Text Rendering Refinements**
  - Compare bitmap glyphs with an optional multi-channel signed distance field (MSDF) atlas
    at oblique angles, at distance, and during a continuous dolly. Measure atlas peak bytes
    before choosing a tier and keep the shader cap.
  - Compare small Windows 100% DPI glyphs against DirectWrite/ClearType on light, dark, and
    translucent surfaces before adjusting grayscale gamma or contrast.
  - Track upstream `parley` vertical-writing (`writing-mode: vertical-rl`) support for CJK diegetic banners and visual-novel layouts without forking text shaping.
- **`[PLANNED]` Controller and Click-Through HUD Recipes**
  - Owned by [Plan 14](plans/14-component-library-expansion-vertical-suites-catalog-and-dx.md) (`14a`/`14b`): ship copyable wireframe recipes (`Hotbar`, `RadialWheel`, `DialogBox`, `QuestTracker`, `InventoryGrid`) plus an alpha-threshold click-through helper verifying transparent edges pass rays to the 3D scene.
- **`[PLANNED]` Resource Producers and Incremental Asset Bundles**
  - Supply example producers for `asset://` compressed textures, `rt://` or `scene://` resolved
    render targets, `ninepatch://`, and optional async banners. Build verifiable incremental
    LiveOps distribution for `.fret`, Fluent messages, and sprite atlases on the hashed manifest.
- **`[PLANNED]` Declarative Inline Sprite Authoring**
  - Expose `.fret` authoring for existing Parley inline boxes, for example gamepad icons in
    wrapped mixed CJK/Latin text.
- **`[PLANNED]` Mobile Keyboard Occlusion and Rotation**
  - Provide a mobile host recipe that injects keyboard occlusion in the surface coordinate
    mapping. Test keyboard show/hide and rotation during IME preedit, including reflow and
    scrolling the focused editor into view.
- **`[EXPLORATORY]` Optional Scripting Bridge Crate (`fret-lua` / `fret-rhai`) & Curved Mesh HUD Projection**
  - Optional external crate sitting cleanly outside `DataStore` + `UiAction` for complex LiveOps client-side UI logic (inventory sorting/filtering, combat formula formatting) without bloating core `.fret` expressions.
  - Curved mesh UV projection seam for helmet/VR/racing diegetic HUDs alongside existing planar `WorldSpace3D`.
- **`[EXPLORATORY]` 2D Skeletal Motion & Rich Haptic/Audio Feedback**
  - Clean offscreen/texture seam for embedding pure-Rust 2D skeletal animations (e.g., Spine2D) inside UI hierarchies, paired with richer `UiCue` routing to engine audio & gamepad haptics.

---

## Track 4 — Expressive Graphics, Materials & Motion

Expanding visual expressiveness while preserving zero shader permutation explosion and our allowlisted universal-primitive `.wgsl` manifest:

- **`[PLANNED]` Native `.wesl` Custom Material Authoring**
  - Support modular `.wesl` shader composition (`import`, `@if`) for caller-registered `MaterialId` pipelines (outer glow, soft masking, stylized borders, frosted glass, scanlines, health-bar trails) with smooth animation interpolation of custom `material-param.*` uniforms.
- **`[PLANNED]` Vector Backend Evolution (`vello_gpu` Sparse Strips / `vello_cpu` / `velato`)**
  - Measure the existing sparse-strip `vello_gpu` path across devices. Evaluate `vello_cpu` for
    deterministic software CI, `velato` for Lottie playback, and `glifo` for glyph extraction.
- **`[PLANNED]` Offscreen VRAM and Tile Bandwidth**
  - Extend `FrameStats` with backdrop copy bytes, peak offscreen attachment bytes, and filter
    pass counts. Compare inline draws, external textures, and backdrop glass on Apple Silicon
    and a mobile tile-based deferred renderer (TBDR). Use the comparison to set budgets and
    choose fallbacks without adding a separate telemetry crate or more built-in shaders.
- **`[EXPLORATORY]` Declarative Animation State Machine**
  - Rive-inspired data-driven `state-machine` layer in `.fret` compiled to zero-alloc static tables: blend continuous analog inputs (stick deflection, charge progress, drag damping) across states on top of existing transitions, springs, and keyframes.

---

## Track 5 — Tooling, Verification & AI-Native Closed Loop

Distilled from LoopUI, `egui_kittest`, Slint Live-Preview, and W3C DTCG 2025.10:

- **`[DONE]` Authoring, Registry, and Inspection Foundations**
  - VS Code and Zed highlight `.fret` and have stdio language server launch configuration.
    DevTools supports F12 picking, pseudo-state preview, and writable public Store edits.
    The App, Studio, and Icons registries support embedded import, filesystem overlay, and
    direct source copy. [Editor support](../editors/README.md) · [Registry guide](../registries/README.md)
- **`[DONE]` Local Authoring Loop**
  - Completed in [Plan 11](plans/11-dx-lsp-ai-loop-open-registry-and-narrative.md): `fret-lsp`, shared CLI/MCP diagnostics and preview, transactional source writeback, and open `fret add`.
- **`[PLANNED]` Offscreen Driver and Layout Diagnostics (`fret drive` / `.fret-test`)**
  - Owned by [Plan 16](plans/16-deterministic-driver-pro-input-and-cross-platform-benchmarks.md) (`16a`): unified hostless observation/action driver informed by `cua-driver` (`get_surface_state` bundling semantic tree + `element_token` + pixels + single-use `capture_id`, verifiable Action Ladder, startup-locked capability manifests) shared across `fret drive`, `.fret-test`, `kits/fret-test`, and `fret mcp` with zero runtime overhead in core.
  - Structured input-routing telemetry (`blockedBy`, `moved_target`, `clipped_target`), motion settlement reports (`settled`, `reasons`), and deterministic work-count budgets for layout, text shaping, and atlas rasterization.
- **`[PLANNED]` Interactive Catalog, Browser Playground, Theme DX & Transactional `fret upgrade`**
  - Owned by [Plan 14](plans/14-component-library-expansion-vertical-suites-catalog-and-dx.md) (`14a`/`14b`/`14d`): single-source standalone `.fret` stories powering native Gallery, WebGPU/Canvas2D Browser Playground, `fret theme init`, `fret tokens check`, `fret skin check --suite l1-l2`, and `fret diff`/`fret upgrade`.
  - Expand the reproducible cross-framework benchmark matrix to include `egui` with and without
    AccessKit and `bevy_ui`.
- **`[PLANNED]` Optional Named Action Payload Schemas & Additive `@fret(1)` Ergonomics**
  - Let applications declare static payload schemas for named `Action`s via `export enum` / `export struct` and `fret-bindgen` typed decoders while keeping dynamic host-boundary validation intact.
  - Keep post-freeze `@fret(1)` language additions strictly corpus-driven and backward-compatible: bounded `choreography` `stagger` over named finite child sets, cascaded `@stop(track)` cancellation for infinite `@animation` tracks, static integer range `match` guards with overlap checking, and optional same-name field shorthand (`label` for `label: label`) once real `.fret` registries prove sustained boilerplate savings. Longer-term exploratory candidates such as parameterized scoped slots and container-size queries remain deferred until concrete authoring workloads demonstrate clear need without compromising single-node selector locality.

---

## Track 6 — Adversarial Quality Gate, Ecosystem Stability & Adjacent GPU Verticals

- **`[PLANNED]` Full-Stack Adversarial Cross-Audit & Fearless Refactoring Gate**
  - Owned by [Plan 18](plans/18-adversarial-cross-audit-blind-spots-and-fearless-refactor.md): mandatory pre-freeze second-pass cross-audit of `fret-base`, all official skins, all `kits/*`, and core architectural blind spots / negative findings from ecosystem research, with root-cause fearless refactoring and expanded stateful oracle fuzzing before Plan 19.
- **`[PLANNED]` Public Line-by-Line Core Audit Sign-Off, API Hardening & Downstream Bridges**
  - Owned by [Plan 19](plans/19-api-hardening-typed-actions-and-downstream-ecosystem-bridges.md): public API surface audit + `compile_fail` boundary guards, manual line-by-line audit for safe Rust, `@fret(1)` grammar and `DrawList` ABI freeze, optional typed Action Payload Schemas in `fret-bindgen`, separate-repo `fret-bevy` bridge, and a reproducible public downstream integration/upgrade receipt.
- **`[EXPLORATORY]` Adjacent Hostless GPU Verticals**
  - Audio plugin UIs (`nih-plug` / `baseview` alternative with rock-solid HiDPI & drag handling), CAD / robotics / scientific 3D visualization workbenches, and evaluating Linebender `subduction` OS compositor integration.
