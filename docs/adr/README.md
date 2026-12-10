# Architecture Decision Records

This index identifies the owner of each enduring architectural decision. The
[Core Contracts](../contracts.md) describe runtime guarantees, the frozen
[`@fret(1)` language specification](../fret-language-spec.md) and
[package and binary ABI specification](../fret-pkg-abi-spec.md) define normative
interfaces, and the [implementation plan index](../plans/README.md) tracks rollout.

## Topology and Governance

| ADR | Decision | Status |
| --- | --- | --- |
| [ADR-0001](./0001-hostless-runtime.md) | Host-Owned Platform Services | Accepted |
| [ADR-0002](./0002-capability-placement.md) | Place Capabilities by Responsibility and Measured Cost | Accepted |

## Language, State, and Resources

| ADR | Decision | Status |
| --- | --- | --- |
| [ADR-0003](./0003-fret-source-model.md) | Compile Revision-Selected Source into Verified Bundles | Accepted |
| [ADR-0004](./0004-single-node-cascade.md) | Resolve Pure-Static Skins and Visual State Locally | Accepted |
| [ADR-0005](./0005-keyed-reconciliation.md) | Reconcile Compatible Instances with the Two-Level Survivor Map | Accepted |
| [ADR-0006](./0006-reactive-state.md) | Settle Typed Bindings with Explicit Ownership and Secret Taint | Accepted |
| [ADR-0007](./0007-lexical-themes.md) | Resolve Theme Contexts Through Lexical Scope | Accepted |
| [ADR-0008](./0008-injected-localization.md) | Inject Catalog Formatting at the Host Boundary | Accepted |
| [ADR-0009](./0009-asset-resolution.md) | Resolve Canonical Package Imports and Host Assets Separately | Accepted |
| [ADR-0010](./0010-restricted-mounts.md) | Admit Restricted Packages Against a Host Mount Profile | Accepted |

## Edits, Controls, Lifecycle, and Input

| ADR | Decision | Status |
| --- | --- | --- |
| [ADR-0011](./0011-host-settled-edits.md) | Let Hosts Settle Domain Edits and Undo | Accepted |
| [ADR-0012](./0012-skin-agnostic-controls.md) | Bind Headless Controls Through Semantic Parts | Accepted |
| [ADR-0013](./0013-retained-lifecycle.md) | Retire Interaction Before Visual Exit | Accepted |
| [ADR-0014](./0014-keyed-virtualization.md) | Separate Item Identity from Reused Slots | Accepted |
| [ADR-0015](./0015-incremental-layout.md) | Solve Incremental Layout Directly on the Retained Tree | Accepted |
| [ADR-0016](./0016-retained-text-editing.md) | Share Shaped Text Geometry with Editing and Host IME | Accepted |
| [ADR-0017](./0017-semantic-projection.md) | Project One Retained Semantics Model Incrementally | Accepted |
| [ADR-0018](./0018-unified-input-routing.md) | Route Multimodal Input Through Retained Ownership | Accepted |
| [ADR-0019](./0019-scoped-commands.md) | Capture One Authorized Command Route | Accepted |
| [ADR-0020](./0020-data-driven-motion.md) | Advance Declarative Motion on Host Time | Accepted |

## Rendering, Caching, and Ecosystem

| ADR | Decision | Status |
| --- | --- | --- |
| [ADR-0021](./0021-shared-drawlist.md) | Share One Paint ABI Across GPU and CPU Backends | Accepted |
| [ADR-0022](./0022-caller-owned-gpu-pass.md) | Record GPU Draws into Caller-Owned Passes | Accepted |
| [ADR-0023](./0023-measured-cache-admission.md) | Admit Retained Caches Against Measured Workloads | Accepted |
| [ADR-0024](./0024-validated-tooling.md) | Share Compiler Diagnostics and Loader Verification | Accepted |
| [ADR-0025](./0025-source-registries.md) | Distribute Reusable Components as Explicit Source Packages | Accepted |
