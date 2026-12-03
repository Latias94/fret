# ADR-0012: Bind Headless Controls Through Semantic Parts

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- App, Studio, and other skins can use different node structures for the same
  control. Keyboard, pointer, gamepad, and accessibility behavior must agree.
- A control needs named interaction endpoints and value ownership that survive
  compatible asset changes.

## Decision Outcome

A headless controller owns interaction state, focus behavior, and control
semantics. A skin supplies structure and presentation through the shared `.fret`
control authoring model. The control descriptor defines semantic parts, their
required cardinality, and the value ports through which the control edits state.

Validate part bindings when mounting or reconciling the skin. Rebind against the
updated parts and retire sessions whose binding contract changes. Give skins
read-only visual projections on bound nodes; decorative parts gain visual state
independently of focus, activation, and accessibility ownership.

Verify applicable L1-L3 behavior against two structurally independent skins:
L1 exercises multimodal interaction, L2 replays updates into a live AccessKit
consumer, and L3 checks stateful invariants with shrinkable operation sequences.
See [Core Contracts](../contracts.md) for runtime interfaces.

## Consequences & Trade-offs

- **Gains**: Independent skins reuse the same behavior and semantics even when
  their node structure differs.
- **Costs**: Part and port contracts require validation and maintenance, and
  conformance requires two independent skin fixtures.

## Considered Options

- **Bind controllers through semantic parts (Chosen)**: A small shared protocol
  lets behavior and presentation evolve independently.
- **Bind controllers to registry templates or class names (Rejected)**: Changing
  the skin's structure then requires controller changes.
- **Implement interaction inside each skin (Rejected)**: Focus, input, and
  accessibility behavior would drift across implementations.
