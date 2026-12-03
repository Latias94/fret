# ADR-0016: `.fret` Cross-Boundary Tooling, Content-Gated Bindgen & Open Registries

- **Status**: Accepted
- **Date**: 2026-12-03
- **Builds On**: [ADR-0002](./0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](./0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0008](./0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](./0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0013](./0013-modular-layering-skin-agnostic-contracts-and-portable-core.md)
- **Delivery**: [Plan 11](../plans/11-dx-lsp-ai-loop-open-registry-and-narrative.md)

## Context

Separating `.fret` from Rust enables zero-recompile hot reload and sandboxed authoring. The boundary carries `UiValue`s and interned path and action IDs. Both people and coding agents need tooling that reads the same contracts as the runtime.

## Decision

1. **Manifest-driven bindings.** `fret-bindgen` derives typed handles and exhaustive action enums from each feature module's contract. Content-gated generation leaves identical Rust output untouched. The host document remains authoritative for domain state, and `DataStore` carries its typed projection and edit requests.
2. **Shared compiler tooling.** CLI, language server, and local MCP use one hostless engine for diagnostics, mechanical fixes, formatting, and schema lookup. Each grammar feature has one canonical spelling. Compiler descriptors and `ControlSpec` own the vocabulary and skin contracts.
3. **Verified edit loop.** A sandboxed `PatchOp` batch produces a candidate with static, semantic, and offscreen checks. Source publication is a separate, versioned edit within the caller's workspace. CLI and MCP share these operations. Agent routing docs point to runnable examples checked against the same compiler.
4. **Open registry distribution.** A vendor-neutral manifest supports source-copy and package-import consumption for official and third-party recipes. Dependencies and content are verified before publication to the project.

## Consequences

The tool interfaces share diagnostics and semantics, and CPU previews cover portable 2D content.
The delivery plan tracks the commands, fixtures, and release checks.
