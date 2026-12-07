# ADR-0024: Share Runtime Validation and Separate Publication Authority

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- CLI checks, editor diagnostics, and agent previews need to agree on the `.fret`
  sources the runtime will accept, including imports and registered control contracts.
- A validated preview describes a particular source snapshot. Publishing it changes
  the workspace and requires current source identity and explicit write authority.

## Decision Outcome

CLI, LSP and MCP consume the same revision-selected syntax, pinned linked graph
and effective descriptor tables as source mounting. The editor can recover an
incomplete CST. Publication, bindgen and source compilation require strict proofs.
Diagnostics carry physical source revisions and byte spans. Bindgen preserves
nominal enums and structs, payload arity, nullability and lossless `u64`.

Fix Once, Ratchet Forever requires a regression check in the same change as every
systemic authoring, styling, control-protocol, or boundary fix. Add a `fret check`
lint for statically provable violations, a `fret preview --check` oracle for measured
runtime behavior, a `check_boundaries.py` rule for crate boundaries, or a `fret-test`
matrix case for interaction and control protocols.

`PatchOp` identifies the physical declaration, lexical site and syntactic role.
Pin baseline bytes, ordered projections, dependency locks and old value or absence.
Reject ambiguous or overlapping edits. Recompile every affected projection and
report cascade, wiring, privacy and session effects. MCP keeps its sandbox in memory.
Publish through the CLI with approval tied to the sandboxed batch. Recheck
writable files against the baseline and journal writes atomically. Rollback
touches only matching after-images. [Source and edit contracts](../fret-language-spec.md#44-source-and-edit-contracts) | [CLI guide](../../kits/fret-cli/README.md)

## Consequences & Trade-offs

- **Gains**: Tool diagnostics and previews use runtime rules, and reviewing a patch
  remains distinct from granting authority to write it.
- **Costs**: Preview and publication are separate steps. An intervening source edit
  can require a new preview and approval.

## Considered Options

- **Shared validation with explicit CLI publication (Chosen)**: A preview can be
  trusted for its baseline while publication checks current state and authority.
- **Separate parser or schema per tool (Rejected)**: A preview or diagnostic can
  disagree with runtime acceptance as language and control contracts evolve.
- **Preview writes directly to the workspace (Rejected)**: Producing a candidate
  would also publish it, removing the opportunity to approve a scoped change.
