# ADR-0008: Theming, Hostless i18n, Sans-IO Assets, Motion & Sandboxed `PatchOp`

- **Status**: Extended by [ADR-0013](./0013-modular-layering-skin-agnostic-contracts-and-portable-core.md) & [ADR-0014](./0014-declarative-cascade-color-algebra-rendering-and-scoped-context.md) (portable clock discipline & pluggable `protocol://` resource URIs)
- **Date**: 2026-11-28
- **References**: `repo-ref/RmlUi/`, `repo-ref/bevy_cobweb_ui/`, `repo-ref/fluent-rs/`, `repo-ref/floem/`, `repo-ref/slint/`, `repo-ref/json-render/`, `repo-ref/vercel-ui/`

## Context

Games and cross-platform GPU tools require runtime theme switching (Dark/Light/High-Contrast/faction HUDs), multi-language & RTL localization, unified asset loading across dev hot-reload / `.pak` VFS / WASM `fetch`, responsive juice/motion honoring reduced-motion accessibility, and safe hosting of untrusted UI from game mods, editor plugins, or AI streaming generators — all without bloating Fret's seven core crates with IO runtimes, `fluent-rs`, or a JS VM.

## Decision

### 1. Composable Runtime Theme Stack (`PathOrigin::Token`)
- `.fret` declares base `tokens { ... }`, named `theme "<name>" { ... }` layers and inline token blocks in templates.
- The mount's ordered stack begins with the presenting surface's palette and optional high-contrast layer. Explicit layers follow in caller-supplied order. Independent density layers supply metric tokens for a mount or a subtree.
- All resolved tokens write into `DataStore` under `PathOrigin::Token` (excluded from host Undo drains). Switching themes merges active layers in order, suppressing no-ops via `PartialEq`, dirtying only subscribed nodes (`PAINT` for colors, `LAYOUT` for lengths), and triggering active `TransitionTrack` cross-fades automatically.
- Subtree tokens belong to a mount on one presenting surface and a stable lexical instance within it. Inline expressions use the existing dependency graph. Lookup walks inline scopes outward, then named subtree layers, then the mount stack and package defaults. Projected slots keep the caller scope. An overlay with a literal `#id` anchor inherits the opener's logical scope within a prepared authored body, including across parent subtrees and declaration order. Opener paths are prepared during candidate expansion. [`.fret` language reference](../fret-language-spec.md#lexical-subtree-tokens)

### 2. Zero-Dependency Hostless `Localizer` (`fret-data::i18n`)
- `fret-data` defines a ~40-LOC `Localizer` trait with zero external i18n crate dependencies:
  - `revision(&self) -> u64`, `locale(&self) -> &str` (BCP-47), `direction(&self) -> Direction`,
  - `format(&self, req: &L10nRequest<'_>, out: &mut String) -> bool` (writes into a reusable scratch `String`, directly compatible with `fluent-rs` `FluentBundle::write_pattern` or a 20-LOC `FxHashMap` table).
- `CompiledExpr::Localize` subscribes statically to `$locale.rev` (`PathId::LOCALE_REV`) + argument `PathId`s. Swapping the active `Localizer` bumps `$locale.rev` and updates `UiTree::root_direction` / `root_locale`, causing standard `DataStore::flush` to relocalize ONLY subscribed text nodes in `O(localized_nodes)`.

### 3. Paint-Only Motion, Pure-Data `Curve` & `reduced_motion`
- `UiTree` stores visual-only `NodeStyle::opacity: f32` and sparse `SecondaryMap<NodeId, Transform2d>` (`translate`, `scale`, `rotation`, `origin`), marking only `DirtyFlags::PAINT` (+ `HIT` for transforms) — zero `taffy` relayout during animations.
- Animations use a pure-data `Curve` enum (`Linear | CubicBezier(f32, f32, f32, f32) | Spring { response, damping } | Steps(u16, bool)`) shared across state `transition`s (with per-edge duration overrides) and timeline `keyframes`.
- Sparse motion state keeps paint transitions and timeline players on participating nodes. A physical spring advances in real seconds and carries velocity across retargets. Finite timelines release their player on completion.
- Exiting branches and layers stay available for paint and retire input and accessibility immediately. FLIP layout transitions apply a paint-space transform to the solved destination.
- When `UiTree::reduced_motion` is true (mirrored to `$env.reduced-motion`), all transitions and springs settle at their target immediately. Finite non-essential timelines settle in the same tick according to their fill mode, including entrances and exits already in flight. They skip markers in the skipped interval. Looping `keyframes` hold at `t = 0.0`. Timelines marked `essential=#true` retain their clock.

### 4. Sans-IO `AssetProvider` & Canonical `AssetUri` (`fret-data`)
- Core crates NEVER call `std::fs`, `notify`, `tokio`, or `wasm-bindgen`.
- A document's `AssetRef` resolves relative to its declaring file, including parent segments that remain within the logical or package root. The provider only receives canonical, portable `AssetUri`s. Each canonical import is parsed once per load with bounded depth, files, and alias projections:
  - `AssetBytes::{Static(&'static [u8]), Shared(Arc<[u8]>)}` (zero-alloc for `include_bytes!`, zero-copy for mmap/`.pak`/WASM/`parley::fontique::Blob`).
  - `AssetStatus::{Ready { bytes, rev }, Pending, NotFound, Error(SmolStr)}`.
  - `AssetProvider` receives canonical URI strings for `fetch` and `revision` and releases unused assets with `release(&AssetUri)`.
  - `load_blueprint` reports ready and pending outcomes. Pending loads retain discovered dependencies for retry. Pending zero texture and material handles leave the node's fallback paint visible.
- One synchronous polling contract unifies:
  1. Dev-time `fret-host::hot_reload` (`notify` updates `rev` for `.fret`, transitive `import`s, `tex-packer` JSON, `.ttf`/`.otf`, and `.wgsl`);
  2. Release single-binary `EmbeddedAssets` (`include_bytes!`, also powering the self-hosted Visual Inspector) and engine `.pak` VFS;
  3. WASM/WebGPU async `fetch()` (returns `Pending` until Promise resolves and bumps `rev`, then mounts cleanly on the next frame).
- The `fret-data` `atlas` feature exposes `ResourceMap::from_tex_packer` and an offline builder.
  Sprite records reference a page index, store trim, rotation and slice metadata, and serialize
  without device identifiers. Callers decode page images and supply their own texture IDs.

### 5. Sandboxed Extensibility (`MountId`, `SandboxPolicy`, Shadow `BlueprintDraft` Rollback)
- Untrusted mounts (game mods, editor plugins, LLM streaming UI) bind under a `MountId` with a mandatory namespace prefix (`mod.<id>.*` / `ai.<id>.*`), enforced `SandboxLimits` (`max_nodes`, `max_depth`, `max_for_items`, `max_bindings`, `max_computed`, `max_expr_ops`, `max_string_bytes`, `max_patch_ops_per_batch`), and `SandboxPolicy`:
  - `allowed_tags` bitmask (denies `Viewport` and `Custom { material }` by default);
  - Explicit `readable_host_paths` / `writable_host_paths` allowlists (writes empty by default; `PathPrivacy::Secret` redacted and unreadable);
  - Explicit `allowed_actions` set with optional confirmation gate metadata.
- Streaming `PatchOp` batches (`UpsertNode`, `UpdateProps`, `RemoveNode`, `UpsertStyle`, `SetLocalState`, `SetComputed`) apply first onto a lightweight per-mount `BlueprintDraft` shadow AST and run `validate_draft(&draft, &policy)`. On failure, the draft rolls back atomically with zero `UiTree` mutation/cloning and returns structured `Vec<ValidationIssue>` (usable for LLM self-repair or mod error logs). On success, changes commit through the single `patch_blueprint` reconciler.

### 6. Unified Observability Spine (`SemanticsNode` + `UiSnapshot` + `UiObserver`)
- `UiTree` carries an opt-in `observer: Option<Box<dyn UiObserver>>` (zero overhead when `None`, safe under parallel tests) and `UiTree::snapshot(mode) -> UiSnapshot` (automatically redacting `SECRET` and filtering `DEBUG_OVERLAY` / `AGENT_HIDDEN`).
- One spine powers three consumers with zero duplication: `fret-a11y` (AccessKit), self-hosted Visual UI Inspector (`DEBUG_OVERLAY` + 4 `SdfQuad` box-model overlay + `PatchOp` edits), and headless semantic test / AI agent drivers.

## Consequences

- Keeps `fret-core` and `fret-data` 100% hostless, synchronous, WASM-clean, and within LOC budgets while delivering production theming, i18n/RTL, cross-platform VFS loading, and safe mod/plugin/AI UI sandboxing.
- Downstream ecosystem crates (`fret-bindgen`, `fret-derive`, `fret-fluent`, `fret-nodes`, `fret-curves`, `fret-mcp`) plug cleanly into these seams without expanding the seven core crates.
