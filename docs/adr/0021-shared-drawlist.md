# ADR-0021: Share One Paint ABI Across GPU and CPU Backends

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Fret needs GPU embedding and optional software rendering from the same retained UI.
  Paint ordering, clipping, and compositing should agree for shared features.
- GPU draw callbacks and materials require backend resources that a software surface
  does not necessarily have.

## Decision Outcome

`fret-render` owns the shared `DrawList` ABI. Paint extraction emits one flat, ordered
stream in surface-local logical coordinates, with frame-local payloads for commands
that need them. Both backends interpret that stream, including its clip, transform,
and layer scopes, using the same presentation mapping and color conventions.

`fret-wgpu` records into GPU passes. `fret-cpu` replays into caller-owned pixel buffers.
Software rendering covers the shared 2D primitives and exposes its capability boundary:
it reports skipped GPU-only work and accepts caller-supplied software material hooks
and pixel resources. Verify shared paint with backend parity fixtures and exercise
backend-specific features separately.

For partial software redraw, replay the effective damage, accounting for the presented
buffer's age. A buffer with unknown contents takes a full redraw. The
[core contracts](../contracts.md) own public ABI constraints. The
[CPU renderer guide](../../crates/fret-cpu/README.md) explains buffer reuse.

## Consequences & Trade-offs

- **Gains**: One extraction path and shared fixtures catch differences in paint
  interpretation without duplicating layout or scene construction.
- **Costs**: Changes to shared primitives require coordination across backends.
  Callers provide software resources or choose a fallback for GPU-specific content.

## Considered Options

- **Shared ordered ABI with explicit capabilities (Chosen)**: Shared features have
  one meaning while each backend keeps appropriate extension points.
- **Separate CPU scene or command protocol (Rejected)**: Independent extraction
  and compositing rules would drift and require separate authoring fixes.
- **Software emulation of every GPU feature (Rejected)**: Arbitrary shaders and
  caller draw callbacks would make software support costly and hard to specify.
