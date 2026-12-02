# ADR-0011: Orthogonal UI State Model, Dual-Registry Token Coexistence, `.fret` Composability & Zero-Overhead Visual Primitives

- **Status**: Partially Superseded by [ADR-0014](./0014-declarative-cascade-color-algebra-rendering-and-scoped-context.md) (widened `PseudoState`, sparse state attributes & composable `slot merge-props`/`provide`/`consume`; 5D orthogonal state model & dual-registry coexistence remain active)
- **Date**: 2026-11-30
- **Builds On**: [ADR-0002](./0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](./0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0004](./0004-drawlist-and-lean-wgpu-pipeline.md), [ADR-0005](./0005-incremental-layout-text-ime-and-a11y.md), [ADR-0007](./0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0010](./0010-performance-registries-and-non-goals.md)

## Context

Shipping production-grade applications and pro-editors on Fret requires two things simultaneously without compromising Fret's hostless SoA architecture or 120 FPS performance:

1. **A disciplined UI state model** (matching Base UI, React Aria, Avalonia, and modern DCC editors): real editors and forms cannot collapse hover, selection, keyboard focus, validity, editability, mixed multi-selection, and presence into one overloaded `active` flag, nor can they drop invalid user drafts or corrupt multi-object differences during drags.
2. **Composable, customizable, dual-density `.fret` registries**: downstream users must be able to retheme, compose, wrap, and mix **`fret-ui-app`** (Coss UI-inspired comfortable desktop/SaaS UI) and **`fret-ui-studio`** (graphite high-density DCC/editor UI) **inside the same window** — e.g., opening a dark App Project Settings Dialog (`36px` inputs, generous spacing) over a dark Studio Editor (`26–28px` inspector rows, tight spacing) while both follow the same OS light/dark preference.

## Decision

### 1. Orthogonal 5-Dimension UI State & 16-Bit `PseudoState` (`W8`)
Extend Fret's 3-tier state model ([ADR-0002](./0002-three-tier-state-and-reactive-bindings.md)) with five **strictly independent** interaction/visual state dimensions that never overwrite one another:

| Dimension | `PseudoState` Bits (`u16`) / Core State | Visual & Behavioral Rule |
| --- | --- | --- |
| **Pointer** | `HOVERED`, `ACTIVE` (pressed), `DRAG_OVER` | Pressed overrides hover; never erases `SELECTED` or `FOCUSED` |
| **Selection** | `SELECTED`, `CHECKED`, `INDETERMINATE` (Mixed) | Persistent data state; independent of keyboard focus (e.g., unfocused tree retains selection) |
| **Focus** | `FOCUSED`, `FOCUS_VISIBLE`, `FOCUS_WITHIN` | Rendered as an independent outer focus ring (`ring_width` + `ring_offset`) never clipped by parent containers |
| **Validity & Editability** | `INVALID`, `READ_ONLY`, `DISABLED` | `INVALID` shows error border + inline message while preserving focus ring and user draft; `READ_ONLY` remains focusable & copyable |
| **Presence & Activity** | `OPEN`, `EXITING` | `EXITING` keeps nodes inert (`pointer-filter: ignore-tree`) until exit transition finishes; runtime activity indicators never conflate with `SELECTED` |

- Widen `PseudoState` from `u8` to **`u16`** (`ZERO` heap overhead in SoA arenas) to carry all orthogonal state bits natively for O(1) `.fret` selector matching (`:focus-within`, `:invalid`, `:read-only`, `:indeterminate`, `:open`, `:exiting`).
- **Draft vs Committed Model & Controlled vs Uncontrolled**:
  - Text/numeric inputs maintain an independent draft buffer while editing; invalid input (`"12..5"`, out-of-range `"1.20"`) sets `PseudoState::INVALID`, preserves the user's draft in place so they can correct it, and keeps the underlying host model on its last valid value.
  - External updates arriving while a local draft exists surface an explicit conflict state rather than silently overwriting the user's buffer or permanently dropping the external update.
- **Relative vs Absolute Multi-Selection Edit Protocol (`EditMode`)**:
  - Extend `UiAction::SetPath` / `EditPhase::{Begin, Live, Commit, Cancel}` with explicit **`EditMode::{Absolute(UiValue), RelativeDelta(f64)}`**:
    - Dragging a mixed multi-selection field (`0.20` and `0.60`, displaying `—`) by `+0.10` emits `RelativeDelta(+0.10)` -> `0.30` / `0.70` (preserving per-object differences);
    - Direct numeric entry (`0.42`) emits `Absolute(0.42)` -> `0.42` / `0.42`;
    - `Escape` (`EditPhase::Cancel`) restores each object's individual start value; release commits one single coalesced Undo transaction.

### 2. Two-Tier Token Coexistence (App + Studio in One Window) (`W10` / `W11`)
To allow `fret-ui-app` and `fret-ui-studio` to coexist cleanly inside **one `UiTree` + one `DataStore` + one Window** without colliding on density/spacing/radius tokens:

1. **Global Shared Environment Tokens**: `$env.color-scheme` (`light` / `dark`), `$env.high-contrast`, `$env.reduced-motion`, `$locale.dir`, and `$locale.tag` live at root scope so every mounted registry in the window responds to OS dark/light/RTL switches simultaneously.
2. **Namespace-Scoped Density & Surface Tokens**: Each registry (`import "@fret-ui/app/..." as="app"`, `import "@fret-ui/studio/..." as="studio"`) resolves `$token` lexically `[current_namespace::$token, root::$token]`. Studio keeps its `$studio::space.*` / `$studio::radius.*` (`26–28px` inspector rows, `4px` radius) while an App Dialog opened on top keeps its `$app::space.*` / `$app::radius.*` (`34–36px` inputs, `8–12px` radius).
3. **Zero Brand Lock-In**: Official `fret-ui-studio` ships a color-neutral graphite palette + neutral/blue default accent. Downstream engines (e.g., Nara's graphite + `#5EC8BF` teal) override only 5–8 semantic accent tokens to rebrand the entire studio surface cleanly.
4. **System Theme Selection**: A trusted root document registers `theme dark color-scheme=dark` and `theme light color-scheme=light`, importing both palettes under their matching aliases. Mount and flush apply the matching layer from the shared `$env.color-scheme` before explicit overrides. Authors need no per-widget copies of the preference or native host callbacks.

### 3. `.fret` Composition & Declarative Accessibility Wiring (`W8` / `W10`)
- **Declarative A11y Linking**: Support `labelled-by="#id"`, `described-by="#id"`, `aria-label="..."`, `aria-invalid="{...}"`, and `role="..."` in `.fret` (resolving `#id` within mount/template scope in `fret-data`) so compound components like `Field` automatically wire `SemanticsNode.labelled_by` / `described_by` and stepper buttons (`−` / `+`) expose readable names (`"Decrease Roughness"`) with zero host Rust glue.
- **6 Core `.fret` Composition Primitives**:
  1. Container `<button>` (supports children like `icon` + `text` + `kbd` alongside `"Label"` shorthand);
  2. Explicit template `param` defaults + `...rest` prop forwarding onto template roots;
  3. Dynamic `class` interpolation, caller `class` auto-merging, `class:flag="{...}"`, and attribute selectors (`[variant='outline'][size='sm']`);
  4. Dynamic action forwarding (`on-click="{on_click}"`);
  5. Mixed named + default `slot` projection, scoped slots (`slot "row" item="{row}"`), and `has_slot("name")`;
  6. Cross-namespace `part="..."` / `::part(name)` styling hooks.

### 4. Zero-Overhead Visual & Ergonomic Primitives (`W7` / `W8` / `W9`)
Keep all visual upgrades strictly inside Fret's **`<= 5` built-in `.wgsl` shader cap** and single-pass fast path:
- **`NodeStyle::hit_slop: EdgeInsets`** (`W7`): decouples visual thickness from pointer hit target (`1px` visual / `6px` hit splitter, `6px` visual / `12px` hit scrollbar, `24×24px` minimum hit target) without affecting Taffy layout or rendering.
- **Single-Instance `SdfQuad` Polish** (`W9`, expanded in `W1b`): border- and padding-box fills, focus rings, solid or dashed borders, up to eight linear, radial, or conic gradient stops, and up to eight outer or inset shadows. Sharp inset shadows replace the dedicated top rim. All effects stay in `sdf_quad.wgsl` with no extra nodes or draw calls.
- **Lightweight Vector `NodeKind::Icon`** (`W9`): Lucide-compatible 24×24 SVG paths rasterized into existing `GlyphAtlas` alpha pages and batched straight into `DrawCmd::GlyphRun` (zero new `.wgsl` files, zero extra draw calls).
- **Full `Parley` Typography** (`W8`): `line-height`, `letter-spacing`, `font-style: italic`, `tabular-nums` (`tnum`), `text-overflow: ellipsis` / `max-lines`.

## Consequences

- `registries/fret-ui-app` anchors its form ergonomics on compound `Field` + `InputGroup` + editable `NumberField`; `registries/fret-ui-studio` anchors its Inspector on shared-column-width `PropertyRow` (with a draggable label divider), relative-vs-absolute multi-selection, and consistent override (bar + reset arrow) vs animation keyframe (diamond) iconography.
- A first-class **Dual-Registry Same-Window Acceptance Test** (dark App Project Settings Dialog opened inside a dark Studio Editor window) mechanically guards multi-density coexistence in CI.
- `fret-core` stays hostless and closure-free; `fret-wgpu` stays `<= 5` `.wgsl` files.
