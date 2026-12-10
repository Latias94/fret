# ADR-0005: Reconcile Compatible Instances with the Two-Level Survivor Map

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Live source changes should preserve compatible focus, input sessions and local edits.
- Structural similarity alone must not transfer private interaction state to a different control.
- A rejected candidate must leave the currently admitted presentation intact.

## Decision Outcome

Prepare the new declaration graph as a candidate, validate its bindings and
contracts, and publish it only after admission succeeds. Reconciliation consults
the frozen two-level Survivor Map. Its primary identity is the authored handle
`&id`, matched by `(ComponentInstanceId, InlineLoopKeyStack, HandleSymbol)`.
Anonymous stateful nodes use the fallback tuple
`(ComponentInstanceId, InlineLoopKeyStack, LexicalCallSiteOrdinal,
CalleeOrTagId)`. The compiler assigns the ordinal to the static call site.
Keyed loops accept public, non-null `RowKey`, `Int`, `u64`, `String`, or
`DiscreteEnum` keys. [Language specification](../fret-language-spec.md) |
[Package and binary ABI specification](../fret-pkg-abi-spec.md)

Reuse requires compatible node kind, value type, and ownership. A mismatch
resets the affected session and removal releases the instance's resources.
Tracked mounts opt into `MountOptions::track_changes`. Controllers consume
`MountDelta::sessions_reset` before rebinding and release owners in
`MountDelta::removed`. Source edits report their impact through
`PatchImpactReport`. A rejected candidate leaves the admitted tree in place.

The compiler emits owner/name and value-type hashes for local-state survivors
in `TemplateRom`. Handle and static call-site matching across compiled-bundle
mounts remain part of the runtime cutover. [Cutover plan](../plans/23-fret-v1-cutover.md)

## Consequences & Trade-offs

| Gains | Costs |
| --- | --- |
| Compatible instances retain interaction state, while static identity and contract checks prevent unrelated nodes from inheriting it. | Authors need stable handles or loop keys when identity must survive structural edits. Incompatible sessions reset explicitly. |

## Considered Options

| Option | Outcome | Reason |
| --- | --- | --- |
| Two-level Survivor Map with preflight | Chosen | Explicit identity handles restructures, and static call-site identity provides a constrained fallback. |
| Rebuild the whole tree on every change | Rejected | This discards compatible interaction state and local edits. |
| Match only by position or runtime traversal order | Rejected | Branch changes and sibling insertion can assign one control's state to another. |
