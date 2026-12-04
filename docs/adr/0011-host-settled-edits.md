# ADR-0011: Let Hosts Settle Domain Edits and Undo

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- A control needs a responsive draft while the host applies document rules and
  decides what to commit.
- One gesture can update multiple fields, while the host needs one coherent Undo
  entry for the accepted edit.
- Password fields need both visual masking and a distinct data privacy boundary.

## Decision Outcome

Evaluate declarative event operations in source order against staged writes.
Validate the whole block before publishing UI-local changes, then forward host
intents. Give each bound property one effective write owner, and drive UI changes
that depend on approval from host-owned state.

For headless controls, `ControlledPort` routes data-only edit proposals through
the winning value port. `ChangeSource` identifies the input device or origin;
`ChangeReason` identifies the cause, such as typing, IME commit, Escape, or
capture loss. A late receipt retires its matching edit while accepted state
follows the latest accepted or observed revision. `Field` resolves async
validation only for the current `ValidationKey`, which identifies the control,
binding generation, and validation generation.

Controlled `Tabs` submits a replacement selection through the value transaction
when the selected tab retires. `RadioGroup` and `ToggleGroup` commit selection
gestures through the same write path; roving focus repair and `ToggleGroup`'s
local selection normalization are separate from host settlement.

The host settles domain edits against stable targets and groups continuous edits
by gesture, seat, and surface. For reflected edits, a host-provided transaction
sink applies the edit atomically and returns canonical values or a structured
rejection that preserves the draft. The host owns the Undo history of accepted
domain changes.

Treat visual masking and data privacy separately. A granted submit route issues a one-shot
receipt tied to the exact draft, occupant, transaction and privacy generation.
The trusted recipient claims and revalidates the receipt before reading the draft; public projections and submit intents redact the
secret value. See [ADR-0012](0012-skin-agnostic-controls.md) for the controller
protocol and [Core Contracts](../contracts.md) for publication, settlement, and
privacy guarantees.

## Consequences & Trade-offs

- **Gains**: Domain validation and Undo stay with the application, while controls
  can provide immediate feedback from local drafts.
- **Costs**: Hosts must settle edit intents and publish accepted state or errors;
  controllers must distinguish a draft from an accepted value.

## Considered Options

- **Stage UI changes and settle domain edits in the host (Chosen)**: Local
  feedback and document authority have separate owners.
- **Write the document model directly from controls (Rejected)**: It couples
  interaction to application validation and fragments gesture history.
- **Run general-purpose scripts for event handling (Rejected)**: A scripting VM
  broadens the execution surface without resolving who owns domain commits.
