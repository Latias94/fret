# ADR-0005: Reconcile Validated Assets In Place

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Authors need to reload UI assets while the host and the user's interaction remain live.
- A replacement can change what a node does, even when its authored identity is unchanged.
- Invalid candidates must leave the currently mounted UI usable.

## Decision Outcome

Build and validate a candidate against the mount's declarations, bindings,
and applicable control-part contracts before committing it. A validation
failure preserves the live tree and store state. A successful update
reconciles the existing mount in place and retains compatible nodes.

Under a proved logical owner match explicit `key:` values, scoped `&handle`s,
compiler-derived structural keys and then unambiguous anonymous positions. A
sibling insertion can invalidate positional evidence while a named editor under
the same owner survives. A change of template, projection, primary or business-key
chain cuts correspondence. Check draft, focus, capture and IME eligibility
independently and report each affected resource in `PatchImpactReport`.
[Survivor map](../fret-language-spec.md#38-hot-reload-survivor-map)

Reinitialize incompatible sessions and retire removed instances. Controllers
that opt into `MountDelta` use it to reset sessions before rebinding and to
release removed nodes. [Core Contracts](../contracts.md) defines compatibility,
ownership, and the delta lifecycle.

## Consequences & Trade-offs

- **Gains**: Valid asset edits preserve compatible interaction and local state, and invalid edits leave the current UI running.
- **Costs**: Authors must provide stable identities where continuity matters. The runtime checks compatibility, and delta consumers handle resets as well as removals.

## Considered Options

- **Validated in-place reconciliation (Chosen)**: Validate before mutation and preserve retained state only where the new declaration shares its contract.
- **Rebuild the tree on every reload (Rejected)**: Replacement simplifies matching at the cost of discarding compatible focus, drafts, and other retained interaction state.
- **Binary hot-patching (Rejected)**: Reloading code for asset edits ties content delivery to the toolchain and code loader.
