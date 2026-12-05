# ADR-0017: Project One Retained Semantics Model Incrementally

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Native accessibility, devtools, and tests need roles, relationships, and state
  that paint commands alone cannot convey.
- Geometry, semantic data, and identity can change independently. Scrolling a
  container should not require republishing each descendant's text and state.

## Decision Outcome

Keep one retained semantics model in the UI tree. Core nodes and controllers
provide roles, relationships, state, and actions; public projections carry
redacted values for secret fields. Accessibility, observation, and test
consumers read this shared model.

Label and description relations can each carry multiple ordered targets. Compose
authored and controller contributions on the primary so a field description and
an attached tooltip can coexist. Deduplicate targets and withdraw retired or
private references when projecting accessible identities.

Provide a snapshot and cursor-based updates for accessibility consumers. Publish
geometry, semantic changes, and removals from the retained tree. A container
move updates its geometry while leaving unchanged descendant data intact. A
lagging consumer takes a fresh snapshot and resumes incremental consumption.
Large virtualized collections project only a viewport-bounded window with stable
logical `(ContainerSlot, LogicalItemKey)` identities, overscan sentinels, and a
pinned offscreen focused item—never unbounded skeleton stubs—paced through an
external-`dt` multi-lane throttle scheduler.

The host owns native accessibility adapters. It maps the projection into native
updates and can flush it independently of rendering. See
[Core Contracts](../contracts.md) for cursor, identity, and adapter behavior.

## Consequences & Trade-offs

- **Gains**: Consumers share one meaning for the live UI, and accessibility
  updates can proceed without GPU work.
- **Costs**: The tree must track semantic invalidation and retirement; adapters
  must maintain their cursor and recover when incremental history is unavailable.

## Considered Options

- **Project retained semantics incrementally (Chosen)**: Consumers share an
  authoritative model while receiving only the changes their projection needs.
- **Infer semantics from paint (Rejected)**: Draw order and geometry do not
  identify roles, relationships, or available actions.
- **Build a separate semantic model in each consumer (Rejected)**: Each consumer
  would duplicate policy and reconcile a separate source of truth with the tree.
