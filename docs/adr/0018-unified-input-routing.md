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
its focus and navigation state. Core and Base share hover eligibility, with input
origin, pen identity and optional stylus dynamics (`pressure`, `tilt`, `twist`,
`eraser`, and coalesced stroke samples) retained through routing. IME composition owns
its confirm and cancel keys, including when the host delivers a commit before the key
event.

`LayerStack` tracks logical ancestry across overlay kinds and honors `OverlayHostScope`
containment on world-space panels so 3D diegetic popups stay inside their local surface.
Game and modal overlays project hostless `InputRoutePolicy` intents back to the host
for scene camera or wheel passthrough rather than coupling to engine input internals.
Opening generations scope dismissal and deferred input to a single presentation. Descendant hover and
focus hold `active_descendant_lock` up the chain, and the open-child count drives
`data-nested-open`. Mouse dismissal uses an intentional press and release outside
the protected chain by default; touch uses press-time dismissal. Trigger, descendant,
and exempt regions remain part of the hit policy. Wheel dismissal is opt-in, and
safe-corridor hover tracking leaves wheel events available to scroll targets.

Follow W3C `overscroll-behavior: contain` at the boundary of a scrollable axis.
An inner region with zero overflow on that axis passes wheel or trackpad input
up the hit path. A positive-range region can contain the gesture at its edge.
The opt-in `RoutingTrace` records the hit path, per-axis limits and decisions,
final target and blocker. The Why-Not Inspector explains the recorded dispatch
without collecting key text, IME content or action payloads.

Controllers hold capture while their interaction remains eligible and cancel it when
that eligibility ends. Modal dismissal takes effect on acceptance, with the initiating
gesture consumed through release. Focus restoration follows the seat's eligible
return targets from explicit target and opener through logical item, nearby item,
and parent scope. Virtual collections reveal a key before completing focus on
its realized slot.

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
