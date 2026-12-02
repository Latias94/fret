# ADR-0011: Orthogonal UI State Model, Dual-Registry Coexistence & Single-Instance Visual Primitives

- **Status**: Accepted
- **Date**: 2026-11-30
- **Builds On**: [ADR-0002](./0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](./0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0004](./0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](./0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](./0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0010](./0010-performance-registries-and-non-goals.md)

## Context

Production desktop applications and pro 3D/DCC editors require two capabilities simultaneously without sacrificing Fret's hostless SoA architecture or high-framerate budgets:
1. **An orthogonal UI state model**: Real forms and editors cannot collapse hover, selection, keyboard focus, validity, editability, mixed multi-selection, and presence into one overloaded `active` flag, nor drop invalid user drafts or corrupt multi-object differences during drags.
2. **Same-window dual-registry coexistence**: Downstream tools must be able to compose and retheme **`fret-ui-app`** (comfortable desktop/tool UI) and **`fret-ui-studio`** (matte high-density DCC/editor UI) inside one `UiTree`, one `DataStore`, and one window while sharing effective per-surface light/dark/high-contrast/RTL preferences.

## Decision

### 1. Orthogonal 5-Dimension UI State & `PseudoState`
Extend Fret's state model ([ADR-0002](./0002-three-tier-state-and-reactive-bindings.md)) with five **strictly independent** interaction/visual state dimensions that never overwrite one another:

| Dimension | `PseudoState` Bits / Core State | Visual & Behavioral Rule |
| --- | --- | --- |
| **Pointer** | `HOVERED`, `ACTIVE` (pressed), `DRAG_OVER` | Pressed overrides hover; never erases `SELECTED` or `FOCUSED` |
| **Selection** | `SELECTED`, `CHECKED`, `INDETERMINATE` (Mixed) | Persistent data state; independent of keyboard focus (e.g., unfocused tree retains selection) |
| **Focus** | `FOCUSED`, `FOCUS_VISIBLE`, `FOCUS_WITHIN` | Focus and selection are expressed independently; focus ring decorations (`ring_width` + `ring_offset`) obey effective surface and ancestor clips |
| **Validity & Editability** | `INVALID`, `READ_ONLY`, `DISABLED` | `INVALID` shows error styling + inline message while preserving focus ring and user draft; `READ_ONLY` remains focusable & copyable |
| **Presence & Activity** | `OPEN`, `EXITING`, `STARTING`, `ENDING` | `EXITING` keeps nodes inert (`pointer-filter: ignore-tree`) until exit transition finishes; runtime activity indicators never conflate with `SELECTED` |

- `PseudoState` stores compact per-node bitflags for fast single-node selector matching, paired with sparse interned runtime state attributes (`data-*`) for component-specific enumerated states ([ADR-0003](./0003-fret-kdl-grammar-and-hot-reload.md)).
- **Draft vs committed model**: Text and numeric inputs retain an independent draft buffer while editing; invalid input sets `PseudoState::INVALID`, preserves the user's draft for correction, and leaves the underlying host model on its last valid value. External updates arriving during an active draft surface an explicit conflict state rather than silently overwriting the buffer.
- **Relative vs absolute multi-selection (`EditMode`)**: `UiAction::SetPath` carries `EditMode::{Absolute(UiValue), RelativeDelta(f64)}`. Dragging a mixed multi-selection field (`0.20` and `0.60`, displaying `—`) by `+0.10` emits `RelativeDelta(+0.10)` -> `0.30` / `0.70` (preserving per-object differences); direct numeric entry (`0.42`) emits `Absolute(0.42)` -> `0.42` / `0.42`; `Escape` (`EditPhase::Cancel`) restores each object's baseline; release commits one coalesced Undo transaction.

### 2. Dual-Registry Token Coexistence in One Window
To let `fret-ui-app` and `fret-ui-studio` coexist cleanly inside one `UiTree`, one `DataStore`, and one presenting surface without colliding on density, spacing, or radius tokens:
1. **Per-surface shared environment tokens**: `$env.color-scheme`, `$env.high-contrast`, `$env.reduced-motion`, `$locale.dir`, and `$locale.tag` are owned per `(tree, presenting_surface)` so every registry mounted on the same presenting surface responds to light/dark/high-contrast/RTL switches together without cross-surface pollution.
2. **Namespace-scoped density & surface tokens**: Each imported registry (`import "@fret-ui/app/..." as="app"`, `import "@fret-ui/studio/..." as="studio"`) resolves `$token` lexically `[current_namespace::$token, root::$token]`. Studio preserves compact density and micro radii while an App Dialog opened over it preserves comfortable desktop form metrics.
3. **Zero brand lock-in**: Official `fret-ui-studio` ships a color-neutral matte graphite palette + neutral/blue default accent so downstream engines rebrand the entire studio surface by overriding a handful of semantic accent tokens.
4. **System theme selection**: A root document registers `theme dark color-scheme=dark` and `theme light color-scheme=light`, importing matching palettes under their aliases; mount and flush apply the matching surface layer before explicit overrides.

### 3. Declarative Accessibility Wiring & Zero-Overhead Visual Primitives
- **Declarative A11y linking**: Support `labelled-by="#id"`, `described-by="#id"`, `aria-label="..."`, `aria-invalid="{...}"`, and `role="..."` in `.fret` (resolving `#id` within mount/template scope) so compound templates wire accessibility relations without host Rust glue.
- **Single-pass visual primitives** (strictly within `<= 5` built-in `.wgsl` files):
  - **`NodeStyle::hit_slop`**: Decouples visual line thickness (`1px` divider, `6px` scrollbar) from comfortable hit targets without affecting Taffy layout or rendering.
  - **Single-instance `SdfQuad`**: Border- and padding-box fills, focus rings, solid/dashed borders, up to 8 linear/radial/conic gradient stops, and up to 8 ordered outer or sharp inset shadows in one pass.
  - **Lightweight vector `NodeKind::Icon`**: 24×24 SVG paths rasterized into existing `GlyphAtlas` alpha pages and batched into `DrawCmd::GlyphRun`.
  - **Native `Parley` typography**: `line-height`, `letter-spacing`, `font-style`, OpenType features/variations (`tnum`), `text-box-trim`, and `text-overflow`.

## Consequences

- Official App and Studio registries coexist cleanly in the same window with synchronized surface preferences and isolated density/surface tokens.
- Rich state visualization and surface polish stay inside single-pass `SdfQuad` and `GlyphRun` batching with zero extra shaders.
