# Fret Future Roadmap (Version-Agnostic Backlog)

This document is Fret's living, **version-agnostic engineering roadmap**. Items are grouped by strategic track rather than locked to rigid release numbers so any high-leverage capability can be picked up, scoped, and implemented independently as real engine and product demands emerge.

Every roadmap item MUST preserve Fret's non-negotiable core invariants ([`AGENTS.md`](../AGENTS.md), [`docs/architecture.md`](./architecture.md), [`docs/contracts.md`](./contracts.md)) and aligns with the living capability & layer-boundary matrix in [`docs/ui-semantics-matrix.md`](./ui-semantics-matrix.md):
- **Engine-First, Asset-Driven, Hostless Forever**: Unidirectional hostless crate layering (the UI kernel, `fret-base`, and the workbench crates are independent of graphics, windowing, and game engine SDKs). There is no artificial crate-count cap or per-crate LOC ceiling — split out focused new crates freely whenever a subsystem justifies clean isolation and register its boundaries in `tools/check_boundaries.py`.
- **Safe & Compact**: `unsafe_code = "forbid"`, zero core proc-macros, `<= 5` built-in `.wgsl` files, zero legacy compatibility shims (pre-1.0), and compact SoA arenas (`authored_tree_heap <= 8.35 MB`).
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
- **`[NEXT]` Explicit Single-Surface Window & Multi-Viewport Contracts (`docs/contracts.md`, `fret-host`)**
  - Document and enforce that each OS window in `fret-host` presents one active `HostedSurface` (in-window splits belong to the retained `UiTree` or an external `dockspace` driving that root surface, while `fret-host` owns OS windows, tear-out floating windows, `NativePopup`, GPU device recovery, and AccessKit).
  - Document that one `UiTree` owns a single `LayoutState`; projecting the same HUD simultaneously into two differently sized viewports must use two `MountedBlueprint`/`UiTree` instances sharing a projected `DataStore`.
  - Document the `.fret` local-event contract: UI transitions contingent on host validation (e.g., closing a confirmation modal on save) must be driven by host-written `extern` paths rather than optimistic local `set`.
- **`[NEXT]` Optional `hot-reload` Feature on `fret-host`**
  - Gate `notify` behind a default-enabled `hot-reload` Cargo feature so embedding editors that already maintain their own file watcher avoid compiling duplicate `notify` major versions.
- **`[NEXT]` Zero-Upload Static UI Regression Gate on 3D Viewport Refresh**
  - Add an automated GPU test in `editor --headless` asserting that when the 3D scene texture redraws continuously while UI panels remain static, UI `instance_upload_bytes == 0` and `atlas_upload_bytes == 0`.
- **`[PLANNED]` Optional Tier-1 `fret-bevy` Bridge Crate & Adjacent `wgpu` Compatibility Policy**
  - Provide an optional `RenderNode` sharing Bevy's `RenderDevice`/`RenderQueue` and HDR/MSAA render targets with zero readback copies, `AssetServer` integration for `.fret` hot-reload, and an automatic `bevy_reflect -> UiReflect` adapter, keeping `fret-core` / `fret-data` / `fret-base` / `fret-wgpu` strictly engine-agnostic.
  - Post-1.0 adjacent-version `wgpu` support policy (`fret-wgpu` maintaining clean maintenance branches or feature-gated tracking across the latest two upstream `wgpu` minor series) so downstream 3D engines can adopt Fret without lockstep graphics upgrades.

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
- **`[PLANNED]` Multi-Monitor HiDPI & Floating Workspace Polish**
  - Cross-monitor mixed-DPI titlebar drag & tear-out stress verification on macOS/Windows/Wayland, plus persistent workspace layout migrations.

---

## Track 3 — Game Runtime & In-World 3D HUD Production Polish

Addressing the real-world "last 10%" runtime gaps highlighted by Unity UI Toolkit, NoesisGUI, and RmlUi production teams, anchored by an extreme stylized showcase:

- **`[DONE]` Extreme Stylized Game UI Stress-Test Showcase (`phantom_hud`, P5R-Inspired Original Art)**
  - Runnable, 100% original-IP stylized RPG battle & pause HUD showcase over a live 3D arena (`wgpu` zero-copy embed) exercising angled/sheared command menus (`skew-x` / `skew-y` on `Affine2d`), animated halftone & jagged slash shaders (`material-param.*`), per-glyph rotated/inverted typography with hard shadows, polygon/Vello Cut-in masking, spring choreography with `UiCue` audio hooks, and controller-first navigation.
- **`[PLANNED]` Crisp `WorldSpace3D` MSDF Text & Text Rendering Refinements**
  - Evaluate optional multi-channel signed distance field (MSDF) glyph atlas tier for continuous perspective zoom on diegetic `WorldSpace3D` panels without re-rasterizing bitmap glyphs on camera dolly.
  - Empirical Windows 100% DPI (1x) grayscale stem-darkening / contrast gamma calibration against DirectWrite / ClearType baselines for crisp small UI text on non-HiDPI desktop monitors.
  - Track upstream `parley` vertical-writing (`writing-mode: vertical-rl`) support for CJK diegetic banners and visual-novel layouts without forking text shaping.
- **`[PLANNED]` Explicit Declarative Gamepad Navigation Rules**
  - Extend spatial navigation with explicit directional overrides (`nav-up`, `nav-down`, `nav-left`, `nav-right`, `nav-trap`) and customizable focus ring / highlight visuals for console & controller-first menus.
- **`[PLANNED]` Runtime HUD Interaction Primitives & Alpha-Threshold Passthrough**
  - First-class click-through transparent HUD containers (`pointer-events: none` / `ignore-self` default recipes) that never swallow 3D camera/combat input.
  - Built-in texture alpha-threshold `HitFilter` helper for irregular game buttons/cards so transparent edges automatically pass rays through to 3D scene picking.
  - Runtime tooltips and cross-container drag-and-drop patterns (inventory slots, skill hotbars, loadout grids) as standard `.fret` recipes.
- **`[PLANNED]` Pluggable `"protocol://"` Image URI Scheme Resolver & Shared Compressed Textures**
  - Inspired by battle-tested engine UI pipelines (`ejoy/ant` RmlUI): route declarative image URIs through pluggable scheme resolvers (`asset://` sharing the engine's BC7/ASTC compressed GPU textures zero-copy, `rt://` / `scene://` embedding live 3D offscreen renders directly into UI image slots, `ninepatch://`, and optional async `http://` for LiveOps remote banners).
- **`[PLANNED]` Inline Sprite Attachments in Rich Text**
  - Support inline icon/sprite attachments flowing inside `parley` wrapped text lines (e.g., mixed CJK/Latin RPG descriptions with embedded elemental/currency/gamepad prompt icons).
- **`[PLANNED]` Verifiable Incremental Asset Bundles**
  - Lightweight, checksummed runtime bundle format packaging `.fret` blueprints, Fluent `.ftl` localization tables, and 9-slice sprite atlases for lean initial downloads and live-ops hot updates.
- **`[EXPLORATORY]` Optional Scripting Bridge Crate (`fret-lua` / `fret-rhai`) & Curved Mesh HUD Projection**
  - Optional external crate sitting cleanly outside `DataStore` + `UiAction` for complex LiveOps client-side UI logic (inventory sorting/filtering, combat formula formatting) without bloating core `.fret` expressions.
  - Curved mesh UV projection seam for helmet/VR/racing diegetic HUDs alongside existing planar `WorldSpace3D`.
- **`[EXPLORATORY]` 2D Skeletal Motion & Rich Haptic/Audio Feedback**
  - Clean offscreen/texture seam for embedding pure-Rust 2D skeletal animations (e.g., Spine2D) inside UI hierarchies, paired with richer `UiCue` routing to engine audio & gamepad haptics.

---

## Track 4 — Expressive Graphics, Materials & Motion

Expanding visual expressiveness while strictly keeping core built-in shaders `<= 5` `.wgsl` files:

- **`[PLANNED]` Native `.wesl` Custom Material Authoring**
  - Support modular `.wesl` shader composition (`import`, `@if`) for caller-registered `MaterialId` pipelines (outer glow, soft masking, stylized borders, frosted glass, scanlines, health-bar trails) with smooth animation interpolation of custom `material-param.*` uniforms.
- **`[PLANNED]` Vector Backend Evolution (`vello_gpu` Sparse Strips / `vello_cpu` / `velato`)**
  - Align `--features vello` with Linebender's Sparse Strips `vello_gpu` (fragment-based, WebGL2 & low-end GPU friendly) and `vello_cpu` deterministic software fallback for CI, plus evaluate `velato` (Lottie playback) and `glifo` (color emoji / unified glyph extraction).
- **`[EXPLORATORY]` Declarative Animation State Machine**
  - Rive-inspired data-driven `state-machine` layer in `.fret` compiled to zero-alloc static tables: blend continuous analog inputs (stick deflection, charge progress, drag damping) across states on top of existing transitions, springs, and keyframes.

---

## Track 5 — Tooling, Verification & AI-Native Closed Loop

Distilled from LoopUI, `egui_kittest`, Slint Live-Preview, and W3C DTCG 2025.10:

- **`[PLANNED]` Agent-First Offscreen Driver & Layout Diagnostics (`fret drive` / `.fret-test`)**
  - Single CLI and scriptable scenario interface over `kits/fret-test` with zero runtime overhead in core.
  - Structured input-routing telemetry (`blockedBy`, `moved_target`, `clipped_target`) and motion settlement reports (`settled`, `reasons`).
  - `UiSnapshot` layout diagnostics (`zeroSize`, `overflow`, `truncated`, `clipped`), on-demand schema lookup (`fret docs <symbol>`), deterministic work-count `perf` budgets (re-layouts, Parley reshapes, atlas rasterizations), and reverse property-effectiveness contract tests in `schema.rs`.
- **`[PLANNED]` Semantic `fret-lsp` & Editor Extensions (VS Code / Zed)**
  - Language server backed directly by `fret check` / `fret-data`: Design Token & component completion, invalid class/token/binding diagnostics, go-to-definition, and live side-pane preview.
- **`[PLANNED]` DevTools Live Data Mocking & `PatchOp` Writeback**
  - Add a mock `DataStore` editor to the F12 DevTools panel for testing long strings, RTL mirroring, and error states during a live session. Offer optional `PatchOp` writeback to `.fret` files.
- **`[PLANNED]` `fret-mcp` AI-Native UI Verification Loop**
  - Expose `.fret` schema, DTCG tokens, registry recipes, and live `PatchOp` sandboxing over MCP so coding agents iterate in a verified loop: `PatchOp` -> `fret check` -> `AccessKit` semantic assertion -> offscreen visual screenshot check.
- **`[IN PROGRESS]` `fret add <recipe>` Open Registry Distribution, Embedded Studio Flywheel & WebGPU Playground**
  - Hostless `wgpu` embeddability + zero-compile `.fret` hot-reload + transactional `PatchOp` / CLI / Skills / MCP AI loop + open `fret add` registries (official `@fret-ui/{app,studio,icons}` plus third-party local/Git/HTTPS registries in both source-copy and package-import modes) form Fret's core adoption flywheel across 3D game HUDs, custom engine editors, and lightweight companion apps.
  - Zero-install `play.fret` WebGPU interactive playground and reproducible cross-framework benchmark harness (`Fret` vs `egui` with/without AccessKit vs `bevy_ui`).

---

## Track 6 — Ecosystem Stability & Adjacent GPU Verticals

- **`[PLANNED]` Public Line-by-Line Core Audit Sign-Off**
  - Complete human line-by-line audit across all core crates (zero `unsafe`) and retire legacy crate naming on crates.io.
- **`[PLANNED]` Grammar, ABI & Core API Freeze**
  - Stabilize `.fret` KDL v2 syntax, `DrawList` POD ABI, and core crate APIs for long-term compatibility.
- **`[EXPLORATORY]` Adjacent Hostless GPU Verticals**
  - Audio plugin UIs (`nih-plug` / `baseview` alternative with rock-solid HiDPI & drag handling), CAD / robotics / scientific 3D visualization workbenches, and evaluating Linebender `subduction` OS compositor integration.
