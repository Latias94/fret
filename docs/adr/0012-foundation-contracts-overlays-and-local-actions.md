# ADR-0012: Instance Identity, Single-Writer Bindings, Staged Atomic Actions & Surface Coordinate Mapping

- **Status**: Accepted
- **Date**: 2026-12-01
- **References**: [`docs/contracts.md`](../contracts.md), [`docs/design-system.md`](../design-system.md), [`docs/engine-integration.md`](../engine-integration.md)

## Context

Complex multi-panel applications and 3D editors rely on predictable property ownership, unambiguous vector-channel writes, stable per-instance local state across hot-reloads, atomic event-handler execution, consistent surface coordinate scaling, and strict secret-field privacy. These contracts must be defined centrally so templates, hostless controllers, and host engines share one unambiguous source of truth.

## Decision

### 1. Single-Winner Property Precedence & Vector Channels
- **Single-winner precedence**: The last effective declaration for a canonical property owns its display value, reactive subscription, write target, and commit policy. Caller `...rest` forwards override inner template defaults; a literal or one-way winner revokes any inner write target.
- **Unified vector-channel grammar**: Read expressions, `bind:`, `set`, manifests, and handle codegen share `(base_path, Option<channel>)`:
  - An explicitly declared flat key always wins;
  - `.x`/`.y`/`.z`/`.w` on a declared vector path and `path[0]` unambiguously select a component channel;
  - Permissions, `read-only`, and type checks validate the base path;
  - Active drags and cancellations merge only the target channel onto the latest parent vector value so concurrent host updates to sibling axes are preserved.

### 2. Hierarchical Instance Local `state`
- Template-instance local `state` resolves against `(live_parent_instance, stable_authored_use_or_slot_id, full_typed_row_key_chain, local_decl)` — never unstable source byte offsets or flat `(mount, call_site, row_key)` keys.
- Compatible declarations preserve values across in-place reloads; incompatible type changes reset cleanly; destroyed instances retire their local paths, subscriptions, and handlers.

### 3. Staged Atomic `set` / `emit` Action Blocks
- Bounded pure-KDL `set` / `emit` handlers compile into static expressions bounded by `SandboxLimits::max_event_ops` (zero scripting VM).
- Each handler evaluates in source order against staged writes and validates the entire block — including `SandboxPolicy` checks on resolved forwarded host paths — before publishing any local revision or emitting host actions.
- Reading a `PathOrigin::Host` path written earlier in the same handler block is rejected/warned because host writes commit asynchronously.
- Every host edit carries originating `(SeatId, SurfaceOrigin, TransactionId)` with one `Begin`, cumulative `Live` values, and one terminal `Commit` or `Cancel`, allowing multi-field handlers to coalesce into a single host Undo transaction.

### 4. File-Scoped Styles, Package Roots & Design-to-Code Schema Governance
- `style` declarations default to file-private lexical scope, with explicit `export style` / `export template` for cross-file sharing.
- Templates support optional static `param` / `state` type annotations.
- Module loading, `SandboxPolicy`, static validation (`fret check`), and manifest codegen share one canonical package-root table (rejecting overlapping package roots) and one shared tag/prop/part descriptor table, retaining revisioned `(URI, revision) -> source + line-offset` diagnostics for error reporting.

### 5. Surface Coordinate Mapping, `UiScalePolicy` & Four-Mode Root Sizing
- Each presented surface supplies a logical extent, physical content rectangle, safe insets, and an invertible point mapping shared identically across layout, rendering, hit-testing, IME, accessibility, and overlays; world-space glyph raster density remains independent (`WorldSpace3D::raster_scale`).
- Hostless `UiScalePolicy` (`NativeDpi` / `MatchReference` / `ContainAspect` + optional integer snapping; separating `$env.dpi` from `$env.scale`) computes the physical content rectangle; presses in letterbox margins pass through to the 3D scene.
- Root layouts support four explicit sizing modes:
  1. `Surface`: definite presented viewport extent (`100%` resolves directly);
  2. `Pane`: parent content box along definite axes;
  3. `IntrinsicCrossFill`: `100%` cross-axis × `Auto` main-axis (virtual rows);
  4. `Intrinsic { max: Option<[f32; 2]> }`: content-measured up to workspace cap (popups publish actual client extent in `$env`).
- `$env` (`vw`, `vh`, `bp`, `safe-area`, `dpi`, `scale`, effective `color-scheme`, `high-contrast`) is scoped per `(tree, presenting_surface)` inside shared `DataStore` with pre-interned cached `PathId`s.

### 6. Dual Privacy Contract for Secret Inputs
- Visual `secret` masking is strictly separate from `PathPrivacy::Secret`.
- Secret drafts stay inside the retained core text editor and are readable only by the trusted host at submit time; templates emit plaintext-free submit intents with zero plaintext written to `UiAction` queues, public `DataStore` paths, runtime inspectors, AccessKit, or the system clipboard.

## Consequences

- Template authors and host engines rely on deterministic single-writer bindings, atomic local action validation, stable instance state across hot-reloads, unified surface coordinate math, and leak-free secret input handling.
