# Fret Design System & Component Extensibility Spec

This document defines visual design, interaction states, and composition for the official `.fret` registries. App follows the neutral Coss UI, Base UI, and shadcn visual style. Studio uses a compact graphite palette and token-based accents. [Skin-agnostic controls ADR](./adr/0012-skin-agnostic-controls.md) | [Lexical themes ADR](./adr/0007-lexical-themes.md)

---

## 1. Zero-Overhead Visual & Ergonomic Primitives (120 FPS Single-Pass Budget)

Fret delivers modern SaaS and pro-editor aesthetics inside its lean, manifest-governed single-pass GPU pipeline with zero extra nodes or draw-call bloat:

1. **Single-Instance `SdfQuad` Polish (`W9`, expanded in `W1b`)**. One `SdfQuad` renders solid or multi-stop gradient fills, solid or dashed borders, outer focus rings, and up to eight outer and inset shadows. Use `padding-box` for a disjoint solid border and a sharp inset shadow for a one-logical-pixel bevel.
2. **Vector Icons via `GlyphAtlas` (`W9`)**: `NodeKind::Icon` rasterizes Lucide-compatible 24×24 SVG stroke/fill paths into existing `GlyphAtlas` alpha pages — **0 new `.wgsl` shaders, 0 extra draw calls** (batched directly inside `GlyphRun`), full `color` tinting, and crisp HiDPI rendering.
3. **Visual vs Hit-Target Decoupling (`hit_slop`, `W7`)**: `NodeStyle::hit_slop: EdgeInsets` expands pointer hit areas without altering layout or paint — enabling `1px` visual / `6px` hit splitters, `6px` visual / `12px` hit scrollbars, and `24×24px` minimum hit targets on compact `16px` icons and graph ports.
4. **Complete `Parley` Typography (`W8`)** includes `line-height`, `letter-spacing`, `font-style: italic`, `font-variant-numeric: tabular` (OpenType `tnum`), and `text-overflow: ellipsis` with `max-lines`.
5. **Rounded-Rect Child Clipping & Rotated/3D AA (`W9`)**, **Per-Side Borders & Per-Corner Radii (`W10`)**, and **Backdrop Blur (`W9`, expanded in `W1b`)**. Any visible node on a screen or offscreen surface can sample earlier paint behind it.

---

## 1.5 Nine UX & Interaction Design Principles (Enforceable Contracts)

Every official component across `@fret-ui/app`, `@fret-ui/studio`, and `@fret-ui/game` translates nine user-experience pillars into concrete engine, skin, and lint/oracle contracts:

1. **Self-Explanatory**: Show human labels alongside underlying commands/shortcuts (`CommandPalette`), numeric units (`m`, `°`, `EV`), and explicit disabled/read-only `reason` hints. Never rely on color alone — pair hue with shape, icon, or label.
2. **Progressive Disclosure**: Keep resting rows scannable and single-line; reveal secondary details or actions on focus, selection, or hover (e.g., focused Game loadout items expanding stat lines, Studio inline `+1.50 EV` scrubbing with click-to-expand HDR picker).
3. **Spatial Continuity**: Preserve one color and shape grammar across coupled panes (Studio XYZ axis colors and keyframe diamond states match across Inspector, Outliner, and Timeline; Game reticle distance matches Compass and Objective cards; overlays emerge from their anchor).
4. **Keyboard-First & Commandable**: Keep `CommandPalette` (`Primary+K` / `Primary+Shift+P`) as a first-class execution surface, surface restrained shortcut hints (`Kbd` / dynamic gamepad-vs-keyboard legends), and enforce full WAI-ARIA APG keyboard contracts (`Home`/`End`, `PageUp`/`PageDown`, `Shift` range selection, layered `Escape`).
5. **Optimistic Updates**: Backed by Fret's `EditPhase::Begin -> Live -> Commit` and `WriteOutcome::{Accepted, Rejected, Conflict}` receipts, reflect accepted intent immediately with non-blocking inline pending cues (subtle pulse or micro progress ring) and roll back cleanly with selectable inline recovery copy on host rejection.
6. **Undo Over Confirm**: Reversible actions (archiving, removing recoverable items, batch edits, closing clean tabs) execute immediately and surface a non-blocking **Undo Toast** (`[Undo]` action + expiry progress cue) instead of modal confirmation dialogs. Reserve `ConfirmDialog` strictly for genuinely irreversible/destructive actions, paired with explicit impact preview and intentional friction (name confirmation or `HoldButton`).
7. **Equal Craft for Edge States**: Treat `Empty` (actionable CTA), `Loading` (skeletons/inline progress), `Error`/`Rejected` (selectable diagnostic copy + recovery action), `Mixed` (multi-selection relative scrub + override bar), `Zero-Results`, `Disabled`, `Overflow`, RTL, 200% text scaling, and High Contrast as first-class design targets verified alongside resting states.
8. **Context-Aware**: Adapt headers, actions, and legends dynamically to selection cardinality (`Selection Properties (3 Items)`), active data type, destructive danger grouping (separated at context menu bottoms), and last active input device (keyboard/mouse vs gamepad).
9. **Intent-Driven**: Organize controls around user goals rather than raw storage schemas — date-range quick presets (`Today`, `Last 7 Days`, `This Month`, `Custom`), intent-grouped command actions, and dropzones combining drop affordance, format limits, and live file receipts.

---

## 2. Orthogonal 5-Dimension UI State Architecture (`ADR-0012`)

Independent `PseudoState` bits represent five dimensions on each retained node.

1. **Pointer**: `:hover`, `:active` (pressed), `:drag-over` (pressed overrides hover, never erases `:selected`).
2. **Selection**: `:selected` (fill + `2px` side indicator on trees), `:checked`, `:indeterminate` (multi-selection mixed state `—`).
3. **Focus**: `:focus`, `:focus-visible`, `:focus-within` (outer `2px` focus ring + `1px` offset, never clipped by parent panel).
4. **Validity & Editability**: `:invalid` (error border + below-field message while preserving invalid user draft and outer focus ring), `:read-only` (focusable, copyable, lock icon + reason), `:disabled` (clear disabled reason where helpful, skipped by Tab).
5. **Presence & Activity**: `:open`, `:exiting` (inert until exit transition completes), plus explicit runtime-activity markers (never communicated by selection fill alone).

**Editing & Multi-Selection Rules**:
- **Non-destructive drafts**: Typing invalid text (`"12..5"`, out-of-range `"1.20"`) keeps the draft in place with `:invalid` and an inline error message (`"Maximum is 1"`) while the underlying model keeps its last valid value.
- **Relative drag vs absolute typing on multi-selection (`EditMode`)**: When two materials have roughness `0.20` and `0.60`, the field displays `—`. Dragging by `+0.10` applies `EditMode::RelativeDelta(+0.10)` -> `0.30` / `0.70` (preserving differences); direct typing `0.42` applies `EditMode::Absolute(0.42)` -> `0.42` / `0.42`; `Escape` (`EditPhase::Cancel`) restores `0.20` / `0.60`; release commits one Undo transaction.

---

## 3. `fret-ui-app` Spec (Coss UI Neutral — Anchored on `Field`, `InputGroup` & `NumberField`)

### 3.1 Color Tokens (`$(app::surface.base)`)

`@fret-ui/app` uses a **dual-track accent policy**: `accent.primary` keeps primary CTA buttons crisp neutral obsidian/white, while `accent.selection` supplies a calm cobalt hue for active toggles, checkboxes, radios, range bands, and selected navigation items. Destructive actions default to low-glare tinted fills (`status.danger-tint` + `status.danger-border` + `status.danger-ink`), reserving high-contrast solid red (`status.danger-solid`) for irreversible final confirmations.

| Token | Dark (`dark.fret`) | Light (`light.fret`) | High-Contrast (`high_contrast.fret`) |
| --- | --- | --- | --- |
| `surface.base` / `raised` | `#121212` / `#181818` | `#FAFAFA` / `#FFFFFF` | `#000000` / `#0A0A0A` |
| `surface.elevated` / `overlay` | `#202020` / `#222222` | `#F5F5F5` / `#FFFFFF` | `#141414` / `#000000` |
| `surface.input` | `#151515` | `#FFFFFF` | `#000000` |
| `text.primary` / `secondary` | `#F5F5F5` / `#C8C8C8` | `#1F1F1F` / `#4A4A4A` | `#FFFFFF` / `#F4F4F4` |
| `text.muted` / `disabled` | `#9E9E9E` / `#8A8A8A` | `#5E5E5E` / `#6B6B6B` | `#D4D4D4` / `#AFAFAF` |
| `text.on-accent` / `text.on-selection` | `#121212` / `#FFFFFF` | `#FFFFFF` / `#FFFFFF` | `#000000` / `#000000` |
| `accent.primary` / `hover` / `active` | `#F5F5F5` / `#E0E0E0` / `#CCCCCC` | `#242424` / `#343434` / `#181818` | `#FFFFFF` / `#E5E5E5` / `#CCCCCC` |
| `accent.selection` / `hover` / `active` | `#2563EB` / `#2F6FEB` / `#1D4ED8` | `#2563EB` / `#1D4ED8` / `#1E40AF` | `#7CC4FF` / `#A6D7FF` / `#5EB4FF` |
| `accent.subtle` / `accent.selection-subtle` | `#2C2C2C` / `#1C2A40` | `#F0F0F0` / `#EFF6FF` | `#141414` / `#10243A` |
| `border.subtle` / `default` / `strong` | `#A3A3A30E` / `#A3A3A316` / `#858585` | `#00000026` / `#00000038` / `#767676` | `#8C8C8C` / `#B3B3B3` / `#FFFFFF` |
| `border.focus` / `rim.highlight` | `#B5B5B5` / `#6060600A` | `#555555` / `#00000000` | `#FFDF5D` / `#00000000` |
| `status.info` / `success` / `warning` / `danger` | `#8BBDFF` / `#74DBA3` / `#F6CB70` / `#FF9393` | `#1D4ED8` / `#166534` / `#85410E` / `#B91C1C` | `#B6D8FF` / `#A7F4C8` / `#FFE38A` / `#FFB6B6` |
| `status.*-tint` / `status.*-border` | `#1B293B`..`#3A2425` / `~28–30%` borders | `#EAF1FF`..`#FFF0EF` / `~25–27%` borders | `#10243A`..`#301616` / solid status ink |
| `font.ui` / `font.mono` | `Inter Variable, ...` / `JetBrains Mono, ...` | `Inter Variable, ...` / `JetBrains Mono, ...` | `Inter Variable, ...` / `JetBrains Mono, ...` |

> [!NOTE]
> **Resting Chrome vs Contrast Affordance Separation (`ADR-0007`)**: Because `fret-wgpu` composites in linear light (`pipeline.rs`), modern Light and Dark themes separate quiet resting chrome (`border.subtle` / `border.default` — refined `#e4e7ec` / `#cfd5df` on Light, `#ffffff12` / `#ffffff22` on Dark, no light-mode bevels, whisper `5%` card shadows) from high-contrast interactive affordances (`border.strong` `#64748b` / `#ffffff44` on checkboxes, radios, switches, slider thumbs, and hover states, vivid `border.focus` rings, and strict `>= 3:1` / `>= 7:1` guarantees across High-Contrast themes), verified by GPU pixel readback.

### 3.2 Form Spine & Priority Components
- **Metrics**: `xs=12px (lh 1.35)`, `sm=13px (lh 1.45)`, `md=14px (lh 1.45)`, `lg=16px (lh 1.35, -0.015em)`, `xl=18px (lh 1.3, -0.02em)`. Weights: `400` body, **`500`** controls/labels/tabs/card titles, `600` page titles. Control heights `sm=28, md=34–36, lg=40`; radii `sm=6, md=8, lg=12, pill=999`.
- **Priority #1 — `Field` (A11y-Wired Form Container)**: Composes `label`, control slot (`Input`, `Select`, `NumberField`), optional `description`, and consistent below-control `error` slot — **automatically wiring `labelled-by` (label -> control), `described-by` (description/error -> control), and `aria-invalid`** inside `.fret` with zero host Rust wiring!
- **Priority #2 — `InputGroup` (Shared Outer Frame).** Wraps `[prefix | input | unit | suffix-buttons]` in one rounded frame with a `border.default` boundary, `clip-children: true`, instant `:invalid` border feedback (preserved under `:hover`), and an outer focus ring when a child has visible focus. Embedded action suffixes (`PasswordInput` `Submit`) maintain symmetric top/bottom/trailing insets and optically centered captions.
- **Priority #3 — Editable `NumberField`** uses `Field` and `InputGroup` with an editable numeric box in tabular figures and compact `−` / `+` icon stepper buttons with localized decrease and increase labels. It preserves invalid drafts (`"1.20"`) with an inline error (`"Maximum is 1"`).
- **Scroll containment.** `ScrollArea` sets `overscroll-behavior: "contain"` on its viewport. A scrollable axis contains the gesture at its edge. An axis with zero overflow passes it up the hit path.
- **Control surfaces.** Keep checkbox rows, switch rows, select options and menu items borderless. The `Slider` has a borderless `5px` rail, `hit-slop: 8px` and a `16px` thumb. Elevated popovers and dialogs clip children to rounded corners. Use Lucide vector icons throughout.

---

## 4. `fret-ui-studio` Spec (Graphite Pro-Editor — Anchored on `PropertyRow` & Multi-Selection)

Studio follows the compact layout of Blender, Godot, Dear ImGui, and Zed. Applications can
change the accent palette through tokens.

### 4.1 Color Tokens (`$(studio::surface.base)`)

| Token | Studio Dark (`dark.fret`) | Studio Light (`light.fret`) | Studio High-Contrast (`high_contrast.fret`) | Role |
| --- | --- | --- | --- | --- |
| `surface.base` / `raised` | `#15181e` / `#1c2028` | `#e8ebf0` / `#f3f5f8` | `#05070a` / `#11151b` | Canvas and docked panels |
| `surface.elevated` / `overlay` | `#232833` / `#262c38` | `#ffffff` / `#ffffff` | `#19202a` / `#202833` | Raised toolbars and floating surfaces |
| `surface.input` | `#12151a` | `#ffffff` | `#0b0e13` | Recessed inputs, tree and log wells |
| `surface.hover` / `pressed` | `#2b3240` / `#343d4e` | `#e2e6ee` / `#d4dbe7` | `#242d38` / `#303946` | Interactive hover and press |
| `border.subtle` / `default` / `strong` | `#ffffff12` / `#ffffff24` / `#ffffff44` | `#00000012` / `#c5cbd6` / `#5c6675` | `#95a4b5` / `#c1cddd` / `#f4f7fb` | Structural dividers, control outlines and hover borders |
| `border.focus` / `rim.highlight` | `#60a5fa` / `#ffffff0e` | `#2563eb` / `#00000000` | `#ffdf5d` / `#ffffff40` | Outer focus ring and dark top rim |
| `shadow.overlay` | `#00000099` | `#09090b24` | `#000000cc` | Floating shadow |
| `text.primary` / `secondary` / `muted` / `disabled` | `#e6eaf0` / `#a4adb9` / `#8c96a5` / `#8e98a7` | `#181b20` / `#525a66` / `#555f6e` / `#5e6877` | `#ffffff` / `#e9edf4` / `#d2dae7` / `#c8d3e2` | Neutral ink |
| `text.on-accent` | `#101822` | `#ffffff` | `#000000` | Ink on accent fills |
| `accent.primary` / `hover` / `active` / `subtle` | `#4c9aff` / `#78b8ff` / `#3e87e1` / `#253b59` | `#2563eb` / `#2d6aee` / `#1d4ed8` / `#dbeafe` | `#b4ddff` / `#d0edff` / `#a4d3ff` / `#23364b` | Accent, interaction and selection |
| `axis.x` / `axis.y` / `axis.z` / `axis.w` | `#EF7676` / `#6FD078` / `#60A7FA` / `#B18CF2` | `#EF7676` / `#6FD078` / `#60A7FA` / `#B18CF2` (ink: `#962A30`..`#633F9A`) | `#EF7676` / `#6FD078` / `#60A7FA` / `#B18CF2` (ink: `#FF9C9A`..`#CEB2FF`) | Axis stripes & low-alpha scrub fills (`axis.*.fill` capped at ~20–22% alpha for `>= 4.5:1` AA legibility) |
| `surface.selected-secondary` | `#1D3740` | `#DCEAEF` | `#16333D` | Outliner secondary multi-selection tint (distinct from active cobalt `accent.primary`) |
| `status.info` / `success` / `warning` / `danger` | `#87b5ec` / `#91c99a` / `#e4bf7b` / `#f08f95` | `#1d4ed8` / `#166534` / `#92400e` / `#b91c1c` | `#b4ddff` / `#abf2bd` / `#ffe092` / `#ffbdc3` | Status and log severity ink |
| `status.info-tint` / `success-tint` / `warning-tint` / `danger-tint` | `#253b59` / `#91c99a16` / `#e4bf7b16` / `#f08f950e` | `#dbeafe` / `#16653420` / `#92400e20` / `#b91c1c20` | `#182b3d` / `#182820` / `#2d2516` / `#301c23` | Status and log severity fills |
| `font.ui` / `font.mono` | `"system-ui, sans-serif"` / `"ui-monospace, monospace"` | `"system-ui, sans-serif"` / `"ui-monospace, monospace"` | `"system-ui, sans-serif"` / `"ui-monospace, monospace"` | Native system sans and tabular mono |

### 4.2 Inspector Skeleton, Metrics & Studio Iconography
- **Metrics**: Controls `28px` (compact `24px`), `PropertyRow` `26–28px`, the standalone `DockTabBar` template `34px`, `ViewportToolbar` `32px`, `StatusBar` `24px`, radius `4px` (popovers `6px`), icons `16px` (`1.5px` stroke), tree indent `16px`, `hit_slop`: `1px/6px` splitters, `6px/12px` scrollbars, `24×24px` min hit target. The typography uses `13/20px` for body text and labels and `12/18px` for secondary text and tabular figures.
- **Priority #1 — Shared-Column `PropertyRow` Skeleton**:
  - Hoist label column width out of hardcoded per-row `76px` into an **Inspector-managed reactive path (`inspector.label_width`) driven by a draggable vertical divider** (`hit_slop` 6px), so `Vec3Row`, `ColorField`, `AssetReferenceField`, `ScrubNumber`, and long CJK labels stay vertically aligned across the whole Inspector!
  - **Iconography contract (zero ambiguity)**:
    - **Short accent bar + reset arrow (`↺`)** = *overrides parent / prefab value*;
    - **Diamond (`◆`)** = *strictly reserved for animation keyframes*;
    - **Dashed border** = *empty assignable reference slot (`Choose mesh...`)* or *tree drop insertion line*;
    - **Lock icon + copy button + reason text** = *read-only field*;
    - **Disabled reason text** = *inline hint on disabled fields & menu items (`Unsupported by selection`, `Source is read-only`)*.

  - **Vector & Transform Density (`Vec3Row`, UE5 Starship / Godot 4 / Blender convention)**: Keep `Location`, `Rotation`, and `Scale` in **compact horizontal 3-column rows by default** (3 rows total rather than 9 stacked rows), using a razor-thin `2px` axis color stripe plus colored `X / Y / Z` channel handles over a clean neutral input surface (no large red/green/blue background fills inside transform boxes; bounded scalar sliders like `Exposure` or `Roughness` use the calm neutral `$(scrub.fill)` bar), an optional proportional-scale lock toggle, and a persistent right-margin keyframe diamond for keyed/animated/driven channels; wrap to stacked rows only when inspector width squeezes below readable numeric width.

---

## 4.5 `@fret-ui/game` & `@fret-ui/hud` Tactical Readability & Gamepad Spec

`@fret-ui/game` and `@fret-ui/hud` prioritize instant peripheral legibility over bright or noisy 3D scenes (snow, fire, foliage) and zero-friction gamepad/keyboard switching:

1. **Bright-Scene Separation**: Pair high-opacity deep slate panels (`hud.panel: #0B1420F5`) with a `1px` cool rim (`hud.outline`) and outer dark halo (`hud.halo`) so tabular counters keep `> 10:1` contrast over blinding highlights.
2. **Corner-Tick Focus Brackets & Progressive Disclosure**: Highlight focused loadout/menu items with a `2px` glowing accent bracket (`hud.accent: #ADE8D9`, `hud.focus-fill`) and expand secondary stat details **only on the focused item** while keeping unfocused siblings compact.
3. **Vitals & Hotbar Feedback**: Support segmented shields with trailing warm-coral damage ghosts (`hud.damage-ghost: #F9846B`), radial/sweep cooldown indicators with tabular timers, and bottom-anchored glyph badges (`LB`, `RB`, `Y`, `A/B/X`) that switch live with the last input device.
4. **Colorblind-Safe Dual-Channel Encoding & 10-Foot Floors**: Always pair OKLab faction/rarity hues with distinct geometric icons or text labels, and respect `hud.label-size` (`>= 0.875rem` scaled by `view.scale`) for TV and handheld viewing distances.

---

## 5. Dual-Registry Same-Window Acceptance Contract

Both official registries MUST coexist inside **one `UiTree` + one `DataStore` + one Window**:
- **Canonical Acceptance Scenario (`W11`)**: A dark **`fret-ui-studio`** editor window (26–28px dense Inspector `PropertyRow`s, 4px radius, `$(studio::surface.base)` tokens) opens a dark **`fret-ui-app`** Project Settings modal `Dialog` (34–36px comfortable `Field`/`InputGroup`/`NumberField`, 8–12px radius, `$(app::surface.base)` tokens).
- Both registries subscribe to the same root `$(env.color-scheme)` (switching Dark <-> Light in lockstep) while keeping completely isolated density, radius, and surface tokens via lexical namespace scoping and sharing the exact same `fret-core` focus, text-editing, drag, and layer engine.

---

## 6. Visual Craft Standards, Micro-Interaction Matrix & Official Catalog (`ADR-0012`)

1. **4-Tier Surface Elevation Ladder** uses subtle surface tone steps, quiet resting `1px` borders, dark-only top inset shadows, and whisper `shadow.overlay` to distinguish `canvas/recessed`, `panel/base`, `raised/control`, and `overlay/floating`. In App Light, `#f5f6f8` canvas elevates crisp `#ffffff` cards with `#e4e7ec` hairline borders and a subtle 5% shadow. Modals add `shadow.overlay` and `scrim.modal`.
2. **Typography, First-Line Baseline & Tabular Figures** use three ink tiers (`primary`, `secondary`, `muted`) over native system fonts (`system-ui` / `ui-monospace` in interactive apps, deterministic bundled fallback in headless/golden tests). Single-line inputs and buttons center a shared text origin on the physical pixel grid and self-clip within their padding-box via shader `clip_rect`. Mixed-font Studio rows use `align-self: baseline` to align Parley's first baselines. Live numeric readouts (`ScrubNumber` with inline bounded range fill bars, `Vec3Row`, `StatusBar`, `DataTable`) use `font-variant-numeric: tabular` to keep digits aligned during scrubbing.
3. **Unified Iconography (`@fret-ui/icons`)** uses a `view-box: "0 0 24 24"`, a `1.5px` stroke, round caps and joins, and physical-pixel snapping.

### 6.1 Eight-state micro-interaction matrix

| State | Surface | Border and ring | Cursor | Motion | Accessibility |
| --- | --- | --- | --- | --- | --- |
| Default | Use the variant's input, raised or accent fill. | Use `border.default` on outlined controls. | `Pointer` for actions, `Text` for editors and the axis-specific resize cursor for handles. | Resting pose. | Expose the role, accessible name and supported actions. |
| Hover | Use the hover fill and retain selection. | Use `border.strong` where a control has a border. Retain any focus ring. | Keep the control's action cursor. | Ease color over `80ms`. | Keep the current focus, value and selection. |
| Active | Apply the pressed fill. | Retain selection, focus and validation indicators. | Keep the action or captured drag cursor (hidden while scrubbing `DragNumber` with `hide-scrub-cursor`). | Instant `0ms` press feedback across buttons, toggles, segmented controls, and radio items. | Route the press or drag through the control's existing action. |
| Focus-Visible | Keep the current fill. | The standard `border.focus` ring is `2px` wide with a `1px` gap. Keep the error border visible. | Keep the control's action cursor. | Show the ring immediately. | Expose keyboard or gamepad focus and scroll the focused item into view. |
| Selected | Use `accent.subtle` or a checked accent fill. | Use an accent indicator, such as the `2px` inline-start bar in the outliner. Retain the focus ring. | Keep the control's action cursor. | Move a checked `Switch` thumb with its spring; checkboxes snap in `0ms`. | Publish selected or checked state for the role. |
| Mixed | Show a dash, mixed label or centered thumb. | Retain the control border and any focus ring. | Keep the control's action cursor. | Move a thumb to its mixed position with the same spring. | Publish indeterminate or mixed state for the role. |
| Disabled | Use a neutral fill and readable `text.disabled` ink. Disabled button captions meet `3:1`. | Use the disabled variant's border and suppress the focus ring. | Use the default cursor, or `NotAllowed` to indicate an unavailable operation. | Apply disabled styling immediately. | Publish disabled state, skip the control during Tab navigation and expose a reason when available. |
| Invalid | Preserve the field and its draft. | Use `status.danger` for the border (preserved under `:hover`) and keep the outer focus ring independent. | Retain the text or edit cursor. | Snap validation border and feedback in `0ms`. | Publish invalid state and associate the inline error with the control. |

`Select` keeps keyboard focus on the trigger while the active option receives
`[data-active="true"]`. The option draws a `1px` ring with `ring-offset: -1px`.
[Select skin](../registries/fret-ui-app/components/select.fret)

### 6.2 Restrained motion and `reduced_motion`

| Interaction | Regular motion | With `reduced_motion` |
| --- | --- | --- |
| Hover colors | `80ms` easing | Apply the target in `0ms`. |
| Active press & checkboxes | Instant `0ms` snap across `Button`, `Checkbox`, Studio checkboxes, `SegmentedControl`, and `RadioGroup`. | Apply target styling in `0ms`. |
| `Switch` thumb and Studio `InspectorSection` chevron | `120ms` spring | Apply the target position or rotation in `0ms`. |
| App `Accordion` chevron | Apply the target rotation in `0ms`. | Apply the target rotation in `0ms`. |
| Overlay entrance and exit | `100–140ms` opacity and scale. An interrupted exit may reopen the same layer. | Finite non-essential animations reach their terminal state on the same tick, including an exit already in flight. |

Looping non-essential keyframes hold at `t = 0`. Essential timelines keep their clock. [ADR-0020](./adr/0020-data-driven-motion.md)

### 6.3 Official component catalog

- **`@fret-ui/app`** exports `Accordion`, `Alert`, `AlertDialog`, `Autocomplete`, `Avatar`, `Badge`,
  `Breadcrumb`, `Button`, `ButtonGroup`, `Card`, `CardFrame`, `Checkbox`, `CheckboxGroup`,
  `Collapsible`, `Combobox`, `CommandPalette`, `ConfirmDialog`, `ContextMenu`, `DataGrid`,
  `DataTable`, `Dialog`, `Drawer`, `Empty`, `EmptyState`, `Field`, `Fieldset`, `Form`, `Frame`,
  `FramePanel`, `HoverCard`, `Input`, `InputGroup`, `Kbd`, `Menu`, `Meter`, `NumberField`,
  `Pagination`, `PasswordInput`, `Popover`, `Progress`, `ProgressBar`, `RadioGroup`,
  `RangeSlider`, `ScrollArea`, `SearchInput`, `SegmentedControl`, `Select`, `Separator`, `Sheet`,
  `Skeleton`, `Slider`, `Spinner`, `StatusIcon`, `Switch`, `Tabs`, `Tag`, `TextArea`, `Toast`,
  `ToastViewport`, `Toggle`, `ToggleGroup`, `Toolbar`, and `Tooltip`. [App entry point](../registries/fret-ui-app/index.fret)
- **`@fret-ui/studio`** exports `AssetGrid`, `AssetPickerPopover`, `AssetPickerRow`,
  `AssetReferenceField`, `AssetTile`, `Breadcrumb`, `CanvasEditors`, `ColorField`,
  `ColorPickerPopover`, `CommandPalette`, `ContextMenu`, `DockTabBar`, `IconButton`,
  `InspectorSection`, `LogConsole`, `LogRow`, `MenuBar`, `PropertyGroup`, `PropertyRow`,
  `ScrubNumber`, `SplitPanel`, `StatusBar`, `ToggleButton`, `ToolStrip`, `TreeOutliner`,
  `TreeOutlinerRow`, and `Vec3Row`. [Studio entry point](../registries/fret-ui-studio/index.fret)
- **`@fret-ui/icons`** exports `Icon` and named `icon.*` path tokens. [Icons entry point](../registries/fret-ui-icons/index.fret)

---

## 7. 4-Layer Component Composition & Extensibility Architecture

1. **Layer 1 — Token & Theme Overrides.** Each presenting surface selects a palette and optional high-contrast layer. Explicit named density layers supply local metrics. Lexical `@tokens` blocks override individual values for a subtree and its logical overlays. [`.fret` language reference](./fret-language-spec.md#34-cascade-tokens-and-motion)
2. **Layer 2 — Component authoring.** Export typed templates, enums, structs and sheets explicitly. Use module-local `@style-facts` and node-local `@fact` contributions for skin variants. Styles resolve by `reset`, `base`, `components` (default) and `overrides`. Grant fixed caller properties through `forward root: Props<...>` and publish named endpoints with `export @part`. Project caller content through named slots. Route activation through a declared template event, and forward a port's supplied mode with `<=>?`. [App Button](../registries/fret-ui-app/components/button.fret) | [Studio SplitPanel](../registries/fret-ui-studio/components/split_panel.fret)
3. **Layer 3 — Compound templates and headless controls.** `BaseRuntime` attaches controls from `fret_base::CONTROL_TAGS` to authored parts in templates such as `Field` and `ScrubNumber`. `ScrollArea` places overlay scroll bars around the built-in `scroll_view`. Reflection editing, vector canvases, and runtime diagnostics use `fret-inspector`, `fret-canvas`, and `fret-devtools`. In the Editor, dockspace supplies tab and split chrome, and Studio templates style the contents of each clipped pane. `DockTabBar` remains a standalone Studio template.
4. **Layer 4 — Ecosystem Distribution**: Both **copy-and-own** local `.fret` registries AND zero-I/O embedded **`kits/fret-ui-assets`** (`BuiltinAssetProvider` for `@fret-ui/app`, `@fret-ui/studio`, `@fret-ui/icons`) or disk overlays (`FsAssetProvider::mount_package`), backed by panel-per-file `build.rs` `fret-bindgen` and `fret check` CI validation.

## 8. Panel contracts and tooling

Keep each panel in its own `.fret` file. Declare host-owned paths with `extern` and
declare action names in the panel contract. Use typed `param` declarations at component
boundaries and export the declarations that consumers need. A package barrel republishes them with `export import`.

In `build.rs`, call `fret_bindgen::generate_with_provider` for each panel entry, emit
`cargo:rerun-if-changed` for the returned source dependencies, and write the generated
Rust into `OUT_DIR`. Include it with `include!` so renaming a path or action updates the
Rust contract at build time. Use `Locals` with the mounted `InstanceId` for instance state.
Read and edit vector components with the generated channel handles.

Run `fret check ui/ --builtin --deny-warnings` in CI. Add `--schema-json schema.json`
to export the versioned tag, property, part, template, token, style, action, and asset
descriptors for tooling. `fret tokens dtcg-to-fret tokens.json -o ui/palette.fret --theme brand`
imports a W3C DTCG 2025.10 palette. `fret tokens fret-to-dtcg ui/palette.fret --theme brand`
exports it, including aliases between primitive, semantic, and component tokens.

Use `BuiltinAssetProvider` to mount packaged registries without filesystem access. Put
`FsAssetProvider` or `MemoryAssetProvider` first in a `CompositeAssetProvider` to override
selected files. Import `@fret-ui/icons/index.fret` for the `Icon` template and its named
path tokens. Pass a semantic color token to tint it for the active palette.
