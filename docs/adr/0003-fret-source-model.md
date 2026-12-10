# ADR-0003: Compile Revision-Selected Source into Verified Bundles

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Authored components need a portable source format with one meaning across editors, validators, and release builds.
- Hosts need to distribute compiled UI independently of their executable while keeping platform I/O outside the runtime.
- The language and package format need explicit, testable version boundaries.

## Decision Outcome

Every source module starts with `@fret(1)`. `fret-syntax` produces a lossless
CST and source diagnostics. Unsupported revisions remain available for indexing
and lossless saving. Strict compilation follows the selected grammar.
`fret-compiler` resolves `fret.toml` and the declared import graph, checks types
and lints, and emits deterministic ABI v1 `.fretb` bundles. Mods can also
package assets in `.fretpak`. [Language specification](../fret-language-spec.md) |
[Package and binary ABI specification](../fret-pkg-abi-spec.md)

`fret-loader` verifies binary envelopes and structured ABI sections in safe
Rust. The host supplies bytes, cryptographic verification callbacks,
registrations, resource services, and current mount grants. Release execution
starts with the verified bundle. `fret-data` consumes admitted data to publish
bindings and reconcile the mount. Files, clocks, and platform services belong
to the host.

The compiler and loader APIs are available. The runtime cutover connects them
to the current `fret-data` mount path. [Cutover plan](../plans/23-fret-v1-cutover.md)

## Consequences & Trade-offs

| Gains | Costs |
| --- | --- |
| Authors and tools share one revisioned grammar, while release assets have a verifiable, host-independent format. | Source checks and bundle verification are distinct stages, and each package requires an explicit manifest and compatible host declarations. |

## Considered Options

| Option | Outcome | Reason |
| --- | --- | --- |
| Revision-selected source compiled into verified bundles | Chosen | A typed compiler and independent verifier keep authoring semantics and runtime admission aligned. |
| Rust builders as the primary source | Rejected | Content-only changes would require rebuilding the host and would lack a portable source contract. |
| A second HTML/CSS frontend | Rejected | A parallel semantics model would need duplicate validation and runtime integration. |
