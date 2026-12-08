# The `.fret` language specification

## 1. Lexical envelope and EBNF

This document defines the frozen `@fret(1)` source grammar, its observable behavior, and the data contracts required to check, edit, distribute and mount a document. “Must” is a conformance requirement. A grammar revision selects syntax. A descriptor schema ID selects a wire shape. Package builds have their own identities.

| Owner | Contract |
|---|---|
| `fret-syntax` | Validate UTF-8, select the grammar, build a lossless concrete syntax tree (CST), recover and index. Parsing needs only bytes and resource limits. |
| `fret-data` | Link injected source, descriptor, reflection and catalog snapshots into one typed graph. Check authority, effects and costs before lowering to revision-erased `CompiledIr`. Reconcile the retained tree and store in place. |
| `fret-base` | `CONTROL_TAGS`, custom registrations and `BaseRuntime` supply headless interaction, typed ports, requests and read-only projections. A skin supplies structure, wiring and presentation. |
| `fret-core` and renderers | Settle input, Presence, incremental layout, text and semantics on one retained SoA `UiTree`. Extract one `DrawList` ABI for CPU and GPU. The caller owns the pass, resources, platform services, model, accepted edits and Undo. |
| `fret-tooling`, `fret-lsp`, `fret-bindgen` | Consume the same linked graph, effective property tables and diagnostics as mount. A tag's capitalization, a selector, a preview or generated Rust cannot introduce an authoring permission. |

Time, preferences, seats, assets, authorization and receipts are injected. A document cannot acquire ambient clocks, files, windows or native adapters. The permanent exclusions are tree combinators and `:has()`, embedded script VMs, closures, mutable globals, recursion, arbitrary loops or imperative callbacks, authored controller logic, deep private-node patches, implicit truthiness or evaluating strings as code, per-frame rebuild identity or arbitrary bidirectional graphs, and custom backends or executable shader code in source. The extension seams are data-only tag descriptors, host-registered materials, `host_slot` and `render_slot`. The budgets and runtime ownership model also apply to extensions. [Architecture](architecture.md) | [Core contracts](contracts.md)

### 1.1 Revision envelope

Reject invalid UTF-8 at the first invalid byte. Accept one UTF-8 BOM only at byte zero, preserve its three bytes as trivia and exclude it from header recognition. Skip leading trivia. The first item occupies one logical line and has the contiguous ASCII spelling `@fret(N)` where `N` is an unsigned decimal integer with no leading zero except `0`. Only horizontal trivia and a trailing comment may follow before LF, CRLF or EOF. A comment crossing the line ends the header line. A missing, split, malformed or repeated header is an error. Compare revision digits as strings under the source-byte bound. Never truncate a large revision to a supported number.

Select the parser **before** parsing any items. For an unknown revision the public TokenTree indexer provides byte ranges, delimiter and format trees, trivia, highlighting, diagnostics and lossless saving. It never invokes this grammar. Strict check, compile, format, bindgen, mount-from-source and publish reject that revision. Future grammar readers consume the same frozen token envelope. Invalid bytes cannot be indexed as substituted text.

### 1.2 Frozen lexical envelope

Use maximal munch in the active lexer mode. Every leaf holds its original half-open UTF-8 byte range. Line/UTF-16 positions are checked conversions at editor boundaries. Literal spellings below are case sensitive.

| Class | Recognition |
|---|---|
| `IDENT` | `[A-Za-z_][A-Za-z0-9_]*`. Keywords are spelling tests in context. `V` is a snake_case value identifier `[a-z][a-z0-9]*(?:_[a-z0-9]+)*`, `T` a PascalCase type identifier `[A-Z][A-Za-z0-9]*`, `Id` either. |
| Numeric candidate | From a digit take the maximal `[A-Za-z0-9_.%]` run, also consuming a contiguous sign just after a valid decimal mantissa and exponent marker. A leading sign is separate. Emit raw `NUM_CANDIDATE(span)` without numeric validation. The value reader classifies the entire candidate as `NUM`, `UNIT` or a numeric error. `UINT` is `Digits`. `NUM` is `Digits` with an optional `.` plus `Digits` and an optional `e`/`E`, optional sign and `Digits`. `Digits` is `[0-9](?:_?[0-9])*`. `UNIT` appends exactly one of `px rem vw vh vmin vmax % fr ms s deg rad turn x u64` directly to `NUM`. `50%` is a percentage, `50 % 2` is remainder, `50%2` is invalid. |
| `COLOR` | `#` and exactly 3, 4, 6 or 8 ASCII hex digits, with a name boundary. Reject the whole malformed candidate. RGB(A) is sRGB with linear alpha. |
| `S` | Cooked double-quoted string or raw string. Cooked escapes are `\"`, `\\`, `\n`, `\r`, `\t`, `\u{H}` (one to six hex digits, Unicode scalar). No literal newline. Raw opener is `r` plus zero to sixteen `#` then `"`, closed by `"` and the same hash count. Raw text may span lines and has no escapes. |
| Format mode | `f"` opens. Emit separate text, escape, interpolation-open, interpolation-close, precision-colon, precision and close tokens. Cooked escapes apply. `{{` and `}}` emit literal braces. A lone `}` is invalid. Inside interpolation resume ordinary tokenization with a delimiter stack. |
| Groups and punctuation | `(` `)` `[` `]` `{` `}` `$(` `,` `;` `.` `...` `::` `@` `&`. `$(` is one opener closed by `)`. A lone `$` is invalid. |
| Operators | `<=>?` `<=>` `=>` `->` `:` `=` `?` `??` `\|` `\|\|` `&&` `!` `==` `!=` `<` `<=` `>` `>=` `+` `-` `*` `/` `%`. Single bar is `K::Pipe`, double bar `K::Or`. There is no shift token. Only when a generic argument list expects its closer, split `>=` into `>` and a pending `=` with adjacent original one-byte spans. Thus `param rows: List<List<Int>>=[]` parses and `a>=b` still compares. |
| Trivia and errors | Space, horizontal tab, LF, CRLF, `//` line comments, `///` documentation comments, nested `/* ... */`. Preserve unexpected tokens, trivia, format-mode boundaries and EOF. Synthetic missing tokens have zero width. |

Reject unescaped bidi controls U+061C, U+200E..U+200F, U+202A..U+202E and U+2066..U+2069, zero-width U+200B..U+200D, U+2060 and U+FEFF, and C0/C1 controls (including DEL) everywhere, including comments and raw literals. The initial BOM and permitted whitespace above are the only source exceptions. Embedded LF/CRLF and tabs are permitted only where the lexical mode allows them. A cooked scalar escape is explicit data. Keep offending bytes and exact diagnostic spans in the editor tree. These checks do not strip directional isolates from a translated message.

`Key` is a bounded surface name `[a-z][a-z0-9]*(?:-[a-z0-9]+)*`. Read it only in positions marked `Key`. Consume the initial identifier then each adjacent `-` and segment incrementally. Read adjacent raw sub-spans of `NUM_CANDIDATE` on demand. Resume frozen tokenization at the first unused byte (including a path dot and following identifier). Leaf spans partition the original bytes exactly once. `$(font.size-2xs)`, `$(k-2.foo)` and `$(k-1e-2)` have no numeric diagnostic. Never cross trivia. In expression mode `x-1` and `x - 1` both subtract. `Path` uses decoded static segments, so `font.size-2xs` and `font["size-2xs"]` identify the same path. `space["2xs"]` has a numeric-leading string segment. No computed token paths.

The frozen TokenTree retains the entire `NUM_CANDIDATE` span. The grammatical CST may partition that span into smaller leaves when `Key` consumes a prefix. An incremental `LexerCheckpoint` records a frozen token boundary and its index. It must never point inside the original candidate, including at a boundary introduced by the CST. An edit within such a candidate restarts lexing from a preceding checkpoint and repeats `Key` slicing during parsing.

Value readers accept one underscore strictly between adjacent ASCII digits, including in fractions and exponents. For example, `1_000_000`, `16_384px`, `18_446_744_073_709_551_615u64` and `0.000_5` are valid. Reject consecutive, leading and trailing separators and separators adjacent to the decimal point, exponent marker, sign or unit, as in `1__0`, `1_.0`, `1e_2` and `100_px`. This validation preserves the frozen candidate boundaries. The existing `...` token also serves as record/list spread and pattern rest. `auto`, `const`, `context`, `fn`, `from`, `package` and `type` use contextual `IDENT` tests.

### 1.3 Lines and formatting precision

Physical LF advances source coordinates everywhere. LF or CRLF in trivia, including inside a block comment, produces `HardNL` at item-list depth. A multiline raw string owns its internal line breaks. Preserve the original comment span when exposing newline events, including to a typed directive reader. A leaf ends at `;`, `HardNL`, or just before the enclosing `}` or EOF.

While expecting the right-hand operand or continuation immediately after consuming one of the following tokens, the reader skips `HardNL`, including block-comment newlines:

| Position | Continuation tokens |
|---|---|
| Binary and ternary expressions | `*`, `/`, `%`, `+`, `-`, `<`, `<=`, `>`, `>=`, `==`, `!=`, `&&`, `\|\|`, `??`, `recover`, `?`, and the ternary `:`. |
| Declarations and bindings | `:` before the right-hand type or value (including properties, fields, `provide`, `consume` and value declarations), `<=>`, `<=>?`, and `=` before the right-hand side (including defaults, `set`, `type` and `fn`). |
| Structural, pattern and signature syntax | `\|` in OR patterns, string unions and edge state sets, `=>` before a handler or match arm body, and `->` before a function result type or choreography destination. |

After a complete item the newline ends it, so `let x = a /*` followed by a newline and `*/ let y = b` contains two statements. A leading operator on the next hard line cannot continue a completed expression. An incomplete expression at a remaining hard newline is an error.

Delimited imports, arguments, selectors, type parameters and arguments, parenthesized expressions and match scrutinees, tuple patterns, records, lists, value-match arms, queries and interpolation use soft newlines. A structural `NodeArm` reads its pattern up to `=>` with soft newlines, including before or after `|`. After the arrow's continuation, restore hard lines for attachments and the body. Entering a braced item list restores hard lines. The opening brace belongs on the block head's logical line. A block can end at `}` followed by an optional same-line `;`. Only a just-closed `if` may consume a subsequent `else` across hard newlines. A semicolon closes that opportunity.

Each interpolation frame owns its delimiter stack and pending ternary count. Only at its depth zero does bare `?` increment the count or `:` discharge a pending ternary. `??`, `::`, comments, literals and nested format frames leave it unchanged. After a complete expression, a depth-zero colon with count zero emits `FMT_COLON`. Scan exactly `Trivia* "." DIGIT DIGIT? Trivia* INTERP_CLOSE` in that frame. Use frozen comment lexing even around precision, so `f"{x:.2 /* } */}"` closes after the comment. Emit the dot and ASCII digits as one `FMT_PRECISION` of value 0 through 18, preserving surrounding trivia as separate leaves. Without a precision colon, close immediately after the expression and its trivia. Without precision interpolate a `String` verbatim, or a finite number in locale-independent shortest round-trip decimal (`Int` in exact decimal). With precision format a finite number in fixed-point decimal with exactly that many places, ties to even, independent of locale. `f"{{HP}} {a ? hp : limit:.2}"` is valid. `f"{hp:.19}"` and `f"{hp:{digits}}"` are errors.

### 1.4 Notation and decision procedure

Quoted terminals test spelling. `[]` means optional, `{}` repetition, `|` alternatives. `L(X)` reads a nonempty comma list with an optional trailing comma. `B(X)` reads a braced item list in hard-line mode. `End` terminates a leaf, and `Done` consumes only a same-line semicolon. Each bounded reader consumes a prefix once. Lookahead counts significant tokens, including hard newline at list depth.

The grammar below uses **guarded alternatives**. The dispatch table in Section 2.1 is part of the productions. A rejected guard excludes that alternative's FIRST set. A parser must commit at the indicated decision, without searching for a closing delimiter, consulting symbols or retrying an alternative. A delimiter stack, the current production, and a previously consumed head are parser state, not lookahead.

Special sequences between question marks denote lexical predicates or stateful readers defined here. Parameters in a production head stand for productions at the call site. `L` consumes a trailing comma only before its enclosing closer. `ElseTail` applies the adjacency guard in Section 2.1 before consuming `else`.

```ebnf
Header         = ? revision header in Section 1.1 ? ;
EOF            = ? end of input ? ;
HardNL         = ? trivia newline in hard-line mode ? ;
NL             = {HardNL} ;
End            = ";" | HardNL | ? zero width before list closer or EOF ? ;
Done           = [";"] ;
FieldEnd       = "," | End ;
L(X)           = X {"," X} [","] ;
B(X)           = "{" NL {X NL} "}" ;
Finish(X)      = B(X) Done | End ;
ElseTail(I,E)  = ";" | NL ["else" (I | E)] ;
IDENT          = ? frozen identifier ? ;
V              = IDENT ;
T              = IDENT ;
BindableV      = V ;
LocalBind      = "_" | "_" V | BindableV ;
Id             = V | T ;
Name           = Id {"::" Id} ;
Ref            = "&" BindableV ;
Key            = ? bounded adjacent key reader in Section 1.2 ? ;
Path           = Key {"." Key | "[" S "]"} ;
EventKey       = V ;
DocComment     = ? line trivia beginning with "///" ? ;
NUM_CANDIDATE  = ? frozen digit-led span in Section 1.2 ? ;
NUM            = NUM_CANDIDATE ;
UNIT           = NUM_CANDIDATE ;
UINT           = NUM ;
COLOR          = ? color token ? ;
S              = ? cooked or raw string token ? ;
FMT_OPEN       = ? format opener ? ;
FMT_CLOSE      = ? format closer ? ;
FMT_TEXT       = ? format text ? ;
FMT_ESCAPE     = ? format escape ? ;
INTERP_OPEN    = ? interpolation opener ? ;
INTERP_CLOSE   = ? interpolation closer ? ;
FMT_COLON      = ? precision colon ? ;
FMT_PRECISION  = ? precision span in Section 1.3 ? ;
Pratt          = ? prefix or Primary followed by the operator loop in Section 1.6 ? ;
Leaf           = ? ungrouped non-format token ? ;
FormatTree     = ? balanced format token tree ? ;
```

`V`, `T`, `NUM`, `UNIT` and `UINT` apply the spelling predicates from Section 1.2. `BindableV` excludes `true`, `false`, `null`, `match`, `auto` and `let`. Read `LocalBind` as one `IDENT`. `_` discards a value and `_name` declares a readable local that opts out of unused-binding warnings. A bare `_` cannot be read. Public binders and handles use `BindableV`, and field-name positions can use `V` even for `auto:` and `let:`. Consecutive `DocComment` lines attach as metadata under Section 4.4.

### 1.5 Declarations, composition and motion

```ebnf
Module       = Header NL { Top NL } EOF ;
Top          = Import | ExportDecl | Decl | Layer | Extern | Action | State | Computed
             | ConstDecl | ContextDecl | FnDecl | PureAlias | Keymap | Directive ;
Visibility   = "export" ["(" "package" ")"] ;
ExportDecl   = Visibility (Decl | Import | ConstDecl | ContextDecl | FnDecl) ;
Decl         = Enum | Struct | TypeAlias | Template | Theme | Sheet | Keyframes ;
Import       = "import" (S ["as" BindableV] | ImportList "from" S) End ;
ImportList   = "{" L(ImportItem) "}" ;
ImportItem   = T ["as" T] | BindableV ["as" BindableV] ;
TypeParams   = "<" L(T) ">" ;
TypeArgs     = "<" L(Type) ">" ;
Turbofish    = "::" TypeArgs ;
PathRef      = Id {"::" Id | Turbofish} ;
Enum         = "enum" T [TypeParams] {DeclSuffix} "{" L(EnumCase) "}" Done ;
EnumCase     = T ["(" PayloadDecl ")"] {DeclSuffix} ;
PayloadDecl  = L(V ":" Type) | Type ;
Struct       = "struct" T [TypeParams] {DeclSuffix} B(Field) Done ;
Field        = V ":" Type ["=" Expr] {DeclSuffix} FieldEnd ;
Type         = (Name [TypeArgs] | S {"|" S}) ["?"] ;
TypeAlias    = "type" T [TypeParams] "=" Type {DeclSuffix} End ;
ConstDecl    = "const" BindableV ":" Type "=" Expr {DeclSuffix} End ;
ContextDecl  = "context" BindableV ":" Type ["=" Expr] {DeclSuffix} End ;
FnDecl       = "fn" BindableV [TypeParams] FnParams "->" Type {DeclSuffix} ValueBody ;
FnParams     = "(" [L(FnParam)] ")" ;
FnParam      = LocalBind ":" Type ;
ValueBody    = "=" Expr End | PureBlock Done ;
PureBlock    = "{" NL {Let NL} Expr NL "}" ;
Template     = "template" T [TypeParams] {DeclSuffix} B(TemplateItem) Done ;
TemplateItem = Param | Event | Forward | Out | State | Computed | Choreo | BodyItem ;
Param        = "param" Mode BindableV ":" Type ["=" Expr] {DeclSuffix} End ;
Mode         = ["inout" ["!"]] ;
Event        = "event" BindableV "(" [PayloadDecl] ")" {DeclSuffix} End ;
Forward      = "forward" "root" ":" "Props" "<" L(T) ">" End ;
Out          = "out" BindableV ":" Type ValueBody ;
Extern       = "extern" ["readonly"] ["secret"] BindableV ":" Type ["=" S] {Suffix} End ;
Action       = "action" BindableV "(" [PayloadDecl] ")" ["=" S] {DeclSuffix} End ;
State        = "state" BindableV ":" Type "=" Expr {Suffix} End ;
Computed     = "computed" BindableV ":" Type ValueBody ;
Let          = "let" LocalBind [":" Type] "=" Expr End ;
PureAlias    = "let" BindableV [":" Type] "=" Expr End ;
Theme        = "theme" V {DeclSuffix} B(ThemeItem) Done ;
ThemeItem    = [Visibility] Import | SheetItem | Layer | Directive ;
SheetItem    = [Visibility] Sheet ;
Layer        = "layer" LayerName B(SheetItem) Done ;
LayerName    = "reset" | "base" | "components" | "overrides" ;
Sheet        = "style" ["layer" LayerName] "(" L(Selector) ")" {Suffix} StyleBlock Done ;
Inline       = "style" ["layer" LayerName] ["(" L(Selector) ")"] {Suffix} StyleBlock Done ;
StyleBlock   = B(StyleItem) ;
StyleItem    = Property | Directive | PureAlias | PredRun StyleBlock Done ;
Keymap       = "keymap" [T] {Suffix} B(Directive) Done ;
Keyframes    = "keyframes" V {DeclSuffix} B(Frame) Done ;
Frame        = ("from" | "to" | UNIT) B(FrameItem) Done ;
FrameItem    = Property | Emit End | Directive ;
Choreo       = "choreography" V "(" Expr ")" B(Edge) Done ;
Edge         = "from" EdgeStates "->" EdgeStates B(MotionItem) Done ;
EdgeStates   = "*" | Name {"|" Name} ;
MotionItem   = "handoff" ":" Key ["(" Expr ")"] End | "cue" Args "at" Expr End | Ref B(Track) Done ;
Track        = ("play" Name | "transition" Key) {TrackField} ["at" Expr] End ;
TrackField   = ("duration" | "curve") ":" Expr | "phase" ":" ("enter" | "exit") ;

BodyItem     = Node | Property | Let | IfNode | MatchNode | ForNode | Slot | Provide | Consume | Inline | On | Directive ;
NodeBody     = B(NodeItem) ;
NodeItem     = BodyItem | RootBlock | CommandContext | NodeSelfMod ;
NodeSelfMod  = ExportPart End | "..." "root" End ;
RootBlock    = "root" B(Property) Done ;
Node         = PathRef [Ref] [Actuals] {Attachment} (NodeBody Done | End) ;
Attachment   = Suffix | ExportPart | "..." "root" ;
ExportPart   = "export" "@" "part" PartArgs [Deprecated] ;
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
MatchNode    = "match" Scrutinees {Suffix} B(NodeArm) Done ;
NodeArm      = ArmPattern "=>" {Suffix} B(BodyItem) Done ;
ForNode      = "for" LocalBind ["," LocalBind] ["in" "(" Expr ")" "key" "(" Expr ")"] {Suffix} B(BodyItem) Done ;
Slot         = "slot" Key ["(" [L(SlotArg)] ")"] {DeclSuffix} Finish(BodyItem) ;
SlotArg      = BindableV [":" Expr] ;
Provide      = "provide" Name (":" Expr | "<=>" Writable) End ;
Consume      = "consume" Mode Name "as" BindableV [":" Type] ["=" Expr] End ;
CommandContext = "command-context" B(ContextItem) Done ;
ContextItem  = Key ":" Expr End | "mask" Key End ;
On           = "on" EventKey ["(" L(BindField) ")"] "=>" HandlerBody ;
BindField    = "_" | V ":" LocalBind | BindableV ;
HandlerBody  = B(HandlerItem) Done | Operation End ;
HandlerItem  = Let | Operation End | IfHandler | MatchHandler ;
IfHandler    = "if" "(" Expr ")" B(HandlerItem) ElseTail(IfHandler, HandlerElse) ;
HandlerElse  = B(HandlerItem) Done ;
MatchHandler = "match" Scrutinees B(HandlerArm) Done ;
HandlerArm   = ArmPattern "=>" HandlerBody ;
Operation    = Emit | "set" Writable "=" Expr ;
Emit         = "emit" ("write_intent" "(" Writable "," Expr ")" | (Name | "(" Expr ")") Args) ;
```

`Header` consumes the envelope in Section 1.1 for revision `1` and its trailing horizontal trivia and comments, leaving the line boundary or EOF. Enum lists and payload signatures have soft newlines. `FieldEnd` consumes a comma or `End`. `EventKey` consumes one `V` for both template and native events. `PathRef` admits at most one `Turbofish`, attached to the immediately preceding `Id`, as in `app::Select::<User>` or `app::AsyncState::<User>::Idle`. A `Name` admits no explicit type arguments. `ElseTail(I,E)` consumes an immediate `;` and returns, otherwise consumes hard newlines, then on bare `else` (except a property or qualified node head) consumes it and chooses `I` on `if`, `E` otherwise.

The block-head declaration zone in `NodeBody` and structural blocks admits owner-specific directives before child structures. `NodeSelfMod` is available only in `NodeBody` and only in that zone. Section 3.2 defines the zone, its ownership and slot supply. The `for` header's `in` clause selects eager iteration. A header without it requires an adapter-owned `@virtual` loop.

Each track requires `duration` and `curve` exactly once and accepts `phase` once, in any order. `phase` reads the exact bare spelling `enter` (default) or `exit`. Only `at Expr` starts an offset, default zero. After `handoff:` read one bounded `Key`. `overlap` requires `"(" Expr ")" End` with a nonnegative duration and `wait-exit` requires `End`. Reject other keys. An edge admits at most one handoff. Choreography durations and offsets are bounded, static and nonnegative. Curves resolve in the pinned registry. An edge `cue(asset, haptic: name, param: expr) at offset` requires one admitted cue asset and accepts the optional registered haptic and numeric parameter once each.

### 1.6 Expressions, patterns, selectors and directive shells

```ebnf
Expr         = Pratt ;
Primary      = Scalar | Fmt | Query | Ref | MatchValue | PathRef [Args] | LocalRef | "(" Expr ")" | ListLit | Record ;
Scalar       = NUM | UNIT | COLOR | S | "true" | "false" | "null" | "auto" ;
LocalRef     = "_" V ;
Args         = "(" [L(Arg)] ")" ;
Arg          = V ":" Expr | Expr ;
ListLit      = "[" [L(ListItem)] "]" ;
ListItem     = "..." Expr | Expr ;
Record       = "{" [L(RecordField)] "}" ;
RecordField  = "..." Expr | V ":" Expr | BindableV ;
Scrutinees   = "(" L(Expr) ")" ;
MatchValue   = "match" Scrutinees "{" L(ArmPattern "=>" Expr) "}" ;
ArmPattern   = Pattern | TuplePattern {"|" TuplePattern} ;
TuplePattern = "(" L(Pattern) ")" ;
Pattern      = Case {"|" Case} ;
Case         = LocalBind | Scalar | "-" (NUM | UNIT) | VariantName ["(" L(PatArg) ")"] ;
VariantName  = {Id "::"} T ;
PatArg       = "..." | V ":" Pattern | Pattern ;
Query        = "$(" {V "::"} Path ")" ;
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
DeclSuffix   = Deprecated | Suffix ;
Deprecated   = "@" "deprecated" "(" L(DeprecatedField) ")" ;
DeprecatedField = ("note" | "since") ":" S ;
AnimationFrames = Name ;
ThemeApplication = Name | "[" [L(ThemeEntry)] "]" ;
ThemeEntry   = Name | "..." Expr ;
Directive    = "@" Key [Parens] (Brace Done | End) ;
Parens       = "(" Trees ")" ;
Brace        = "{" Trees "}" ;
Trees        = {Leaf | Parens | Brace | "[" Trees "]" | "$(" Trees ")" | FormatTree} ;
```

`Leaf` is any non-EOF token outside group and format token kinds. `FormatTree` consumes one lexically balanced format string, including nested token trees in interpolation, without interpreting embedded expressions. The shell captures trivia losslessly. A suffix's next `{` belongs to its owner. Only a standalone directive owns a block. Strict typed views consume exactly the captured payload, including all fields and closing delimiters. Reject empty directive parentheses. A registered flag has no parentheses. The `Deprecated` reader requires `note` and admits `since` once, in either order. The `frames` field of `@animation` uses `AnimationFrames`, and the `apply` field of `@theme` uses `ThemeApplication`.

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

A unary `-` whose operand is directly an unsuffixed decimal `UINT` literal folds with that literal before signed range checking. The same signed conversion applies to `- UINT` in a `Case` pattern. Grouping the resulting negative literal is allowed. Grouping only the positive magnitude makes that group an operand that must first fit its own type.

Use `??`, `recover` or `match` for optional and fallible values. `!` is a prefix Boolean operator. `+` is numeric or dimensional, and text interpolation uses `f"..."`. Collections compose through pure calls and declarative `for`. A match scrutinee tuple groups patterns by arity. Host data and wire signatures use nominal records for aggregates.

## 2. LL(2) predictive dispatch and error recovery

### 2.1 Two-token dispatch certificate

Apply rows for the current production in order. An unavailable production is an error. Consume a common prefix **before** choosing its continuation. “Next” means next token at that decision point, never the token after a variable-length production.

| Production and prefix | Decision and disjoint continuation |
|---|---|
| `Top`, `ThemeItem`, `SheetItem` | Consume `export`. If `(` follows, require `package` then `)`. After visibility, `Top` requires `import`, `enum`, `struct`, `type`, `template`, `theme`, `style`, `keyframes`, `const`, `context` or `fn`. A sheet site requires `style`. A theme item also admits `import`. Reject `export @` at these sites. |
| `Import` after `import` | `S` selects file import with an optional namespace. `{` selects a nonempty selective list followed by `from S`. |
| `ImportItem` | An uppercase `T` selects `T ["as" T]`. A `BindableV` selects `BindableV ["as" BindableV]`. Reject cross-case renames and reserved aliases. |
| `PathRef` after `Id` | `::` followed by `<` selects `Turbofish`, and `::` followed by `Id` selects another name segment. Otherwise the path is complete. The explicit `::` prefix distinguishes a turbofish from a comparison. |
| `PayloadDecl` inside `(...)` | `V` followed by `:` selects named fields. Otherwise read a single `Type`. Empty signatures are available only where `PayloadDecl` is optional. |
| `FnDecl`, `Computed`, `Out` after the type and any admitted suffixes | `=` selects one expression. `{` selects `PureBlock`. A record result in the expression form starts after `=`. |
| `PureBlock` inside `{ ... }` | Repeated `let` selects `Let`. Any other token starts the one mandatory tail `Expr` followed by `NL` and `}`. Reject a second expression or statement after the tail. |
| `Node` head and suffix loop | Read an optional `Ref` immediately after `PathRef`, then optional `Actuals`. For a trailing `&`, report “node handle `&name` must appear before `(...)`, e.g. `Tag &name(...)`”. Retain the misplaced handle in the error tree and resume at the suffix or body. `@` reads `Suffix`, `...` requires `root`, and `export` requires `@` then `part`. `{` starts `NodeBody` and `End` closes a leaf. All decisions apply equally to template and tag paths. |
| `NodeItem`, `BodyItem`, `TemplateItem`, `FrameItem` starting with `IDENT` | If token two is `:`, `<=>` or `<=>?`, consume a property. If token two is adjacent `-`, read the bounded key once, then dispatch on a binding operator or on `command-context` followed by `{` in `NodeBody`. Reject other hyphenated heads. This admits `if:`, `root:`, `auto:` and `let:` as property keys. |
| `NodeItem` after property test | `root` followed by `{` selects `RootBlock`. Linking requires a template call with a unique root grant. `export` followed by `@` or `...` followed by `root` selects `NodeSelfMod` inside `NodeBody` only. Reject either self-modifier and any owning directive after the first child structure. |
| Body after property and owner-specific tests | `Id ::` selects a qualified node, including `style::Button` or `ui::root {}`. Bare `if`, `match`, `for`, `slot`, `provide`, `consume`, `style`, `on` and `let` select their productions. Reserve `else` for the preceding `if`. In `TemplateItem` reserve `param`, `event`, `forward`, `out`, `state`, `computed` and `choreography` as well. Other `Id` heads start nodes. Reject a malformed reserved construct. |
| `StyleItem` | `.`, `:` or `[` starts a same-node nested `PredRun`. Bare `let` followed by a bindable name starts `PureAlias`. Otherwise `IDENT` reads a bounded property key then a binding operator, with only `:` admitted in styles. `@` starts a standalone directive. |
| `MotionItem`, `Track`, `ContextItem`, `FrameItem` | Motion uses `handoff`, `cue`, `&`. After `play` read a `Name` through `::`-separated segments. After `transition` read a `Key`. Only `duration`, `curve` and `phase` start track fields, and `at` starts the offset. In infix position `recover` continues the expression. Context `mask` followed by a key masks it, while `mask:` and `mask-...:` read value entries. A frame accepts a directive on `@` and an emission on `emit` after the property test. |
| `EdgeStates` | `*` selects the entire wildcard set and ends it. A `Name` starts a name set continued by `K::Pipe`. The edge requires `->` between sets. |
| `Type`, `Case`, `Primary`, `TestValue` | String in type position consumes literal alternatives on `K::Pipe`, then optional `?`. A named type consumes optional generics then `?`. `K::Or` is exclusively a Pratt operator. A value reader classifies the complete numeric candidate. `true`, `false`, `null` and `auto` select scalars. `match` selects value-match in a primary. In `Case`, `_` discards and an unqualified `LocalBind` binds. Read the common name prefix before testing for variant arguments. |
| `ArmPattern` in any `match` | `(` starts `TuplePattern` and optional tuple alternatives. Any other head starts `Pattern`. Repeat alternatives on `K::Pipe`. Use the already-read scrutinee count to require one pattern for a single scrutinee or a tuple of the same arity for several, with `_` as the multi-scrutinee fallback. |
| `PatArg` | `...` selects final rest-ignore. `V` followed by `:` selects a named-field pattern. Otherwise read `Pattern`. |
| `Actual`, `Arg`, `Query` | `V` followed by a binding operator selects a named actual. `V :` selects a named argument in `Args`. Otherwise start Pratt at the current token. In a query consume successive `V ::` namespace segments, then read the path. `env`, `input`, `self` are intrinsic unqualified query roots with a following path segment. |
| `RecordField` | `...` selects spread. `V` followed by `:` selects an explicit field, including `auto:` and `let:`. Otherwise require `BindableV` shorthand. |
| `ListItem` | `...` selects spread. Otherwise read `Expr`. |
| `BindField` | `_` selects discard. `V` followed by `:` selects a rename or discard with `LocalBind`. Otherwise require `BindableV` shorthand. |
| `HandlerItem` | Dispatch on `let`, `if`, `match`, `set` or `emit`. In `HandlerBody`, `{` selects a block and `set` or `emit` selects one operation. |
| `SelTail`, `Pseudo` | Consume `::` first, then `part` + `(` selects the endpoint, otherwise read one name segment and repeat. After `& V` or at a leading `::`, only `::part(Key)` can follow as an endpoint. After `:`, `is`/`not` + `(` selects a predicate function, otherwise read a state key. Flat arguments exclude functions. Atom runs have no intervening trivia. A list comma starts another selector, never a nested-rule expansion. |
| `Emit` | Unqualified `write_intent` followed by `(` selects the fixed target/value form. `(` starts a computed action target. Other heads read a `Name` followed by `Args` under the same `V :` test as other calls. Link checks the target's payload shape. |
| `DeclSuffix` | `@` followed by `deprecated` reads the declaration metadata payload. Other directive names use the suffix shell. |
| Optional words and list exits | In modifier positions greedily consume the reserved `readonly`, `secret` or `inout` in grammar order, and reject a repeated modifier anywhere on that declaration. Reserve all applicable modifier words as names there, even after a consumed modifier. `SlotArg` consumes its common `BindableV` first. `End` consumes `;` or a newline, or returns without consuming a close/EOF. `Done` sees `;` or returns. Braced if-arms remove dangling-else ambiguity. `ElseTail` consumes intervening newlines once, and leaves `else` followed by `::`, a binding operator or a byte-adjacent `-` untouched for the containing list (`else-mode: 1`). |

For the remaining alternatives, literal heads or token kinds are pairwise disjoint (`Ref` begins with `&`, `Query` with `$(`, `Record` with `{`, etc.). Every repetition consumes a nonempty item on its FIRST set and exits on its closer, terminator or required next head. Optional names, groups, fields, annotations, `using`, `as`, `in`, ternary tails and list commas test their first token after the shared prefix. Pratt consumes an operator before recursion and never rewinds. `B`, `L`, `Finish` and the lexical mode stack decide only on the current delimiter. These local decisions, composed by induction on the production stack, bound predictive lookahead by two tokens, including for a previously unseen qualified tag. Strict semantic rejection after a successful parse cannot change its CST interpretation.

On a failed guard, report the offending span at the committed site. Retain skipped bytes as error leaves. Recover at the current list terminator or enclosing closer, respecting nested groups, format frames and hard-line mode. Consume input or exit a frame on each recovery step.

### 2.2 Typed directive payloads

Each registered payload specifies its positional arguments (a channel list for `@visual-from`) and a closed set of named fields. Consume the prefix, then read comma-separated `Key : value` fields in **any order**, once each. Fields use kebab-case. Check requiredness and types after collection. Parenthesized directive arguments permit a trailing comma. In the table a symbolic option is a spelling test and `expr` is a typed expression. For the two `@part` forms, `name` followed by `:` selects the named form. A custom payload definition must specify a predictive reader using the same envelope and lookahead bound, with a pinned declarative schema available to every consumer. Strict compilation rejects unknown directives, wrong owners and unused fields.

**Quoting follows the field's declared reader.** `Name` reads bare linked symbols in `play ui::fade`, `@animation(frames: ui::fade, ...)` and `@theme(apply: ui::night)`. Bare symbolic options use exact keyword spellings, as in `@focus { unavailable: block }`, choreography `phase: exit` and `handoff: wait-exit`. `Key` is bare, as in `@attach-to(&target, route: context)` or `transition opacity`. String fields require a cooked or raw `S`. These include `@animation(track: "entry", curve: "linear", phase: "exit", fill: "both", ...)`, `@shortcut(route: "focus", ...)` and `@focus { scope: "remember" }`. Read each field in its declared context and resolve symbols after parsing.

| Form | Owner, fields and constraints |
|---|---|
| `@anchor("id")`, `@key("id")` | Source-addressable declaration/site and structural site respectively. Each requires a nonempty static ID unique in its domain. `@key` disambiguates sibling flow/projection sites. |
| `@codec("length-text")` | Extern or single-positional action payload. Resolve the pinned codec with matching logical and wire types. `extern readonly hp: Length = "hud.hp" @codec("length-text")` and `action strike(Length) = "phantom.strike" @codec("length-text")` are complete declarations. |
| `@deprecated(note: "Use Caption", since: "2")` | Declaration metadata suffix as in Section 4.4. Require one static string `note` and allow one static string `since`. |
| `@layer(components)`, `@theme(palette: "dark")`, `@theme(contrast: true)`, `@theme(apply: ui::night)` | One module layer default. On a theme, classify palette or contrast. On a node, apply one linked theme or an ordered list of linked names, with static spread such as `[...[ui::night], ui::high_contrast]`. |
| `@tokens { ... }` | Module, theme or lexical scope including a style. Dispatch on the entry head: `export Path : Type = Expr End` declares a typed export, `override V :: {V ::} Path : Expr End` shadows an exported token in the locked alias projection, and `Path : Expr End` defines an inferred private token. Reserve `export` and `override` here. Check type, privacy, cycles and scope. Exports require a module or exported theme scope. |
| `@style-facts { ... }`, `@fact(name, expr)` | At module scope read unique `Key : Type End` declarations. On a node read exactly one declared fact key and one expression of that type. Section 3.4 defines projection and selector lookup. |
| `@part(trigger)`, `@part(name: expr)` | Private control attachment. Link placement and cardinality against the controlling descriptor. A dynamic part must have a statically finite admitted domain. |
| `export @part(footer)`, `export @part(footer = inner-footer, styles: [paint])` | Node attachment or node block-head self-modifier, including on calls. Publish or forward one named public endpoint with `one` or `optional` cardinality. Section 3.2 defines inference and grants. |
| `@attach-to(&target, route: context)` | Decorator attachment. Optional `route` selects a declared route key. The target is lexical, unique and generation checked. |
| `@anchor-to(expr)`, `@portal-host(space: local, clip: panel, modal: local)`, `@portal(to: &host)` | Typed opener, local presentation destination and presentation edge. Local host fields are required. `clip` selects the host panel's clip (`panel`) or surface clip (`surface`), `space` is `local`, `modal` is `local` or `surface` subject to authority. |
| `@visual-from(&control, hover, open)`, `@class(active, expr)` | Same-occupant subscriptions to a nonempty positional list of named visual channels, or Boolean class contribution. |
| `@focus { up: &a; down: block; left: auto; unavailable: block; scope: "remember"; request: revision }` | Retained node. Entries are unique `Key : value End`. `up/down/left/right` accept an authorized `NodeRef`, `auto` or `block`. `unavailable` selects `auto` (default spatial search) or `block` for an ineligible neighbor. `scope` selects a descriptor-declared focus policy. Missing directions use `auto`. Optional `request` is a discrete impulse expression. Resolve within the live seat, surface and modal scope after layout (Section 3.6). |
| `@shortcut("Ctrl+S", save, route: "focus", allow-in-text-input: false)` | Keymap. Chord and typed action reference are positional. Optional route policy and Boolean editor grant respect IME ownership. |
| `@transition(opacity, 120ms, "ease-out")`, `@cue(click, "ui/ok", haptic: "light", param: expr)` | Style, node or permitted frame marker. Resolve an animatable canonical slot and registered curve, or a registered event/marker and admitted cue asset. Optional haptic and numeric parameter belong to the cue. |
| `@animation(frames: pulse, duration: 180ms, curve: "linear", track: "glow")` | Node or style. Required `track`, nominal `frames`, `duration` and `curve`. Optional `delay` (a `Duration` expression, default zero), `restart` (a discrete impulse), `iterations` (positive integer or `"infinite"`, default one), `direction` (`"normal"`, `"reverse"`, `"alternate"`, `"alternate-reverse"`), `fill` (`"none"`, `"backwards"`, `"forwards"`, `"both"`) and `phase` (`"paint"`, `"layout"`, `"exit"`). First option in each latter set is default. Times are nonnegative. Infinite iteration is paint-only. Sections 3.4 and 3.6 define evaluation and interruption. |
| `@virtual(adapter: "rows", when: expr)` | Viewport opts into a declared adapter. A two-dimensional viewport also accepts static nonnegative integer `frozen-rows` and `frozen-cols`, each default zero. Guard is Boolean and defaults to true. A false guard acquires no adapter. |
| `@virtual(adapter: "rows", capacity: 32, overscan: 4)`, `@virtual(adapter: "cells", rows: 8, cols: 12)` | On a `for` without `in`, exactly one adapter owns the window. In one dimension require positive capacity. In two dimensions require positive bounded row and column window capacities. Their checked product is the slot ceiling. Optional nonnegative overscan defaults to zero and fits **inside** capacity on each axis. A viewport/loop pair resolves the same adapter ID. |
| `@bounded(max: 32)` | Eager inner loop under an ordinary keyed row or in a bounded pool. `max` is a static unsigned limit verified against each staged list before expansion. |
| `@container(axis: inline)`, `@input-seat(hud)` | Independent `inline` or `block` layout axis proof, or host-provided seat role. |
| `@material(mat, params: { semantic_name: expr })` | Retained paint owner. One material expression and optional record of typed semantic fields. Require reflected schema even while the resource is pending. |
| `@story("id")` | Catalog-only entry document with an injected fixture resolver. Production imports, installation, embedded bytes and bindgen closure exclude story dependencies. |

## 3. Static semantics, composition and publication

### 3.1 Symbols, types and values

Resolve imports through injected `AssetProvider` and `PackageRoots`, relative to the declaring physical asset. Normalize before root and scheme checks. Reject traversal, overlapping roots, cycles and ambiguous imports. Pin bytes, physical IDs and import projections. Deduplicate equal physical/projection pairs. Preserve definition identity, effective layer and visibility through every hop. A module-private declaration is visible in its own scope. `export` makes a declaration public. `export(package)` exposes it only within its defining `PackageRoot`. A public barrel cannot republish a package-only declaration. `export(package) import` caps the whole re-export at the current package boundary.

An ordinary import introduces local visibility. `as alias` creates a distinct namespace projection of exported symbols, tokens and sheets. A file-form `export import "..."` republishes the visible closure within the visibility cap, including exported tokens and sheets, optionally under an alias. `import { A, B as C } from "..."` brings only those declarations into symbol scope. Its export form republishes only the selected declarations, with no implicit token re-export. Every import form adds a physical dependency edge and activates the imported module's visible shared sheets under the cascade rules of Section 3.4. Reject conflicting public names and aliases after deduplication within the same scope. A `theme` block has its own import projection, so `import "components.fret" as app` can coexist with `theme nord { import "nord_dark.fret" as app }`. Private style facts stay local.

Nominal `Name` references in `play ui::fade` and `@animation(frames: ui::fade, ...)` resolve to `keyframes`, and each name in `@theme(apply: ...)` resolves to a `theme`. Resolution starts in the physical module and projection of the reference. An unqualified name selects a local declaration of that kind or a unique visible unaliased export. Qualified names follow visible import and re-export edges. Apply the same visibility, navigation, rename and unused-import accounting as for other declarations. Reject wrong-kind, inaccessible, unknown and ambiguous targets. Resolve a path such as `alias::Scrubber` as a tag or template after parsing. A qualified tag uses its pinned package. An unqualified tag checks the declaring package, unique unaliased import and built-ins in order. Reject duplicate registrations, ambiguity within a tier and visible tag/template collisions.

One immutable linked type graph covers `extern`, locals, params, outputs, events, actions, slots, records, variants, selector facts, adapters and generated bindings. Preserve nominal type, nullability, codec, write authority and privacy through checking. Erase to compact `UiValue` and SoA storage only after proof. Types include `Bool`, `String`, `Int` (signed 64-bit), `u64`, finite `Number`, `Color`, `Length`, `Size`, `TrackSize`, `Duration`, `Angle`, vectors, filters, `RichText`, `NodeRef`, `RowKey`, `Texture`, `Material`, `Action<T>`, `List<T>`, `Map<T>`, `Consensus<T>`, nullable `T?`, finite enums, literal string unions, records and registered tagged record unions. Bare `Action` uses the host's checked dynamic interner. A `RowKey` preserves string, signed or unsigned integer kind. Capabilities such as `NodeRef` cannot travel as arbitrary JSON.

An enum defines unique PascalCase cases. A case has no payload, one positional type, or named typed fields under the common payload rules in Section 3.5. `Status::Ready` constructs a unit case, `Status::Failed(reason)` supplies a positional value, and `Drag::Drop(src: a, dst: b)` supplies named fields. An unqualified case such as `Ready` uses the expected enum type. A lexical value takes precedence in expression position. Selector equality values and patterns use the declared fact or scrutinee type. A struct has closed typed fields, unique names and checked defaults. Reject direct and indirect cycles through enum payloads and struct fields, including through nullable types, collection arguments and imports. Reject unknown types, fields, labels and generic arities. A literal union such as `"horizontal" | "vertical"` accepts exactly its listed distinct strings. `Value` admits checked dynamic wire values with bounds, provenance and privacy. Narrow or decode a dynamic value before typed use.

`type` aliases expand transparently at link time, including `type Placement = "top" | "bottom"` and `type OptionList<T> = List<SelectOption<T>>`. Reject direct and indirect alias cycles. Alias spelling has no effect on type identity or portable IR. A `const` has a ground type and a compile-time initializer following the purity and acyclicity rules in Section 3.3. Module `let` declares a private compile-time value with an optional type annotation, as in `let inset = 6px`. Fold both forms before emission without a `DataStore` slot. Constants can supply static inputs such as `@bounded(max: max_channels)`, virtual capacities, choreography durations and offsets, and static lists and palettes.

#### Link-time generics

`struct`, `enum`, `template`, `fn` and `type` can declare unique uppercase type parameters `<T, U>`. Reject shadowed parameters, trait bounds, defaults, higher-kinded types, operator overloading and recursive generic data types. An unconstrained `T` is opaque inside the generic body. It can flow through type positions, including ports, events, slot exports, `List<T>`, `Map<T>`, `Consensus<T>` and `T?`. Reject field access, arithmetic, indexing and destructuring on an unconstrained parameter. Check `==` and `!=` after monomorphization and require value-comparable arguments. Capability types such as `NodeRef`, `Texture`, `Material` and `Action` are ineligible.

For generic collections, use a nominal envelope such as `export struct SelectOption<T> { id: RowKey; label: String; value: T; disabled: Bool = false }`. A `Select<T>` can accept `List<SelectOption<T>>`, key `for opt in (options) key (opt.id)`, publish `slot item(opt)` and declare `event select(option: SelectOption<T>)`. The stable `RowKey` supplies selection and iteration identity while the payload remains opaque to the collection.

Infer concrete arguments at template and function calls and enum constructors by single-pass structural unification of actual and expected types. An unresolved parameter requires a constraining annotation or a turbofish, as in `Select::<User>(options: [])` or `AsyncState::<User>::Idle`. Monomorphize reachable calls and nominal types before `CompiledIr` emission. The linker rejects template call cycles and tracks active symbol and instantiated argument depth during expansion. Reject direct or indirect polymorphic recursion with growing type arguments, such as calling `A::<List<T>>()` inside `A<T>`, and enforce `max_monomorphized_instances` and `max_generic_nesting_depth`. Compiled IR and `.fretb` carry concrete types and no runtime generic dispatch.

`extern`, `action`, top-level `state`, `context` and mounted roots require closed ground types. Exported generic value declarations can cross module boundaries and generate Rust generics. Check every concrete host signature for wire-representable arguments. A changed type argument keeps the caller's structural site and resets incompatible typed local state and drafts under Section 3.8.

#### Binding and layout values

`state` initializes once per owner. `computed` and `out` are read-only DAG vertices. For example, `out valid: Bool = len(draft) > 0` exposes `&form.valid` to the parent of `Form &form`. In the scope owning the ref and its authorized lexical descendants, `&ref.field` reads a template `out` or native output with `use: "value"` from the candidate snapshot. Both retain effective taint and subscribe by instance and generation. Conditional absence yields `T?`. A missing required output on a live instance fails preflight. `let name[: Type] = Expr` binds read-only from its declaration to the end of the block, including nested blocks. A handler let captures at its step in the staged invocation. Lets supply neither retained state nor identity or write routes. Diagnose duplicate bindings, invalid captures and cycles across outputs, locals, token aliases, providers, defaults, theme inputs and component boundaries. `out` and `let` propagate data and control taint.

Static conversion is contextual and exact. For a negative integer literal, apply the sign to the decimal magnitude before checking the `Int` range. `-9223372036854775808` is valid both as a value and as a `Case`. Its positive magnitude and `-(9223372036854775808)` exceed `Int`. Numeric logical pixels require a length-accepting schema. Percentages need a basis, viewport units use the presenting surface, `rem` the root metric, `fr` a track, `x` a ratio. `ms`/`s` produce durations, `deg`/`rad`/`turn` angles. No dimension-changing addition or implicit numeric Boolean. Mixed lengths such as `100% - 24px` and `min(100% - 16px, 420px)` lower to typed `Length::Calc` operations, preserving coefficients and the property basis until layout. Reject static dimension errors and unresolved dimensions at ports requiring an absolute value.

`Size` is the closed layout type `Length` or the scalar `auto`. Both widen implicitly to `Size`. For example, `param width: Size = auto` can feed `width: width`. Match `auto` explicitly when testing an automatic size. Reject arithmetic on `Size` or `auto`. `Auto` is an ordinary PascalCase enum case. `TrackSize` is the closed grid track domain of `Length`, fractional `fr` units, `auto` and `minmax(min, max)`. Grid properties take `List<TrackSize>` such as `[1fr, 2fr, minmax(120px, auto)]`. Stroke dash arrays, filter chains and transform lists likewise use typed lists and constructors. Directional focus uses the same `auto` scalar.

`$(self.width)` and `$(self.height)` sample the settled outer extent, initially zero. `$(self.available-width)` and `$(self.available-height)` sample the placement constraint and yield `Null` when it is absent. Ordinary reads use the previous settled metrics. On an admitted `@container`, a response affecting layout or selector matching must read a proved independent axis and avoid feeding back into it, as specified in Section 3.9. Paint-only reads do not need an independent axis. A proved container participates in the same-frame correction described in Section 3.9.

A `u64` suffix requires a `UINT` magnitude in range. Thus `18446744073709551615u64` is valid and `18446744073709551616u64`, `2.5u64` and `-1u64` are errors. Writable channel indices use `UINT` and must fit the actual vector width. Projection through a qualified token query never converts a string into an expression.

#### Match and collection values

Each `match (e1, ..., ek)` evaluates its one to eight scrutinees once, in source order. With one scrutinee, each arm takes a `Pattern` and a one-element tuple is invalid. With several, use tuple alternatives of exactly `k` patterns or a bare `_` fallback equivalent to a tuple of `k` discards. Resolve an uppercase variant name in the scrutinee's nominal case namespace. An unqualified `LocalBind` binds independently of that namespace. Unit cases take no parentheses. Positional payloads admit any nested pattern, as in `Reply::Ok(Phase::Active(value))` or `Reply::Ok(_)`.

Named variants match by field name in any order. `Drop(dst, src)` is shorthand for `Drop(dst: dst, src: src)`. Renames and nested tests use explicit field patterns. `Drop(src, ...)` ignores remaining fields and `Drop(_)` ignores the whole payload. Reject positional literals or constructors on a named payload, duplicate fields, omitted fields without rest or whole-payload discard, and nonfinal `...`.

Check exhaustiveness and usefulness by specialization over the product domain, including `null` for a nullable scrutinee. Cover every finite case and give open domains a final fallback. Reject overlaps between explicit alternatives, including inside one OR arm, and reject unreachable arms. OR alternatives in an arm must bind the same names and types. Evaluate a value match to one linked result type. Structural branch identity uses the discriminant-path rule in Section 3.8. A handler match uses the staged snapshot in Section 3.5. Boolean conditions belong inside an arm body.

List literals evaluate entries from left to right. A spread in `[...xs, item]` takes a `List<T>` whose elements unify with the target list's element type. Typed directives apply their own static value readers to lists (Section 2.2).

Postfix `value[key]` is a read. `Map<T>` uses `String` keys. Lookup returns `T?` and yields `Null` for an absent key. A `List<T>` takes an `Int` or `u64` index and returns `T?`. A `Vec2`, `Vec3` or `Vec4` takes an `Int` or `u64` index and returns `Number?` in channel order starting at zero. A negative index or an index at or above the length or channel count yields `Null`. An absent key, an out-of-range index or a null receiver never produces an indexing `Fault`. Reject statically known invalid key kinds. A dynamic `Value` or `RowKey` is dispatched by its runtime kind. A nullable field read propagates null, `len(null)` is zero and a nullable loop list contributes no rows. No other implicit conversion between null, false, zero, empty text and empty collections is permitted.

Record literals evaluate contributors left to right. In `{ ...base, x, y: 1 }`, `x` is shorthand for `x: x`. Duplicate explicit names fail link. The last explicit field or spread covering a field supplies its value and field taint. A secret control guard still taints the selected result. A spread into nominal `S` must have the exact same nominal type `S`. Each field without a declared default requires an explicit or spread contributor. An anonymous record accepts anonymous spreads of compatible shape, for example in `t(..., args: { ...defaults, count })`.

### 3.2 Component boundaries and control ports

Template signatures are closed, including empty signatures. Accept any declared named parameter once, require every parameter lacking a default, and reject unknown or positional actuals. `Empty(typo: 9)` fails even when `Empty` forwards root properties. A descriptor may grant a native tag one positional shorthand mapped to a canonical property. Supplying it twice via position, name or alias fails. An inline host ID overrides the declaration name, otherwise the name is the exact boundary ID. An extern without `readonly` may accept writes under a host grant. `extern secret`, `extern readonly` and `extern readonly secret` select independent privacy and direction.

An input has a supply bit and one of `Omitted`, `Provided(expr)`, `ForwardedBinding(route)`. Only omission evaluates its declared default. An input without a default must be supplied. Ordinary `param` admits reads. `param inout` admits one-way or two-way supply. `param inout!` requires a writable route and forbids a default. `provided` tests supply, `connected` tests a live explicit write connection and `local_route` tests local write authority. A supplied null is present. A receiver port selects `TwoWay` for a live writer, `Controlled` for a present value alone, otherwise `Local`, initialized through its declared default property. Controlled edits require a live request route.

`prop <=> writable [using policy]` requires a live typed write target. `prop <=>? expr [using policy]` preserves the source mode. For a direct parameter, omission leaves the receiver absent, a provided value is one-way, and a connection preserves its writer.

`value <=>? outer_param ?? inner_param ?? local_state` groups as `value <=>? (outer_param ?? (inner_param ?? local_state))`. Grouping parentheses are optional. Walk the right-associative chain from left to right. At each parameter, skip an `Omitted` slot even if it declares a non-null default. The first supplied slot determines presence, writer and inherited commit policy. Read the remaining expression with ordinary lazy `??` from that slot onward. A supplied null can display a later value while remaining one-way if provided or retaining the caller's writer if connected. An omitted terminal parameter leaves the receiver absent. If the chain reaches a terminal statically proved local `state` target, use its value and writer. Other expressions can provide a one-way value. Outside forwarding, omitted parameters read their declared defaults.

A strict receiver rejects any possibly missing writer. Choose explicit `using`, otherwise preserve the selected route’s policy, otherwise the port default. Conflicting explicit policies or unsupported policies fail before publication.

`forward root: Props<Layout, Paint, A11y>` declares a unique root grant. The template marks its receiving node with `...root`. Prove one live receiver on every reachable branch and intersect group, property, authority and type grants through each forwarding hop. The caller's single optional `root { width: auto; flex-grow: 1 }` is the only call-body block that supplies fixed root overrides. Restrict it to one-way presentation declarations allowed by every receiver. Check semantic references in the caller's authorized scope. A body property outside this block is invalid on a template call. A new input cannot capture a root override. Preserve classes by stable union, reject duplicate canonical inputs and forbid overriding identity, structural ownership, events and render-slot IDs. A native node uses its effective property table directly.

#### Block-head declarations and slot supply

In a `NodeBody` or structural block (`ForNode`, `IfNode`, `ElseBody`, `MatchNode`, `NodeArm`, `Slot`), put every directive belonging to that owner before the first child `Node`, `IfNode`, `MatchNode`, `ForNode` or `Slot`. The same rule applies to `NodeSelfMod` (`export @part(...)` and `...root`) in `NodeBody`. A structural block cannot own a `NodeSelfMod`. Each directive still requires its declared owner. `@bounded` belongs to an eager `for`, loop-form `@virtual` belongs to an adapter-owned `for`, and viewport-form `@virtual` belongs to the viewport node. Eligible loop directives may appear on the header or in its block-head zone. Link rejects duplicate single-cardinality modifiers across both placements.

A late modifier fails with a diagnostic that it must appear before child nodes. To attach it to the preceding leaf child, put it on that child's head or give the child a body and place it there. The order check includes custom directives and applies before symbol resolution.

On a template call, self-modifiers, permitted call-instance directives, `root { ... }`, `on ...` and instance `style` apply to the call. Each is usable without a default slot. Free structural children supply the default fragment slot, which the callee must declare. Named slots supply their own fragments. The default supply cases are:

| Call | Fragment supply |
|---|---|
| `Card()` | Omitted, renders the callee's defaults. |
| `Card() { @key("k") }` | Omitted, with an instance modifier. The same rule applies to any nonempty body made entirely of call-instance items. |
| `Card() {}` | Explicit empty default fragment, projects zero nodes and suppresses the fallback. |
| `Card() { @key("k"); slot body {} }` | Explicit empty `body` slot, preserving the instance modifier. |

`fret fmt` must preserve these cases, including the omission on a bare call. `slot name { ... }` declares default content under callee scope or supplies content inside a call. `has_slot` tests supply and `slot_has_output` tests staged topology. A slot's output test cannot feed its own topology. Projected content retains caller lexical values and theme plus declared exports and template providers. Slot identity includes the projection site.

Link `SlotArg` once its declaration or call site is known. Apply the reserved rows first. Reject duplicate keys, reserved export names, invalid combinations and options in the wrong position.

| Slot argument | Closed link rule |
|---|---|
| `relay: true` | At a forwarding call slot, forward the enclosing same-name slot’s supply bit, typed exports and fragment. Require compatible signatures. This is the only argument and admits no body or wrapper. |
| `anchor: true` | At a slot declaration, create one anchor wrapper without a tab stop or activator. Ordinary typed exports may accompany it. |
| `handle: h`, `part: trigger` | Only with `anchor: true`. `handle` binds one bare `BindableV`. `part` names one static private part (a bare identifier or string with `Key` spelling), subject to its descriptor. |
| Any remaining `BindableV` | At a declaration `row: expr` exports its value (`row` alone reads the local `row`). At a call `row` imports the declared export under its name and `row: item` renames it to one bare `BindableV`. Other caller expressions fail. |

#### Nominal context

`context name: Type [= Expr]` declares a nominal, ground-typed symbol. Its optional default follows the purity rules in Section 3.3. Context names are available to imports, exports, `provide` and `consume`. Expression reads and `set` on the context symbol itself fail link. A `provide Name: expr` or `provide Name <=> writable` must resolve a visible `context` and assign a value of its type. The latter can grant write authority. A `consume Name as local` inherits the context type, and an optional local type annotation must equal it exactly.

Resolve a consumer in this order:

1. Use the nearest matching lexical or slot-ancestor provider. A provided `null` shadows outer providers and both defaults.
2. If no ancestor supplies the context, evaluate the local `consume ... = fallback` lazily when present.
3. Otherwise use the declaration's default.

Ordinary and `inout` consumers require a local fallback if the declaration has no default. `consume inout!` forbids a local fallback and requires a live nearest writable provider with compatible type and authority at admission. Only an inout consumer of a writable provider receives the writer. Both provider forms carry `Secret` data and control taint to descendants. Link each declaration to a dense `ContextId` and use that ID for runtime resolution.

One primary owns each interactive target's role, focus, activation and geometry. `@attach-to(&target [, route: Key])` binds a descriptor-approved decorator to that primary in the same instance and occupant. For a template handle resolve the unique descriptor-approved primary exposed for attachment by that instance and key chain, with its live generation and permitted routes. A presentation grant supplies no interaction authority. Observers borrow only settled geometry and eligible input/focus facts. Routing decorators can claim a declared exclusive secondary route. Check one primary and at most one writer per exclusive route (including two context openers) across all co-live attachments, statically when provable and again at candidate admission. Reject cycles, unauthorized targets and excess attachments. Revoke the sparse attachment on target retirement.

The built-in layout tags `row`, `col`, `grid` and `spacer` lower to the same retained `box` Taffy node and `NodeKind` as `box`. They supply, respectively, `flex-direction: "row"`, `flex-direction: "column"`, `display: "grid"` and `flex-grow: 1` as defaults below authored values for those canonical slots. They add no wrapper or controller. `stack` is outside this built-in set.

`display: "contents"` is a static descriptor-approved grouping property. Splice children into the layout parent in source order, while retaining lexical and structural ownership. The group has no Taffy box, painted geometry or independent hit/focus target. Reject properties or behavior requiring such a box and any dynamic change of boxlessness.

`export @part(footer)` on a node publishes that node directly. A private `@part` is independent and never necessary to publish it. `export @part(footer = inner-footer)` on a call forwards that instance's public endpoint one hop. Infer `one` for an unconditional single occurrence, `optional` for a conditional path or optional inner endpoint. Reject duplicate names, repeated endpoints, cycles and unproved upper bounds. An absent or exiting endpoint has no active membership. Default public groups are `{paint, typography, motion}` intersected with safe effects and every hop's grants. Explicit `styles: [...]` may only narrow. Cache memberships for `ns::Card::part(title)`, `&summary::part(title)` and inline instance `style (::part(title))`. Predicates after the endpoint inspect that node. Forbid a private path, a predicate on the owner before `::part`, and a second `::part` hop in a selector.

### 3.3 Evaluation, localization and rendering values

`PureBlock` supplies one typed tail value after zero or more scoped, read-only `let` declarations. `fn`, `computed` and `out` can each use a block or `= Expr`. Reject duplicate locals, invalid captures and multiple tail expressions. Each let carries the value's data and control taint. A module-level `fn` is referentially transparent. Its inputs are parameters, local lets, constants and pure calls. Pass state, environment and paint inputs as parameters. Reject access to `state`, `extern`, `$(...)` and `&ref`, captures from a template, `provide`/`consume`, and all writes and emits. These purity rules also apply to `const` initializers and context defaults. Link proves the `fn` call graph and combined constant/function dependencies acyclic. Lower pure calls to checked expressions under the ordinary value, null, fault, taint and step-budget rules.

Every evaluation returns `Value(v) | Null | Fault(code, site)`. Values are finite and typed. Domain faults include division or remainder by zero, arithmetic overflow, a nonfinite intermediate, or inverted `clamp` bounds. `0 / 0` has precisely this semantics, including under constant folding. A static type error is never recoverable. Operands evaluate left to right. Ordinary strict arithmetic propagates faults and requires nonnullable operands. Boolean operators and conditional branches evaluate only the selected operands.

| Left result | `x ?? y` | `x recover y` |
|---|---|---|
| `Value(v)` | `Value(v)` | `Value(v)` |
| `Null` | Evaluate `y` | `Null` |
| `Fault` | Propagate fault | Evaluate `y` |

`(hp / hp_max) recover 0` and `safe_div(hp, hp_max, 0)` use the same typed, lazy recovery around checked division. Join result types at link. Unhandled presentational faults retain that binding's last-good value for the same identity and privacy generation, else its schema default. Increment a privacy-safe DevTools fault counter and continue unrelated Phase A work in that frame. No NaN or infinity reaches layout, paint or Taffy. Arithmetic never reports `StringBytes`. For structural `if`, `match`, keys, adapter ownership and Presence, reject the affected candidate transaction atomically. For permissions deny the request, and for a handler discard its complete batch. A value-recovery operator cannot intercept a capability denial, privacy violation or resource limit.

In one `DataStore` settlement transaction, visit dirty derived vertices in ascending static topological rank, at most once, after their dirty upstream inputs settle. `computed` and `out` see one generation even in a diamond. Settle structural `if` conditions and `match` scrutinees and deactivate outgoing branches before evaluating their descendant bindings. For example, changing `hp_max` to zero deactivates a branch guarded by `hp_max > 0` before its `hp / hp_max` binding can fault.

Each `computed` and `out` acts as an equality latch. When the value is unchanged and the evaluation clears no previous fault, halt downstream dirty propagation to readers, style buckets, class contributions and text formatters. Slot equality uses deterministic bit representation for finite floats, so `-0.0` and `0.0` can dirty a slot independently of their equality under expression `==`. Exact cutoff applies to scalars and fixed-size scalar composites, including `Color`, `Length`, `Duration`, `Angle`, `Size` and vectors. `List<T>` and `Map<T>` use a conservative O(1) identity or revision cutoff. Equal contents in distinct collection revisions may cause reevaluation. The hot path requires no deep comparison.

The pure intrinsic registry is closed and typed. Examples include `min`, `max`, `clamp`, `abs`, `round`, `floor`, `ceil`, `lerp`, `len`, `contains`, `lower`, `trim`, `filter_contains`, `repeat`, `minmax`, `polygon`, gradient constructors and text effects. `filter_contains` preserves source order, returns null for null input and returns the original list for a trimmed empty query. `oklab(L,a,b[,alpha])`, `oklch(L,C,hue[,alpha])`, `display_p3(r,g,b[,alpha])` and `linear_rgba(r,g,b,alpha)` produce straight linear RGBA. Hue is an angle, unsuffixed hue denotes degrees, alpha defaults to one and must be in `[0,1]`. Convert OKLab/OKLCH through D65 and Display P3 through its transfer function and D65 primaries into the engine's linear sRGB working space. Preserve finite out-of-gamut components and HDR values above one through gradient stops and the draw stream. Apply output mapping at presentation. `alpha` multiplies alpha, `with_alpha` replaces it and `mix` interpolates premultiplied OKLab. Require finite ordered gradient positions, up to eight stops. `$(env.hdr-headroom)` is a finite positive surface capability, one for an SDR target.

`clip-path: polygon([0%, 0%], [100%, 0%], [50%, 100%])` defines a convex clip. Supply three to eight strictly convex vertices in perimeter order with either winding. The coordinates are pixels or percentages measured from the untransformed top-left corner. A resolved polygon must remain convex and nondegenerate at the current size.

`t(S, domain: S, attr: S, args: Record, inline: Record, fallback: S)` reserves a static Fluent message key and allows each named field once in any order. Omitted domain comes from the module, omitted attribute selects the message value. Require a verified base message, an acyclic pinned locale chain, supported resolver functions, and an exact match of names, kinds and bounds against the catalog signature. The last-resort literal cannot satisfy a missing required base message. Fluent owns selection, plurals and ordering. A resolver failure rolls back the whole partial output, including an opening isolate, before trying the next allowed message. Preserve paired FSI/PDI under truncation, respect paragraph direction independently of resolved locale and invalidate only message subscribers on locale/catalog revision.

`rich_text` consumes typed spans and inline objects. Fluent scalar `args` supply values. An `input_prompt(action, seat: role)` supplied in `inline`, or as an inline-typed entry of `args`, occupies exactly one named inline slot of the message signature. Its first argument is an action reference. Its `seat` field resolves an injected seat-role name under the same snapshot as an input query. Names across both message records must be unique. Require an accessible localized `alt` from the prompt descriptor or explicit `alt: expr`.

For nonlocalized content, `rich_spans([span("Hold "), input_prompt(ultimate, seat: hud)])` builds ordered spans and inline objects with typed constructors. `span` accepts text and admitted style fields. The localized and structured forms lower through the same text-run and `parley::InlineBox` pipeline, preserving the declared or translated reading order in geometry, semantics and text export. A rich result needs a rich consumer. Extract Fluent keys, domain, attribute, scalar and inline signatures, comments and source sites from HIR.

### 3.4 Cascade, tokens and motion

A module-private `@style-facts` declaration assigns each key a type and an ID scoped to its skin module projection. A node’s `@fact(name, expr)` contributes one typed, one-way value before matching. Reject unknown keys, duplicate contributions and ambiguous names with descriptor facts on that node. A selector authored in that module can test its own facts. Imports and barrel exports retain the defining scope of rules. Other skins can independently declare the same spelling. Propagate taint, check effect and dependency cycles, charge `max_attribute_owners` and index by local fact ID. No fact becomes a controller property, writer or exported field.

Match one node's settled tag, lexical handle, classes, declared attributes, state bits and prebound public endpoint memberships. `[attr]` means present, including present false or null. `[attr=val]` compares typed values. For nominal enums `[attr=Variant]` resolves the case against the attribute type and compares only its discriminant for both unit and payload cases. Payload fields cannot be selected. A skin may explicitly project an approved derived fact with `@fact`. A predicate cannot declare a property or set a controller-owned fact. Compile each nested rule as the conjunction of its enclosing predicate and its own same-node predicate run, sharing predicate subexpressions. `:is(...)` tests any flat argument, `:not(...)` negates that disjunction. Never distribute these across each other or across selector lists. Emit one rule record per authored declaration run in depth-first source order. No axis product, tree walk, selector combinator or nesting of predicate functions. Every shared selector needs a positive indexable head. Matching is O(1) in tree size and depth with bounded local buckets and facts. Re-evaluate only affected buckets and subscribers.

`class:` requires a string literal or a statically proved finite set of literal string values, such as a value of type `"primary" | "ghost"` or a match returning only specified literals. Open `String` sources fail link. Use `@class(key, bool_expr)` for conditional membership. The linker combines these finite possibilities with class union and class contributions. Component styles should be module-private so their rules apply to the component's own authored nodes.

Canonicalize aliases (including `bg`/`background`, `color`/`text-color`, `color-matrix`/`filter`), expand shorthands and map logical edges using settled direction before comparing candidates. Recompute affected edge winners on direction change. Filter by file projection, theme and grant first. For each canonical slot compare, low to high:

1. Style declarations, fixed node declarations, then explicitly granted fixed caller overrides. Class contributions use stable union.
2. Within styles, exactly four layers `reset < base < components < overrides`. A rule inherits its explicit enclosing layer or module `@layer(...)`, otherwise `components`. Reject conflicting explicit and enclosing layers. Packages with `role = "library"` cannot export rules whose effective layer is `overrides`, including via a theme or module default.
3. Within one layer compare shared sheet, node-local style, then explicit instance style. Within each class a sole positive target is base, any added predicate is refined. More predicates confer no further rank. A matching selector list contributes its highest matching tier once.
4. Within a physical module break ties by authored source order, including nested declarations. Apply named theme layers by palette, contrast and explicit application order. An ordered `@theme(apply: [...])` list retains its authored priority. Across physical modules use the import DAG rule below.

Define `M1 ≺ M2` when physical module `M2` transitively imports `M1`. For competing shared exported rules in the same layer and specificity tier, the importing module outranks its dependency. For incomparable modules, the linker checks each expanded node site for potentially co-matching rule pairs over its tag, finite class sets, `@class` keys, fact values, endpoints and pseudo-states. Expand aliases, shorthands and logical properties into physical slots in **both LTR and RTL**. Reject incomparable rules that can match the same site and write the same slot in either direction. For example, `.foo` and `.bar` can co-match `class: "foo bar"`, and a `padding-inline-start` declaration can collide with `padding-left` in LTR or `padding-right` in RTL. Report both rule sites, the node site, direction and conflicting physical slot. Permuting top-level imports preserves semantics, pixels and the canonical `CompiledIr`.

A `let` in a style or nested predicate block is read-only and visible in the rest of that block and its nested predicate blocks. The compiler inlines the expression at each use. A style initializer can read tokens and environment projections admitted in a style expression and call pure functions. It has no `DataStore` slot of its own. Reject duplicate declarations in a block, cycles and effects.

A winner owns its value, dependencies, write route, commit policy and provenance together. Replacing it revokes any obsolete writer before publication. Descriptor effects prohibit selectors that can modify their own hit, layout or match inputs. An `@visual-from` projection edge stays in one instance and keyed occupant. Its source is a declared settled core/controller output, never another projection. A missing source clears the projection. Projected hover/focus bits disappear when false. Consumers may affect only approved paint/compositing effects, including motion proved independent of picking. Eligibility is a controller decision.

`@tokens { export accent.primary: Color = #346ada }` publishes a typed token. `@tokens { override app::accent.primary: #e86a33 }` shadows the locked `app` projection in the enclosing scope. Reject unknown, private or ambiguously imported targets and conflicting declarations in one scope. `$(app::accent.primary)` resolves only in that namespace. Lookup order is nearest lexical declaration, inner-to-outer named subtree layers, active mount layers and package defaults. Token expressions keep the declaring namespace. An override reads dependencies in its own lexical environment. Palette, contrast and density are independent. Slot content retains the caller theme. App and Studio share the semantic `surface`, `text`, `accent`, `border`, `status`, `space`, `radius` and `font` vocabularies. A theme application list expands its static spreads in place, using an inline list or a local constant list initializer. Check the expansion budget and resolve each entry as a theme name.

A file-form import in a `theme` block declares an exported token module as a companion palette. A file-form import of an exported token module from a package's `themes/` directory can also supply a base palette. Palette filenames are package-defined. Report equal-precedence companion conflicts at both imports.

Keyframes normalize `from`, `to` and percentage stops to offsets in `[0,1]`, rejecting duplicate offsets. Values must be static or theme-dependent, animatable and finite. Decorative markers use `@cue(...)`. A business `emit` may occur only at `to` or a percentage of exactly `100%`. Require a static action with no payload declared by the keyframes' defining module. Importing or exporting keyframes never confers permission to dispatch that action. Check the resolved host ID against the mount's grants and apply its publication and confirmation rules. Zero-duration finite timelines snap.

A `choreography` observes one finite unit-only enum expression per instance. Validate each source and destination against that enum. Reject duplicate names in a set and `from * -> *`. Expand into an indexed table on `(previous, next)` using two ranks:

| Rank | Coverage and conflict rule |
|---|---|
| 2, exact | `from A \| B -> B \| C` covers the Cartesian product of the two sets, skipping self-pairs. An empty expansion such as `from A -> A` fails. Duplicate exact coverage of any pair fails. |
| 1, single wildcard | `from S -> *` covers exits from the named source set and `from * -> D` covers entries to the named destination set, skipping self-pairs. Duplicate rank 1 coverage on the same side fails. |

For each non-self pair, take rank 2 if present. Otherwise take the unique applicable rank 1 edge. If both exit and entry wildcards apply, require an explicit rank 2 edge to resolve the ambiguity. With no edge, snap to the new resting state. Reject simultaneous writers of one target track. Initial observation records the previous state silently. Equal state produces no edge. Resolve `&handle` targets in this instance, including their enclosing compiler-keyed Presence sites. Optional absent targets skip their tracks. Unproved, recurring or foreign targets fail link.

Use one injected monotonic clock. On a committed edge let `t0` be its commit time. Link even forward target references to unique sites. Enter tracks bind the new candidate’s live generation. Exit tracks bind only retiring old generations and animate frozen paint samples. Skip absent targets. Exit offsets start at `t0`. Compute `exit_end` as the latest actual participating finite exit completion, including offsets and delays, capped by the profile exit limit (`t0` for an empty set).

| Handoff | Enter tracks and edge cues measure `at` from | Outgoing samples |
|---|---|---|
| Omitted | `t0` | Retain only participating finite exits until completion. |
| `wait-exit` | `exit_end` | Release the barrier when the last admitted finite exit settles. |
| `overlap(d)` | `t0` | Hold the admitted outgoing visual sample until `t0 + d`, freezing its last pose if its exit finishes sooner. Enforce the finite exit limit at admission. |

Handoffs affect visual clocks only. Destination layout, routes, focus and retirement settle at commit. Hold a delayed enter at its initial pose. On interruption sample the current pose at the new commit time, cancel the prior epoch’s tracks, pending cues and completions, and blend from that sample. A failed candidate leaves the existing epoch and clock origin intact. Deliver crossed markers once per `(transition_epoch, marker_id)` in time then source order, including time zero at start. Edge cues have static site IDs and carry their origin and seat.

On an admitted `@animation(restart: expr)` impulse, cancel the old epoch of that track, sample its current pose and restart from `t = 0` including any `0%` cues, subject to reduced motion. Restart requires finite iterations and an animation phase other than `"exit"`. A dynamic `delay` evaluates to a nonnegative `Duration` within the profile motion and exit ceilings. For example, `delay: min(idx * 30ms, 300ms)` offsets keyed rows by their current order. Negative evaluated durations fault and use the presentational fallback in Section 3.3. `Secret` taint in the restart or delay propagates to dependent timing, cue, emission and layout effects. Section 3.6 defines when an impulse fires.

Reduced motion settles the destination immediately, releases choreography barriers and skips decorative cues. Deliver pending terminal business emissions in source order with their original seat and valid generation. For a finite animation that snaps, deliver the last pending terminal crossing once, without replaying skipped iterations or a crossing already delivered. Rewinding or reopening never synthesizes a terminal crossing. Defer excess emissions under the ordinary bounded marker budget and issue the animation completion after delivery. Infinite `@animation` never participates in a handoff barrier.

### 3.5 Events and host settlement

Events, actions and enum cases use three closed payload forms:

| Shape | Declaration | Call or construction |
|---|---|---|
| Absent | `event activate()`, `action pause()`, `enum Phase { Idle }` | `emit self::activate()`, `emit pause()`, `Phase::Idle`. |
| Single positional | `event close(Request)`, `action cast(u64)`, `enum Notice { Message(String) }` | `emit self::close(request)`, `emit cast(id)`, `Notice::Message(text)`. |
| Named fields | `event drop(src: RowKey, dst: RowKey)`, `action resize_col(col: RowKey, width: Length)`, `enum Drag { Drop(src: RowKey, dst: RowKey) }` | Use named arguments in any order, covering each declared field exactly once. A one-field declaration such as `action update(value: Int)` uses this shape. |

Named fields use unique `V` names and the profile bounds their count. Check payload arity, shape, type, nullability and codec before dispatch or construction. Only a single positional payload can use `@codec`. A named-field action may be referenced directly by name in `emit`, `input_prompt` or `@shortcut`. To pass a first-class `Action<T>` with several data fields, use a closed struct `T` as the action's single positional payload. Named-field actions cannot be converted to `Action<T>`.

`on event[(bindings)] => ...` is the sole handler syntax for tags, templates and controller requests. A forwarded template event keeps the originating transaction and stops at its bound caller route. Reject event-forwarding cycles and bound chain length. A linked route table supplies both request availability and dispatch to `BaseRuntime`, `UiTree`, store and tools. Each row describes source, owner, payload kind, handler, effective write policy, eligibility and generation. At most one writer owns each request. On every delivery recheck the same row and generation used to arm the controller.

Capture one immutable `AuthoredEvent` with payload, origin, owner, seat, surface and transaction. A single positional event uses `on close(request)` to bind a local or `on close(_)` to discard it. Named-field bindings match by name, as in `on resize_col(col: key, width)` or `on resize_col(width: _width)`. `field: _` or omission ignores a field, and `auto: a` can bind a field named `auto`. Reject duplicate field bindings and binders on events without payload. Binders live only in their handler. A sole emission through a nullable action reference is unavailable while null. `MatchHandler` evaluates scrutinees once from the current staged snapshot, admits a block or one operation per arm, and applies the exhaustiveness, overlap and `Secret` control-taint checks used by other conditionals and matches.

1. Snapshot accepted state and live routes. Evaluate operations in source order, reading earlier staged UI-local writes. `set` requires a local writable target. `emit write_intent(target, value)` requires a host write route and produces a proposal. Disallow reading a base host path after proposing a write to it in this invocation, including via aliases.
2. Check all budgets, privacy, authorizations, confirmations, types and generations before any effect. Unhandled fault or stale route discards all staged effects.
3. Publish local writes then enqueue ordered intents under one `TransactionId`. Host acceptance determines model state and Undo. Drive any acceptance-dependent close or navigation from that accepted state.

Write targets are mutable local/extern declarations, explicit provider/parameter routes, constant verified vector channels or keyed `RowScope` fields. Ordinal list indices cannot identify writable business rows. Stamp writes with base path, channel, owner, complete typed key chain, binding and occupancy generations. Merge a channel into the latest parent on commit/cancel. `Begin`, `Live`, `Commit`, `Cancel` carry source, reason, seat, surface and transaction. One lease per eligible target/channel, first begin wins. Preserve drafts on a matching live rejection. Ignore stale receipts, duplicate acknowledgments and results older than the last accepted revision. Stable multi-target transactions pin the starting target set.

### 3.6 Portal, input, Presence and privacy

| Portal domain | Authority |
|---|---|
| Presenting surface and paint parent | Coordinate mapping, DPI, safe area, clip, compositing and placement. `@portal(to: &host)` targets the registered local host in `LayerStack::by_surface`, retaining its local panel transform, perspective, clip and admitted modal extent. |
| Lexical owner and slot caller | Parameter, let, output, provider and reference resolution. Projection carries the caller's scope and declared slot exports. |
| Logical opener and layer chain | Opening generation, command snapshot, dismissal, protected descendants, capture retirement and eligible focus return. Reject cycles. |
| Theme origin and overrides | Inherit the valid opener's theme, then apply explicit namespace, palette, contrast and density choices. Without a required opener use declaration scope. Slotted content retains caller theme. |

On a descriptor-approved retained node, `@portal(to: &panel)` creates a presentation layer at that host. Structural Presence controls its lifetime, optionally gated by a declared non-null Boolean Presence port. Modal behavior requires a separate request within the host’s granted extent. In Phase A check the presentation-parent and logical-opener graphs independently for cycles. An explicit `@anchor-to(expr)` may carry a registered domain-hit context. Its opener uses the registered canvas as logical opener and carries its domain target key and generation, transform snapshot and panel-space anchor rectangle. Placement and command dispatch revalidate that context without synthesizing a UI node for the hit.

Validate both opener and presentation host with their generation stamps. A missing required opener or host prevents opening or retires the active layer. No search by name in another surface. A presentation transfer rebinds geometry, invalidates obsolete hit, capture and focus receipts and resolves fresh input projections. Only an explicit host handoff can retain authorized focus/IME. `command-context` contributes `Missing` (inherit), `Value(Null)` (resolved nullable value), `Value(v)` or `Mask` (stop, including host inheritance). Modal dismissal has no closing effects until accepted. Revalidate command availability, captured target, focus, domain, mask, host grant and opening generation before dispatch, including post-close eligibility.

`$(env.*)` belongs to `(tree, presenting_surface)`. `$(input.device)`, `$(input.glyph-family)`, `$(input.engaged)` and named role reads such as `$(input.hud.device)` resolve from an injected `(tree, surface_generation, seat_generation)` snapshot, outside shared `DataStore`. A live tuple starts with its injected initial profile. A missing required seat binding fails admission. Rebinding roles or transferring surfaces invalidates only affected subscriptions and receipts. Press ownership persists through release/cancel. IME owns its composition keys before shortcuts. Keymaps capture the first stroke's route. A disabled match consumes the gesture. Hover lookup leaves focus in place. A prefix that is also a complete shortcut waits one second of injected time.

**Two-Phase Commit.** One input revision produces at most one publication epoch.

1. **Phase A, preflight.** Snapshot store, tree, seats, adapters, host resources and grants. Stage pure DAG updates, Presence inputs by descriptor phase, structure, business keys, winners, route changes, endpoint maps, controller preparations and resource reservations. Resolve affected candidate physical layout and placement, or prove conservative physical-pixel bounds including DPI, clips, effects, retained exits and concurrent surfaces. Reserve all CPU/GPU resources against the current quotas before Phase B may retire any owner. Under a conservative bound, final placement must be infallible within that reservation. Preparations operate on snapshots and return infallible commit plans. Apply the local presentation-fault policy before validating the candidate. A stale snapshot, invalid key, missing permission or failed controller preparation discards the entire transaction. No live mutation, store notification, action, capture release or host callback can escape.
2. **Phase B, single commit point.** Under one publication guard, park/retire old owners, freeze the previous display and leases subject to privacy revocation, revoke input, capture, commands, semantics, modal and active-descendant eligibility. Apply staged values and controller plans, install the admitted layout and placement within reserved bounds, settle focus, then publish tree, store, routes and epoch together. Deliver notifications and effects only after publication. A close and payload clear in one revision paints the previous content during finite exit. `display: "none"` does not issue a Presence request. Reopening samples the current pose and invalidates old transition/restore receipts. Forced retirement frees all logical descendant leases.

**Retained impulses.** `@animation(restart: expr)` and `@focus { request: expr }` observe the settled value of a comparable discrete expression (`Bool`, `Int`, `u64`, `RowKey`, `String` or a value-comparable unit or payload enum, optionally nullable). Reject `Number` and capabilities. Initial observation is silent. On later observations, fire once when the value differs from the previous value and the new value is non-null. Remember null observations so a return to a prior non-null value can fire again. A hot-reload `Preserve` keeps the last observation. The trigger sites are terminal sinks with no reactive output or write path into `DataStore`. Authored data-change handlers that write state would break the acyclic settlement graph and are excluded.

A focus impulse requests its retained node in Phase B `settle_focus` after layout, including scroll-into-view as needed. Enforce the active seat, surface, modal, focus eligibility and `Secret` rules. Ignore an ineligible request without discarding unrelated updates. If several eligible requests fire for one seat in the same revision, the last in document order wins.

`Secret` taints both data and logical ownership. Propagate through reads, lets, outputs, fields, length, format/interpolation, conditions and selected branches, controller projections, token aliases, row channels, slot and Portal ownership, layout, text measurement, hit geometry and cues. A public validity bit, `data-filled` or shape derived from a secret draft is Secret. No source declassification. A trusted host can explicitly authorize a separately declared public projection. A visually masked field still requires path privacy. Before publishing a transaction, check both data and control taint at every public effect: whether an action occurs, its target and payload, the occurrence, destination and value of public state writes, and cue or haptic selection, timing and delivery. A secret guard on an empty public action leaks its occurrence and fails admission. Apply the same rule to indirect routes, eligibility and style facts.

**Geometric taint containment.** The layout and hit-geometry taint of a masked text leaf's private `value` stops at the first proved enclosing box, which can be the leaf's own box. Admission must prove all of the following on the expanded candidate and its possible cascade winners.

- The text value belongs to a plain text leaf with a fixed `secret: true` mask and does not participate in selector matching. Masked intrinsic measurement and baseline use the public placeholder or empty text.
- Both outer axes of the box pass the independent allocation proof in Section 3.9. A fixed `clip-children: true` or `scroll-axis: "both"` clips both axes. The boundary admits no reveal extent or content-dependent scrollbar gutter, including a gutter inherited from its layout ancestors.
- The geometry stays in the proved inline layout chain. A Portal, layer, anchor, drag preview, custom control, virtual placement, or a property that reads and exposes the private content extent prevents this proof. A possible style change must preserve the proof or obtain fresh admission before publication.

With this proof, changes of secret length leave siblings' layout rectangles and hit bounds identical. Without the proof, geometry taint follows the layout owners and excludes public effects that depend on it. Handlers inside the boundary and an ancestor's own route remain subject to privacy checks. The proof applies only to propagation of text geometry. Eligibility, actions, writes, cues, selectors and exported values retain their original taint.

Only a trusted, explicitly granted submit route can issue an opaque one-shot host receipt bound to `(instance, occupant_gen, draft_rev, privacy_gen, tx)` and the designated recipient. On consumption atomically claim the unused receipt and revalidate the entire tuple, route and current host grant before releasing that exact draft. Reject replay, stale or revoked receipts. Ordinary emissions, including empty submits, convey no draft authority.

All public observers use one redaction gate for semantics, clipboard, relations, automation, traces, action/cue observations, DevTools, snapshots and pixels. Prepare a safe view from `(epoch, privacy_generation)` including exits, cache, textures, backdrops, material and offscreen inputs. Immediately before issuing bytes, geometry, `element_token` or `capture_id`, recheck both stamps. On change discard the result. If a safe view cannot be built, return `PixelsUnavailable(Privacy)`. CPU and GPU export consume only that redacted draw input. Tightening privacy revokes existing leases and observation tokens. Snapshots exclude secret, computed, projected and pooled-row values.

### 3.7 Windowed collections and inspectors

An eager keyed `for` validates every key in its input before publishing. In `for item [, idx] in (expr) key (k)` or its windowed form, the optional second, distinct binder is an `Int`, zero-based in the current rendered slice/window traversal. Both binders are loop-local. The index is presentation-only and cannot establish identity or a write target. No implicit index name is introduced. A virtual adapter supplies a revision, global dimensions/count, size model, windowed row/cell snapshots, and a lazy `VirtualKeyOracle` for index-to-key and key-to-index lookup. Validate global uniqueness at provider ingestion or incremental provider mutation. Mount checks only visible, sticky, pinned and overscan bands, plus explicitly requested lookups. Require one consistent revision for every query. A provider lacking this contract cannot claim windowed admission. Per-window work and scratch are O(W) in admitted occupants, independent of total dataset size. No full-list hash in a flush.

For a grid, row and column business keys form the ordered cell key. Never identify a cell by linearized display index. A two-dimensional adapter binds the item to `VirtualCell<T>` where `T` is its declared `cell_type`. The record has `row_key: RowKey`, `col_key: RowKey`, `row_index: Int`, `col_index: Int` (zero-based source coordinates), `region: Corner | ColumnHeader | RowHeader | Body` (unit enum) and `value: T`. Frozen leading rows and columns share the window revision. Both frozen axes select Corner, row only ColumnHeader, column only RowHeader, neither Body. Count each distinct required axis key within its capacity and each intersection once. Traverse cells in rendered row-major order. Layout, clipping, hit and focus share that partition. Budget both axes and their checked product. Prioritize visible, sticky and pinned work before overscan. If mandatory work exceeds capacity, fail preflight. Variable extents use estimates plus visible measurements, preserving a reading anchor `(key, within_item_offset)` or the next surviving neighbor then previous. Reveal by key and apply focus only after layout if owner, request, seat, surface and occupant still match.

Fixed pools require fixed topology. Bounded pools admit inner `@bounded` loops and reset-contracted `CONTROL_TAGS`. A writable `RowScope` names a verified adapter field/channel and stable key, with occupancy and source generations. Same-key data refresh preserves eligible drafts. On rebind or park revoke input, editor, focus, semantics, actions and pending receipts, cancel IME and reset local/controller state before reuse. An editor pin protects against ordinary eviction only. `A -> B -> A` never revives the first generation. Deferred drops recheck both ends. When a table has multiple row sources, priority is explicitly supplied row slot (including empty), non-null row list (including `[]`), then the window adapter. Switch owners transactionally even if keys compare equal.

`Consensus<T>` has exactly `Same(T)`, `SameNull`, `Mixed`, `Unavailable(String)`. Reject `Consensus<T?>` at link time. `Same(T)` holds a non-null value and `SameNull` represents uniform null. `Consensus<T>?` can represent absence of the entire projection. Keep driven status, edit eligibility and read-only reason independent of consensus. A reflected inspector declares model, rows, typed channel projections and edit-request ports through `reflection_inspector`'s descriptor. Each row owns `row.channels` ordered by its field schema. Read channel consensus or route directly there. No private store-path lookup or scan of other rows. Edits settle against stable host targets and latest accepted channel values.

### 3.8 Hot-reload survivor map

`&handle` is a lexical `NodeRef`, output/style target and potential correspondence witness. `key:` is a public lookup key and explicit retained identity. They can coexist and never overwrite each other. `@anchor` is solely a physical source-edit coordinate. It confers no retained identity or write access. Scope handle uniqueness to simultaneously live sites within one template instance and business-key chain. Reject duplicate public keys in their lookup domain. Bind automation to scoped test ID, epoch, tree, seat/surface where relevant and occupant. A reused `NodeId`, display index or source byte offset proves nothing.

Derive branch/site keys from normalized structural facts under the nearest proved owner. Use `slot:<name>` and projection occurrence, `if` site plus `then`/`else` side, and `for` site plus source/adapter identity and complete typed row/cell key chain. For `MatchNode`, key the branch under the site by the normalized tuple of typed discriminants or values along the full destructuring path, including the chosen OR alternative. Include nested variant discriminants and canonical named-field coordinates. `_`, `...` and bare binders contribute `Any` at the corresponding path. Reordering arms or refactoring nested matches into one multi-scrutinee match preserves eligible focus, drafts and IME when the normalized discriminant paths and owner correspondence agree. A monomorphized call still takes its identity from the caller's site.

Match sites by kind and unique normalized scrutinee/source or peer context under that owner, independent of byte offsets and unrelated sibling ordinals. Use an explicit `@key("id")` for genuinely ambiguous same-owner sites that require stable continuity. Reject duplicate explicit site IDs. When ambiguity remains, report loss of proof, never guess from equal pixels or equal source hashes.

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

Emit `PatchImpactReport` with one `Preserve | Reset(Reason) | Remove` decision for each prior affected node, the evidence/site, reason and resource outcomes; list newly entering nodes separately. Different session outcomes can coexist on a surviving node. Report a session reset when an edit invalidates a live resource even if tree storage survives. Preview and apply use the same decision procedure. A failed reload discards the candidate. Host revocation takes effect independently of that rollback: immediately invalidate affected live routes, leases, captures and receipts and preserve only still-authorized old state. Rollback cannot reinstate authority.

### 3.9 Admission and resource limits

Restricted mounts require dot-segment read/write/action grants, normalized slash-segment asset grants, scheme capability and explicit tag, attachment, adapter and material authority. Per-profile CPU bounds cover source bytes, nesting, expanded nodes, loop visits, bindings, computed vertices, expression work, string bytes, event ops, patch ops, style rules and keyframes. Charge actual expansion, list scans, shaping and dependency fan-out. Limit rejections name the exhausted dimension. A structural arithmetic fault is a distinct diagnostic.

**Independent container axes.** `@container(axis: inline)` proves width and `@container(axis: block)` proves height. An axis can be declared once on a concrete layout element. Check the proof at link time and again after expansion against the actual layout parents and possible cascade winners, including forwarded properties, instance styles and part styles.

- Each requested axis needs a guaranteed finite nonnegative definite size. Pixels, viewport lengths, root-relative lengths and admitted safe-inset lengths can establish it. Percentages require a definite allocation on that parent axis. For a grid parent, explicit and implicit tracks on that axis need definite minima and definite or positive fractional maxima. Repetition needs a fixed count.
- Each winning minimum and maximum must be definite or have the admitted automatic value. On a shrinkable flex main axis, require a definite minimum and independent parent allocation. A fixed zero `flex-shrink` removes that shrink dependency. A proved absolutely positioned box is outside flex shrinking.
- A content-coupled aspect ratio, a non-auto flex basis, a boxless target or an automatic scrollbar gutter on the measured axis prevents the proof. Include gutter dependencies through the layout ancestors. A fixed scrollbar policy can establish a stable gutter. A `display: "contents"` ancestor passes its allocation through to the real layout children.
- A layout or selector response using `$(self.width)` or `$(self.height)` may read only allowed proved axes and must not change a measured axis. Grid tracks, gaps and child alignment may respond inside independently allocated extents. A nonshrinking other axis can directly copy a proved extent with automatic min/max and stable gutters. Text can consume the derived extent when both dimensions are independent of its measurement. Content and available metrics do not establish an additional independent extent. Portable IR checks the proof independently of source syntax.

In `SurfaceFrame`, the initial layout and bounded `settle_container_metrics` correction run in the same frame, before hover reconciliation and `extract_draw_list`. Each binding consumes a metric at most once per independent layout revision. The total bound is the sum of metric dependencies on proved containers. First-frame extraction uses the corrected values instead of exposing the initial zero sample.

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

Check static maxima during linking and dynamic reservations in Phase A, including physical extent changes. Reserve against possible post-correction declarations before publication. A layer or backdrop blur that becomes active only after a `$(self.width)` response counts even when the initial sample keeps it inactive. Bound a conditional blur over all its result branches. Include the maximum admitted physical blur radius and offscreen samples. Zero forbids the resource. Unproved or excessive demands fail admission before allocating or publishing. Reuse scratch bitsets, vectors and layer targets after warmup. An unchanged isolated-layer frame allocates nothing. Retained hot paths must neither clone unchanged subtrees nor run a whole-tree validation scan.

## 4. Descriptor, manifest and wire contracts

### 4.1 Closed descriptor and engine manifest

`TagDescriptor` is a data-only registration. The built-in property schema, `CONTROL_TAGS` and each `CustomTagSpec` use the same validator. A tool can check without loading behavior. A preview reports a missing behavior as inert with limited coverage. Mount requires each active behavior, matching generation and descriptor digest before publication. Importing source or descriptors never registers executable code.

The tables specify **all** JSON members. `?` after a member name permits omission, `A[]` means JSON array, `A|null` explicitly admits JSON null, quoted words are exact strings. `str` is a nonempty Unicode scalar string, `id` a case-sensitive registry identifier, `type` a canonical linked type spelling, `u32` an integral JSON number in `[0,4294967295]`, `bool` a JSON Boolean, `digest` a lowercase 64-hex-character SHA-256 digest. `wire` is a checked Section 4.2 value. Keys in these JSON objects use the spellings shown (including underscores). Empty required arrays are explicit. A missing optional flag is false, an omitted optional set is empty, an omitted optional reference is absent. No additional members in any record. Wherever `nullable: bool` is present, `type` omits the outer `?` (reject redundant spellings). Nested nullability such as `List<Int?>` remains explicit.

Canonical monomorphized type names use `<defining_pkg>::<TypeName><Arg1,Arg2>` with the defining module's canonical qualifier and recursively canonical arguments, for example `app::AsyncState<List<domain::User>>`. Built-in containers use their canonical heads, as in `List<Int?>`. Expand aliases, preserve exact nullability and omit separator whitespace. The spelling is byte-identical across processes and consumers of the linked graph, including CLI, LSP, bindgen, JCS manifests and `.fretb`. Local import aliases have no effect on the spelling.

| Envelope record | Members |
|---|---|
| `TagDescriptor` identity | `schema: 1`, `package: id`, `key: id`, `contract: u32`, `behavior: id`, `capabilities: id[]` |
| `TagDescriptor` authoring (same object) | `properties: Property[]`, `positional: id or null`, `forward_groups: Group[]`, `variants: Variant[]`, `slots: Slot[]`, `ports: Port[]`, `parts: Part[]`, `events: Event[]`, `outputs: Output[]`, `focus: Focus`, `active_descendant: id or null`, `public_parts: PublicPart[]` |
| `TagDescriptor` resources (same object) | `adapters: Adapter[]`, `reset_contract: Reset or null`, `material_uniforms: Uniform[]`, `types: TypeSpec[]`, `assets: AssetSpec[]`, `directives: DirectiveSpec[]` |

| Record | Members and closed alternatives |
|---|---|
| `Property` | `key: id`, `type: type`, `nullable: bool`, `modes: Mode[]`, `effects: Effect[]`, `forward: bool`, `port?: id`, `aliases?: id[]`, `codec?: id`, `required?: bool`, `default?: wire`. Mode is `fixed`, `read` or `write`. Effect is `layout`, `paint`, `hit`, `a11y`, `control`, `identity`, `match` or `privacy`. Native layout types include `"Size"` and `"TrackSize"` directly, including `"List<TrackSize>"` for grid track lists. |
| `Group` | `id: id`, `properties: id[]`. Lists canonical effective property IDs. The shared manifest maps style groups such as `paint`, `typography` and `motion` to canonical slots and allowed effect sets. `typography` and `motion` name groups only. `Property.effects` lists the actual effects (e.g. layout and paint for font size, paint for opacity). Every group grant checks those effects. Source `Props<...>` uses the registered type spelling, e.g. `Layout`, `Paint`, `A11y`. |
| `Variant` | `id: id`, `kind: "enum" or "tagged"`, `cases: VariantCase[]`, `tag_field?: id`. An enum forbids `tag_field` and shares the source enum wire contract in Section 4.2. Registered tagged records require a discriminant field and disjoint case schemas. |
| `VariantCase` | For enums, exactly `{"name":id}`, `{"name":id,"payload":type}` or `{"name":id,"fields":NamedPayloadField[]}`. `name` is `T`. For a tagged record case use `name: id` and `payload: type` naming its record type. |
| `Slot` | `id: id`, `mode: "fragment" or "anchor" or "relay"`, `exports: SlotExport[]`, `required: bool`, `part?: id`. `SlotExport` has `name: id`, `type: type`, `nullable: bool`. Scoped means a slot has typed exports. |
| `Port` | `id: id`, `property: id`, `default?: id`, `request?: id`, `phase: "presence" or "payload"`, `commit: Commit[]`. `Commit` is `change`, `blur` or `enter`. Order defines default first. A writable port requires a nonempty unique commit list and a matching request. |
| `Part` | `id: id`, `role: "primary" or "decorator"`, `placement: "root" or "child" or "descendant" or "descendant-of" or "child-or-child-of"`, `parent?: id`, `required_when?: id`, `min: u32`, `max?: u32`, `key?: id`, `pair?: id`, `routes?: id[]`. Omitted maximum is bounded by the profile. For a decorator, empty routes means observe only. |
| `Event` | `key: V`, `owner: id`, `payload: PayloadSpec`. Native event keys use the same snake_case spelling as template events and `on` keys. |
| `PayloadSpec` | Exactly `{"kind":"none"}`, `{"kind":"value","type":type,"nullable":bool,"codec"?:id}` or `{"kind":"fields","fields":NamedPayloadField[]}`. |
| `NamedPayloadField` | `name: V`, `type: type`, `nullable: bool`. The list is nonempty and bounded by profile. Names are unique and authored order is preserved. |
| `Output` | `key: id`, `source: id`, `owner: "controller" or "core"`, `type: type`, `visibility: "public" or "secret"`, `use: "value" or "paint" or "presence-bit" or "attribute" or "semantics" or "input" or "layout"`. Effective taint can exceed declared visibility. |
| `Focus` | `owner: id`, `parked_input: bool`. A keepalive cannot grant interaction eligibility to a retired occupant. |
| `PublicPart` | `key: id`, `part: id`, `cardinality: "one" or "optional"`, `style_groups: id[]`. Public style membership and private control attachment are separate. |
| `Adapter` | `id: id`, `viewport: id`, `topology: "fixed" or "bounded"`, `dimensions: 1 or 2`, `capacity: u32`, `reset: id`, `lease: id`, `row_type?: type`, `cell_type?: type`, `writable_fields: id[]`. Require only `row_type` for one dimension and only `cell_type` for two. The latter supplies `T` in `VirtualCell<T>` (Section 3.7). Admitted axis capacities have checked product at most `capacity`. Reset and lease IDs resolve to pinned protocols. |
| `Reset` | `id: id`, `revoke: id[]`, `restore: id[]`. Registry protocols enumerate owned resources and state fields. Require proof of complete revocation/restoration for every recyclable control or host child. Null bars recycling a stateful owner. |
| `Uniform` | `name: id`, `type: "float" or "vec2" or "vec3" or "vec4" or "u32"`, `semantic?: "linear-rgba"`, `offset: u32`, `required: bool`, `default?: wire`. Name is a semantic source `V`. Offset is host reflection metadata only. |
| `TypeSpec`, `FieldSpec` | `TypeSpec` has `id: id`, `codec: id`, `fields: FieldSpec[]`. `FieldSpec` has `key: id`, `type: type`, `nullable: bool`, `required: bool`, `writable: bool`. |
| `AssetSpec`, `DirectiveSpec` | `AssetSpec` has `id: id`, `codec: id`, `capabilities: id[]`. `DirectiveSpec` has `key: id`, `payload: id`, `owners: id[]`, `capabilities: id[]`, `dependencies: id[]`. Payload ID selects the shared typed reader. |
| `EngineSchemaManifest` | `descriptor_schema: 1`, `engine_contract: u32`, `tags: TagPin[]`, `general_properties: digest`, `intrinsics: digest`, `codecs: digest`, `directives: digest`, `effects: digest`, `capabilities: digest`, `reflection: digest`. Each digest pins a JCS registry snapshot including its types and semantics IDs. |
| `TagPin` | `package: id`, `key: id`, `contract: u32`, `descriptor: digest`. Exactly one per stable package/tag pair, ordered by package then key. |

Relative part placements require `parent` in the same controller. `descendant-of` requires a logical descendant of that part. `child-or-child-of` accepts a direct child of the control root or of that part. Other placements forbid `parent`. Reject self references and relative parent cycles. `required_when` names a distinct companion part in the same instance: enforce `min` when that companion is present, always enforce `max`. Without the condition `min` always applies. Presentation reparenting preserves logical placement.

Construct the **effective property table** by merging shared `GENERAL_PROPS` and tag-local property definitions before resolving aliases, position, ports or grants. Reject conflicting definitions, normalized alias collisions, unknown types/codecs, unknown effects or undeclared fields. A group may include only forwardable properties with effects within the grant. Never skip validation because a selector mentions the spelling or because a tag handles haptics. Validate backreferences in both directions, request payload and port types, default property suitability, placement bounds, reciprocal key pairing, ownership of output/focus/active-descendant, slot exports, endpoint cardinality, adapter limits and reset coverage. `root` is the retained control root. Other owner references must resolve to admitted parts. Validate descriptor defaults against nullability and codecs. A presentation slot must have a valid initial display value, including the schema's absent-property value where admitted. The positional property must exist, accept one input and have no duplicate mapping. Descriptor-owned lowering includes `hold-duration: Duration`, `cancel-threshold: Length`, `delay: Duration` and the native `text`/`icon` shorthands. Reject unresolved relative lengths where a control requires logical pixels.

Reject duplicate JSON members, unknown fields, unknown enum values and missing capabilities before canonicalization. Set arrays (capabilities, modes, aliases, effects, group properties, routes, style groups, reset sets, owners, dependencies and writable fields) must be unique and ordered by ascending UTF-16 code units. Preserve all other array orders, including commit priority, subject to specified sort requirements. RFC 8785 JCS serializes recursively sorted object keys, canonical strings and numbers as UTF-8 without normalization. Hash **exactly those bytes** with SHA-256 and store the digest outside the hashed object. Apply the same rule to the manifest. The `general_properties` digest includes group IDs, canonical membership and source spellings. The `effects` digest pins effect semantics and allowed sets per group. A lock pins both manifest and descriptor digests. Require cross-process equality across CLI, LSP, bindgen, runtime and patching.

Preserve input member presence, array order and original numeric lexemes through recursive type and codec validation. Canonicalize that validated input without expanding defaults or dropping explicit members. Before hashing, re-decode the JCS bytes by the same schema and require exact typed equality throughout. Never convert an `i64` default lossily to `f64`: reject `9007199254740993` if JCS would emit `9007199254740992`, including inside an enum, record or list. The tagged decimal `u64` representation preserves the full unsigned range under JCS. A decoder must never round a descriptor default into a different valid registration.

`@material(mat, params: { intensity: gain })` maps semantic fields through `material_uniforms`. Validate field existence, type, default/requiredness, natural alignment (4, 8, 16, 16, 4 bytes respectively), nonoverlap and end within the 64-byte payload. A `vec3` occupies three 4-byte components. Only `vec4` permits `semantic: "linear-rgba"`, accepting a `Color` as straight linear RGBA with finite f32 components and preserved HDR range. A `u32` uses exact unsigned integer bits. Retain the static layout in pending mode. The `registered-material-id` codec maps reserved zero to Pending, acquiring no custom lease. Ready requires live registration, matching generation and layout digest. Reject unknown or stale nonzero IDs before publish. Commit resource replacement and lease invalidation in one revision. Carry resource direction, owner, transfer, sampler and alpha metadata through the host seam. Reject read/write feedback and unsupported target effects. CPU and GPU consume the same draw commands, with declared host capabilities for custom draws.

### 4.2 Action and value wire representation

The closed JSON action envelope contains exactly `action` (the exact host ID) and `payload`. `ActionWirePayload` has three disjoint shapes. Absence uses `"absent"`, a single positional value uses `{"value":...}` including explicit null, and named fields use `{"fields":{...}}`:

```json
{"action":"hud.pause","payload":"absent"}
```

```json
{"action":"editor.note","payload":{"value":null}}
```

```json
{"action":"hud.cast","payload":{"value":{"$u64":"18446744073709551615"}}}
```

```json
{"action":"table.resize_col","payload":{"fields":{"col":"name","width":"180px"}}}
```

`action update(value: Int)` uses `{"fields":{"value":42}}`, while `action update(Int)` uses `{"value":42}`. Reject a missing payload member, bare `payload:null`, or a shape inconsistent with the signature. Reject unknown, missing or duplicate fields, extra arguments and conflicting alias signatures before delivery. Resolve the action ID to its schema, then decode each collection item, record field or variant payload under that declared type. An untyped envelope uses dynamic `Value` rules. A pinned codec supplies alternate boundary representation for a single positional value.

A `u64` position accepts exactly the single-member object `{"$u64":"D"}` where D is `0` or `[1-9][0-9]*` in the unsigned 64-bit range. Reject JSON numbers, signs, padding, leading zeroes, exponents and overflow. Decode that wrapper at a `u64` position, at the unsigned alternative of a `RowKey`, or at a dynamic `Value` position. At a dynamic position any object with a `$u64` member must match the wrapper exactly, including when nested inside a dynamic list or object. Keep unsigned values unsigned in keys, storage, reflection, generated Rust and dispatch.

`Map<T>` is a JSON object with unique string keys. Validate each member value recursively against `T`, including its nullability and wire bounds. The map's own `$u64` member is an ordinary key. For `Map<String>`, `{"$u64":"18446744073709551615"}` is a one-entry map. For `Map<Int>`, `{"$u64":7}` is a one-entry map. For `Map<Value>`, `{"$u64":{"$u64":"7"}}` is a one-entry map whose value is an unsigned integer. Reject duplicate keys after decoding their spellings. Lists require arrays and records require objects obeying their declared shape.

An enum uses its exact case spelling in one of three encodings:

| Case | JSON |
|---|---|
| Unit | `"Idle"` |
| Single positional | `{"Message":"Hello"}` |
| Named fields | `{"Drop":{"fields":{"src":"a","dst":"b"}}}` |

Decode by the declared type and case signature. Reject unknown cases, wrong shapes and extra or duplicate members. A `Size` encodes as the string `"auto"` or a canonical `Length` wire value such as `"180px"`. Defaults, JCS and generated bindings use the same schema-directed representation under their respective bounds.

Other wire primitives are JSON null, Boolean, string or schema-checked finite number. `Int` requires an integral decimal JSON lexeme and decodes exactly against the signed 64-bit bounds without a floating intermediate.

> **Web and WASM host requirement.** Hosts that use the full `Int` range must preserve the original JSON number text until signed decoding. Native `JSON.parse` converts numbers to IEEE 754 `Number` and can silently round integers outside `[-(2^53 - 1), 2^53 - 1]`. An ordinary reviver receives that rounded number. Use a lossless BigInt parser, a source-text reviver that builds a BigInt from the original lexeme, or a generated bindgen decoder that reads the original JSON bytes.

### 4.3 Four-layer revision matrix

| Layer | Identity and handoff | Mismatch behavior |
|---|---|---|
| `@fret(N)` | Strict source reader for `N` produces a typed-source candidate, with original spans for tools. | Unknown revision gets TokenTree indexing only. |
| `EngineSchemaManifest` | Link using pinned effective descriptors, type/codec/intrinsic tables, capabilities, catalogs and reflection. Record the manifest and individual descriptor digests plus external pins. | Missing capability or digest mismatch rejects link/admission. |
| `CompiledIr` | Span-free, grammar-revision-erased data with explicit IR schema ID, typed indices, checked DAGs, route and budget tables. Optional separate `DebugMap` maps IR sites to physical source revisions. | Unknown IR schema, invalid indices, cyclic graphs or failed limits reject before use. Debug data grants no runtime authority. |
| `.fretb` | Offline container identifies container format, IR schema, section bounds, content digest, engine manifest and required descriptor digests. A shipping loader validates bounds, lengths, disjoint sections, digests, capabilities, resource budgets and active behavior registrations. Independently verify or recompute types, routes, authority, data/control taint, effects and budget bounds from executable IR under host-pinned descriptors and current grants. Reject any mismatch with supplied side tables. A digest alone cannot establish these proofs. Mount the validated IR with zero source parsing and zero `fret-syntax` dependency. | Unsupported format or stale/corrupt/inadmissible data rejects the candidate subject to independent host revocation. Never select source syntax from binary or engine ID. |

The same surface contract admits future optimizations in loaders and offline `.fretb` compilers. A host-supplied constant table for `extern readonly` can be pinned at mount admission for constant folding and dead-branch elimination. An optimizer may bake static subtrees into structure-of-arrays read-only archetypes. These transforms must preserve effects, identity, privacy, admission checks and settlement observables. A zero-copy `#[repr(C)]` push-constant path applies only to closed `extern readonly` structs whose fields are fixed-size scalars or vectors with the natural 4-, 8- or 16-byte alignment of Section 4.1. It requires a `u64` dirty-field mask and excludes nullable fields and `Secret` data or control taint. These are binary and bindgen implementation seams under existing syntax.

### 4.4 Source and edit contracts

`fret-syntax` reconstructs `lossless_print()` from ordered CST leaves, including malformed ranges and BOM. Synthetic tokens print no bytes. Recovery consumes input or exits a delimiter frame, bounded by the profile. An unclosed interpolation, raw string or comment may own the suffix to EOF. Incremental lexing restarts at a known mode/stack checkpoint, reuses only a suffix with equal tokens and exit state, and widens to a full parse if needed. Cold and incremental CST, diagnostics, exports and HIR must agree. Runtime retains neither CST nor old source revisions.

`fret-tooling` pins source bytes, dependencies, manifests, profiles and catalog revisions. `fret-lsp` maps stable diagnostic codes and primary/related byte spans to the requested document version. Completion may use a recovering index. Rename, format edits, patch, publication and bindgen require the relevant strict proofs. Format preserves import, child, rule and handler order, comments, query/selector adjacency, hard ends and unknown balanced bytes. Test idempotence and return sorted nonoverlapping, revision-checked edits.

`PatchOp` addresses physical URI, declaration, lexical site and syntactic role, optionally a unique `@anchor`. Pin exact baseline bytes, ordered projections, lock entries and the requested operations. Require old-value/absence expectations. Reject overlapping or ambiguous edits, shared-definition/call-site confusion and stale baselines. Recompile all affected projections and report effective winner, wire, privacy and session changes. Recheck baseline and writable targets before a journaled atomic publication. Roll back only staged bytes still equal to the journal's after-image. Preview cannot publish. Three-way package updates require original projected base bytes.

`@deprecated(note: S [, since: S])` is a compile-time suffix on `template`, `struct`, `enum`, an enum case, `type`, `const`, `fn`, `context`, `param`, `event`, `action`, `slot`, `export @part`, a struct field, `theme` or `keyframes`. A reference issues a nonfatal deprecation warning and LSP marks the symbol deprecated. Leading contiguous `///` lines attach to the immediately following declaration, field, case, parameter, slot or exported part. LSP exposes this metadata in hover and completion. For emitted Rust items, bindgen forwards docs as `///` and deprecation as `#[deprecated(note = ..., since = ...)]`, omitting `since` when absent. Docs and deprecation metadata erase before runtime IR and `.fretb`.

Hard naming rules are defined by Section 1 and the descriptor schema. Use `T` (PascalCase) for type-like declarations, enum cases and type parameters, `V` (snake_case) for contract fields, events, handles and value symbols, and `Key` (kebab-case) for presentation names such as properties, parts, slots, classes and token segments. `LocalBind` is available only at the local binding sites in the grammar. The compiler and LSP also report the following lints. They warn by default and are denied by `--deny-warnings` and publication:

| Lint | Rule |
|---|---|
| `non_standard_acronym` | Apply Rust RFC 430 acronym casing, as in `HudPhase`, `HdrHeadroom`, `SrgbColor` and `RowId`. |
| `unused_binding` | Diagnose unused lets, loop binders, function parameters, handler binders and pattern variables. `_` and `_name` explicitly opt out. |
| `non_snake_module_filename` | Use `snake_case.fret` filenames. Package names use kebab-case, host wire IDs dotted snake_case, and asset and cue paths lowercase slash-separated segments. |
| `rust_keyword_collision` | Warn when an exported name or field would require a Rust raw identifier such as `r#type`. |

`fret-bindgen` emits nominal Rust enums, structs, typed paths, `Option<T>`, lossless `u64` and schema-proved codecs. It preserves type parameters on public generic value declarations such as `pub struct SelectOption<T>` and checks each concrete host use. Payload shapes map to Rust unit, tuple and struct variants. For example, the corresponding actions produce `Action::Pause`, `Action::Cast(u64)` and `Action::ResizeCol { col: RowKey, width: Length }`. Source enum cases produce equivalents such as `Idle`, `Message(Arc<str>)` and `Drop { src: RowKey, dst: RowKey }`. Generated `Size::Length` wraps `fret_core::layout::Length`, including `Length::Auto`. `Size::Calc` carries calculation text checked by the runtime wire codec during encoding.

Validate Rust edition names and normalized collisions, host aliases and vector-channel vs flat-key identity. Emit manifest entries for types, paths, template contracts, slots, public parts, assets and locked dependencies. A dynamic host decoder checks the same envelope as generated bindings. Presentation-only changes with identical generated bytes preserve the generated file.

## 5. Normative examples

Each block is a separate module. The declared package interfaces and injected fixture inputs are part of each example. Compile against their pinned descriptors and catalogs.

### 5.1 App button and decorator stack

The Button skin owns `variant`, `size` and the public caption endpoint. `base_button` supplies the unique primary press and context target, with root focus when no private trigger is supplied. Its fixture grants the forwarded layout, paint and accessibility groups, including width and flex growth. `text` accepts one positional string. The base descriptor has no dependency on skin enum types.

```fret
@fret(1)
export enum ButtonVariant { Solid, Secondary, Ghost }
export enum ButtonSize { Sm, Md, Lg }

/// Text color for a hovered button in the nearest panel.
export context button_accent: Color = #fff

@style-facts {
    variant: ButtonVariant
    size: ButtonSize
}

style (.app-button) {
    padding-inline: 12px
    [size=Sm] {
        padding-inline: 6px
    }
    [size=Sm][variant=Secondary] {
        bg: #394553
    }
}

export template Button {
    param label: String = "Apply"
    param variant: ButtonVariant = Solid
    param size: ButtonSize = Md
    event activate()
    forward root: Props<Layout, Paint, A11y>
    consume button_accent as accent

    base_button &control {
        @fact(variant, variant)
        @fact(size, size)
        ...root
        class: "app-button"
        style {
            :hover:not(:disabled) {
                color: accent
            }
        }
        on press => emit self::activate()
        text(label) {
            export @part(caption)
        }
    }
}
```

The following entry imports that module as `app`. The pinned overlay module exports two observers, `Tooltip` and `HoverCard`, and a `Popover` with an inout `open` port, an `open_change(Bool)` event and an exclusive `context` route.

```fret
@fret(1)
import "button.fret" as app
import { HoverCard, Popover, Tooltip } from "overlays.fret"
action save() = "editor.save"
action report_options(open: Bool) = "editor.options_open"

export template SaveTools {
    state options_open: Bool = false
    box {
        display: "contents"
        provide app::button_accent: #d6e8ff
        app::Button &save_button(label: "Save", variant: Secondary, size: Sm) {
            root {
                width: auto;
                flex-grow: 1
            }
            on activate => emit save()
            style (::part(caption)) {
                color: #fff
            }
        }
        Tooltip(message: "Save changes") @attach-to(&save_button)
        HoverCard(title: "Pending edits") @attach-to(&save_button)
        Popover(title: "Options", open <=> options_open) @attach-to(&save_button, route: context) {
            on open_change(open) => emit report_options(open: open)
        }
    }
}
```

The fixture grants paint and typography on `caption`, and `box` admits static `display: "contents"`. Tooltip takes `message: String` and HoverCard and Popover take `title: String`. The two observers share the Button primary while Popover claims its context route. A press yields one `editor.save` action without a payload. An open change emits `editor.options_open` with its named Boolean field. A second context opener on the same target fails link.

The Dialog skin publishes the footer row and forwards its paint grant through one template call. Its package-only surface passes a typed dismissal value to the caller's footer slot. `open` controls the presence of this nonmodal presentation.

```fret
@fret(1)
export(package) struct DialogAction<T> {
    label: String
    value: T
}

export(package) template DialogSurface<T> {
    param title: String
    param dismiss: DialogAction<T>
    col {
        text(title)
        row export @part(inner-footer) {
            slot actions(dismiss) {
                text(dismiss.label)
            }
        }
    }
}

export template Dialog {
    param title: String
    param open: Bool = false
    if (open) {
        let dismiss: DialogAction<String> = { label: "Close", value: "Dismiss dialog" }
        DialogSurface(title: title, dismiss: dismiss) {
            export @part(footer = inner-footer, styles: [paint])
            slot actions(dismiss: button) {
                text(button.label) {
                    aria-label: button.value
                }
            }
        }
    }
}
```

`inner-footer` has cardinality `one` within each live surface. The forwarded `footer` is `optional` because the call is conditional.

### 5.2 Studio menu, split panes and reflected channels

The pinned Studio fixture barrel uses `export import` for its components and exports `MenuItem`, `MenuBar(menus: List<MenuItem>)` with `event select(RowKey)`, and `SplitPanel` with an inout `ratio: Number` and `first`/`second` slots. The registered `reflection_inspector` reads `model: InspectorModel` and exposes read-only `rows: List<InspectorRow>`. Its native `rows` output has `use: "value"`. Each row has `id: RowKey`, `label: String` and `channels: List<InspectorChannel>`. Every row has at most four channels. Each channel has `id: RowKey`, `label: String` and `value: Consensus<Number>`. Keys are unique within each collection. The ratio port commits on change. The descriptor grants the `sections` part on the view container. This inspector presents numeric channels without acquiring an edit lease.

```fret
@fret(1)
import "@fret-ui/studio/index.fret" as studio
const max_channels: Int = 4
extern readonly menus: List<studio::MenuItem> = "editor.menus"
extern readonly selection: InspectorModel = "editor.selection"
action choose(item: RowKey) = "editor.choose"

fn format_reading(reading: Consensus<Number>) -> String {
    let label = match (reading) {
        Same(n) => f"{n:.2}",
        SameNull => "Unset",
        Mixed => "Mixed",
        Unavailable(reason) => reason,
    }
    label
}

export template WorkbenchInspector {
    param model: InspectorModel
    reflection_inspector &inspector {
        model: model
        box @part(sections) {
            for row in (&inspector.rows) key (row.id) {
                box {
                    text(row.label)
                    for channel, idx in (row.channels) key (channel.id) {
                        @bounded(max: max_channels)
                        box {
                            text(f"{idx}: {channel.label}")
                            text(format_reading(channel.value))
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
            on select(item) => emit choose(item: item)
        }
        studio::SplitPanel(ratio <=> split) {
            slot first {
                text("Scene")
            }
            slot second {
                WorkbenchInspector(model: selection)
            }
        }
    }
}
```

Moving the divider commits a local ratio. Choosing a menu entry emits its typed key. Reordering fields preserves the matching row/channel identities. A mixed value, an explicit null and an unavailable reason have distinct displays.

### 5.3 Game HUD, local Portal and input prompt

The host binds role `hud` to the presenting seat, supplies a finite phase and an HDR-capable surface, and registers `phantom.ultimate` with prompt geometry and localized accessible alt. The Fluent message `hud.hold` declares scalar `ability` and inline `key`. Its translation may place either first. `rich_text` maps its positional input to its rich content property. The fixture grants a local portal host on the panel, a presentation layer on the cut-in box and a focusable, pickable `trigger` box on `hold_button`. It admits the decorative cue and its haptic for seat `hud` and supplies `notice` under the declared enum wire contract. Here the cut-in layer belongs to the HUD's local panel even on a world-space surface.

```fret
@fret(1)
export enum HudPhase { Hidden, Intro, CutIn }
export enum HudNotice { Ready, Message(String) }
extern readonly notice: HudNotice = "hud.notice"
extern readonly phase: HudPhase = "hud.phase"
action ultimate() = "phantom.ultimate"

export theme hud_plate {
    @tokens {
        export accent.signal: Color = oklch(0.8, 0.15, 55deg)
    }
}

keyframes plate_in {
    from {
        opacity: 0
    }
    to {
        opacity: 1
    }
}

keyframes plate_out {
    from {
        opacity: 1
    }
    to {
        opacity: 0
    }
}

keyframes charge_pulse {
    from {
        opacity: 1
    }
    50% {
        opacity: 0.65
    }
    to {
        opacity: 1
    }
}

export template PhantomHud {
    state charge_seq: Int = 0
    choreography hud_flow(phase) {
        from Hidden -> Intro {
            &status {
                play plate_in duration: 220ms curve: "ease-out" phase: enter at 0ms
            }
        }
        from CutIn -> Hidden {
            handoff: wait-exit
            &cutin {
                play plate_out duration: 80ms curve: "linear" phase: exit
            }
        }
        from Hidden | Intro -> CutIn {
            handoff: overlap(40ms)
            cue("phantom/cutin", haptic: "heavy") at 0ms
            &cutin {
                play plate_in duration: 160ms curve: "ease-out" phase: enter at 40ms
            }
        }
    }

    col &panel {
        @input-seat(hud)
        @portal-host(space: local, clip: panel, modal: local)
        @theme(apply: hud_plate)
        grid {
            columns: [minmax(120px, auto), 1fr]
            text &status(match (notice) { Ready => "Ready", Message(msg) => msg }) {
                color: $(accent.signal)
            }
            hold_button &charge {
                hold-duration: 700ms
                on press => {
                    set charge_seq = charge_seq + 1
                    emit ultimate()
                }
                box @part(trigger) {
                    @focus {
                        left: auto
                    }
                    @animation(
                        frames: charge_pulse,
                        duration: 180ms,
                        curve: "linear",
                        track: "charge",
                        restart: charge_seq
                    )
                    rich_text(
                        t(
                            "hud.hold",
                            args: { ability: "Rift" },
                            inline: { key: input_prompt(ultimate, seat: hud) },
                        ),
                    )
                }
            }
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

Holding through the threshold emits one no-payload action and restarts the charge pulse on the retained trigger. The prompt follows this seat's glyph family and its accessible text follows translation order. The admitted cut-in edge cue fires once on entry in normal motion. An initial `CutIn` observation is silent. On `CutIn` to `Hidden` only the retiring generation paints its finite exit. In reduced motion the cut-in settles without replaying intermediate cues.

## 6. Conformance and implementation gates

Use physical `registries/`, `registries/stories/` and `examples/` sources as the primary integration corpus. Pin ordered asset, descriptor, behavior, catalog, reflection and policy inputs. Check embedded production byte parity and keep story-only dependencies out of install and bindgen. Worked examples and synthetic negatives supplement the real corpus. Compare observable actions, focus, receipts, semantics, paint order and retained correspondence through normal entry points.

| Gate | Required discriminating cases |
|---|---|
| Syntax and recovery | BOM, CRLF, illegal controls in every mode, large unknown revision, `Pipe` vs `Or`, nested generics, string unions, exponent units, bounded kebab keys, ternary precision 0/18/19, unclosed groups and repeated headers. Parse, lower and format a multi-line structural OR arm. Check `$(k-2.foo)`, `$(k-1e-2)`, a generic closer adjacent to `=`, multi-line raw text and a precision comment containing `}`. Rebuild bytes from CST leaves. Compare cold and incremental edits including sliced `NUM_CANDIDATE` spans, emoji and invalid UTF-16 edit boundaries. |
| Predictive dispatch | Exercise every decision in Section 2.1 with a distinct successful successor and malformed successor. Include `root:`, `root {}`, `ui::root {}`, a native node with a root block, each export context, `:not(` vs a state, named binding vs positional expression, keyword properties, every edge/track head and a qualified tag unknown to the parser. Verify that `else-mode:` remains an ordinary property and `style::Button` parses as a qualified node. Check CST ownership and the diagnostic span for a misplaced `export @part`, a handle after `Actuals`, unknown track fields and duplicate modifiers. Require identical trees with empty and populated registries. |
| Linking and schema | Reject unknown types, heterogeneous `List<Int>`, `Empty(typo: 9)`, undeclared attrs/haptics, alias collisions and private endpoints. Check every built-in's effective groups, actual position, and custom `timeline::Scrubber` resolution. Permute named directive fields. Check nominal type cycles, relative parts and nested lossy `i64` defaults. Verify the `Int` minimum in expressions and patterns, JCS digests, rejection of forged IR side tables and generated Rust compilation. |
| Composition and cascade | Compare nested predicate winners against flat equivalents and assert linear storage in authored predicates. Exercise all four layers, bare/default layer, library export prohibition, closed root grants, optional/forwarded parts under all three selector heads, scoped relay, decorator conflicts, static contents and deletion of a style without changing property validity. |
| Settlement | Distinguish omitted, provided null and connected null through a forwarding chain with two optional parameters and a local writer. Replay `hold_button` arming, payload binder scope, strict routes, one-way control and modal close+clear+reverse. Compare no payload, explicit null, full unsigned range, typed `$u64` map keys, malformed dynamic wrappers and invalid envelopes. Race late receipts with route replacement. |
| Fault isolation and privacy | Pair dynamic zero division on a meter with unrelated valid modal open and confirm the modal commits while the meter retains its value. Pair close with duplicate keys and confirm the entire candidate is discarded. Test inverted clamp, overflow, skipped operands, rejected event batch and denied permission. Race privacy changes with capture, draft replacement and one-shot submit replay. Check exact sibling layout and hit bounds around a contained masked editor, and reject the equivalent public route next to an uncontained private field. Check secret-derived validity, action occurrence/target, public writes, haptics and text exports. Race failed reload with grant revocation. Reject physical extent overflow before retirement. |
| Ownership and survival | Insert an unnamed sibling before a focused named editor during IME and compare report with actual retained session. Move the same editor to a different owner and require reset. Reorder match arms, rename a handle with stable `key:`, change only `@anchor`, restyle in place, recycle `A -> B -> A`, transfer a Portal and rebind one seat in two trees sharing a store. |
| Windows and presentation | Double off-window rows at fixed W and verify no additional row reads/hashes or mounts. Exercise 2D swaps, clipped capacity, reset-contracted editors, `row.channels`, mixed consensus and held-lease revocation. Verify local Portal geometry, HDR gradients, pending/ready reflected material, accessible prompt alt and locale rollback. Verify terminal-only keyframe emissions, reduced-motion delivery and permission checks for imported animations. |
| Cost and parity | Record candidate visits, subscribers, allocations, retained bytes, uploads and GPU reservations. Test each ceiling at and above its limit. Reserve first-frame layer and blur demand activated by a corrected container metric, and check the corrected draw commands. Warmed no-op and incremental flushes including controller sync allocate zero. Warmed unchanged frames upload zero instance/atlas bytes. Measure isolated layers on a real adapter, compare CPU/GPU extraction, inspect rendered output and verify bounded WASM loading. |

### Frozen language cases

1. **Block heads, slot supply and hard lines.** Parse, link and format a node with block-head `@key`, `@fact`, `@visual-from`, `export @part` and `...root`, and an eager loop with in-body `@bounded(max: 4)`. Check idempotence and the late-modifier diagnostic for `export @part`, `@fact` and `@cue` after a child. `Card()` and `Card() { @key("k") }` keep `has_slot` false. `Card() {}` supplies an empty default fragment. A modifier plus `slot body {}` supplies only the named empty slot and retains the modifier. Exercise LF, CRLF and a multiline block comment after `??`, `|`, `=>` and `->`. Check that a completed `let` followed by a multiline comment ends before the next `let`, and that a leading `??` on a new hard line fails.
2. **Generics.** Link `Select<T>` over the `SelectOption<T>` envelope with a typed `slot item(opt)`. Exercise inference and `Select::<User>(options: [])`. Reject field access on opaque `T`, increasing type-argument depth in a recursion cycle and free parameters at extern, action and root admission. Compare canonical instantiated type spellings across processes.
3. **Pure expressions, handler matching and payloads.** Exercise `PureBlock` in `fn`, `computed` and `out`. Reject a second tail, recursive `fn`, a query and a ref in a pure function. Match `(src, dst)` inside `on drop(dst, src)` and bind a reserved field via `on resize(auto: a)`. Round-trip `action update(value: Int)` with `{"fields":{"value":1}}` and reject its conversion to `Action<T>`. Decode each enum case shape. Check `{ ...base, x }` against its exact nominal type and reject `{ true }`, `{ auto }` and cross-type spreads.
4. **Nominal context.** Test nearest provider, local fallback and declaration default in order, including explicit null shadowing. Reject a missing required fallback, mismatched annotation, absent or unauthorized `inout!` writer and direct expression reads or writes to a context symbol. Check provider taint and cross-module rename.
5. **Imports and cascade.** Exercise selective aliases and reject `Button as btn` and `foo as auto`. Check that package-only exports link from the same `PackageRoot`, remain inaccessible outside it and cannot escape through a public barrel. Selective re-exports preserve only listed symbols and keep unlisted tokens private. Reject an open `String` class value. Check dependency-before-importer winners under import permutations with bit-identical `CompiledIr`. Reject equal-tier incomparable `.foo` and `.bar` rules co-matching `"foo bar"` and logical/physical conflicts under each of LTR and RTL.
6. **Match correspondence and edge ranks.** Check exhaustiveness and unreachable arms over `(phase, role)` with a bare `_` fallback. Reject `(P)` on one scrutinee and every other bare pattern on several. Check `Drop(dst, src)` by name, `Drop(src, ...)` for rest-ignore and rejection of positional literals on a named case. Reorder arms and refactor a nested match while verifying eligible focus, draft and IME preservation by normalized discriminant path. Check that `from A | B -> B | C` skips `B -> B`, a self-edge alone fails, and `from A -> *` and `from * -> B` require an explicit resolving edge `from A -> B`.
7. **Layout values, naming and rich text.** Pass `param width: Size = auto` to a box, link `[1fr, minmax(120px, auto)]` as tracks and use `@focus { left: auto }`. Reject arithmetic with `auto`, lowercase enum cases and hyphenated descriptor event keys. Accept `Sm` and `Auto`. Check unused opt-outs with `_` and `_name` in local binders and reject them in public parameter, output and field positions. Check acronym, filename and Rust keyword diagnostics. Verify ordered `rich_spans` and inline prompt geometry and accessibility reading order.
8. **Linked symbols and expression closure.** Link and rename nominal `play`, animation frames and theme application lists with spread through direct, selective and re-exported imports. Respect package visibility and reject private and unknown targets. Expand literal-union and generic aliases and reject cycles. Check `const` in loop bounds, virtual capacities and choreography times without allocating store paths. Accept numeric separators in `1_000_000`, `16_384px` and `18_446_744_073_709_551_615u64` and reject `100_px`, `1__0` and `1_.0`. Check deprecation warnings, attached doc hover, Rust attributes and docs, and metadata erasure. Check list spread element types and nullable indexing on missing, negative, out-of-range and null receivers. Reject invalid key types.
9. **Impulses and synchronous settlement.** Check silent initial observation and a single restart on each non-null change, with track interruption and pose sampling, bounded row-index delay, type/phase/iteration rejection and unchanged observation on hot-reload `Preserve`. Check focus request eligibility, same-seat ordering, `Secret` taint and post-layout focus with reveal, with no focus steal at mount or reload. In a diamond with `clamp` and shared upstream changes, evaluate it exactly once after both bounds settle with zero transient faults. Deactivate a branch guarded by `hp_max > 0` before evaluating its division when `hp_max` becomes zero. An unchanged boolean threshold cuts off downstream `value_revision` and binding patches. Signed zero compares equal in expressions and can dirty a slot through its bits.

For 10,000 authored nodes the 64-bit retained tree ceilings are 8,350,000 bytes before layout and 8,600,000 after layout. Apply the same ceilings after compiling, mounting and dropping all editor handles. Report retained IR/source separately and check the reactive 24-row mounted heap fixture. Preserve `DrawCmd <= 64 B`, `GpuClip == 112 B`, `QuadInstance <= 64 B`, `GlyphInstance <= 48 B`. Run independent-skin controller checks, incremental accessibility projection and shrinkable stateful replays. Keep real-adapter, host-only and compiler-only coverage distinguishable in results.
