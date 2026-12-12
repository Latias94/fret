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
control authoring model. Each control or cohesive family has one module that owns
its behavior and static `ControlSpec`. The descriptor declares parts, cardinality,
ports, projections, focus ownership, active-descendant targets, keyed parts,
visual outputs, and parked-input keepalive. `fret-data` validates the shared
descriptor at compile, mount, and reconciliation time; `fret-tooling` supplies
the same descriptors to `fret-cli` for `fret check`.

The authoring pattern is `SPEC`, a pure-data `step(state, event, view)`, and
`project`. `ControlReadView` supplies accepted and displayed values and write
eligibility. `StepOutput` carries state changes, `EffectOp`s, and an optional
`EditProposal`. The runtime owns mounting, dispatch, timers, edit settlement,
and cleanup. External controllers can use the same protocol: `MountedParts`
queries bound parts and consumes mount deltas, `ControlProjector` applies
`Projection` values, and `ControlledPort` settles edits. Controllers cancel
sessions whose binding contract changes before using rebound parts.

App composes `Field`, `Form`, `ScrollArea`, `Combobox`, `CommandPalette`,
`Dialog`, `AlertDialog`, `Popover`, and `ContextMenu` around Base controllers.
Studio uses the same controller model for `CommandPalette`, `MenuBar`,
`ToolStrip` (toolbar), `InspectorSection` (collapsible), and `ContextMenu`.
Named slots place caller content, single-node hooks style parts, and read-only
`@visual_from` supplies local visual state where a part needs it.

Each interactive target has **1 Primary + N Decorators**. The primary owns role,
focus, geometry and activation. `@attach_to(&target)` lets admitted observers
share that target. An exclusive route such as `context` accepts one claimant per
live generation. Retiring the target revokes the attachments. `as part caption`
names a controller endpoint. `as export part caption: Skin<Paint>` grants
bounded styling access and can be forwarded one public hop at a time.
[Component boundaries](../contracts.md#composition-style-and-layout)

Verify equivalent behavior across structurally independent skins at the applicable
L1-L3 levels. See [Architecture](../architecture.md#retained-state-interaction-and-verification)
for the verification layers and [Core Contracts](../contracts.md) for the public
interfaces.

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
