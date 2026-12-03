# ADR-0008: Theming, Color Algebra, Hostless i18n, Sans-IO Assets, Motion & Sandboxed `PatchOp`

- **Status**: Accepted
- **Date**: 2026-11-28
- **References**: `repo-ref/RmlUi/`, `repo-ref/bevy_cobweb_ui/`, `repo-ref/fluent-rs/`, `repo-ref/floem/`, `repo-ref/slint/`, `repo-ref/json-render/`, `repo-ref/vercel-ui/`, `https://www.w3.org/TR/css-color-4/`

## Context

Games, desktop applications, and GPU tools require runtime theme switching (Dark/Light/High-Contrast/HUD skins), predictable color manipulation under linear-light GPU compositing, multi-language and RTL localization, sans-IO asset loading across dev hot-reload / `.pak` VFS / WebAssembly `fetch`, accessible motion, and safe sandboxing of untrusted UI patches — all without pulling IO runtimes, `fluent-rs`, or scripting VMs into core crates.

## Decision

### 1. Composable Runtime Theme Stack (`PathOrigin::Token`)
- `.fret` declares base `tokens { ... }`, named `theme "<name>" { ... }` layers, and inline token blocks in templates.
- Each mount's ordered stack starts with the presenting surface's effective palette and optional high-contrast layer, followed by caller-supplied layers. Orthogonal density layers supply metric tokens independently of color palettes.
- Resolved tokens write into `DataStore` under `PathOrigin::Token` (excluded from host Undo drains), dirtying only subscribed nodes (`PAINT` for colors, `LAYOUT` for lengths) and triggering active transitions automatically.
- Subtree tokens belong to a mount on one presenting surface and a stable lexical instance within it. Lookup walks inline scopes outward, then named subtree layers, the mount stack, and package defaults. Projected slots keep the caller scope. A layer inherits the theme of its unique active opener in the same authored body, found by a literal `#id` anchor or a binding that resolves to one. Changes to a bound anchor re-resolve the opener and its theme.

### 2. Perceptual Linear-Safe Color Algebra
- Expression color inputs and outputs use straight linear RGBA `Color` ([ADR-0004](./0004-drawlist-and-lean-wgpu-pipeline.md)).
- **`alpha(color, factor)` vs `with_alpha(color, abs)`**: `alpha` scales existing opacity multiplicatively (`color.a * clamp(factor, 0.0, 1.0)`); `with_alpha` assigns absolute opacity (`clamp(abs, 0.0, 1.0)`). Non-finite factors/alphas reject cleanly without producing NaN/Inf channels.
- **Premultiplied OKLab `mix(a, b, t)`**: Clamp `t` to `[0.0, 1.0]`, convert endpoints to OKLab, premultiply `(L, a, b)` by each endpoint's alpha, linearly interpolate premultiplied components and alpha, unpremultiply when resulting alpha `> 0.0` (yielding canonical zero-alpha transparent when alpha `== 0.0`), and convert back to linear RGB (preserving valid SDR/HDR linear channels cleanly). Example: mixing transparent red and opaque blue at `t = 0.5` yields half-transparent blue with zero red fringe.
- **OKLCH lightness transforms (`lighten(color, delta)` / `darken(color, delta)`)**: Adjust OKLCH perceptual lightness `L` by normalized delta in `[0.0, 1.0]` while preserving hue and alpha and clamping gamut cleanly back to linear RGB.

### 3. Zero-Dependency Hostless `Localizer` (`fret-data::i18n`)
- `fret-data` defines a minimal `Localizer` trait (`revision`, BCP-47 `locale`, `direction`, `format(&L10nRequest<'_>, &mut String) -> bool`) with zero external i18n crate dependencies, compatible with both simple lookup maps and `fluent-rs` (`kits/fret-fluent`).
- Localization expressions subscribe statically to `$locale.rev` (`PathId::LOCALE_REV`) and argument `PathId`s, relocalizing only subscribed text nodes on locale changes.

### 4. Paint-Only Motion, Pure-Data `Curve` & `reduced_motion`
- Visual-only `NodeStyle::opacity` and sparse `Transform2d` mark only `DirtyFlags::PAINT` (+ `HIT` for transforms) with zero `taffy` relayout during animations.
- Animations use a pure-data `Curve` enum (`Linear | CubicBezier | Spring { response, damping } | Steps`) shared across state `transition`s, timeline `keyframes`, and typed `CustomMaterial` payload channels (`material-param.*`). Physical springs (`SpringState::advance`) integrate in real caller-supplied seconds and preserve velocity across retargets.
- Exiting branches and layers remain paintable while retiring input and accessibility immediately.
- When `UiTree::reduced_motion` is true (mirrored to `$env.reduced-motion`), non-essential transitions, springs, and finite timelines settle at their target in the same tick according to fill mode (skipping elapsed markers); looping non-essential timelines hold at `t = 0.0`; `essential=#true` timelines retain their clock.

### 5. Sans-IO `AssetProvider`, Package Imports & Host-Resolved Resource URIs
- Core crates never call `std::fs`, `notify`, `tokio`, or `wasm-bindgen`.
- **Two distinct URI boundaries**:
  1. **Module imports (`import`, `.fret` assets)**: Resolve relative `AssetRef`s into canonical, portable package paths (`@org/pkg/rel-path` or logical relative paths, rejecting `:` and traversal outside the package root) bounded by import depth, file count, and alias limits.
  2. **Resource properties (`texture`, `material`, etc.)**: Support both canonical package paths and pluggable `protocol://` resource URIs (such as `asset://`, `rt://`, `ninepatch://`, `atlas://`, `http://`) normalized and resolved by host-registered providers.
- **Authorization & async lifecycle**: `SandboxPolicy` authorizes module packages and resource URI schemes independently (fail-closed by default). Providers return `AssetStatus::{Ready { bytes, rev }, Pending, NotFound, Error(SmolStr)}` using zero-copy `AssetBytes::{Static, Shared}` (unifying dev hot-reload, single-binary `BuiltinAssetProvider`, engine `.pak` VFS, and WebAssembly async `fetch`). Pending or errored textures render deterministic fallbacks without crashing frames; stale completions arriving after node unmount or revision change are discarded.
- The optional `atlas` feature provides offline `ResourceMap` serialization storing page indices, trim, rotation, and 9-slice metadata without device-specific texture handles.

### 6. Sandboxed Extensibility (`MountId`, `SandboxPolicy`, Shadow `BlueprintDraft` Rollback)
- Untrusted mounts bind under a `MountId` with mandatory namespace prefixes, enforced `SandboxLimits`, and `SandboxPolicy` (`allowed_tags` denying `Viewport`, `RenderSlot`, and `Custom` by default; explicit `readable_host_paths` / `writable_host_paths` allowlists; `PathPrivacy::Secret` redaction; explicit `allowed_actions` and URI scheme allowlists).
- Streaming `PatchOp` batches apply to a lightweight per-mount `BlueprintDraft` shadow AST and run `validate_draft(&draft, &policy)`. Failures roll back atomically with zero `UiTree` mutation and return structured `Vec<ValidationIssue>`; valid batches commit through the single `patch_blueprint` reconciler.

## Consequences

- `fret-core` and `fret-data` remain 100% hostless, synchronous, and WASM-clean while providing linear-safe color math, runtime theming, i18n/RTL, pluggable sans-IO resource loading, and sandboxed live patching.
- Observability and snapshot APIs are governed by [ADR-0009](./0009-extension-boundaries-testing-macros-and-ecosystem.md).
