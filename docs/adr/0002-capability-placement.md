# ADR-0002: Place Capabilities by Responsibility and Measured Cost

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Many UI additions are variations in appearance or composition; others require shared behavior or specialized domain logic.
- A dependency admitted to the root workspace can affect build cost, portability, and retained runtime cost for unrelated consumers.
- Numeric quotas reward consolidation even when separate ownership and dependency boundaries are clearer.

## Decision Outcome

Place shared capabilities at the layer that owns their state:

- **Core** owns retained visual-state fan-out and Presence. `ScopeTree` owns
  logical ancestry for `data-nested-open` and `active_descendant_lock`.
  `LayerStack` owns paint order and overlay placement. The input router applies
  device-aware outside-press policies.
- **Syntax** selects the `@fret(1)` grammar and owns lossless source and recovery.
- **Compiler** checks the pinned descriptors, links typed routes, and emits
  `.fretb` bundles.
- **Data** mounts the verified bundle, binds instance-local `@visual_from`
  endpoints, and connects compiled routes to the retained tree and store.
- **Base** owns headless controllers and their `ControlSpec` descriptors, the
  clocked `Typeahead` shared by collections, menus, and `TreeView`, and the
  reusable `NodePool`, `ReadingAnchor`, and `VirtualAxis` primitives.
- **Registries** supply components, icons, typed tokens, and skins that read
  controller projections. [Official registries](../../registries/README.md)

[Architecture](../architecture.md) maps these layers to their owning crates.

Use [companion kits](../../kits/README.md) for opt-in capabilities with narrower
application or dependency needs. Civil-date logic belongs in a companion kit;
`jiff` with default features disabled is the selected dependency for that role.
Game-specific spatial math, cross-frame temporal state machines, and multimodal
input disambiguation belong in an optional game kit (`kits/fret-game`, gating
`fret-canvas` behind an optional feature) projecting hostless `InputRoutePolicy`
and paint-only state, while purely compositional game screens stay in source
registries (`@fret_ui/game`). Applications and external projects own domain
engines, streaming world maps, scripting VMs, and stylized rendering and
integrate through registered tags, host slots, or custom materials as appropriate.

Admit additions against an identified responsibility, a portability check, and
measured costs relevant to the change. Record dependency edges and built-in shader
admissions in the [boundary checker](../../tools/check_boundaries.py). Use
[Core Contracts](../contracts.md) for the public integration guarantees.

## Consequences & Trade-offs

- **Gains**: Registry variants share behavior, and consumers choose specialized dependencies when they need them.
- **Costs**: Admission requires evidence and explicit ownership. Opt-in integrations may require additional registration and wiring.

## Considered Options

- **Responsibility and cost-based admission (Chosen)**: Ownership determines the candidate layer; portability and measured cost justify admission there.
- **Monolithic control and rendering library (Rejected)**: A single distribution simplifies discovery but makes unrelated consumers carry specialized dependencies and presentation choices.
- **Fixed crate, control, or shader quotas (Rejected)**: Counts are simple to enforce but can force unrelated work together without demonstrating a cost reduction.
