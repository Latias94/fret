# ADR-0006: Settle Explicit Binding Dependencies Locally

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- A host update can affect one binding, a derived value, or a structural reader such as a keyed loop.
- Shared host values and instance-local drafts have different owners and lifetimes.
- Predictable updates require explicit dependency edges and a clear writer for each value.

## Decision Outcome

Keep shared source values in host-owned `DataStore` paths. Give mounts and
template instances their declared local state, with lifetime tied to the owning
mount or instance. Derive computed paths from declared dependencies. Apply
`extern` type and write permissions to shared paths while their contracts are live.

Compile binding expressions once and track their path dependencies. Settle
affected computed paths in dependency order, stopping propagation when a value
stays equal. Notify structural and property readers by changed path. A store
flush settles shared computed paths and drains bindings for its target tree;
a mount flush drains bindings only for that mount.

Route host-bound edits as actions for host settlement; UI-local writes update
their declared local paths. For bound controls, store observations and host
receipts share revision ordering: a late receipt settles its matching edit while
the latest observed value retains precedence. Compatible local ports preserve
edited values and refresh authored defaults while pristine. See
[ADR-0011](0011-host-settled-edits.md) for edit settlement.

A port bound with `<=>?` carries the supply bit and any live writer. Omission,
a supplied null and a connected null can therefore produce different edit routes
for the same display. `<=>` requires a writable target. Replacing the winner
revokes the previous writer before publishing the new route.
[Component boundaries](../fret-language-spec.md#32-component-boundaries-and-control-ports)

Snapshot initialized public source values, and apply compatible values on
hydration through ordinary change notifications. See [Core Contracts](../contracts.md)
for write permissions and snapshot scope.

## Consequences & Trade-offs

- **Gains**: Binding work follows changed dependencies, and shared values can feed multiple trees while local drafts remain scoped to their owners.
- **Costs**: The runtime maintains dependency and lifetime information; hosts must flush the trees or mounts they intend to update.

## Considered Options

- **Explicit dependencies with scoped flushes (Chosen)**: Known dependency edges and flush targets keep updates predictable as the UI grows.
- **Rescan all expressions each frame (Rejected)**: Polling simplifies dependency tracking but makes even idle work scale with the whole authored UI.
- **Bidirectional write-through subscriptions (Rejected)**: Direct write-back reduces routing code but leaves ownership and echo handling ambiguous when several views share a path.
