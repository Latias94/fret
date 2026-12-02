# ADR-0012: Pre-`v0.2.0` Foundation Contracts, Native Overlays, Atomic Local Actions & Large-Scale `.fret` Governance

- **Status**: Partially Superseded by [ADR-0013](./0013-modular-layering-skin-agnostic-contracts-and-portable-core.md) (fixed crate-count & primitive-count caps superseded; press-time ownership, `UiScalePolicy`, HUD glass, single-winner bindings, atomic local actions, file-scoped styles & AccessKit ID rotation remain active)
- **Date**: 2026-12-01
- **References**: [`docs/plan/v0.2.0-pre-release-ux-refactor.md`](../plan/v0.2.0-pre-release-ux-refactor.md), [`docs/contracts.md`](../contracts.md), [`docs/design-system.md`](../design-system.md), [`docs/engine-integration.md`](../engine-integration.md)

## Context

Prior to tagging `v0.2.0`, multi-perspective architecture, rendering, interaction, and ecosystem audits against mature non-HTML engine and studio UI systems (Unity UI Toolkit, NoesisGUI, RmlUi, Slint, Godot `Control`/Editor, Blender `RNA`/Inspector, Avalonia, Zed/GPUI, and Nara) exposed six foundational contract gaps that cannot be patched cosmetically after release without forcing a `v0.3.0` rewrite:

1. Ambiguous press-time input ownership across HUDs, 3D world-space panels, scene occluders, and modal overlays (including wheel leaks and non-atomic modal dismissal).
2. Missing surface coordinate mapping (`UiScalePolicy`), four-mode root sizing, and per-surface `$env` ownership.
3. Undefined screen-space HUD glass pass boundaries over 4×MSAA + depth 3D targets, straight-alpha texture fringing, and asymmetric rounded-border clipping drift.
4. Split-brain `bind:` / `...rest` precedence, flat-path vs vector-channel ambiguity, untagged host edit transactions, unstable flat instance-state keys, and global style class collisions in large multi-panel editors.
5. Stale AccessKit external IDs after virtual `NodePool` rebinding, unseparated `secret` masking vs `PathPrivacy::Secret`, and selection-coupled Inspector Undo history.
6. Remaining HTML/CSS-style naming drift and minor primitive friction (`Viewport` requiring a dummy texture for 2D canvases, `Dropdown` lacking `MenuBar` hover-switching).

Because `v0.2.0` is pre-release, this ADR freezes all permanent foundation contracts once before executing `F1`–`F6`, while preserving Fret's seven-crate hostless topology, `<= 5` built-in `.wgsl` files, `<= 12` widget primitives, `unsafe_code = "forbid"`, and zero-allocation steady-state budgets.

## Decision

### 1. Anti-HTML/CSS Firewall & Final Pre-`v0.2.0` Schema Cleanup

Fret uses Flex/Grid box geometry (`taffy`) for ergonomic 2D layout, never browser DOM/CSS semantics:

- **Single-node selector matching only**: Match predicates strictly on one node (single-node compound predicates such as `.app-button[variant='outline']:hover` remain valid and `O(1)`). Ancestor, descendant, child, and sibling traversal combinators (` `, `>`, `+`, `~`, cross-node `::part()` chains) are forbidden; widget primitives mirror focus/state directly onto child parts.
- **Explicit tokens over CSS cascade**: Nodes resolve explicit tokens/props rather than CSS ancestor `color`/`font-*` inheritance.
- **Native engine/studio schema names** (breaking cleanup before `v0.2.0`):
  - Unify `pointer-events="block"` + `input-shield` into one Godot-style `pointer-filter` (`pass | stop | ignore-self | ignore-tree`).
  - Replace CSS `overflow-x`/`overflow-y` scroll+clip conflation with `clip-children` plus `<scroll_view scroll-axis="vertical|horizontal|both">` (default `vertical`).
  - Rename `object-fit` -> `fit`; rename `isolation="isolate"` -> `isolate-layer`; use `(x)1.4` / `"1.4x"` line-height multipliers (bare numbers remain logical `px`); remove dead `border-*-radius` aliases; normalize accessibility attributes.
  - Retain `align-self: baseline` and complete Parley first-line baseline integration with Taffy for mixed-font Studio rows.

### 2. Press-Time Input Ownership, 3D Capture & Atomic Modal Dismissal

- **Fresh-press arbitration**: *"Resolve a fresh press against the HUD, eligible 3D panel hits and the nearest scene occluder. Retain its owner through release or cancellation."*
- Passive HUD nodes keep existing passthrough (`right`/`middle` click and wheel pass through unless opted in via `pointer-filter`).
- Active 3D panel captures project pointer rays onto the panel's **infinite plane** (allowing drag-out without losing capture) and follow a deterministic cancel path on parallel rays, window blur, browser `lostpointercapture`, or surface destruction.
- **Atomic modal dismissal**: *"A dismissal request has no closing side effects until accepted. The active modal consumes the initiating gesture through release."* Backdrop dismissal triggers **only** on primary press/tap (never wheel), even when a non-modal popover sits above the modal.
- Primary shortcut modifier (`Cmd` vs `Ctrl`) is host-supplied runtime configuration (never compile-time `target_os = "macos"`). `UiAction::Trigger` and host edits carry `(SeatId, SurfaceId, TransactionId)`.

### 3. Surface Coordinate Mapping, `UiScalePolicy` & Four-Mode Root Sizing

- **Coordinate contract**: *"Each presented surface supplies a logical extent, physical content rectangle, safe insets and an invertible point mapping. World glyph raster density is independent."*
- Hostless `UiScalePolicy` (`NativeDpi` / `MatchReference` / `ContainAspect` + integer snap; separate `$env.dpi` vs `$env.scale`) computes the physical content rectangle; presses inside letterbox bars pass through to the 3D scene.
- **Four explicit root sizing modes**:
  1. `Surface`: definite presented viewport extent (`width "100%"; height "100%"` resolves naturally).
  2. `Pane`: parent content box along definite axes (preserving explicit 1px slots).
  3. `IntrinsicCrossFill`: `100%` cross-axis × `Auto` main-axis (virtual list/tree rows).
  4. `Intrinsic { max: Option<[f32; 2]> }`: content-measured up to workspace cap (native popups; final `$env` publishes actual client rect).
- `$env` (`vw`, `vh`, `bp`, `safe-area`, `dpi`, `scale`, effective `color-scheme`, `high-contrast`) is scoped per `(tree, presenting_surface)` inside shared `DataStore` with pre-interned cached `PathId`s.

### 4. Screen-Space Glass Pass Boundary, Clip ABI & Premultiplied Textures

- **Screen-space HUD glass**: *"Screen-space HUD glass may consume the host's resolved 1× scene color after depth-tested world rendering. The host owns the pass boundary."* `prepare_root_backdrop` records against a 1× no-depth `PassTargetKey` while `BackdropPipelines::composite` targets the caller's 4×MSAA+depth pass. Perspective world-space panel glass is explicitly out of `v0.2.0` scope.
- Non-`SrcOver` isolated layers (e.g. `Multiply`) never seed parent backdrop pixels into their scratch target.
- Static filtered sprites premultiply in linear space at upload time (`sRGB decode -> linear premul -> sRGB encode`, registered as `AlphaMode::Premultiplied`); already-premultiplied engine `ExternalTexture`s stay zero-copy.
- Padding-box inner-radius clipping preserves `GpuClip == 112 B` and `DrawCmd <= 64 B` by keeping `bounds` finite, storing open-axis clip flags in `GpuClip.meta[1]` (`refs.y`) with CPU open-axis re-expansion, and packing elliptical border insets into `GpuClip.meta[2..4]`.
- Single-level LRU glyph atlas pages remain default (preserving `PADDING = 1`, dirty-region uploads, and `GlyphAtlasBudget`); oblique/distant 3D glyph sharpness uses derivative-gated clamped 4-tap RGSS in `glyph.wgsl` plus quantized `raster_scale` and `hint_mode` in the private atlas cache key.

### 5. Single-Winner Bindings, Vector Channels, Atomic Local Actions & Large-Scale `.fret` Governance

- **Single-winner precedence**: *"The last effective declaration for a canonical property owns its value, subscription, write target and commit policy."* Caller `...rest` forwards override inner defaults; literal or one-way winners revoke inner write targets.
- **Vector channels**: Read, `bind:`, `set`, manifest, and `fret-bindgen` share `(base_path, Option<channel>)`. Explicit declared flat keys win; `.x`/`.y`/`.z`/`.w` on declared Vecs and `path[0]` select channels; permissions/readonly/type check the base path; drag/cancel merges only the target axis onto the latest parent value.
- **Hierarchical instance local `state`**: Resolved against `(live_parent_instance, stable_authored_use_or_slot_id, full_typed_row_key_chain, local_decl)` (never unstable source offsets or flat `(mount, call_site, row_key)`). Compatible declarations migrate across reloads; destroyed instances retire paths, subscriptions, and handlers.
- **Atomic staged `set`/`emit` handlers**: *"Evaluate each bounded handler in source order against staged writes. Validate the entire block before publishing local changes or host actions. Carry originating `SeatId`, `SurfaceId`, and `TransactionId` through every host edit. A continuous edit has one `Begin`, cumulative `Live` values, and one terminal `Commit` or `Cancel`."* Bounded by `SandboxLimits::max_event_ops` with zero scripting VM.
- **Large-scale `.fret` governance & Design-to-Code interop (100+ panel editors)**:
  - Default `style` declarations to **file-private lexical scope** with explicit `export style` / `export template` visibility.
  - Support optional static `param`/`state` type annotations (`bool`, `int`, `float`, `string`, `color`, `action`, etc.).
  - Share one canonical package-root table (rejecting overlapping roots across `@org/pkg` and `@kit/path`) and one shared runtime/CLI tag+prop+part descriptor table across `fret-data`, `fret-bindgen`, and `fret check` CLI linting (including `--schema-json` export for downstream `fret-lsp` and `fret-mcp` workflows, plus W3C DTCG 2025.10 JSON <-> `.fret` `tokens` conversion).
  - Distribute `@fret-ui/app`, `@fret-ui/studio`, and unified `1.5px` `@fret-ui/icons` via zero-I/O `kits/fret-ui-assets` (`BuiltinAssetProvider`) using a bundle-ready versioned manifest format compatible with runtime DLC/remote UI asset bundles.
  - Allow `TransitionTrack`/`Spring`/`keyframes` to smoothly interpolate typed `CustomMaterial` payload channels (`material-param.*`) with zero allocation, and expose explicit `nav-trap` alongside `nav-up`/`down`/`left`/`right` for deterministic gamepad navigation.
  - Retain revisioned `(URI, revision) -> source + line-offset` diagnostics from `F2` onward.
  - Extend `L10nRequest` with `domain`, `context`, and `plural` count; support mount-scoped `.fret` `keymap`/`key-context` and a host-extensible Command Registry evaluated against pre-open surface, focus, and entity.

### 6. External Identity Rotation, Privacy Dual Contract, Document-Owned History & Primitive Enablers

- **AccessKit external ID rotation & zero-GPU idle flush**: Rebinding a recycled `NodePool` row from A to B revokes A's semantic mapping and publishes rotated external `AccessId`s for B and its recycled actionable children before publishing B. Host idle semantic updates run on a dedicated per-window coalesced path before swapchain image acquisition (`0` GPU submissions).
- **`PasswordInput` dual contract**: Visual `secret` masking is separate from `PathPrivacy::Secret`. Secret drafts are readable **only** by the trusted host at submit time; templates emit a plaintext-free submit intent with zero plaintext in action queues, Inspector, AccessKit, or clipboard.
- **Document-owned Studio state**: `EditHistory` (`label`, `version`/`saved_version`, `MergeMode`, `mark_unsaved`) belongs to the document and replays by captured target entity ID independently of current selection. Virtualized `TreeView` derives hierarchy, selection, AccessKit `level`/`position_in_set`/`set_size`, and drop-cycle checks from the model while pinning only active drag/focus/IME/rename rows. `WorkspaceLayout` persists versioned tabs/panes by stable string keys with cold-start monitor clamping; tab tear-out preserves active drafts and live CJK IME preedit.
- **Zero-growth primitive enablers (`<= 12` primitives intact)**:
  - `Primitive::Viewport` accepts `texture: Option<TextureId>` so it doubles cleanly as a 2D interactive canvas / `XYPad` hit-surface over `CustomMaterial` or child nodes (unlocking 2D HSV SV planes, 2D pads, NodeGraph pan/zoom, and timelines without a 13th primitive).
  - `Dropdown`/`Menu` supports trigger-group hover-switching for desktop `MenuBar`s; read-only `TextInput` supports drag-selection and clipboard copy.

## Consequences

- `F1`–`F6` execute strictly against these frozen contracts with zero contract inversions across phases.
- Core invariants remain unbroken: 7 core crates, `<= 5` `.wgsl` files, `<= 12` primitives, `unsafe_code = "forbid"`, zero core proc-macros, `DrawCmd <= 64 B`, `GpuClip == 112 B`, `QuadInstance <= 64 B`, `GlyphInstance <= 48 B`, `authored_tree_heap.rs <= 8.35 MB`, warmed `B1`/`B3` `0` allocs, `B1 <= 2` draws, `local_update_10k` release p95 `< 0.5 ms`, and 10k `TreeOutliner` GPU-completion p95 `<= 8.33 ms`.
- Deferred to post-`v0.2.0` external tooling/kits (`v0.3`–`v0.8`, strictly additive with zero breaking core rewrites): `bevy_fret` RenderNode + `bevy_reflect` bridge, `play.fret` zero-install WebGPU playground, `fret-lsp` (thin server over `fret check` frontend), `fret-mcp` (`PatchOp` sandbox + AccessKit + visual verification loop), native `.wesl` shader pipeline, Rive-inspired declarative `state-machine` animation layer, `kits/fret-canvas` (lightweight CPU-tessellated `CustomMaterial` 2D vector painter), and `vello_cpu` deterministic CI fallback / `velato` Lottie playback.
