# ADR-0018: Route Multimodal Input Through Retained Ownership

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Embedded UI can share a pointer with an application scene, including a screen HUD and
  world-space panels subject to scene occlusion.
- Keyboard, pointer, gamepad, and IME need consistent targeting as focus, overlays,
  and retained node identities change.

## Decision Outcome

The host adapts platform events and arbitrates a fresh press among the HUD, eligible
world panels, and the scene. The selected owner receives the gesture through release
or cancellation. Captured motion on a world panel projects onto its plane.

`UiTree` dispatches within the presenting root in surface-local coordinates. Picking
uses node eligibility, pointer filters, and the active logical layers. Each seat owns
its focus and navigation state. Active IME preedit takes priority over shortcuts.

Controllers hold capture while their interaction remains eligible and cancel it when
that eligibility ends. Modal dismissal takes effect on acceptance, with the initiating
gesture consumed through release. Focus restoration uses a still-eligible return target.

Deferred host drops carry a destination receipt checked against the receiving tree.
The host drains sensory `UiCue`s separately from application `UiAction`s. Routing and
lifecycle guarantees live in the [core contracts](../contracts.md).

## Consequences & Trade-offs

- **Gains**: Continuous gestures survive boundary crossings, and modalities share the
  same rules for focus, overlay shielding, and retirement.
- **Costs**: Hosts supply picking and platform adaptation. The runtime must reconcile
  capture and focus when retained targets lose eligibility.

## Considered Options

- **Retained routing with host arbitration (Chosen)**: Each layer resolves ownership
  using the information it has and preserves the result for the gesture.
- **Platform events handled per control (Rejected)**: Independent handlers produce
  inconsistent focus and cancellation behavior across hosts and controls.
- **Fresh hit testing for gesture ownership on each move (Rejected)**: A drag can
  cross a panel edge or an occluder and reach a different owner before it ends.
