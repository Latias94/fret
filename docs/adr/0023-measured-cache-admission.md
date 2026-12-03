# ADR-0023: Admit Retained Caches Against Measured Workloads

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Retained UI can reuse layout, text, paint, and prepared draws across frames. Cache
  bookkeeping can also consume memory and make edits more expensive.
- Idle, localized-edit, and broad-invalidation frames stress different costs. A win
  measured only in a warm steady state can conceal regressions elsewhere.

## Decision Outcome

Admit a retained cache for a bottleneck demonstrated on a representative workload.
Compare it with the simpler path, measuring the work it replaces and the retained
memory it adds. Evaluate relevant idle, warm incremental, and invalidation cases.

Give each admitted cache an owner at the layer that can validate reuse. Define its
source of truth, identity or revision checks, invalidation triggers, and space budget.
Reuse unchanged data in place and invalidate affected entries when their dependencies
change. Bound storage and define when entries are released or reclaimed.

Keep the workload and regression checks with the owning implementation. Track the
cost that justified admission, such as allocations, uploads, recomputation, or retained
heap, alongside invalidation correctness. The [core contracts](../contracts.md) hold
public performance constraints. Benchmarks hold workload-specific measurements.

## Consequences & Trade-offs

- **Gains**: Reuse targets measured frame costs, and each cache has a clear place to
  check correctness and memory growth.
- **Costs**: Admission requires representative measurements and ongoing maintenance
  of both performance and invalidation checks.

## Considered Options

- **Admit caches on measured benefit (Chosen)**: Retain data where reuse repays
  memory and bookkeeping costs under the actual workload.
- **Build a persistent geometry allocator or paint chunk cache up front (Rejected)**:
  Either introduces residency and invalidation complexity before its payoff is known.
- **Rebuild everything each frame (Rejected)**: Simple lifetimes come at the cost
  of repeating work in idle frames and after localized changes.
