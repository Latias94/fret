# fret-syntax

The native Fret lexer, lossless concrete syntax tree, fragment parsers, recovery diagnostics, and source coordinates. The frontend is hostless and has no dependencies.

```rust
use fret_syntax::{parse, ast::{AstNode, Module}};

let source = "@fret(1)\ntemplate Example { box { width: 24px } }";
let parsed = parse(source);
assert!(parsed.is_ok());
assert_eq!(parsed.root().text(), source);
let module = Module::cast(parsed.root()).unwrap();
assert_eq!(module.templates().count(), 1);
```

Green tokens contain only a kind and byte width. Immutable green nodes share their children through `Arc`. Red cursors calculate absolute byte ranges and resolve text against a single shared source snapshot. `ast` exposes typed views for declarations, expressions, selectors and directive payloads. `LineIndex` translates between zero-based byte and UTF-16 positions.

Use `parse_expr`, `parse_selector`, `parse_type`, `parse_token_path`, `parse_interpolation`, and `parse_directive` for native fragments. `parse_interpolation` accepts `hp:.2` or `{hp:.2}`. `parse_directive` checks the supplied owner and standalone or attachment form for known directives. All entry points use the same lexer and parser. Syntax diagnostics are available even when the resulting tree contains damage.

`ParseLimits` bounds source bytes, syntax depth, and diagnostics. Lexing caps tokens and restart points at 1,048,576 and 524,288 respectively, further bounded by the byte budget. The lexer reserves separate slots for the terminal checkpoint, EOF, and any unprocessed suffix. An input exceeding the byte budget returns an empty snapshot with a `ByteLimitExceeded` diagnostic. If lexing or parsing stops early within an accepted snapshot, a trailing error node preserves the unprocessed bytes.

`reparse_incremental` restarts at normal-mode lexer checkpoints for eligible property and top-level edits. It reuses unchanged green subtrees and widens to the full entry point when the local parse is damaged or its boundaries cannot be established. The cold and incremental results have equivalent syntax and diagnostics.

The test-only frozen specification fixture supplies the nine component proofs and document hygiene checks. The conformance suite also checks the reference grammar's positive, negative and expression-shape cases, plus lossless recovery and incremental edit sweeps.
