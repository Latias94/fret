# ADR-0014: Separate Item Identity from Reused Slots

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- A large collection needs retained nodes for a bounded working window.
- Scrolling and reordering can move items or assign an existing slot to a
  different item while input or a deferred edit is still in flight.

## Decision Outcome

Identify collection items by stable logical keys and use reusable retained slots
to present the active window. Preserve local row state for keys that survive a
window update. When a slot is reassigned, reset its template-local state and
controller sessions and project the new occupant into the reused nodes.

Tie deferred work to the slot occupancy that produced it. Capture a generation
with the intent and validate it against the current live occupancy immediately
before routing or applying the work. Parking or reassigning a slot retires the
previous occupancy and its interaction state.

Rotate the subtree's external accessibility identity when its slot leaves the
window. Consumers see the old row retire and the next occupant appear as a
distinct row. [Core Contracts](../contracts.md) defines the observable slot and
semantic identity rules.

## Consequences & Trade-offs

- **Gains**: Live presentation cost follows the active window, and a delayed
  action cannot target a different item merely because it uses the same slot.
- **Costs**: Collections need stable keys; reusable slots require explicit reset,
  publication, and liveness checks as occupancy changes.

## Considered Options

- **Key items and reuse generation-checked slots (Chosen)**: Logical identity
  remains stable while presentation storage can be reused.
- **Retain a node for every item (Rejected)**: Presentation memory grows with the
  entire collection even when only a small portion is visible.
- **Identify items by visible row index (Rejected)**: A scroll or reorder can
  silently redirect a pending edit to a different item.
