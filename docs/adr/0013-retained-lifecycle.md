# ADR-0013: Retire Interaction Before Visual Exit

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Exit motion needs a final visual presentation after an instance closes.
  Input and accessibility consumers need to observe closure immediately.
- Compatible reloads can retain nodes while changing the validity of interaction
  sessions. Node presence alone is insufficient to maintain controller state.

## Decision Outcome

Use one Presence lifecycle for conditional branches, declarative layers, and
headless overlays: a retained instance enters, stays open, and exits. At exit
start, the tree withdraws input and semantic eligibility, releases affected
capture, and reconciles focus with the remaining live scope. An exiting modal
releases its input shield at the same boundary.

Preflight the proposed structure, routes, controller preparations and physical
resource reservations before retiring any owner. At a single commit point install
the admitted layout, settle focus and publish tree, store and routes together.
An exit track in a `choreography` retains only its retiring generation's paint.
A portal transfer invalidates old hit and focus receipts. [Portal and Presence](../fret-language-spec.md#36-portal-input-presence-and-privacy)

Settle structural and open-state changes before applying ordinary payload
bindings, so a close and payload clear in the same batch preserve the last
valid presentation on the first exit frame. Retain paint while exit motion runs.
Reopening during exit resumes from the active sample; `transition_epoch` ties
completion to the current exit. Popup motion uses the resolved placement pivot,
including after a flip. Normal retirement retains eligible exit visuals; forced
unmount terminates the branch and its logical descendants immediately.

For mounted controls, cancel reset sessions before rebinding and release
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
