# Fret Component Craft, Defaults & Cross-Library Benchmark Standards

This document establishes the authoritative UX, default-behavior, motion, and adversarial audit standards for all official Fret components (`@fret-ui/app`, `@fret-ui/studio`, and future `@fret-ui/game`) and their backing headless controllers in `crates/fret-base` and `crates/fret-core`.

All component authoring, reviews, and per-component audits measure against this benchmark rubric rather than ad-hoc intuition.

---

## 1. Four-Tier Industry Reference Benchmark Stack

No single UI ecosystem covers desktop apps, pro 3D workbenches, and self-drawn rendering engines equally well. Fret evaluates each layer against the strongest reference for that responsibility:

| Tier | Fret Ownership | Authoritative Reference Benchmarks | Primary Questions Answered |
| --- | --- | --- | --- |
| **1. Headless Interaction & Semantics** | `crates/fret-base`, `crates/fret-a11y` | **Base UI**, **React Aria** (`@react-aria` / `@react-stately`), **WAI-ARIA APG** | Keyboard contracts, roving tabindex vs `aria-activedescendant`, focus trap & return focus, controlled vs uncontrolled receipts, dismissal rules, submenu safe corridors, ARIA roles and relations. |
| **2. Modern App Defaults, Visual Craft & Motion** | `registries/fret-ui-app` (`@fret-ui/app`) | **coss-ui** / **shadcn**, **Linear** / **Raycast**, **Apple HIG (macOS)**, **Microsoft Fluent 2** | Default control policies (`selectable`, scroll chaining, disabled/loading/error visuals), motion cadence tiers, scrim choreography, tactile press feedback, contrast and density hierarchy. |
| **3. Pro 3D & Creative Workbench Efficiency** | `registries/fret-ui-studio` (`@fret-ui/studio`), `crates/fret-inspector` | **Blender 4.x**, **Zed**, **Figma**, **Godot 4 Editor** | High information density, zero-latency feedback, scrub-number inline range fill and precision modifiers, multi-row selection, virtualized outliner guides and drop zones, color picking. |
| **4. Self-Drawn Engine & OS Seam Edge Cases** | `crates/fret-core`, `crates/fret-host`, `crates/fret-wgpu`, `crates/fret-cpu` | **Flutter** (`widgets`/`gestures`/`rendering`/`services`), **WinUI 3** (`ScrollPresenter`/`ScrollView`), **LoopUI** | Pointer capture & window-blur recovery, drag thresholds, trackpad momentum handoff, scrollbar hover keep-alive, stationary-pointer hover resync, IME preedit & multi-DPI candidate positioning, subpixel snapping. |

---

## 2. Default-Behavior Constitution

Use these explicit defaults across official components unless a host explicitly overrides them:

### Text Selection (`selectable`)
Following Apple HIG, Fluent 2, and Linear desktop conventions (treating UI as a tool rather than a web document):
- **Default `selectable: false`**: Buttons, tabs, menu items, checkbox/switch/radio labels, form field labels, toolbar labels, badges, and interactive chrome (prevents accidental blue drag highlights while operating controls).
- **Default `selectable: true`**: Diagnostic and log bodies (`LogConsole`), error and validation detail messages, read-only inspectable values (paths, IDs, versions, hashes), `Alert` body copy, code snippets, and error notification details (users naturally expect to copy diagnostic information).

### Motion Cadence & Presence
Following Apple HIG, Fluent 2, and Base UI motion tiers:
- **Immediate press (`:active`)**: `0ms` instant state feedback on buttons, menu items, toggles, and tabs (never sluggish or mushy).
- **Micro state transitions**: `80ms-120ms` ease-out for hover fills, border highlights, switch thumb slides, and focus indicators.
- **Anchored popups (`Menu`, `Popover`, `Select`, `Combobox`, `HoverCard`, `Tooltip`)**: `100ms-150ms` subtle opacity + micro-scale or short directional offset (`4px-8px`), with `data-state="closed"` establishing a reliable first-open and mid-exit-reopen starting point.
- **Edge panels (`Sheet`, `Drawer`)**: Authentic edge-anchored slide (`translate-x` / `translate-y` matching `data-edge="left|right|top|bottom"`), `200ms-260ms` ease-out enter and `160ms-200ms` ease-in exit, paired with smooth modal backdrop scrim opacity and blur presence (without double-darkening nested modals).
- **Accessibility degradation**: When `reduced-motion` is active, spatial translations and long ramps snap cleanly to target; when `reduced-transparency` or `high-contrast` is active, backdrop blur disables cleanly.

### Menus, Submenus & Overlays
- Hovering a sibling item (action, checkbox, radio, or disabled) in a parent menu outside an active safe corridor must close an open child submenu cleanly even when the child submenu holds keyboard focus, without accidentally toggling checkable items on hover.
- Clicking a trigger for an already-open popup toggles it closed; clicking an editable search input inside an already-open `Combobox`, `Autocomplete`, or `CommandPalette` must keep the popup open and focused for typing (never commit the active option on pointer click).
- Long top-level menus, context menus, popovers, and command palettes constrain to available viewport height (`FIT_AVAILABLE_MAIN`) with contained internal vertical scrolling.
- Modal overlays trap keyboard focus and return focus to the invoking control on close; non-modal overlays respect outside-press and escape stacking cleanly.

### Selection, Forms & Collections
- Editable `Combobox` keeps keyboard focus in the text input while moving option highlight via `aria-activedescendant` (arrow keys never steal typing/Backspace focus).
- All keyed collections (`Select`, `Combobox`, `CommandPalette`, `Listbox`, `DataTable`, `TreeOutliner`) preserve typed `RowKey` values (`String`, `i64`, `u64`) end-to-end.
- Secret password fields track content changes through an opaque monotonic revision and internal baseline check (never comparing byte length alone and never leaking plaintext).
- Multi-select lists and trees support `Shift+Arrow` range extension, platform primary-modifier toggle, and `Home`/`End` navigation; single-line text inputs ignore lock keys (`CapsLock`/`NumLock`) on `Enter` submit; inline scrollers with zero overflow never trap ancestor wheel or keyboard scrolling even under `overscroll-behavior: contain`.

### Studio Workbench Ergonomics
- `ScrubNumber` separates click-to-edit from drag-to-scrub via pointer slop, supports consistent precision/coarse/snap modifiers (`Shift` fine, `Alt` coarse, `Ctrl` snap) across drag, wheel, and keyboard, and reverts cleanly on `Escape` or pointer-capture loss.
- `SplitPanel` publishes directional resize cursors (`ew-resize` / `ns-resize`) and supports min/max bounds plus double-click reset.
- Idle, paused, or persistent widgets (such as paused toasts or non-blinking states) must not keep on-demand windows redrawing continuously.

### Visual Geometry, Concentric Radii & Focus-Ring Integrity
- **Concentric corner radii**: Nested rounded children inside padded rounded containers follow `inner_radius <= max(0, outer_radius - inset_padding)`.
- **Unclipped focus indicators**: A `:focus-visible` indicator (`ring-width` / `ring-offset` or `inset-shadow-spread`) must never be sliced by a parent's `clip-children: true` rounded boundary. Embedded popup inputs that sit flush at the top of a rounded card either inset cleanly with concentric radius or use a borderless header with a subtle bottom separator instead of a 4-sided flush focus box.
- **Adaptive overlay height**: Short popup lists (`Combobox`, `Autocomplete`, `CommandPalette`, `Select`, `Menu`) use `max-height` (paired with viewport fit constraints) rather than fixed `height`, preventing dead blank whitespace below short option lists.
- **Interactive-state visual proof**: Component polish is not complete until open/focused/hover states are visually inspected as rendered PNGs across light, dark, high-contrast, and RTL variants.

---

## 3. Per-Component 3-Way Adversarial Cross-Audit Protocol

Rather than relying solely on broad repository sweeps, every official component family undergoes a dedicated **single-component 3-perspective cross-audit and craft closure**:

1. **Perspective A (Headless Behavior & Semantics)**: Compare `crates/fret-base` + `crates/fret-a11y` for that single component against **Base UI**, **React Aria**, and **WAI-ARIA APG** (keyboard matrix, focus ownership, controlled/uncontrolled receipts, dismissal, ARIA roles/relations).
2. **Perspective B (Skin Defaults, Visuals & Motion)**: Compare the `.fret` skin in `@fret-ui/app` or `@fret-ui/studio` against **coss-ui**, **Apple HIG**, and **Fluent 2** (or **Blender 4.x** / **Zed** / **Figma** for Studio) covering defaults (`selectable`, scroll bounds, hit targets, sizing), enter/exit/reopen motion, reduced-motion, RTL, and light/dark/high-contrast themes.
3. **Perspective C (Self-Drawn Engine & Chaos Edges)**: Compare the backing `crates/fret-core` and `crates/fret-host` paths against **Flutter**, **WinUI 3**, and **LoopUI** for pointer capture, window-blur cleanup, gesture/wheel/momentum interactions, clipping, virtualization, idle redraws, and hostile/rapid interruption races.
4. **Closure Gate per Component**:
   - Triage all three reports into `Accept` / `Downgrade` / `Reject` against live source (`P0` / `P1` / `P2`).
   - Fix confirmed `P0`, `P1`, and low-churn high-value `P2` items across `.fret`, `fret-base`, and `fret-core` in one cohesive pass, mirroring `registries/` to `kits/fret-ui-assets/assets/`.
   - Add failing-before / passing-after behavioral, motion-clock, and A11y regression tests, verify on real GPU hardware (and visually inspect rendered PNGs where appearance changed), and mark the component signed off below.

---

## 4. Official Component Craft Sign-Off Tracker

Ordered by interaction complexity and user-visible impact (executed incrementally under [Plan 14a-hardening](plans/14-component-library-expansion-vertical-suites-catalog-and-dx.md#track-14a-hardening--post-cutover-ui-visual-interaction--fret-base-fsm-hardening-gate)):

| Order | Component Group | Primary Skin(s) & Controller(s) | Status | Key Known Focus Areas |
| --- | --- | --- | --- | --- |
| **01** | `Menu`, `Submenu`, `ContextMenu`, `MenuBar` | `app/menu.fret`, `studio/context_menu.fret`, `base/controls/menus.rs` | **Done** | Closed 4 P0s (`M-A-01..04`) + 14 P1s + key P2s: concurrent open intents/veto, non-blocking read-only `open`, A11y disabled focus guard, Enter vs Space checkables + `close-on-select`, scrollable root/Studio panels (`FIT_AVAILABLE_MAIN`/`CROSS`), `data-instant="group"`, Studio `ContextMenu` disabled/single-Tab-stop/contrast/65+ items/filled radio dot/destructive variant, aligned submenu rows, and Gallery story theme synchronization |
| **02** | `Sheet`, `Drawer` | `app/edge_overlays.fret`, `base/controls/layers.rs`, `core/paint.rs` | Pending | 4-edge slide motion, top/bottom Sheet sizing, smooth scrim fade + swipe modulation, single Tab stop on trigger |
| **03** | `Dialog`, `AlertDialog` | `app/dialog.fret`, `app/confirm_dialog.fret`, `base/controls/layers.rs` | Pending | Scrim fade & nested modal blending, AlertDialog safe-action focus, mid-exit reopen continuity |
| **04** | `Popover`, `HoverCard` | `app/popover.fret`, `app/tooltip.fret`, `base/controls/layers.rs` | Pending | `FIT_AVAILABLE_MAIN` scrollable Popover, reverse-side HoverCard return corridor, detached-anchor policy |
| **05** | `Tooltip`, `Toast` | `app/tooltip.fret`, `app/toast.fret`, `base/controls/toasts.rs` | Pending | `ToastViewport` enter motion, idle redraw suppression for paused/persistent toasts, Tooltip warm-group exposure & fade |
| **06** | `Combobox`, `Autocomplete` | `app/combobox.fret`, `base/controls/collection.rs` | Pending | Pointer click on search input stays open, ArrowDown keeps input focus (`aria-activedescendant`), clipped top-corner search focus ring inside rounded popup, fixed `height` dead whitespace (`max-height`), typed numeric `RowKey`, IME filtering |
| **07** | `Select` | `app/select.fret`, `base/controls/collection.rs` | Pending | Optional `alignItemWithTrigger`, typed numeric `RowKey`, typeahead wrap, press-drag-select guard |
| **08** | `CommandPalette` | `app/command_palette.fret`, `studio/command_palette.fret`, `base/controls/collection.rs` | Pending | Long-list wheel scrolling over reused slots, fixed `height` vs `max-height`, flush search focus-ring corner clip, typed numeric command IDs, empty-state query sync, focus return |
| **09** | `Tabs`, `Accordion`, `Collapsible` | `app/tabs.fret`, `app/accordion.fret`, `base/controls/{tabs,disclosure}.rs` | Pending | Indicator motion continuity, closable tab width lock, controlled/uncontrolled disclosure bindings |
| **10** | `TextField`, `TextArea`, `PasswordInput`, `Field` | `app/{text_field,text_area,password_input,form}.fret`, `base/controls/form.rs`, `core/text/` | Pending | A11y `SetValue` owner sync, opaque secret revision, optional password reveal keeping focus/secret boundary, RTL scrollbar side, Linux middle-click paste dirty tracking |
| **11** | `Slider`, `NumberInput`, `Switch`, `Checkbox`, `RadioGroup`, `Button` | `app/{slider,number_input,switch,checkbox,radio_group,button}.fret`, `base/controls/{range,choices}.rs` | Pending | Switch drag-to-toggle, Slider live readout slot, loading focus residency, centered Studio checkbox mark alignment |
| **12** | `ScrollArea`, `DataTable`, `DataGrid`, `TreeOutliner` | `app/{scroll_area,data_table,data_grid}.fret`, `studio/{tree_outliner,outliner_row}.fret`, `base/controls/tree_view.rs` | Pending | Scrollbar hover keep-alive, nested trackpad momentum chaining, stationary-pointer active-row hover sync, Tree `Shift+Arrow` range selection, duplicate `@part(viewport)` cleanup |
| **13** | `Studio Inspector`, `ScrubNumber`, `ColorPicker`, `SplitPanel`, `DockTabBar` | `studio/{workbench_inspector,scrub_number,color_picker_popover,split_panel,dock_tab_bar}.fret`, `crates/fret-inspector` | Pending | Alt coarse scrub step across drag/wheel/key, live ColorPicker fixture, clipped focus rings inside `clip-children` containers, SplitPanel resize cursors & max bounds, dock divider cursor restoration, default `selectable: true` audit for read-only diagnostics |

---

## 5. Dogfooding-Driven DSL Lint & Preview Oracle Candidate Ledger

Whenever an official component audit or visual bug hunt uncovers a recurring styling, layout, interaction, or `.fret` authoring trap (per [the component craft skill](../skills/fret-component-craft/SKILL.md)), log it here so it feeds directly back into `fret check`, `fret-lsp`, `fret preview --check`, and `fret skin check` (tracked in Plan `14b` and Plan `14d`):

| Rule ID | Target Tool | Status | Trigger Condition | Observed Dogfooding Examples | Suggested Hint / Auto-Fix |
| --- | --- | --- | --- | --- | --- |
| `clipped-focus-indicator` | `fret preview --check` (paint/layout oracle) + `fret check` (advisory) | Candidate | Focusable node paints `:focus-visible` outward `ring-width`/`ring-offset` or flush 0-radius `inset-shadow-spread` whose stroke intersects an ancestor's `clip-children: true` rounded corner arc | `app/combobox.fret` (`.app-combobox-search` top corners sliced by `.app-combobox-popup`), `studio/scrub_number.fret`, `studio/vec3_row.fret` | Inset child with padding + concentric radius, use a negative `ring-offset`, or style embedded headers with a bottom divider instead of a 4-sided flush box |
| `inset-shadow-offset-leak` | `fret check` / `fret-lsp` | Implemented (W106) | `:focus-visible` or `:focus-within` rule overrides `inset-shadow-color`/`inset-shadow-spread` on a control whose base `box-shadow` carries a non-zero `inset` offset (e.g. `inset 0 -1 ...`) without resetting `inset-shadow-offset-x`/`y` to `0` | `app/field.fret` (`.app-input-group:focus-within` inheriting `inset 0 -1` from `shadow.control`, producing 1px top / 3px bottom lopsided focus border across `Select`, `Combobox`, `TextField`, `NumberInput`, `PasswordInput`) | Reset `inset-shadow-offset-x: 0` and `inset-shadow-offset-y: 0` in the focus rule, or switch focus indicator to `ring-width` / `ring-offset` |
| `concentric-radius-mismatch` | `fret check` / `fret skin check` | Candidate | Child touching or closely inset inside a rounded `clip-children: true` parent has `radius == 0` or `inner_radius > max(0, outer_radius - inset)` | `app/combobox.fret`, `app/command_palette.fret`, `app/accordion.fret` | Match concentric radius (`inner_radius <= outer_radius - inset`) or round only the exposed corners |
| `fixed-popup-scroll-height` | `fret check` / `fret-lsp` | Implemented (W105) | `scroll_view` inside an overlay `@part(content)` specifies fixed `height` instead of `max-height` | `app/combobox.fret` (`Combobox` & `Autocomplete`), `app/command_palette.fret` | Replace fixed `height` with `max-height` so short option lists shrink naturally without dead bottom whitespace |
| `missing-closed-motion-state` | `fret check` / `fret skin check` | Candidate | Overlay `@part(content)` defines `@transition(...)` on `opacity`/`transform` or `[data-state="open"]` without a `[data-state="closed"]` baseline rule | `app/menu.fret`, `app/edge_overlays.fret` | Define `[data-state="closed"]` initial opacity/transform so first-open and mid-exit reopen animate cleanly |
| `unconstrained-overlay-height` | `fret skin check` | Candidate | `menu`, `context_menu`, or `popover` `@part(content)` lacks viewport height fit (`FIT_AVAILABLE_MAIN` / `max-height`) and vertical scroll container | `app/menu.fret`, `app/popover.fret` | Bound popup height to available viewport space and wrap overflowing items in a vertical `scroll_view` |
| `sluggish-active-transition` | `fret skin check` | Candidate | Interactive control `:active` style inherits non-zero `bg`/`transform` transitions instead of immediate `0ms` press response | Multi-component skin sweeps | Set `@transition(bg, 0ms, "linear")` (and `0ms` transform) on `:active` for instant tactile response |
| `duplicate-part-annotation` | `fret check` / `fret-lsp` | Implemented (W110) | Same element declares multiple private `@part(...)` annotations (valid `export @part(x) @part(x)` public+private pairs are allowed) | Duplicate private `@part(...)` authoring mistakes | Remove duplicate private `@part(...)` annotation |
| `overscroll-on-non-scroller` | `fret check` / `fret-lsp` | Implemented (W104) | `overscroll-behavior` or `scroll-axis` authored on a plain non-`scroll_view` container (`box`/`col`/`row`) | `app/menu.fret`, `studio/context_menu.fret`, `app/popover.fret` | Switch the container to `scroll_view` or remove the no-op scroll property |
| `nested-overlay-trigger` | `fret check` / `fret-lsp` | Implemented (W107) | Focusable overlay `@part(trigger)` wraps a focusable interactive child (`button`, `text_input`) | `app/edge_overlays.fret`, `app/tooltip.fret`, `studio/context_menu.fret` | Set `focusable: false` on the wrapper when a custom focusable slot child is provided |
| `overlay-lifecycle-trap` | `fret check` / `fret-lsp` | Implemented (W108) | `dialog` sets `role: "alertdialog"`, modal sets read-only literal `open: true` without dismiss path, `request_dismiss: true` omits `on dismiss`, or portaled overlay hardcodes `origin-x`/`origin-y` | `app/menu.fret`, `studio/context_menu.fret`, `stories/app/workspace.fret` | Use `alert_dialog`, wire `open <=>` or `on dismiss`, and let Core compute anchor origin |
| `slot-shadows-data-prop` | `fret check` / `fret-lsp` | Implemented (W109) | Component call supplies both non-empty `items` prop and non-empty `slot items` child block | `stories/app/overlays.fret`, `stories/studio/tools.fret` | Keep either declarative `items` or custom `slot items`, not both |
| `swipe-scroll-content` | `fret check` / `fret-lsp` | Implemented (W111) | Swipeable edge panel (`drawer`/`sheet`) attaches `@part(content)` directly on a `scroll_view` | `app/edge_overlays.fret` | Separate the outer swipeable `@part(content)` container from an inner body `scroll_view` |
| `idle-redraw-leak` | `fret preview --check` | Candidate | Settled widget with only persistent or paused items keeps `motion_busy` true across idle frames | `app/toast.fret` (`ToastViewport` with persistent/paused toasts) | Separate input routing from timer scheduling so idle/paused widgets request zero frames |
| `masked-selection-indicator` | `fret skin check` | Candidate | Committed selection relies solely on background fill overridden by `:hover`/`:active` or matching hover in High Contrast | `app/select.fret`, `app/combobox.fret` | Add a dedicated checkmark/indicator column or non-colliding active/selected styling |
| `theme-token-namespace-mismatch` | `fret preview --check` | Candidate | Switching theme repaints stage while mounted component tokens remain unchanged | Gallery story surfaces before `SYS-01` fix | Import matching registry palette tokens into active showcase themes |
| `nonselectable-diagnostic-text` | `fret check` (advisory) | Candidate | Static danger/error diagnostic body text omits `selectable: true` | `app/toast.fret`, `app/dialog.fret` | Add `selectable: true` on diagnostic/error body text branches |
| `inline-scroll-contain-trap` | `fret check` (advisory) | Candidate | Non-overlay inline form editor (`text_area`) sets `overscroll-behavior: "contain"` when embedded inside a scrollable document | Inline `TextArea` form fields | Prefer `overscroll-behavior: "auto"` for inline form fields so wheel/trackpad scrolling chains cleanly to outer pages |
| `unprovided-bool-extern-preview` | `fret preview --check` | Implemented | Strict `@fret(1)` blueprint with non-nullable `extern ...: Bool` previewed without `--data` | `examples/phantom_hud.fret` (`hud.cutin`, `hud.dialogue`) | Preview seeds unprovided non-nullable `Bool` externs as `false` while still reporting `host_data` coverage limits |
