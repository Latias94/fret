# ADR-0004: Resolve Pure-Static Skins and Visual State Locally

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Independent skins need a shared control protocol without depending on each other's node structure.
- Interaction-driven presentation needs precise dependencies and bounded update work.
- Each authored property and exported part needs a deterministic value owner and explicit capability boundary.

## Decision Outcome

`skin` is a pure-static projection over discrete parameters, constants, tokens,
and stateless Prelude functions. A visual `when` predicate evaluates against
one target node in `O(1)`. The closed
pseudo-state vocabulary is `.hover`, `.pressed`, `.focused`, `.focus_visible`,
`.disabled`, `.readonly`, `.rtl`, `.selected`, `.checked`, `.indeterminate`,
`.open`, `.active`, `.dragging`, `.drop_target`, and `.invalid`. Controllers
project applicable control states through their declared contract. A target
observes another node's visual state through an explicit
`@visual_from(&source, .hover)` subscription. Controllers own interaction
state and publish read-only visual projections.

Resolve atomic slots in this order.

1. Primitive defaults.
2. Resting skin defaults and pure-parameter predicates, then inline
   pre-defaults, `...root`, and post-locked values, then node-head resting
   predicates.
3. Dynamic skin predicates followed by dynamic node-head predicates, which
   can also read an admitted `@container` query.
4. Caller `override part` followed by `@mod override`, each resolving resting
   values before dynamic states.

A later segment replaces the atomic slots it supplies. Within a declaration
segment, a strict subset can refine a composite property. Equal or partially
overlapping slot sets produce diagnostics. The winning declaration owns the
property and its dependency edges. Controllers get their write routes and
commit policies from typed channels. Transitions sample the displayed value.

`as export part` exposes a named styling endpoint with an explicit
`Skin<...>` capability mask. Forwarded public parts preserve the inner mask, and
an explicitly requested mask must be its subset. Callers and Mods can affect
only public parts and capabilities granted by that contract. The frozen
[language specification](../fret-language-spec.md) defines the state vocabulary,
slot ordering and part rules; [ADR-0012](0012-skin-agnostic-controls.md) assigns
interaction ownership to headless controls.

The compiler checks typed skins, projections, and exported part capabilities.
The compiled-bundle mount cutover wires these declarations into local runtime
matching. [Cutover plan](../plans/23-fret-v1-cutover.md)

## Consequences & Trade-offs

| Gains | Costs |
| --- | --- |
| State updates reach local dependents, controls remain reusable across skins, and each override is auditable against a capability mask. | Cross-node visual dependencies require explicit projections, and a part owner must maintain its public skin contract. |

## Considered Options

| Option | Outcome | Reason |
| --- | --- | --- |
| Pure-static skins with local predicates and explicit projections | Chosen | This keeps matching bounded while separating controller behavior from presentation. |
| Ancestor and sibling selectors | Rejected | Relational matching broadens invalidation and couples visual behavior to tree shape. |
| Controller-authored skin classes | Rejected | Controllers would become dependent on one package's styling vocabulary. |
