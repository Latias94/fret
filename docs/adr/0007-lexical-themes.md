# ADR-0007: Resolve Themes by Presenting Surface and Lexical Scope

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- App and Studio skins can share a presenting surface while retaining different spacing and typography.
- Slots and overlays can be presented under a different retained parent from their source.
- Token lookup must preserve authoring intent across template and package boundaries.

## Decision Outcome

The presenting surface supplies shared environment values through queries such as
`$(env.color-scheme)`. Trusted mounts select the
matching palette and contrast layers, then apply their explicit theme layers
in order. Density is a named layer for metrics and can vary by mount or subtree.

An `@tokens` block declares typed exports or overrides a token in a locked
projection. Resolve `$(app::accent.primary)` in the `app` namespace. Within that scope,
search the nearest inline declaration, named subtree themes from inner to
outer, active mount layers, and package defaults. Evaluate reactive token
expressions where they were declared and update their readers when they change.

Projected slot content keeps the caller's scope; slot fallback uses the
template's scope. An overlay inherits a uniquely resolved active opener's
scope in the same authored body and can extend it locally. Otherwise it uses
its declaration scope. See the [language reference](../fret-language-spec.md)
and [Core Contracts](../contracts.md) for lookup and surface ownership.

## Consequences & Trade-offs

- **Gains**: A surface presents coherent shared preferences while components keep local density and token meaning through slot projection and overlay presentation.
- **Costs**: Theme resolution carries lexical scope and opener identity through mount expansion and updates.

## Considered Options

- **Surface preferences with lexical themes (Chosen)**: Shared context and local scope represent distinct sources of theme values.
- **One process-wide theme (Rejected)**: A global lookup is simple but cannot express independent surface preferences or local density cleanly.
- **Inheritance through the render parent (Rejected)**: Visual parenting is convenient for simple trees but changes the meaning of slotted content and overlays when they are presented elsewhere.
