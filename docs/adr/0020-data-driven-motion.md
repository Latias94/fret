# ADR-0020: Advance Declarative Motion on Host Time

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Embedded surfaces and headless tests need to advance the same animation state from
  the same frame inputs, even when a tree supplies several presenting roots.
- Motion varies in scope: a color sample affects paint, while a layout property can
  change geometry and a transform can change picking.

## Decision Outcome

Author transitions, keyframes, and timeline markers as data. The retained tree owns
active motion and samples it using host-supplied frame time, once per tree per frame.
All roots presented from that tree share the tick.

A component's `choreography` maps state edges to tracks on scoped handles.
The first observation establishes state. An exact edge beats a wildcard.
At commit, `phase: .enter` tracks bind the incoming generation and finite
`phase: .exit` tracks bind frozen paint. `handoff: .wait_exit` delays enter tracks
and edge cues until the last participating exit ends. `handoff: .overlap(40ms)`
starts enter tracks at commit and retains outgoing paint for the specified
duration. Input and semantic retirement still occur at commit. Interruption
cancels pending cues, and reduced motion skips decorative cues.

Motion updates presented values while the cascade and bindings own their resolved
targets. A redirected transition starts from the current presented value. Finite
tracks settle according to their authored fill behavior, and the host's reduced-motion
preference selects the corresponding settled or static presentation.

Invalidate according to the property that changed: paint for visual values, hit
geometry where presentation changes picking, and layout for geometric inputs that
require a new solve. Timeline markers publish cues and actions through the runtime's
existing queues. Retiring a node ends interaction immediately. A retained exit may
continue its visual track. See the [core contracts](../contracts.md) for scheduling and
the [language reference](../fret-language-spec.md) for authoring.

## Consequences & Trade-offs

- **Gains**: Motion is reproducible with supplied ticks, and paint-only motion keeps
  the retained layout reusable.
- **Costs**: Hosts schedule ticks while work remains. The runtime must classify how
  each animated property affects presentation and input.

## Considered Options

- **Declarative tracks on the host clock (Chosen)**: Identical data and ticks can
  drive the live application and a headless replay.
- **Skin scripts or ambient timers (Rejected)**: Scheduling and side effects depend
  on the execution environment, complicating replay and embedding.
- **Relayout after every motion sample (Rejected)**: Color and other paint-only
  changes would pay for a geometry solve they do not need.
