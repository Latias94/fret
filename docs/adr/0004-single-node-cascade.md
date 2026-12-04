# ADR-0004: Resolve Styles on One Node with Explicit Visual Projections

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Styles must update when interaction changes without making every state change a broad rematch.
- Independent skins need access to control state even when their node structures differ.
- Each canonical property needs one effective value and an unambiguous binding owner.

## Decision Outcome

Match each selector against a single node using its tag, identity, classes,
part, attributes, and resolved pseudo-states. Runtime-provided states, such as
focus-within, are predicates on that node. Index rules and subscriptions so a
change reaches the nodes and rules that read the changed state.

Controllers publish visual facts on declared control or part endpoints. An
inline `@visual-from(&control, hover)` binds selected pseudo-states from a fixed source to a
fixed target in the same template instance or keyed row. The mount maintains
the links as instances reconcile, recycle, or unmount. A source state change
dirties only subscribed targets, and selectors read the projected flags as
local predicates. Focus, activation, and semantics stay with their designated
owners. Runtime attribute channels own their entries independently, so
clearing one channel preserves state supplied by another.

A skin declares typed local attributes in `@style-facts` and supplies their values
with `@fact`. Nested predicate blocks refine the same node. Public part selectors
read prebound endpoint membership. Both mechanisms keep matching local.

Compare styles by `reset < base < components < overrides`, with `components` the
default. Within a layer, compare shared sheet, node-local and instance rules,
then base versus refined predicates, then stable source order. Fixed node values
outrank styles and granted fixed caller overrides outrank node values. The winner
owns its dependencies, write route and commit policy. Transitions sample the
displayed value. [Language specification](../fret-language-spec.md#34-cascade-tokens-and-motion)

## Consequences & Trade-offs

- **Gains**: Style updates have bounded targets, independent skins share controller behavior, and edits route through one winning binding.
- **Costs**: A relationship that matters visually must be represented as a runtime predicate or declared projection endpoint.

## Considered Options

- **Single-node matching with projections (Chosen)**: It exposes the visual facts skins need at the nodes that consume them.
- **Ancestor and sibling combinators (Rejected)**: Relational matching makes markup expressive but expands the nodes that may need rematching when state changes.
- **Controllers writing skin classes (Rejected)**: It is direct for one skin but couples behavior to class names and template structure.
