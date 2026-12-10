# ADR-0024: Share Compiler Diagnostics and Loader Verification

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Editors, automation and release builds need the same frozen `@fret(1)` source and package rules.
- A candidate must be checked against its dependency and host contracts before it can be treated as a verified bundle.
- Validating a patch does not grant authority to write files or publish a package.

## Decision Outcome

`fret-compiler` owns source parsing through `fret-syntax`, package linking,
typed diagnostics, formatting, and deterministic `.fretb`/`.fretpak` emission.
`fret-loader` provides independent zero-`unsafe` verification for binary
containers and ABI sections. Tools that expose v1 package validation should
consume these implementations and preserve structured diagnostics, source byte
spans, and revision identity. [Source ADR](0003-fret-source-model.md) |
[Language specification](../fret-language-spec.md) | [Package and binary ABI specification](../fret-pkg-abi-spec.md)

Editing tools keep candidate construction separate from publication. An edit
identifies its source declaration and expected baseline. The tool validates
the changed candidate and reports diagnostics and effects. The publisher
rechecks the baseline, enforces the caller's explicit writable-file scope, and
installs the approved files with atomic per-file replacement. On failure the
publisher performs best-effort rollback of files already installed and reports
any rollback errors alongside the publication error. MCP enables the `add` tool
when launched with `--allow-add`. [Core contracts](../contracts.md)

The v1 compiler and loader APIs are available. The tooling cutover wires their
manifest, diagnostic, and bundle contracts into the CLI, LSP, and source-edit
paths. [Cutover plan](../plans/23-fret-v1-cutover.md)

## Consequences & Trade-offs

| Gains | Costs |
| --- | --- |
| Compiler diagnostics and loader acceptance can share one normative contract, while validation remains separate from write authority. | Tools must adopt the v1 package APIs and retain source-to-diagnostic identity across their interfaces. |

## Considered Options

| Option | Outcome | Reason |
| --- | --- | --- |
| Shared compiler and independent loader verification | Chosen | Source rules have one implementation and emitted artifacts have a separate trust boundary. |
| A parser and schema per tool | Rejected | Tool-specific acceptance would drift from compiler behavior. |
| Validation that publishes automatically | Rejected | Checking a candidate must not silently exercise the caller's write permission. |
