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

`ScopeTree` derives each overlay's logical opener and owns its opening generation and
its focus, modal, dismissal, and command ancestry. Ordinary nodes fall back to retained
ancestry. `LayerStack` owns paint z-order and placement geometry, including panel-local
containment for world-space popups. Placement, clip, and paint-order updates preserve
the logical opening.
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

### Credential lifetimes

Validate each credential against its issuer and its own invalidation conditions.
A retained `NodeId` can represent several occupants and openings over its lifetime.

| Credential | Issuer and `TreeId` | Invalidated by |
| --- | --- | --- |
| `OccupantId` | Core `UiTree`, `(TreeId, NodeId, OccupantEpoch)` | Node removal or explicit occupant retirement, such as a pooled slot binding to a different key. Moves and style changes preserve a live occupant. |
| `ScopeId` | Core `ScopeTree` in the owning `UiTree` | Scope unregister or occupant replacement. |
| Layer opening generation | Core `ScopeTree` issues the opening in its `UiTree`. | Close, exit, a different opening, or loss of the registered surface or required opener. Reopening issues a fresh generation on the same occupant. |
| `DismissAttempt` | Core issues a serial on the presenting `UiTree` and records the request on the open layer for that surface and seat. | Resolution, layer retirement, or replacement of the pending request. Resolve it through the issuing tree. |
| `PopupHopCredential` | Core for an in-tree opening, native host for a window presentation. A native hop carries the child's `TreeId` and the opener's `OccupantId` in the parent tree. | A different opening, an unavailable presentation, or a stale or unauthorized opener. Validate every hop through its parent surface and modal branch, even if the leaf window still presents. |
| `PointerSequenceKey`, `GestureId`, `OwnerStamp` | Input adapter issues the device/pointer/button/sequence key. The receiving tree's `GestureArena` issues the gesture and candidate registration. A transfer retains the source `OccupantId`. | Release or cancel ends the physical sequence. Retiring the registration or its occupant revokes that candidate without revoking other devices' sequences. |
| `CommandContext` | Core command registry captures the routing tree's `TreeId`, seat, occupants, scope stamps, and opening stamps. | Seat or route retirement, changed scope lineage or slot authority, or a closed or replaced opening. |
| Edit proposal and receipt key | Core and the mounted controller, scoped by `SurfaceOrigin.tree` and the origin, target, and surface occupants. | Terminal settlement or cancellation, occupant or port replacement, or loss of the pinned writer. An older receipt must not replace a newer observed value. |
| `DocRevision` and IME session epoch | Core text editor issues both. Deferred input must also identify the editor's `OccupantId` in its tree. | A document edit invalidates offsets from the previous revision. An IME interruption or session retirement can invalidate composition ownership without removing the editor. |
| Secret `SubmitGrant` and `SubmitReceipt` | Host grants a recipient through the mounted data runtime, which binds the grant to the route occupant's `TreeId` and store. | Permit revocation or loss of the route/editor. A receipt also expires when the draft, path revision, or privacy generation changes and is usable only once by its recipient. |
| Virtual row write scope and `SlotToken` | The adapter supplies a source generation. The mounted pool issues its slot token in the pool's `TreeId`. | Provider replacement invalidates source generation. Recycling, parking, or releasing the pool revokes its slot token. Deferred row writes check both domains and the pinned binding. |
| Semantic ID | Core supplies IDs in its tree. The accessibility projection issues its exposed IDs in the presenting tree or stitched window scope. | Removal or rebind ends a physical semantic identity. A logical projection can keep an exposed ID across physical slots while the same logical item remains continuously exposed. |
| `DropDestination` and `DropReceipt` | Core captures the receiving tree in `SurfaceOrigin.tree`, stamps the destination identity, and attaches a registration lease to the receipt. | Target retirement revokes the destination. Registration replacement also revokes the receipt. An empty Grid uses a dedicated destination and registration generation to preserve neighboring occupants and their semantic IDs. |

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
