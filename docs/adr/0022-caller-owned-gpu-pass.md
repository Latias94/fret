# ADR-0022: Record GPU Draws into Caller-Owned Passes

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Engine hosts need UI inside their existing GPU frame, with control over render
  targets, depth, and the order of scene and UI draws.
- Multiple targets can share device resources while requiring independent preparation
  and target compatibility. Optional rendering features should cost work when used.

## Decision Outcome

The caller supplies the device, queue, attachments, and render pass. `WgpuUiRenderer`
shares pipelines, atlases, and registered resources on the device. Each independently
prepared target owns a `UiPassState` for its prepared batches and instances.

Prepare the draw list and any required layer prepasses before recording into the caller's
pass. Record in paint order, including caller draws at `RenderSlot` positions in the
root pass. The caller can also supply offscreen targets or register external texture
views. Recorded texture leases hold resources through GPU completion.

`BUILTIN_WGSL_MANIFEST` explicitly enumerates built-in shaders modularized by
responsibility (without arbitrary file-count caps; build-time `.wesl` compiling
to standard WGSL is permitted). Admit modules for universal renderer primitives
(including HDR/WCG targets with glare-safe blur and hybrid `EDT-SDF` glyph
tiers) and create optional pipelines on first use. Standard UI shaders share
the quad prelude. `VelloResolve` uses its own layout and pipeline cache key.
Application-specific effects enter through registered materials, and non-`wgpu`
engines consume the same pass-and-atlas model through stateless render packets.
The [core contracts](../contracts.md) define prepare and record, resource
leases, and the material ABI.

## Consequences & Trade-offs

- **Gains**: Engines can interleave scene and UI draws and share textures directly.
  Targets reuse common GPU resources, with optional pipelines paid for on demand.
- **Costs**: Callers coordinate prepasses, compatible attachments, and submission.
  The renderer tracks resource validity for independently prepared targets.

## Considered Options

- **Record into caller-owned passes (Chosen)**: Ownership stays with the frame
  scheduler while preparation and shared UI resources stay with Fret.
- **Renderer-owned device and presentation (Rejected)**: Engines would give up
  frame scheduling and direct control over how UI joins a scene pass.
- **Always composite UI from an offscreen target (Rejected)**: The extra pass
  would be mandatory and scene draws could not interleave with UI in the root pass.
