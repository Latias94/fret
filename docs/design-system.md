# Fret Design System & Component Extensibility Spec (`v0.2.0`)

This document is the canonical visual design, orthogonal UI-state, and component-composability specification for Fret's official `.fret` registries — **`registries/fret-ui-app`** (Coss UI / Base UI / shadcn v4 Neutral aesthetic) and **`registries/fret-ui-studio`** (Graphite Pro-Editor aesthetic inspired by Nara Design Kit v0.4, Zed, and Blender — keeping brand accents cleanly token-swappable). Owned by [ADR-0011](./adr/0011-design-system-ui-state-and-composability.md).

---

## 1. Zero-Overhead Visual & Ergonomic Primitives (120 FPS Single-Pass Budget)

Fret delivers modern SaaS and pro-editor aesthetics inside its existing `<= 5` `.wgsl` single-pass GPU pipeline with zero extra nodes or draw-call bloat:

1. **Single-Instance `SdfQuad` Polish (`W9`)**: One `SdfQuad` renders `padding-box` fills (solid or 2-stop linear gradient), non-bleeding translucent hairline borders (`Solid` or `Dashed` for empty asset slots & drop lines), a `1px` top inner rim highlight (`rim_color`, reproducing Coss UI's tactile finish with 0 extra nodes), non-layout-shifting outer focus/selection rings (`ring_width` + `ring_offset` + `ring_color`, visible even over validation error borders), and analytical dual shadows (1px contact + offset-Y/spread/colored ambient).
2. **Vector Icons via `GlyphAtlas` (`W9`)**: `NodeKind::Icon` rasterizes Lucide-compatible 24×24 SVG stroke/fill paths into existing `GlyphAtlas` alpha pages — **0 new `.wgsl` shaders, 0 extra draw calls** (batched directly inside `GlyphRun`), full `color` tinting, and crisp HiDPI rendering.
3. **Visual vs Hit-Target Decoupling (`hit_slop`, `W7`)**: `NodeStyle::hit_slop: EdgeInsets` expands pointer hit areas without altering layout or paint — enabling `1px` visual / `6px` hit splitters, `6px` visual / `12px` hit scrollbars, and `24×24px` minimum hit targets on compact `16px` icons and graph ports.
4. **Complete `Parley` Typography (`W8`)** includes `line-height`, `letter-spacing`, `font-style: italic`, `font-variant-numeric: tabular` (OpenType `tnum`), and `text-overflow: ellipsis` with `max-lines`.
5. **Rounded-Rect Child Clipping & Rotated/3D AA (`W9`)** + **Per-Side Borders & Per-Corner Radii (`W10`)** + **Selective Overlay Backdrop Blur (`W9`, only on floating modals/palettes, never on static cards)**.

---

## 2. Orthogonal 5-Dimension UI State Architecture (`ADR-0011`)

Never collapse distinct UI states into one ambiguous `active` flag. Fret widens `PseudoState` to **`u16`** so five independent dimensions coexist cleanly in SoA with zero allocation:

1. **Pointer**: `:hover`, `:active` (pressed), `:drag-over` (pressed overrides hover, never erases `:selected`).
2. **Selection**: `:selected` (fill + `2px` side indicator on trees), `:checked`, `:indeterminate` (multi-selection mixed state `—`).
3. **Focus**: `:focused`, `:focus-visible`, `:focus-within` (outer `2px` focus ring + `1px` offset, never clipped by parent panel).
4. **Validity & Editability**: `:invalid` (error border + below-field message while preserving invalid user draft and outer focus ring), `:read-only` (focusable, copyable, lock icon + reason), `:disabled` (clear disabled reason where helpful, skipped by Tab).
5. **Presence & Activity**: `:open`, `:exiting` (inert until exit transition completes), plus explicit runtime-activity markers (never communicated by selection fill alone).

**Editing & Multi-Selection Rules**:
- **Non-destructive drafts**: Typing invalid text (`"12..5"`, out-of-range `"1.20"`) keeps the draft in place with `:invalid` and an inline error message (`"Maximum is 1"`) while the underlying model keeps its last valid value.
- **Relative drag vs absolute typing on multi-selection (`EditMode`)**: When two materials have roughness `0.20` and `0.60`, the field displays `—`. Dragging by `+0.10` applies `EditMode::RelativeDelta(+0.10)` -> `0.30` / `0.70` (preserving differences); direct typing `0.42` applies `EditMode::Absolute(0.42)` -> `0.42` / `0.42`; `Escape` (`EditPhase::Cancel`) restores `0.20` / `0.60`; release commits one Undo transaction.

---

## 3. `fret-ui-app` Spec (Coss UI Neutral — Anchored on `Field`, `InputGroup` & `NumberField`)

### 3.1 Color Tokens (`$app::*`)

| Token | Dark (`dark.fret`) | Light (`light.fret`) | High-Contrast (`high-contrast.fret`) |
| --- | --- | --- | --- |
| `surface.base` / `raised` | `#09090b` / `#111114` | `#ffffff` / `#fafafa` | `#000000` / `#0a0a0a` |
| `surface.elevated` / `overlay` | `#18181b` / `#141418` | `#f4f4f5` / `#ffffff` | `#141414` / `#000000` |
| `surface.input` | `#ffffff0c` | `#ffffff` | `#000000` |
| `text.primary` / `secondary` | `#fafafa` / `#d4d4d8` | `#09090b` / `#3f3f46` | `#ffffff` / `#f4f4f5` |
| `text.muted` / `disabled` | `#a1a1aa` / `#52525b` | `#71717a` / `#a1a1aa` | `#d4d4d8` / `#8f8f99` |
| `text.on-accent` | `#09090b` | `#fafafa` | `#000000` |
| `accent.primary` / `hover` / `active` | `#fafafa` / `#e4e4e7` / `#d4d4d8` | `#18181b` / `#27272a` / `#09090b` | `#ffffff` / `#e5e5e5` / `#cccccc` |
| `accent.subtle` / `brand` | `#27272a` / `#60a5fa` | `#f4f4f5` / `#2563eb` | `#262626` / `#7cc4ff` |
| `border.subtle` / `default` / `strong` | `#ffffff12` / `#ffffff1c` / `#ffffff2e` | `#00000016` / `#888888` / `#52525b` | `#ffffff66` / `#ffffffb3` / `#ffffff` |
| `border.focus` / `rim.highlight` | `#a1a1aa80` / `#ffffff14` | `#71717a66` / `#ffffffcc` | `#ffdf5d` / `#00000000` |
| `status.info` / `success` / `warning` / `danger` | `#60a5fa` / `#34d399` / `#fbbf24` / `#f87171` | `#2563eb` / `#15803d` / `#b45309` / `#dc2626` | `#7cc4ff` / `#6ee7b7` / `#fde047` / `#ff8080` |
| `status.info-tint` / `shadow.overlay` | `#60a5fa1f` / `#00000080` | `#2563eb14` / `#09090b24` | `#7cc4ff29` / `#000000cc` |

> [!NOTE]
> **Linear-Light Border Contrast Law (`ADR-0012`)**: Because `fret-wgpu` composites in linear light (`pipeline.rs`), translucent black borders over white lose perceptual contrast sharply (e.g., `#0000006e` over `#ffffff` yields `1.697:1`). Interactive control borders in Light theme MUST use **opaque** calibrated neutrals (`#888888` yields `3.55 / 3.40 / 3.23:1` across all 3 light surfaces, verified by straight-edge GPU pixel readback), reserving translucent `#00000016` strictly for decorative structural dividers (`border.subtle`).

### 3.2 Form Spine & Priority Components
- **Metrics**: `xs=12px (lh 1.35)`, `sm=13px (lh 1.45)`, `md=14px (lh 1.45)`, `lg=16px (lh 1.35, -0.015em)`, `xl=18px (lh 1.3, -0.02em)`. Weights: `400` body, **`500`** controls/labels/tabs/card titles, `600` page titles. Control heights `sm=28, md=34–36, lg=40`; radii `sm=6, md=8, lg=12, pill=999`.
- **Priority #1 — `Field` (A11y-Wired Form Container)**: Composes `label`, control slot (`Input`, `Select`, `NumberField`), optional `description`, and consistent below-control `error` slot — **automatically wiring `labelled-by` (label -> control), `described-by` (description/error -> control), and `aria-invalid`** inside `.fret` with zero host Rust wiring!
- **Priority #2 — `InputGroup` (Shared Outer Frame)**: Wraps `[prefix | input | unit | suffix-buttons]` inside ONE shared rounded frame with a single translucent border and `:focus-within` ring, stripping inner control borders.
- **Priority #3 — Editable `NumberField`** uses `Field` and `InputGroup` with an editable numeric box in tabular figures and compact `−` / `+` icon stepper buttons labeled `"Decrease {label}"` and `"Increase {label}"`. It preserves invalid drafts (`"1.20"`) with an inline error (`"Maximum is 1"`).
- **Anti-"Border Soup" Rules**: No borders around checkbox rows, switch rows, select options, menu items, or command items; continuous `Slider` (6px pill track + fill + 16px thumb); Lucide vector icons throughout; elevated Level-2/3 popovers & dialogs with rounded child clipping.

---

## 4. `fret-ui-studio` Spec (Graphite Pro-Editor — Anchored on `PropertyRow` & Multi-Selection)

Absorbs the best structural discipline from **Nara Design Kit v0.4**, **Zed**, and **Blender**, while keeping accent tokens brand-neutral by default (so Nara or any downstream engine can rebrand in 5 token lines!).

### 4.1 Color Tokens (`$studio::*`)

| Token | Studio Dark (`dark.fret`) | Studio Light (`light.fret`) | Role |
| --- | --- | --- | --- |
| `surface.base` (canvas) | `#171a1f` | `#e4e6eb` | Outer app chrome, dock track, status bar |
| `surface.raised` (panel) | `#1d2128` | `#eff1f5` | Docked panels, inspector, hierarchy |
| `surface.elevated` | `#252b34` | `#ffffff` | Toolbars, raised headers, popovers |
| `surface.input` (well) | `#14171b` | `#ffffff` | Recessed inputs, tree/log wells |
| `surface.hover` / `pressed` | `#2a323c` / `#34404b` | `#dfe3ea` / `#d2d8e2` | Interactive hover & press |
| `border.subtle` | `#303741` (`#ffffff14`) | `#00000014` | Decorative structural dividers (`1px`) |
| `border.default` (control) | `#ffffff24` | `#888888` | Interactive control boundaries (`1px`; opaque in light theme for linear-light `>= 3:1` WCAG contrast) |
| `border.strong` (hover) | `#ffffff3d` | `#525a66` | Control hover boundary |
| `shadow.overlay` | `#00000099` | `#09090b24` | Elevated overlay drop shadow (never glowing halo) |
| `text.primary` / `secondary` / `disabled` | `#e6eaf0` / `#a4adb9` / `#697381` | `#181b20` / `#525a66` / `#8c95a3` | Crisp neutral studio ink |
| `accent.primary` / `selection` / `focus` | `#4c9aff` / `#253b59` / `#78b8ff` | `#2563eb` / `#dbeafe` / `#3b82f6` | Default neutral-blue studio accent *(Nara overrides to `#5EC8BF` / `#264442` / `#78E0D5`)* |
| `axis.x` / `axis.y` / `axis.z` | `#e89797` / `#a2d09c` / `#96baed` | `#d94848` / `#2f9e44` / `#228be6` | Low-fatigue RGB axis caps (paired with `X`/`Y`/`Z` letters) |
| `status.error` / `warning` / `success` / `info` | `#f08f95` / `#e4bf7b` / `#91c99a` / `#87b5ec` | `#dc2626` / `#b45309` / `#15803d` / `#2563eb` | Status & log severity badges (with 12–16% tinted fills) |

### 4.2 Inspector Skeleton, Metrics & Studio Iconography
- **Metrics**: Controls `28px` (compact `24px`), `PropertyRow` `26–28px`, `DockTabBar` `34px` (tabs left-aligned per `DockGroup`, single-tab groups keep draggable bar), `ViewportToolbar` `32px`, `StatusBar` `24px`, radius `4px` (popovers `6px`), icons `16px` (`1.5px` stroke), tree indent `16px`, `hit_slop`: `1px/6px` splitters, `6px/12px` scrollbars, `24×24px` min hit target. The typography uses `13/20px` for body text and labels and `12/18px` for secondary text and tabular figures.
- **Priority #1 — Shared-Column `PropertyRow` Skeleton**:
  - Hoist label column width out of hardcoded per-row `76px` into an **Inspector-managed reactive path (`inspector.label_width`) driven by a draggable vertical divider** (`hit_slop` 6px), so `Vec3Row`, `ColorField`, `AssetReferenceField`, `ScrubNumber`, and long CJK labels stay vertically aligned across the whole Inspector!
  - **Iconography contract (zero ambiguity)**:
    - **Short accent bar + reset arrow (`↺`)** = *overrides parent / prefab value*;
    - **Diamond (`◆`)** = *strictly reserved for animation keyframes*;
    - **Dashed border** = *empty assignable reference slot (`Choose mesh...`)* or *tree drop insertion line*;
    - **Lock icon + copy button + reason text** = *read-only field*;
    - **Disabled reason text** = *inline hint on disabled fields & menu items (`Unsupported by selection`, `Source is read-only`)*.

---

## 5. Dual-Registry Same-Window Acceptance Contract

Both official registries MUST coexist cleanly inside **one `UiTree` + one `DataStore` + one Window**:
- **Canonical Acceptance Scenario (`W11`)**: A dark **`fret-ui-studio`** editor window (26–28px dense Inspector `PropertyRow`s, 4px radius, `$studio::*` tokens) opens a dark **`fret-ui-app`** Project Settings modal `Dialog` (34–36px comfortable `Field`/`InputGroup`/`NumberField`, 8–12px radius, `$app::*` tokens).
- Both registries subscribe to the same root `$env.color-scheme` (switching Dark <-> Light in lockstep) while keeping completely isolated density, radius, and surface tokens via lexical namespace scoping (`[current_ns::$token, root::$token]`) and sharing the exact same `fret-core` focus, text-editing, drag, and layer engine.

---

## 6. Visual Craft Standards, Micro-Interaction Matrix & Official Catalog (`ADR-0012`)

1. **4-Tier Surface Elevation Ladder**: Every Dark and Light theme enforces four distinct luminance steps (`canvas/recessed -> panel/base -> raised/control -> overlay/floating`) separated by crisp `1px` borders, subtle top `rim-color` highlights, and calibrated dark overlay shadows (never glowing halos).
2. **Typography, First-Line Baseline & Tabular Figures** use three ink tiers (`primary`, `secondary`, `muted`). Single-line inputs and buttons center a shared text origin on the physical pixel grid. Mixed-font Studio rows use `align-self: baseline` to align Parley's first baselines. Live numeric readouts (`ScrubNumber`, `Vec3Row`, `StatusBar`, `DataTable`) use `font-variant-numeric: tabular` to keep digits aligned during scrubbing.
3. **8-State Micro-Interaction Matrix**: Every interactive component across `@fret-ui/app` and `@fret-ui/studio` implements complete, non-conflicting visual & accessible states for `Default`, `Hover`, `Active` (`0ms` press response), `Focus-Visible` (keyboard/gamepad ring only, never mouse click), `Selected`, `Mixed` (`:indeterminate`), `Disabled` (readable contrast, skipped by Tab), and `Invalid` (error border + inline message + AccessKit error), paired with accurate OS cursors (`Pointer`, `Text`, `EwResize`, `ColResize`, `RowResize`, `NotAllowed`) and restrained motion (`80ms` hover/active, `120ms` springs, `100–140ms` overlay enter/exit; `0ms` terminal state under `reduced_motion`).
4. **Unified Iconography (`@fret-ui/icons`)**: Named vector icons packaged in `kits/fret-ui-assets` share one consistent `view-box="0 0 24 24"`, `1.5px` stroke, round cap/join, physical-pixel-snapped grammar.
5. **Expanded Pure-`.fret` Official Catalog (Zero Rust Primitive Bloat, Strictly `<= 12` Primitives)**:
   - **`@fret-ui/app`**: `Accordion`, `Alert`/`EmptyState`, `Badge`, `Button`, `Card`, `Checkbox`, `Combobox`, `CommandPalette`, `ConfirmDialog`, `DataGrid`, `DataTable`, `Dialog`, `Field`/`Input`/`InputGroup`/`NumberField`, `Kbd`, `Menu`, `PasswordInput`, `Popover`, `ProgressBar`/`Spinner`, `RadioGroup`, `ScrollArea`, `SearchInput`, `SegmentedControl`, `Select`, `Separator`, `Slider`, `Switch`, `Tabs`, `Tag`, `TextArea`, `Toast`, `Tooltip`.
   - **`@fret-ui/studio`**: `AssetGrid`, `AssetPickerPopover`, `Breadcrumb`, `ColorPickerPopover` (true sRGB 2D SV plane + Hue bar + channels), `ContextMenu`, `DockTabBar`, `IconButton`/`ToggleButton`, `InspectorSection`, `LogConsole`, `MenuBar`, `PropertyRow`, `ScrubNumber`, `SplitPanel`, `StatusBar`, `ToolStrip`, `TreeOutliner` (10k flat-virtualized), `Vec3Row`, plus `themes/high-contrast.fret`.

---

## 7. 4-Layer Component Composition & Extensibility Architecture

1. **Layer 1 — Token & Theme Overrides.** Each presenting surface selects a palette and optional high-contrast layer. Explicit named density layers supply local metrics. Inline `tokens` blocks override individual values for a subtree and its logical overlays. [`.fret` language reference](./fret-language-spec.md#surface-palettes-and-density)
2. **Layer 2 — Declarative `.fret` Composition & File-Scoped Governance (`ADR-0012`)**: File-private `style` rules by default (`export style` / `export template` for cross-file sharing), optional static `param`/`state` type annotations, single-node `O(1)` selectors (`.class[attr]:pseudo`, zero ancestor/descendant/sibling combinators; primitives mirror state onto child parts directly), single-winner `bind:` + `...rest` forwarding, dynamic `on-click` + bounded atomic `set`/`emit` local handlers, mixed named+default slots + `has_slot(...)`, and declarative `labelled-by` / `described-by` / `aria-label` / `aria-invalid` a11y wiring.
3. **Layer 3 — Compound Templates + Headless Rust Behaviors**: Compound `.fret` templates (`Field` + `InputGroup`, `PropertyRow` + `ScrubNumber`/`Vec3Row`, `ScrollArea` viewport-pinned overlay `ScrollBar`) attached to Fret's unstyled headless behaviors (`fret-widgets`, `RovingFocus`, `SelectionModel`, `LayerStack`, `Tooltip`, `ToastQueue`, `VirtualAxis`).
4. **Layer 4 — Ecosystem Distribution**: Both **copy-and-own** local `.fret` registries AND zero-I/O embedded **`kits/fret-ui-assets`** (`BuiltinAssetProvider` for `@fret-ui/app`, `@fret-ui/studio`, `@fret-ui/icons`) or disk overlays (`FsAssetProvider::mount_package`), backed by panel-per-file `build.rs` `fret-bindgen` and `fret check` CI validation.

## 8. Panel contracts and tooling

Keep each panel in its own `.fret` file. Declare host-owned paths with `extern` and
declare action names in the panel contract. Use typed `param` declarations at component
boundaries and export only the templates and styles that another file needs.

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
