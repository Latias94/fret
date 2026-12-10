---
name: fret-authoring
description: Author, rewrite, format, and validate @fret(1) modules, component skins, layouts, typed bindings, and source patches against Fret's frozen language specification, Taffy layout model, and pinned control descriptors.
---

# Fret `@fret(1)` Authoring & Best Practices

Start every module with `@fret(1)` on its own logical line. Use `fret docs <tag>` for live effective properties, ports, events, parts, and projections; use `fret check <file> --schema-json` for the pinned schema; pass `--builtin` when importing official `@fret-ui/*` packages.

## Reference Map

- **[Layout & DSL best practices](references/best-practices.md)** — authoritative playbook for Taffy layout (`grid`, `row`, `col`, `stack`, `scroll_view`), 2× scaling, RTL, `@style-facts`, `@visual-from`, `<=>?` / `using` ports, `fs_simple` fast paths, and Fret-vs-CSS divergences.
- **[Frozen `@fret(1)` EBNF & schema quick reference](references/ebnf-quickref.md)** — grammar fragments, naming rules, and pinned schema enum tables.
- **[Complete App, Studio & Game HUD recipes](references/recipes.md)** — end-to-end runnable templates.
- **[Visual comparison workflow](references/figma-mcp-workflow.md)** — comparing design references with `fret preview --check` and `fret mcp`.

## Modern `@fret(1)` Idiomatic Exemplar

Every new or rewritten component should follow this shape: typed `export enum` variants, `@style-facts` + nested predicate blocks, single-node selectors, `min-width: 0px` / `flex-shrink: 0` layout hygiene, `rem` + `"<ratio>x"` line-height, explicit `color` on `text`, and `forward root: Props<...>`.

```fret
@fret(1)

export enum ActionTone { Quiet, Strong }

context ink_primary: Color = #f1f4fb

action save_panel() = "settings.save"

@style-facts {
    tone: ActionTone
}

style (.panel-grid) {
    width: 360px
    padding: 12px
    gap: 10px
    bg: #1b2029
    radius: 8px
    border-width: 1
    border-color: #2f3847
}

style (.panel-label) {
    min-width: 0px
    color: #c8d2e3
    font-size: 0.875rem
    line-height: "1.4x"
}

style (.action-btn) {
    min-height: max(32px, 0.875rem * 1.4 + 10px)
    padding-start: 12px
    padding-end: 12px
    gap: 8px
    align-items: "center"
    justify-content: "center"
    radius: 6px
    bg: #2a3240
    border-width: 1
    border-color: #3d485c
    cursor: "pointer"
    @transition(bg, 80ms, "ease-out")
    [tone=Strong] {
        bg: #2563eb
        border-color: #3b82f6
    }
    :hover:not(:disabled) {
        bg: #343e50
    }
    [tone=Strong]:hover:not(:disabled) {
        bg: #1d4ed8
    }
    :active:not(:disabled) {
        bg: #222a36
        @transition(bg, 0ms, "linear")
    }
    :focus-visible {
        ring-width: 2
        ring-offset: 2
        ring-color: #60a5fa
    }
    :disabled {
        opacity: 0.5
        cursor: "auto"
    }
}

style (.action-caption) {
    flex-shrink: 0
    font-size: 0.875rem
    line-height: "1.4x"
    text-box-trim: "cap-alphabetic"
}

template ActionButton {
    param label: String = "Save"
    param tone: ActionTone = Quiet
    event activate()
    forward root: Props<Layout, Paint, A11y>
    consume ink_primary as ink

    base_button &control ...root {
        @fact(tone, tone)
        class: "action-btn"
        aria-label: label
        on press => emit self::activate()
        text(label) {
            export @part(caption)
            class: "action-caption"
            color: ink
            selectable: false
        }
    }
}

export template SettingsPanel {
    grid {
        class: "panel-grid"
        columns: [minmax(120px, auto), 1fr]
        align-items: "center"
        provide ink_primary: #ffffff
        text("Workspace profile") {
            class: "panel-label"
            selectable: false
        }
        ActionButton &save_btn(label: "Save changes", tone: Strong) {
            on activate => emit save_panel()
        }
    }
}
```

## Core Rules (Always Apply)

1. **Layout (Taffy Flexbox, Grid & Stack)** — Prefer flat trees: `grid { columns: [minmax(120px, auto), 1fr] }` for aligned key/value rows, `row`/`col` for linear axes, `stack` for overlays. Remember `box` defaults to horizontal layout (`col` for vertical). Put `min-width: 0px` on flexible/truncating horizontal children, `min-height: 0px` on constrained vertical/scroll containers, and `flex-shrink: 0` on icons, badges, dividers, and headers. Bound popup lists with `max-height` + `placement-size: "fit-available-main"` + a dedicated inner `scroll_view` (never fixed `height`, never `overscroll-behavior` on non-scrollers).
2. **2× Text Scale & RTL** — Use `rem` font sizes with `"<ratio>x"` line-height (`W143`) and `min-height: max(base_px, font_rem * ratio + pad)` so rows grow cleanly at `--text-scale 2`. Use logical properties (`padding-start/end`, `border-start-width`, `text-align: "start"`, logical radii) and lock physical islands (`direction: "ltr"`) for time digits, code paths, and physical gamepad clusters.
3. **Single-Node Styling & Fast Paths** — Fret forbids `:has()` and descendant combinators. Drive cross-node visual state with `@style-facts` + `@fact(name, expr)` and `@visual-from(&ctrl, attr)` rather than string-concatenated classes or `DataStore` transient state (`W128`). Use nested predicate blocks inside `style (...)` rules, keep `:active` at `0ms` (`W141`), never let `:hover` override `:focus-visible` / `:selected` / `:checked` / `:drag-over` (`W112`/`W150`), and keep node trees flat to stay on `fs_simple`.
4. **Headless Ownership & Controlled Ports** — Controllers in `fret-base` own interaction, focus, receipts, and boundary clamping; skins project controller state via `@visual-from` and `data-*` attributes instead of duplicating boundary checks. Use `<=>` / `<=>?` (`value <=>? outer ?? local_state`) and `using` for controlled writes (`W126`/`W127`), `export enum` (`PascalCase`) for semantic variants, stable typed `RowKey` for `for ... key (...)` (`W116`), and `export(package)` helpers to share structure across related skins.
5. **Fret ≠ CSS/HTML Divergences** — Never put static `aria-hidden: true` on visible decorative chrome (it maps to `SemanticsFlags::HIDDEN` and paints 0 pixels, `W142`/`FRT-RT-013`). `text` nodes do not inherit `color` (`W139`). `selectable` and editor options are node properties, not `style` properties (`W145`/`W146`); default interactive chrome to `selectable: false` and diagnostic/error/log/ID text to `selectable: true`. Avoid unconditional static `aria-label` alongside `labelled-by`.

## Validate & Edit Workflow

```sh
fret fmt panel.fret
fret check panel.fret --entry SettingsPanel --builtin --deny-warnings
fret preview panel.fret --entry SettingsPanel --builtin --check --backend cpu --format json --out panel.png
```

Pass `--data` for host fixtures. For official registry edits, mirror `registries/` byte-for-byte into `kits/fret-ui-assets/assets/` and verify `parity`, `craft_lints`, and affected GPU goldens. For typed source patches (`PatchOp`), pin declaration, baseline, and expected old value, inspect `fret mcp` `patch_sandbox` + `preview_check`, and publish with explicit writable files.
