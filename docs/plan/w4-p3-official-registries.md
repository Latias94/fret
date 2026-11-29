# Plan `W4-P3`: Official Declarative `.fret` Component Registries (`fret-ui-app` & `fret-ui-studio`)

- **Status**: `[ROADMAP]` (pure `.fret` declarative registries strictly outside the 6 frozen core crates; zero Rust core bloat)
- **Owning ADRs**: [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md)

---

## Core Architecture: 3-Layer Component Separation

| Layer | Responsibility | Where It Lives |
| --- | --- | --- |
| **Layer 1: Unstyled Primitives** | Focus, roving/spatial nav, selection, layers, IME, a11y semantics, `≤ 12` orthogonal primitives | **Fret Core** (`fret-core` + `fret-widgets`, permanently frozen & style-free) |
| **Layer 2: Styled Particles** | Pure `.fret` templates, pseudo-state styles, motion transitions & `cue-*` hooks bound strictly to the **36 Canonical Semantic Tokens** | **Official `.fret` Registries** (`fret-ui-app`, `fret-ui-studio`; zero Rust bloat, 0ms hot-reload) |
| **Layer 3: Compound Patterns** | Settings panels, Command Palettes, DataTables, Outliners, Inspectors, Dockable Toolbars | **Composable `.fret` Patterns** combining Layer 2 + `fret-table`/`fret-grid` + `UiReflect` + `Keymap` |

### Dual Consumption Model (Import OR Copy-Into-Project)
Every official registry supports both workflows cleanly:
1. **Managed Package Import**: `import "@fret-ui/app/button.fret" as="ui"` for instant upstream upgrades;
2. **Copy-Into-Project Ownership** (inspired by modern Web particle registries): copy individual `.fret` component files straight into your repo so designers and AI agents (`skills/fret-authoring/SKILL.md`) can edit styles, spacing, and transitions directly with 2 ms live hot-reload.

---

## Registry 1: `fret-ui-app` (Modern Crisp Desktop, WebGPU & Productivity Tool UI)

- **Aesthetic**: Clean breathing room, refined 4-tier surface elevation (`surface.base/raised/elevated/overlay`), crisp 1px translucent borders + subtle analytical SDF shadows, clear `:focus-visible` rings, Light / Dark / High-Contrast theme files, full RTL logical edges (`padding-start`/`padding-end`).
- **Core Particle Catalog**:
  - Primitives & Inputs: `Button` (primary/secondary/ghost/destructive/icon), `Badge`, `Card`, `Field` / `Input` / `NumberField` / `Textarea`, `Checkbox`, `Switch`, `Slider`, `Progress`;
  - Overlays & Navigation: `Select` / `Combobox`, `Dialog` / `AlertDialog` / `Sheet`, `Popover` / `Tooltip` / `DropdownMenu` / `ContextMenu`, `Tabs`, `Accordion`, `Toast`;
  - Compound Patterns: `CommandPalette`, `SettingsForm`, `DataTable` & `DataGrid` skins (wired to `fret-table` / `fret-grid`).

---

## Registry 2: `fret-ui-studio` (High-Density Pro-Editor, DCC & Game Engine UI)

- **Aesthetic** (inspired by Blender, Figma, Linear, Zed, Rerun): Dense 22–26px rows, crisp 1px hairline dividers, tabular `font.mono` numeric readouts, muted chrome that lets 3D viewports stay the hero, Light/Dark Studio themes.
- **Core Editor Catalog**:
  - `InspectorSection` (collapsible), `PropertyRow`, `ScrubNumber` (`DragNumber` + Undo coalescing), `Vec3Row` (RGB axis pills), `ColorSwatch` / `ColorPicker`;
  - `TreeOutliner` (`TreeTable` skin over `fret-table`), `AssetGrid` (thumbnail browser over `fret-grid`), `LogConsole` (`ScrollAnchor::End` filterable streaming log), `DockTabBar`, `ToolStrip`, `StatusBar`, `ViewportOverlayHud`.

---

## Deferred / On-Demand Ecosystem (Not Rushed Until Core + Benchmarks + Registries Are Battle-Tested)

- **`fret-ui-hud`**: Console / gamepad game HUD theme pack (overscan safe-area defaults, bold focus glows, rich `cue-*` audio/haptic defaults).
- **Domain Kits & Engine Adapters**: `fret-nodes` (node/shader graph), `fret-mcp` (AI agent live inspection/editing server), and downstream engine adapters (`fret-nara`, `fret-bevy`, `fret-spine`).

---

## Acceptance Criteria

1. Both `fret-ui-app` and `fret-ui-studio` bind **100% of colors, spacing, radii, and fonts** to the 36 Canonical Semantic Tokens — swapping Light/Dark/High-Contrast themes requires changing only token values.
2. Every particle passes automated L1 (a11y/semantics/keyboard focus), L2 (actions & cue isolation), and L4 (sRGB golden PNG across Light, Dark, and RTL locales) checks via `fret-test`.
3. Zero lines of visual design-system code enter the 6 frozen core crates.
