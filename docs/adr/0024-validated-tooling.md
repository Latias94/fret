# ADR-0024: Share Runtime Validation and Separate Publication Authority

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- CLI checks, editor diagnostics, and agent previews need to agree on the `.fret`
  sources the runtime will accept, including imports and registered control contracts.
- A validated preview describes a particular source snapshot. Publishing it changes
  the workspace and requires current source identity and explicit write authority.

## Decision Outcome

CLI, LSP, and MCP share runtime parsing and validation through the tooling layer.
They use the same source model and registered tag, property, and part descriptors.
Diagnostics refer back to the source revisions being checked. Bindgen consumes
validated declarations for host paths and actions and produces typed Rust handles.

Resolve typed patch operations against a pinned baseline of the entry and its imports.
Validate the candidate through the shared tooling before returning the changed sources
and preview results. The MCP patch workflow is preview-only: it keeps drafts and
rollbacks in memory. Registry installation uses its own opt-in authority.

Publish an approved patch through the explicit CLI commit path. The CLI reloads the
workspace, re-verifies the baseline and writable scope, validates the candidate, and
publishes only the authorized changes. The [core contracts](../contracts.md) describe
shared runtime semantics. The [CLI guide](../../kits/fret-cli/README.md) describes the
preview and publication workflow.

## Consequences & Trade-offs

- **Gains**: Tool diagnostics and previews use runtime rules, and reviewing a patch
  remains distinct from granting authority to write it.
- **Costs**: Preview and publication are separate steps. An intervening source edit
  can require a new preview and approval.

## Considered Options

- **Shared validation with explicit CLI publication (Chosen)**: A preview can be
  trusted for its baseline while publication checks current state and authority.
- **Separate parser or schema per tool (Rejected)**: A preview or diagnostic can
  disagree with runtime acceptance as language and control contracts evolve.
- **Preview writes directly to the workspace (Rejected)**: Producing a candidate
  would also publish it, removing the opportunity to approve a scoped change.
