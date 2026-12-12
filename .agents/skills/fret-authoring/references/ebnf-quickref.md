# Frozen `@fret(1)` Quick Reference

Authoritative source: `docs/fret-language-spec.md` (`v1.0-final`) and `docs/fret-pkg-abi-spec.md` (`v1.0-final`).

The first non-trivia line of every module is exclusively `@fret(1)` (optional UTF-8 BOM, blank lines, and comments may precede it). Packages are rooted by exact lowercase `fret.toml` (`E601`).

## Lexical & Type Rules

- **Closed 22 reserved words** (disjoint from `SymId`, per §1.2): `true`, `false`, `null`, `let`, `if`, `else`, `match`, `for`, `in`, `when`, `as`, `part`, `export`, `override`, `slot`, `fill`, `on`, `set`, `emit`, `provide`, `consume`, `command_context`. Declaration headers (`import`, `enum`, `struct`, `type`, `const`, `context`, `fn`, `tokens`, `theme`, `extern`, `action`, `state`, `computed`, `skin`, `component`, `keyframes`, `choreography`, `wraps`, `key`, `using`, `write_intent`, etc.) are positional contextual keywords.
- **16 closed numeric unit suffixes**: `%` plus 15 alphanumeric suffixes `px`, `dp`, `rem`, `vw`, `vh`, `vmin`, `vmax`, `fr`, `x`, `ms`, `s`, `deg`, `rad`, `turn`, `u64` (unknown suffix or decimal `u64` -> `E104`; note `em` is not a Fret unit).
- **Color literals**: `#RGB`, `#RGBA`, `#RRGGBB`, `#RRGGBBAA` (invalid -> `E103`).
- **Format strings**: `f"HP: {hp}/{max_hp} ({pct:.1}%)"` — `:.N` (`0..=18`) valid only on `Number | Ratio` and their `Secret` wraps (`E210`).
- **Operators**: `?.` optional chain, `??` null-coalesce, `<=>` required writable binding, `<=>?` optional forwarded binding, `...` spread, `.Variant` dot-shorthand.
- **Built-in types**: `Bool`, `Int`, `u64` (`RowKey`), `Number`, `Ratio`, `RatioScale`, `Length`, `Angle`, `Duration`, `Color`, `Gradient`, `String`, `RichSpan`, `RichText`, `AssetRef<Icon | Image | Cue | Font | Cursor>`, `Size`, `TrackSize`, `List<T>`, `T?`, `Secret<T>` (no nested `Secret<Secret<T>>` -> `E506`).

## Core Declarations

| Construct | `@fret(1)` Spelling |
|---|---|
| Imports & visibility | `import { A, B as C } from "./mod.fret"`, `import { Button } from "@fret_ui/app"`, `export`, `export(package)` (`E109` on public `extern`/`action` in libraries) |
| Data types | `export enum Tone { Quiet, Strong }`, `export struct Item { id: RowKey, key: Secret<String> }`, `type Items = List<Item>` |
| Pure functions & constants | `const max_rows: Int = 1_024`, `fn ratio_pct(v: Number) -> String { f"{v * 100.0:.1}%" }` |
| Tokens & themes | `export tokens AppTokens as app { surface { bg: Color = #111622 } }`, `export theme light for AppTokens { surface { bg = #f5f7fb } }` |
| Host bus | `extern readonly player: PlayerData = "game.player"`, `action cast(id: u64) = "game.cast"` |
| Pure-static skin | `export skin CardSkin(tone: Tone = .Quiet) { bg: $app.surface.bg; when .hover && !.disabled { bg: #1d2638 } }` |
| Mod override | `@mod override Card { part surface { bg: #181420; when .hover { bg: #261e34 } } }` (`role = "mod"` only -> `E507`) |
| Keyframes & component choreography | `keyframes fade_in { from { opacity: 0 } to { opacity: 1.0 } }` (top-level); `choreography panel_phase(phase) { from .Hidden -> .Open { &panel { play fade_in duration: 180ms curve: .ease_out phase: .enter } } }` (inside `component`) |
| Component & control wrap | `export component Btn(label: String, ...root: Props<Layout, Paint>) wraps headless::Button { event press(); row &r(w: .fit, h: 36dp, ...root) as export part bg: Skin<Paint> { text(label) } }` |
| Slots & partial fills | `slot control(id: String, disabled: Bool)`; non-relaying callers may omit binders (`fill control { ... }`) or select a named subset (`fill control(id: my_id) { ... }`); positional binders and `relay: true` require full payload arity; empty `fill control()` emits `E410` |

## Six Layout Topologies & Single-Slot `Size`

| Primitive | Layout Semantics |
|---|---|
| `row` | Horizontal flex container (native RTL reversal) |
| `col` | Vertical flex container |
| `flow` | Wrapping horizontal/vertical flow container |
| `grid` | Explicit track grid (`cols: [240dp, 1fr]`, `rows: [...]`) |
| `stack` | 1×1 overlaid grid container (`anchor: .center | .top | ...`) |
| `frame` | Single-child styled/clipping 1×1 grid frame |

- **Display mode**: `display: .auto | .none | .contents` (never `.flex`/`.grid`).
- **Single-slot sizing**: `w: 240dp`, `w: .fit`, `w: .fill`, `w: 1fr`, `w: 50%`, `w: .split_lead`, `w: clamp(180dp, 24%, 420dp)`, `w: 100% - 16dp` (cross-unit `Length` expressions compile directly into `CalcPool`; there is no `calc(...)` function).
- **17 parenthesized `@` directives** (unknown `@foo` -> `E108`; `@fret(1)` is the module header and `@mod override` is a top-level declaration): `@virtual`, `@container`, `@portal_host`, `@portal`, `@anchor_to`, `@attach_to`, `@visual_from`, `@theme`, `@transition`, `@animation`, `@focus`, `@input_seat`, `@material`, `@shortcut`, `@bounded`, `@deprecated`, `@story` (see Appendix A in `docs/fret-language-spec.md`).

## `fret.toml` & `[lints]`

- Package roles: `role = "library" | "app" | "mod"`; `mod` requires `[mod] target` & `target_version = ">=1.0, <2.0"`.
- `[lints]` and `[workspace.lints]` configure `manifest`, `layout`, `perf`, `security`, `a11y`, and `mod_compat` lint groups or individual rules with `allow | warn | deny | forbid` and optional `priority`. Hard error codes `E1xx`–`E6xx` can never be weakened.

[Complete recipes](recipes.md)
