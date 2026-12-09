# Fret Implementation Plans

This is Fret's canonical execution index. It owns active plan status and dependency order. The
[Core Language & Layout Specification](../fret-language-spec.md) (`v1.0-final`) and
[Package & Binary ABI Specification](../fret-pkg-abi-spec.md) (`v1.0-final`) are the frozen technical
truth; [ADRs](../adr/README.md) own architectural decisions;
[component craft standards](../component-craft-standards.md) own UI UX benchmarks; and the
[roadmap](../roadmap.md) tracks longer-term ecosystem explorations.

## Active Plan Index

| # | Plan Document | Priority | Execution Mode | Status | Authoritative Specs |
| --- | --- | --- | --- | --- | --- |
| **23** | [23-omega-v1-cutover.md](./23-omega-v1-cutover.md) | P0 | Wave 1 (`1A` \| `1B`) → `W2` → `W3` → `W4` → `W5` | **In Progress** (`feat/omega-v1`) | [Language Spec](../fret-language-spec.md), [Pkg & ABI Spec](../fret-pkg-abi-spec.md) |

## Historical Baseline (Plans 01–22 — Completed & Archived in Git History)

Plans `01` through `22` (covering the pre-Omega kernel, Taffy/Parley/wgpu/CPU renderers, headless
`BaseRuntime` controls, Studio dock/canvas/inspector/DevTools, official App/Studio/Game registries,
3D HUD showcases, adversarial fuzzing, official website, and post-freeze ratchets) were completed
and merged to `main` prior to the Route Ω `v1.0-final` specification freeze. Their markdown files
were pruned from `docs/plans/` on `feat/omega-v1` to keep active context crisp and remain preserved
in full in Git history (`git log -- docs/plans/`).
