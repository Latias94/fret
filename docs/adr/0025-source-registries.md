# ADR-0025: Distribute Reusable Components as Explicit Source Packages

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Applications need reusable UI that can be inspected and compiled with their own components.
- Official and external packages need stable identities, explicit public imports and host capability contracts.
- Embedded delivery, package installation and editable local sources have distinct owners.

## Decision Outcome

Distribute reusable templates, skins, themes, tokens and supporting sources as
packages compiled by the `@fret(1)` toolchain. The canonical package
identity is the exact manifest name, for example `@fret_ui/app` or
`@fret_ui/studio`. Imports and dependency keys use that same identity. The
package manifest declares its entry, dependencies, resources and `[exports]`
table. External packages import explicit exported subpaths. Entry modules
re-export the intended public declarations. Internal modules and
files remain package implementation details. The frozen [package and binary
ABI specification](../fret-pkg-abi-spec.md) defines manifest and export
resolution.

The compiler links libraries into application bundles. Hosts may deliver
verified bundles or serve source assets through an injected provider. Both
paths honor manifest identity and export visibility.
Third-party component skins attach to public `export part` contracts and
declared controller protocols. Catalog
stories serve documentation and preview. Release packages link the source
closure declared by their manifests.

Canonical manifests for official packages, embedded asset parity, CLI
installation, and publication are covered by the registry and tooling cutover
tracks. [Cutover plan](../plans/23-fret-v1-cutover.md)

## Consequences & Trade-offs

| Gains | Costs |
| --- | --- |
| Official and external components share inspectable source semantics and explicit package-level public interfaces. | Package owners curate exports and dependency metadata, while installer and embedded-provider paths need coordinated migration. |

## Considered Options

| Option | Outcome | Reason |
| --- | --- | --- |
| Explicit source packages with canonical identities and exports | Chosen | Hosts, editors and package providers can share one validated component contract. |
| Native binary plugins for presentational changes | Rejected | Even source-only updates would require platform-specific loading and binary compatibility. |
| A privileged built-in-only catalog | Rejected | External packages would have no reusable package/import contract. |
