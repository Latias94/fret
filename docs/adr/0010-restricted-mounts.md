# ADR-0010: Admit Restricted Packages Against a Host Mount Profile

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- A third-party package can request presentation capabilities, resources and host interactions.
- Bundle-declared quotas require independent verification and cumulative host limits.
- Failed admission must not partially replace an existing presentation or consume its resources.

## Decision Outcome

The host supplies a deny-by-default mount policy for host reads and writes,
actions, asset paths and schemes, namespace access and registered tag
capabilities. `role = "mod"` is a distinct package role with a frozen source
allowlist, explicit target package and version range, public `export part`
capability subsets, and bounded skin and motion behavior. The host grants
runtime authority independently of package resolution. [Package and binary ABI specification](../fret-pkg-abi-spec.md)

Admission checks the verified candidate's role, binding identity, declared and
derived static resource minima, signature policy, grants and host budgets.
The `MountProfile` bounds bundle sizes, decoded asset needs, dynamic pools,
layers, blur, typography and motion. Hosts also account live resources for each
Mod at frame preparation. A quota breach removes the owned subtree at that
boundary. The frozen ABI contract uses a 12-pool relocation watermark so host
mount code can restore pool lengths after a failed Mod admission without
disturbing earlier packages. `fret-loader` validates the relocation bases and
the mount owns live pool changes. A stale part is skipped with `W601`.
A narrowed capability (`W602`) or incompatible token ABI (`E612`) rolls back
the Mod. Current grants and privacy checks govern event observation and delivery.

`fret-loader` implements envelope, admission, and section verification helpers.
`fret-core` provides a per-tree runtime Mod quota ledger. The compiled-Mod
mount cutover connects verification, reservation, and rollback in `fret-data`.
[Cutover plan](../plans/23-fret-v1-cutover.md)

## Consequences & Trade-offs

| Gains | Costs |
| --- | --- |
| Package requests are checked against explicit host authority and finite quotas before presentation changes become live. | Hosts maintain profiles and account reservations, and admitted Mod presentation has a bounded capability surface. |

## Considered Options

| Option | Outcome | Reason |
| --- | --- | --- |
| Profile-based candidate admission with boundary rollback | Chosen | Static verification and runtime accounting defend separate resource risks. |
| Apply edits directly to the live mount | Rejected | An invalid or over-budget batch could leave partially changed owners and resources. |
| Authorize by package name alone | Rejected | Identity cannot express the specific state, actions or assets a package may access. |
