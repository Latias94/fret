# ADR-0002: Place Capabilities by Responsibility and Measured Cost

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Many UI additions are variations in appearance or composition; others require shared behavior or specialized domain logic.
- A dependency admitted to the root workspace can affect build cost, portability, and retained runtime cost for unrelated consumers.
- Numeric quotas reward consolidation even when separate ownership and dependency boundaries are clearer.

## Decision Outcome

Place declarative templates, skins, icons, and tokens in [registries](../../registries/README.md).
Place shared retained primitives, reusable headless control behavior, and common
integration facilities in their owning root crates, as mapped in [Architecture](../architecture.md).
Keep the behavior contract usable across independent skins.

Use [companion kits](../../kits/README.md) for opt-in capabilities with narrower
application or dependency needs. Civil-date logic belongs in a companion kit;
`jiff` with default features disabled is the selected dependency for that role.
Applications and external projects own domain engines and stylized rendering and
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
