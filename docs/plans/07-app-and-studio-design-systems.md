# Plan 07: `@fret-ui/app` + `gallery` & `@fret-ui/studio` + `editor` Design System Overhaul

- **Priority**: P1 (2 Fully Parallel Disjoint Tracks after Plans 04, 05 & 06)
- **Status**: Done
- **Owning ADRs**: [ADR-0007](../adr/0007-lexical-themes.md), [ADR-0012](../adr/0012-skin-agnostic-controls.md), [ADR-0020](../adr/0020-data-driven-motion.md), [ADR-0025](../adr/0025-source-registries.md)
- **Paths**:
  - **Track A (App)**: `registries/fret-ui-app/`, `kits/fret-ui-assets/assets/fret-ui-app/`, `crates/fret-host/examples/gallery.rs`
  - **Track B (Studio)**: `registries/fret-ui-studio/`, `kits/fret-ui-assets/assets/fret-ui-studio/`, `examples/editor.fret`, `crates/fret-host/examples/editor/`

---

## Shared Craft Laws (Both Tracks)
1. **Linear-light compositing calibration**: `fret-wgpu` composites alpha in **linear light**, not sRGB! Never copy CSS sRGB dark white-alpha borders (`#ffffff12` / `#ffffff22`) or multi-child `opacity: 0.64` disabled styles directly. Verify all alpha-blended borders, placeholders, disabled captions, and scrims against **actual GPU-readback linear-composited pixels**.
2. **Decorative vs functional border separation**: Decorative borders (`border.subtle`, `border.default`) stay subtle (`1.15–1.75:1`); functional identification borders (empty inputs, unchecked checkboxes/radios, off switches, slider thumbs) meet `>= 3.0:1` (`border.strong` / `border.control`).
3. **Dual-registry coexistence wall**: Preserve the 36 canonical semantic tokens while strictly isolating App and Studio density, radii, neutral palettes, and focus-ring styles via lexical namespaces (`$app::*` vs `$studio::*`) in the same window.
4. **Byte-exact packaging**: Keep `registries/fret-ui-{app,studio}/` and `kits/fret-ui-assets/assets/fret-ui-{app,studio}/` byte-for-byte synchronized.
5. **Visual inspection gate**: After regenerating Metal PNG goldens, visually inspect every changed PNG golden directly.

---

## Track A: `@fret-ui/app` & `gallery` Overhaul

### 1. Color, Typography, Density & Elevation Tokens
- **Zero-chroma neutral palette (`oklch(L 0 0)`, `R == G == B`)**:
  - Light: `base #FAFAFA`, `raised #FFFFFF`, `elevated #F5F5F5`, `overlay #FFFFFF`, `input #FFFFFF`, `hover #F5F5F5`, `pressed #EAEAEA`; `text.primary #1F1F1F`, `secondary #4A4A4A`, `muted #5E5E5E`, `disabled #6B6B6B`; `accent.primary #242424`, `subtle #F0F0F0`; `border.subtle #00000020`, `default #00000038`, `strong #767676`, `focus #555555`.
  - Dark: `base #121212`, `raised #181818`, `elevated #202020`, `overlay #222222`, `input #151515`, `hover #282828`, `pressed #333333`; `text.primary #F5F5F5`, `secondary #C8C8C8`, `muted #9E9E9E`, `disabled #8A8A8A`; `accent.primary #F5F5F5`, `subtle #2C2C2C`; calibrated non-glaring dark borders (`#2A2A2A` / `#353535` or linear-calibrated mid-gray `#a3a3a30e` / `#a3a3a316`), `border.strong #858585`, `focus #B5B5B5`.
  - High Contrast: `#000000` / `#0A0A0A` / `#141414`, text `>= 7.0:1` (incl. disabled), `border.focus #FFDF5D`, zero bevels/shadows/blur.
  - Status 4-tuples (`ink / tint / solid / on-solid`): Badge/Alert/Toast use `ink/tint` + icon/text; destructive solid button uses `solid/on-solid`.
- **Fonts & 8-step type ramp**: Bundle OFL **Inter Variable** (`wght 400..700`, `opsz`) + **JetBrains Mono** (`400`/`500`, ligatures off) shared identically between native and headless paths; `11/12/13/14/16/18/20/24px` ramp; mandatory `text-box-trim "cap-alphabetic"` on single-line fixed-height controls and `font-variant-numeric tabular` on dynamic numeric readouts; themeable `caret-color`/`selection-color`/`placeholder-color`.
- **Density & concentric radii**: Desktop default `32px` (`xs 24 / sm 28 / md 32 / lg 36 / xl 40`; `comfortable` density layer `36px`); menu/select row `28px`; radii `xs 4 / sm 6 / md 8 / lg 10 / xl 14 / 2xl 16 / pill 999`.
- **Single-pass `BoxShadow[]` + `BackgroundClip` recipes**:
  - Solid/Destructive Button: crisp top inset highlight + subtle bottom inset + soft outer shadow; `:active` flips to top inner press shadow & drops outer shadow.
  - Outline Button / Input / Select / Card / FramePanel: Light uses `background-clip: padding-box` + subtle bottom inner lip + soft outer shadow; Dark uses `border-box` + subtle top inner highlight (`<= #2f2f2f` rendered).
  - Dialog / AlertDialog / Sheet: opaque panel + top-layer modal scrim with `backdrop-blur 8` (disabled under HC and `$env.reduced-transparency`).
- **Focus, Invalid & Disabled**:
  - Neutral solid focus core (`2px + 1px offset` on buttons/toggles; `2px` solid border + optional `3px 24%` halo on inputs); invalid+focus unifies in danger red (zero red-border + blue-ring clash).
  - **Variant-preserving zero-`PushLayer` disabled states**: attenuate each button variant via OKLab `mix()` (ghost stays borderless/transparent; zero `PushLayer` added; caption contrast `>= 3.0:1`).
  - Eliminate all 4 duplicated ad-hoc button styles (`.app-dialog-button`, `.app-command-button`, `.app-password-submit`, `.showcase-pill`).

### 2. Component Catalog & 3-Tab `gallery` Redesign
- Wire all 39 App components onto `fret-base` + pure `.fret` (`Frame`/`CardFrame`, `ButtonGroup`, `InputGroup`, `Field`/`Fieldset`/`Form`, `NumberField`, `CheckboxGroup`, `Switch` on/off, `RadioGroup`, `ToggleGroup`, `Select`, `Combobox`/`Autocomplete`, multi-thumb `Slider`, `Tabs`+`Indicator`, `SegmentedControl` over `RadioGroup`/`Tabs`, `Accordion`/`Collapsible` via `ClipReveal`, `Menu`/`ContextMenu`, `Toolbar`, `Dialog`/`AlertDialog`/`Sheet`/`Drawer`, `Popover`, `Tooltip`/`HoverCard`, 3-card `ToastViewport` deck, `Badge` `6px` rect, `Alert`, `Empty`, `Kbd`, `Avatar`, `Skeleton`, `Progress`/`Meter`, `Breadcrumb`, `Pagination`, `ScrollArea`, `CommandPalette`, `DataTable[default|card]`, `DataGrid`).
- Redesign `gallery.fret` (`1220×860`, responsive down to `960×720` and `720×640`):
  - Unified toolbar using App's own `SegmentedControl` + modal `CommandPalette` trigger (`Cmd/Ctrl+Shift+P`, closed by default).
  - 3 focused tabs: (1) **Workspace & Settings** (`Frame`/`FramePanel` real form + Recent Exports + Dialog/Toast); (2) **Craft & Overlays** (side-by-side `28/32/36` state board + live overlay/motion lab with deterministic frame pause); (3) **Data & Collections** (`CardFrame` + `DataTable` + `Toolbar` + `Pagination` + `DataGrid` + `Empty`), plus upgraded **Dual** coexistence view with blurred App modal over Studio.

---

## Track B: `@fret-ui/studio` & Real `editor` Overhaul

### 1. Modern Precision Workbench Tokens
- **Matte neutral graphite (`OKLab C <= 0.006` core surfaces) & opaque borders** (eliminating Dark `#ffffff12` "Border Soup" and Light 3-layer `#ffffff` collapse):
  - The hex values below are historical design targets. The calibrated [Dark](../../registries/fret-ui-studio/themes/dark.fret), [Light](../../registries/fret-ui-studio/themes/light.fret), and [High Contrast](../../registries/fret-ui-studio/themes/high_contrast.fret) theme files define the current tokens.
  - Dark: `track #111214`, `input #17181A`, `frame #1A1B1D`, `panel #222326`, `section #2A2B2F`, `control #303236`, `hover #383B41`, `pressed #42464E`, `overlay #323438`; opaque borders `hairline #111214`, `subtle #32343A`, `control #7D828C` (`>= 3:1`), `strong #969BA6`, `focus #6AB0FF`.
  - Light: distinct 6-tier ladder `track #D0D2D5`, `frame #DCDEE2`, `section #E4E6EA`, `panel #EFF1F3`, `control #F6F7F9`, `input #F9FAFB` + `border.control #707580`, `overlay #FFFFFF` + shadow.
  - **Text contrast**: keep primary, secondary, and muted text in descending contrast order, with muted text at `>= 4.5:1`. Disabled text uses the distinct `text.disabled` token, calibrated to `2.3–3.2:1` in Dark and Light and `>= 5.0:1` in High Contrast. Do not brighten disabled scrub fields by mixing in `text.primary`.
  - **Axis & status semantics**: preserve `axis.{x,y,z,w}.base` identity paired with theme-adapted `axis.{x,y,z,w}.ink` (`>= 4.5:1`), independent `override.bar`, 4-state `keyframe.{none,keyed,animated,driven}`, and `dirty.indicator`.
- **Typography and density**: `font.size-md` is `0.75rem` (12px at the default root font) and `font.size-sm` is `0.6875rem` (11px). The default density uses `density.row: 24`, `density.input: 22`, `density.section: 26`, `density.chrome: 28`, and `density.status: 22`, in logical pixels.
  - Use row density for `PropertyRow`, `TreeItem`, and log rows, input density for nested editors, section density for headers, and chrome density for `MenuBar`, `ToolStrip`, and `DockTabBar`. Keep `divider` at `1px` visual / `6–8px` hit (`150ms` hover highlight delay), with radii `xs 2 / sm 3 / md 4 / lg 6` (`0px` continuous dock panels).
  - **Anti-SaaS rules**: remove `"PROPERTY | VALUE"` header bar, remove per-row `PropertyRow` bottom borders, fix value-column start and trailing action slot widths (narrow `280px` `Vec4` reflows `2×2` without crushing digits), and render mixed multi-select strictly as `—` without shifting layout.

### 2. Real `editor` Workbench End-to-End Integration
- Mount real **`fret-dock`** in `examples/editor.fret` (`28px` `DockTabBar` with 4 tab states, `Dirty Dot` <-> `×` shared trailing slot, middle-click close, 5-way compass + edge drop guides + reused non-interactive ghost, `ContainedFloating` + native tear-out).
- Wire real **`TreeOutliner`** on `VirtualRowPool` (`IndentGuides`, independent trailing Eye/Lock/Layer slots, search filter + grapheme highlights + temp ancestor expand/restore, **inline `F2` rename** replacing floating `rename_popup`, sticky parent, drop lines).
- Wire real **`fret-inspector`** (`PropertyInspector` collapsible persisted sections, top filter bar, `VectorRow` `Vec2`/`Vec3`/`Vec4`, inline `Optional`/`List`/`Map` with `DraftId`, Prefab override/revert, 4-state keyframe diamonds, Pro `DragNumber` soft/hard/RMB-cancel, **swatch-anchored HDR/OKHSL `ColorPickerPopover`** replacing hardcoded `"Edit tint"` toolbar button).
- Wire **`fret-canvas`** live interactive **1D Curve & Multi-Stop Gradient** pane (replacing static `ignore-tree` curve overlay), **`LogConsole`** on `VirtualRowPool` (removing `lists.rs` raw space-padded `NodeKind::Text`, adding collapse `×N` + per-severity raw/group counts + tail-follow `N new`), **`AssetGrid`** (`64–160px` zoom + marquee + anchor preservation), unified **`MenuBar`/`ToolStrip`/`CommandPalette`**, and 5-tab themed **`fret-devtools`**.

## Mandatory Acceptance Criteria
- Deterministic `FretTester` motion frames (`t=0/16/75/150/200ms`, reversal, `reduced-motion`), full keyboard + `accesskit_consumer::Tree` suites, `PseudoLocalizer` (+35% + RTL) zero-overflow pass, and linear-light GPU readback WCAG assertions across Light/Dark/HC.
- Full end-to-end `editor` workflow test (filter -> F2 rename -> multi-select scrub + `List`/`Map` + HDR ColorPicker + Undo -> asset drag -> 5-way dock + tear-out/dock-back -> CommandPalette + LogConsole -> DevTools trace) + `SCENE submit + GPU wait p95 <= 8.33ms` + `1x` shared `TextLayoutCache` RAM.
- All updated Metal PNG goldens (`app-*`, `studio-*`, `dual-*`, `editor-*` state slices) regenerated and visually verified.
