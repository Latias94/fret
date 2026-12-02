# ADR-0014: Layered Single-Node Cascade, Perceptual Color Algebra, Single-Tree 2.5D/3D Rendering & Scoped Command Context

- **Status**: Accepted
- **Date**: 2026-12-02
- **Extends & Partially Supersedes**:
  - [ADR-0002](./0002-three-tier-state-and-reactive-bindings.md) (style cascade precedence & color algebra)
  - [ADR-0003](./0003-fret-kdl-grammar-and-hot-reload.md) (template composition & pooled virtualization)
  - [ADR-0004](./0004-drawlist-and-lean-wgpu-pipeline.md) (surface depth, 2.5D/3D interleaving & side-table streams)
  - [ADR-0005](./0005-incremental-layout-text-ime-and-a11y.md) (optical typography & 2.5D accessibility projection)
  - [ADR-0007](./0007-unified-input-focus-keymaps-and-dnd.md) (passive scroll passthrough, hostless input & scoped command context)
  - [ADR-0008](./0008-theming-i18n-assets-and-sandbox.md) (pluggable resource URIs)
  - [ADR-0011](./0011-design-system-ui-state-and-composability.md) (`PseudoState` bit width, sparse state attributes & composition)

## Context

Serving modern desktop applications, pro 3D/DCC editors, and stylized game HUDs on one retained SoA engine requires a set of enduring semantic laws that remain fast (`O(1)` matching, zero steady-frame allocations) while eliminating design-system friction, rendering edge cases, and multi-window command ambiguity.

## Decision

### 1. Layered Single-Node Cascade & O(1) Selector Firewall
- Style resolution uses standard `(layer, id, classes + attrs + pseudos, tag | part)` specificity with explicit `@layer` ordering and deterministic caller-class precedence, retiring the inverted state-priority MSB tie-breaker.
- Selectors support single-node `:not(...)`, widened `PseudoState` flags, and sparse runtime state attributes (`data-*`) while strictly upholding the **anti-combinator firewall** (zero ancestor, descendant, child, or sibling traversal during selector matching).

### 2. Perceptual Linear-Safe Color Algebra
- `alpha(color, factor)` is strictly multiplicative (`color.a * factor`); absolute alpha assignment uses explicit `with_alpha(color, abs)`.
- Color interpolation (`mix`) operates in premultiplied OKLab, accompanied by OKLCH lightness transforms (`lighten` / `darken`), keeping theme math predictable under linear-light GPU compositing.

### 3. Composable Templates & Persistent Pooled Virtualization
- Wrapper templates accumulate `class` declarations cleanly, support zero-wrapper `slot ... merge-props`, and share compile-time O(1) `provide`/`consume` context without ancestor DOM queries.
- Virtualized lists, trees, and grids bind through a persistent rebindable row pool that updates local `PathId` bindings in place instead of cloning/unmounting subtrees or copying hidden style prototypes.

### 4. Single-Tree 2.5D/3D Interleaving, Optical Typography & Zero-Alloc Streams
- Optical cap-height alignment (`text-box-trim`), calibrated monochrome glyph transfer, text shadow/stroke, post-shaping reveal (`visible_chars`), and data-driven text effects operate inside the single retained `GlyphRun` path.
- Surface depth (`BoxShadow[]`, `BackgroundClip`, multi-stop gradients, unrestricted offscreen/overlay `backdrop-blur`), 2.5D perspective transforms (keeping an affine 2D fast path and surface-projected accessibility bounds), analytical convex polygon clipping, subtree alpha masking (`DstIn`), 4×5 `ColorMatrix` filters, and single-tree 3D `RenderSlot` interleaving all remain within the `<= 5` built-in WGSL shader cap.
- Variable-length shadow and gradient stop data live in reusable `DrawList` side-tables so steady-frame extraction stays allocation-free.

### 5. Passive Scroll Passthrough, Hostless Input & Scoped Command Context
- **Passive scroll passthrough**: A passive hit-stop (`PointerFilter::Stop`) stops pointer activation without truncating wheel or trackpad scroll bubbling to enclosing scroll containers unless the node itself scrolls, handles wheel input, sets `overscroll-behavior: contain`, or explicitly stops scroll.
- **Hostless input ownership**: Text editing, clipboard edit intents, pointer-lock ownership, multi-modal touchpad/gamepad/spatial navigation, and 4-way `FocusMode` live in the hostless input layer rather than windowing shells.
- **Keyed scoped command context & dual focus/hover routing**:
  - Replace single untyped command-entity shadowing with **sparse keyed context slots** on nodes (for example `"document"`, `"target"`, `"pane"`, `"field"` — nearest ancestor wins per key) plus optional host-supplied fallback context layers for detached floating/utility windows.
  - Command availability returns a structured status capable of carrying a human-readable disabled reason for menus, tooltips, and command palettes.
  - Keymap bindings may opt into hover-then-focus routing (inactive during active text editing) for property/viewport shortcuts, while document/workspace ownership semantics remain strictly in the host application (never baking a document manager into core).

### 6. Pluggable `protocol://` Resource URIs
- Resource references support caller-registered URI schemes (`asset://`, `rt://`, etc.) with async loading/error/fallback states alongside sandboxed `@org/pkg` package paths, using tag-aware schema parsing.

## Consequences

- Theme authors gain predictable CSS-like cascade ordering, perceptual color math, and zero-wrapper composition without sacrificing O(1) single-node selector performance.
- Games and 3D editors get 2.5D/3D interleaving, optical typography, and multi-window scoped command routing (including pinned inspectors and detached floating windows) while keeping hostless core small and engine-neutral.
