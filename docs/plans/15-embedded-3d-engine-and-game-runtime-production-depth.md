# Plan 15: Embedded 3D Engine & Game Runtime Production Depth

- **Priority**: P1. Builds on Plan 14 (`fret-canvas`, HUD wireframe recipes, and vertical suites).
- **Status**: Planned ([execution index](README.md#plan-index-by-priority))
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-runtime.md), [ADR-0009](../adr/0009-asset-resolution.md), [ADR-0016](../adr/0016-retained-text-editing.md), [ADR-0018](../adr/0018-unified-input-routing.md), [ADR-0022](../adr/0022-caller-owned-gpu-pass.md), [ADR-0023](../adr/0023-measured-cache-admission.md)
- **Crates & Paths**: `crates/fret-render`, `crates/fret-core`, `crates/fret-data`, `crates/fret-wgpu`, `crates/fret-cpu`, `crates/fret-host/examples/`, `docs/engine-integration.md`, `tools/check_boundaries.py`

---

## Goal

Harden Fret's **hostless 3D engine embedding** and **game HUD runtime** from working showcase quality to strict production budgets: zero-upload static UI on 3D redraws, multi-surface shared-device embedding, HDR/WCG rendering with Karis-weighted glare suppression, hybrid `EDT-SDF` `Texture2DArray` glyph atlasing, `SandboxRenderQuota` GPU DoS isolation, crisp `WorldSpace3D` text and `OverlayHostScope` containment, `parley::InlineBox` dynamic sprites, modular WGSL/WESL shaders, and a 3+1 orthogonal procedural stress-test suite.

---

## 1. Execution Tracks

### Track `15a` — Zero-Upload 3D Gate, HDR/WCG, Hybrid `EDT-SDF` Atlas, VRAM/TBDR & `SandboxRenderQuota`
- **Zero-upload static UI regression gate & ADR-0023 measured prepass layer cache**: Warm `editor --headless`, redraw only the 3D scene texture, and assert changed scene pixels with strictly `0` UI re-extraction, `0` `instance_upload_bytes`, and `0` `atlas_upload_bytes`, while recording actual layer/filter pass counts and resident bytes; then exercise resize and external `TextureView` replacement to prove fresh scene output. Admit a narrow prepass layer cache under [ADR-0023](../adr/0023-measured-cache-admission.md) **only if** measured prepass redraw proves a bottleneck — scoped strictly to a single `UiPassState`, whole-prepare cache hit, and a single top-level `SrcOver` built-in quad layer with Vello-style submit confirmation (ensuring discarded command encoders retry cleanly) while leaving backdrop/scene/dynamic-texture/custom-material paths uncached and rejecting generic retained paint chunks.
- **Multi-surface / multi-viewport shared-device fixture**: Exercise the [tree and surface contract](../contracts.md#tree-and-surface-ownership) with one shared host `DataStore` and one shared `wgpu::Device`/`Queue` driving: (a) the same HUD at two interactive resolutions, (b) a 3D Studio viewport, and (c) an independent App surface — verifying isolated focus/input/clip state and rejected-save modal persistence until host `extern` writeback.
- **HDR / WCG rendering & glare-safe `backdrop-blur`**: Support `Rgba16Float` / Windows `scRGB` / macOS EDR targets driven by injected `sdr_white_scale` and `hdr_headroom` (`SurfaceMapping`), Karis-weighted luminance suppression on `backdrop-blur` (preventing linear glare sources from exploding frost panels to solid white), and soft-shoulder gamut convergence across SDR/HDR switches.
- **Hybrid `EDT-SDF` `Texture2DArray` glyph atlas & clip parity**: Route rotated, scaled, and `WorldSpace3D` glyphs to a `Texture2DArray` EDT-SDF tier while preserving crisp subpixel bitmap rendering for upright small UI text; lock zero-seam rounded-clip AA and 1:1 CPU/GPU offscreen parity.
- **Offscreen VRAM, tile bandwidth & `SandboxRenderQuota` GPU DoS defense**: Extend `FrameStats` with `backdrop_copy_bytes`, `peak_offscreen_attachment_bytes`, and `filter_pass_count`; enforce per-mount `SandboxRenderQuota` (pixel-flux cap, max offscreen/blur pass count, and isolated glyph-atlas eviction quota so untrusted Mods cannot starve host glyphs or tank frame rate); add a rapid rare-CJK and Emoji scroll stress test verifying bounded glyph-atlas eviction telemetry, frame-time budget adherence, and zero missing-glyph flicker during atlas compaction/rebuild.

### Track `15b` — Game HUD Runtime Polish (`parley::InlineBox`, `OverlayHostScope`, Depth Occlusion & LiveOps)
- **`parley::InlineBox` + `U+FFFC` dynamic inline sprites & structured `RichSpan` glossary links (never PUA icon fonts or HTML parsing)**: Model dynamic button prompts as immutable `RichToken` slots driving parallel layout (`U+FFFC` + `InlineBoxKind::InFlow`) and clean localized semantic text (zero `U+FFFC` leakage to AccessKit); dual render gamepad atlas sprites (+ optional `HoldAction` arc) and procedural `SdfQuad` keycap pills for rebound keys; apply optical cap-height baseline alignment (`baseline = 0.5 * (icon_h + font_cap_height)`), `U+2060` Word Joiner anti-break around combos, `MirrorPolicy::Directional`-only RTL flipping, and zero-relayout UV hot-swap for same-dimension gamepad switches (Xbox <-> PS5). Pair with a typed `RichSpan` projection over `parley` styled runs (colored keywords/numbers, underlines, and shaped glyph hit-rects) enabling interactive hover/focus nested glossary tooltips inside dialogue, skill descriptions, and quest logs without an HTML/CSS text parser.
- **`OverlayHostScope` & host-fed `WorldSpace3D` depth occlusion**: Keep popups/menus spawned inside `WorldSpace3D` diegetic surfaces strictly contained within their local 3D surface bounds rather than escaping to the 2D screen root; reuse `WorldPointerRouter`'s existing `scene_distance` comparison (do not build a second depth comparison path — audited in Plan `18c`) to project `[data-occluded]` and verify overlay containment accurately.
- **Alpha-threshold click-through helper**: Ship a reusable `AlphaHitMask` / `HitFilter` host helper & test fixture proving irregular/non-rectangular HUD artwork passes transparent edge clicks/rays cleanly through to the underlying 3D scene.
- **Resource producers & incremental LiveOps bundles**: Provide production reference producers for `asset://` compressed textures, `rt://`/`scene://` render targets, `ninepatch://`, and optional async decode placeholders, plus verifiable incremental hashed-manifest patching for `.fret`, Fluent messages, and sprite atlases.

### Track `15c` — Modular WGSL/WESL Shaders & 3+1 Orthogonal Procedural Stress-Test Suite
- **Modular WGSL / build-time WESL shaders**: Support modular `.wgsl` / `.wesl` shader composition (`import`, `@if`) both for caller-registered `MaterialId` seams and cleanly modularized built-in shaders registered in `BUILTIN_WGSL_MANIFEST` (responsibility-driven modularity, zero arbitrary 5-shader cap); verify smooth animation interpolation of custom `material-param.*` uniforms across glow, radial cooldown sweep, frosted glass, scanlines, and animated HUD trails.
- **3+1 Orthogonal Procedural Stress-Test Suite** (pure procedural 3D/2D geometry, zero heavy art assets, excluded from published core crate tarballs, with deterministic headless CI gates):
  1. **`phantom-stage`** (non-orthogonal SDF polygon flood, `RenderSlot` 3D sandwich + WESL halftone transition, rotated `EDT-SDF` + `InlineBox` glyphs, 10,000-frame 40ms stateful interruption fuzzer: `0` invariant failures, `0` steady-state heap allocs).
  2. **`helios-breach`** (`WorldSpace3D` diegetic panels with local `OverlayHostScope` + depth `t` occlusion, `25.0` linear glare Karis `backdrop-blur` + SDR/HDR toggle, 64 moving targets + 128 `DamageNumberPool` slots at 120Hz: `0` Taffy relayouts/frame, `< 0.35ms` CPU).
  3. **`citadel-stash`** (`WxH` `InventoryGrid` + edge-flip `CompareTooltip` + 20-unit raid frames with `24` auras each + `LootTicker` + 100k-row 60Hz `ChatOverlay`/combat log consuming the single shared [Plan 16b](16-deterministic-driver-pro-input-and-cross-platform-benchmarks.md#track-16b--pro-input-shortcut-catalog-keyed-table-scroll-anchors--100k-row-desktop-a11y-anti-freeze) viewport-windowed AccessKit scheduler & fixture: `< 0.5ms` a11y sync peak measured with explicit host/build-mode/window receipts).
  4. **`pie-chaos-bench`** (`@fret-ui/studio` with `kits/fret-dockspace` + `FocusOnPointer::KeepPrior` hosting live `helios-breach` HUD inside one `UiTree` alongside 4 simultaneous adversarial Mods: Fill-Rate Bomb, Modal Hijacker, Atlas Poisoner, `Secret` Side-Channel — `120Hz` locked, `0` host glyph evictions, `0.00px` secret layout leakage).

---

## 2. Mandatory Acceptance Criteria

- Warmed 3D-only scene refresh asserts `0` UI re-extraction, `0` `instance_upload_bytes`, and `0` `atlas_upload_bytes` on real GPU hardware.
- Multi-surface shared-device fixture passes with simultaneous HUD (2 sizes) + Studio viewport + App surface sharing one `DataStore` and `wgpu::Device`.
- HDR Karis glare suppression, hybrid `EDT-SDF` rotated/3D text legibility, `FrameStats` VRAM/pass counters, and `SandboxRenderQuota` enforcement pass automated GPU and visual golden verification.
- `parley::InlineBox` dynamic prompts and `RichSpan` glossary spans pass mixed CJK/Latin wrap, `U+2060` anti-break, shaped hit-rect hover/nested tooltip, zero-AccessKit-`U+FFFC`, and zero-relayout gamepad swap tests; `OverlayHostScope`, `t_scene` depth occlusion, and `AlphaHitMask` click-through pass deterministic ray/hit tests.
- All 4 procedural stress-test benches (`phantom-stage`, `helios-breach`, `citadel-stash`, `pie-chaos-bench`) pass their CI invariant, zero-relayout, allocation, and sandbox gates without bloating published core crate tarballs.
- All [shared plan checks](README.md#shared-non-negotiable-invariants-every-plan) pass 100%.
