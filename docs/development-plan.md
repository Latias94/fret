# Fret Development Plan (Execution Index)

All active implementation plans live as self-contained, priority-ordered, version-agnostic engineering specifications in **[`docs/plans/`](./plans/README.md)**.

Start here before implementing any stage:
- **Plan Index, Dependency DAG & Parallelism Map**: [`docs/plans/README.md`](./plans/README.md)
- **Enduring Architecture Decisions**: [`docs/adr/README.md`](./adr/README.md)
- **UI Semantics & Capability Status Matrix**: [`docs/ui-semantics-matrix.md`](./ui-semantics-matrix.md)
- **Current Contracts & `.fret` Grammar**: [`docs/contracts.md`](./contracts.md), [`docs/fret-language-spec.md`](./fret-language-spec.md)

## Active Plan Directory (`docs/plans/`)

| Priority | Plan | Execution Mode | Status |
| --- | --- | --- | --- |
| P0 | [01-render-text-and-uri-foundation.md](./plans/01-render-text-and-uri-foundation.md) | Serial | Done |
| P0 | [02-layout-scroll-input-and-scoped-commands.md](./plans/02-layout-scroll-input-and-scoped-commands.md) | Serial | Done |
| P0 | [03-fret-cascade-color-composition-and-row-pool.md](./plans/03-fret-cascade-color-composition-and-row-pool.md) | Serial | Done |
| P0 | [04-headless-base-protocol-and-controls.md](./plans/04-headless-base-protocol-and-controls.md) | Serial gate (`04a`), then Parallel (`04b`) | Done |
| P1 | [05-studio-subsystems-dock-canvas-inspector-devtools.md](./plans/05-studio-subsystems-dock-canvas-inspector-devtools.md) | Parallel (3 tracks after `04a`) | Done |
| P1 | [06-host-a11y-cli-i18n-and-wasm-hardening.md](./plans/06-host-a11y-cli-i18n-and-wasm-hardening.md) | Parallel (after `04a`) | Done |
| P1 | [07-app-and-studio-design-systems.md](./plans/07-app-and-studio-design-systems.md) | Parallel (2 tracks: App + Studio) | Done |
| P2 | [08-stylized-3d-hud-showcase.md](./plans/08-stylized-3d-hud-showcase.md) | Parallel (after `03`) | Done |
| P2 | [09-cpu-software-renderer-backend.md](./plans/09-cpu-software-renderer-backend.md) | Parallel (alongside `07`) | Done |
| P0 | [10-retire-fret-widgets-and-unify-base.md](./plans/10-retire-fret-widgets-and-unify-base.md) | Serial gate, then Parallel migration | Ready |
| P1 | [11-dx-lsp-ai-loop-open-registry-and-narrative.md](./plans/11-dx-lsp-ai-loop-open-registry-and-narrative.md) | Parallel tracks (CLI/LSP/AI/Docs) | Ready |

## Historical Archives

Completed pre-release refactor archives remain in git history and [`docs/plan/`](./plan/). Long-term additive ecosystem ideas live in [`docs/roadmap.md`](./roadmap.md).
