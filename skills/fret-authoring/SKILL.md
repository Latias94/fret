---
name: fret-authoring
description: Author, edit, theme, and validate declarative `.fret` (KDL v2) UI files for Fret without syntax errors, invented properties, or broken hot-reload state. Use whenever creating or modifying `.fret` templates, themes, styles, animations, or bindings.
---

# Fret `.fret` Authoring Skill

Follow these exact rules whenever creating or editing `.fret` UI assets. Full normative reference: `docs/fret-language-spec.md`.

## 1. Non-Negotiable KDL v2 Syntax Rules (Avoid KDL v1 Mistakes!)

1. **Booleans & null ALWAYS start with `#`**: `#true`, `#false`, `#null` (NEVER bare `true`/`false`/`null`).
2. **Hex colors MUST be quoted**: `"#18181b"`, `"#77f5dfcc"` (NEVER bare `#18181b`).
3. **Units and durations MUST be quoted or type-annotated**: `"50%"`, `"100vw"`, `"1.5rem"`, `"180ms"`, `"0.2s"`, `"safe-top+12"`, or `(pct)50`, `(ms)180` (NEVER bare `180ms`, `50%`, `16px`).
4. **Durations in `transition`/`animation` MUST carry a unit**: `"180ms"` or `(ms)180` or `"0.2s"` — bare `180` is rejected!
5. **Tokens are bare identifiers starting with `$`**: `$surface.raised`, `$accent.primary`, `$ns::token` (quoting `"$accent"` makes it a literal string, NOT a token reference).
6. **Comments use `//` or `/* ... */` or `/-`** (NEVER `#` comments).

## 2. Architecture & State Preservation Checklist

- Assign explicit `id="..."` to interactive nodes and `key="..."` to every `for` loop. Reload carries focus, drafts, scroll, and gestures across compatible keyed matches. Keep the tag and write bindings stable when preserving a session.
- Declare `host_slot id="..."` or register a custom tag at Rust attachment points. Use `DataStore` to update blueprint-bound properties. [Tree ownership](../../docs/adr/0003-fret-kdl-grammar-and-hot-reload.md#3-tree-ownership)
- **Keep animations strictly in paint/transform**: Only animate `opacity`, `background`/`bg`, `border-color`, `color`/`text-color`, `tint`, `translate-x`, `translate-y`, `scale-x`, `scale-y`, `rotation`. Never animate layout properties like `width`/`height`/`padding`.
- **Declare `transition` and `animation` inside `style` blocks only** (never inline on template elements). `cue-hover`/`cue-focus`/`cue-click`/`cue-disabled` work in both `style` blocks and inline.
- **Keep sensory feedback in `cue-*`**, never in `on-click` actions, so audio/haptics never pollute Undo stacks.
- **Use logical edges (`padding-start`/`padding-end`, `margin-start`/`margin-end`)** for RTL-ready layouts, reserving `-left`/`-right` only for directional HUD elements (e.g., minimap/compass).
- Use real widget tags and explicit `part` names for behavior. Compose controls through named or scoped slots, forward caller properties with `...rest`, and wire labels and error descriptions with `labelled-by` / `described-by`.
- Combine registries by importing each catalog and its theme with the same alias. Trusted root documents can select a layer with `theme dark color-scheme=dark`; use the shared `$env.color-scheme` rather than a separate theme state per registry.

## 3. Canonical Tokens & Valid Built-In Tags

- **Prefer the 36 Canonical Semantic Tokens** for reusable styles/components:
  - `surface.{base, raised, elevated, overlay, input}`
  - `text.{primary, secondary, muted, disabled, on-accent}`
  - `accent.{primary, hover, active, subtle}`
  - `border.{subtle, default, strong, focus}`
  - `status.{info, success, warning, danger}`
  - `space.{xs, sm, md, lg, xl}`
  - `radius.{sm, md, lg, pill}`
  - `font.{ui, mono, size-sm, size-md, size-lg}`
- **Built-in tags** include `box`, `host_slot`, `scroll_view` (`scroll-view`), `text`, `button`, `text_input` (`text-input`), `sprite`, `nine_slice`, `icon`, `viewport`, and `custom`. Register `fret_base::CONTROL_TAGS` for authored controls such as `toggle`, `select`, `drag_number`, `slider`, `tabs`, `tree_view`, `menu`, `split_pane`, and `scroll_bar`.
- **Flow directives**: `if "{cond}"`, `for item="row" in="{list}" key="id"`, `use "<Template>"`, `slot "<name>"`.
- **Do NOT invent non-existent props**:
  - `nine_slice` / `sprite` use `texture="{...}"` (alias `atlas`), `uv="{...}"`, `nine-slice="{...}"` (NOT `sprite="..."`).
  - Focusability is automatic on interactive tags or set via `focusable=#true` and `tab-index=0` (NOT `focus-nav="auto"`).

## 4. Minimal Valid `.fret` Skeleton

```kdl
import "theme.fret"

state "search_query" ""
computed "has_query" "{search_query != ''}"

keyframes "pulse" {
    at 0.0 { opacity 0.6; }
    at 1.0 { opacity 1.0; }
}

style ".card" {
    flex-direction "column"
    padding $space.md
    gap $space.sm
    bg $surface.raised
    border-width 1
    border-color $border.default
    radius $radius.md
    transition bg "160ms" ease-out
}
style ".card:hover" { bg $surface.elevated; }
style ".card:focus-visible" { border-color $border.focus; }

template "Panel" {
    box id="root" class="card" {
        text id="heading" value=(t)"panel.title" color=$text.primary font-size=$font.size-lg
        text_input id="search" bind:value="{search_query}" commit="change"
        button id="confirm" label="Apply" on-click="panel.apply" cue-click="sfx/click.wav" haptic="light"
    }
}
```

## 5. Self-Verification Before Finishing

After writing or editing `.fret` files in a Fret repository, always validate them through Fret's real parser/tests:
- Check existing example/test harnesses:
  - `cargo test -p fret-data`
  - `cargo run -p fret-host --example live_hud -- --headless-input` (for HUD edits)
  - `cargo run -p fret-wgpu --example embedded_3d_sandbox -- --headless` (for sandbox HUD edits)
- If a parse or validation error occurs, inspect the exact `SourceSpan { file_id, start, len }` reported by `fret-data` and fix the offending KDL token directly.
