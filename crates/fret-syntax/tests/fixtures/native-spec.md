# The Native `.fret` Language Specification

## 1. Design and Architectural Boundaries

Fret is a declarative language for retained UI. A document describes structure, lexical data, control attachments, styles, and a bounded response to routed events. It does not implement controllers, own a domain model, load native code, or run a renderer. The same document can be checked, edited, mounted, and replayed without translating between different authoring models.

```text
UTF-8 source + injected asset and schema snapshots
    -> fret-syntax: lossless CST, recovery, source coordinates
    -> fret-data: resolved typed HIR, provenance, validation, CompiledModule
    -> in-place reconciliation and DataStore flush
    -> fret-base: CONTROL_TAGS, CustomTagSpec, BaseRuntime
    -> fret-core: UiTree, input, Presence, semantics, layout
    -> one DrawList ABI -> CPU or GPU
```

The host injects clocks, assets, preferences, input, resources, and accepted model data. It owns platform adapters, domain validation, transactions, and Undo. A headless controller owns interaction and publishes read-only projections. A skin supplies nodes, parts, style, and wiring. There are no `controller` blocks, imperative controller calls, arbitrary handler functions, or second rendering ABI.

The native cutover closes four concrete gaps:

| Gap | Required contract |
|---|---|
| Tooling cannot check the same extension as the runtime | One versioned, data-only `CustomTagSpec` descriptor is shared by CLI, LSP, bindgen, patch, and mount. Behavior is registered independently by the host. |
| Presence recognizes a property by spelling | Presence input is identified by a descriptor role on a typed port. A custom `visible` port has the same flush ordering as a built-in `open` port. |
| Input hints leak between seats or trees | Input queries read a scoped input projection, not a `SeatId::PRIMARY` value written into shared `DataStore`. |
| Host wire values collapse unsigned range or nullable payloads | `u64` is lossless end to end. `NoPayload` and `Payload(Null)` are distinct. |

One internal cutover replaces the source frontend, registry sources, embedded mirrors, fixtures, examples, and consumers together. There is no KDL reader, syntax auto-detection, slashdash interpretation, public migration CLI, or implicit bare-parameter fallback. Pre-cutover behavior may be recorded as test data; it is not a second shipped compiler. Asset replacement reconciles in place; it does not hot-patch executable code.

Executable stories are standalone `.fret` entry documents under `registries/stories/`. Production templates cannot contain `@story`. A story uses the same language and validator, but catalog metadata and fixture dependencies never enter production installation, embedded production bytes, or production bindgen.

## 2. Lexical Structure and Trivia

### 2.1 Tokens

The loader rejects invalid UTF-8 before lexing, reporting the first invalid byte; it never replaces bytes with U+FFFD. For accepted UTF-8, the lexer preserves every byte and supplies exact byte ranges; UTF-16 conversion is an LSP boundary operation. The first nontrivia item is `@fret(1)`, which selects the grammar, not a registry, binary, or package release. Unknown grammar numbers permit lossless indexing but prohibit strict compilation and publication.

| Token or class | Spelling and rule |
|---|---|
| `IDENT` | ASCII `[A-Za-z_][A-Za-z0-9_]*`. There is one identifier token. Words in quoted EBNF productions are contextual tests on its spelling, not separate lexical identifier classes. |
| Structural words | `import export template theme style recipe layer keyframes keymap if else match for slot provide consume command-context on extern state computed action param emit set mask true false null`. `command-context` is recognized from contiguous tokens in its head position. `as`, `in`, `key`, and `using` are contextual only in the productions that name them. |
| `NUM_CANDIDATE` | A digit starts a maximal raw `[0-9][A-Za-z0-9_.%]*` run. Also consume a contiguous `+` or `-` immediately after `e` or `E` if the candidate so far is a decimal mantissa followed by that exponent marker, then resume the run. An initial sign is separate. The lexer emits one token, without validating its numeric interpretation. |
| `Digit`, `UINT`, `NUM` | `Digit = "0" \| "1" \| "2" \| "3" \| "4" \| "5" \| "6" \| "7" \| "8" \| "9"`. `UINT` accepts exactly `[0-9]+`. `NUM` accepts exactly `[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?`. `UINT` and `NUM` are parser views of an entire `NUM_CANDIDATE`, not competing tokens. Writable indices use `UINT` and must fit `u64` before channel and bounds checks. |
| `UNIT` | Parser view of an entire `NUM_CANDIDATE` spelling a `NUM` followed by exactly one suffix: `px rem vw vh vmin vmax % fr ms s deg rad turn x u64`. `%` attached to a number is a unit; `50 % 2` is remainder, while `50%2`, `2xs`, and extra decimal components are invalid in numeric slots. No leading decimal point, grouping separator, base prefix, `NaN`, or infinity literals. |
| `COLOR` | `#` followed by exactly 3, 4, 6, or 8 hex digits, in RGB or RGBA order. Read the whole color candidate before checking its length and right boundary. `#abcg` and `#123456789` do not produce a valid prefix token. `#` is not a selector sigil. |
| `STRING` | Double quoted. Escapes are `\"`, `\\`, `\n`, `\r`, `\t`, and `\u{HEX}` for a Unicode scalar. Literal line breaks are invalid. Braces and dollar signs are ordinary text. |
| `RAW` | `r` followed by zero to sixteen `#`, `"`, arbitrary text, then `"` and the matching number of `#`. No escapes or interpolation. A raw token can span lines. |
| Format tokens | `f"` opens format mode. The lexer emits text, escapes, interpolation open/close, ordinary expression tokens inside interpolation, and a format close. `{{` and `}}` produce literal braces. A lone `}` is an error. |
| Delimiters | `(` `)` `[` `]` `{` `}` `,` `;` |
| Names and directives | `.` `::` `@` `&` `$(` `...`. `$(` is a single grouping opener; a lone `$` is invalid. `&` introduces a reference or authored handle. The marker `@fret` is contiguous `@` and `IDENT` spelling `fret`. |
| Operators | `<=>` `=>` `:` `=` `?` `??` `\|\|` `&&` `!` `==` `!=` `<` `<=` `>` `>=` `+` `-` `*` `/` `%`. Use longest match. There is no `>>` token. `-` never joins an identifier, outside the internal exponent of a number. |
| Trivia | ASCII space and tab; LF or CRLF; `//` through the next line break; nestable `/* ... */`; `///` is a doc comment. Bare CR outside raw text is diagnosed. |
| Recovery | Unexpected characters or malformed syntax within valid UTF-8, lexer mode boundaries, and EOF. Missing parser tokens are zero-width CST entries, not source bytes. |

Lengths use logical pixels. `vw` and `vh` suffixes represent percentages of the corresponding viewport dimension; `$(env.vw)` and `$(env.vh)` are the dimensions themselves. Percentages remain unresolved until their property supplies a basis. `fr` is restricted to grid tracks and `x` to ratio-bearing schema fields. Durations require `ms` or `s`; angles with a unit are normalized to radians. Hex colors decode sRGB into straight linear RGBA; alpha is linear. `u64` requires a nonnegative integer magnitude and rejects overflow. An unsuffixed integer is checked against the selected integer type before any floating-point conversion.

### 2.2 Names and bounded paths

`ValueName` is `[a-z][a-z0-9]*(?:_[a-z0-9]+)*`. `TypeName` is `[A-Z][A-Za-z0-9]*`. `SurfaceKey` is `[a-z][a-z0-9]*(?:-[a-z0-9]+)*`. Its first segment is an `IDENT`, and each adjacent `-` takes a lowercase alphanumeric segment from an `IDENT` or `NUM_CANDIDATE`. Bounded key readers view candidate bytes only up to the first `.` or `-`, then expose that separator and resume tokenization at the next segment; the original raw token and byte span are preserved. Other bytes in the segment fail validation. This also handles an exponent-looking key segment such as `2e-3` without treating it as a number. Use this reader only in bounded property, directive, selector and token-path positions, with no trivia inside a key. It does not consult a schema.

`x-1`, `x - 1`, and `$(app::space.md)-1px` use the same subtraction operator. An unknown expression name is not a string or enum literal. Enum labels are quoted; symbolic identifiers for types, templates, and actions resolve to declarations. Named arguments and record fields use `ValueName`. External strings such as `"editor.sv_material"` are preserved through explicit host-path declarations; `editor.sv_material` in an expression means field access, not a guessed flat path.

Queries end at the matching `)`: `$(space.md)`, `$(app::font.size-2xs)`, `$(app::space["2xs"])`, `$(env.color-scheme)`, `$(input.device)`, `$(input.hud.device)`, `$(self.width)`, and `$(self.available-width)`. `env`, `input`, and `self` are reserved only as unqualified query roots followed by a path. Token declarations and queries use the same vector of decoded path segments: `font.size-2xs` and `font["size-2xs"]` denote the same key; `space["2xs"]` is a separate path. Quoted token segments are static strings, not computed subscripts. A query is an indivisible formatting unit.

### 2.3 Hard lines, comments, and format strings

`LeafEnd = ";" | HardNewline | before("}") | before(EOF)`. At the current declaration-list level, LF, CRLF, or a block comment containing either produces `HardNewline`. A line break inside a string is not a declaration boundary. Parenthesized expressions, lists, records, argument lists, selector lists, and interpolation expressions use soft newlines. The enclosing braces of a node, declaration, or statement block do **not** make its item newlines soft.

A hard newline ends a leaf even if Pratt is waiting for an operand, field, index, or ternary colon. There is no line-start continuation rule. Wrap a multiline value in an explicit delimiter. A block head and its opening brace stay on the same logical line. Only a just-closed `if` can absorb `else` across hard newlines or comments; a semicolon ends that opportunity.

The format lexer tracks nested delimiters, comments, strings, and the count of top-level `?` tokens not paired with `:`; `??` does not increment it. A depth-zero `:` with no pending ternary emits `FMT_COLON`, not a decision about expression completeness. The lexer then emits the raw `FMT_PRECISION` suffix bytes up to the interpolation close, excluding surrounding trivia. Pratt must finish a complete expression at that candidate; the format parser then validates `"." Digit [Digit]`, precision 0 through 18. Evaluation uses finite numeric fixed-point, locale-independent decimal notation and ties to even. `f"{{HP}} {hp:.2}"` and `f"{{x}} {a ? b : c:.2}"` are valid; `f"{hp:{precision}}"` is not. Plain and raw strings never become expressions on inspection of their contents. In source text, unescaped bidi formatting controls are diagnosed in syntax and cooked/format literals; raw literal bytes are preserved and reported by the source-security linter. These rules do not strip isolation characters from localized output.

## 3. Formal Grammar

`{X}` repeats, `[X]` is optional, and `List(X)` is a nonempty comma-separated list with an optional trailing comma. `before` is a zero-width test. `NL` consumes zero or more hard newlines. Within a parenthesized, list, record, value-match arm list, selector-list, type-argument, query or interpolation production, skip soft newlines; entering an item-list block restores hard newlines. `BlockEnd = [";"]` consumes only a same-line semicolon. `ElseTail(X)` consumes an immediate `;` if present. Otherwise consume `NL`, then consume `"else" X` only on an `else` head that does not start a property under the dispatch table. Lookahead does not traverse an unconsumed hard newline. `S = STRING | RAW`; `Id = ValueName | TypeName`; `Name = Id {"::" Id}`; `ExprName` has the same shape except its first `Id` cannot be `true`, `false`, `null`, or `match`. `Boolean = "true" | "false"`. The ordered dispatch below is normative for contextual heads; it restricts the alternatives of each item production before recursion.

```ebnf
Module       = NL "@" "fret" "(" "1" ")" LeafEnd NL {Top NL} EOF ;
Top          = Import | [ "export" ] Exportable | LayerBlock
             | Keymap | Extern | State | Computed | Action | Standalone ;
Exportable   = Template | Theme | SharedStyle | Recipe | Keyframes ;
Import       = "import" S ["as" ValueName] LeafEnd ;
Template     = "template" Name {DA} "{" NL {TemplateItem NL} "}" BlockEnd ;
TemplateItem = Param | State | Computed | BodyItem ;
Param        = "param" (ValueName ":" Type ["=" Expr] {DA}
             | "..." ValueName ":" "Props") LeafEnd ;
Extern       = "extern" ValueName ":" Type {DA} LeafEnd ;
State        = "state" ValueName ":" Type "=" Expr {DA} LeafEnd ;
Computed     = "computed" ValueName ":" Type "=" Expr LeafEnd ;
Action       = "action" ValueName "(" [Type] ")" {DA} LeafEnd ;
Type         = Name ["<" List(TypeArg) ">"] ["?"] ;
TypeArg      = Type | S ;
Theme        = "theme" ValueName {DA} "{" NL {ThemeItem NL} "}" BlockEnd ;
ThemeItem    = Import | ["export"] (SharedStyle | Recipe) | LayerBlock | Standalone ;
LayerBlock   = "layer" LayerName "{" NL {["export"] (SharedStyle | Recipe) NL} "}" BlockEnd ;
LayerName    = "reset" | "base" | "components" | "overrides" | "unlayered" ;
SharedStyle  = "style" ["layer" LayerName] "(" List(Selector) ")" {DA} StyleBlock BlockEnd ;
InlineStyle  = "style" ["layer" LayerName] ["(" List(Selector) ")"] {DA} StyleBlock BlockEnd ;
StyleBlock   = "{" NL {StyleItem NL} "}" ;
StyleItem    = Property | Standalone ;
Recipe       = "recipe" TypeName ["layer" LayerName] "(" List(Axis) ")" {DA}
               "{" NL {RecipeCase NL} "}" BlockEnd ;
Axis         = SurfaceKey ":" "[" List(S) "]" ;
RecipeCase   = "(" [S | List(AxisTest)] ")" {DA}
               "{" NL {SharedStyle NL} "}" BlockEnd ;
AxisTest     = SurfaceKey ":" S ;
Keyframes    = "keyframes" ValueName {DA} "{" NL {Frame NL} "}" BlockEnd ;
Frame        = ("from" | "to" | UNIT) "{" NL {FrameItem NL} "}" BlockEnd ;
FrameItem    = Property | Emit LeafEnd | Standalone ;
Keymap       = "keymap" [TypeName] {DA} "{" NL {Standalone NL} "}" BlockEnd ;

Body         = "{" NL {BodyItem NL} "}" ;
BodyItem     = Node | Property | IfNode | MatchNode | ForNode | Slot
             | Provide | Consume | InlineStyle | On
             | "..." ValueName LeafEnd | Standalone ;
NodeBody     = "{" NL {(BodyItem | CommandContext) NL} "}" ;
Node         = Name [Ref] [Actuals] {NodeSuffix} (NodeBody BlockEnd | LeafEnd) ;
NodeSuffix   = DA | "..." (ValueName | Pack) ;
Pack         = "{" NL {PackItem NL} "}" ;
PackItem     = Property | On | DA LeafEnd ;
Actuals      = "(" [List(Actual)] ")" ;
Actual       = ValueName Binding | Expr ;
Property     = SurfaceKey Binding LeafEnd ;
Binding      = ":" Expr | "<=>" Writable ["using" Commit] ;
Commit       = "change" | "blur" | "enter" ;
IfNode       = "if" "(" Expr ")" {DA} Body
               ElseTail(IfNode | {DA} Body BlockEnd) ;
MatchNode    = "match" "(" Expr ")" "{" NL {NodeArm NL} "}" BlockEnd ;
NodeArm      = Pattern "=>" {DA} Body BlockEnd ;
ForNode      = "for" ValueName ("in" "(" Expr ")" "key" "(" Expr ")" {DA} | DA {DA}) Body BlockEnd ;
Slot         = "slot" SurfaceKey [SlotArgs] {DA} (Body BlockEnd | LeafEnd) ;
SlotArgs     = "(" [List(SlotHeadArg)] ")" ;
SlotHeadArg  = "merge" ":" Boolean | "anchor" ":" Boolean | "part" ":" SurfaceKey
             | "handle" ":" Ref | "relay" ":" Boolean | SlotExport [":" Expr] ;
SlotExport   = ValueName excluding merge, anchor, part, handle, relay ;
Provide      = "provide" S (":" Expr | "<=>" Writable) LeafEnd ;
Consume      = "consume" S "as" ValueName ":" Type ["=" Expr] {DA} LeafEnd ;
CommandContext = "command-context" "{" NL {ContextEntry NL} "}" BlockEnd ;
ContextEntry = SurfaceKey ":" Expr LeafEnd | "mask" SurfaceKey LeafEnd ;
On           = "on" SurfaceKey ["(" ValueName ")"] "=>" (Handler BlockEnd | Operation LeafEnd) ;
Handler      = "{" NL {HandlerItem NL} "}" ;
HandlerItem  = Operation LeafEnd | IfHandler ;
IfHandler    = "if" "(" Expr ")" Handler ElseTail(IfHandler | Handler BlockEnd) ;
Operation    = Emit | "set" Writable "=" Expr ;
Emit         = "emit" (Name | "(" Expr ")") "(" [List(Expr)] ")" ;
Writable     = ValueName {"." ValueName | "[" UINT "]"} ;
Ref          = "&" ValueName ;

Selector     = Id SelectorTail | Atom {Atom} ;
SelectorTail = "::" ("part" "(" SurfaceKey ")" {Modifier} | Id SelectorTail)
             | {Atom} ;
Atom         = Ref | Modifier ;
Modifier     = "." SurfaceKey | Attribute | ":" SurfaceKey | PredFn ;
Attribute    = "[" SurfaceKey ["=" ScalarLiteral] "]" ;
PredFn       = ":" ("not" | "is") "(" List(Flat) ")" ;
Flat         = Name {FlatAtom} | FlatAtom {FlatAtom} ;
FlatAtom     = "." SurfaceKey | Ref | Attribute | ":" SurfaceKey ;

Expr         = Pratt ;
Primary      = ScalarLiteral | Fmt | Query | Ref | ExprName [PureArgs]
             | "(" Expr ")" | "[" [List(Expr)] "]" | Record | MatchValue ;
PureArgs     = "(" [List(PureArg)] ")" ;
PureArg      = ValueName ":" Expr | Expr ;
Record       = "{" [List(ValueName ":" Expr)] "}" ;
MatchValue   = "match" "(" Expr ")" "{" List(Pattern "=>" Expr) "}" ;
Pattern      = "_" | ScalarLiteral | "-" NUM ;
ScalarLiteral = NUM | UNIT | COLOR | S | Boolean | "null" ;
Query        = "$(" [ValueName "::"] TokenPath ")" ;
TokenPath    = SurfaceKey {"." SurfaceKey | "[" S "]"} ;
Fmt          = FMT_OPEN {FMT_TEXT | FMT_ESCAPE |
                INTERP_OPEN Expr [FMT_COLON FMT_PRECISION] INTERP_CLOSE} FMT_CLOSE ;

DA           = "@" SurfaceKey "(" Opaque ")" ;
Standalone   = StandaloneBlock | StandaloneLeaf ;
StandaloneBlock = "@" SurfaceKey ["(" Opaque ")"] OpaqueBlock BlockEnd ;
StandaloneLeaf  = "@" SurfaceKey "(" Opaque ")" LeafEnd ;
OpaqueBlock  = "{" Opaque "}" ;
Opaque       = {OpaqueLeaf | "(" Opaque ")" | "$(" Opaque ")" | "[" Opaque "]" | OpaqueBlock | FmtTree} ;
```

`OpaqueLeaf` is any non-EOF token other than a grouping delimiter (including `$(`) or a format-mode token. `FmtTree` is the lexer-balanced format token tree, including nested format trees; it does not require an older parser to type or parse the embedded expression. The CST records the same directive node kind and balanced children for known and unknown directives; a typed view parses known payloads against their rules. A postfix directive only takes parentheses: a following brace is owned by the attached construct. A standalone directive with arguments can own a same-line block. Neither form captures a sibling across a hard newline. Blocks are self-delimiting and may optionally be followed by one semicolon in an item list; `else` cannot cross that semicolon.

Pratt precedence, tightest first:

| Level | Forms | Associativity |
|---|---|---|
| Postfix | `.field`, `[expr]` | Left; calls occur only on a named primary |
| Prefix | `!`, `-` | Right |
| Product | `*`, `/`, `%` | Left |
| Sum | `+`, `-` | Left |
| Comparison | `<`, `<=`, `>`, `>=` | Non-associative |
| Equality | `==`, `!=` | Non-associative |
| Logic | `&&`, then `\|\|` | Left |
| Coalesce | `??` | Right |
| Conditional | `? Expr : Expr` | Right; colon belongs to the nearest pending `?` |

For Pratt, consume a prefix (`!` or `-`, recursing at prefix precedence) or primary, then consume postfixes and infixes while their binding power is at least the current minimum. Recurse at one greater than the operator's power for left and non-associative forms, or at its power for right-associative forms. Reject a second unparenthesized operator at the same non-associative level in the same Pratt invocation. The ternary middle parses at minimum power, requires `:`, and the right parses at conditional power. Postfix field names use `ValueName`; expression indices use `Expr`; only writable indices use `UINT`. Parentheses start a fresh invocation. All other tokens stop the loop and must then satisfy the caller's expected delimiter or end.

Predictive dispatch uses at most two tokens at each decision, after factoring common prefixes. The following table is ordered for an item-list parser; invalid starts and productions not allowed by the enclosing item list are errors.

| Start | Next token or fact | Reduction |
|---|---|---|
| `@` | bounded key | Standalone: factor the head and optional parentheses; a same-line `{` selects block, else require parentheses and `LeafEnd`. |
| `...` | `ValueName` | Body pack-spread leaf. In a node suffix, `{` instead selects a pack literal. |
| `IDENT` | `:` or `<=>` | Property, even if the spelling is a structural word. |
| `IDENT` | adjacent `-` | Finish the bounded `SurfaceKey`; `:`/`<=>` selects property, or exact `command-context` plus `{` selects a context block in `NodeBody` only. |
| `IDENT` | otherwise; reserved body head `if match for slot provide consume style on` | That structural production, with its required next token. No fallback to a node on error. `param state computed` also dispatch structurally in `TemplateItem`. |
| `else` | otherwise | Error: only `ElseTail` can consume this head. |
| ordinary `Id` | `::`, `&`, `(`, `{`, `@`, `...`, or `LeafEnd` | Node: qualified name continuation, handle, actuals, direct body, attached directive, suffix pack, or leaf, respectively. |

Top, theme, layer, recipe, frame, keymap, handler and context lists dispatch by the heads and allowed alternatives in the EBNF. After factoring `export` the next head must be exportable in that list. In a context entry `mask:` and `mask-...:` are value entries while `mask Key` is a mask. `PackItem` and `FrameItem` use the property-first rules before selecting `on` or `emit`. Named actuals and pure arguments dispatch on `ValueName` followed by `:` or, for actuals only, `<=>`. Token queries dispatch on `ValueName ::` for qualification. In selectors, consume `::` once, then `part (` selects `PartTail`; any other `Id` continues the name. After consuming a colon, exact `not` or `is` followed by `(` selects `PredFn`; otherwise read a state key. Compound atoms and part syntax have zero intervening trivia, except inside delimited arguments. Flat compounds have no functions or part tails. No symbol table, tag registration, scanning ahead for a successful alternative, or token rewinding participates in dispatch.

The following are the typed directive payloads used here. Other registered directives use the same shell and must declare their payload grammar, allowed owners, and semantics in the shared descriptor. Named fields are unique. In this table `Key` means `SurfaceKey`, `NameOfValue` means `ValueName`, and fields shown with bare symbolic keys are parsed as keys, not read expressions.

| Directive | Payload and attachment |
|---|---|
| `@anchor(S)`, `@branch(S)` | Stable source address on an addressable construct; stable branch/loop/slot site label on a flow arm or projection site. Distinct identity domains. |
| `@host-path(S)`, `@host-action(S)`, `@read-only()`, `@secret()`, `@codec(S)` | Exact boundary names, write/privacy policy, and descriptor codec on extern/action declarations as appropriate. |
| `@inout([required: Boolean])` | On a parameter or consume: accepts a one-way value or a writable route. `required: true` requires a writable route and forbids a default/fallback. Separately, a parameter with no default must be supplied. Test route availability before forwarding with `<=>` or use `@forward`. |
| `@forward(Key, NameOfValue [, omitted: S] [, using: Commit])` | Node attachment. Preserves one-way and writable modes. `omitted` is `"absent"` by default or `"default"` to materialize the parameter default as one-way. The optional bare `Commit` (`change`, `blur`, `enter`) fixes the policy of a writable route only; validate it against the receiver and reject a conflicting explicit caller policy. |
| `@part(Key)` or `@part(name: Expr)` | Attach a native part. Dynamic values must lie within the declared finite set for the placement. |
| `@export-part(Key ["=" Key], cardinality: Key)` | Publish or forward one public endpoint. Cardinality is `one` or `optional`. |
| `@visual-from(Ref, List(Key))`, `@class(Key, Expr)` | Subscribe to declared visual outputs; contribute a class when a Boolean expression holds. |
| `@a11y { StyleBlock-shaped declarations }`, `@focus { StyleBlock-shaped declarations }` | Schema-restricted semantic and focus properties, respectively. Same canonical slots as the corresponding node properties; not a controller grant. The braces here are the directive's one block. |
| `@shortcut(S, Expr [, route: S] [, allow_in_text_input: Boolean])` | A keymap entry with a typed action reference and registered route policy. |
| `@anchor-to(Expr)`, `@theme(...)` | `@anchor-to` sets the typed opener reference. `@theme(palette: S)` or `@theme(contrast: Boolean)` classifies a theme; on a node `@theme(apply: Expr)` extends its lexical theme stack by named layers. |
| `@tokens { NL { (TokenPath ":" Expr LeafEnd) NL } }` | Typed token declarations at module, theme, or lexical UI/style scope. A style-local alias is compiled in the rule's lexical token DAG and cannot become an exported selector fact. |
| `@when(Expr) { ... }` | In a style block, guard style declarations. In a node body, guard structure. It introduces no new controller or independent Presence owner. |
| `@transition(Key, UNIT, S)`, `@cue(Key, Expr [, haptic: S] [, param: Expr])` | Motion declaration or sensory cue in a style or node. `Key` is the property or event, respectively. |
| `@animation(track: S, frames: S, duration: Expr, curve: S [, delay: Expr] [, iterations: UINT or "infinite"] [, direction: S] [, fill: S] [, phase: S])` | Node or style; required fields precede optional fields in the shown order, with no other fields. Resolve the keyframes and registered curve. Duration/delay are nonnegative `Duration` (delay defaults to `0ms`); positive iterations default to `1`; direction is `"normal"`, `"reverse"`, `"alternate"`, or `"alternate-reverse"` (default `"normal"`); fill is `"none"`, `"forwards"`, `"backwards"`, or `"both"` (default `"none"`); phase is `"paint"`, `"exit"`, or `"layout"` (default `"paint"`). Infinite iteration is paint-only. |
| `@virtual(adapter: S [, when: Expr])`; `@virtual(adapter: S, capacity: UINT, overscan: UINT)` | First form: collection viewport only, with a pure Boolean guard defaulting to `true`. Second form: adapter-owned `for` (the form without `in` and `key`) only, exactly once; capacity is positive, overscan is nonnegative and smaller than capacity. Adapter IDs and budgets must be admitted by the descriptor/profile. |
| `@container(axis: Key)`, `@input-seat(ValueName)` | Independent layout-axis proof; host-injected seat role. |
| `@material(Expr [, params: Record])`, `@story(S)` | Host-registered material and reflected fields; stable catalog entry ID on a standalone story module. |

Slot arguments use `SlotHeadArg` with unique names. On a projection declaration, `merge: true` and `anchor: true` are mutually exclusive; `part:` is a bare key, `handle:` identifies the synthesized anchor wrapper and requires `anchor: true`, and `name: Expr` declares a scoped export. On an actual slot body, a bare name imports an export unchanged and `export_name: local_alias` renames it; the RHS must then be a `ValueName`. `relay: true` is a leaf-only call projection and admits no other slot arguments. Validate the declared anchor/merge receiver and allowed part during static check, and its active placement and cardinality in candidate preflight. In `emit write_intent(target, value)`, the first parsed expression must have exactly the `Writable` shape and resolve to a host write route. No other emission takes more than one argument.

## 4. Static Semantics, HIR, and Publication

### 4.1 Module and value model

Imports form a directed acyclic graph loaded through injected `AssetProvider` and `PackageRoots`. Imports use static paths, resolve against the declaring asset, and cannot traverse outside a package or scheme root. Overlapping package roots, cycles, and ambiguous imported symbols are errors. Unaliased imports bring exported names and styles into the importing module's environment; aliases qualify declarations and token namespaces. Same physical dependency and same projection are deduplicated at first encounter. Distinct aliases or theme activations are distinct projections. Private symbols do not cross a file boundary. The loader records declared order, physical identity, aliases, asset revisions, and projection provenance; cache completion order is irrelevant. Template expansion is acyclic and bounded. A registered tag and a visible template cannot occupy the same resolved node name.

HIR types include `Bool`, `String`, `Int` (signed 64-bit), `u64`, `Number` (finite), `Color`, `Length`, `Duration`, `Angle`, vectors, dimensioned tracks, `NodeRef`, `Texture`, `Material`, `RowKey`, `List<T>`, `Map<T>`, `Enum<...>`, `T?`, registered records, and `Action<T>`. `Action` is a dynamically shaped action reference, checked by host-interner policy. `Value` denotes a checked dynamic wire value, not permission to convert it without a check. Descriptors define record fields, including optional fields and tagged shapes, and may restrict projections to particular guards or semantic owners. Keys are stable typed strings or integers, never an ordinal or floating comparison. Typed key kind is part of identity. A schema codec can decode a host-provided string to a `Length` or `Filter` without making source strings general expressions.

Only declared contextual conversions are admitted: exact integer widening where representable, finite numeric formatting for text-bearing values, and schema conversions such as a numeric logical-pixel constant in a length field or a literal string to a known enum. Dimensioned math checks units and defers mixed length and percentage resolution to a property basis. Invalid dynamic reads produce a typed diagnostic and do not publish an invalid candidate or handler result. Nullable map lookup yields null when missing; optional record reads propagate null; `len(null)` is zero and a nullable list evaluates as empty in `for`. `null`, empty collections, zero, and false do not substitute for one another. Dynamic `if` conditions require Boolean results. `match` is exhaustive, with nonoverlapping literals and an optional final `_`; open types require `_`. The scrutinee is evaluated once. Value arms unify to one type; node arms reconcile independently. Short-circuit operators and inactive branches do not evaluate their skipped operands.

Pure calls are closed over the compiler's typed intrinsic table. It includes numeric operations (`min`, `max`, `clamp`, `abs`, `round`, `floor`, `ceil`, `lerp`), collection/text operations (`len`, `contains`, `lower`, `trim`, `filter_contains`), typed layout and paint constructors (`repeat`, `minmax`, `polygon`, `linear_gradient`, `radial_gradient`, `wave`, `shake`, `jitter`), and color constructors and adjustment. `filter_contains` returns null for null items, even with an empty query; otherwise it trims the query, matches case-insensitively, preserves source order, and returns the original list for an empty query. `alpha` multiplies alpha, `with_alpha` replaces it, and `mix` interpolates premultiplied OKLab and returns straight linear RGBA. Track counts, polygon convexity, gradient stops, text effects, and property suitability are schema checked. `transparent` is an explicitly registered color constant. `provided`, `connected`, `local_route`, and `has_slot` are capability/presence intrinsics, not reflection over the live tree. For source-route guards, `local_route` means a live UI-local write route and `connected` means a live explicit writable connection; when testing both, prefer the local `set` path.

Each expression lowers to bounded typed operations and dependency edges. Static may-read edges are permitted for short-circuit branches; skipped values cannot cause observable errors. The compiler rejects cycles across computed values, token aliases, parameter defaults, provider dependencies, and theme initialization, as well as reactive layout feedback not independently proved safe. Costs include list scans, iteration cardinality, strings, shaping inputs, condition evaluation, pack and shorthand expansion, and not just bytecode instruction count. Limits are explicit inputs to validation. No arbitrary recursion, closures, ambient services, or script VM are allowed.

Each mount owns its local and derived paths. Host paths may be shared by mounts if type, codec, and privacy/write contracts agree. Initializers are evaluated once against validated inputs. Compatible pristine state refreshes to a new default; edited state, including an explicit write equal to the old default, survives. `computed` is a continuous DAG value and is not writable. UI-owned `host_slot` placement and host-owned children are separate; a surviving compatible container preserves its attached children, and retag/removal retires them. Restricted profiles cannot obtain native attachment capability by writing a tag name.

### 4.2 Cascade and motion

Styles match one node's settled facts: tag, authored handle in scope, class bag, declared attributes, registered state bits, and prebound public endpoint memberships. A class string contributes whitespace-delimited atoms; only syntactically valid selector keys are addressable by `.class`. Property and class declarations cannot spoof controller-owned facts. Where a descriptor admits multiple attribute owners, presence means any owner has an entry, including false; equality means some owner has the typed value. `:not` is the negation of any matching argument; `:is` is the disjunction. Predicate functions neither nest nor expand into a Cartesian product. Combinators, ancestor selectors, wildcards, and global leaf-part lookups are invalid.

First filter by projected file and theme visibility. A private rule is scoped to its authored file projection. An exported rule can match in importing scopes; if its token namespace is imported under an alias, its expressions retain that declaring namespace. On a given canonical property slot, compare the following from low to high:

1. Style candidates, then bare fixed node declarations and eligible caller bare overrides. A fixed value stays fixed even if a refined rule or a higher style layer matches it.
2. Within styles: `reset < base < components < overrides < unlayered`. Layers have these names and this order only. A rule without an explicit or enclosing layer is unlayered.
3. Within a layer: shared rule, local node style, explicit instance style. An instance style can affect the callee's designated root or a declared public endpoint, not arbitrary descendants.
4. Within a source class: `base` for a sole positive target or an unconditional inline declaration; `refined` when any predicate is added. Multiple predicates never add rank. A selector list contributes a rule once using its highest matching tier. Caller classes add facts, not priority.
5. Within a tier: stable source order. Traverse imports in written order with dependencies before importers; order selected theme sheets by palette, contrast, then explicit application order. Keep original order inside each scope. Repeated selectors are separate rules.

Canonicalize schema aliases and expand shorthands before comparing candidates. Map logical and physical edges to the per-direction canonical edge slots before selecting a winner; direction change dirties the affected winners. Keep authored ordering for intentional shorthand/longhand overlap. A winner is an indivisible `{value, deps, write_target, commit_policy, provenance}`. Replacing it updates subscriptions and cancels or resets an incompatible edit route before publishing the new result. A literal or one-way value leaves no old writer behind. Classes use stable union rather than scalar replacement. Semantic grants, behavior ports, and event ownership are not generally styleable.

A recipe declares one or more finite axes and sparse cases. A case contributes only its authored declarations, adding typed equality predicates to the same projected node in each enclosed rule. Axis values are distinct, tests use declared values, a case tests any subset, and duplicate axes in one case are errors. A positional case `("xs")` is valid only for one axis and lowers exactly like `(size: "xs")` for the `size` axis. Every generated rule inherits the recipe's export visibility, effective enclosing layer, and declaring token namespace, including under aliased imports; a conflicting explicit child layer is an error. Case and rule order are the authored order; no implicit precedence is gained by testing multiple axes. Compile one candidate per authored rule, not per possible axis tuple. `padding-inline: value` emits `padding-start` and `padding-end` at the same authored position before direction mapping, sharing the source value and dependencies. Selector provenance includes recipe, case, and source property. A recipe has no tree, state, controller, or private token model.

Matcher work is independent of tree size and depth for a fixed selector and fixed local facts. Candidate count, predicates, attribute owners, and dependency fan-out are separate costs. An unscoped shared rule must have a positive indexable tag, class, handle, or endpoint; standalone negative-only shared selectors are rejected. Admission profiles bound rules per bucket, selector-list size, flat predicate count, local attribute owners, and visual subscribers. A selector on mutable facts cannot write those facts or cause a feedback path to its own hit or geometry inputs. Built-in Presence/placement rules may use descriptor-proved independent facts; a hover rule cannot shrink its own hit area to toggle itself.

Motion resolves by canonical property and track. `@transition` fields are checked against the animatable schema; `0ms` snaps. `@animation` accepts only the fields in Section 3; competing same-slot tracks fail before mount. A frame offset is `from`, `to`, or a percent in `[0%,100%]`; reject duplicate normalized offsets. Keyframes consume static or theme-dependent inputs only, use the existing interpolation and marker protocol, and can emit bounded marker actions or cues. Motion affects displayed samples, not accepted values or write ownership. Decoration tracks cannot hold Presence indefinitely. Cues carry origin and seat separately from Undo.

### 4.3 Parts, slots, and packs

`@part` attaches a node to the matching control descriptor in its placement scope; it does not grant a styling capability, create a handle, or publish an action. Descriptors validate required and optional placement, keyed pairings, and allowed repeated parts. Structural proof is followed by candidate validation for branches, slot projection, and rows. Skin metadata not consumed as a behavioral attachment has no control authority.

On a native node, `@export-part(public = private, cardinality: one)` publishes that node's declared private part; the RHS can be omitted for a same-name mapping. On a component call, the RHS resolves **only** in that particular callee's public table. The current template publishes the resulting endpoint under the LHS name. Validate each hop, cardinality, visibility, style property groups, and acyclicity. There is one declaration per public name; a single declaration may forward an already validated conditional endpoint. A repeated row cannot satisfy one public endpoint by picking a leaf. An absent optional endpoint matches nothing. An exiting node does not occupy an active endpoint. `Dialog::part(primary):hover` tests the endpoint; `Dialog:hover::part(primary)`, wildcard forwarding, and deep paths are invalid. The compiler records every hop and the runtime caches endpoint membership, so match never walks through a callee tree.

`@visual-from` resolves a generation-checked edge in the same template instance and keyed occupant. Each selected output names a native state or a descriptor-declared typed, public visual channel with a specific owner. The target's `data-visual-*` facts are read-only; an optional missing source clears the facts. `hover` and `focus-within` are presence bits: true inserts the projected attribute, false removes it. An ordinary Boolean attribute can instead be present with value false. An edge cannot read another projected edge. A style dependent on these facts may only affect admitted paint or compositing channels, never layout, hit geometry, structure, semantics, focus, or command eligibility. A transform qualifies only if it provably cannot affect picking. Updates cost work proportional to affected subscribers. A skin that wants to reveal an interactive action must obtain its eligibility from the controller independently of its opacity.

| Slot mode | Contract |
|---|---|
| Fragment | A supplied fragment replaces fallback. An explicit empty fragment is supplied, suppresses fallback, and projects zero nodes. `has_slot` tests supply; `slot_has_output` tests staged topology, and cannot feed its own topology. |
| Single-root merge | A structurally empty supplied fragment uses fallback, but still counts as supplied. A nonempty supplied fragment must resolve through template calls to exactly one provable native root; an uncertain zero/multiple result fails validation. Merge defaults apply only to supplied content. The projected root keeps its tag, identity, lexical scope, and precedence for ordinary properties; classes union. Conflicting structural part or owner is an error. An explicitly composed observer chain runs projected handlers before slot observers; two writers for one request are rejected. |
| Anchor wrapper | The projection site owns one explicit wrapper with the given handle and part; the caller retains focus and activation on its own child. The descriptor verifies anchor-only placement and the owning controller's trigger-wrapper policy. It adds no tab stop or independent activation. |
| Scoped | An ordinary fragment with typed named exports, for example `slot cell(row: row)`. The caller receives explicit lexical aliases or the original export names. An exported `NodeRef` is a scoped capability, not a textual lookup. Scoped exports can also accompany a wrapper or merge mode. |
| Transparent relay | `slot name(relay: true)` forwards the enclosing template's same-name slot input and its supply bit directly into a callee slot. Omission still selects the receiver's fallback; explicit empty stays supplied. Caller scope, scoped export mapping, and Props ownership survive. Keep the relay's labeled projection hop in retained identity, but do not synthesize a node, a nested fallback, or a second receiver. |

A fallback uses callee scope. Projected content uses caller lexical values and theme, augmented only by typed slot exports and the callee's template-level providers. A projection has its own authored site identity. Repeated use of a supplied body does not give two occurrences the same retained identity.

`param ...rest: Props` declares a structural, statically typed pack, last and unique among parameters. At a call, named arguments and `...{ ... }` are separate channels. A nested call can pass the received pack with `...rest`; a native body receives it with `...rest` as a leaf. The compiler proves one active receiver on every reachable branch for every admitted key, including mutability and optional-branch availability. Intersect caller grants, wrapper schema, and terminal schema at each hop. A pack is not an expression map. It passes complete declarations and their originating scope. It cannot create handles, change protected part ownership, forward a whole stylesheet, or overwrite a render-slot ID. Caller classes union with component contributions. Single-value a11y overrides require an explicit grant; references retain their authorization and source scope. Duplicate same-input canonical bindings are errors; two event writers for one request are a conflict rather than an implicit append. Lower slot defaults, native values, then forwarded caller values; commit policy belongs to the same declaration as the winning route. A newly added named parameter cannot steal a pack key.

### 4.4 Parameters, writes, events, and localization

Parameter HIR preserves `Omitted | Provided(expr) | ForwardedBinding(route)`. A default is evaluated only for `Omitted`; even after evaluating it, the presence variant remains available. `provided` is true for both supplied variants, including a provided or connected null. Omission is an error for a parameter without a default. `@inout()` authorizes two-way supply independently of requiredness; `@inout(required: true)` additionally requires a write route. `@forward` can represent all three modes without inventing a binding. A native port resolves the effective route first (`TwoWay`), then property presence (`Controlled`), otherwise controller-owned initialization (`Local`). `default-value` initializes the local mode and does not compete with `value`. Controlled mode without a request route is read-only, subject to the control's ordinary non-edit interactions.

`Writable` resolves to an explicitly mutable state, writable extern, forwarded route, writable provider, permitted constant vector channel, or a declared keyed-row field. A row write carries source, complete typed key chain, field/channel, binding and occupancy generations. It cannot use a display index, conditional result, computed value, or dynamically substituted path. A registered external row projection must expose a write codec and stable target verifier. Host vector changes and cancellation merge only the affected channel into the latest parent; they do not overwrite other edits. Ownership and eligibility are distinct from value consensus. Inspector HIR preserves `Same(T)`, `Same(null)`, `Mixed`, and `Unavailable(reason)`, and independent `driven`, read-only eligibility, and read-only reason. An em dash is presentation only. Each component channel can have its own draft and consensus.

A routed event provides one immutable origin, event payload, source and owner identities, seat, presenting surface, and transaction. Native events, including controller requests, follow the same path; registering a syntax handler does not give a skin the power to synthesize a controller event. A single emission to a nullable action reference is inactive while the reference is null, including for descriptor request availability. A compound handler is a bounded program, not a method. At most one handler owns a request; explicit observers cannot submit competing edits.

`set` changes only a proven UI-local route. `emit write_intent(host_path, value)` emits a typed `SetPath` commit proposal; it does not write host state. Ordinary `emit` produces a trigger with zero or one payload. Native handler execution:

1. Verify live origin, route, and eligibility; reserve or inherit one `TransactionId`.
2. Evaluate the selected operations in source order against the accepted snapshot plus earlier staged local writes. Disallow a host read after an intent to write the same base path in the invocation, including aliases. Skipped branches have no effects.
3. Check budgets, types, privacy, route generations, proposal validity, and all required confirmations before publishing any effect. A failure discards the batch.
4. Publish staged UI-local writes, then enqueue ordered intents under the same transaction. The host settles the domain operation and publishes accepted values or errors. Any closure or navigation that depends on acceptance must read accepted host state.

`Begin`, `Live`, `Commit`, and `Cancel` carry `ChangeSource`, `ChangeReason`, seat, surface, transaction, and channel. One edit lease owns a write target/channel at a time; the first eligible begin wins, another seat gets a busy result without stealing the lease or draft. Independent channels may be leased independently where the descriptor allows. Retire leases on incompatibility, cancellation, or owner loss. A late receipt may settle its matching pending `EditKey`, but cannot make accepted state older than the newest observed or accepted revision. Ignore duplicate, stale-generation, or unrelated receipts and outdated validation keys. Rejections preserve the editable draft and error when that editing session is still live. Domain multi-target changes use a stable starting target set; one `TransactionId` enables one host Undo entry but does not itself guarantee atomic domain mutation.

Wire `NoPayload` differs from `Payload(Null)` and `Payload(value)`. `action save()` declares no payload; `action save(String?)` requires one, possibly null. JSON is exactly `{"action":"save","payload":"absent"}` for no payload, `{"action":"save","payload":{"value":null}}` for explicit null, or the same value object holding the encoded non-null value. `action` is the exact host ID, not a source alias. Reject absent, extra or duplicate members, bare `payload:null`, and arity/nullability/type/codec mismatches before publishing any effect in the batch. Aliases of one host action ID must agree on arity, type, nullability, and codec; conflicting signatures fail check/link and mount admission even if only one alias is invoked.

The exact `u64` JSON value is a single-member object such as `{"$u64":"18446744073709551615"}`. The string is `0` or ASCII decimal without leading zero, sign, whitespace, decimal point, or exponent, and the magnitude must fit `u64`; reject a JSON number, an overflow, or additional members. `$u64` is reserved in wire value objects. Preserve the unsigned `UiValue` variant through typed keys, reflection, storage, action validation, bindgen decoders and dynamic host interning/dispatch. Plan 19b decodes both action ID and its checked envelope and preserves dynamic-host interop on this native boundary, not the former signed coercion or null elision. The internal `Option<UiValue>` can continue to represent `None` versus `Some(Null)`; this does not change the DrawList ABI. Proofs that intend no payload use `emit name()`.

`t` is a reserved intrinsic call shape, not an ordinary function: `t(S, domain: S, attr: S, args: Record, fallback: S)` allows the named fields in any order and permits omission; the key is required. Its typed `LocalizedMessage` HIR contains the static domain/key/attribute, typed named argument expressions, fallback identity, and source span. An omitted domain comes from the module profile, and omitted attribute means the message value. A literal fallback is an emergency display string, not an excuse for an absent required base message. The compiler validates against pinned catalog signatures, locale fallback edges, exact argument names and types, resolver capability profile, and output bounds. Numeric `count` and explicit other arguments drive Fluent selection; the translator owns word order, plural form, punctuation, and gender. Unknown catalogs are reported as unverified and cannot discharge a strict shipping check. Missing allowed translations are distinct from invalid signatures. Extraction reads HIR, including messages in semantic text, with stable keys, arguments, comments, and call sites. Locale or catalog revision dirties only dependent bindings. Resolver failures roll back partially produced output before fallback. Retain paired FSI/PDI, including under truncation, and keep paragraph direction independent of fallback locale. Format strings are not a substitute for localized sentences.

### 4.5 Themes, Portal ownership, input, and commands

Use one namespace per imported token vocabulary. An unqualified token read starts in the declaring module's projected namespace; an explicit alias selects that namespace. Within it, search nearest lexical tokens, inner-to-outer named subtree layers, active mount layers, then package defaults. The unaliased module can supply defaults for deliberately shared unqualified tokens; an explicit qualified read never falls through into a different alias. Aliases are typed dependencies; a reactive token is evaluated where declared. A trusted surface selects its effective palette and contrast, then the mount's ordered explicit layers. A theme can import several namespaces in one activation. Named density and subtree palette override are independent, and attach to scopes rather than OS windows. The App and Studio semantic vocabulary retains `surface`, `text`, `accent`, `border`, `status`, `space`, `radius`, and `font` groups; packages may supplement, not globally redefine, each other's tokens.

A Portal is a runtime presentation relation, not a second node tree. An overlay, native popup, or controller-managed layer carries four independent fields:

| Field | Owner and effect |
|---|---|
| Presenting surface and paint parent | Target mapping, safe area, DPI, clip, layer order, viewport placement, and compositing. |
| Lexical owner and slot caller | Parameters, state, references, providers, and the slot scoping rule. It is not changed by moving the paint parent. |
| Logical opener and layer chain | Opening generation, protected descendant chain, dismissal, focus return, and captured command route. The relation is acyclic. |
| Theme origin and overrides | Start at a unique valid opener when inherited; then apply explicit namespace, palette, contrast, and density overrides, or use the declaration scope for an overlay without a required opener. Slotted bodies still keep their caller theme. |

A typed opener ref can be supplied by a slot or captured from the active keyed row; it carries a live instance/occupancy stamp. A required ambiguous, retired, or missing opener prevents presentation or closes the current layer; it never grants authority by visual fallback. Reopening recomputes scope from the current opener. Placement projects side and alignment, available dimensions and pivot without inventing a new lexical owner. Target surface changes revoke stale hit/capture/focus receipts; an explicit host presentation receipt can hand off compatible logical state and IME.

`$(env.*)` belongs to `(tree, presenting_surface)`: viewport, breakpoints, scale, DPI, safe area, keyboard insets, locale/direction, contrast, color scheme, and motion/transparency preferences. The host may supply defaults and explicit per-surface overrides. The input router writes a projection table keyed by `(tree, surface_generation, seat_generation)`, where the generations identify specific live surface and seat incarnations, not reusable indices. It is not part of `DataStore`. Each flush snapshots the table and the injected view seat/role map at the same revision. Unqualified `$(input.*)` requires a view seat or `@input-seat`; `$(input.hud.device)` resolves the named role in that snapshot. Missing required role binding fails admission; a live tuple not yet observed reads the injected initial profile (by default keyboard/mouse device and glyph family, empty focus and engagement). Never inherit the latest value from another tuple.

Rebinding a role or view seat switches only its subscribers to the newly resolved tuple and invalidates their old route receipts. Destroying a surface or retiring a seat drops matching entries, invalidates their subscriptions and receipts, and cannot seed a new generation. A Portal transfer re-resolves the presenting-surface tuple and retires old hit/capture/focus receipts; it never copies the old input projection, even when a host receipt explicitly hands off compatible focus or IME. Notify only subscribers whose bound tuple or observed fields changed. Event origin retains touch emulation, pen, 3D ray, and agent provenance; IME preedit cannot change device classification and consumes Enter/Escape before shortcuts, including same-batch Commit+Enter. Press-time ownership holds until release or cancellation. Capture also tracks pointer, button, owner, and gesture. A tree has one logical geometry per `NodeId`; independent resolutions use independent mounts or trees sharing only host data.

`$(self.width)` and related metrics are previous settled box samples, zero before first layout. An isolated axis or independently supplied available constraint is required where a consumer could affect the measured axis. `@container(axis: inline)` validates that width is allocated independently of descendant intrinsic contributions; it is not a way to assert an unproved condition. Layout refreshes each subscriber at most once per independent layout update, with a bounded correction pass. A cycle or unavailable required constraint is diagnosed, not remeasured until it oscillates.

`provide` and `consume` are lexical contracts. `<=>` exports a route only to an `@inout` consumer accepting the same type and capability; otherwise the consumer receives a read view. A missing provider selects the declared typed fallback, a read-only value, or is an error if there is no fallback. A present nullable provider is not missing. `command-context` contributes only on its enclosing retained node, not on a bare template, handler, or projected fragment. Choose one retained owner when attaching it to a component call; zero or multiple eligible roots fail validation. HIR, reconciliation, `fret-core` lookup, and opener route capture must distinguish `Missing` (inherit), `Value(Null)` (resolve to the nullable value and stop), and `Mask` (stop with no value, including host fallback); non-null `Value(v)` stops with `v`. Removing an entry restores `Missing`, not `Mask`. Host fallback layers have explicit priority, domains, and lifetimes. Only the host can declare workspace sharing or authorize domain handles.

A keymap is installed per mount; a named map is selected by the node's registered focus/key-context field. A chord captures one route on its first stroke, using focus or hover-then-focus. Hover matching never moves keyboard focus. A disabled match consumes the gesture with its reason; a hidden match is ineligible. A complete shortcut that is also a prefix waits one second on the injected clock. An invalidated chord cancels; a mismatching stroke returns once to ordinary routing. Text editors and IME take their declared priority. Layers evaluate availability against the opening context and dispatch against the selection snapshot for that opening generation. Recheck tree, surface, seat, target, focus, domain, fallback lifetimes, and host authorization. A closing selection also checks post-close eligibility before dismissal, focus restoration, or queueing. Neither Portal paint parent nor theme is a substitute for this route.

### 4.6 Presence, virtualization, and privacy

A flush observes one input revision and has two phases:

1. **Phase A: Preflight, no live mutation.** Snapshot the revision and settle pure dependencies, including descriptor-marked presence inputs. Stage structural and keyed changes, effective ports, adapter ownership and snapshots, resource reservations, and built-in/custom controller preparations. Validate all of them before commit. Controller preparation works on snapshots and returns a commit plan, with no live updates, callbacks, events, focus or capture changes. If any preparation fails or the snapshot becomes stale, discard it; a batch containing both a close and an invalid row key leaves the open overlay and the rest of the live publication untouched.
2. **Phase B: Single Commit Point.** Under one publication guard, apply only validated plans. First retire/park old owners and freeze the last published display inputs and leases, subject to privacy revocation; revoke input, capture, command, semantic and modal eligibility and active-descendant links. Then commit surviving/entering payloads and controller projections, settle layout and placement, resolve focus, and expose the new epoch together. No validation or fallible host callbacks remain here. A `close + clear payload` batch uses old content for exit paint only. A parked overlay is not a retired row or exiting branch; `display: "none"` is not a Presence command.

Sample only the current transition epoch. Reverse from the current sample and invalidate old completion, restore-focus, and opening-generation receipts. Reopening may reuse a node but begins new interaction eligibility. Immediate completion covers missing/reduced motion; decorative infinite tracks cannot delay exit. Finite retirement has a profile deadline. Forced unmount and invalidated required opener cleanup reach logical descendants and release leases. Transition-end is an observation, not a cleanup requirement.

Eager `for row in (rows) key (row.id)` iterates the full list. It validates keys before publication; duplicate or missing keys fail, and an index cannot identify reorderable data. Adapter-owned `for row @virtual(adapter: "rows", capacity: 32, overscan: 4) { ... }` has no list or key expression; the adapter is the sole authority for row snapshot, key and revision. Adapters supply one revision with count, snapshot-at-index, `key_at`, key lookup, and a fixed or measurable size model. Validate the provider's global key index on ingestion; preflight capacity, ownership, visible collisions, generation and lookup consistency without traversing the whole UI. Fixed-topology pools reject dynamic row topology; other adapters must prove a bounded topology budget. Host children inside recyclable rows require a reset contract.

`DataTable` chooses exactly one owner in this order: supplied `slot row` (including explicit empty), else non-null `rows` (including `[]`), else the host `TableWindow` adapter. Only the last case attaches the guarded viewport `@virtual`; the other two do not require an adapter instance and cannot receive pooled host rows. Preflight the new owner before retiring any previous owner; commit the change and revoke the old rows' eligibility, edit leases, capture, and semantic projections in the same Presence transaction. Equal keys across different owners are not correspondence proof.

Same key/new revision refreshes label, indices, eligibility, and semantics without rebinding an equivalent session or changing its occupancy stamp. On park or reassignment, revoke old capture, edit, focus, commands, projections, and automation identity; reset locals and attached controllers before publishing the next occupant. `A -> B -> A` does not restore A's old generation. Deferred drops validate both source and `DropDestination`. An editor pin prevents ordinary window eviction but not deletion, filtering, disabling, or owner loss. Reveal a requested key first, then apply focus or active descendant after layout only if request, seat, owner, surface, and slot generation still match. Variable heights use estimates and measure visible or pinned bands; restore `key + within_row_offset`, then next surviving neighbor or previous if none. Mandatory visible, sticky, and pinned work takes priority over overscan; an over-capacity request reports insufficient capacity and does not grow without bound. Exit samples have a separate bounded budget and cannot block slot reuse indefinitely.

`Secret` applies to node provenance and data provenance. Node secrecy follows logical, source, slot, and layer ownership even when drawing elsewhere. Data secrecy follows aliases, fields, vector channels, computed/control output, interpolation, tokens, context, and control dependencies. A public output cannot leak private data through length, success flags, string width, layout, hit geometry, or a derived cue. Untrusted source cannot declassify; a trusted controller can expose a separately declared, explicitly authorized public value. Visual masking and path privacy are independent. A trusted host may read a private editor draft after an opaque submit request; ordinary DSL action payloads cannot read it.

Each controller output is a typed `(value, privacy, provenance)` projection, with privacy `Public | Secret`. Its effective privacy is Secret if any input, control dependency, or logical owner is Secret, even when its declared output channel normally carries public values. Only an explicit trusted-host authorization for a separate public output can override that propagation. In `form.rs`, `SecretLength`, `data-filled`, validity and `:invalid` derived from private drafts stay private, including all selector, geometry, accessibility, and command facts they drive. The trusted presenter may display authorized private cues; public observation omits them or uses a separately authorized public value independent of the secret. Redacting text alone does not authorize derived shapes or relations.

Use one redacted observation gate for external semantics, actions/relations, clipboard, test IDs and tokens, drag previews, traces, errors, DevTools, snapshots, and pixel export. The gate prepares a redacted view from one `(epoch, privacy_generation)` with safe geometry and resources, then rechecks both stamps immediately before issuing pixels, coordinates or `element_token`s together. `preview/pixels.rs` CPU and GPU export consume only this gated draw input, never the trusted presenter's ordinary DrawList or readback. Include exit samples, offscreen/material inputs, backdrops, textures and cached captures. If safe pixels cannot be constructed return `PixelsUnavailable(Privacy)`; if either stamp changes, discard the staged observation and retry from a fresh snapshot or refuse issuance. Tightening privacy invalidates old capture tokens and paint leases before new public observations; bytes already delivered cannot be recalled.

### 4.7 Shared `CustomTagSpec` descriptor

The owning Rust registration exports a canonical serialized descriptor. Built-ins export the same schema from `CONTROL_TAGS`. CLI, LSP, bindgen, runtime, preview, and patch consume the same bytes or identical validated representation. Reject duplicate JSON members and unknown fields, enum values, or required capabilities before canonicalization. Canonical bytes follow RFC 8785 JCS (UTF-8, recursively sorted object keys using UTF-16 code units, unchanged array order, canonical string and number serialization); the digest is SHA-256 of those bytes, stored outside the descriptor as lowercase hexadecimal. Locked asset and behavior registrations must match the digest. Providers cannot execute code by importing a descriptor or asset.

Tag resolution uses `(package, key)`: a qualified `alias::Key` resolves only in the package pinned by that alias; an unqualified key first checks the declaring package, then exactly one unaliased visible imported tag, then the built-in registry. Ambiguity at a tier is an error; a tag/template collision is still an error. Duplicate registrations of the same stable ID within a registry are rejected; repeated imports of one pinned registration are not new registrations. `check` validates against the descriptor without loading behavior. `preview` warns on missing host behavior and uses an inert result where permitted, with no simulated controller effects or authority. `mount` rejects a missing required behavior before publication; the behavior named by a retained tag is required, while an adapter guarded off by its validated `when` is inactive and requires no live attachment. A registered behavior with the wrong digest is an error, including in preview.

The wire envelope is JSON, with closed enums and named fields. A port's `commit` is a nonempty unique array of `"change" | "blur" | "enter"` when the port supports writes; its first value is the default. `using` selects from this array. Property, default, request, owner, part-pair, and output references resolve to their named tables and must agree in type, nullability, ownership and permissions. Names and set members are unique within their tables. The following descriptor must pass the same validator used for external registrations; optional empty tables are explicit here.

```json
{
  "schema": 1,
  "package": "timeline",
  "key": "Scrubber",
  "contract": 3,
  "behavior": "timeline.scrubber",
  "capabilities": ["routed-input"],
  "properties": [
    {"key":"visible","type":"Bool","nullable":false,"modes":["fixed","read","write"],"port":"visibility","forward":true},
    {"key":"default-visible","type":"Bool","nullable":false,"modes":["fixed","read"],"forward":false},
    {"key":"item-key","type":"RowKey","nullable":false,"modes":["fixed","read"],"forward":false}
  ],
  "ports": [
    {"id":"visibility","property":"visible","default":"default-visible","request":"visibility-change","phase":"presence","commit":["change"]}
  ],
  "parts": [
    {"id":"track","placement":"descendant","min":1,"max":1},
    {"id":"marker","placement":"descendant","min":0,"key":"item-key","pair":"marker-label"},
    {"id":"marker-label","placement":"descendant","min":0,"key":"item-key","pair":"marker"}
  ],
  "events": [
    {"key":"visibility-change","owner":"root","payload":{"kind":"value","type":"Bool","nullable":false}}
  ],
  "outputs": [
    {"key":"scrubbing","source":"track","owner":"controller","type":"Bool","visibility":"public","use":"paint"}
  ],
  "focus":{"owner":"track","parked_input":false},
  "active_descendant":null,
  "public_parts":[],
  "adapters":[],
  "types":[],
  "assets":[],
  "directives":[]
}
```

Normative Rust shape: `Descriptor { schema: u32, stable_id: PackageTag, contract: u32, behavior: BehaviorId, capabilities: Set<Capability>, properties: Vec<PropertySpec>, ports: Vec<PortSpec>, parts: Vec<PartSpec>, events: Vec<EventSpec>, outputs: Vec<ProjectionSpec>, focus: FocusSpec, active_descendant: Option<PartId>, public_parts: Vec<PublicPartSpec>, adapters: Vec<AdapterSpec>, types: Vec<TypeSpec>, assets: Vec<AssetSpec>, directives: Vec<DirectiveSpec> }`. `stable_id` serializes as `package` plus `key`. A property descriptor includes canonical aliases, type/codec, nullability, requiredness, defaults, permitted bindings/forwarding, and effects on layout, hit, match, privacy, and paint. Absent optional flags grant no capabilities. A port declares default, request, commit policies, and phase. Parts declare min/max, placement, ownership and key pairing; omitted max means bounded by the profile, not unbounded. Events identify source/owner and `none` versus typed nullable or nonnullable payload. Outputs name channel, type, owner, visibility, and safe consumer effects. Adapters declare supported topology, budgets and reset/lease protocols. Type descriptors name stable record and codec IDs; asset and directive descriptors specify typed schemas, capability and dependency domains. The registry rejects duplicate IDs, dangling references, contradictory permissions, and unproved effects. Descriptor discovery reports the unavailable capability rather than pretending an extension is a box.

The shared validator uses the following closed JSON record schema for the core envelope and controller tables. `?` marks an optional member, `[]` an array, `str` a nonempty string, `u32` an integral JSON number in the unsigned range, `bool` a JSON Boolean, and `enum(...)` an exact JSON string from the listed alternatives. IDs and type names are resolved by the descriptor registry. No additional members are accepted in these records.

| Record | Fields |
|---|---|
| Envelope | `schema: u32`, `package: str`, `key: str`, `contract: u32`, `behavior: str`, `capabilities: str[]`, `properties: Property[]`, `ports: Port[]`, `parts: Part[]`, `events: Event[]`, `outputs: Output[]`, `focus: Focus`, `active_descendant: str or null`, `public_parts: PublicPart[]`, `adapters: Adapter[]`, `types: TypeSpec[]`, `assets: AssetSpec[]`, `directives: DirectiveSpec[]` |
| Property | `key: str`, `type: str`, `nullable: bool`, `modes: enum(fixed, read, write)[]`, `forward: bool`, `port?: str`, `aliases?: str[]`, `codec?: str`, `required?: bool`, `default?: WireValue`, `effects?: enum(layout, hit, match, privacy, paint)[]` |
| Port | `id: str`, `property: str`, `default?: str`, `request?: str`, `phase: enum(presence, payload)`, `commit: enum(change, blur, enter)[]` |
| Part | `id: str`, `placement: enum(root, child, descendant)`, `min: u32`, `max?: u32`, `key?: str`, `pair?: str` |
| Event | `key: str`, `owner: str`, `payload: NoPayloadSpec or ValuePayloadSpec` |
| NoPayloadSpec | `kind: enum(none)` |
| ValuePayloadSpec | `kind: enum(value)`, `type: str`, `nullable: bool`, `codec?: str` |
| Output | `key: str`, `source: str`, `owner: enum(controller, core)`, `type: str`, `visibility: enum(public, secret)`, `use: enum(paint, presence-bit, attribute, semantics, input, layout)` |
| Focus | `owner: str`, `parked_input: bool` |
| PublicPart | `key: str`, `part: str`, `cardinality: enum(one, optional)`, `style_groups: str[]` |
| Adapter | `id: str`, `viewport: str`, `topology: enum(fixed, bounded)`, `capacity: u32`, `reset: str`, `lease: str` |
| TypeSpec | `id: str`, `codec: str`, `fields: FieldSpec[]` |
| FieldSpec | `key: str`, `type: str`, `nullable: bool`, `required: bool`, `writable: bool` |
| AssetSpec | `id: str`, `codec: str`, `capabilities: str[]` |
| DirectiveSpec | `key: str`, `payload: str`, `owners: str[]`, `capabilities: str[]`, `dependencies: str[]` |

`WireValue` uses the checked wire codecs in Section 4.4. Optional members are omitted rather than silently serialized as null, except for a nullable wire default. `schema` must select a recognized descriptor schema. Set arrays (capabilities, modes, aliases, effects, style groups, owners, dependencies) serialize in ascending key order; commit array order sets default priority, and all other array order is retained. Registry-owned codec, directive-payload grammar and profile IDs must resolve to the same pinned definitions in each consumer. Missing optional flags are false, optional sets empty, and optional references absent. Validate port backreferences in both directions, default property compatibility, request event payload and effective write permissions, part bounds and reciprocal pairing, key-property references (including `item-key` on paired parts), focus/active-descendant ownership, output sources, public endpoint cardinality, adapter viewport and budget, and normalized alias collisions. `root` denotes the retained control root; other part references resolve by ID. A write-enabled port requires a request and a nonempty unique commit list. Descriptor validation of the Scrubber example and cross-process JCS byte/digest equality are required corpus assertions.

Bindgen validates target Rust edition keywords and all normalized identifiers, including field, accessor, enum variant, and constant collisions. Names such as `do_2d` and `do2d` can collide after projection and need an explicit checked override. The generated manifest includes host paths, scoped locals, actions and payload codecs, templates, themes, slots, parts, assets, and dependency revisions. It distinguishes a flat external key from a vector channel. Source installation rewrites only validated import and asset-reference occurrences, including cues, against the same descriptors.

`@material` binds registered IDs and reflected, aligned fields in the existing 64-byte material payload. The `registered-material-id` codec maps reserved `0` to `Material::Pending`, a valid non-null value that draws the descriptor's fallback with no custom material lease. A nonzero ID is ready only with live registration, matching generation and reflection layout; unknown or stale nonzero IDs fail preflight. Publish a pending-to-ready replacement in one revision and invalidate obsolete leases; validate `material-param` names, offsets, types and alignment against reflection before uploading. Authored `@material(material, params: {float_0: mode, float_4: hue, float_8: 1})` uses descriptor-defined `ValueName` field aliases, not dotted property names. For the WorkbenchColorPicker fixture, pin `float_0`, `float_4`, `float_8` to the original `material-param.float` scalar offsets 0, 4, 8, and `vec4_16` to the original `material-param.vec4` offset 16. The static reflection schema is known even in Pending mode; Ready validates the actual registration against it before issuing any material lease.

Material binding does not compile arbitrary native behavior or define a new draw command. Host resources carry direction, revision, ownership lease, transfer, alpha and sampler metadata; a texture input is not an offscreen output. Reject undeclared read/write feedback. World transforms, scene occlusion, depth convention, and pass ownership remain host inputs. CPU fallback is a declared capability, not a promise of equivalent 3D picking. Civil dates, graphs, and timelines use registered record/engine seams and injected data; no date engine, scene engine, or domain mutation is added to core grammar.

### 4.8 Identity, CST, recovery, formatter, and PatchOp

| Identity | Contract |
|---|---|
| CST position | Physical document, source revision, byte range, and syntactic role. Ordinals, reusable green nodes, and hashes are not identities across revisions. |
| Author edit address | Physical document, declaration, lexical site path, and explicit `&handle` or `@anchor`. An anchor gives neither a public part nor write authority. |
| Retained instance | Mount, stable call and projection chain, branch/site label, complete typed business key chain, and effective node identity. Session retention separately requires compatible parent/owner, tag, effective route and policy, editor/port schema, and valid generations. |
| Automation | Scoped `test-id` selectors, rotating `AccessId`, and observation-scoped `element_token` tied to epoch, tree, surface, and occupant. Duplicates are ambiguous. `capture_id` binds pixels and coordinates to the same observation. |

`@anchor` is source-edit-only. It supplies no retained correspondence evidence. Handles must be unique among simultaneously active sites in a template instance and complete business-key scope. Branch labels must be unique in their immediate flow/projection owner. Prove correspondence for every call, projection, branch and keyed hop, starting from the mount. An unnamed sibling insertion, indistinguishable swap, or moved wrapper leaves a positional hop unproved. Reset that ancestor's entire retained subtree, including explicitly handled and keyed descendants, even when storage or `NodeId` is reused. Preview and apply use the same evidence and report `preserve`, `reset`, or `remove` with a reason.

| Resource | Proved corresponding and compatible | Unproved ancestor, incompatible session, or removal |
|---|---|---|
| Locals and scroll | Preserve edited locals and compatible scroll. Refresh pristine defaults. | Reinitialize locals and scroll for the replacement. |
| Draft and edit lease | Preserve when route, occupancy, policy and editor schema agree. | Cancel lease and discard draft. Invalidate old edit receipts. |
| IME | Preserve only with compatible live editor, seat and surface or authorized handoff. | Cancel composition. Reject late IME receipts. |
| Focus | Preserve the eligible target under the same owner and generation. | Revoke old focus and resolve fallback or a new request after layout. |
| Pointer capture | Preserve only with valid owner, gesture and surface generations. | Cancel capture and revoke old hit and gesture receipts. |
| `host_slot` children | Preserve with the same compatible retained attachment and lease. | Detach and retire old children. A new attachment requires a fresh host grant. |

Failed reload preserves the live program, tree, store, focus and in-flight transactions. Reusing a CST subtree supplies no retained evidence.

**CST choice: a custom compact green/red CST in `crates/fret-syntax`.** Rowan is a mature, WASM-usable alternative with event construction, immutable green sharing and excellent tooling precedents. It stores token text in green tokens, however, and source ownership, bounded lexing, and incremental reparse policy would still be Fret's responsibility. A flat borrowed AST would be smaller but cannot retain trivia, damaged structure, and editor sharing without creating a second scanner. Use immutable green chunks with kinds and relative byte widths, source-backed tokens that borrow immutable UTF-8 chunks, compact checked offsets, and red cursors that provide parent and absolute location on demand. Do not intern or copy trivia bytes into every token. Use safe Rust without platform I/O, native dependencies, or required proc macros; compile the same frontend for `wasm32-unknown-unknown`.

The CST is not retained by mounted nodes. Use checked chunk offsets and reject source that exceeds the profile's byte, offset or chunk-count limits before allocation or offset narrowing. Keep the direct `UiTree` gate `authored_tree_heap <= 8,350,000` bytes pre-layout and `<= 8,600,000` post-layout for the 10,000-node fixture. A second gate starts with equivalent UTF-8 `.fret` bytes, strictly compiles, mounts via `CompiledModule`, drops parse/editor handles and measures retained heap before and after layout. Apply the same tree thresholds, report retained HIR, provenance and source bytes separately, and fail if a CST/previous source revision remains reachable from runtime roots. Record peak parse and retained editor memory with and without pinned previous revisions. Count shared heap once in aggregate measurements.

On errors, insert zero-width `Missing` tokens or preserve actual input in an `Error` node. Recovery uses delimiter frames, expected-set/FIRST/FOLLOW boundaries, and bounded local strategies; it consumes input or exits a frame on each step. At a hard line, a missing RHS or ternary colon cannot consume the next property or node. Inside an unclosed group, preserve siblings when a credible landing point exists, but do not mistake a valid named argument for a property solely because it starts with `IDENT :`. Ambiguous recovery is labeled inferred. Unterminated raw text, interpolation, or nested comments may require scanning to EOF; after the budget, preserve the untouched suffix as an error range. Always retain original bytes and suppress cascades outside trusted boundaries.

Incremental lexing restarts from a checkpoint with known mode and delimiter state, converges only when state and token suffix agree, and reparses the smallest balanced region with equivalent entry/exit conditions. Otherwise widen, up to a full parse. Incremental and cold CST, diagnostics, export signatures, HIR, and dependency edges must agree. Cache separately by source revision, resolved projection and imported signatures/bodies, descriptors, catalog, reflection and sandbox profile. Recompile affected consumers when a style or body changes even if its signature does not. Cancel or discard stale LSP work. Recovering indexes may offer degraded hover or completion; rename, edits, packaging, bindgen, and mount require strict validation of their affected projections. Diagnostics carry stable code, primary and related spans, revisions, and validated fixes, not codes inferred from English.

Formatting uses local Wadler-Lindig groups only. Declaration lists use hard lines; long argument/record/list groups break at commas and use trailing commas. Never introduce an unparenthesized continuation, split a selector atom run/query/unit, reflow string internals, or reorder import, shorthand, rule, event, or child lists. Same-line trailing comments belong to the preceding item; consecutive doc comments belong to the next declaration; separated and dangling comments belong to the enclosing container. A moved item carries its owned comments. Preserve unknown balanced directives and error islands byte-for-byte. Validate lossless print, idempotence, normalized syntax/HIR equivalence, and comment attachment. LSP edits are sorted, non-overlapping edits over the smallest changed token ranges, preserving unchanged runs, checked against one document revision and UTF-16 boundaries. Full-document replacement is not the default. Examples below use legal compact blocks; the formatter may expand them.

**PatchOp v2** addresses physical sources, never runtime instances. A plan pins entry, exact bytes of every read physical source, ordered import projections and aliases, package/URI mappings, descriptor/profile/catalog/reflection digests, and affected lock records. Approval binds that baseline and the proposed operation sequence. Hashes verify bytes; they do not recover missing base text or establish identity.

```json

{
  "protocol": 2,
  "baseline": "opaque-snapshot-id",
  "ops": [{
    "op": "SetProperty",
    "target": {
      "document": "components/dialog.fret",
      "owner": "Dialog",
      "site": ["&panel"],
      "kind": "node"
    },
    "slot": {"kind":"bare","property":"opacity"},
    "expect": {"presence":"present","declaration":"opacity: 0.8","binding":"fixed"},
    "replacement": "opacity: 0.9"
  }]
}
```

`target` contains physical URI, owning declaration, lexical sites, and syntax role. It can include a verified import/call projection; the operation must state whether it edits the shared definition or a concrete authored call site. Style addresses include theme, layer, and rule anchor or an exact baseline CST path. A repeated selector string, clone, expanded line, business key, or green pointer alone is insufficient. Local session anchors may track nonintersecting edits for replanning; anonymous addresses across baselines require a new unique proof. Explicit addresses can be replanned on fresh bytes, not applied with old approval.

`SetProperty`, state/default/computed updates, and endpoint additions target canonical slots and require `expect` for exact prior declaration/binding or absence. `InsertBefore` checks parent, anchor, and sibling relationship. `Move` checks old and new parents, adjacency, and non-descendancy. `Remove` and `Replace` check the old role and CST digest. New targets are referenceable only by batch-local handles. Resolve operations against the original baseline before editing; reject overlapping writes, duplicate canonical slots, deleting a parent while modifying its child, moving a destination anchor, or ambiguous creation. Report `Stale` for changed baseline or lost session, `Ambiguous` for multiple qualified candidates, and `Conflict` for failed expectations, overlapping operations, or incompatible intentions. Never treat a missing target as an implicit upsert.

Generate the smallest CST edits, recompile every affected projection, and compare expected property winners, bindings, manifest, and control contracts. Validate hostless preview, identify host-only coverage limits, and report source and session impact. All projections of one source must agree on the bytes to publish. CLI publication rechecks approval, bytes, allowed physical targets and alias mappings immediately before writing. Stage all outputs and keep a durable journal of before/after hashes; rollback only files still equal to the staged result, preserving unrelated intervening edits as conflicts. MCP drafts are in-memory and preview-only. Native registry upgrades use the installed, projected base bytes, not merely upstream source or a hash. Three-way plans preserve disjoint edits and surface semantic conflicts such as a replaced footer losing its safety part. This upgrade protocol does not accept or convert older source grammars.

**Cutover order.** Land native sources, frontend, mirrors, and native install baselines before Plans 14b, 14c, 14d, 18 and 19. A clean native install records verified projected base bytes and associated lock metadata. An older installation must be explicitly replaced by a clean native install, with any local edits reviewed and reapplied separately, before it can use native three-way upgrade. Missing base bytes fail with a reinstall diagnostic. Plan 14d then tests native base/local/upstream merges and durable journal replay after a crash. Plan 18 audits the native paths and Plan 19a freezes this native grammar. Plan 15b asset bundles and Plan 17 platform window seams remain independent host deliveries.

## 5. Real-Component Equivalence Proofs

The proof baseline is checkout `a374aa0`. Each block is a complete replacement of the named source, not an isolated skeleton. Imports name dependencies from the same native cutover. The pinned fixture descriptors supply `TableColumn`, `TableRow`, `CommandItem`, `DockTab`, `InspectorRow`, `NumberCaps`, and the native controllers. Column, row, cell, option, and tab records retain their `id` and `label` fields; table rows contain `cells`; command items optionally include `disabled` and `shortcut`; tab records optionally include `dirty`, `closable`, and `disabled`. The Inspector descriptor provides the role-tagged field/channel/section/map-key shapes and writable projection routes defined by its controller. It exposes nullable `count: Int?` for collection rows, derived from the accepted collection cardinality when a collection is available, and null before a value is available. The renderer and controller contracts, not the spelling of local names or allocation IDs, define observational equality.

### 5.1 Button

`registries/fret-ui-app/components/button.fret`

```fret
@fret(1)

layer base {
    export style (.app-button) {
        min-width: 0px
        height: $(control.height)
        padding-start: $(space.lg)
        padding-end: $(space.lg)
        align-items: "center"
        justify-content: "center"
        gap: $(space.xs)
        cursor: "pointer"
        bg: $(accent.primary)
        border-width: 1px
        border-color: $(accent.primary)
        radius: $(radius.md)
        box-shadow: $(shadow.solid)
        @cue(click, "@fret-ui/app/cues/click", haptic: "light")
        @transition(bg, 80ms, "ease-out")
        @transition(border-color, 80ms, "ease-out")
    }
    export style (.app-button-text) {
        color: $(text.on-accent)
        font-family: $(font.ui)
        font-size: $(font.size-md)
        font-weight: 500
        text-align: "center"
        vertical-align: "center"
        text-box-trim: "cap-alphabetic"
        wrap: false
        text-overflow: "ellipsis"
    }
    style (.app-button-caption) { min-width: 0px; pointer-filter: "ignore-tree"; }
}

layer components {
    export style (.app-button:hover:not(:disabled)) { bg: $(accent.hover); border-color: $(accent.hover); }
    export style (.app-button:active:not(:disabled)) {
        bg: $(accent.active)
        border-color: $(accent.active)
        box-shadow: $(shadow.pressed)
        @transition(bg, 0ms, "linear")
        @transition(border-color, 0ms, "linear")
    }
    export style (.app-button[variant="secondary"]) {
        bg: $(surface.elevated); border-color: $(border.subtle); background-clip: $(surface.clip); box-shadow: $(shadow.control);
    }
    export style (.app-button[variant="secondary"]:hover:not(:disabled)) { bg: $(accent.subtle); border-color: $(border.default); }
    export style (.app-button[variant="secondary"]:active:not(:disabled)) { bg: $(surface.raised); border-color: $(border.default); box-shadow: $(shadow.control); }
    export style (.app-button-text[variant="secondary"]) { color: $(text.primary); }

    export style (.app-button[variant="outline"]) {
        bg: $(surface.input); border-color: $(border.default); background-clip: $(surface.clip); box-shadow: $(shadow.control);
    }
    export style (.app-button[variant="outline"]:hover:not(:disabled)) { bg: mix($(surface.input), $(surface.hover), 0.72); border-color: $(border.strong); }
    export style (.app-button[variant="outline"]:active:not(:disabled)) { bg: $(accent.subtle); border-color: $(border.strong); box-shadow: $(shadow.control); }
    export style (.app-button-text[variant="outline"]) { color: $(text.primary); }

    export style (.app-button[variant="ghost"]) {
        bg: alpha($(surface.base), 0); border-width: 0px; border-color: alpha($(border.default), 0); box-shadow: "none";
    }
    export style (.app-button[variant="ghost"]:hover:not(:disabled)) { bg: $(surface.hover); border-color: alpha($(border.default), 0); }
    export style (.app-button[variant="ghost"]:active:not(:disabled)) { bg: $(surface.pressed); border-color: alpha($(border.default), 0); box-shadow: "none"; }
    export style (.app-button-text[variant="ghost"]) { color: $(text.primary); }

    export style (.app-button[variant="destructive"]) { bg: $(status.danger-solid); border-color: $(status.danger-solid); }
    export style (.app-button[variant="destructive"]:hover:not(:disabled)) {
        bg: mix($(status.danger-solid), $(accent.hover), 0.12)
        border-color: mix($(status.danger-solid), $(accent.hover), 0.12)
    }
    export style (.app-button[variant="destructive"]:active:not(:disabled)) {
        bg: mix($(status.danger-solid), $(accent.active), 0.24)
        border-color: mix($(status.danger-solid), $(accent.active), 0.24)
    }
    export style (.app-button-text[variant="destructive"]) { color: $(status.danger-on-solid); }

    export recipe ButtonSize(size: ["xs", "sm", "md", "lg", "xl", "icon"]) {
        ("xs") {
            style (.app-button) { height: $(control.height-xs); padding-inline: $(space.sm); radius: $(radius.xs); }
            style (.app-button-text) { font-size: $(font.size-xs); }
        }
        ("sm") {
            style (.app-button) { height: $(control.height-sm); padding-inline: $(space.md); radius: $(radius.sm); }
            style (.app-button-text) { font-size: $(font.size-sm); }
        }
        ("lg") {
            style (.app-button) { height: $(control.height-lg); padding-inline: $(space.lg); }
        }
        ("xl") {
            style (.app-button) { height: $(control.height-xl); padding-inline: $(space.xl); radius: $(radius.lg); }
            style (.app-button-text) { font-size: $(font.size-lg); }
        }
        ("icon") {
            style (.app-button) { width: $(control.height); padding: 0px; }
        }
    }

    style (.app-hold-button[data-state="holding"]:not([data-progress="0"])) { border-color: $(border.focus); }
    style (.app-hold-button[data-state="holding"]:not([data-progress="0"]):hover[variant="secondary"]:not(:disabled),
           .app-hold-button[data-state="holding"]:not([data-progress="0"]):active[variant="secondary"]:not(:disabled)) {
        border-color: $(border.default)
    }
    style (.app-hold-button[data-state="holding"]:not([data-progress="0"]):hover[variant="outline"]:not(:disabled),
           .app-hold-button[data-state="holding"]:not([data-progress="0"]):active[variant="outline"]:not(:disabled)) {
        border-color: $(border.strong)
    }
    style (.app-hold-button[data-state="holding"]:not([data-progress="0"]):hover[variant="ghost"]:not(:disabled),
           .app-hold-button[data-state="holding"]:not([data-progress="0"]):active[variant="ghost"]:not(:disabled)) {
        border-color: alpha($(border.default), 0)
    }
    style (.app-hold-button[data-state="holding"]:not([data-progress="0"]):hover[variant="destructive"]:not(:disabled)) {
        border-color: mix($(status.danger-solid), $(accent.hover), 0.12)
    }
    style (.app-hold-button[data-state="holding"]:not([data-progress="0"]):active[variant="destructive"]:not(:disabled)) {
        border-color: mix($(status.danger-solid), $(accent.active), 0.24)
    }
    style (.app-hold-button[data-progress="1"]) { ring-width: 2px; ring-color: $(border.focus); }
    export style (.app-button:selected:not(:disabled)) { ring-width: 1px; ring-color: $(border.focus); }
    export style (.app-button:focus-visible:not(:disabled)) { ring-width: 2px; ring-offset: 1px; ring-color: $(border.focus); }
}

layer overrides {
    export style (.app-button:invalid:not(:disabled)) {
        border-width: 1px; border-color: $(status.danger); @transition(border-color, 0ms, "linear");
    }
    export style (.app-button:invalid:focus-visible:not(:disabled)) { ring-color: $(status.danger); }
    export style (.app-button:disabled) {
        bg: mix($(accent.primary), $(surface.input), $(control.disabled-fill-mix))
        border-color: mix($(accent.primary), $(surface.input), $(control.disabled-fill-mix))
        box-shadow: "none"
        cursor: "auto"
        @transition(bg, 0ms, "linear")
        @transition(border-color, 0ms, "linear")
    }
    export style (.app-button-text:disabled) { color: mix($(text.on-accent), $(text.disabled), 0.08); }
    export style (.app-button[variant="secondary"]:disabled) {
        bg: mix($(surface.elevated), $(surface.raised), 0.58); border-color: alpha($(border.subtle), 0.65);
    }
    export style (.app-button-text[variant="secondary"]:disabled) { color: mix($(text.secondary), $(text.disabled), 0.72); }
    export style (.app-button[variant="outline"]:disabled) {
        bg: mix($(surface.input), $(surface.base), 0.58); border-color: alpha($(border.default), 0.65);
    }
    export style (.app-button-text[variant="outline"]:disabled) { color: mix($(text.secondary), $(text.disabled), 0.72); }
    export style (.app-button[variant="ghost"]:disabled) { bg: alpha($(surface.base), 0); border-color: alpha($(border.default), 0); }
    export style (.app-button-text[variant="ghost"]:disabled) { color: mix($(text.secondary), $(text.disabled), 0.72); }
    export style (.app-button[variant="destructive"]:disabled) {
        bg: mix($(status.danger-solid), $(surface.input), $(control.disabled-fill-mix))
        border-color: mix($(status.danger-solid), $(surface.input), $(control.disabled-fill-mix))
    }
    export style (.app-button-text[variant="destructive"]:disabled) { color: mix($(status.danger-on-solid), $(text.disabled), 0.08); }
}

// Icon buttons still need a label. Supply the artwork through prefix or suffix.
export template Button {
    param label: String = "Apply"
    param variant: String = "solid"
    param size: String = "md"
    param disabled: Bool = false
    param selected: Bool = false
    param action: Action? = null
    param payload: Value? = null
    param part: PartName? = null
    param role: Role? = null
    param hold_duration: Duration? = null
    param ...rest: Props
    computed show_caption: Bool = size != "icon" || (!has_slot("prefix") && !has_slot("suffix"))

    if (hold_duration != null) @branch("hold-variant") {
        HoldButton(
            label: label, variant: variant, size: size, disabled: disabled, selected: selected,
            action: action, payload: payload, part: part, role: role, hold_duration: hold_duration,
            show_caption: show_caption,
        ) ...rest {
            slot prefix(relay: true) @branch("hold-prefix")
            slot suffix(relay: true) @branch("hold-suffix")
        }
    } else @branch("standalone-button") {
        AppButtonFace(
            label: label, variant: variant, size: size, disabled: disabled, selected: selected,
            action: action, payload: payload, part: part, role: role, show_caption: show_caption,
        ) ...rest {
            slot prefix(relay: true) @branch("button-prefix")
            slot suffix(relay: true) @branch("button-suffix")
        }
    }
}

template AppButtonFace {
    param label: String
    param variant: String
    param size: String
    param disabled: Bool
    param selected: Bool
    param action: Action?
    param payload: Value?
    param part: PartName?
    param role: Role?
    param show_caption: Bool
    param ...rest: Props

    if (part == "trigger" || part == "close") @branch("owned-trigger") {
        button &button @part(name: part) {
            class: "app-button app-button-text"; variant: variant; size: size; aria-label: label;
            disabled: disabled; selected: selected; role: role;
            on click => { if (payload == null) { emit action(); } else { emit action(payload); } }
            ...rest
            slot prefix @branch("prefix")
            if (show_caption) @branch("button-has-caption") {
                text &caption @part(caption) { class: "app-button-text app-button-caption"; value: label; variant: variant; size: size; }
            }
            slot suffix @branch("suffix")
        }
    } else @branch("base-trigger") {
        base_button &button @part(name: part ?? "control") {
            class: "app-button app-button-text"; variant: variant; size: size; aria-label: label;
            focusable: true; disabled: disabled; selected: selected; role: role;
            on press => { if (payload == null) { emit action(); } else { emit action(payload); } }
            ...rest
            slot prefix @branch("prefix")
            if (show_caption) @branch("button-has-caption") {
                text &caption @part(caption) { class: "app-button-text app-button-caption"; value: label; variant: variant; size: size; }
            }
            slot suffix @branch("suffix")
        }
    }
}

template HoldButton {
    param label: String = "Confirm"
    param action: Action? = null
    param payload: Value? = null
    param hold_duration: Duration = 600ms
    param disabled: Bool = false
    param variant: String = "solid"
    param size: String = "md"
    param selected: Bool = false
    param part: PartName? = null
    param role: Role? = null
    param show_caption: Bool = true
    param ...rest: Props

    hold_button &hold_button_control @part(name: part ?? "control") {
        hold-duration: hold_duration; min-width: 0px; ...rest;
        box &hold_button @part(trigger) {
            class: "app-button app-button-text app-hold-button"; aria-label: label; variant: variant; size: size;
            disabled: disabled; selected: selected; role: role;
            on press => { if (payload == null) { emit action(); } else { emit action(payload); } }
            slot prefix @branch("prefix")
            if (show_caption) @branch("button-has-caption") {
                text &caption @part(caption) { class: "app-button-text app-button-caption"; value: label; variant: variant; size: size; }
            }
            slot suffix @branch("suffix")
        }
    }
}
```

**Equivalence checks.** The five variants, six sizes, base typography, native face classes, cues, and all motion timings remain available. The recipe contributes exactly the eight original size rules; `md` keeps base values. Holding border and completed-progress ring collisions are made explicit under two-tier matching. Selected/focus, invalid/focus, and disabled variant winners are preserved for the shipped stylesheet. Native owner-trigger, standalone Base, and hold branches keep their separate endpoints and event kinds. Prefix/suffix supply, caption omission, accessible label, optional payload, and one active pack receiver are preserved. A pre-cutover caller relying on specificity counting must express its ordering explicitly; the native cascade does not promise the old result for arbitrary external styles.

### 5.2 ConfirmDialog, AlertDialog, Tooltip, and HoverCard

`registries/fret-ui-app/components/confirm_dialog.fret`

```fret
@fret(1)
import "button.fret"
import "dialog.fret"

export template ConfirmDialog {
    param open: Bool? = null @inout()
    param title: String = "Confirm action"
    param description: String = ""
    param trigger_label: String = "Open confirmation"
    param cancel_label: String = "Cancel"
    param confirm_label: String = "Confirm"
    param destructive: Bool = false
    param on_open: Action? = null
    param on_cancel: Action? = null
    param on_confirm: Action? = null
    param dismiss_on_backdrop: Bool = false
    param ...rest: Props

    alert_dialog &confirm_dialog @part(root) @forward(open, open) {
        class: "app-dialog"; delegate-open: on_open != null; delegate-close: provided(open) || on_cancel != null;
        trigger-wrapper: has_slot("trigger"); allow-alert-backdrop: dismiss_on_backdrop;
        scrim-color: $(scrim.modal)
        scrim-blur: $(env.reduced-transparency) || $(env.high-contrast) ? 0px : $(overlay.blur)
        ...rest
        if (has_slot("trigger")) @branch("confirm-dialog-custom-trigger") {
            slot trigger(anchor: true, part: trigger, handle: &confirm_dialog_anchor) @branch("confirm-dialog-trigger")
        } else {
            button &confirm_dialog_open @part(trigger) {
                class: "app-button app-button-text"; variant: "outline"; label: trigger_label;
                on click => emit on_open();
            }
        }
        box &dialog_panel @part(content) {
            class: "app-overlay-surface app-overlay-motion app-dialog-panel"
            width: min(416px, $(env.vw) - 2 * $(space.lg))
            labelled-by: &dialog_title; described-by: &dialog_description;
            on dismiss => emit on_cancel();
            box @part(panel) {
                flex-direction: "column"; gap: $(space.md);
                text &dialog_title @part(title) { class: "app-overlay-title"; value: title; }
                text &dialog_description @part(description) { class: "app-overlay-description"; value: description == "" ? title : description; }
                slot body @branch("confirm-dialog-body")
                box &dialog_footer @part(footer) {
                    class: "app-dialog-footer"
                    slot footer @branch("confirm-dialog-footer") {
                        if (on_cancel == null) @branch("confirm-dialog-default-cancel") {
                            button &confirm_dialog_cancel @part(safe-action) {
                                class: "app-button app-button-text"; variant: "outline"; label: cancel_label;
                                on click => {
                                    if (provided(open) && local_route(open)) {
                                        set open = false
                                    } else if (connected(open)) {
                                        emit write_intent(open, false)
                                    }
                                }
                            }
                        } else {
                            button &confirm_dialog_cancel @part(safe-action) {
                                class: "app-button app-button-text"; variant: "outline"; label: cancel_label;
                                on click => emit on_cancel();
                            }
                        }
                        button &confirm_dialog_confirm {
                            class: "app-button app-button-text"; variant: destructive ? "destructive" : "solid"; label: confirm_label;
                            on click => emit on_confirm();
                        }
                    }
                }
            }
        }
    }
}

export template AlertDialog {
    param open: Bool @inout()
    param title: String = "Confirm action"
    param description: String = ""
    param trigger_label: String = "Open confirmation"
    param cancel_label: String = "Cancel"
    param confirm_label: String = "Confirm"
    param destructive: Bool = false
    param on_open_change: Action? = null
    param on_confirm: Action? = null
    param ...rest: Props

    alert_dialog &alert_dialog @forward(open, open) {
        on open-change(change) => emit on_open_change(change.value)
        trigger-wrapper: has_slot("trigger")
        scrim-color: $(scrim.modal)
        scrim-blur: $(env.reduced-transparency) || $(env.high-contrast) ? 0px : $(overlay.blur)
        ...rest
        if (has_slot("trigger")) @branch("alert-dialog-custom-trigger") {
            slot trigger(anchor: true, part: trigger, handle: &alert_dialog_anchor) @branch("alert-dialog-trigger")
        } else {
            button &alert_dialog_open @part(trigger) { class: "app-button app-button-text"; variant: "outline"; label: trigger_label; }
        }
        box &alert_dialog_panel @part(content) {
            class: "app-overlay-surface app-overlay-motion app-dialog-panel"
            width: min(416px, $(env.vw) - 2 * $(space.lg))
            labelled-by: &alert_dialog_title; described-by: &alert_dialog_description;
            box @part(panel) {
                flex-direction: "column"; gap: $(space.md);
                text &alert_dialog_title @part(title) { class: "app-overlay-title"; value: title; }
                text &alert_dialog_description @part(description) { class: "app-overlay-description"; value: description == "" ? title : description; }
                slot body @branch("alert-dialog-body")
                box &alert_dialog_footer {
                    class: "app-dialog-footer"
                    button &alert_dialog_cancel @part(safe-action) { class: "app-button app-button-text"; variant: "outline"; label: cancel_label; }
                    slot actions @branch("alert-dialog-actions") {
                        button &alert_dialog_confirm {
                            class: "app-button app-button-text"; variant: destructive ? "destructive" : "solid"; label: confirm_label;
                            on click => emit on_confirm();
                        }
                    }
                }
            }
        }
    }
}
```

For `ConfirmDialog`, when the footer is not supplied, strict check proves and candidate preflight rechecks `on_cancel != null || local_route(open) || connected(open)` against the effective open port. In this port-availability test, `local_route(open)` includes the controller-owned close route of an omitted `open` forwarded in Local mode. The native safe-action then closes through the controller with `delegate-close: false`; the `provided(open)` guard prevents `set` against the omitted parameter. For an explicit UI-local route the handler uses `set`; for a host route it emits an intent and waits for acceptance. `on_cancel` takes priority over either. Reject a one-way `open: true` with neither `on_cancel` nor a supplied footer; a supplied footer replaces the default Cancel and owns its close wiring subject to the descriptor's safety-part rules. `AlertDialog` requires supply but forwards either `open: expr` with an `on_open_change` request handler, or `open <=> path` without inventing a second writer. A non-null request writer accompanying a writable route conflicts unless the descriptor expressly admits it as a non-writing observer.

`registries/fret-ui-app/components/tooltip.fret`

```fret
@fret(1)
import "button.fret"
import "overlay_motion.fret"
import "@fret-ui/icons/index.fret" as icons

layer components {
    style (.app-tooltip) { align-items: "start"; pointer-filter: "ignore-self"; }
    style (.app-tooltip.custom-trigger) { align-self: "start"; }
    style (.app-tooltip-panel) { padding: $(space.sm); gap: 0px; pointer-filter: "ignore-tree"; }
    style (.app-hover-card) { min-width: 0px; align-items: "start"; }
    style (.app-hover-card-panel) { gap: $(space.sm); padding: $(space.md); }
}

export template Tooltip {
    param trigger_label: String = "Help"
    param message: String = ""
    param ...rest: Props
    if (message != "") @branch("tooltip-with-message") {
        tooltip &tooltip @part(root) @class(custom-trigger, has_slot("trigger")) {
            class: "app-tooltip"; trigger-wrapper: has_slot("trigger"); ...rest;
            if (has_slot("trigger")) @branch("tooltip-custom-trigger") {
                slot trigger(anchor: true, part: trigger, handle: &tooltip_anchor, tooltip_text: message) @branch("slot-trigger")
            } else {
                TooltipTrigger(label: trigger_label)
            }
            text &tooltip_panel @part(content) {
                class: "app-overlay-surface app-overlay-description app-tooltip-panel"
                max-width: min(272px, $(env.vw) - 2 * $(space.lg))
                value: message
            }
        }
    } else {
        box &tooltip @part(root) @class(custom-trigger, has_slot("trigger")) {
            class: "app-tooltip"; ...rest;
            slot trigger(tooltip_text: message) @branch("slot-trigger") {
                TooltipTrigger(label: trigger_label)
            }
        }
    }
}

template TooltipTrigger {
    param label: String
    box &tooltip_trigger @part(trigger) {
        class: "app-button app-button-text"; variant: "outline"; size: "sm"; focusable: true; labelled-by: &tooltip_label;
        icons::Icon(path: $(icons::icon.info), size: 14px) ...{
            color: $(text.muted); pointer-filter: "ignore-tree";
        }
        text &tooltip_label @part(label) {
            class: "app-button-text"; variant: "outline"; size: "sm"; value: label; pointer-filter: "ignore-tree";
        }
    }
}

export template HoverCard {
    param trigger_label: String = "Preview"
    param title: String = "Details"
    param description: String = ""
    param delay: Duration = 400ms
    param ...rest: Props
    hover_card &hover_card {
        class: "app-hover-card"; delay: delay; ...rest;
        slot trigger(merge: true, part: trigger) @branch("hover-card-trigger") {
            Button(part: "trigger", variant: "outline", size: "sm", label: trigger_label)
        }
        box &hover_card_panel @part(content) {
            class: "app-overlay-surface app-overlay-motion app-overlay-motion-anchored app-hover-card-panel"
            width: min(272px, $(env.vw) - 2 * $(space.lg))
            labelled-by: &hover_card_title; described-by: &hover_card_description;
            text &hover_card_title @part(title) { class: "app-overlay-title"; value: title; }
            if (description != "") {
                text &hover_card_description @part(description) { class: "app-overlay-description"; value: description; }
            }
            slot default @branch("hover-card-body")
        }
    }
}
```

**Equivalence checks.** ConfirmDialog keeps delegated open/close, optional backdrop dismissal, scrim reduction, fallback description, body and footer replacement, and the default cancellation route. A host-owned open value changes only on settlement. AlertDialog keeps its safe action outside the replaceable `actions` slot and forwards the controller's open-change value. The wrapper triggers attach positioning without creating a second tab stop; the supplied trigger retains its activation and focus. Tooltip with an empty message mounts no tooltip controller and still exports `tooltip_text`. HoverCard uses the actual supplied single root, never a wrapper for that root; empty supply uses the Button fallback, and a conflicting part or multiple roots is rejected rather than silently attached to the wrong controller. Labels, descriptions, width caps, icon, motion hooks, and part ownership stay intact.

### 5.3 CommandPalette

`registries/fret-ui-app/components/command_palette.fret`

```fret
@fret(1)
import "button.fret"
import "field.fret"
import "overlay_motion.fret"
import "@fret-ui/icons/index.fret" as icons

layer components {
    style (.app-command-palette) { min-width: 0px; flex-direction: "column"; align-items: "stretch"; gap: $(space.sm); }
    style (.app-command-panel.app-overlay-surface) { gap: $(space.sm); padding: $(space.lg); }
    style (.app-command-panel[presentation="embedded"]) { box-shadow: $(shadow.control); }
    style (.app-command-header) { flex-shrink: 0; align-items: "center"; justify-content: "space-between"; gap: $(space.sm); }
    style (.app-command-results) { min-height: 0px; flex-direction: "column"; gap: $(space.xs) / 2; overscroll-behavior: "contain"; }
    style (.app-command-empty) { padding: $(space.sm); color: $(text.secondary); font-family: $(font.ui); font-size: $(font.size-sm); }

    export style (.app-command-result) {
        width: 100%; min-height: $(control.row-height); flex-shrink: 0;
        padding: $(space.xs); padding-start: $(space.sm); padding-end: $(space.sm);
        gap: $(space.sm); align-items: "center"; justify-content: "space-between";
        radius: $(radius.sm); color: $(text.primary); font-family: $(font.ui); font-size: $(font.size-md);
        text-align: "start"; text-box-trim: "cap-alphabetic"; cursor: "pointer";
        @transition(bg, 80ms, "ease-out");
    }
    export style (.app-command-result:hover:not(:disabled)) { bg: $(surface.hover); }
    export style (.app-command-result:focus-visible) { bg: $(surface.hover); ring-color: $(border.focus); ring-width: 2px; ring-offset: 1px; }
    export style (.app-command-result[data-active="true"]) { bg: $(surface.hover); }
    export style (.app-command-result:active:not(:disabled)) { bg: $(surface.pressed); @transition(bg, 0ms, "linear"); }
    export style (.app-command-result:disabled) { color: $(text.disabled); cursor: "auto"; }
    style (.app-command-result-label) {
        min-width: 0px; color: $(text.primary); font-family: $(font.ui); font-size: $(font.size-md);
        text-box-trim: "cap-alphabetic"; overflow-wrap: "anywhere"; pointer-filter: "ignore-tree";
    }
    style (.app-command-result-shortcut) {
        flex-shrink: 0; color: $(text.secondary); font-family: $(font.mono); font-features: "liga=0, calt=0";
        font-size: $(font.size-sm); text-box-trim: "cap-alphabetic"; pointer-filter: "ignore-tree";
    }
    style (.app-command-result-label:disabled) { color: $(text.disabled); }
    style (.app-command-result-shortcut:disabled) { color: $(text.disabled); }
}

template AppRegisteredCommand {
    box @part(option) {
        class: "app-command-result"
        text @part(option-label) { class: "app-command-result-label"; }
        text @part(shortcut) { class: "app-command-result-shortcut"; }
    }
}

export template CommandPalette {
    param query: String? = null @inout()
    param items: List<CommandItem>? = null
    param open: Bool? = null @inout()
    param presentation: String = "modal"
    param title: String = "Command palette"
    param trigger_label: String = "Open command palette"
    param close_label: String = "Close"
    param search_label: String = "Search commands"
    param empty_label: String = "No matching commands"
    param results_height: Length = 96px
    param on_open: Action? = null
    param on_dismiss: Action? = null
    param on_select: Action? = null
    param ...rest: Props
    state local_query: String = ""
    computed search_query: String = connected(query) || query != null ? (query ?? "") : local_query
    @tokens {
        command-palette.matches: filter_contains(items, "label", search_query)
    }

    command_palette &command_palette @part(root) @forward(open, open) {
        class: "app-command-palette"; query: search_query; presentation: presentation; placement-inset: $(space.xl);
        authored-results: items != null || has_slot("results")
        scrim-color: $(scrim.modal)
        backdrop-blur: presentation != "embedded" && !$(env.high-contrast) && !$(env.reduced-transparency) ? $(overlay.blur) : 0px
        ...rest
        if (presentation != "embedded" || has_slot("trigger")) @branch("command-palette-show-trigger") {
            box &command_palette_anchor @part(anchor) {
                slot trigger @branch("slot-trigger") {
                    button &command_palette_trigger @part(trigger) {
                        class: "app-button app-button-text"; variant: "outline"; size: "sm"; aria-label: trigger_label;
                        on click => emit on_open();
                        icons::Icon(path: $(icons::icon.search), size: 14px) ...{
                            color: $(text.secondary); pointer-filter: "ignore-tree";
                        }
                        text { class: "app-button-text"; variant: "outline"; size: "sm"; value: trigger_label; pointer-filter: "ignore-tree"; }
                    }
                }
            }
        }
        box &command_palette_panel @part(content) @class(app-overlay-motion, presentation != "embedded") {
            class: "app-overlay-surface app-command-panel"
            presentation: presentation
            width: presentation == "embedded" ? 100% : min(416px, $(env.vw) - 2 * $(space.lg))
            role: presentation == "embedded" ? "box" : "dialog"
            labelled-by: &command_palette_title
            on dismiss => emit on_dismiss()
            box &command_palette_header @part(header) {
                class: "app-command-header"
                text &command_palette_title @part(title) { class: "app-overlay-title"; value: title; }
                if (on_dismiss != null) @branch("command-palette-can-close") {
                    button &command_palette_close @part(close) {
                        class: "app-button app-button-text"; variant: "ghost"; size: "sm"; label: close_label;
                        on click => emit on_dismiss();
                    }
                }
            }
            text &command_palette_search_label @part(search-label) { class: "app-field-label"; value: search_label; }
            if (connected(query) || query != null) @branch("command-palette-controlled-search") {
                text_input &command_palette_search @part(input) @forward(value, query, using: change) {
                    class: "app-input-group app-field-control"; labelled-by: &command_palette_search_label; autofocus: true;
                }
            } else {
                text_input &command_palette_search @part(input) {
                    class: "app-input-group app-field-control"; labelled-by: &command_palette_search_label;
                    value <=> local_query using change; autofocus: true;
                }
            }
            scroll_view &command_palette_results @part(results) {
                class: "app-command-results"; height: results_height;
                if (!has_slot("results") || items != null) @branch("command-palette-no-items") {
                    text &command_palette_empty @part(empty) {
                        class: "app-command-empty"; role: "status"; aria-live: "polite"; value: empty_label;
                    }
                }
                slot results(search_query: search_query, matches: $(command-palette.matches), search_label_ref: &command_palette_search_label) @branch("slot-results") {
                    for item in (items) key (item.id) @branch("command-palette-items") {
                        button &command_palette_item @part(option) {
                            item-key: item.id; class: "app-command-result"; aria-label: item.label; disabled: item.disabled == true;
                            on click => emit on_select(item.id);
                            text &command_palette_item_label @part(option-label) { class: "app-command-result-label"; value: item.label; }
                            if (item.shortcut != null && item.shortcut != "") @branch("command-palette-item-has-shortcut") {
                                text &command_palette_item_shortcut { class: "app-command-result-shortcut"; value: item.shortcut; }
                            }
                        }
                    }
                    if (items == null) @branch("command-palette-registered") {
                        AppRegisteredCommand &command_slot_1
                        AppRegisteredCommand &command_slot_2
                        AppRegisteredCommand &command_slot_3
                        AppRegisteredCommand &command_slot_4
                        AppRegisteredCommand &command_slot_5
                        AppRegisteredCommand &command_slot_6
                    }
                }
            }
            slot footer @branch("slot-footer")
        }
    }
}
```

**Equivalence checks.** Retain modal/embedded placement, optional trigger and close, scrim/blur rules, autofocus and label link, scroll, empty announcement, and all six registration slots. With omitted `open` the controller is Local and the default trigger opens it; one-way `open` is Controlled, and `open <=> path` is TwoWay. The descriptor's effective Boolean (null reads closed when supplied) drives Presence and the trigger's expanded semantic state in the same commit. Query omission and one-way null use `local_query`; a non-null one-way query is Controlled. A connected null keeps its route and clears both displayed text and the controller's previous query. Both writable query paths use `change`. The results projection receives the effective query, nullable filtered matches, and a `NodeRef` for the search label that callers may optionally import as a scoped export. Fallback supplies the **original** items to Base. `items: []` is authored empty, not registered mode.

### 5.4 DataTable and Workbench Inspector

`registries/fret-ui-app/components/data_table.fret`

```fret
@fret(1)

style (.app-data-table) {
    width: 100%; min-width: 0px; flex-direction: "column"; clip-children: true;
    bg: $(surface.raised); border-width: 1px; border-color: $(border.subtle); radius: $(radius.lg);
}
style (.app-data-table.card) { border-width: 0px; radius: $(radius.md); }
export style (.app-data-table-columns) {
    width: 100%; align-items: "center"; border-bottom-width: 1px; border-color: $(border.subtle); bg: $(surface.elevated);
}
style (.app-data-table-viewport) {
    width: 100%; flex-direction: "column"; flex-shrink: 0; clip-children: true;
    overscroll-behavior: "contain"; bg: $(surface.base);
}
export style (.app-data-table-row) {
    width: 100%; align-items: "center"; flex-shrink: 0; bg: $(surface.raised);
    border-bottom-width: 1px; border-color: $(border.subtle); @transition(bg, 80ms, "ease");
}
export style (.app-data-table-row:hover) { bg: $(surface.elevated); }
export style (.app-data-table-row:focus-visible) { ring-width: 2px; ring-offset: -2px; ring-color: $(border.focus); }
export style (.app-data-table-row:selected) { bg: $(accent.subtle); }
export style (.app-data-table-row:selected:hover) { bg: $(accent.subtle); }
export style (.app-data-table-row.last-row) { border-bottom-width: 0px; }

export style (.app-data-table-cell) {
    width: 0px; min-width: 0px; flex-grow: 1; padding: $(space.xs); padding-start: $(space.md); padding-end: $(space.md);
    color: $(text.primary); font-family: $(font.ui); font-size: $(font.size-md);
    text-align: "start"; text-overflow: "ellipsis"; max-lines: 1; font-variant-numeric: "tabular";
}
export style (.app-data-table-cell.app-data-table-column) { color: $(text.secondary); font-size: $(font.size-sm); font-weight: 600; }
export style (.app-data-table-cell:selected) { bg: $(accent.subtle); }
export style (.app-data-table-cell:focus-visible) { ring-width: 2px; ring-offset: -2px; ring-color: $(border.focus); }
style (.app-data-table-empty) {
    width: 100%; padding: $(space.md); color: $(text.secondary); font-family: $(font.ui); font-size: $(font.size-sm);
}

// Supply column records or project sized cells with role="columnheader".
// Virtual column IDs must match the host ColumnDef keys.
// Supply preview rows, or project the row slot to replace the entire row collection.
// To use TableWindow, omit rows and the row slot and register DATA_TABLE_TAG.
// The kit reconciles its row pool; the host positions nodes from TableWindow and supplies the skin.
// The cell slot receives row in each eager preview row.
// Give the last logical row the last-row class when projecting the row slot.
// Use variant="card" when a surrounding card supplies the outer border.
export template DataTable {
    param label: String = "Data table"
    param variant: String = "default"
    param row_height: Length = 30px
    param viewport_height: Length = 96px
    param columns: List<TableColumn>? = null
    param rows: List<TableRow>? = null
    param selected: RowKey? = null
    param empty: Bool = false
    param empty_label: String = "No rows"
    param ...rest: Props
    box &data_table @part(root) @class(card, variant == "card") {
        class: "app-data-table"; role: "table"; aria-label: label; ...rest;
        if (has_slot("header")) @branch("data-table-has-header") {
            box &data_table_header @part(header) {
                align-items: "center"; padding: $(space.sm); padding-start: $(space.md); padding-end: $(space.md);
                border-bottom-width: 1px; border-color: $(border.subtle);
                slot header @branch("slot-header")
            }
        }
        if (has_slot("columns") || len(columns) > 0) @branch("data-table-has-columns") {
            box &data_table_columns @part(columns) {
                class: "app-data-table-columns"; role: "row";
                slot columns @branch("slot-columns") {
                    if (rows == null) @branch("virtual-columns") {
                        for column in (columns) key (column.id) @branch("columns") {
                            text @part(column) {
                                class: "app-data-table-cell app-data-table-column"; role: "columnheader"; value: column.label;
                            }
                        }
                    } else @branch("preview-columns") {
                        for column in (columns) key (column.id) @branch("columns") {
                            text &data_table_column @part(column) {
                                class: "app-data-table-cell app-data-table-column"; role: "columnheader"; value: column.label;
                            }
                        }
                    }
                }
            }
        }
        data_table &data_table_viewport @part(viewport) @virtual(adapter: "data-table", when: rows == null && !has_slot("row")) {
            class: "app-data-table-viewport"; role: "box"; row-height: row_height; height: viewport_height;
            if (empty || (rows != null && len(rows) == 0 && !has_slot("row"))) @branch("data-table-is-empty") {
                slot empty @branch("slot-empty") {
                    text &data_table_empty @part(empty) { class: "app-data-table-empty"; value: empty_label; }
                }
            }
            slot row @branch("slot-row") {
                for row in (rows) key (row.id) @branch("rows") {
                    box &data_table_row @part(row) @class(last-row, index + 1 == len(rows)) {
                        class: "app-data-table-row"; role: "row"; height: row_height; selected: row.id == selected;
                        slot cell(row: row) @branch("slot-cell") {
                            for cell in (row.cells) key (cell.id) @branch("cells") {
                                text &data_table_cell @part(cell) { class: "app-data-table-cell"; role: "cell"; value: cell.label; }
                            }
                        }
                    }
                }
            }
        }
    }
}
```

`registries/fret-ui-studio/components/workbench_inspector.fret`

```fret
@fret(1)
import "property_row.fret"
import "workbench_color_picker.fret"
import "workbench_preview.fret"

extern sv_material: Material @host-path("editor.sv_material") @codec("registered-material-id") @read-only()
action inspector_pin() @host-action("editor.inspector_pin")
action fold(RowKey) @host-action("fret.inspector.fold")
action revert(RowKey) @host-action("fret.inspector.revert")
action keyframe(RowKey) @host-action("fret.inspector.keyframe")
action optional_value(RowKey) @host-action("fret.inspector.optional")
action list_add(RowKey) @host-action("fret.inspector.list_add")
action map_add(RowKey) @host-action("fret.inspector.map_add")
action list_up(RowKey) @host-action("fret.inspector.list_up")
action list_down(RowKey) @host-action("fret.inspector.list_down")
action list_remove(RowKey) @host-action("fret.inspector.list_remove")
action map_remove(RowKey) @host-action("fret.inspector.map_remove")

layer components {
    style (.workbench-inspector) { width: 100%; height: 100%; min-width: 0px; min-height: 0px; flex-direction: "column"; bg: $(surface.panel); }
    style (.workbench-filter) { width: 100%; height: $(density.chrome); flex-shrink: 0; padding-x: $(space.sm); align-items: "center"; gap: $(space.sm); bg: $(surface.frame); }
    style (.workbench-fields) { width: 100%; height: 0px; flex-grow: 1; min-height: 0px; flex-direction: "column"; }
    style (.workbench-input) {
        height: $(density.input); width: 0px; min-width: 0px; flex-grow: 1; padding-x: $(space.sm);
        bg: $(surface.input); border-width: 1px; border-color: $(border.control); radius: $(radius.xs);
        color: $(text.primary); font-family: $(font.ui); font-size: $(font.size-sm);
        text-box-trim: "cap-alphabetic"; vertical-align: "center"; wrap: false; text-overflow: "ellipsis"; clip-children: true;
    }
    style (.workbench-input:focus-visible) { border-color: $(border.focus); ring-width: 1px; ring-color: $(border.focus); }
    style (.workbench-input:invalid) { border-color: $(status.danger); }
    style (.workbench-input:disabled) { color: $(text.secondary); }
    style (.workbench-section) {
        width: 100%; height: $(density.section); flex-shrink: 0; align-items: "center"; gap: $(space.sm); padding-x: $(space.lg);
        bg: $(surface.section); border-bottom-width: 1px; border-color: $(border.default);
    }
    style (.workbench-section:hover) { bg: $(surface.hover); }
    style (.workbench-section:focus-visible) { ring-width: 1px; ring-offset: -1px; ring-color: $(border.focus); }
    style (.workbench-section-label) { font-weight: 600; }
    style (.workbench-chevron:rtl) { rotation: 3.141593rad; }
    style (.workbench-chevron.expanded) { rotation: 1.570796rad; }
    style (.workbench-caption) {
        width: 0px; min-width: 0px; flex-grow: 1; color: $(text.secondary); font-family: $(font.ui); font-size: $(font.size-sm);
        text-box-trim: "cap-alphabetic"; vertical-align: "center"; wrap: false; text-overflow: "ellipsis";
    }
    style (.workbench-caption:disabled) { color: $(text.disabled); }
    style (.workbench-command) {
        width: 18px; height: $(density.input); flex-shrink: 0; align-items: "center"; justify-content: "center";
        color: $(text.secondary); font-family: $(font.ui); font-size: $(font.size-sm); text-box-trim: "cap-alphabetic";
        vertical-align: "center"; text-align: "center"; radius: $(radius.xs);
    }
    style (.workbench-command:hover) { bg: $(surface.hover); color: $(text.primary); }
    style (.workbench-command:active) { bg: $(surface.pressed); }
    style (.workbench-command.pinned) { bg: $(accent.subtle); color: $(accent.primary); }
    style (.workbench-command:focus-visible) { ring-width: 1px; ring-color: $(border.focus); }
    style (.workbench-command:disabled) { color: $(text.disabled); }
    style (.workbench-value) { width: 100%; min-width: 0px; align-items: "center"; gap: $(space.xs); }
    style (.workbench-axes) { display: "grid"; width: 100%; min-width: 0px; gap: $(space.xs); }
    style (.workbench-number) {
        width: 100%; min-width: 0px; height: $(density.input); align-items: "stretch"; bg: $(surface.input);
        border-width: 1px; border-color: $(border.control); radius: $(radius.xs);
    }
    style (.workbench-number:hover) { border-color: $(border.strong); }
    style (.workbench-number:focus-within) { border-color: $(border.focus); ring-width: 1px; ring-color: $(border.focus); }
    style (.workbench-number[data-state="scrubbing"]) { bg: $(scrub.fill); }
    style (.workbench-handle) {
        width: 16px; flex-shrink: 0; bg: $(surface.control); border-start-width: 2px; border-color: $(border.control);
        color: $(text.secondary); font-family: $(font.ui); font-size: $(font.size-sm); text-align: "center";
        text-box-trim: "cap-alphabetic"; vertical-align: "center"; wrap: false; cursor: "ew-resize";
    }
    style (.workbench-handle:hover) { bg: $(surface.hover); }
    style (.workbench-handle.x) { color: $(axis.x.ink); border-color: $(axis.x.base); }
    style (.workbench-handle.y) { color: $(axis.y.ink); border-color: $(axis.y.base); }
    style (.workbench-handle.z) { color: $(axis.z.ink); border-color: $(axis.z.base); }
    style (.workbench-handle.w) { color: $(axis.w.ink); border-color: $(axis.w.base); }
    style (.workbench-handle:disabled) { color: $(text.disabled); }
    style (.workbench-number-input) {
        width: 0px; min-width: 0px; flex-grow: 1; padding-x: $(space.xs); color: $(text.primary);
        font-family: $(font.mono); font-size: $(font.size-sm); font-variant-numeric: "tabular";
        text-direction: "ltr"; text-align: "end"; text-box-trim: "cap-alphabetic"; vertical-align: "center";
        wrap: false; text-overflow: "ellipsis"; clip-children: true;
    }
    style (.workbench-number-input:invalid) { color: $(status.danger); }
    style (.workbench-number-input:disabled) { color: $(text.disabled); }
    style (.workbench-number-input.mixed) { placeholder-color: $(text.secondary); }

    style (.workbench-number-input.mixed:disabled) { placeholder-color: $(text.disabled); }
    style (.workbench-message) { min-width: 0px; padding: $(space.sm); color: $(text.muted); font-family: $(font.ui); font-size: $(font.size-sm); }
    style (.workbench-error) { min-width: 0px; padding-x: $(space.lg); color: $(status.danger); font-family: $(font.ui); font-size: $(font.size-sm); }
}

template InspectorNumber {
    param target: Number? @inout()
    param title: String
    param handle: String = "↔"
    param caps: NumberCaps? = null
    param mixed: Bool = false
    param read_only: Bool = false
    param step: Number = 0.01
    param integer: Bool = false
    drag_number &scrub @class(mixed, mixed) {
        class: "workbench-number"; focusable: false; read-only: read_only; value <=> target;
        min: mixed ? null : caps.min; max: mixed ? null : caps.max;
        soft-min: mixed ? caps.mixed_min : caps.soft_min; soft-max: mixed ? caps.mixed_max : caps.soft_max;
        drag-speed: caps.speed ?? 0.01; step: step; integer: integer; precision: 2;
        text &handle @part(handle) { class: f"workbench-handle {lower(handle)}"; value: handle; }
        text_input &input @part(input) @class(mixed, mixed) {
            class: "workbench-number-input"; aria-label: title; aria-valuetext: mixed ? "—" : null;
            placeholder: mixed ? "—" : ""; read-only: read_only;
        }
    }
}

template VectorRow {
    param rows: List<InspectorRow>?
    param path: String
    param label: String
    param size: Int
    param caps: NumberCaps?
    param step: Number
    box &axes @part(axes) @container(axis: inline) {
        class: "workbench-axes"
        grid-template-columns: (
            match (size) {
                3 => repeat(3, minmax(0px, 1fr)),
                4 => $(self.width) >= 246px ? repeat(4, minmax(0px, 1fr)) : repeat(2, minmax(0px, 1fr)),
                _ => repeat(2, minmax(0px, 1fr)),
            }
        )
        for axis in (rows) key (axis.id) @branch("channels") {
            if (axis.role == "channel" && axis.path == path) {
                InspectorNumber(
                    target <=> axis.value, title: f"{label} {axis.label}", handle: axis.label,
                    caps: caps, mixed: axis.state == "mixed", read_only: axis.read_only, step: step,
                )
            }
        }
    }
}

export template PropertyInspector {
    state query: String = ""
    state rows: List<InspectorRow>? = null
    state numeric: Map<NumberCaps>? = null
    state pinned: Bool = false
    state has_selection: Bool = false
    state feedback: String = ""

    reflection_inspector &property_inspector {
        class: "workbench-inspector"; aria-label: "Property Inspector";
        box {
            class: "workbench-filter"
            text_input &inspector_filter @part(filter) {
                class: "workbench-input"; placeholder: "Filter properties…"; aria-label: "Filter properties";
                value <=> query using change;
            }
            button &inspector_pin @class(pinned, pinned) {
                class: "workbench-command"
                aria-label: pinned ? "Follow selection" : "Pin inspector"
                tooltip: pinned ? "Follow selection" : "Pin inspector"
                disabled: !has_selection && !pinned
                on click => emit inspector_pin()
                icon("M6 3h12m-9 0v6l-3 3v2h12v-2l-3-3V3m-3 11v7") {
                    width: 13px; height: 13px; stroke-width: 1.6; color: pinned ? $(accent.primary) : $(text.secondary); pointer-filter: "ignore-tree";
                }
            }
        }
        box &inspector_scroll {
            class: "workbench-fields"; scroll-axis: "vertical"; scroll-mode: "reserve"; overscroll-behavior: "contain"; focusable: false;
            box &inspector_sections @part(sections) {
                width: 100%; min-width: 0px; flex-direction: "column";
                if (rows != null && len(rows) == 0) @branch("empty") {
                    text { class: "workbench-message"; value: has_selection ? "No matching properties" : "No selection"; }
                }
                for row in (rows) key (row.id) @branch("property-rows") {
                    if (row.role == "section") @branch("section") {
                        button &section_fold {
                            class: "workbench-section"; aria-label: row.label; aria-expanded: row.expanded;
                            on click => emit fold(row.id);
                            icon("M9 5l7 7-7 7") @class(expanded, row.expanded) {
                                width: 12px; height: 12px; stroke-width: 2; class: "workbench-chevron"; color: $(text.secondary); pointer-filter: "ignore-tree";
                            }
                            text { class: "workbench-caption workbench-section-label"; value: row.label; pointer-filter: "ignore-tree"; }
                        }
                    }
                    if (row.role == "field") @branch("field") {
                        PropertyRow(
                            label: row.label, label_width: 30%, label_max_width: 116px, label_indent: min(row.depth, 3) * 8px,
                            reflow: row.kind == "vec4", read_only: row.read_only, reason: row.read_only_reason,
                            overridden: row.override == "overridden" || row.override == "mixed", on_reset: revert,
                            keyframe_state: row.driven ? "driven" : row.keyframe == "keyed-at-playhead" ? "keyed" :
                                row.keyframe == "animated-unkeyed" || row.keyframe == "mixed" ? "animated" : "none",
                            on_keyframe: row.keyframe != "unsupported" && row.keyframe != "unavailable" ? keyframe : null,
                            action_arg: row.id,
                        ) {
                            slot control {
                                box {
                                    class: "workbench-value"
                                    if (row.optional) @branch("optional") {
                                        button &optional_toggle {
                                            class: "workbench-command"; label: row.present ? "−" : "+";
                                            aria-label: row.present ? "Remove optional value" : "Add optional value";
                                            disabled: row.read_only; on click => emit optional_value(row.id);
                                        }
                                    }
                                    if (row.kind == "float" || row.kind == "int") @branch("number") {
                                        InspectorNumber(
                                            target <=> row.value, title: row.label, caps: numeric[row.path],
                                            mixed: row.state == "mixed", step: row.step ?? (row.kind == "int" ? 1 : 0.01),
                                            read_only: row.read_only, integer: row.kind == "int",
                                        )
                                    }
                                    if (row.kind == "vec2" || row.kind == "vec3" || row.kind == "vec4") @branch("vector") {
                                        VectorRow(
                                            rows: rows, path: row.path, label: row.label, caps: numeric[row.path],
                                            step: row.step ?? 0.01, size: row.kind == "vec4" ? 4 : row.kind == "vec3" ? 3 : 2,
                                        )
                                    }
                                    if (row.kind == "bool") @branch("boolean") {
                                        checkbox &boolean_field {
                                            value <=> row.value; disabled: row.read_only;
                                            box @part(trigger) {
                                                class: "studio-inspector-checkbox"; aria-label: row.label;
                                                if (row.state == "mixed") @branch("bool-mixed") {
                                                    icon("M5 12h14") { class: "studio-inspector-check"; stroke-width: 2.2; pointer-filter: "ignore-tree"; }
                                                }
                                                if (row.state != "mixed" && row.value == true) @branch("bool-checked") {
                                                    icon("M5 13l4 4L19 7") { class: "studio-inspector-check"; stroke-width: 2.2; pointer-filter: "ignore-tree"; }
                                                }
                                            }
                                        }
                                    }
                                    if (row.kind == "string") @branch("string") {
                                        text_input &property_text {
                                            class: "workbench-input"; aria-label: row.label; value <=> row.editor using enter;
                                            placeholder: row.state == "mixed" ? "—" : ""; disabled: row.read_only || (row.optional && !row.present);
                                        }
                                    }
                                    if (row.kind == "color" || row.kind == "rgb") @branch("color") {
                                        WorkbenchColorPicker(color: row.value, mixed: row.state == "mixed", label: row.label, read_only: row.read_only, material: sv_material)
                                    }
                                    if (row.kind == "list" || row.kind == "map") @branch("collection") {
                                        text { class: "workbench-caption"; value: row.state == "mixed" ? "—" : (row.count != null ? f"{row.count}" : ""); }
                                        button &collection_add {
                                            class: "workbench-command"; label: "+"; disabled: row.read_only;
                                            aria-label: row.kind == "list" ? "Add list item" : "Add map entry";
                                            on click => emit (row.kind == "list" ? list_add : map_add)(row.id);
                                        }
                                    }
                                    if (row.list_item) @branch("list-controls") {
                                        button &list_up {
                                            class: "workbench-command"; label: "↑"; aria-label: "Move list item up"; disabled: row.read_only || row.label == "0";
                                            on click => emit list_up(row.id);
                                        }
                                        button &list_down {
                                            class: "workbench-command"; label: "↓"; aria-label: "Move list item down"; disabled: row.read_only;
                                            on click => emit list_down(row.id);
                                        }
                                        button &list_remove {
                                            class: "workbench-command"; label: "×"; aria-label: "Remove list item"; disabled: row.read_only;
                                            on click => emit list_remove(row.id);
                                        }
                                    }
                                }
                            }
                        }
                        if (row.error != "") @branch("field-error") { text { class: "workbench-error"; value: row.error; } }
                    }
                    if (row.role == "map-key") @branch("map-key") {
                        PropertyRow(label: "Key", label_width: 30%, label_max_width: 116px, label_indent: 8px) {
                            slot control {
                                box {
                                    class: "workbench-value"
                                    text_input &map_key_edit {
                                        class: "workbench-input"; value <=> row.editor using enter; aria-label: "Map key";
                                        placeholder: "New key"; disabled: row.read_only; aria-invalid: row.error != "";
                                    }
                                    button &map_key_remove {
                                        class: "workbench-command"; label: "×"; aria-label: "Remove map entry"; disabled: row.read_only;
                                        on click => emit map_remove(row.id);
                                    }
                                }
                            }
                        }
                        if (row.error != "") @branch("key-error") { text { class: "workbench-error"; value: row.error; } }
                    }
                }
            }
        }
        if (feedback != "") @branch("validation") {
            text &inspector_feedback { class: "workbench-error"; value: feedback; }
        }
    }
}
```

**Equivalence checks.** Table retains caption, column, whole-row, scoped cell and empty slots; the card skin, heading and preview ID distinction, row/cell semantics, selected state, last-row edge, sizing, and host pool attachment are independent. Virtual heading roots obtain their implicit selector key from their single keyed row root; preview headings retain the explicit handle. A supplied row slot takes precedence, and `null` rows select the host path only without that slot. Inspector retains filter, pin, section folding, list and map operations, optional toggles, validation, overrides, driven/keyframe controls, numeric constraints, all editor kinds, and the registered color material. Numeric, channel, Boolean and text edits keep keyed write routes and text uses the original Enter policy. The three/four/two-column grid retains the settled 246px check without rebuilding editors. Inspector's private named layer is placed in `components`; the fixture must compare its actual winners with imported and host skins, not merely compare rule text. The vector scan remains eager and is charged to its list cost; it is not presented as virtualization.

### 5.5 DockTabBar, Coexistence, and PhantomHud

`registries/fret-ui-studio/components/dock_tab_bar.fret`

```fret
@fret(1)
action dock_close(String) @host-action("fret-ui-studio.dock.close")

style (.studio-dock-tab-bar) { width: 100%; min-width: 0px; flex-shrink: 0; flex-direction: "column"; bg: $(surface.frame); }
style (.studio-dock-line) {
    height: $(density.chrome); min-width: 0px; flex-shrink: 0; align-items: "stretch"; gap: $(space.lg);
    padding-start: $(space.sm); padding-end: $(space.lg); border-bottom-width: 1px; border-color: $(border.subtle);
}
style (.studio-dock-strip) { min-width: 0px; flex-grow: 1; align-items: "stretch"; gap: $(space.xs); }
style (.studio-dock-tab) {
    min-width: 0px; align-items: "center"; justify-content: "start"; gap: $(space.sm);
    padding-start: $(space.lg); padding-end: $(space.lg); border-bottom-width: 2px;
    border-color: alpha($(border.strong), 0); cursor: "pointer";
    @transition(bg, 80ms, "ease-out"); @transition(border-color, 80ms, "ease-out");
}
style (.studio-dock-tab:hover) { bg: $(surface.hover); border-color: $(border.strong); }
style (.studio-dock-tab:active) {
    bg: $(surface.pressed); border-color: $(border.strong); @transition(bg, 0ms, "linear"); @transition(border-color, 0ms, "linear");
}
style (.studio-dock-tab:selected) { bg: $(surface.panel); border-color: $(accent.primary); }
style (.studio-dock-tab:selected:hover) { bg: mix($(surface.raised), $(surface.hover), 0.6); border-color: $(accent.primary); }
style (.studio-dock-tab:selected:active) { bg: $(surface.pressed); border-color: $(accent.primary); }
style (.studio-dock-tab:focus-visible) { ring-width: 2px; ring-offset: 0px; ring-color: $(border.focus); }
style (.studio-dock-tab:disabled) { bg: $(surface.base); border-color: alpha($(border.strong), 0); cursor: "auto"; }
style (.studio-dock-tab:selected:disabled) { bg: $(surface.raised); border-color: $(border.default); }
style (.studio-dock-label) {
    min-width: 0px; font-family: $(font.ui); font-size: $(font.size-md); line-height: 20px; font-weight: 500;
    color: $(text.primary); wrap: false; text-overflow: "ellipsis"; text-box-trim: "cap-alphabetic";
}
style (.studio-dock-label:disabled) { color: $(text.disabled); }
style (.studio-dock-close) {
    width: 18px; height: $(density.input); flex-shrink: 0; align-items: "center"; justify-content: "center";
    radius: $(radius.sm); cursor: "pointer"; @transition(bg, 80ms, "ease-out");
}
style (.studio-dock-trailing) { width: 18px; height: $(density.input); flex-shrink: 0; align-items: "center"; justify-content: "center"; }
style (.studio-dock-dot) { width: 6px; height: 6px; radius: $(radius.pill); bg: $(dirty.indicator); pointer-filter: "ignore-tree"; opacity: 0; }
style (.studio-dock-dot[data-dirty="true"]) { opacity: 1; }
style (.studio-dock-close) { color: $(text.secondary); font-size: $(font.size-md); text-box-trim: "cap-alphabetic"; }
style (.studio-dock-close[data-dirty="true"]) { color: alpha($(text.secondary), 0); }
style (.studio-dock-dot[data-closable="true"][data-visual-hover]) { opacity: 0; }
style (.studio-dock-dot[data-closable="true"][data-visual-focus-within]) { opacity: 0; }
style (.studio-dock-close:hover) { bg: $(surface.hover); color: $(text.primary); }
style (.studio-dock-close:active) { bg: $(surface.pressed); color: $(text.primary); @transition(bg, 0ms, "linear"); }
style (.studio-dock-close:focus-visible) { bg: $(surface.control); color: $(text.primary); ring-width: 2px; ring-offset: 0px; ring-color: $(border.focus); }
style (.studio-dock-close:disabled) { color: $(text.disabled); cursor: "auto"; }
style (.studio-dock-close[data-dirty="true"][data-visual-hover],
       .studio-dock-close[data-dirty="true"][data-visual-focus-within]) { color: $(text.secondary); }

export template DockTabBar {
    param label: String = "Workspace"
    param tabs: List<DockTab>? = null
    param active: String? = null @inout()
    param on_close: Action? = dock_close
    param ...rest: Props
    tabs &tabs @part(tabs) @forward(value, active, omitted: "default") {
        class: "studio-dock-tab-bar"; selection-fallback: "recent"; ...rest;
        on close(request) => emit on_close(request.key)
        box &dock_line @part(bar) {
            class: "studio-dock-line"
            box &strip @part(strip) {
                class: "studio-dock-strip"; aria-label: label;
                for tab in (tabs) key (tab.id) @branch("tab-items") {
                    box &tab @part(tab) {
                        class: "studio-dock-tab"; dirty: tab.dirty == true; item-key: tab.id; aria-label: tab.label;
                        focusable: true; closable: tab.closable == true; disabled: tab.disabled == true;
                        text &tab_label @part(label) { class: "studio-dock-label"; value: tab.label; pointer-filter: "ignore-tree"; }
                        box &trailing {
                            class: "studio-dock-trailing"
                            box &dirty @part(dirty-indicator) @visual-from(&tab, hover, focus-within) {
                                class: "studio-dock-dot"; item-key: tab.id; position: "absolute"; inset-start: 6px; inset-top: 9px;
                            }
                            button &close @part(close) @visual-from(&tab, hover, focus-within) {
                                class: "studio-dock-close"; item-key: tab.id; label: "×"; aria-label: f"Close {tab.label}";
                            }
                        }
                    }
                }
            }
            slot tools @branch("slot-tools")
        }
        slot panels @branch("slot-panels")
    }
}
```

`registries/coexistence.fret`, installed as the catalog fixture `registries/stories/coexistence.fret`. The Studio Gallery stays accessible to the injected catalog resolver under its shown URI, not to the production package closure.

```fret
@fret(1)
@story("coexistence")
import "@fret-ui/app/index.fret" as app
import "@fret-ui/studio/gallery.fret" as studio

theme dark @theme(palette: "dark") {
    import "@fret-ui/app/themes/dark.fret" as app
    import "@fret-ui/studio/themes/dark.fret" as studio
}
theme light @theme(palette: "light") {
    import "@fret-ui/app/themes/light.fret" as app
    import "@fret-ui/studio/themes/light.fret" as studio
}

state settings_open: Bool = false
state project_name: String = "Atlas"
state sample_count: Number = 8
action settings_open_request() @host-action("preview.settings.open")
action settings_close_request() @host-action("preview.settings.close")
action settings_save_request() @host-action("preview.settings.save")

template Fixture {
    box &studio_window {
        width: 888px; height: 648px; bg: $(studio::surface.base);
        padding: $(studio::space.xl); gap: $(studio::space.md); flex-direction: "column";
        app::Dialog &settings(
            open <=> settings_open, title: "Project settings", trigger_label: "Project settings",
            on_open: settings_open_request, on_close: settings_close_request, on_confirm: settings_save_request,
        ) {
            slot body @branch("settings-form") {
                app::Input &settings_name(label: "Project name", description: "Used for the project and export folder.", value <=> project_name)
                app::NumberField &settings_samples(label: "Samples", value <=> sample_count, min: 1, max: 64)
            }
        }
        studio::Gallery &studio_content
    }
}
```

`examples/phantom_hud.fret`

```fret
@fret(1)
@tokens {
    ink: #100c17
    paper: #fff2dc
    dim: #e3ac9a
    amber: #ffca59
    red: #f13e55
    edge: #793843
}

extern hp_bar: Length @host-path("hud.hp_bar") @codec("length-text") @read-only()
extern hp_label: String @host-path("hud.hp_label") @read-only()
extern sentinel_bar: Length @host-path("hud.sentinel_bar") @codec("length-text") @read-only()
extern hud_filter: Filter @host-path("hud.filter") @codec("filter-text") @read-only()
extern cooldown_label: String @host-path("hud.cooldown_label") @read-only()
extern skill_label: String @host-path("hud.skill_label") @read-only()
extern hold_bar: Length @host-path("hud.hold_bar") @codec("logical-px") @read-only()
extern dialogue: Bool @host-path("hud.dialogue") @read-only()
extern cutin: Bool @host-path("hud.cutin") @read-only()
extern paused: Bool @host-path("hud.paused") @read-only()
extern wheel: Bool @host-path("hud.wheel") @read-only()
extern frame_insets: Vec4 @host-path("hud.frame_insets") @read-only()
extern line: String @host-path("hud.line") @read-only()
extern crest: Texture @host-path("hud.crest") @read-only()
extern ring: Texture @host-path("hud.ring") @read-only()
extern frame: Texture @host-path("hud.frame") @read-only()
extern portrait: Texture @host-path("hud.portrait") @read-only()
extern mask_texture: Texture @host-path("hud.mask") @read-only()

action strike() @host-action("phantom.strike")
action relay() @host-action("phantom.relay")
action show_wheel() @host-action("phantom.wheel")
action pause() @host-action("phantom.pause")
action ultimate() @host-action("phantom.ultimate")

style (text) { color: $(paper); font-family: "Noto Sans"; }
style (.micro) { font-size: 11px; font-weight: 700; letter-spacing: 2px; height: 18px; color: $(dim); wrap: false; }
style (.title) {
    font-size: 57px; font-weight: 900; font-style: "italic"; letter-spacing: -2px; wrap: false; color: $(paper);
    text-stroke-width: 2px; text-stroke-color: #210f1b; text-shadow-offset-x: 5px; text-shadow-offset-y: 6px; text-shadow-color: #8a1734;
}
style (.plate) {
    bg: #1c101d; border-width: 1px; border-color: $(edge);
    clip-path: polygon([0%, 0%], [100%, 0%], [100%, 78%], [94%, 100%], [0%, 100%]);
}
style (.command) {
    width: 111px; height: 40px; vertical-align: "center"; text-align: "center"; font-size: 14px; font-weight: 700;
    color: $(paper); bg: #371b2b; border-width: 1px; border-color: $(edge);
    clip-path: polygon([0%, 0%], [100%, 0%], [100%, 70%], [88%, 100%], [0%, 100%]);
    @cue(focus, "phantom/focus"); @cue(click, "phantom/select", haptic: "light");
}
style (.command:hover) { bg: #643144; }
style (.command:focus-visible) { bg: $(amber); color: $(ink); border-color: $(paper); }
style (.command:active) { bg: $(red); }
style (.charge) { width: 232px; height: 38px; bg: #74243a; color: $(paper); }
style (.charge:focus-visible) { bg: $(amber); color: $(ink); }
style (.charge[data-state="holding"]) { bg: $(red); color: $(ink); }
style (.sector) {
    position: "absolute"; width: 78px; height: 32px; font-size: 12px; font-weight: 700; vertical-align: "center"; text-align: "center";
    color: $(paper); bg: #2b1626; border-width: 1px; border-color: $(edge);
    clip-path: polygon([12%, 0%], [100%, 0%], [100%, 70%], [88%, 100%], [0%, 100%], [0%, 30%]);
}
style (.sector:selected) { color: $(ink); bg: $(amber); border-color: $(paper); }
style (.meter) { height: 5px; bg: #4a2531; }
style (.dialogue-copy) { font-size: 20px; line-height: 26px; color: $(paper); text-shadow-offset-y: 2px; text-shadow-color: #140d18; }

template PhantomHud @input-seat(hud) {
    box {
        width: 100vw; height: 100vh; pointer-filter: "ignore-self";
        box {
            position: "absolute"; width: 100%; height: 170px; bg: #160e1d; pointer-filter: "ignore-tree";
            box { position: "absolute"; width: 78%; height: 168px; bg: #5b1831; clip-path: polygon([0%, 0%], [100%, 0%], [81%, 100%], [0%, 100%]); }
            box {
                position: "absolute"; width: 74%; height: 168px; gradient: linear_gradient(0deg, #381329, #651632);
                clip-path: polygon([0%, 0%], [100%, 0%], [78%, 100%], [0%, 100%]);
            }
            box {
                position: "absolute"; inset-top: 124px; width: 100%; height: 46px; bg: #301321;
                clip-path: polygon([0%, 0%], [66%, 0%], [100%, 94%], [100%, 100%], [0%, 100%]);
            }
            box {
                position: "absolute"; inset-top: 128px; width: 100%; height: 42px; bg: #160e1d;
                clip-path: polygon([0%, 0%], [66%, 0%], [100%, 100%], [0%, 100%]);
            }
        }
        box {
            position: "absolute"; inset-bottom: 0px; width: 100%; height: 176px; bg: #130d18; pointer-filter: "ignore-tree";
            box {
                position: "absolute"; inset-bottom: 0px; width: 100%; height: 170px; bg: #401628;
                clip-path: polygon([36%, 0%], [100%, 0%], [100%, 100%], [0%, 100%], [0%, 77%]);
            }
            box {
                position: "absolute"; inset-bottom: 0px; width: 100%; height: 146px; bg: #1d101e;
                clip-path: polygon([48%, 0%], [100%, 0%], [100%, 100%], [0%, 100%], [0%, 77%]);
            }
        }

        render_slot &arena {
            id: 8; position: "absolute"; inset-top: 138px; inset-bottom: 128px; inset-left: 0px; inset-right: 0px; pointer-filter: "ignore-tree";
        }

        box {
            position: "absolute"; inset-top: 23px; inset-left: 39px; width: 535px; height: 105px; flex-direction: "column"; pointer-filter: "ignore-tree";
            text("BREACH DIVISION       /       THE CINDER VAULT") { class: "micro"; color: $(amber); }
            text &title("PHANTOM // RIFT") { class: "title"; height: 76px; skew-x: -8deg; origin-x: 0; }
        }
        box &status {
            class: "plate"; position: "absolute"; inset-top: 34px; inset-right: 40px; width: 259px; height: 93px;
            perspective: 560px; rotate-x: 12deg; rotate-y: -14deg; skew-x: -7deg; translate-z: 13px;
            padding: 11px; gap: 4px; flex-direction: "column"; pointer-filter: "ignore-tree"; color-matrix: hud_filter;
            text("VESPER  /  RIFT OPERATIVE") { class: "micro"; color: $(amber); }
            box {
                height: 19px; gap: 8px; align-items: "center";
                text("HP") { class: "micro"; width: 26px; color: $(paper); }
                box { class: "meter"; width: 143px; box { width: hp_bar; bg: $(red); } }
                text { value: hp_label; class: "micro"; width: 56px; color: $(paper); letter-spacing: 0px; }
            }
            box {
                height: 19px; gap: 8px; align-items: "center";
                text("SP") { class: "micro"; width: 26px; color: $(paper); }
                box { class: "meter"; width: 143px; box { width: 64%; bg: $(amber); } }
                text("064") { class: "micro"; width: 56px; color: $(paper); letter-spacing: 0px; }
            }
        }

        box {
            position: "absolute"; inset-left: 36px; inset-top: 158px; width: 206px; height: 101px; flex-direction: "column"; pointer-filter: "ignore-tree";
            text("ENGAGEMENT / 04") { class: "micro"; color: $(amber); }
            text("CORE SENTINEL") {
                height: 34px; font-size: 23px; font-style: "italic"; font-weight: 800; color: $(paper); wrap: false; text-effect: shake(0.45, 12);
            }
            box { width: 150px; height: 3px; bg: #65243a; box { width: sentinel_bar; bg: $(red); } }
        }
        sprite &crest {
            position: "absolute"; inset-left: 47px; inset-top: 224px; width: 70px; height: 70px; texture: crest; pointer-filter: "stop";
            on click => emit relay();
            aria-label: "Open Vesper's relay"; role: "button"; focus-mode: "none"; @cue(click, "phantom/crest", haptic: "light");
        }

        box {
            position: "absolute"; inset-bottom: 34px; inset-left: 39px; width: 326px; height: 113px;
            perspective: 650px; rotate-x: 11deg; rotate-y: 13deg; skew-x: -8deg; translate-z: 18px; origin-x: 0;
            flex-direction: "column"; gap: 5px; pointer-filter: "ignore-self"; color-matrix: hud_filter;
            text("FIELD COMMANDS") { class: "micro"; color: $(amber); pointer-filter: "ignore-tree"; }
            box {
                gap: 6px; height: 40px; pointer-filter: "ignore-self";
                button &strike("STRIKE") { class: "command"; on click => emit strike(); }
                button &relay("RELAY") { class: "command"; on click => emit relay(); }
            }
            box {
                gap: 6px; height: 40px; pointer-filter: "ignore-self";
                button &skills("SKILLS") { class: "command"; on click => emit show_wheel(); }
                button &pause("PAUSE") { class: "command"; on click => emit pause(); }
            }
        }

        box {
            position: "absolute"; inset-right: 35px; inset-bottom: 29px; width: 247px; height: 154px;
            flex-direction: "column"; gap: 4px; pointer-filter: "ignore-self"; color-matrix: hud_filter;
            box {
                width: 232px; height: 60px; gap: 8px; align-items: "center"; pointer-filter: "ignore-tree";
                sprite { position: "absolute"; inset-left: 0px; inset-top: 4px; width: 50px; height: 50px; texture: ring; tint: #7e293f; }
                sprite &cooldown { width: 50px; height: 50px; texture: ring; tint: $(amber); radial-fill: 0.72; }
                box {
                    width: 171px; flex-direction: "column";
                    text { value: skill_label; class: "micro"; color: $(amber); }
                    text { value: cooldown_label; height: 20px; font-size: 13px; }
                }
            }
            hold_button &ultimate {
                hold-duration: 700ms; cancel-threshold: 9px; pointer-filter: "ignore-self";
                on press => emit ultimate();
                text &ult_trigger("SEVER THE RIFT") @part(trigger) {
                    class: "command charge"; @cue(click, "phantom/ultimate", haptic: "heavy");
                }
                box { position: "absolute"; inset-left: 0px; inset-bottom: 0px; width: hold_bar; height: 3px; bg: $(amber); pointer-filter: "ignore-tree"; }
            }
            text &charge_prompt {
                class: "micro"; pointer-filter: "ignore-tree";
                value: $(input.device) == "gamepad" ? "HOLD  A  /  ULTIMATE" : "HOLD  SPACE  /  ULTIMATE";
            }
        }
        text &input_prompt {
            class: "micro"; position: "absolute"; inset-left: 40px; inset-bottom: 10px; height: 17px; pointer-filter: "ignore-tree";
            value: $(input.device) == "gamepad" ? "LS MOVE   /   RS AIM   /   A SELECT" : "ARROWS MOVE   /   ENTER SELECT   /   R RELAY";
        }
        text {
            class: "micro"; position: "absolute"; inset-right: 51px; inset-bottom: 10px; height: 17px; pointer-filter: "ignore-tree";
            value: $(env.reduced-motion) ? "MOTION OFF  /  M TO TOGGLE" : "MOTION ON  /  M TO TOGGLE";
        }

        if (dialogue) {
            box &transmission {
                position: "absolute"; inset-left: 25%; inset-bottom: 62px; width: 488px; height: 126px; bg: #221226f5; pointer-filter: "ignore-tree";
                nine_slice &dialogue_frame {
                    position: "absolute"; width: 100%; height: 100%; texture: frame; nine-slice: frame_insets;
                    nine-slice-x: "tile"; nine-slice-y: "tile"; omit-center: true;
                }
                box {
                    position: "absolute"; inset-top: 11px; inset-left: 13px; width: 108px; height: 103px; bg: #6d213b;
                    clip-path: polygon([19%, 0%], [100%, 0%], [83%, 100%], [0%, 100%]);
                    sprite { width: 100%; height: 100%; texture: portrait; }
                }
                box {
                    position: "absolute"; inset-top: 15px; inset-left: 135px; width: 328px; height: 93px; flex-direction: "column"; gap: 5px;
                    text("VESPER  /  OPEN CHANNEL") { class: "micro"; color: $(amber); }
                    text &dialogue_copy { class: "dialogue-copy"; value: line; visible-chars: 0; visible-chars-mode: "after-shaping"; text-effect: wave(0.8, 0.5, 5); }
                }
            }
        }
        if (wheel) {
            box {
                position: "absolute"; inset-left: 0px; inset-top: 0px; width: 100%; height: 100%;
                justify-content: "center"; align-items: "center"; pointer-filter: "ignore-self";
                radial_menu &wheel {
                    width: 344px; height: 266px; deadzone: 22px; pointer-filter: "stop";
                    box {
                        position: "absolute"; inset-left: 8px; inset-top: 6px; width: 328px; height: 252px;
                        gradient: radial_gradient(#502431, #170e20); border-width: 2px; border-color: $(edge); pointer-filter: "ignore-tree";
                        clip-path: polygon([24%, 0%], [76%, 0%], [100%, 25%], [100%, 75%], [76%, 100%], [24%, 100%], [0%, 75%], [0%, 25%]);
                    }
                    sprite { position: "absolute"; inset-left: 115px; inset-top: 76px; width: 114px; height: 114px; texture: ring; tint: $(red); pointer-filter: "ignore-tree"; }
                    text("RIFT ARSENAL") {
                        position: "absolute"; inset-left: 100px; inset-top: 123px; width: 144px; height: 24px;
                        text-align: "center"; font-size: 15px; font-weight: 800; color: $(amber); pointer-filter: "ignore-tree";
                    }
                    text &edge_skill("EDGE") @part(item) { item-key: "EDGE"; class: "sector"; inset-left: 252px; inset-top: 117px; }
                    text("WARP") @part(item) { item-key: "WARP"; class: "sector"; inset-left: 224px; inset-top: 193px; }
                    text("ECHO") @part(item) { item-key: "ECHO"; class: "sector"; inset-left: 133px; inset-top: 226px; }
                    text("VEIL") @part(item) { item-key: "VEIL"; class: "sector"; inset-left: 42px; inset-top: 193px; }
                    text("PARRY") @part(item) { item-key: "PARRY"; class: "sector"; inset-left: 14px; inset-top: 117px; }
                    text("FLARE") @part(item) { item-key: "FLARE"; class: "sector"; inset-left: 42px; inset-top: 41px; }
                    text("LANCE") @part(item) { item-key: "LANCE"; class: "sector"; inset-left: 133px; inset-top: 8px; }
                    text &trace_skill("TRACE") @part(item) { item-key: "TRACE"; class: "sector"; inset-left: 224px; inset-top: 41px; }
                }
            }
        }
        if (cutin) {
            box &cutin {
                position: "absolute"; inset-top: 195px; inset-left: 0px; width: 100%; height: 240px;
                pointer-filter: "ignore-tree"; isolate-layer: true; clip-path: polygon([0%, 40%], [100%, 0%], [100%, 60%], [0%, 100%]);
                backdrop-blur: 13px; backdrop-saturation: 0.4;
                box {
                    position: "absolute"; width: 100%; height: 100%; isolate-layer: true;
                    box { position: "absolute"; width: 100%; height: 100%; gradient: linear_gradient(0deg, #8f2346, #b31842, #e8603c); }
                    box { position: "absolute"; inset-top: 76px; width: 100%; height: 4px; bg: $(amber); skew-y: -5deg; }
                    box { position: "absolute"; inset-top: 151px; width: 100%; height: 3px; bg: $(paper); skew-y: -5deg; }
                    box { position: "absolute"; inset-top: 177px; width: 100%; height: 8px; bg: #ec8d4f; skew-y: -5deg; }
                    sprite {
                        position: "absolute"; inset-right: 132px; inset-top: 6px; width: 274px; height: 224px; texture: portrait;
                        clip-path: polygon([24%, 0%], [100%, 0%], [76%, 100%], [0%, 100%]);
                    }
                    text &cutin_title("RIFT // SEVERED") {
                        class: "title"; position: "absolute"; inset-left: 133px; inset-top: 86px; width: 580px; height: 82px;
                        color: $(amber); skew-x: -14deg; text-effect: jitter(1.2, 10);
                    }
                    sprite { position: "absolute"; width: 100%; height: 100%; texture: mask_texture; blend-mode: "dst-in"; }
                }
            }
        }
        if (paused) {
            box &pause_banner {
                position: "absolute"; inset-top: 152px; inset-left: 34%; width: 335px; height: 61px; class: "plate"; pointer-filter: "ignore-tree";
                text("ARENA PAUSED") { width: 100%; height: 100%; font-size: 27px; font-weight: 800; text-align: "center"; vertical-align: "center"; color: $(amber); }
            }
        }
    }
}
```

**Equivalence checks.** DockTabBar keeps the `tabs` controller, recent-selection fallback, keyed tab/close/dirty pairing, Tool and Panel projections, close key and accessible name. Moving the projected close-color rules after own-state rules preserves their original effective precedence without predicate counting. A dirty tab without a close affordance still shows the dot. Coexistence keeps both aliases in each palette, the original entry state and App dialog actions inside the Studio surface, and the Studio Gallery in the catalog closure. PhantomHud retains all five actions, paint order, numeric render-slot `8`, the separate `arena` key, host path spellings and wire codecs, clipping shapes, 2.5D transforms, hit filters, textures, tile/reveal/radial effects, hold and haptics, eight radial items, pause/dialogue/cutin topology, backdrop saturation and final `dst-in` mask. The host binds `hud` to the original single-seat fixture's seat; a second HUD can bind a different seat without shared-store interference. The source has no authored custom shader registration; its scene draw remains host-owned rather than being replaced by an invented `@material` node.

### Proof interpretation and schema rules

A native tag may declare a single positional shorthand through its descriptor. Here `text` and `button` map the one positional expression to their canonical text/label slot, and `icon` maps it to its SVG path. Templates take named arguments only. `render_slot` is the native tag name for the existing render-slot ABI; its numeric `id` is descriptor data, never a source handle. `index` is injected by a loop as presentation metadata and cannot appear in its stable key expression. A keyed loop with a single anonymous native root supplies that root's effective selector key from its business key; an explicit handle takes precedence.

Core descriptor properties retain their engine meanings: `bg` aliases `background`, `color` aliases `text-color`, and `color-matrix` aliases `filter`. Without an explicit `using` field, `@forward` preserves the caller route's policy or uses the receiving port's descriptor default when the caller omitted it. `labelled-by` and `described-by` bind typed references in the caller's authorized scope; missing optional or inactive targets unset the relation without retargeting by text. Node references, branch labels, action names and host data are distinct namespaces, so a handle such as `&strike` does not shadow the `strike` action.

The `hold_button` schema accepts `hold-duration: Duration` and `cancel-threshold: Length`. The `hover_card` schema accepts `delay: Duration`. Lower finite nonnegative duration values to milliseconds for the internal `hold-ms` and `delay-ms` fields and finite nonnegative pixel lengths to logical-pixel scalars for `cancel-threshold`. Reject unitless durations and unresolved relative or percentage thresholds. The lowered values are internal and do not change authoring types.

These are construction proofs and feature-preservation claims for the pinned fixtures, not measurements. Newly rejected ambiguous packs, conflicting parts, arbitrary external cascade assumptions, and formerly implicit write routes are intentionally outside the equivalence domain.

## 6. Executable Conformance Corpus

A corpus entry consists of physical source bytes, an ordered asset map, descriptor/catalog/profile digests, optional host fixtures, and checkable expectations. Markdown extraction records the file identity of each Section 5 block; CI compiles the extracted blocks against their pinned native dependencies and checks byte parity with the materialized registry mirrors. Do not use a second parser to extract semantic facts, and do not call a screenshot a behavioral proof. The native harness must support cold compile, incremental edit replay, check, format, mount, PatchOp preview, and deterministic host event replay from the same fixture record.

| Suite | Minimum required assertions |
|---|---|
| Valid syntax and HIR | Full round trip for the nine files, every registered directive shape, nested ternaries in format strings, `%` unit vs remainder, exponent units, all query roots, `u64` max, nullable action envelope, grouped multiline expressions, and nested generic `>` tokens. Compare HIR and generated Rust from CLI/LSP/bindgen inputs. |
| Negative and recovery | Missing ternary colon followed by a valid property; `if { ... }`; hard-line after an operator; malformed and spaced keys; bad numbers/colors; nested selector functions; unknown balanced directive followed by a valid sibling; unterminated raw/comment/format modes. Assert stable codes, exact lossless bytes, retained sibling ranges where recoverable, and incremental/full equivalence for single-character edits, CRLF, emoji, and UTF-16 boundary failures. |
| Composition and cascade | Hop-by-hop endpoint mapping through two calls with different instances; reject deep, repeated, ambiguous, or host-state selectors. Exercise all slot modes, explicit empty, fallback, scoped references, and merge conflict. Verify canonical edge/alias winners, pack reception in every branch, route revocation, source order, caller classes, sparse recipe size, and paint-only projection. |
| Patch and upgrade | Byte/import pinning, dual aliases, stale approval after leading comment, indistinguishable anonymous siblings, duplicate style selectors, rename collision, non-overlapping diff edits, dirty read-only dependency, overlapping ops, crash journal recovery, and a custom ConfirmDialog footer versus an upstream safe-action fix plus a local token change. |
| Behavioral replay | Compare accepted/draft/receipt state, host action envelopes and order, cues, focus by seat, capture, paint order, semantics and retirement. Replay modal rejection, close+clear+reverse, stale completion, late receipt after rebind, same-key refresh, `A -> B -> A`, IME and deferred drops, keyed reveal, two trees sharing a store, and competing hover/focus/opener routes. Run independent skins at L1, incremental live AccessKit at L2, and shrinkable stateful replays at L3. |
| Resources and privacy | Compare CPU and GPU draw extraction, clip/mask and render-slot ordering on a real adapter, isolated layer resources, target revisions with no stale upload, and the 28px dark Studio/36px light App nested Portal with caller-slotted Studio content. Include simultaneous seat hints, private reveal+exit+reopen, same-epoch redaction or denied pixels, cached/offscreen invalidation, and secret-free semantic/log/cue exports. |
| Localization | Catalog signature mismatch, unsupported profile function, missing required fallback, extra and missing args, compiled/full `u64` boundaries, current RTL with fallback English, and rollback after a resolver has emitted an opening isolate. |
| Distribution and authoring | Production install and embedded outputs exclude stories and their mock actions/assets. Exercise catalog discoverability, native three-way upgrade, public manifest comparison, and a fixed authoring trial covering safe-action, keyed edit, and branding changes. Record first strict-check success, behavior pass, edit count, and unrelated lines changed. |
| Recipe and control routes | Check the imported and aliased Tooltip default `sm` trigger for height, inline padding, radius, and text size winners. Replay ConfirmDialog default Cancel with local, host and callback close paths, reject one-way open without an available close, and cover a supplied footer. Replay AlertDialog one-way request and two-way routes, and CommandPalette omitted/Controlled/TwoWay open plus all query modes and scoped label reference. |
| Collection callers and reflection | Compile Studio Gallery `DockTabBar(active <=> studio_tab, ...)` against its local state and the three Editor callers `studio::DockTabBar(active <=> dock_active, ...)` against the declared `editor.dock_active` host route. Replay selection, recent fallback, string close payload, and accepted host settlement. Replay Coexistence name edits, sample stepping and an `8.5` commit. Mount Inspector before initial rows and after `[]`, and test missing, zero, and mixed collection counts. Include `workbench_color_picker.fret`: mount pending `0`, register and publish the ready material, reject unknown IDs, and verify plane/hue/alpha reflection for `material-param.float` offsets `0`, `4`, `8` and the alpha `material-param.vec4` offset `16`. |
| Catalog CLI | Migrate the fixture invocation to `registries/stories/coexistence.fret` and run strict check and `tokens fret-to-dtcg` under an explicitly injected catalog resolver for both dark and light. Assert distinct `app` and `studio` token namespaces, including App `font.size-2xs` and `font.size-2xl`. With the production `--builtin` provider alone, the same Gallery URI fails resolution. Verify the installed and embedded production manifests and bindgen closure contain neither the story nor its fixtures. |
| Atomicity and boundary receipts | With an open overlay, preflight `close` plus duplicate keys or a failing custom controller and compare the full old publication. Switch table owners in both directions, compare same-key refresh versus retire/rebind, and replay command context Missing/Mask/Null through a Portal opener. Test role rebind, destruction and Portal transfer for two surfaces sharing one seat and two trees sharing one store. Race the redacted capture gate with privacy changes and verify that private form derivatives and stale tokens never issue. Run typed and dynamic wire decoders at unsigned boundaries with invalid tags, conflicting aliases and omitted versus explicit-null payloads. |

The equivalence runner records the baseline revision and records pre-cutover observations out of band. Normalize allocation IDs only through a bijection on retained semantic identities; preserve transaction grouping, identities that retire, frame epochs, and seat/surface distinctions. Compare authored geometry and paint with approved tolerances for each adapter. Test intended corrections separately: a connected null query keeps its route, the external descriptor can name a presence port `visible`, two seats cannot overwrite each other's hints, and null payload is transported distinctly from absence.

**Performance gates.** Report cold parse, single-character incremental and recovery work, import-diamond invalidation, descriptor refresh, and end-to-end candidate publication separately, with p50/p95/p99 and fixed fixture, target, profile, and hardware labels. Treat a 16ms hot-reload target as a measured workload goal, not a language guarantee. Count source bytes, green nodes and reused chunks, HIR recomputations, candidates visited, local predicate work, projected subscribers, dirty bindings, retained and live slots, semantic deltas, allocations, and upload bytes. Doubling unused rows must not double mounted virtual nodes or steady-frame row work; changing a visual output touches its subscribers, not the tree; a recipe's compiled candidate count follows authored rules, not axis products. The retained-heap thresholds in Section 4 apply unchanged. Preserve warmed no-op and incremental-flush allocation baselines, `DrawCmd <= 64 B`, `GpuClip == 112 B`, `QuadInstance <= 64 B`, and `GlyphInstance <= 48 B`. A warmed unchanged frame performs zero instance and atlas uploads.

Freeze acceptance requires passing the native corpus, all affected hostless and registered-control checks, real-adapter visual inspection, embedded registry parity, bindgen fixture compilation, WASM builds, boundary checks, and the repository's format, lint, and workspace gates. Any deviation must name the changed observable contract, the fixture that exposes it, and whether it is an approved native correction or a regression.
