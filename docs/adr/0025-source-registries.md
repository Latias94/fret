# ADR-0025: Distribute UI Components as Open Source Assets

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Applications need reusable UI that they can inspect, customize, and validate with
  the same tooling as their own `.fret` sources.
- Official and third-party components need stable import identities and predictable
  installation, while themes and skins evolve independently of controller behavior.

## Decision Outcome

Distribute templates, styles, themes, and supporting assets as `.fret` source packages
under canonical package identities. Official App, Studio, Game (whitebox-first
tactical archetypes reskinned via tokens and materials), and icon packages use
the same source model and provider interfaces as external packages. Embedded
delivery and filesystem overrides resolve through those interfaces.

Registry manifests declare package identity, license, entry, files and checksums, and
any dependencies or required kits. Verify package files and imports before installing.
Import mode preserves package references. Copy mode rewrites them into editable project
sources. Record the resolved packages, checksums, and import mappings in the lockfile.
Preserve local edits on reinstall unless the caller explicitly requests replacement.

A package entry uses `export import` to expose the public closure of component
modules, preserving their projection, effective layer and source order. Style facts
remain private to their defining projection. A library cannot export a rule in
`overrides`. Keep catalog-only `@story` dependencies outside production imports,
installation, embedded assets and generated host bindings. [Module linking](../fret-language-spec.md#31-symbols-types-and-values)

Installed sources go through the ordinary compiler and validated reload path. Skins
wire semantic parts and ports to the same headless controllers used by local sources.
See the [core contracts](../contracts.md) for package resolution and runtime attachment,
and the [CLI guide](../../kits/fret-cli/README.md) for installation behavior.

## Consequences & Trade-offs

- **Gains**: The same assets support built-in delivery, third-party publishing, local
  overrides, and inspection with the ordinary authoring tools.
- **Costs**: Installers track provenance and local edits, and consumers supply any
  controller kits a source package declares.

## Considered Options

- **Open source packages through shared interfaces (Chosen)**: Reusable UI remains
  inspectable and participates in the same validation and reload flow as app sources.
- **Platform-specific binary plugins (Rejected)**: Distribution would depend on
  native loading and binary compatibility even for changes to templates or skins.
- **Built-in registries only (Rejected)**: External authors would lack the same
  package resolution and installation path used by the official packs.
