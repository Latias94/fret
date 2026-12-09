---
name: fret-authoring
description: Author, format, and validate @fret(1) modules, component skins, typed bindings, and source patches against the project's pinned descriptors.
---

# Fret authoring

1. Start the module with `@fret(1)` on its own logical line. Use `fret docs <tag>` for the effective properties, ports, events, parts and projections. Resolve imports with the project's lock and asset provider. `--builtin` supplies the embedded App, Studio and icon packages.
2. Use the [syntax quick reference and specification map](references/ebnf-quickref.md) when declaring types, events, slots, motion or bindings. Start from the [App, Studio or Game HUD recipes](references/recipes.md) for complete modules. For a Figma reference, follow the [visual comparison workflow](references/figma-mcp-workflow.md).
3. Format the module, check it with the host's package and descriptor inputs, and preview the supported states. Read the reported coverage and inspect the pixels and semantics for the states the change affects.

## Compose a skin

```fret
@fret(1)

enum Tone { Quiet, Strong }
context caption_color: Color = #ecf2fb

action save() = "settings.save"

@style-facts {
    tone: Tone
}

style (.save) {
    bg: #303644
    [tone=Strong] {
        bg: #224f91
    }
}

template SaveButton {
    param tone: Tone = Quiet
    event activate()
    forward root: Props<Layout, Paint, A11y>

    base_button &control {
        @fact(tone, tone)
        ...root
        class: "save"
        aria-label: "Save settings"
        on press => emit self::activate()
        text("Save settings") {
            export @part(caption)
            consume caption_color as ink
            color: ink
        }
    }
}

export template Settings {
    col {
        provide caption_color: #fff
        SaveButton &save_button(tone: Strong) {
            root {
                width: auto
            }
            on activate => emit save()
        }
    }
}
```

- Use PascalCase enum cases and snake_case event keys such as `open_change`. Use kebab-case for properties, parts, slots and classes. Name a handle before the actuals. Put node directives, `export @part(...)` and `...root` on the head or before the first child. `@part(trigger)` wires a private controller attachment. `export @part(caption)` grants a public style endpoint.
- Use named template actuals and `root { ... }` for granted fixed overrides. Give each live branch one `...root` receiver. An omitted or modifier-only call body keeps fallback content. `Card() {}` supplies an empty default slot. Style predicates refine one node, and local `style` sheets scope to their module. Use `@class(key, condition)` for conditional membership.
- Use `value: expr` to read, `<=>` for a verified writer and `<=>?` to forward a port's supplied mode and commit policy. `value <=>? outer ?? inner ?? local_state` walks the chain to the first supplied slot. A connected null retains its writer and may display a fallback. Put handler writes in `set` or `emit write_intent(...)` and drive acceptance-dependent UI from host receipts.
- Declare nominal `context`, `keyframes` and `theme` symbols and reference them by bare name, including qualified imports. Use `export(package)` for helpers shared within one package and `import { A, b as c } from "module.fret"` for selected symbols. Use `///` for API docs and `@deprecated(note: "Use Caption")` on declarations being retired.
- Use `Size` for a length or `auto` and `List<TrackSize>` for grid tracks. Key collection rows by `RowKey` and carry an opaque generic value in a typed envelope. Indexing yields nullable results. Use a pure `fn` or a `PureBlock` with one tail expression for derived values. Choose absent, positional or named-field payloads and use a handler `match` for typed variants.
- Use `rich_spans` and `span` for structured text, or `t(..., inline: { ... })` for localized inline placements. Put `@animation(restart: seq, ...)` and `@focus { request: seq }` on retained nodes for discrete settled impulses. Use a bounded `Duration` expression in `delay`, including row-index offsets.
- Note Fret semantics that differ from CSS/HTML: `aria-hidden: true` maps to `HIDDEN` and suppresses painting (never put static `aria-hidden: true` on visible decorative chrome; enforced by `W142` and `FRT-RT-013`), `text` nodes do not inherit `color` from parents (`W139`), `selectable` and editor options belong on nodes rather than inside `style (...)` (`W145`/`W146`), and scalable `rem` text should use `"<ratio>x"` multipliers for `line-height` (`W143`).

## Validate and edit

Save the example as `panel.fret` and use the same entry, fixtures and packages in each command.

```sh
fret fmt panel.fret
fret check panel.fret --entry Settings --builtin --deny-warnings
fret preview panel.fret --entry Settings --builtin --check --backend cpu --format json --out panel.png
```

Pass `--data` for host fixtures. Exercise host-owned interactions with the real controller and host. For a `PatchOp`, pin the physical declaration, baseline and expected old value or absence. Inspect the `fret mcp` `patch_sandbox` draft and its `preview_check` report. Rebuild stale candidates from current bytes and publish approved edits with explicit writable files.
