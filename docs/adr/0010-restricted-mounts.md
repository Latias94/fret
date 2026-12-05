# ADR-0010: Validate Restricted Patches Before Commit

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- A mounted blueprint can bind host state, emit host actions, and request assets.
  The host needs to grant those capabilities independently of package identity.
- A batch can change several declarations at once. Its cumulative cost and
  resulting bindings matter as much as the validity of any one operation.
- A failed edit must leave the currently mounted UI usable.

## Decision Outcome

The host supplies a deny-by-default policy for a restricted mount. The policy
grants mount namespaces, host reads and writes, actions, asset paths and schemes,
and tag capabilities. Grants follow canonical path and namespace boundaries.

Apply the proposed batch to an isolated candidate. Validate its resulting
declarations and capabilities against the mount policy, and check both the batch
and the resolved module against their respective budgets.

Require finite `GpuAdmissionLimits` alongside CPU and capability grants. During
preflight reserve physical samples, isolated layers, blur and clip resources,
including retained exits, against mount, surface and device ceilings. Selector
bucket, predicate and subscriber limits also apply to imported styles. Exceeding
a ceiling rejects the candidate before any live owner retires.

Publish admitted tree, store and routes together. Scope modality to the restricted
mount and recheck privacy and authority at observation and delivery. Independent
host revocation still invalidates affected leases when a candidate fails.
[Admission and resource limits](../fret-language-spec.md#39-admission-and-resource-limits)

## Consequences & Trade-offs

- **Gains**: Hosts can accept bounded declarative edits with a clear authorization
  boundary and a stable live mount when validation fails.
- **Costs**: Candidate construction and validation add work before commit, and
  hosts must maintain grants appropriate to each restricted mount.

## Considered Options

- **Validate a candidate, then commit (Chosen)**: One gate checks the complete
  batch before applying its effects to the live mount.
- **Apply operations to the live mount and roll back (Rejected)**: Every affected
  subsystem would have to undo intermediate changes and their notifications.
- **Isolate by package name alone (Rejected)**: Package identity does not express
  which host data, actions, or external resources a mount may use.
