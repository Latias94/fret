# fret-base

`fret-base` connects headless Fret controls to authored `.fret` parts. `BaseRuntime` resolves control parts and value ports, applies control input, and projects control state onto the retained UI tree. `VirtualAxis` supports virtualized lists and tables.

## Custom controls

Register the tag with `CustomTagSpec` and keep one `MountedParts` and `ControlledPort` per mounted root. Use `MountedParts::sync` with the mount delta, and `ControlledPort::sync` after mount updates and store flushes. Give each control family its own `ControlProjector` channel and project each named part against its declared `ProjectionSpec`.

Pass `ControlledPort::view` to the control's transition. Apply its `StepOutput` effects and submit its `EditProposal` through the port. Use the `EditKey` returned by `begin` for `live`, `capture`, and `commit`. The port releases its capture on commit, so submit the proposal before dispatching pointer release to the tree. Pass the token returned by `capture` to `capture_lost`. Use `commit_once` for single-shot controls. Hosts can settle edits with `acknowledge_write`. [External scrubber example](tests/controls/external_timeline_scrubber.rs) · [Headless controller authoring](../../docs/contracts.md#headless-controller-authoring)

## Field validation

`begin_field_validation` issues a `ValidationKey` for completion with `resolve_field_validation`. Enabled fields with a pending result block form submission. A `Field` keeps its `error` part in layout and clears its text when there is no issue. Give the skin's error slot a fixed block size and keep it in flow across states to hold sibling positions steady even when a message wraps.

Licensed under either MIT or Apache-2.0, at your option.
