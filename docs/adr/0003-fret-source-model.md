# ADR-0003: Select the Source Grammar Before Linking

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Authored panels and skins need to ship as assets that hosts can load independently of the executable.
- Editors, validators, and runtime mounts need to agree on the meaning of tags, bindings, and module declarations.
- Reuse across packages requires explicit visibility and namespacing.

## Decision Outcome

`@fret(1)` selects the grammar before any module item is parsed. `fret-syntax`
constructs a lossless CST from bytes and limits alone. For an unknown revision,
tools can index and save the token tree, while strict compilation rejects it.
[Language specification](../fret-language-spec.md)

`fret-data` links the pinned module graph and effective tag descriptors, including
`CONTROL_TAGS` and host registrations. `schema: 1` identifies the descriptor JSON
shape. An import brings the public declarations into local scope. `export import`
republishes that closure, preserving namespace, projection and order.

Lower the checked graph to span-free, revision-erased `CompiledIr`. Keep physical
source locations in a separate optional `DebugMap`. A shipping `.fretb` loader
checks section bounds, digests, manifest pins, behavior registrations and current
grants, and verifies derived proofs before mount. The shipping contract requires zero source parsing and a loader dependency
graph independent of `fret-syntax`.

The mounted blueprint owns its authored structure and bound properties. Hosts
update bound values through `DataStore` and attach Rust-owned content through
dedicated containers. See [Core Contracts](../contracts.md) for mount ownership.

## Consequences & Trade-offs

- **Gains**: One meaning for a module across authoring, validation, and deployment. Assets can be changed independently of host code.
- **Costs**: Authors learn a Fret-specific schema. New declarative capabilities must be represented consistently in that schema and its tooling.

## Considered Options

- **Revision-selected source modules (Chosen)**: A single data model supports source distribution, validation, and retained mounting.
- **Rust builders or RSX as the primary source (Rejected)**: They integrate with Rust types directly but tie routine content changes to compiling host code.
- **HTML and CSS compatibility frontend (Rejected)**: Familiar syntax would introduce a second semantic model whose behavior would have to be reconciled with Fret's runtime.
