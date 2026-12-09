# fret-syntax

The dependency-free Route Ω frontend for `@fret(1)`. It provides lossless syntax trees, typed AST views, fragment parsers, diagnostics, and source coordinates.

```rust
use fret_syntax::{ast::{AstNode, Module}, parse};

let source = "@fret(1)\ncomponent Example() { box(w: 24px) }";
let parsed = parse(source);
assert!(parsed.is_ok());
assert_eq!(parsed.lossless_print(), source);
let module = Module::cast(parsed.root()).unwrap();
assert_eq!(module.components().count(), 1);
```

The first non-trivia line selects the grammar. Missing, invalid, and unsupported revision headers produce a tolerant `TokenTree` and a diagnostic. `parse_bytes` reports the first invalid UTF-8 byte. Green tokens retain their kinds and byte widths, and red cursors resolve text and ranges against a shared source snapshot. `LineIndex` translates between zero-based byte and UTF-16 coordinates.

Use `parse_expr`, `parse_selector`, `parse_type`, `parse_token_path`, `parse_interpolation`, `parse_body_item`, and `parse_top_item` for fragments. `parse_interpolation` accepts `hp:.2` or `{hp:.2}`. `parse_directive` accepts an attachment context and checks the parenthesized directive's name and argument shape. AST views expose the parsed syntax to the semantic compiler, which resolves names, types, and static constraints.

`ParseLimits` bounds source bytes, syntax depth, and diagnostics. The lexer caps tokens and restart points at 1,048,576 and 524,288, respectively, with smaller bounds for smaller byte budgets. An input exceeding the byte budget returns an empty snapshot with `ByteLimitExceeded`. Within the byte budget, recovery retains every byte and stores any unprocessed suffix in an error node.

`reparse_incremental` restarts at normal-mode checkpoints for eligible property values and top-level items. It widens to the full entry point when the changed syntax is damaged or its boundaries are ambiguous. The cold and incremental results have equivalent syntax and diagnostics.

The conformance tests read the three §6 production exemplars directly from the frozen language specification, check their typed structure, and verify byte-for-byte round trips. Additional matrices cover lexical boundaries, grammar choices, directive signatures, recovery, and incremental edits.
