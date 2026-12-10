# Frozen `@fret(1)` quick reference

A module starts with `@fret(1)` on its own logical line. The fragment notation below uses quoted terminals, `[optional]`, `{repeated}`, `L(X)` for a nonempty comma list with an optional trailing comma, and `B(X)` for a braced item list. `End` is a semicolon, hard newline, or the enclosing `}` or EOF. `V` is snake_case, `T` PascalCase, and `Key` kebab-case. `S` is a cooked or raw string.

```ebnf
Name           = (T | V) {"::" (T | V)} ;
BindableV      = V excluding true, false, null, match, auto and let ;
LocalBind      = "_" | "_" V | BindableV ;
TypeParams     = "<" L(T) ">" ;
TypeArgs       = "<" L(Type) ">" ;
Type           = (Name [TypeArgs] | S {"|" S}) ["?"] ;
Visibility     = "export" ["(" "package" ")"] ;
Import         = [Visibility] "import" (S ["as" BindableV] | "{" L(ImportItem) "}" "from" S) End ;
ImportItem     = T ["as" T] | BindableV ["as" BindableV] ;
PayloadDecl    = Type | L(V ":" Type) ;
EnumCase       = T ["(" PayloadDecl ")"] [Deprecated] ;
Event          = "event" BindableV "(" [PayloadDecl] ")" [Deprecated] End ;
Action         = "action" BindableV "(" [PayloadDecl] ")" ["=" S] {Suffix} End ;
Arg            = V ":" Expr | Expr ;
Context        = [Visibility] "context" BindableV ":" Type ["=" Expr] [Deprecated] End ;
Provide        = "provide" Name (":" Expr | "<=>" Writable) End ;
Consume        = "consume" ["inout" ["!"]] Name "as" BindableV [":" Type] ["=" Expr] End ;
PureBlock      = "{" {Let} Expr "}" ;
ValueBody      = "=" Expr End | PureBlock ;
Fn             = [Visibility] "fn" BindableV [TypeParams] "(" [L(LocalBind ":" Type)] ")"
                 "->" Type [Deprecated] ValueBody ;
Let            = "let" LocalBind [":" Type] "=" Expr End ;
PureAlias      = "let" BindableV [":" Type] "=" Expr End ;
On             = "on" V ["(" L(BindField) ")"] "=>" HandlerBody ;
BindField      = "_" | V ":" LocalBind | BindableV ;
HandlerBody    = B(HandlerItem) | Operation End ;
MatchHandler   = "match" "(" L(Expr) ")" B(ArmPattern "=>" HandlerBody) ;
ArmPattern     = Pattern | TuplePattern {"|" TuplePattern} ;
TuplePattern   = "(" L(Pattern) ")" ;
Pattern        = Case {"|" Case} ;
Case           = LocalBind | Scalar | "-" Number | VariantName ["(" L(PatArg) ")"] ;
PatArg         = "..." | V ":" Pattern | Pattern ;
List           = "[" [L(["..."] Expr)] "]" ;
Record         = "{" [L("..." Expr | V ":" Expr | BindableV)] "}" ;
NodeSelfMod    = "export" "@" "part" PartArgs [Deprecated] End | "..." "root" End ;
Edge           = "from" EdgeStates "->" EdgeStates B(MotionItem) ;
EdgeStates     = "*" | Name {"|" Name} ;
Deprecated     = "@" "deprecated" "(" L(("note" | "since") ":" S) ")" ;
```

`Scalar` includes numbers with optional units, colors, strings, `true`, `false`, `null` and `auto`. `VariantName` ends in PascalCase. `Writable` is a verified path with static field or channel selection. `Operation` is `set target = expr`, `emit name(args)`, `emit (action_value)(args)` or `emit write_intent(target, expr)`. `HandlerItem` also includes `let`, `if` and `MatchHandler`.

| Need | Frozen spelling and rule |
|---|---|
| Names and trivia | `enum Tone { Quiet, Strong }`, `on context_menu`, `@part(focus-indicator)`. `_` discards and `_name` opts out of the unused-local warning. Explicit record and payload fields can use keys such as `auto:`. `///` immediately above an item attaches API docs. |
| Line breaks | Comma-delimited lists use soft lines. At item depth, continue after a trailing RHS operator such as `:`, `=`, `??`, `\|`, `=>` or `->`, including across multiline comments. A newline after a complete item ends it. The body brace belongs on the logical head line. |
| Types and pure values | `struct Choice<T> { id: RowKey; value: T }`, `type Choices<T> = List<Choice<T>>`, `const max_rows: Int = 1_024`. Declare `<T>` and call `Select::<Item>(options: [])` when inference needs help. `fn`, `computed` and `out` accept `PureBlock` with one tail. A pure `fn` reads its arguments, lets and constants plus pure calls. Module `let inset = 6px` folds at compile time. A style `let` inlines a pure expression, including an admitted token read, in the rest of its block and nested predicate blocks. Neither allocates a store slot. |
| Modules and contexts | `import { Card as Tile, tint } from "card.fret"` keeps declaration/alias casing. `export(package)` stays within the package. `theme nord { import "nord_dark.fret" as app }` can reuse a top-level component import's `app` alias. For `consume tint as ink = #fff`, use the nearest provider, then the local fallback, then the declaration default. A null provider shadows. `inout!` requires a writable provider. |
| Layout, records and lists | `param width: Size = auto`, `columns: [1fr, minmax(120px, auto)]`. Use `{ ...base, label }` with the same nominal record type and `[...xs, item]` with compatible list elements. `xs[i]` and `map[key]` yield `T?` on a miss. Use `Int` or `u64` indices and `String` map keys. |
| Cases and payloads | Use `pause()`, `cast(id)` and `resize(col: key, width: w)` for absent, positional and named payloads. `on resize(col: key, width: _)` binds by field name. Pass a single struct payload for a first-class `Action<T>`. `match (a, b)` takes `(P, Q)` alternatives or a final `_`. Named variants allow `Drop(src: Active(x), ...)`. |
| Composition | `Card &card(label: title) { @key("card") }` keeps the default slot. `Card() {}` supplies it empty. Put modifiers before child structures. Publish a `::part` endpoint for styling, keep the controller attachment private and match predicates on one node. |
| Motion, text and focus | `play fx::pulse`, `@animation(frames: fx::pulse, track: "pulse", duration: 180ms, curve: "ease-out", restart: seq)` and `@theme(apply: ui::night)` link bare symbols. Use `delay: min(idx * 30ms, 300ms)` for a bounded offset. `@focus { request: seq; left: auto }` and `restart` observe the initial value silently, then fire on non-null changes. Choreography exact pairs outrank one-sided wildcard pairs. Use `rich_text(rich_spans([span("Ready")]))` for structured text. |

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

## Specification map

| Section of *The `.fret` language specification* | Consult for |
|---|---|
| 1–2 | Frozen lexical envelope, full EBNF, LL(2) dispatch, newline rules and directive readers. |
| 3.1–3.3 | Linking, generics, nominal contexts, slots, purity, faults and structured text. |
| 3.4–3.6 | Import-order-independent cascade, motion, events, settlement, focus and privacy. |
| 3.7–3.9 | Virtual adapters, typed keys, hot-reload survivor identity and admission. |
| 4–6 | Descriptor, wire and bindgen rules, normative modules and conformance cases. |

[Complete recipes](recipes.md)
