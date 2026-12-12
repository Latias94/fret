---
name: fret-authoring
description: Author, rewrite, format, and validate @fret(1) modules, fret.toml manifests, typed skins, layouts, tokens/themes, Secret fields, and Mod overrides against Fret's frozen v1 specifications and pinned control contracts.
---

# Fret `@fret(1)` Authoring & Best Practices

Start every module with `@fret(1)` as its first non-trivia line, rooted by an exact lowercase `fret.toml` (`E601`). Use `fret docs <symbol>` for live properties, ports, events, parts, and control contracts; use `fret check --schema-json` for the pinned schema; pass `--builtin` when resolving official built-in UI packages (`@fret_ui/*` in `@fret(1)` package manifests; legacy `@fret-ui/*` in pre-cutover CLI commands).

## Reference Map

- **[Layout & DSL best practices](references/best-practices.md)** — authoritative playbook for the 6 layout topologies (`row`/`col`/`flow`/`grid`/`stack`/`frame`), single-slot `Size` algebra, `split_scope`, `@container`, `@anchor_to`, 2× scaling, RTL, pure-static `skin`, `@theme`, two-level `Secret<T>` firewall, `<=>`/`<=>?` ports, 120 Hz HUD motion, and Mod/SemVer boundaries.
- **[Frozen `@fret(1)` EBNF & manifest quick reference](references/ebnf-quickref.md)** — closed reserved words, 16 numeric units, 17 parenthesized `@` directives, built-in types, and `fret.toml` `[lints]`.
- **[Complete App, Studio & Game HUD recipes](references/recipes.md)** — end-to-end runnable `@fret(1)` modules.
- **[Visual comparison workflow](references/figma-mcp-workflow.md)** — comparing design references with `fret preview --check` and `fret mcp`.

## Modern `@fret(1)` Idiomatic Exemplar

Every new or rewritten component should follow this shape: typed `tokens` + derived `theme for`, pure-static `skin` with `when` pseudo-state blocks (no CSS selectors, no `@style-facts`), 6 explicit layout topologies with single-slot `w`/`h` (`1fr`, `.fit`, `.fill`, `clamp(...)`), inherited typography (`rem` + `RatioScale` `1.4x`), explicit `as export part ...: Skin<...>` capability caps, and `...root: Props<...>`.

```fret
@fret(1)

export enum ActionTone { Quiet, Strong }

export tokens PanelTokens as ui {
    surface {
        panel: Color = #1b2029
        control: Color = #2a3240
        hover: Color = #343e50
        pressed: Color = #222a36
        accent: Color = #2563eb
        accent_hover: Color = #1d4ed8
    }
    border {
        subtle: Color = #2f3847
        control: Color = #3d485c
        accent: Color = #3b82f6
        focus: Color = #60a5fa
    }
    text {
        primary: Color = #f1f4fb
        secondary: Color = #c8d2e3
    }
    space {
        sm: Length = 8dp
        md: Length = 12dp
    }
    radius {
        sm: Length = 6dp
        md: Length = 8dp
    }
    font {
        body: Length = 0.875rem
    }
}

export theme light for PanelTokens {
    surface {
        panel = #f8fafc
        control = #e2e8f0
        hover = #cbd5e1
        pressed = #94a3b8
    }
    border {
        subtle = #cbd5e1
        control = #94a3b8
    }
    text {
        primary = #0f172a
        secondary = #334155
    }
}

action save_panel() = "settings.save"

export skin ActionButtonSkin(tone: ActionTone = .Quiet) {
    h: clamp(32dp, .fit, 48dp)
    pad_x: $ui.space.md
    pad_y: 6dp
    gap: $ui.space.sm
    radius: $ui.radius.sm
    border: { width: 1dp, color: $ui.border.control }
    bg: $ui.surface.control
    when tone == .Strong {
        bg: $ui.surface.accent
        border_color: $ui.border.accent
    }
    @transition(prop: .bg, duration: 80ms, curve: .ease_out)
    when .hover && !.disabled {
        bg: $ui.surface.hover
        when tone == .Strong {
            bg: $ui.surface.accent_hover
        }
    }
    when .pressed && !.disabled {
        bg: $ui.surface.pressed
        @transition(prop: .bg, duration: 0ms, curve: .linear)
    }
    when .focus_visible {
        border_color: $ui.border.focus
    }
    when .disabled {
        opacity: 0.5
    }
}

export component ActionButton(
    label: String = "Save",
    tone: ActionTone = .Quiet,
    ...root: Props<Layout, Paint, A11y>,
) {
    event activate()

    row &surface(
        ...root,
        skin: ActionButtonSkin(tone: tone),
        align_x: .center,
        align_y: .center,
        a11y_label: label,
    ) as export part surface: Skin<Paint> {
        on press => emit self::activate()
        text(label, selectable: false) as export part caption: Skin<Paint, Typography>
    }
}

export component SettingsPanel() {
    grid(
        w: 360dp,
        cols: [minmax(120dp, 180dp), 1fr],
        pad: $ui.space.md,
        gap: 10dp,
        align_y: .center,
        bg: $ui.surface.panel,
        radius: $ui.radius.md,
        border: { width: 1dp, color: $ui.border.subtle },
        color: $ui.text.primary,
        font_size: $ui.font.body,
        line_height: 1.4x,
    ) {
        text("Workspace profile", color: $ui.text.secondary, selectable: false)
        ActionButton &save_btn(label: "Save changes", tone: .Strong) {
            on activate => emit save_panel()
        }
    }
}
```

## Core Rules (Always Apply)

1. **Explicit Topologies & Single-Slot `Size`** — Use `row`, `col`, `flow`, `grid`, `stack`, and `frame` with `display: .auto | .none | .contents` (never CSS `flex-direction`, `box`, or competing `min-width`/`width`/`max-width`). Express sizing in a single `w`/`h` slot (`120dp`, `50%`, `1fr`, `.fit`, `.fill`, `.split_lead`, `clamp(min, val, max)`, or direct cross-unit `Length` math like `100% - 16dp` — there is no `calc(...)` function). `w: 1fr` shrinks cleanly inside rows and grids; keep fixed-size icons, badges, and dividers at explicit `dp` or `.fit`. Never place an unbounded `scroll_view` inside `.fit` (`unbounded_scroll_viewport`) or an unconstrained `fill`/`1fr` child inside `.fit` (`empty_stretch_in_fit`).
2. **2× Text Scale, Inherited Typography & RTL** — Typography (`color`, `font_size`, `line_height`, `font_family`, `font_weight`, `letter_spacing`, `text_align`, `direction`, `lang`) inherits down the tree (up to 11 bounded properties; set once on containers rather than repeating on every `text`). Use `rem` font sizes with typed `RatioScale` (`line_height: 1.4x`, never `"1.4x"` strings) and elastic `h: clamp(base_dp, .fit, max_dp)` so controls grow cleanly at 2× text scale. Default to logical edges (`pad_start`/`pad_end`, `text_align: .start`) and pin `direction: .ltr` on physical islands (time digits, coordinates, code paths, gamepad clusters).
3. **Pure-Static `skin`, `@theme` & Fast Paths** — Legacy CSS selectors (`style (.cls)`, `layer`, `@style-facts`) are gone. Express reusable styling with `skin Name(...) { ... }` and single-node `when` predicates over the 15 closed canonical pseudo-states (universal: `.hover`, `.pressed`, `.focused`, `.focus_visible`, `.disabled`, `.readonly`, `.rtl`; control projections: `.selected`, `.checked`, `.indeterminate`, `.open`, `.active`, `.dragging`, `.drop_target`, `.invalid`). Keep `.pressed` at `0ms` on the animated property being changed, never let `.hover` override `.focus_visible`/`.selected`/`.checked`, switch palettes with `@theme(apply: light)` (`0 B/node`), and avoid dynamic gradients inside hot `for` loops (`hot_list_dynamic_gradient`).
4. **Headless Ownership, Controlled Ports, Partial Fills & `a11y: .decorative`** — Headless controllers (`wraps headless::Button`, `wraps headless::Slider`, etc.) own interaction, focus, receipts, and boundary clamping. Bind required writable ports with `inout!` (`<=>`), forward optional bindings with `inout` (`<=>?`) and `using` commit policies (`.change`, `.blur`, `.enter`), key eager loops with stable `RowKey` (`for item in items key item.id`; `@virtual` adapters own keys natively), and use `export(package)` helpers to eliminate duplicated skins. Non-relaying slot fills may omit binders (`fill control { ... }`) or bind a non-empty named subset (`fill control(field: local) { ... }`), while positional fills and `relay: true` require full payload arity (empty `fill control()` emits `E410`). Use `a11y: .decorative` to hide visual chrome from AccessKit/focus without suppressing painting; use `visible: false` or `display: .none` to hide visuals. Default interactive chrome to `selectable: false` and diagnostic/error/log/ID text to `selectable: true`.
5. **Two-Level `Secret<T>` Firewall** — Mark passwords, API keys, and tokens as `Secret<String>` (never nested `Secret<Secret<T>>`, `E506`). Prefer field-level `Secret<T>` over wrapping whole multi-field structs (`overbroad_secret_struct`). Outer `Secret<U>` (including `Secret<T?>`) cannot control `if`/`match`/`when`/`??`/public actions/public writes (`E501`); use branchless `?.` on `Secret<T?>` and `??` only on public outer `Secret<T>?`. Every secret `text`, `rich_text`, or `wraps` input needs proven extrinsic `w`, a constant-height bound (`truncate: true`, `max_lines: 1`, constant single-line input height, or explicit extrinsic `h` — mandatory for multi-line `max_lines >= 2`), and forced dual-axis clipping.
6. **Package Hygiene, `as export part` & Mod Evolution** — Configure `[lints]` / `[workspace.lints]` in `fret.toml` (`manifest`, `layout`, `perf`, `security`, `a11y`, `mod_compat`). Expose deliberate `as export part <name>: Skin<Paint>` surfaces on skinnable components and diff exported parts, capability bits, per-entry `host_slot` attachments, and exported token / `DiscreteEnum` token ABIs via `fret semver-check` (`mod_breaking_part_removed`, `mod_breaking_cap_narrowed`, `mod_breaking_token_abi`, `app_breaking_host_slot_removed`). At mount time, a loaded Mod hits `W601` if it targets a removed part, `W602` if it requires a narrowed capability, and `E612` if an imported token or `DiscreteEnum` token ABI mismatches.

## Validate & Edit Workflow

```sh
# Frozen @fret(1) package compile, format, lint & .fretb ABI verification:
cargo test -p fret-compiler --test skill_examples

# CLI / ABI / preview commands:
fret fmt panel.fret
fret check panel.fret --deny-warnings
fret semver-check . --baseline abi-baseline.json --format json
fret preview panel.fret --entry SettingsPanel --builtin --check --backend cpu --format json --out panel.png
```

For official registry edits, mirror `registries/` byte-for-byte into `kits/fret-ui-assets/assets/` and verify `parity`, lints, and affected Metal GPU goldens.
