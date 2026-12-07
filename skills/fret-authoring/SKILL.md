---
name: fret-authoring
description: Author and validate .fret modules, component skins, typed bindings and scoped source edits against the project descriptors.
---

# Fret authoring

Start each module with `@fret(1)` on its own logical line. It selects the grammar. In a tag descriptor, `schema: 1` identifies the JSON shape. Resolve package imports, types, events and grants against the project's pinned inputs. The [language specification](../../docs/fret-language-spec.md) defines the grammar and includes complete App, Studio and HUD examples.

## Compose a panel

```fret
@fret(1)
import "@fret-ui/app/components/button.fret" as app
import "@fret-ui/studio/components/split_panel.fret" as studio
theme dark @theme(palette: "dark") {
    import "@fret-ui/app/themes/dark.fret" as app
    import "@fret-ui/studio/themes/dark.fret" as studio
}
action save() = "editor.save"

export template Editor {
    state split: Number = 0.35
    studio::SplitPanel(ratio <=> split) {
        slot first { text("Scene") { width: 120px; height: 32px } }
        slot second {
            app::Button &save_button(label: "Save", variant: secondary, size: sm) {
                root { flex-grow: 1 }
                style (::part(caption)) { color: #fff }
                on activate => emit save()
            }
        }
    }
}
```

Use named actuals on template calls and put the handle before them, as in `app::Button &save_button(label: "Save")`. An omitted slot uses its default in the template's scope. An explicitly empty slot supplies zero nodes. Supplied content keeps caller scope. In a package entry point, `export import "components/button.fret"` republishes the module's public declarations, sheets and tokens. [App entry](../../registries/fret-ui-app/index.fret) | [Studio entry](../../registries/fret-ui-studio/index.fret)

## Define a skin and its public surface

```fret
@fret(1)
export enum Tone { quiet, strong }
export enum Notice { Ready, Failed(String) }
export struct SaveResult { notice: Notice }

@style-facts { tone: Tone }
style (.save) {
    bg: #303644
    [tone=strong] { bg: #224f91 }
    :hover:not(:disabled) { color: #fff }
}

export template SaveButton {
    param tone: Tone = quiet
    event activate()
    forward root: Props<Layout, Paint, A11y>
    base_button &control @fact(tone, tone) ...root {
        class: "save"
        on press => emit self::activate()
        text("Save") export @part(caption)
    }
}
```

Enums have unit or single-payload cases. In `match (notice) { Ready => "Ready", Failed(reason) => reason }` the binder lives only in its arm. Struct fields are closed and typed. `@style-facts` declares a module-private vocabulary. `@fact` publishes a typed value on the node that a selector tests.

Use `|` to group cases in either form of `match`. A structural arm can continue a pattern on the next line. Keep the arm's opening `{` on the line with `=>`.

```fret
match (status) {
    Status::Pending |
    Status::Running => { text("Active") }
    _ => { text("Idle") }
}
```

- Put defaults in `reset`, `base`, `components` or `overrides`, in increasing order. A bare `style` defaults to `components` unless its module or enclosing layer specifies one. Libraries can export rules up through `components`. A nested predicate refines the **same node**. Within a layer, shared, node-local and instance styles rank in that order, then base versus refined predicates and stable source order. Fixed properties and explicitly granted fixed caller overrides follow styles.
- Give every live branch exactly one `...root` receiver for `forward root: Props<...>`. The caller's `root { ... }` admits only fixed one-way properties in the intersection of grants. `@part(trigger)` wires private controller behavior. `export @part(caption)` publishes a style endpoint. Use `style (&save_button::part(caption))` in the handle's scope or `style (::part(caption))` inside the call. Forward one public hop with `export @part(footer = inner-footer, styles: [paint])`. [App Button](../../registries/fret-ui-app/components/button.fret)
- Choose `row`, `col`, `grid` or `spacer` for their layout defaults. Each lowers to one retained box. Use `box { display: "contents" }` for a static grouping with lexical ownership and no box, paint or focus target. Compose **1 Primary + N Decorators** with `@attach-to(&target)`. Observers share settled facts. A decorator claiming `@attach-to(&target, route: context)` needs the unique grant on that route.

## Bind values, events and focus

- `value: expr` reads. `value <=> target using blur` needs a verified writer. Use `param inout` and `value <=>? outer ?? inner ?? local_state` to forward across wrappers. The chain skips omitted slots and keeps the first supplied slot's writer and commit policy. A connected null can display a later value while retaining the caller's writer. A final local `state` supplies its own writer when both parameters are omitted. Grouping parentheses are optional. `param inout!` requires a writer. [Studio SplitPanel](../../registries/fret-ui-studio/components/split_panel.fret)
- `items[i]` and `map[key]` return `T?`. Use `Int` or `u64` for zero-based list and vector indices, and `String` for `Map<T>` keys. Missing keys and out-of-range indices yield `null`. Vector channels return `Number?`. Coalesce or match the result before using it at a nonnullable port.
- Write `on press => emit self::activate()` to raise a declared template event. For a value-bearing event, `on select(item) => emit choose(item)` binds the payload in that handler. Declare `action choose(RowKey)` for the host boundary. In a handler block `set` stages local writes and `emit write_intent(target, value)` proposes a host write. A fault rejects the batch. Drive acceptance-dependent UI from the host's returned state.
- Put `@focus { right: &next; left: block; unavailable: auto }` in the retained node's body for explicit directional navigation. Neighbors must be eligible in the current seat, surface and modal scope. One primary owns activation and focus. A decorator can add a description to the primary's ARIA relations.
- Use `for item, idx in (items) key (item.id)` when both binders are needed. `idx` is zero-based in the rendered slice and changes on reorder. The compiler derives structural keys for branches, match cases, slots and loops under their proved owner. Keep business keys stable. Use `@key("id")` to distinguish ambiguous structural sites and `@anchor("id")` for source edits.

## Windowed data and reflected edits

Pair viewport `@virtual(adapter: "rows")` with `for item, idx @virtual(adapter: "rows", capacity: 32, overscan: 4) { text(item.label) }` for a row adapter whose items expose `label`. Overscan fits inside capacity. For a grid, pair a `cells` viewport with `for cell @virtual(adapter: "cells", rows: 8, cols: 12)`. `VirtualCell<T>` carries `row_key`, `col_key`, source indices, `region` and `value`. The ordered key pair identifies the cell across reorders. Frozen bands and pins count toward the window. Rebinding a pooled slot revokes stale gestures and edit receipts.

Inspect each reflected `row.channels` value as `Consensus<T>`. Match `Same(v)`, `SameNull`, `Mixed` and `Unavailable(reason)` separately. Keep write eligibility independent of the displayed value. A selection can agree on null or contain several distinct values.

## Motion, text and paint

- A `choreography flow(phase)` observes a finite unit enum. Inside it, `from Hidden -> Open { &panel { play "fade_in" duration: 120ms curve: "ease-out" } }` targets declared keyframes on a unique handle. First observation establishes the resting state. Use `phase: enter` or `phase: exit` as bare keywords. `handoff: wait-exit` delays enters and cues until finite exits settle.
- Use quoted names in `play "ui::fade_in"`, `@animation(frames: "ui::fade_in", track: "entry", duration: 120ms, curve: "ease-out")` and `@theme(apply: "ui::dark")`. A local declaration can be private. Export imported keyframes and themes from their defining modules, and use `export import` for each hop exposed through a package entry. Directive readers also fix the quoting of closed choices. Use `phase: "exit"` in `@animation`, `route: "focus"` in `@shortcut`, and `scope: "remember"` in `@focus`. `@attach-to(&target, route: context)` and `@focus { unavailable: block }` take bare values.
- Put a keyframe `emit` only in `to` or `100%`. Declare the no-payload action in the keyframes' module and grant its host ID to the mount. Use `@cue(...)` for decorative markers. Reduced motion settles the destination and delivers pending terminal actions while skipping decorative cues.
- Mark a local panel with `@portal-host(space: local, clip: panel, modal: local)` and present a descriptor-approved node with `@portal(to: &panel)`. Placement uses the host's coordinates and clip. Lexical bindings stay with their owner and dismissal follows the logical opener.
- In `rich_text(t("hud.hold", inline: { key: input_prompt(ultimate, seat: hud) }))`, declare the `key` inline slot in the catalog and provide localized alt text in the prompt descriptor. The translation orders text and Parley `InlineBox` placements for both rendering and accessible reading.
- Use hex sRGB literals, `oklch(0.8, 0.15, 55deg)` or `linear_rgba($(env.hdr-headroom), 0.12, 0.04, 1)`. HDR components survive to presentation. `width: min(100% - 16px, 420px)` preserves the percentage basis in `Length::Calc` until layout. For a numeric presentation fault, `(hp / hp_max) recover 0` or `safe_div(hp, hp_max, 0)` evaluates the fallback lazily.
- `clip-path: polygon([0%, 0%], [100%, 0%], [50%, 100%])` takes three to eight strictly convex vertices in perimeter order. Either winding is valid. Use pixels or percentages of the untransformed box and keep the resolved polygon nondegenerate.

## Schema quick reference

The CLI project schema version `1` identifies its schema report. Consult `fret docs <tag>` for that tag's effective properties, ports, events, parts and projections.

| Scope | Property | Kind | Enum values |
| --- | --- | --- | --- |
| general | `flex-wrap` | `enum` | `wrap`, `nowrap`, `wrap-reverse` |
| general | `align-items` | `enum` | `start`, `center`, `end`, `stretch`, `baseline` |
| general | `white-space` | `enum` | `normal`, `nowrap`, `pre`, `pre-wrap`, `pre-line` |
| general | `aria-hidden` | `bool` | — |
| general | `clip-children` | `bool` | — |
| general | `pointer-filter` | `enum` | `pass`, `stop`, `stop-scroll`, `ignore-self`, `ignore-tree` |
| `tree_view` | `row-template` | `text` | — |

## Validate and publish

Use the project CLI with the same asset provider and descriptor registrations as the host. For an entry using the embedded App or Studio packages:

```sh
fret check panel.fret --builtin --deny-warnings
fret preview panel.fret --builtin --check --backend cpu --format json
```

Inspect diagnostics at the reported source revision and check layout, semantics and pixels. Supply host fixtures with `--data` for preview. Test host-owned interactions in the host. For a Rust controller, follow the [custom control cookbook](../../docs/custom-controls-cookbook.md).

For a `PatchOp`, pin the baseline and old value or absence at the physical declaration site. Sandbox the batch, inspect all affected projections and session changes, then pass the sandbox approval and explicit writable files to the CLI publication command. Rebuild a stale candidate from current bytes. MCP `patch_sandbox` keeps drafts in memory. For exact CLI and MCP parameters, see the [CLI guide](../../kits/fret-cli/README.md).
