# ADR-0013: Retire Interaction Before Visual Exit

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Exit motion needs a final visual presentation after an instance closes.
  Input and accessibility consumers need to observe closure immediately.
- Compatible reloads can retain nodes while changing the validity of interaction
  sessions. Node presence alone is insufficient to maintain controller state.

## Decision Outcome

Separate the interactive lifetime of a retained instance from its visual
lifetime. At retirement, the tree withdraws input and semantic eligibility,
releases affected capture, and reconciles focus with the remaining live scope.
An exiting modal releases its input shield at the same boundary.

When exit motion applies, preserve the outgoing presentation for paint and
reclaim it when the exit finishes. For mounted controls, distinguish a session
reset from removal: cancel affected sessions before rebinding and release
controller state when its owning instance is removed.

Publish lifecycle changes for incremental consumers. A consumer that falls behind
recovers from current liveness or a fresh projection, as appropriate, then resumes
incremental processing. See [Core Contracts](../contracts.md) for observable
retirement and mount update behavior.

## Consequences & Trade-offs

- **Gains**: Exit motion can finish while interaction and assistive technology
  already reflect the new live UI.
- **Costs**: Visual retention has a temporary storage cost, and consumers must
  distinguish session reset, logical retirement, and final removal.

## Considered Options

- **Retire interaction and retain exit visuals (Chosen)**: Logical closure and
  visual continuity can each follow their own lifetime.
- **Remove everything at closure (Rejected)**: Immediate removal cuts off the
  authored exit presentation.
- **Keep the instance live through the animation (Rejected)**: Stale focus,
  capture, modal shielding, or accessibility state can outlast closure.
