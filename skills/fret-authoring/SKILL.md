---
name: fret-authoring
description: Author, format, and validate Route Omega @fret(1) modules, fret.toml manifests, typed skins, tokens/themes, layouts, and Mod overrides.
---

# Fret authoring (Route Ω `@fret(1)`)

1. Start every module with `@fret(1)` on line 1 and anchor packages with exact lowercase `fret.toml` (`role = "library" | "app" | "mod"`, paired with `fret.lock`). See the frozen `docs/fret-language-spec.md` and `docs/fret-pkg-abi-spec.md` specifications in the repository.
2. Consult the [Route Ω syntax quick reference](references/ebnf-quickref.md) for the closed 22 reserved words, 6 layout primitives, single-slot `Size` algebra, 17 parenthesized `@` directives, two-level `Secret<T>` rules, and `fret.toml` `[lints]`. Start from the [App, Studio and Game HUD recipes](references/recipes.md) for complete idiomatic modules. For a Figma reference, follow the [visual comparison workflow](references/figma-mcp-workflow.md).
3. Format modules with `fret fmt`, validate with `fret check` (honoring `fret.toml [lints]` / `[workspace.lints]`), check Mod ABI compatibility with `fret semver-check`, and visually verify pixels and semantics with `fret preview --check`.

## Compose a Route Ω component and skin

```fret
@fret(1)

export enum Tone { Quiet, Strong }

export tokens UiTokens as ui {
    surface: {
        quiet: Color = #303644
        strong: Color = #224f91
        strong_hover: Color = #2d62b0
    }
    ink: {
        on_accent: Color = #ecf2fb
    }
    space: {
        md: Length = 12dp
    }
    radius: {
        md: Length = 6dp
    }
}

action save() = "settings.save"

export skin SaveButtonSkin(tone: Tone) -> Skin<Layout, Paint> {
    pad_x: $ui.space.md
    h: 36dp
    bg: tone == .Strong ? $ui.surface.strong : $ui.surface.quiet
    radius: $ui.radius.md
    when .hover && !.disabled {
        bg: $ui.surface.strong_hover
    }
}

export component SaveButton(
    tone: Tone = .Quiet,
    ...root: Props<Layout, Paint, A11y>,
) wraps Button {
    event activate()

    row &control(
        skin: SaveButtonSkin(tone: tone),
        align_x: .center,
        align_y: .center,
        a11y_label: "Save settings",
    ) {
        ...root
        export part surface: Skin<Paint>
        on press => emit self::activate()

        text("Save settings", color: $ui.ink.on_accent) {
            export part caption: Skin<Paint, Typography>
        }
    }
}

export component Settings() {
    col(w: 1fr, pad: 16dp, gap: 12dp) {
        SaveButton &save_button(tone: .Strong) {
            on activate => emit save()
        }
    }
}
```

- **Six unique layout topologies**: `row`, `col`, `flow`, `grid`, `stack`, and `frame` (`display: .auto | .none | .contents`). Never use CSS-like `layer`, `style (.class)`, `@style-facts`, `flex-direction`, or `$(token)` syntax.
- **Single-slot `Size` algebra & logical edges**: Use `w`/`h` with `fit`, `fill`, `1fr`, `%`, `dp`/`px`/`rem`, `clamp(min, val, max)`, or `calc(...)` instead of competing `min-width`/`width`/`max-width`. Prefer logical `pad_start`/`pad_end`/`margin_start`/`margin_end` for native RTL support.
- **Typed `tokens`, `theme for`, and pure-static `skin`**: Read tokens with `$alias.group.key` (never `$(...)`). Derive themes via `theme dark for UiTokens { ... }` and scope them lexically via `@theme(apply: dark)`. Author pure-static state styles inside `skin` with `when .hover && !.disabled` (canonical `PseudoState`).
- **Components, `@wraps`, and `export part`**: Declare reusable UI with `component Name(...) wraps Controller` (not `template`). Grant caller overrides with `...root: Props<Layout, Paint, A11y>` and publish Mod-safe customization hooks with `export part name: Skin<Paint, Typography>` (strictly subset-checked via `E412`).
- **Bindings & privacy**: Use `prop: expr` (read), `prop <=> writable` (required two-way), and `prop <=>? optional_link` (optional forwarding). Keep sensitive strings inside `Secret<String>` (never branch, size intrinsically, or pick colors/keys on `Secret` values -> `E501`; never nest `Secret<Secret<T>>` -> `E506`).
- **Motion, overlays, and i18n**: Use `keyframes`, `choreo` (`phase: .enter | .exit`), `@portal(to: &root)` + `@anchor_to(...)`, `split_scope`, `@container`, `f"{value:.2}"` (`E210`), `rich_text(rich([span(...)]))`, and `t("key", args: { ... }, inline: { ... })`.

## Validate, format, and check ABI compatibility

```sh
fret fmt src/settings.fret
fret check --deny-warnings
fret build
fret semver-check --baseline baseline.abi.json
fret preview --entry Settings --check --backend cpu --format json --out panel.png
```
