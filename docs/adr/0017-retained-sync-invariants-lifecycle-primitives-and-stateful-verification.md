# ADR-0017: Retained Multi-Structure Invariants, Kernel Lifecycle Primitives & Shrinkable Stateful Verification

- **Status**: Accepted
- **Date**: 2026-12-03
- **Builds On**: [ADR-0001](./0001-hostless-topology-and-budgets.md), [ADR-0002](./0002-three-tier-state-and-reactive-bindings.md), [ADR-0005](./0005-incremental-layout-text-ime-and-a11y.md), [ADR-0006](./0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](./0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0010](./0010-performance-registries-and-non-goals.md)
- **Delivery**: [Plan 12](../plans/12-state-machine-hardening-fuzzing-and-escape-hatch-cookbook.md)

## Context

Retained layout, bindings, accessibility, and virtual rows follow the lifetime of nodes in
`UiTree`. Each consumer needs an incremental way to reconcile its own state.

## Decision

### 1. Single Authoritative Tree & Direct Taffy Integration
- `UiTree` owns topology. `TraversePartialTree`, `LayoutPartialTree`, and `CacheTree` let Taffy read and update retained arena data directly.
- Input, store reconciliation, layout, paint, and accessibility run in that order. Structural mutation belongs to input handling and reconciliation.

### 2. Lifecycle and identity

- **Node removals.** `TextLayoutCache`, `DataStore` (node subscriptions and surface environments), `.fret`'s `LinkIndex`, and `fret-grid` use `RemovalCursor` to drain `UiTree`'s journal. It retains at most 4,096 removals. Readers recover from `RemovalLagged` by checking live tree membership.
- **Mount changes.** `BaseRuntime` and `fret-table` consume `MountDelta` for authored attach, session reset, and retirement. `fret-a11y` reads the tree's incremental accessibility change stream and projects eligible focus from its retained state.
- **Pooled identity.** Logical keys identify virtual items. `VirtualRowPool` uses slot generations to authorize deferred work. Resolve an offscreen focus request after the requested key binds to a live slot. [Pooling decision](./0006-headless-behaviors-widgets-and-reflection.md)
- **Overlay lifetime.** Anchor deletion retires its layers and restores eligible focus. `hide_when_detached` governs hiding when a live anchor is clipped out or detached.

### 3. State and verification contracts

- **State ownership.** Use a common controlled-edit protocol for drafts, host receipts, and accepted values. Use default provenance to refresh untouched state on reload and scope reset to the selected mount.
- **Incremental production checks.** Focus eligibility and lifecycle cleanup use existing projection and subscription state. Full reachability checks, AccessKit consumer replay, and cross-structure oracles belong in tests and fuzzing with a shared, shrinkable operation model.
- **Runnable extension recipe.** Exercise the public drawing, input, mount, and removal protocols in one custom control. Plan 12 tracks delivery of `ControlledPort`, `NodePool` generation guards, offscreen focus, default refresh and reset, shared oracles, and the cookbook.

## Consequences

Controllers share lifecycle rules, and failing test sequences can isolate a synchronization
error without putting whole-tree scans on the production frame path.
