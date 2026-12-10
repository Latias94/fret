# `@fret(1)` Layout & Modern Component Best Practices

This reference defines the authoritative authoring patterns for writing and rewriting `.fret` components across `@fret-ui/app`, `@fret-ui/studio`, `@fret-ui/game`, and `@fret-ui/hud`. Every pattern aligns with the frozen `@fret(1)` compiler, Taffy layout engine, `fret-core` paint/hit pipeline, `fret-base` headless controllers, and the `fret check` / `fret preview --check` ratchet suite.

---

## 1. Layout Constitution (Taffy Flexbox, Grid, Stack & Overlays)

### Choose the Right Flat Container Primitive
Avoid React/HTML-style wrapper stacks (`div` inside `div` inside `div`). Extra wrapper nodes inflate per-node memory budgets and push simple primitives off the `fs_simple` GPU fast path.

| Layout need | Preferred primitive | Avoid |
| --- | --- | --- |
| Horizontal linear strip | `row` (or `box`) | Unnecessary nested wrappers |
| Vertical stack | `col` | Plain `box` without `flex-direction: "column"` (`box` defaults to horizontal!) |
| Aligned 2D columns / key-value forms / dense grids | `grid` with `columns: [minmax(110px, auto), 1fr]` | Parallel `row` trees trying to fake column alignment |
| Overlapping visual layers (focus overlays, badges, canvas + HUD) | `stack` | Fragile manual `position: "absolute"` coordinates everywhere |
| Scrollable region | `scroll_view` | Setting `overscroll-behavior` or `scroll-axis` on `box`/`col`/`row` (`W104`) |

### Flexbox Shrink, Clamp & Overflow Rules
- **Always add `min-width: 0px`** on any flex child inside a `row` that wraps text, truncates with `text-overflow: "ellipsis"`, or holds a flexible input/value track. Without `min-width: 0px`, Taffy uses intrinsic min-content width and overflows its parent.
- **Always add `min-height: 0px`** on flex children that contain a `scroll_view` or must shrink inside a bounded viewport/panel.
- **Always add `flex-shrink: 0`** on icons, badges, keycap hints, dividers, and fixed headers/footers inside a `row` or `col` so long sibling labels cannot crush them to 0px.
- **Never put `width: 100%` on a child inside a horizontal container** (`W144`). Use `flex-grow: 1` + `min-width: 0px` instead.
- **Never hardcode fixed `height` on popup lists** (`W105`). Use `max-height` + `placement-size: "fit-available-main"` + a dedicated vertical `scroll_view` (`FRT-RT-011`) so short option lists hug their content and long lists scroll internally to the last enabled item.
- **Separate swipeable edge containers from inner scrollers** (`W111`): in `Drawer` / `Sheet`, attach `@part(content)` to the outer panel and place an inner `scroll_view` inside the body slot.
- **Keep inline `TextArea` scroll chaining natural** (`W124`): outside overlay content, do not trap ancestor scrolling with `overscroll-behavior: "contain"`.

### Responsive 2× Text Scaling (WCAG 1.4.4), Pixel Snapping & Concentric Geometry
- **Scalable typography**: declare UI font sizes in `rem` tokens and pair them with relative line-height multipliers like `line-height: "1.4x"` rather than fixed pixel line-heights (`W143`).
- **Elastic row height**: never lock single-line controls, scrub handles, or avatar badges to fixed `height: 24px` / `width: 24px` when they hold `rem` text. Use `min-height: max(24px, $(font.size-md) * 1.4 + 6px)` (and `min-width: max(...)` where text sits inside pills/handles) so 1× layout stays pixel-exact while `--text-scale 2` expands cleanly without clipping or collapsing sibling bars to `0px`.
- **Single-edge hairline dividers**: prefer `border-bottom-width: 1` / `border-start-width: 1` (physically snapped via `PixelSnap::border`) over extra 1px `box` nodes.
- **Concentric corner radii** (`FRT-RT-006`): nested rounded children inside padded rounded parents must satisfy `inner_radius <= max(0, outer_radius - inset_padding)`. For flush top headers (e.g. embedded search inside a rounded popup), use a borderless top bar + bottom hairline divider.

### RTL Logical Edges & Local Portals
- Default to logical layout/paint edges: `padding-start` / `padding-end`, `margin-start` / `margin-end`, `border-start-width` / `border-end-width`, `text-align: "start"`, and logical corner radii.
- Explicitly pin `direction: "ltr"` on **physical-order islands** that must never mirror in RTL: time digits (`HH : MM : SS`), numeric coordinates, code/file paths, and physical gamepad diamond clusters (`LT`/`RT`, `X`/`B`).
- Never flip an RTL icon twice (`W120`): choose either `mirror-rtl: true` OR an explicit RTL rule, never both.
- For panel-scoped modals or split-screen overlays, use `@portal-host(space: local, clip: panel, modal: local)` and `@portal(to: &host)` without hardcoding `origin-x`/`origin-y` (`W108`). Assign `@input-seat(role)` on seat-scoped hosts so retirement cleanly closes only that seat's layers.

### Runnable Layout Exemplar (`grid` + `scroll_view` + 2× + RTL)

```fret
@fret(1)

style (.inspector-card) {
    width: 320px
    max-height: 240px
    min-height: 0px
    padding: 10px
    gap: 8px
    bg: #181c24
    border-width: 1
    border-color: #2d3544
    radius: 8px
}

style (.inspector-header) {
    flex-shrink: 0
    padding-bottom: 6px
    border-bottom-width: 1
    border-color: #2d3544
    align-items: "center"
    justify-content: "space-between"
    gap: 8px
}

style (.inspector-title) {
    min-width: 0px
    flex-grow: 1
    color: #f1f5f9
    font-size: 0.875rem
    line-height: "1.4x"
    text-align: "start"
}

style (.inspector-badge) {
    flex-shrink: 0
    min-height: max(20px, 0.75rem * 1.3 + 4px)
    padding-start: 6px
    padding-end: 6px
    align-items: "center"
    radius: 4px
    bg: #243045
}

style (.inspector-badge-text) {
    color: #93c5fd
    font-size: 0.75rem
    line-height: "1.3x"
}

style (.inspector-body) {
    min-height: 0px
    flex-grow: 1
}

style (.inspector-grid) {
    gap: 6px
    align-items: "center"
}

style (.field-label) {
    min-width: 0px
    color: #94a3b8
    font-size: 0.8125rem
    line-height: "1.4x"
    text-align: "start"
}

style (.field-value) {
    min-width: 0px
    min-height: max(24px, 0.8125rem * 1.4 + 4px)
    padding-start: 8px
    padding-end: 8px
    align-items: "center"
    border-start-width: 2
    border-color: #ef4444
    radius: 4px
    bg: #212733
    direction: "ltr"
}

style (.field-value-text) {
    min-width: 0px
    color: #e2e8f0
    font-size: 0.8125rem
    line-height: "1.4x"
}

export template LayoutExemplar {
    col {
        class: "inspector-card"
        row {
            class: "inspector-header"
            text("Transform") {
                class: "inspector-title"
                selectable: false
            }
            box {
                class: "inspector-badge"
                text("LOCAL") {
                    class: "inspector-badge-text"
                    selectable: false
                }
            }
        }
        scroll_view {
            class: "inspector-body"
            scroll-axis: "vertical"
            grid {
                class: "inspector-grid"
                columns: [minmax(88px, auto), 1fr]
                text("Position X") {
                    class: "field-label"
                    selectable: false
                }
                row {
                    class: "field-value"
                    text("-4.182 m") {
                        class: "field-value-text"
                        selectable: true
                    }
                }
            }
        }
    }
}
```

---

## 2. Single-Node Styling, `@style-facts`, `@visual-from` & Cascade Safety

### Replace Class Spaghetti with `@style-facts` + Nested Predicate Blocks
Fret evaluates every selector strictly against **one node** (no descendant combinators, no `:has()`). Instead of concatenating class strings or duplicating dozens of top-level `.foo.bar.baz:hover` rules:
- Declare typed module-level `@style-facts { variant: ButtonVariant; chosen: Bool }` and attach `@fact(variant, variant)` directly on the styled node. Choose custom fact names that do not collide with built-in descriptor facts (`selected`, `checked`, `open`, `disabled`).
- Keep all variants and pseudo-states inside **one nested `style (...)` block** so cascade order is immediately readable.
- Use `@class(key, cond)` only for optional boolean class toggles.
- Never mirror transient visual state (`hovered`, `focused`, animation progress) into `extern` / `DataStore` (`W128`).

### Project Controller State Immediately with `@visual-from`
When a headless controller owns selection, open, active, checked, mixed, or disabled-boundary state, **never re-derive it from stale external bindings or duplicate boundary checks in `.fret`**.
- Use `@visual-from(&ctrl, selected)` (or the controller's projected `data-*` attributes) on child indicators such as checkmarks, chevrons, active tracks, and stepper buttons.
- This guarantees zero 1-frame lag between an accepted receipt and host binding readback, and guarantees UI matches controller truth when editing drafts.

### Cascade Layers, State-Indicator Preservation & Focus-Ring Hygiene
- Cascade order is strictly `reset < base < components < overrides`. Library modules default to `components` and must never export `overrides`.
- **State-indicator preservation (`W112`, `W150`)**: `:hover` must NEVER overwrite `:focus-visible`, `:selected`, `:checked`, or `:drag-over` borders/rings. Exclude higher-priority states explicitly (`:hover:not(:disabled):not(:selected)`) or place higher-priority state rules later in the same block.
- **Tactile press (`W141`)**: any `:active` rule modifying `bg`, `border-color`, or transforms must reset `@transition(..., 0ms, "linear")`.
- **Focus-ring integrity (`W106`, `FRT-RT-009`)**:
  - In `@fret-ui/app`, use outward `ring-width: 2` + `ring-offset: 2` on solid/accent buttons (bypasses `clip-children` and keeps >= 3:1 contrast against accent fills), and clear any resting `inset-shadow-offset-x`/`y` to `0` whenever focus uses `inset-shadow-spread`.
  - In `@fret-ui/studio`, use physically snapped hard inset rings (`blur == 0`, `inset-shadow-spread: 2px`, `inset-shadow-offset-x: 0`, `inset-shadow-offset-y: 0`) inside dense rows; for opaque canvas widgets (`NodeGraph`, `TimelineEditor`), render the focus indicator as a sibling/overlay *after* the canvas so the canvas never paints over it.
- **Matched motion poses & idle quiescence (`W117`, `FRT-RT-008`)**: every animated overlay property (`opacity`, `scale-x/y`, `translate-x/y`) needs a matching `:starting` / `:ending` / `[data-state="closed"]` pose, and settled/paused widgets must drop to `WakeDemand::Parked` (0 idle redraws).

---

## 3. Controlled State, `<=>?` Ports, Typed `RowKey` & Component API Hygiene

- **Controlled / uncontrolled port forwarding**: use `<=>` for required writable bindings and `<=>?` (`value <=>? outer ?? local_state`) to forward a caller's read/write authority and commit policy cleanly without manual boilerplate. Verify every hop preserves read and write domains (`W126`, `W127`) and wire `using` write intents where the host arbitrates receipts.
- **Strict semantic typing**: use `export enum` (`PascalCase` cases) for component variants, sizes, tones, and item kinds; reserve lowercase string unions for intrinsic layout axes/directions (`"horizontal" | "vertical"`).
- **Stable retained identity (`W116`)**: key dynamic lists with typed `RowKey` (`for item in (items) key (item.id)`). Never include active/selected state or list index in a retained node `key`, or toggling selection destroys and rebuilds nodes, breaking focus, IME, and transitions.
- **Pure derived helpers**: pull formatting, clamping, and filtering expressions into pure module `fn` / `PureBlock` and compile-time `let` bindings (zero `DataStore` slot allocations).
- **Single-receiver composition**:
  - Use private `@part(...)` for controller attachments and `export @part(...)` for public styling endpoints (never two private `@part` annotations on one node, `W110`).
  - Expose `forward root: Props<Layout, Paint, A11y>` with exactly one `...root` receiver per active branch, placed on the **semantic host** callers expect to size/position.
  - When a focusable overlay `@part(trigger)` wraps a focusable custom child slot, set `focusable: false` on the wrapper to avoid double Tab stops (`W107`).
  - Deduplicate parallel heavy skins (e.g. inline vs popover color pickers, menu item rows) into `export(package)` internal templates instead of maintaining two 500-line copies.

### Runnable Controlled-State Exemplar (`@style-facts` + `<=>?` + `RowKey` + `fn`)

```fret
@fret(1)

export enum PillTone { Neutral, Accent }

export struct OptionItem {
    id: RowKey
    label: String
    disabled: Bool = false
}

@style-facts {
    tone: PillTone
    chosen: Bool
}

fn option_aria(label: String, chosen: Bool) -> String {
    chosen ? f"{label} (selected)" : label
}

style (.option-row) {
    min-height: max(28px, 0.875rem * 1.4 + 6px)
    padding-start: 10px
    padding-end: 10px
    gap: 8px
    align-items: "center"
    radius: 6px
    border-width: 1
    border-color: #334155
    bg: #1e293b
    cursor: "pointer"
    @transition(bg, 80ms, "ease-out")
    [tone=Accent] {
        border-color: #3b82f6
    }
    :hover:not(:disabled) {
        bg: #273449
    }
    [chosen=true] {
        bg: #1d4ed8
        border-color: #60a5fa
    }
    :active:not(:disabled) {
        bg: #1e40af
        @transition(bg, 0ms, "linear")
    }
    :focus-visible {
        ring-width: 2
        ring-offset: 2
        ring-color: #93c5fd
    }
    :disabled {
        opacity: 0.45
        cursor: "auto"
    }
}

style (.option-text) {
    min-width: 0px
    flex-grow: 1
    color: #f8fafc
    font-size: 0.875rem
    line-height: "1.4x"
}

export template OptionStack {
    param items: List<OptionItem> = [
        { id: "fast", label: "Fast Path" },
        { id: "quality", label: "High Quality" },
    ]
    param tone: PillTone = Neutral
    param inout selected: RowKey? = null
    state local_selected: RowKey = "fast"
    computed active_key: RowKey = selected ?? local_selected

    col {
        gap: 6px
        padding: 8px
        bg: #0f172a
        for item in (items) key (item.id) {
            base_button {
                @fact(tone, tone)
                @fact(chosen, active_key == item.id)
                class: "option-row"
                disabled: item.disabled
                aria-label: option_aria(item.label, active_key == item.id)
                on press => {
                    set local_selected = item.id
                }
                text(item.label) {
                    class: "option-text"
                    selectable: false
                }
            }
        }
    }
}
```

---

## 4. Fret ≠ CSS/HTML Hard Divergences (Top Traps to Avoid)

| Trap | Why it breaks in Fret | Required pattern | Guard |
| --- | --- | --- | --- |
| `aria-hidden: true` on visible icon/badge/HUD overlay | Maps to `SemanticsFlags::HIDDEN` and **suppresses painting of the entire subtree** (0 pixels!) | Never set static `aria-hidden: true` on visible decorative chrome | `W142`, `FRT-RT-013` |
| Assuming `text` inherits parent `color` | `text` nodes do NOT inherit `color` from ancestors (defaults to black on dark backgrounds) | Always set `color` explicitly on `text` or consume a `context` token | `W139` |
| Putting `selectable`, `wrap`, or editor options inside `style (...)` | Node-only properties are silently ignored inside `style` blocks | Declare `selectable: true|false` directly on the node (`false` on chrome, `true` on diagnostics/errors/logs/IDs) | `W145`, `W146` |
| Unconditional `labelled-by` + static `aria-label` | AccessKit prioritizes `label` while browsers prioritize `aria-labelledby`, diverging on live title updates | Choose one active naming source (or make them mutually exclusive) | Craft lint |
| Passing `0.55` to a `0..100` `ProgressBar` | Renders as `1%` instead of `55%` | Match the component's documented scale (`0..100` vs `0..1`) | `W147` |
| Using lowercase bare names for enum variants | `size != icon` fails to match `ButtonSize::Icon` and can silently turn branches into dead code | Always qualify `PascalCase` variants (`ButtonSize::Icon`, `DialogPresentation::Embedded`) | `W138` |
| Static `DataStore` paths for hover/focus | Triggers store churn on every pointer move | Keep transient visual states in pseudo-states, `@style-facts`, `@visual-from`, or paint-only motion | `W128` |
| Missing `export(package) style` on cross-file package styles | Component rules stay module-private and silently drop styles in sibling templates | Export shared package styles with `export(package) style (...)` | `W140` |

---

## 5. Pre-Ship Verification Checklist for Component Rewrites

1. Format & strict lint: `fret fmt <file>` and `fret check <file> --builtin --deny-warnings`.
2. Preview & oracle audit: `fret preview <file> --builtin --check --backend cpu --format json` across Light, Dark, High Contrast, RTL (`--rtl`), and 2× text scale (`--text-scale 2`).
3. Official registry parity: mirror every `registries/` edit byte-for-byte into `kits/fret-ui-assets/assets/` and run `parity`, `craft_lints`, behavioral `registries` tests, and affected GPU goldens (`pixel_goldens` / `dynamic_state_goldens`), visually inspecting rendered PNGs.
