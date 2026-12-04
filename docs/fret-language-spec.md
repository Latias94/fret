# The `.fret` language specification

## 1. Scope and execution model

This document defines the source grammar selected by `@fret(1)`, its observable behavior, and the data contracts required to check, edit, distribute and mount a document. “Must” is a conformance requirement. A grammar revision selects syntax. A descriptor schema ID selects a wire shape. Neither identifies a package build.

| Owner | Contract |
|---|---|
| `fret-syntax` | Validate UTF-8, select the grammar, build a lossless concrete syntax tree (CST), recover and index. Parsing needs only bytes and resource limits. |
| `fret-data` | Link injected source, descriptor, reflection and catalog snapshots into one typed graph. Check authority, effects and costs before lowering to revision-erased `CompiledIr`. Reconcile the retained tree and store in place. |
| `fret-base` | `CONTROL_TAGS`, custom registrations and `BaseRuntime` supply headless interaction, typed ports, requests and read-only projections. A skin supplies structure, wiring and presentation. |
| `fret-core` and renderers | Settle input, Presence, incremental layout, text and semantics on one retained SoA `UiTree`. Extract one `DrawList` ABI for CPU and GPU. The caller owns the pass, resources, platform services, model, accepted edits and Undo. |
| `fret-tooling`, `fret-lsp`, `fret-bindgen` | Consume the same linked graph, effective property tables and diagnostics as mount. A tag's capitalization, a selector, a preview or generated Rust cannot introduce an authoring permission. |

Time, preferences, seats, assets, authorization and receipts are injected. A document cannot acquire ambient clocks, files, windows or native adapters. The permanent exclusions are tree combinators and `:has()`, embedded script VMs, closures, arbitrary loops or imperative callbacks, authored controller logic, deep private-node patches, implicit truthiness or evaluating strings as code, per-frame rebuild identity or arbitrary bidirectional graphs, and custom backends or executable shader code in source. The extension seams are data-only tag descriptors, host-registered materials, `host_slot` and `render_slot`. The budgets and runtime ownership model also apply to extensions. [Architecture](architecture.md) and [Core contracts](contracts.md)

## 2. Bytes, tokens and source coordinates

### 2.1 Revision envelope

Reject invalid UTF-8 at the first invalid byte. Accept one UTF-8 BOM only at byte zero, preserve its three bytes as trivia and exclude it from header recognition. Skip leading trivia. The first item occupies one logical line and has the contiguous ASCII spelling `@fret(N)` where `N` is an unsigned decimal integer with no leading zero except `0`. Only horizontal trivia and a trailing comment may follow before LF, CRLF or EOF. A comment crossing the line ends the header line. A missing, split, malformed or repeated header is an error. Compare revision digits as strings under the source-byte bound. Never truncate a large revision to a supported number.

Select the parser **before** parsing any items. For an unknown revision the public TokenTree indexer provides byte ranges, delimiter and format trees, trivia, highlighting, diagnostics and lossless saving. It never invokes this grammar. Strict check, compile, format, bindgen, mount-from-source and publish reject that revision. Future grammar readers consume the same frozen token envelope. Invalid bytes cannot be indexed as substituted text.

### 2.2 Frozen lexical envelope

Use maximal munch in the active lexer mode. Every leaf holds its original half-open UTF-8 byte range. Line/UTF-16 positions are checked conversions at editor boundaries. Literal spellings below are case sensitive.

| Class | Recognition |
|---|---|
| `IDENT` | `[A-Za-z_][A-Za-z0-9_]*`. Keywords are spelling tests in context. `V` is a value identifier `[a-z][a-z0-9]*(?:_[a-z0-9]+)*`, `T` a type identifier `[A-Z][A-Za-z0-9]*`, `Id` either. `_` alone is a discard pattern. |
| Numeric candidate | From a digit take the maximal `[A-Za-z0-9_.%]` run, also consuming a contiguous sign just after a valid decimal mantissa and exponent marker. A leading sign is separate. Validate the **entire** candidate. `UINT` is `[0-9]+`, `NUM` is `[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?`. A unit candidate is `NUM` immediately followed by `px rem vw vh vmin vmax % fr ms s deg rad turn x u64` (one suffix). `50%` is a percentage, `50 % 2` is remainder, `50%2` is invalid. |
| `COLOR` | `#` and exactly 3, 4, 6 or 8 ASCII hex digits, with a name boundary. Reject the whole malformed candidate. RGB(A) is sRGB with linear alpha. |
| `S` | Cooked double-quoted string or raw string. Cooked escapes are `\"`, `\\`, `\n`, `\r`, `\t`, `\u{H}` (one to six hex digits, Unicode scalar). No literal newline. Raw opener is `r` plus zero to sixteen `#` then `"`, closed by `"` and the same hash count. Raw text may span lines and has no escapes. |
| Format mode | `f"` opens. Emit separate text, escape, interpolation-open, interpolation-close, precision-colon, precision and close tokens. Cooked escapes apply. `{{` and `}}` emit literal braces. A lone `}` is invalid. Inside interpolation resume ordinary tokenization with a delimiter stack. |
| Groups and punctuation | `(` `)` `[` `]` `{` `}` `$(` `,` `;` `.` `...` `::` `@` `&`. `$(` is one opener closed by `)`. A lone `$` is invalid. |
| Operators | `<=>?` `<=>` `=>` `->` `:` `=` `?` `??` `\|` `\|\|` `&&` `!` `==` `!=` `<` `<=` `>` `>=` `+` `-` `*` `/` `%`. Single bar is `K::Pipe`, double bar `K::Or`. There is no shift token. Adjacent closing `>` tokens close nested type arguments. |
| Trivia and errors | Space, horizontal tab, LF, CRLF, `//` line comments, `///` documentation comments, nested `/* ... */`. Preserve unexpected tokens, trivia, format-mode boundaries and EOF. Synthetic missing tokens have zero width. |

Reject unescaped bidi controls U+061C, U+200E..U+200F, U+202A..U+202E and U+2066..U+2069, zero-width U+200B..U+200D, U+2060 and U+FEFF, and C0/C1 controls (including DEL) everywhere, including comments and raw literals. The initial BOM and permitted whitespace above are the only source exceptions. Embedded LF/CRLF and tabs are permitted only where the lexical mode allows them. A cooked scalar escape is explicit data. Keep offending bytes and exact diagnostic spans in the editor tree. These checks do not strip directional isolates from a translated message.

`Key` is a bounded surface name `[a-z][a-z0-9]*(?:-[a-z0-9]+)*`. Read it only in positions marked `Key`. Consume the initial identifier then each adjacent `-` and segment incrementally. In this mode split a numeric candidate at `.` or `-` as needed, retaining its original backing span. Never cross trivia. In expression mode `x-1` and `x - 1` both subtract. `Path` uses decoded static segments, so `font.size-2xs` and `font["size-2xs"]` identify the same path. `space["2xs"]` has a numeric-leading string segment. No computed token paths.

### 2.3 Lines and formatting precision

At item-list depth a physical line break, including one inside a block comment, is a hard newline. A leaf ends at `;`, a hard newline, or immediately before the enclosing `}` or EOF. Hard newlines terminate an incomplete expression with an error. Delimited arguments, selectors, types in angle brackets, expressions in parentheses, records, lists, value-match arms, queries and interpolation use soft newlines. Entering an item-list block restores hard lines. The opening brace belongs on the block head's logical line. A block can end at `}` followed by an optional same-line `;`. Only a just-closed `if` may consume a subsequent `else` across hard newlines. A semicolon closes that opportunity.

Within interpolation track nested delimiters, strings, comments and pending top-level ternaries. A bare `?` pushes a pending colon, `??` does not. Consume `::` as one token. A depth-zero `:` first pairs with a pending `?`, otherwise emits `FMT_COLON` and captures the suffix to the closing brace as `FMT_PRECISION` after trimming surrounding trivia. Require a complete expression followed by precision spelling `.` and one or two ASCII digits with integer value 0 through 18. Format a finite number in fixed-point decimal with exactly that many places, ties to even, independent of locale. `f"{{HP}} {a ? hp : limit:.2}"` is valid. `f"{hp:.19}"` and `f"{hp:{digits}}"` are errors.

## 3. Predictive syntax

### 3.1 Notation and decision procedure

Quoted terminals test spelling. `[]` means optional, `{}` repetition, `|` alternatives. `L(X)` reads a nonempty comma list: consume `X`, then while at a comma consume it and stop on the enclosing closer, otherwise require `X`. A trailing comma is legal. `B(X)` consumes `{`, skips hard newlines, consumes complete `X` items until `}`, skipping hard newlines between items, then consumes `}`. `End` is the leaf terminator in Section 2.3. `Done` consumes an optional same-line semicolon. `Finish(X)` chooses `B(X) Done` on `{`, otherwise `End`. `NL` skips hard newlines. `Name` consumes `Id` followed by zero or more `:: Id`. `Ref` consumes `& V`. `Path` consumes `Key` followed by zero or more `. Key` or `[ S ]`. Contiguous name segments and selector atoms require adjacency where specified. Each bounded reader consumes a prefix once. Lookahead counts significant tokens, including hard newline at list depth.

The grammar below uses **guarded alternatives**. The dispatch table in Section 3.4 is part of the productions. A rejected guard excludes that alternative's FIRST set. A parser must commit at the indicated decision, without searching for a closing delimiter, consulting symbols or retrying an alternative. A delimiter stack, the current production, and a previously consumed head are parser state, not lookahead.

### 3.2 Declarations, composition and motion

```ebnf
Module       = Header NL { Top NL } EOF ;
Top          = Import | ExportDecl | Decl | Layer | Extern | Action | State | Computed | Keymap | Directive ;
ExportDecl   = "export" Decl ;
Decl         = Enum | Struct | Template | Theme | Sheet | Keyframes ;
Import       = "import" S ["as" V] End ;
Enum         = "enum" T "{" L(Id) "}" Done ;
Struct       = "struct" T B(Field) Done ;
Field        = V ":" Type ["=" Expr] FieldEnd ;
Type         = (Name ["<" L(Type) ">"] | S {"|" S}) ["?"] ;
Template     = "template" T {Suffix} B(TemplateItem) Done ;
TemplateItem = Param | Event | Forward | Out | State | Computed | Choreo | BodyItem ;
Param        = "param" Mode V ":" Type ["=" Expr] End ;
Mode         = ["inout" ["!"]] ;
Event        = "event" V "(" [Type] ")" End ;
Forward      = "forward" "root" ":" "Props" "<" L(T) ">" End ;
Out          = "out" V ":" Type "=" Expr End ;
Extern       = "extern" ["readonly"] ["secret"] V ":" Type ["=" S] {Suffix} End ;
Action       = "action" V "(" [Type] ")" ["=" S] {Suffix} End ;
State        = "state" V ":" Type "=" Expr {Suffix} End ;
Computed     = "computed" V ":" Type "=" Expr End ;
Let          = "let" V [":" Type] "=" Expr End ;
Theme        = "theme" V {Suffix} B(ThemeItem) Done ;
ThemeItem    = Import | SheetItem | Layer | Directive ;
SheetItem    = ["export"] Sheet ;
Layer        = "layer" LayerName B(SheetItem) Done ;
LayerName    = "reset" | "base" | "components" | "overrides" ;
Sheet        = "style" ["layer" LayerName] "(" L(Selector) ")" {Suffix} StyleBlock Done ;
Inline       = "style" ["layer" LayerName] ["(" L(Selector) ")"] {Suffix} StyleBlock Done ;
StyleBlock   = B(StyleItem) ;
StyleItem    = Property | Directive | PredRun StyleBlock Done ;
Keymap       = "keymap" [T] {Suffix} B(Directive) Done ;
Keyframes    = "keyframes" V {Suffix} B(Frame) Done ;
Frame        = ("from" | "to" | UNIT) B(FrameItem) Done ;
FrameItem    = Property | Emit End | Directive ;
Choreo       = "choreography" V "(" Expr ")" B(Edge) Done ;
Edge         = "from" (Name | "*") "->" Name B(MotionItem) Done ;
MotionItem   = "handoff" ":" ("overlap" "(" Expr ")" | "wait-exit") End | "cue" Args "at" Expr End | Ref B(Track) Done ;
Track        = ("play" S | "transition" Key) {Key ":" Expr} ["at" Expr] End ;

BodyItem     = Node | Property | Let | IfNode | MatchNode | ForNode | Slot | Provide | Consume | Inline | On | Directive ;
NodeBody     = B(NodeItem) ;
NodeItem     = BodyItem | RootBlock | Context ;
RootBlock    = "root" B(Property) Done ;
Node         = Name [Ref] [Actuals] {Attachment} (NodeBody Done | End) ;
Attachment   = Suffix | "export" "@" "part" PartArgs | "..." "root" ;
PartArgs     = "(" Key ["=" Key] ["," ["styles" ":" "[" L(Key) "]" [","]]] ")" ;
Actuals      = "(" [L(Actual)] ")" ;
Actual       = V Binding | Expr ;
Property     = Key Binding End ;
Binding      = ":" Expr | "<=>" Writable Policy | "<=>?" Expr Policy ;
Policy       = ["using" ("change" | "blur" | "enter")] ;
Writable     = V {"." V | "[" UINT "]"} ;
IfNode       = "if" "(" Expr ")" {Suffix} B(BodyItem) NodeElse ;
NodeElse     = ElseTail(IfNode, ElseBody) ;
ElseBody     = {Suffix} B(BodyItem) Done ;
MatchNode    = "match" "(" Expr ")" B(NodeArm) Done ;
NodeArm      = Pattern "=>" {Suffix} B(BodyItem) Done ;
ForNode      = "for" V ["in" "(" Expr ")" "key" "(" Expr ")"] {Suffix} B(BodyItem) Done ;
Slot         = "slot" Key ["(" [L(SlotArg)] ")"] {Suffix} Finish(BodyItem) ;
SlotArg      = V [":" Expr] ;
Provide      = "provide" S (":" Expr | "<=>" Writable) End ;
Consume      = "consume" Mode S "as" V ":" Type ["=" Expr] End ;
Context      = "command-context" B(ContextItem) Done ;
ContextItem  = Key ":" Expr End | "mask" Key End ;
On           = "on" EventKey ["(" V ")"] "=>" (B(HandlerItem) Done | Operation End) ;
HandlerItem  = Let | Operation End | IfHandler ;
IfHandler    = "if" "(" Expr ")" B(HandlerItem) ElseTail(IfHandler, HandlerElse) ;
HandlerElse  = B(HandlerItem) Done ;
Operation    = Emit | "set" Writable "=" Expr ;
Emit         = "emit" (Name | "(" Expr ")") "(" [L(Expr)] ")" ;
```

`Header` consumes the envelope in Section 2.1 for revision `1` and its trailing horizontal trivia and comments, leaving the line boundary or EOF. Enum lists have soft newlines. `FieldEnd` consumes a comma or `End`. `EventKey` consumes one `IDENT`. On adjacent `-` continue as a bounded `Key`, otherwise accept an entire `V`. Link template events to their declared `V` and native events to a descriptor event key. `ElseTail(I,E)` consumes an immediate `;` and returns, otherwise consumes hard newlines, then on `else` (except a property head) consumes it and chooses `I` on `if`, `E` otherwise. In `Track`, `at` with no colon starts the time clause. Track fields `duration` and `curve` are unique, unordered and required. `at` defaults to zero. The handoff options are `overlap(nonnegative Duration)` and `wait-exit`. Times and curves in tracks and cues must resolve to bounded static schedule data.

### 3.3 Expressions, patterns, selectors and directive shells

```ebnf
Expr         = Pratt ;
Primary      = Scalar | Fmt | Query | Ref | MatchValue | Name [Args] | "(" Expr ")" | "[" [L(Expr)] "]" | Record ;
Scalar       = NUM | UNIT | COLOR | S | "true" | "false" | "null" ;
Args         = "(" [L(Arg)] ")" ;
Arg          = V ":" Expr | Expr ;
Record       = "{" [L(V ":" Expr)] "}" ;
MatchValue   = "match" "(" Expr ")" "{" L(Pattern "=>" Expr) "}" ;
Pattern      = Case {"|" Case} ;
Case         = "_" | Scalar | "-" (NUM | UNIT) | Name ["(" V ")"] ;
Query        = "$(" [V "::"] Path ")" ;
Fmt          = FMT_OPEN {FMT_TEXT | FMT_ESCAPE | INTERP_OPEN Expr [FMT_COLON FMT_PRECISION] INTERP_CLOSE} FMT_CLOSE ;
Selector     = Id SelTail | Ref [Endpoint] {Predicate} | Endpoint {Predicate} | PredRun ;
SelTail      = "::" SelSegment | {Predicate} ;
SelSegment   = "part" "(" Key ")" {Predicate} | Id SelTail ;
Endpoint     = "::" "part" "(" Key ")" ;
PredRun      = Predicate {Predicate} ;
Predicate    = "." Key | Attr | ":" Pseudo ;
Pseudo       = ("is" | "not") "(" L(Flat) ")" | Key ;
Flat         = FlatAtom {FlatAtom} ;
FlatAtom     = "." Key | Attr | ":" Key ;
Attr         = "[" Key ["=" TestValue] "]" ;
TestValue    = Scalar | "-" (NUM | UNIT) | Id ;
Suffix       = "@" Key [Parens] ;
Directive    = "@" Key [Parens] (Brace Done | End) ;
Parens       = "(" Trees ")" ;
Brace        = "{" Trees "}" ;
Trees        = {Leaf | Parens | Brace | "[" Trees "]" | "$(" Trees ")" | FormatTree} ;
```

`Leaf` is any non-EOF token outside group and format token kinds. `FormatTree` consumes one lexically balanced format string, including nested token trees in interpolation, without interpreting embedded expressions. The shell captures trivia losslessly. A suffix's next `{` always belongs to its owner. Only a standalone directive owns a block. Strict typed views consume exactly the captured payload, including all fields and closing delimiters. Empty parentheses on a directive are an error. A registered flag has no parentheses.

Pratt consumes one prefix or primary then loops on the following operators, tightest first. At equal precedence fold left unless indicated. A token outside the table returns to the caller, which must accept that token as its next terminal. Thus `|` cannot silently terminate an ordinary expression in a valid value position.

| Binding power | Operators | Rule |
|---|---|---|
| 100 | `. V`, `[ Expr ]` | Postfix, left. Only a named primary admits call arguments. |
| 90 | prefix `!`, unary `-` | Right. |
| 80, 70 | `* / %`, then `+ -` | Left at each level. |
| 60, 50 | `< <= > >=`, then `== !=` | Nonassociative at each level. Parentheses reset the check. |
| 40, 35 | `&&`, then `\|\|` | Left, short circuit. |
| 30, 20 | `??`, then `recover` | Right at each level, lazy right operand. |
| 10 | `? Expr : Expr` | Right, colon binds the nearest pending question. |

### 3.4 Two-token dispatch certificate

Apply rows for the current production in order. An unavailable production is an error. Consume a common prefix **before** choosing its continuation. “Next” means next token at that decision point, never the token after a variable-length production.

| Production and prefix | Decision and disjoint continuation |
|---|---|
| `Top`, `ThemeItem`, `SheetItem` | Consume `export` once. At top the next word must be `enum`, `struct`, `template`, `theme`, `style` or `keyframes`. At a sheet site it must be `style`. All other declarations have distinct first heads. `export @` is invalid here. |
| `Node` suffix loop | `@` reads `Suffix`, `...` requires `root`, `export` requires `@` then `part`. `export @part(...)` belongs to the preceding same-line node only. `{` starts `NodeBody`, `End` closes a leaf. No prefix needs to know whether `Name` denotes a template or tag. |
| `NodeItem`, `BodyItem`, `TemplateItem`, `FrameItem` starting with `IDENT` | If token two is `:`, `<=>` or `<=>?`, consume a property. If token two is adjacent `-`, consume the bounded key once, then dispatch on a binding operator or exact `command-context` followed by `{` in `NodeBody`. Otherwise error on that hyphenated head. This admits `if:` and `root:` as properties. |
| `NodeItem` after property test | **`root` + `{` selects `RootBlock`** in every syntactic `NodeBody`. Link requires a template call with a unique root grant. A native body with that head fails check. A qualified child such as `ui::root {}` still parses as a node. |
| Body after property and root tests | `if match for slot provide consume style on let` select their respective productions. Reserve `else` for the preceding if. In `TemplateItem` also reserve `param event forward out state computed choreography`. In particular `choreography` consumes `V ( Expr ) {`, each edge starts `from`, and after its source requires `->`. All other `Id` heads start a node. A malformed reserved construct is an error. |
| `StyleItem` | `.`, `:` or `[` starts a same-node nested `PredRun`. `IDENT` reads a bounded property key then a binding operator (strict style validation permits only `:`). `@` starts a standalone directive. No child-node production exists here. |
| `MotionItem`, `Track`, `ContextItem`, `FrameItem` | Motion uses `handoff`, `cue`, `&`. Track starts with `play` or `transition`. After the track subject, consume unordered fields, reserving `at Expr` for the offset. Context `mask` followed by a key masks it, `mask:` and `mask-...:` are value entries. A frame accepts a directive on `@` and an emission on `emit` after the property test. |
| `Type`, `Case`, `Primary`, `TestValue` | String in type position consumes literal alternatives separated by `K::Pipe`, then optional `?`. A named type instead consumes optional generics then `?`. In a pattern, repeat cases only on `K::Pipe`. `"a" \| "b" =>` and `FieldKind::Vec2 \| FieldKind::Vec3 =>` each form one arm. `K::Or` is exclusively a Pratt operator. The lexer classifies a numeric candidate once as unit or number or error. Reserve `true false null` for scalars, `_` for a pattern, `match` for value-match in a primary. Other names consume their common qualified prefix before testing `(`. |
| `Actual`, `Arg`, `Query` | `V` followed by a binding operator selects a named actual. In pure calls only `V :` selects a named argument. Otherwise start Pratt at the current token. In a query `V ::` selects qualification, otherwise read the path. `env`, `input`, `self` are intrinsic unqualified query roots with a following path segment. |
| `SelTail`, `Pseudo` | Consume `::` first, then `part` + `(` selects the endpoint, otherwise read one name segment and repeat. After `& V` or at a leading `::`, only `::part(Key)` can follow as an endpoint. After `:`, `is`/`not` + `(` selects a predicate function, otherwise read a state key. Flat arguments exclude functions. Atom runs have no intervening trivia. A list comma starts another selector, never a nested-rule expansion. |
| Optional words and list exits | In modifier positions greedily consume the reserved `readonly`, `secret` or `inout` in grammar order, excluding them as declaration names there. `SlotArg` consumes its common `V` first. `End` consumes `;` or a newline, or returns without consuming a close/EOF. `Done` sees `;` or returns. Braced if-arms remove dangling-else ambiguity. `ElseTail` consumes intervening newlines once, and leaves an `else` property head for the containing list. |

For the remaining alternatives, literal heads or token kinds are pairwise disjoint (`Ref` begins with `&`, `Query` with `$(`, `Record` with `{`, etc.). Every repetition consumes a nonempty item on its FIRST set and exits on its closer, terminator or required next head. Optional names, groups, fields, annotations, `using`, `as`, `in`, ternary tails and list commas test their first token after the shared prefix. Pratt consumes an operator before recursion and never rewinds. `B`, `L`, `Finish` and the lexical mode stack decide only on the current delimiter. These local decisions, composed by induction on the production stack, bound predictive lookahead by two tokens, including for a previously unseen qualified tag. Strict semantic rejection after a successful parse cannot change its CST interpretation.

### 3.5 Typed directive payloads

Each registered payload has one fixed positional prefix and a closed set of named fields. Consume the prefix, then read comma-separated `Key : value` fields in **any order**, once each. Fields use kebab-case. Check requiredness and types after collection. Parenthesized directive arguments permit a trailing comma. In the table a symbolic option is a spelling test and `expr` is a typed expression. For the two `@part` forms, `name` followed by `:` selects the named form. A custom payload definition must specify a predictive reader using the same envelope and lookahead bound, with a pinned declarative schema available to every consumer. Strict compilation rejects unknown directives, wrong owners and unused fields.

| Form | Owner, fields and constraints |
|---|---|
| `@anchor("id")`, `@key("id")` | Source-addressable declaration/site and structural site respectively. Each requires a nonempty static ID unique in its domain. `@key` disambiguates sibling flow/projection sites. |
| `@codec("length-text")` | Extern or action payload. Resolve the pinned codec with matching logical and wire types. `extern readonly hp: Length = "hud.hp" @codec("length-text")` and `action strike() = "phantom.strike"` are complete declarations. |
| `@layer(components)`, `@theme(palette: "dark")`, `@theme(contrast: true)`, `@theme(apply: expr)` | One module layer default. On a theme, classify palette or contrast. On a node, apply an ordered list of named theme layers or one layer. |
| `@tokens { ... }` | Module, theme or lexical scope including a style. Dispatch on the entry head: `export Path : Type = Expr End` declares a typed export, `override V :: Path : Expr End` shadows an exported token in the locked alias projection, and `Path : Expr End` defines an inferred private token. Reserve `export` and `override` here. Check type, privacy, cycles and scope. Exports require a module or exported theme scope. |
| `@part(trigger)`, `@part(name: expr)` | Private control attachment. Link placement and cardinality against the controlling descriptor. A dynamic part must have a statically finite admitted domain. |
| `export @part(footer)`, `export @part(footer = inner_footer, styles: [paint])` | Same-line node attachment, including on calls. Publish or forward exactly one public endpoint. Section 4.2 defines inference and grants. |
| `@attach-to(&target, route: context)` | Decorator attachment. Optional `route` selects a declared route key. The target is lexical, unique and generation checked. |
| `@anchor-to(expr)`, `@portal-host(space: local, clip: panel, modal: local)`, `@portal(to: &host)` | Typed opener, local presentation destination and presentation edge. Local host fields are required. `clip` selects the host panel's clip (`panel`) or surface clip (`surface`), `space` is `local`, `modal` is `local` or `surface` subject to authority. |
| `@visual-from(&control, hover, open)`, `@class(active, expr)` | Same-occupant subscriptions to a nonempty positional list of named visual channels, or Boolean class contribution. |
| `@focus { up: &a; down: block; left: auto; unavailable: block; scope: "remember" }` | Retained node. Entries are unique `Key : value End`. `up/down/left/right` accept an authorized `NodeRef`, `auto` or `block`. `unavailable` selects `auto` (default spatial search) or `block` for an ineligible neighbor. `scope` selects a descriptor-declared focus policy. Missing directions use `auto`. Resolve within the live seat, surface and modal scope after layout. |
| `@shortcut("Ctrl+S", save, route: "focus", allow-in-text-input: false)` | Keymap. Chord and typed action reference are positional. Optional route policy and Boolean editor grant respect IME ownership. |
| `@transition(opacity, 120ms, "ease-out")`, `@cue(click, "ui/ok", haptic: "light", param: expr)` | Style, node or permitted frame marker. Resolve an animatable canonical slot and registered curve, or a registered event/marker and admitted cue asset. Optional haptic and numeric parameter belong to the cue. |
| `@animation(frames: "pulse", duration: 180ms, curve: "linear", track: "glow")` | Node or style. Required `track`, `frames`, `duration`, `curve`. Optional `delay` (zero), `iterations` (positive integer or `"infinite"`, default one), `direction` (`"normal"`, `"reverse"`, `"alternate"`, `"alternate-reverse"`), `fill` (`"none"`, `"backwards"`, `"forwards"`, `"both"`), `phase` (`"paint"`, `"layout"`, `"exit"`). First option in each latter set is default. Times are nonnegative. Infinite iteration is paint-only. |
| `@virtual(adapter: "rows", when: expr)` | Viewport opts into a declared adapter. Guard is Boolean and defaults to true. A false guard acquires no adapter. |
| `@virtual(adapter: "rows", capacity: 32, overscan: 4)`, `@virtual(adapter: "cells", rows: 8, cols: 12)` | On a `for` without `in`, exactly one adapter owns the window. In one dimension require positive capacity. In two dimensions require positive bounded row and column window capacities. Their checked product is the slot ceiling. Optional nonnegative overscan defaults to zero and fits **inside** capacity on each axis. A viewport/loop pair resolves the same adapter ID. |
| `@bounded(max: 32)` | Eager inner loop in a bounded row topology. `max` is a static unsigned limit verified against each staged list before expansion. |
| `@container(axis: inline)`, `@input-seat(hud)` | Independent `inline` or `block` layout axis proof, or host-provided seat role. |
| `@material(mat, params: { semantic_name: expr })` | Retained paint owner. One material expression and optional record of typed semantic fields. Require reflected schema even while the resource is pending. |
| `@story("id")` | Catalog-only entry document with an injected fixture resolver. Production imports, installation, embedded bytes and bindgen closure exclude story dependencies. |

## 4. Linking, evaluation and publication

### 4.1 Symbols, types and values

Resolve imports through injected `AssetProvider` and `PackageRoots`, relative to the declaring physical asset. Normalize before root and scheme checks. Reject traversal, overlapping roots, cycles and ambiguous imports. Pin bytes, physical IDs, aliases and order. Deduplicate equal physical/projection pairs at first encounter. An alias creates a distinct projection of exported symbols, tokens and sheets. Private names stay local. Resolve `alias::Scrubber` as a tag or template only after parsing. For tags, resolve in the pinned package for a qualified name, otherwise check declaring package, unique unaliased import, then built-ins. Reject duplicate registrations, ambiguity within a tier and visible tag/template collisions. Bound template expansion and reject call cycles.

One immutable linked type graph covers `extern`, locals, params, outputs, events, actions, slots, records, variants, selector facts, adapters and generated bindings. Preserve nominal type, nullability, codec, write authority and privacy through checking. Erase to compact `UiValue` and SoA storage only after proof. Types include `Bool`, `String`, `Int` (signed 64-bit), `u64`, finite `Number`, `Color`, `Length`, `Duration`, `Angle`, vectors, tracks, filters, `RichText`, `NodeRef`, `RowKey`, `Texture`, `Material`, `Action<T>`, `List<T>`, `Map<T>`, `Consensus<T>`, nullable `T?`, finite enums, literal string unions, records and registered tagged record unions. Bare `Action` uses the host's checked dynamic interner. A `RowKey` preserves string, signed or unsigned integer kind. Capabilities such as `NodeRef` cannot travel as arbitrary JSON.

`export enum` defines distinct nominal cases. `export struct` defines closed typed fields, unique names and checked defaults. Recursive records require indirection through a finite input (such as a list) and profile bounds on depth, count and decoding work. `"horizontal" | "vertical"` accepts exactly the listed distinct literals. A qualified `Size::sm` identifies a case. An unqualified label such as `sm` is valid when the expected enum determines it uniquely. A lexical value takes precedence in expression position. Selector equality values and patterns use the declared fact or scrutinee type. Unknown types, fields, labels and generic arities are errors. `List<Int>` rejects string members. `Value` (also valid on an extern) admits only checked dynamic wire values. Narrow or decode before a typed use. Dynamic values still have bounds, provenance and privacy.

`state` initializes once per owner. `computed` and `out name: Type = Expr` are read-only DAG vertices. For example, `out valid: Bool = len(draft) > 0` exposes `&form.valid` to the parent of `Form &form`. Resolve only the instance's output signature, including optional absence (`T?` when the instance is conditional), and track its generation. `let name[: Type] = Expr` binds from its declaration to the end of that block, including nested blocks or the rest of a handler. A let cannot be written, retained, exported as a route, or used as identity. A handler let captures its value at that step in the staged invocation. Diagnose duplicate bindings in one scope, invalid captures and cycles across outputs, local dependencies, token aliases, providers, defaults, theme inputs and component boundaries. Out and let propagate data and control privacy.

Static conversion is contextual and exact. Integers range-check before float conversion. Numeric logical pixels require a length-accepting schema. Percentages need a basis, viewport units use the presenting surface, `rem` the root metric, `fr` a track, `x` a ratio. `ms`/`s` produce durations, `deg`/`rad`/`turn` angles. No dimension-changing addition or implicit numeric Boolean. Mixed lengths such as `100% - 24px` and `min(100% - 16px, 420px)` lower to typed `Length::Calc` operations, preserving coefficients and the property basis until layout. Reject static dimension errors and unresolved dimensions at ports requiring an absolute value. `$(self.width)` and `$(self.available-width)` read the previous settled sample (initially zero). A dependent axis needs independent allocation or an independent available constraint, with a bounded correction pass.

A `u64` suffix requires a `UINT` magnitude in range. Thus `18446744073709551615u64` is valid and `18446744073709551616u64`, `2.5u64` and `-1u64` are errors. Writable channel indices use `UINT` and must fit the actual vector width. Projection through a qualified token query never converts a string into an expression.

`match` evaluates once, covers every finite case, rejects overlapping alternatives including within an OR arm, and requires a final `_` for open domains. A tagged case can bind its typed payload with `Case(v)`. OR alternatives in one arm must bind identical names and types. A value match unifies its result types. A structural match owns one site per normalized alternative. A nullable map lookup yields null when absent, a nullable field read propagates null, `len(null)` is zero and a nullable loop list contributes no rows. No other implicit conversion between null, false, zero, empty text and empty collections is permitted.

### 4.2 Component boundaries and control ports

Template signatures are closed, including empty signatures. Require named actuals, unique after resolution, exactly the required inputs and no others. `Empty(typo: 9)` fails even when `Empty` forwards root properties. A descriptor may grant a native tag one positional shorthand mapped to a canonical property. Supplying it twice via position, name or alias fails. An inline host ID overrides the declaration name, otherwise the name is the exact boundary ID. An extern without `readonly` may accept writes under a host grant. `extern secret`, `extern readonly` and `extern readonly secret` select independent privacy and direction.

An input has a supply bit and one of `Omitted`, `Provided(expr)`, `ForwardedBinding(route)`. Only omission evaluates its declared default. An input without a default must be supplied. Ordinary `param` admits reads. `param inout` admits one-way or two-way supply. `param inout!` requires a writable route and forbids a default. `provided` tests supply, `connected` tests a live explicit write connection and `local_route` tests local write authority. A supplied null is present. A receiver port selects `TwoWay` for a live writer, `Controlled` for a present value alone, otherwise `Local`, initialized through its declared default property. Controlled edits require a live request route.

`prop <=> writable [using policy]` requires a live typed write target. `prop <=>? expr [using policy]` preserves the source mode. For a direct parameter, omission leaves the receiver absent, a provided value is one-way, and a connection preserves its writer. In `value <=>? (query ?? local_query) using change`, evaluate the read expression by the ordinary null-only rule. Independently select the write route from the supply bit of the left inout parameter. If omitted, use the alternate's mode and route. If supplied one-way, keep it one-way. If connected, keep the caller's writer even while its current value is null. Thus a displayed alternate value can still be edited through the original connection. A writable local alternate requires a statically proved target. Other expressions may provide a one-way value, but cannot manufacture a writer. A strict receiver rejects any possibly missing writer. Choose explicit `using`, otherwise preserve the caller policy, otherwise the port default. Conflicting explicit policies or unsupported policies fail before publication.

`forward root: Props<Layout, Paint, A11y>` declares a unique root grant. The template marks its receiving node with `...root`. Prove one live receiver on every reachable branch and intersect group, property, authority and type grants through each forwarding hop. The caller's single optional `root { width: "auto"; flex-grow: 1 }` is the only call-body block that supplies fixed root overrides. Restrict it to one-way presentation declarations allowed by every receiver. Check semantic references in the caller's authorized scope. A body property outside this block is invalid on a template call. A new input cannot capture a root override. Preserve classes by stable union, reject duplicate canonical inputs and forbid overriding identity, structural ownership, events and render-slot IDs. A native node uses its effective property table directly.

Slots are named projection sites. `slot name { ... }` declares default content under callee scope or supplies content inside a call. Omission selects the default. An explicit empty supplied fragment projects zero nodes. `has_slot` tests supply, `slot_has_output` tests staged topology and cannot feed its own topology. A named `slot cell(row: row)` exposes statically typed lexical values. At the call, `slot cell(row)` imports that value, `slot cell(row: item)` renames it. A slot with `anchor: true` owns one anchor wrapper and may declare its `part` and `handle`, without adding a tab stop or activator. `slot name(relay: true)` forwards the supply bit, typed exports and fragment with no new visual node. Free children of a call require a declared default fragment slot. Projected content retains caller lexical values and theme, plus declared exports and template providers. Slot identity includes the projection site. `provide`/`consume` match typed lexical keys. A present null shadows an outer provider. Write capability crosses only an explicit writable provider and an inout consumer.

One primary owns each interactive target's role, focus, activation and geometry. `@attach-to(&target [, route: Key])` binds a descriptor-approved decorator to that primary in the same instance and occupant. Observers borrow only settled geometry and eligible input/focus facts. Routing decorators can claim a declared exclusive secondary route. Check one primary and at most one writer per exclusive route (including two context openers) across all co-live attachments, statically when provable and again at candidate admission. Reject cycles, unauthorized targets and excess attachments. Revoke the sparse attachment on target retirement. `display: "contents"` is a static descriptor-approved grouping property. Splice children into the layout parent in source order, while retaining lexical and structural ownership. The group has no Taffy box, painted geometry or independent hit/focus target. Reject properties or behavior requiring such a box and any dynamic change of boxlessness.

`export @part(footer)` on a node publishes that node directly. A private `@part` is independent and never necessary to publish it. `export @part(footer = inner_footer)` on a call forwards that instance's public endpoint one hop. Infer `one` for an unconditional single occurrence, `optional` for a conditional path or optional inner endpoint. Reject duplicate names, repeated endpoints, cycles and unproved upper bounds. An absent or exiting endpoint has no active membership. Default public groups are `{paint, typography, motion}` intersected with safe effects and every hop's grants. Explicit `styles: [...]` may only narrow. Cache memberships for `ns::Card::part(title)`, `&summary::part(title)` and inline instance `style (::part(title))`. Predicates after the endpoint inspect that node. Forbid a private path, a predicate on the owner before `::part`, and a second `::part` hop in a selector.

### 4.3 Evaluation, localization and rendering values

Every evaluation returns `Value(v) | Null | Fault(code, site)`. Values are finite and typed. Domain faults include division or remainder by zero, arithmetic overflow, a nonfinite intermediate, or inverted `clamp` bounds. `0 / 0` has precisely this semantics, including under constant folding. A static type error is never recoverable. Operands evaluate left to right. Ordinary strict arithmetic propagates faults and requires nonnullable operands. Boolean operators and conditional branches evaluate only the selected operands.

| Left result | `x ?? y` | `x recover y` |
|---|---|---|
| `Value(v)` | `Value(v)` | `Value(v)` |
| `Null` | Evaluate `y` | `Null` |
| `Fault` | Propagate fault | Evaluate `y` |

`(hp / hp_max) recover 0` and `safe_div(hp, hp_max, 0)` use the same typed, lazy recovery around checked division. Join result types at link. Unhandled presentational faults retain that binding's last-good value for the same identity and privacy generation, else its schema default. Increment a privacy-safe DevTools fault counter and continue unrelated Phase A work in that frame. No NaN or infinity reaches layout, paint or Taffy. Arithmetic never reports `StringBytes`. For structural `if`, `match`, keys, adapter ownership and Presence, reject the affected candidate transaction atomically. For permissions deny the request, and for a handler discard its complete batch. A value-recovery operator cannot intercept a capability denial, privacy violation or resource limit.

The pure intrinsic registry is closed and typed. Examples include `min`, `max`, `clamp`, `abs`, `round`, `floor`, `ceil`, `lerp`, `len`, `contains`, `lower`, `trim`, `filter_contains`, `repeat`, `minmax`, `polygon`, gradient constructors and text effects. `filter_contains` preserves source order, returns null for null input and returns the original list for a trimmed empty query. `oklab(L,a,b[,alpha])`, `oklch(L,C,hue[,alpha])`, `display_p3(r,g,b[,alpha])` and `linear_rgba(r,g,b,alpha)` produce straight linear RGBA. Hue is an angle, unsuffixed hue denotes degrees, alpha defaults to one and must be in `[0,1]`. Convert OKLab/OKLCH through D65 and Display P3 through its transfer function and D65 primaries into the engine's linear sRGB working space. Preserve finite out-of-gamut components and HDR values above one through gradient stops and the draw stream. Apply output mapping at presentation. `alpha` multiplies alpha, `with_alpha` replaces it and `mix` interpolates premultiplied OKLab. Require finite ordered gradient positions, up to eight stops. `$(env.hdr-headroom)` is a finite positive surface capability, one for an SDR target.

`t(S, domain: S, attr: S, args: Record, inline: Record, fallback: S)` reserves a static Fluent message key and allows each named field once in any order. Omitted domain comes from the module, omitted attribute selects the message value. Require a verified base message, an acyclic pinned locale chain, supported resolver functions, and an exact match of names, kinds and bounds against the catalog signature. The last-resort literal cannot satisfy a missing required base message. Fluent owns selection, plurals and ordering. A resolver failure rolls back the whole partial output, including an opening isolate, before trying the next allowed message. Preserve paired FSI/PDI under truncation, respect paragraph direction independently of resolved locale and invalidate only message subscribers on locale/catalog revision.

`rich_text` consumes typed spans and named inline objects. Scalar `args` supply Fluent values. An `input_prompt(action, seat: role)` supplied in `inline`, or as an inline-typed entry of `args`, occupies exactly one named inline slot of the message signature. Its first argument is an action reference. Its `seat` field resolves an injected seat-role name under the same snapshot as an input query. Names across both message records must be unique. Require an accessible localized `alt` from the prompt descriptor or explicit `alt: expr`. Lower translator-ordered placements to text runs and `parley::InlineBox` geometry. Expose the alt in reading order to semantics and text export. Never expose an object replacement character or reconstruct placements by regex. A rich result needs a rich consumer. Extract message key, domain, attribute, scalar and inline signatures, comments and source sites from HIR.

### 4.4 Cascade, tokens and motion

Match one node's settled tag, lexical handle, classes, declared attributes, state bits and prebound public endpoint memberships. `[attr]` means present, including a present false. `[attr=val]` compares typed values. A predicate cannot declare a property or set a controller-owned fact. Compile each nested rule as the conjunction of its enclosing predicate and its own same-node predicate run, sharing predicate subexpressions. `:is(...)` tests any flat argument, `:not(...)` negates that disjunction. Never distribute these across each other or across selector lists. Emit one rule record per authored declaration run in depth-first source order. No axis product, tree walk, selector combinator or nesting of predicate functions. Every shared selector needs a positive indexable head. Matching is O(1) in tree size and depth with bounded local buckets and facts. Re-evaluate only affected buckets and subscribers.

Canonicalize aliases (including `bg`/`background`, `color`/`text-color`, `color-matrix`/`filter`), expand shorthands and map logical edges using settled direction before comparing candidates. Recompute affected edge winners on direction change. Filter by file projection, theme and grant first. For each canonical slot compare, low to high:

1. Style declarations, fixed node declarations, then explicitly granted fixed caller overrides. Class contributions use stable union.
2. Within styles, exactly four layers `reset < base < components < overrides`. A rule inherits its explicit enclosing layer or module `@layer(...)`, otherwise `components`. Reject conflicting explicit and enclosing layers. Packages with `role = "library"` cannot export rules whose effective layer is `overrides`, including via a theme or module default.
3. Within one layer compare shared sheet, node-local style, then explicit instance style. Within each class a sole positive target is base, any added predicate is refined. More predicates confer no further rank. A matching selector list contributes its highest matching tier once.
4. Break ties by stable source order. Traverse imports in declared order, dependencies before importers. Apply theme sheets by palette, contrast and explicit application order. Nested declarations keep their position relative to surrounding declarations.

A winner owns its value, dependencies, write route, commit policy and provenance together. Replacing it revokes any obsolete writer before publication. Descriptor effects prohibit selectors that can modify their own hit, layout or match inputs. A visual projection edge stays in one instance and keyed occupant. Its source is a declared settled core/controller output, never another projection. A missing source clears the projection. Projected hover/focus bits disappear when false. Consumers may affect only approved paint/compositing effects, including motion proved independent of picking. Eligibility is a controller decision.

`@tokens { export accent.primary: Color = #346ada }` publishes a typed token. `@tokens { override app::accent.primary: #e86a33 }` shadows the locked `app` projection in the enclosing scope. Reject unknown, private or ambiguously imported targets and conflicting declarations in one scope. `$(app::accent.primary)` resolves only in that namespace. Lookup order is nearest lexical declaration, inner-to-outer named subtree layers, active mount layers and package defaults. Token expressions keep the declaring namespace. An override reads dependencies in its own lexical environment. Palette, contrast and density are independent. Slot content retains the caller theme. App and Studio share the semantic `surface`, `text`, `accent`, `border`, `status`, `space`, `radius` and `font` vocabularies.

Keyframes normalize `from`, `to` and percentage stops to offsets in `[0,1]`, rejecting duplicate offsets. Values must be static or theme-dependent, animatable and finite. A zero duration snaps. A `choreography` observes one finite-enum expression per instance. Link its `(previous, next)` edges into an indexed transition table. An exact edge wins over `from *` for the same destination. Duplicate equal-priority edges or simultaneous writers of one target track fail. Initial observation establishes the previous state without firing. Equal state does nothing. Missing edge snaps to the new resting state. Resolve `&handle` targets in this instance, including their enclosing compiler-keyed Presence sites. Optional absent targets skip their tracks. Unproved, recurring or foreign targets fail link.

Execute tracks against one injected clock, sampling interrupted poses before blending from them. An overlap retains only the bounded outgoing visual sample for its declared duration. Layout settles its destination before visual interpolation. A transition never owns a data write or delays eligibility retirement. Deduplicate crossed markers by `(transition_epoch, marker_id)`, invalidate stale completions on reversal and cap finite exit time. Reduced motion snaps to destination and suppresses intermediate markers and decorative cues. An infinite paint track cannot own an exit barrier. Cue origin and seat are preserved separately from edit transactions.

### 4.5 Events, host settlement and wire representation

`on event[(payload)] => ...` is the sole handler syntax for tags, templates and controller requests. A template declares `event activate()` or `event close(Request)` and raises it with `emit self::activate()` or `emit self::close(request)`. `emit action(expr)` invokes a declared host action. A forwarded template event keeps the originating transaction and stops at its bound caller route. Reject event-forwarding cycles and bound chain length. A linked route table supplies both request availability and dispatch to `BaseRuntime`, `UiTree`, store and tools. Each row describes source, owner, payload kind, handler, effective write policy, eligibility and generation. At most one writer owns each request. On every delivery recheck the same row and generation used to arm the controller.

Capture one immutable `AuthoredEvent` with payload, origin, owner, seat, surface and transaction. `on close(request) => emit save(request.key)` binds `request` only in the handler. A payload binder requires a value-bearing event. Omitting a binder explicitly ignores its payload. Check the emitted action's exact arity, type, codec and nullability. A sole emission through a nullable action reference is unavailable while null.

1. Snapshot accepted state and live routes. Evaluate operations in source order, reading earlier staged UI-local writes. `set` requires a local writable target. `emit write_intent(target, value)` requires a host write route and produces a proposal. Disallow reading a base host path after proposing a write to it in this invocation, including via aliases.
2. Check all budgets, privacy, authorizations, confirmations, types and generations before any effect. Unhandled fault or stale route discards all staged effects.
3. Publish local writes then enqueue ordered intents under one `TransactionId`. Host acceptance determines model state and Undo. Drive any acceptance-dependent close or navigation from that accepted state.

Write targets are mutable local/extern declarations, explicit provider/parameter routes, constant verified vector channels or keyed `RowScope` fields. Ordinal list indices cannot identify writable business rows. Stamp writes with base path, channel, owner, complete typed key chain, binding and occupancy generations. Merge a channel into the latest parent on commit/cancel. `Begin`, `Live`, `Commit`, `Cancel` carry source, reason, seat, surface and transaction. One lease per eligible target/channel, first begin wins. Preserve drafts on a matching live rejection. Ignore stale receipts, duplicate acknowledgments and results older than the last accepted revision. Stable multi-target transactions pin the starting target set.

`ActionWirePayload` distinguishes `NoPayload` from `Payload(Null)` and `Payload(value)`. The closed JSON outer object contains exactly `action` (the exact host ID) and `payload`. These are distinct valid envelopes under their respective declarations:

```json
{"action":"hud.pause","payload":"absent"}
```

```json
{"action":"editor.note","payload":{"value":null}}
```

```json
{"action":"hud.cast","payload":{"value":{"$u64":"18446744073709551615"}}}
```

An absent payload member, bare `payload:null`, unknown or duplicate member, extra argument or conflicting alias signature fails before delivery. `u64` accepts exactly the single-member object `{"$u64":"D"}` where D is `0` or `[1-9][0-9]*` in the unsigned 64-bit range. Reject JSON number, sign, padding, leading zero, exponent and overflow. Reserve `$u64` throughout dynamic objects. Keep unsigned values unsigned in keys, storage, reflection, generated Rust and dynamic dispatch. Other wire primitives are JSON null, Boolean, string or schema-checked finite number. Decode signed integral JSON lexemes exactly against `Int` bounds without a floating intermediate. Lists and records recursively validate shape and bounds. A pinned codec supplies any other boundary representation.

### 4.6 Portal, input, Presence and privacy

| Portal domain | Authority |
|---|---|
| Presenting surface and paint parent | Coordinate mapping, DPI, safe area, clip, compositing and placement. `@portal(to: &host)` targets the registered local host in `LayerStack::by_surface`, retaining its local panel transform, perspective, clip and admitted modal extent. |
| Lexical owner and slot caller | Parameter, let, output, provider and reference resolution. Projection carries the caller's scope and declared slot exports. |
| Logical opener and layer chain | Opening generation, command snapshot, dismissal, protected descendants, capture retirement and eligible focus return. Reject cycles. |
| Theme origin and overrides | Inherit the valid opener's theme, then apply explicit namespace, palette, contrast and density choices. Without a required opener use declaration scope. Slotted content retains caller theme. |

Validate both opener and presentation host with their generation stamps. A missing required opener or host prevents opening or retires the active layer. No search by name in another surface. A presentation transfer rebinds geometry, invalidates obsolete hit, capture and focus receipts and resolves fresh input projections. Only an explicit host handoff can retain authorized focus/IME. `command-context` contributes `Missing` (inherit), `Value(Null)` (resolved nullable value), `Value(v)` or `Mask` (stop, including host inheritance). Modal dismissal has no closing effects until accepted. Revalidate command availability, captured target, focus, domain, mask, host grant and opening generation before dispatch, including post-close eligibility.

`$(env.*)` belongs to `(tree, presenting_surface)`. `$(input.device)`, `$(input.glyph-family)`, `$(input.engaged)` and named role reads such as `$(input.hud.device)` resolve from an injected `(tree, surface_generation, seat_generation)` snapshot, outside shared `DataStore`. A live tuple starts with its injected initial profile. A missing required seat binding fails admission. Rebinding roles or transferring surfaces invalidates only affected subscriptions and receipts. Press ownership persists through release/cancel. IME owns its composition keys before shortcuts. Keymaps capture the first stroke's route. A disabled match consumes the gesture. Hover lookup leaves focus in place. A prefix that is also a complete shortcut waits one second of injected time.

**Two-Phase Commit.** One input revision produces at most one publication epoch.

1. **Phase A, preflight.** Snapshot store, tree, seats, adapters, host resources and grants. Stage pure DAG updates, Presence inputs by descriptor phase, structure, business keys, winners, route changes, endpoint maps, controller preparations and resource reservations. Preparations operate on snapshots and return infallible commit plans. Apply the local presentation-fault policy before validating the candidate. A stale snapshot, invalid key, missing permission or failed controller preparation discards the entire transaction. No live mutation, store notification, action, capture release or host callback can escape.
2. **Phase B, single commit point.** Under one publication guard, park/retire old owners, freeze the previous display and leases subject to privacy revocation, revoke input, capture, commands, semantics, modal and active-descendant eligibility. Apply staged values and controller plans, settle layout, placement and focus, then publish tree, store, routes and epoch together. Deliver notifications and effects only after publication. A close and payload clear in one revision paints the previous content during finite exit. `display: "none"` does not issue a Presence request. Reopening samples the current pose and invalidates old transition/restore receipts. Forced retirement frees all logical descendant leases.

`Secret` taints both data and logical ownership. Propagate through reads, lets, outputs, fields, length, format/interpolation, conditions and selected branches, controller projections, token aliases, row channels, slot and Portal ownership, layout, text measurement, hit geometry and cues. A public validity bit, `data-filled` or shape derived from a secret draft is Secret. No source declassification. A trusted host can explicitly authorize a separately declared public projection. A visually masked field still requires path privacy. A trusted host may read a secret draft following an opaque submit. Ordinary action payloads cannot export it.

All public observers use one redaction gate for semantics, clipboard, relations, automation, traces, action/cue observations, DevTools, snapshots and pixels. Prepare a safe view from `(epoch, privacy_generation)` including exits, cache, textures, backdrops, material and offscreen inputs. Immediately before issuing bytes, geometry, `element_token` or `capture_id`, recheck both stamps. On change discard the result. If a safe view cannot be built, return `PixelsUnavailable(Privacy)`. CPU and GPU export consume only that redacted draw input. Tightening privacy revokes existing leases and observation tokens. Snapshots exclude secret, computed, projected and pooled-row values.

### 4.7 Windowed collections and inspectors

An eager keyed `for` validates every key in its input before publishing. Expose `index` for presentation only. A virtual adapter supplies a revision, global dimensions/count, size model, windowed row/cell snapshots, and a lazy `VirtualKeyOracle` for index-to-key and key-to-index lookup. Validate global uniqueness at provider ingestion or incremental provider mutation. Mount checks only visible, sticky, pinned and overscan bands, plus explicitly requested lookups. Require one consistent revision for every query. A provider lacking this contract cannot claim windowed admission. Per-window work and scratch are O(W) in admitted occupants, independent of total dataset size. No full-list hash in a flush.

For a grid, row and column business keys form the ordered cell key. Never identify a cell by linearized display index. Budget both axes and their checked product. Prioritize visible, sticky and pinned work before overscan. If mandatory work exceeds capacity, fail preflight. Variable extents use estimates plus visible measurements, preserving a reading anchor `(key, within_item_offset)` or the next surviving neighbor then previous. Reveal by key and apply focus only after layout if owner, request, seat, surface and occupant still match.

Fixed pools require fixed topology. Bounded pools admit inner `@bounded` loops and reset-contracted `CONTROL_TAGS`. A writable `RowScope` names a verified adapter field/channel and stable key, with occupancy and source generations. Same-key data refresh preserves eligible drafts. On rebind or park revoke input, editor, focus, semantics, actions and pending receipts, cancel IME and reset local/controller state before reuse. An editor pin protects against ordinary eviction only. `A -> B -> A` never revives the first generation. Deferred drops recheck both ends. When a table has multiple row sources, priority is explicitly supplied row slot (including empty), non-null row list (including `[]`), then the window adapter. Switch owners transactionally even if keys compare equal.

`Consensus<T>` has exactly `Same(T)`, `SameNull`, `Mixed`, `Unavailable(String)`. `Same` requires a non-null payload. Keep driven status, edit eligibility and read-only reason independent of consensus. A reflected inspector declares model, rows, typed channel projections and edit-request ports through `reflection_inspector`'s descriptor. Each row owns `row.channels` ordered by its field schema. Read channel consensus or route directly there. No private store-path lookup or scan of other rows. Edits settle against stable host targets and latest accepted channel values.

### 4.8 Closed descriptor and engine manifest

`TagDescriptor` is a data-only registration. The built-in property schema, `CONTROL_TAGS` and each `CustomTagSpec` use the same validator. A tool can check without loading behavior. A preview reports a missing behavior as inert with limited coverage. Mount requires each active behavior, matching generation and descriptor digest before publication. Importing source or descriptors never registers executable code.

The tables specify **all** JSON members. `?` after a member name permits omission, `A[]` means JSON array, `A|null` explicitly admits JSON null, quoted words are exact strings. `str` is a nonempty Unicode scalar string, `id` a case-sensitive registry identifier, `type` a canonical linked type spelling, `u32` an integral JSON number in `[0,4294967295]`, `bool` a JSON Boolean, `digest` a lowercase 64-hex-character SHA-256 digest. `wire` is a checked Section 4.5 value. Keys in these JSON objects use the spellings shown (including underscores). Empty required arrays are explicit. A missing optional flag is false, an omitted optional set is empty, an omitted optional reference is absent. No additional members in any record.

| Envelope record | Members |
|---|---|
| `TagDescriptor` identity | `schema: 1`, `package: id`, `key: id`, `contract: u32`, `behavior: id`, `capabilities: id[]` |
| `TagDescriptor` authoring (same object) | `properties: Property[]`, `positional: id or null`, `forward_groups: Group[]`, `variants: Variant[]`, `slots: Slot[]`, `ports: Port[]`, `parts: Part[]`, `events: Event[]`, `outputs: Output[]`, `focus: Focus`, `active_descendant: id or null`, `public_parts: PublicPart[]` |
| `TagDescriptor` resources (same object) | `adapters: Adapter[]`, `reset_contract: Reset or null`, `material_uniforms: Uniform[]`, `types: TypeSpec[]`, `assets: AssetSpec[]`, `directives: DirectiveSpec[]` |

| Record | Members and closed alternatives |
|---|---|
| `Property` | `key: id`, `type: type`, `nullable: bool`, `modes: Mode[]`, `effects: Effect[]`, `forward: bool`, `port?: id`, `aliases?: id[]`, `codec?: id`, `required?: bool`, `default?: wire`. Mode is `fixed`, `read` or `write`. Effect is `layout`, `paint`, `hit`, `a11y`, `control`, `identity`, `match` or `privacy`. |
| `Group` | `id: id`, `properties: id[]`. Lists canonical effective property IDs. Group names in source `Props<...>` use their registered type spelling. |
| `Variant` | `id: id`, `kind: "enum" or "tagged"`, `cases: VariantCase[]`, `tag_field?: id`. `VariantCase` has `name: id`, `payload?: type`. Enum cases are payloadless. Tagged records require a discriminant field and disjoint case schemas. |
| `Slot` | `id: id`, `mode: "fragment" or "anchor" or "relay"`, `exports: SlotExport[]`, `required: bool`, `part?: id`. `SlotExport` has `name: id`, `type: type`, `nullable: bool`. Scoped means a slot has typed exports. |
| `Port` | `id: id`, `property: id`, `default?: id`, `request?: id`, `phase: "presence" or "payload"`, `commit: Commit[]`. `Commit` is `change`, `blur` or `enter`. Order defines default first. A writable port requires a nonempty unique commit list and a matching request. |
| `Part` | `id: id`, `role: "primary" or "decorator"`, `placement: "root" or "child" or "descendant"`, `min: u32`, `max?: u32`, `key?: id`, `pair?: id`, `routes?: id[]`. Omitted maximum is bounded by the profile. For a decorator, empty routes means observe only. |
| `Event` | `key: id`, `owner: id`, `payload: PayloadSpec`. `PayloadSpec` is exactly `{kind:"none"}` or `{kind:"value",type:type,nullable:bool,codec?:id}`. |
| `Output` | `key: id`, `source: id`, `owner: "controller" or "core"`, `type: type`, `visibility: "public" or "secret"`, `use: "paint" or "presence-bit" or "attribute" or "semantics" or "input" or "layout"`. Effective taint can exceed declared visibility. |
| `Focus` | `owner: id`, `parked_input: bool`. A keepalive cannot grant interaction eligibility to a retired occupant. |
| `PublicPart` | `key: id`, `part: id`, `cardinality: "one" or "optional"`, `style_groups: id[]`. Public style membership and private control attachment are separate. |
| `Adapter` | `id: id`, `viewport: id`, `topology: "fixed" or "bounded"`, `dimensions: 1 or 2`, `capacity: u32`, `reset: id`, `lease: id`, `row_type: type`, `writable_fields: id[]`. Reset and lease IDs resolve to pinned protocols. |
| `Reset` | `id: id`, `revoke: id[]`, `restore: id[]`. Registry protocols enumerate owned resources and state fields. Require proof of complete revocation/restoration for every recyclable control or host child. Null bars recycling a stateful owner. |
| `Uniform` | `name: id`, `type: "float" or "vec2" or "vec3" or "vec4"`, `offset: u32`, `required: bool`, `default?: wire`. Name is a semantic source `V`. Offset is host reflection metadata only. |
| `TypeSpec`, `FieldSpec` | `TypeSpec` has `id: id`, `codec: id`, `fields: FieldSpec[]`. `FieldSpec` has `key: id`, `type: type`, `nullable: bool`, `required: bool`, `writable: bool`. |
| `AssetSpec`, `DirectiveSpec` | `AssetSpec` has `id: id`, `codec: id`, `capabilities: id[]`. `DirectiveSpec` has `key: id`, `payload: id`, `owners: id[]`, `capabilities: id[]`, `dependencies: id[]`. Payload ID selects the shared typed reader. |
| `EngineSchemaManifest` | `descriptor_schema: 1`, `engine_contract: u32`, `tags: TagPin[]`, `general_properties: digest`, `intrinsics: digest`, `codecs: digest`, `directives: digest`, `effects: digest`, `capabilities: digest`, `reflection: digest`. Each digest pins a JCS registry snapshot including its types and semantics IDs. |
| `TagPin` | `package: id`, `key: id`, `contract: u32`, `descriptor: digest`. Exactly one per stable package/tag pair, ordered by package then key. |

Construct the **effective property table** by merging shared `GENERAL_PROPS` and tag-local property definitions before resolving aliases, position, ports or grants. Reject conflicting definitions, normalized alias collisions, unknown types/codecs, unknown effects or undeclared fields. A group may include only forwardable properties with effects within the grant. Never skip validation because a selector mentions the spelling or because a tag handles haptics. Validate backreferences in both directions, request payload and port types, default property suitability, placement bounds, reciprocal key pairing, ownership of output/focus/active-descendant, slot exports, endpoint cardinality, adapter limits and reset coverage. `root` is the retained control root. Other owner references must resolve to admitted parts. Validate descriptor defaults against nullability and codecs. A presentation slot must have a valid initial display value, including the schema's absent-property value where admitted. The positional property must exist, accept one input and have no duplicate mapping. Descriptor-owned lowering includes `hold-duration: Duration`, `cancel-threshold: Length`, `delay: Duration` and the native `text`/`icon` shorthands. Reject unresolved relative lengths where a control requires logical pixels.

Reject duplicate JSON members, unknown fields, unknown enum values and missing capabilities before canonicalization. Set arrays (capabilities, modes, aliases, effects, group properties, routes, style groups, reset sets, owners, dependencies and writable fields) must be unique and ordered by ascending UTF-16 code units. Preserve all other array orders, including commit priority, subject to specified sort requirements. RFC 8785 JCS serializes recursively sorted object keys, canonical strings and numbers as UTF-8 without normalization. Hash **exactly those bytes** with SHA-256 and store the digest outside the hashed object. Apply the same rule to the manifest. A lock pins both manifest and descriptor digests. Require cross-process equality across CLI, LSP, bindgen, runtime and patching.

At this digest boundary every JSON numeric default must round-trip through JCS without changing its typed value. Reject a lossy integer default before hashing. The tagged decimal `u64` representation preserves the full unsigned range under JCS. A decoder must never round a descriptor default into a different valid registration.

`@material(mat, params: { intensity: gain })` maps semantic fields through `material_uniforms`. Validate field existence, type, default/requiredness, natural alignment (4, 8, 16, 16 bytes respectively), nonoverlap and end within the 64-byte payload. A `vec3` occupies three 4-byte components. Retain the static layout in pending mode. The `registered-material-id` codec maps reserved zero to Pending, acquiring no custom lease. Ready requires live registration, matching generation and layout digest. Reject unknown or stale nonzero IDs before publish. Commit resource replacement and lease invalidation in one revision. Carry resource direction, owner, transfer, sampler and alpha metadata through the host seam. Reject read/write feedback and unsupported target effects. CPU and GPU consume the same draw commands, with declared host capabilities for custom draws.

### 4.9 Hot-Reload Survivor Map

`&handle` is a lexical `NodeRef`, output/style target and potential correspondence witness. `key:` is a public lookup key and explicit retained identity. They can coexist and never overwrite each other. `@anchor` is solely a physical source-edit coordinate. It confers no retained identity or write access. Scope handle uniqueness to simultaneously live sites within one template instance and business-key chain. Reject duplicate public keys in their lookup domain. Bind automation to scoped test ID, epoch, tree, seat/surface where relevant and occupant. A reused `NodeId`, display index or source byte offset proves nothing.

Derive branch/site keys from normalized structural facts under the nearest proved owner. Use `slot:<name>` and projection occurrence, `if` site plus `then`/`else` side, `match` site plus typed pattern value (including the matched member of an OR arm), and `for` site plus source/adapter identity and complete typed row/cell key chain. Reordering match arms preserves corresponding values. Match sites by kind and unique normalized scrutinee/source or peer context under that owner, independent of byte offsets and unrelated sibling ordinals. Use an explicit `@key("id")` for genuinely ambiguous same-owner sites that require stable continuity. Reject duplicate explicit site IDs. When ambiguity remains, report loss of proof, never guess from equal pixels or equal source hashes.

Build a partial one-to-one correspondence from the mount through call, projection, branch, owner and keyed-row boundaries. Within a proved container, match unique explicit keys first, then scoped handles and structural keys, then unambiguous unchanged anonymous positions. An explicit key change or contradictory evidence prevents a match. A `ContainerShift` from an unnamed sibling insertion invalidates only unproved anonymous positions. Independently identifiable descendants with the same proved logical owner survive even across shifts in anonymous grouping positions. An `OwnerBoundaryReset` (different template instance, projection owner, adapter owner, business-key chain, primary control or unproved ownership hop) cuts correspondence for everything under it. A named descendant cannot claim a session from another owner. A style-only edit uses `apply_styles` in place. Recheck changed effective routes without reconstructing the subtree.

| Resource | `Preserve` requirement | `Reset(reason)` or `Remove` |
|---|---|---|
| Local state, scroll, retained identity | Corresponding owner/tag, local type and scroll model. Refresh pristine defaults, retain explicitly edited state even if equal to old default. | Reinitialize or release mount-local paths, subscriptions and scroll anchors. |
| Draft, controller session and lease | Same port/editor schema, target/channel, policy, occupant and binding generation. | Cancel lease, reset draft/controller, revoke pending receipts. |
| IME | Same eligible editor, seat and surface generation or authorized transfer receipt. | Cancel composition and reject stale completion. |
| Focus and active descendant | Same eligible owner and target generation in the same live scope. | Revoke, clear projections and resolve a new target after layout. |
| Pointer capture and deferred gestures | Same press owner, pointer/button, surface and gesture generation. | Cancel and invalidate hit, gesture and drop receipts. |
| `host_slot` children | Same retained attachment, contract and live host lease. | Detach and retire children. A replacement needs a fresh grant. |
| Presence, cues and render resources | Same opening/transition identity, target, authorized resource generation and privacy stamp. | Revoke stale completions, captures and leases. A reopening gets a new epoch. |

Emit `PatchImpactReport` with one `Preserve | Reset(Reason) | Remove` decision for each prior affected node, the evidence/site, reason and resource outcomes; list newly entering nodes separately. Different session outcomes can coexist on a surviving node. Report a session reset when an edit invalidates a live resource even if tree storage survives. Preview and apply use the same decision procedure. Failed reload preserves the complete previous publication.

### 4.10 Admission, binary loading and tooling

Restricted mounts require dot-segment read/write/action grants, normalized slash-segment asset grants, scheme capability and explicit tag, attachment, adapter and material authority. Per-profile CPU bounds cover source bytes, nesting, expanded nodes, loop visits, bindings, computed vertices, expression work, string bytes, event ops, patch ops, style rules and keyframes. Charge actual expansion, list scans, shaping and dependency fan-out. Limit rejections name the exhausted dimension. A structural arithmetic fault is a distinct diagnostic.

`GpuAdmissionLimits` is a required finite policy for restricted content. All count ceilings are inclusive unsigned integers. Multiplication and addition are checked before allocation. Counts include imported themes, generated candidates, active projections, exiting samples and host-admitted attachments attributable to this mount. Apply aggregate surface/device quotas as well as per-mount quotas.

| Field | Accounting unit |
|---|---|
| `max_isolated_layers` | Simultaneously live isolated layer surfaces, including implicit isolation induced by blending, filters or group opacity. |
| `max_nesting_depth` | Maximum active isolated/compositing layer stack depth. |
| `max_backdrop_blurs` | Concurrent backdrop capture/filter requests. |
| `max_blur_radius` | Finite nonnegative maximum effective physical-pixel radius per blur after scaling. |
| `max_clip_paths` | Simultaneous nonrectangular path clips including inherited active clips. |
| `max_offscreen_megapixels` | Aggregate concurrently reserved physical target samples divided by 1,000,000, including retained, multisampled, temporary and ping-pong targets. Compare integer sample count to the ceiling times 1,000,000 before reservation. |
| `max_rules_per_bucket`, `max_selector_list`, `max_predicates_per_rule` | Candidates per cascade index bucket, selector alternatives per list, and total predicate tests per rule including nested and function arguments. |
| `max_attribute_owners`, `max_visual_subscribers` | Contributors per local attribute and outgoing subscribers per visual source. |

Check static maxima during linking and dynamic reservations in Phase A, including physical extent changes. Zero forbids the resource. Unproved or excessive demands fail admission before allocating or publishing. Reuse scratch bitsets, vectors and layer targets after warmup. An unchanged isolated-layer frame allocates nothing. Retained hot paths must neither clone unchanged subtrees nor run a whole-tree validation scan.

#### Four-layer revision matrix

| Layer | Identity and handoff | Mismatch behavior |
|---|---|---|
| `@fret(N)` | Strict source reader for `N` produces a typed-source candidate, with original spans for tools. | Unknown revision gets TokenTree indexing only. |
| `EngineSchemaManifest` | Link using pinned effective descriptors, type/codec/intrinsic tables, capabilities, catalogs and reflection. Record the manifest and individual descriptor digests plus external pins. | Missing capability or digest mismatch rejects link/admission. |
| `CompiledIr` | Span-free, grammar-revision-erased data with explicit IR schema ID, typed indices, checked DAGs, route and budget tables. Optional separate `DebugMap` maps IR sites to physical source revisions. | Unknown IR schema, invalid indices, cyclic graphs or failed limits reject before use. Debug data grants no runtime authority. |
| `.fretb` | Offline container identifies container format, IR schema, section bounds, content digest, engine manifest and required descriptor digests. A shipping loader validates bounds, lengths, disjoint sections, digests, capabilities, resource budgets and active behavior registrations, then mounts the validated IR with zero source parsing and zero `fret-syntax` dependency. | Unsupported format or stale/corrupt/inadmissible data leaves the live mount untouched. Never select source syntax from binary or engine ID. |

#### Source and edit contracts

`fret-syntax` reconstructs `lossless_print()` from ordered CST leaves, including malformed ranges and BOM. Synthetic tokens print no bytes. Recovery consumes input or exits a delimiter frame, bounded by the profile. An unclosed interpolation, raw string or comment may own the suffix to EOF. Incremental lexing restarts at a known mode/stack checkpoint, reuses only a suffix with equal tokens and exit state, and widens to a full parse if needed. Cold and incremental CST, diagnostics, exports and HIR must agree. Runtime retains neither CST nor old source revisions.

`fret-tooling` pins source bytes, dependencies, manifests, profiles and catalog revisions. `fret-lsp` maps stable diagnostic codes and primary/related byte spans to the requested document version. Completion may use a recovering index. Rename, format edits, patch, publication and bindgen require the relevant strict proofs. Format preserves import, child, rule and handler order, comments, query/selector adjacency, hard ends and unknown balanced bytes. Test idempotence and return sorted nonoverlapping, revision-checked edits.

`PatchOp` addresses physical URI, declaration, lexical site and syntactic role, optionally a unique `@anchor`. Pin exact baseline bytes, ordered projections, lock entries and the requested operations. Require old-value/absence expectations. Reject overlapping or ambiguous edits, shared-definition/call-site confusion and stale baselines. Recompile all affected projections and report effective winner, wire, privacy and session changes. Recheck baseline and writable targets before a journaled atomic publication. Roll back only staged bytes still equal to the journal's after-image. Preview cannot publish. Three-way package updates require original projected base bytes.

`fret-bindgen` emits nominal Rust enums, structs, typed paths, `Option<T>`, lossless `u64`, schema-proved codecs and payload-bearing action variants (`Pause`, `CastSkill(u64)`, `SetNote(Option<Arc<str>>)` for the corresponding declarations). Validate Rust edition names and normalized collisions, host aliases and vector-channel vs flat-key identity. Emit manifest entries for types, paths, template contracts, slots, public parts, assets and locked dependencies. A dynamic host decoder checks the same envelope as generated bindings. Presentation-only changes with identical generated bytes preserve the generated file.

## 5. Worked examples

Each block is a separate module. The declared package interfaces and injected fixture inputs are part of each example. Compile against their pinned descriptors and catalogs.

### 5.1 App button and decorator stack

The button skin receives one primary press route. Its `base_button` descriptor admits typed `variant` and `size` attribute facts, the root layout grant and a text child. The skin owns the public caption endpoint. The application supplies only the label, size, root width and activation route.

```fret
@fret(1)
export enum ButtonVariant { solid, secondary, ghost }
export enum ButtonSize { sm, md, lg }

style (.app-button) {
    padding-inline: 12px
    [size=sm] { padding-inline: 6px }
    [variant=secondary] { bg: #394553 }
    :hover:not(:disabled) { color: #fff }
}

export template Button {
    param label: String = "Apply"
    param variant: ButtonVariant = solid
    param size: ButtonSize = md
    event activate()
    forward root: Props<Layout, Paint, A11y>

    base_button &control ...root {
        class: "app-button"
        variant: variant
        size: size
        on press => emit self::activate()
        text(label) export @part(caption)
    }
}
```

The following entry imports that module as `app`. The pinned overlay package exports two observers, `Tooltip` and `HoverCard`, and a `Popover` with an inout `open` port and an exclusive `context` route.

```fret
@fret(1)
import "button.fret" as app
import "overlays.fret" as overlay
action save() = "editor.save"

export template SaveTools {
    state options_open: Bool = false
    box {
        display: "contents"
        app::Button &save_button(label: "Save", variant: secondary, size: sm) {
            root { width: "auto"; flex-grow: 1 }
            on activate => emit save()
            style (::part(caption)) { color: #fff }
        }
        overlay::Tooltip(message: "Save changes") @attach-to(&save_button)
        overlay::HoverCard(title: "Pending edits") @attach-to(&save_button)
        overlay::Popover(title: "Options", open <=> options_open) @attach-to(&save_button, route: context)
    }
}
```

A press yields one `editor.save` action without a payload. Opening the context popover cannot trigger a second save. Adding another context opener on the same target must fail.

### 5.2 Studio menu, split panes and reflected channels

The Studio package exports `MenuItem`, `MenuBar(menus: List<MenuItem>)` with `event select(RowKey)`, and `SplitPanel` with an inout ratio and `first`/`second` slots. The registered `reflection_inspector` reads `model: InspectorModel` and exposes read-only `rows: List<InspectorRow>`. Each row has a stable ID, label and embedded channels. Each channel has a stable ID, label and `Consensus<Number>`. The descriptor grants the `sections` part on the view container. This inspector presents numeric channels without acquiring an edit lease.

```fret
@fret(1)
import "@fret-ui/studio/index.fret" as studio
extern readonly menus: List<studio::MenuItem> = "editor.menus"
extern readonly selection: InspectorModel = "editor.selection"
action choose(RowKey) = "editor.choose"

export template WorkbenchInspector {
    param model: InspectorModel
    reflection_inspector &inspector {
        model: model
        box @part(sections) {
            for row in (&inspector.rows) key (row.id) {
                box {
                    text(row.label)
                    for channel in (row.channels) key (channel.id) @bounded(max: 4) {
                        box {
                            let reading: Consensus<Number> = channel.value
                            text(channel.label)
                            text(match (reading) {
                                Same(n) => f"{n:.2}",
                                SameNull => "Unset",
                                Mixed => "Mixed",
                                Unavailable(reason) => reason,
                            })
                        }
                    }
                }
            }
        }
    }
}

export template Workbench {
    state split: Number = 0.35
    box {
        studio::MenuBar(menus: menus) {
            on select(item) => emit choose(item)
        }
        studio::SplitPanel(ratio <=> split) {
            slot first { text("Scene") }
            slot second { WorkbenchInspector(model: selection) }
        }
    }
}
```

Moving the divider commits a local ratio. Choosing a menu entry emits its typed key. Reordering fields preserves the matching row/channel identities. A mixed value, an explicit null and an unavailable reason have distinct displays.

### 5.3 Game HUD, local Portal and input prompt

The host binds role `hud` to the presenting seat, supplies a finite phase and an HDR-capable surface, and registers `phantom.ultimate` with prompt geometry and localized accessible alt. The Fluent message `hud.hold` declares scalar `ability` and inline `key`. Its translation may place either first. `rich_text` maps its positional input to its rich content property. Here the cut-in layer belongs to the HUD's local panel even on a world-space surface.

```fret
@fret(1)
export enum HudPhase { Hidden, Intro, CutIn }
extern readonly phase: HudPhase = "hud.phase"
action ultimate() = "phantom.ultimate"

keyframes plate_in {
    from { opacity: 0 }
    to { opacity: 1 }
}

export template PhantomHud {
    choreography hud_flow(phase) {
        from Hidden -> Intro {
            &status { play "plate_in" duration: 220ms curve: "ease-out" at 0ms }
        }
        from * -> CutIn {
            handoff: overlap(40ms)
            cue("phantom/cutin", haptic: "heavy") at 0ms
            &cutin { play "plate_in" duration: 160ms curve: "ease-out" at 40ms }
        }
    }

    box &panel @input-seat(hud) @portal-host(space: local, clip: panel, modal: local) {
        text &status("Ready") { color: oklch(0.8, 0.15, 55deg) }
        hold_button &charge {
            hold-duration: 700ms
            on press => emit ultimate()
            rich_text(t("hud.hold",
                args: { ability: "Rift" },
                inline: { key: input_prompt(ultimate, seat: hud) },
            )) @part(trigger) { key: "ultimate-trigger" }
        }
        if (phase == HudPhase::CutIn) {
            box &cutin @portal(to: &panel) {
                bg: linear_rgba($(env.hdr-headroom), 0.12, 0.04, 1)
                text("Rift open")
            }
        }
    }
}
```

Holding through the threshold emits one no-payload action. The prompt follows this seat's glyph family, accessible text follows translation order and the cut-in marker fires once per transition epoch. In reduced motion the cut-in reaches its destination without replaying intermediate cues.

## 6. Conformance and implementation gates

Use physical `registries/`, `registries/stories/` and `examples/` sources as the primary integration corpus. Pin ordered asset, descriptor, behavior, catalog, reflection and policy inputs. Check embedded production byte parity and keep story-only dependencies out of install and bindgen. Worked examples and synthetic negatives supplement the real corpus. Compare observable actions, focus, receipts, semantics, paint order and retained correspondence through normal entry points.

| Gate | Required discriminating cases |
|---|---|
| Syntax and recovery | BOM, CRLF, illegal controls in every mode, large unknown revision, `Pipe` vs `Or`, nested generics, OR patterns, string unions, exponent units, bounded kebab keys, ternary precision 0/18/19, unclosed groups and repeated headers. Rebuild bytes from CST leaves. Compare cold and incremental edits including emoji and invalid UTF-16 edit boundaries. |
| Predictive dispatch | Exercise every decision in Section 3.4 with a distinct successful successor and malformed successor. Include `root:`, `root {}`, `ui::root {}`, a native node with a root block, each export context, `:not(` vs a state, named binding vs positional expression, keyword properties, every edge/track head and a qualified tag unknown to the parser. Require identical trees with empty and populated registries. |
| Linking and schema | Reject unknown types, heterogeneous `List<Int>`, `Empty(typo: 9)`, undeclared attrs/haptics, alias collisions and private endpoints. Check every built-in's effective groups, actual position, and custom `timeline::Scrubber` resolution. Permute named directive fields. Verify JCS digests, binary rejection at each layer and generated Rust compilation. |
| Composition and cascade | Compare nested predicate winners against flat equivalents and assert linear storage in authored predicates. Exercise all four layers, bare/default layer, library export prohibition, closed root grants, optional/forwarded parts under all three selector heads, explicit empty slot, scoped relay, decorator conflicts, static contents and deletion of a style without changing property validity. |
| Settlement | Distinguish omitted, provided null and connected null with a local alternate. Replay `hold_button` arming, payload binder scope, strict routes, one-way control and modal close+clear+reverse. Compare no payload, explicit null, full unsigned range and invalid envelopes. Race late receipts with route replacement. |
| Fault isolation and privacy | Pair dynamic zero division on a meter with unrelated valid modal open: modal commits and meter retains its value. Pair close with duplicate keys: nothing publishes. Test inverted clamp, overflow, skipped operands, rejected event batch and denied permission. Race privacy changes with a redacted capture and check secret-derived geometry, validity, cue and text exports. |
| Ownership and survival | Insert an unnamed sibling before a focused named editor during IME and compare report with actual retained session. Move the same editor to a different owner and require reset. Reorder match arms, rename a handle with stable `key:`, change only `@anchor`, restyle in place, recycle `A -> B -> A`, transfer a Portal and rebind one seat in two trees sharing a store. |
| Windows and presentation | Double off-window rows at fixed W and verify no additional row reads/hashes or mounts. Exercise 2D swaps, clipped capacity, reset-contracted editors, `row.channels`, mixed consensus and held-lease revocation. Verify local Portal geometry, HDR gradients, pending/ready reflected material, accessible prompt alt, locale rollback and reduced motion. |
| Cost and parity | Record candidate visits, subscribers, allocations, retained bytes, uploads and GPU reservations. Test each ceiling at and above its limit. Warmed no-op and incremental flushes including controller sync allocate zero. Warmed unchanged frames upload zero instance/atlas bytes. Measure isolated layers on a real adapter, compare CPU/GPU extraction, inspect rendered output and verify bounded WASM loading. |

For 10,000 authored nodes the 64-bit retained tree ceilings are 8,350,000 bytes before layout and 8,600,000 after layout. Apply the same ceilings after compiling, mounting and dropping all editor handles. Report retained IR/source separately and check the reactive 24-row mounted heap fixture. Preserve `DrawCmd <= 64 B`, `GpuClip == 112 B`, `QuadInstance <= 64 B`, `GlyphInstance <= 48 B`. Run independent-skin controller checks, incremental accessibility projection and shrinkable stateful replays. Keep real-adapter, host-only and compiler-only coverage distinguishable in results.
