# ADR-0009: Resolve Package Imports and External Assets Separately

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Imports participate in module validation and reload; textures may arrive after a surface is already presenting.
- Embedded bundles, virtual filesystems, and asynchronous loaders have different I/O and lifetime requirements.
- Package boundaries and resource access grants need stable, canonical names.

## Decision Outcome

Resolve module imports from the declaring file under its canonical package
boundary, or resolve package-qualified references through the shared package
root table. Use the resulting source identities to load module bytes through
`AssetProvider` and track transitive dependencies for reload.

Resolve external resources as normalized asset references. Scheme-qualified
references require provider support and, for restricted mounts, an explicit
scheme grant. The host owns I/O and asynchronous completion; providers expose
status and revisions for their assets through the hostless interface.

For textures, the host registers ready handles with the renderer and publishes
resolution to `DataStore`. A pending or failed resolution leaves paint free
to use an authored fallback or omit the texture draw. The host owns the lifetime
of outstanding work and publishes the result for the current asset request.
See [Core Contracts](../contracts.md) and the [language reference](../fret-language-spec.md).

## Consequences & Trade-offs

- **Gains**: Imports have stable identities for validation and reload, while resources can arrive independently of layout and paint.
- **Costs**: Hosts configure roots and providers, track asynchronous results, and coordinate publication with renderer registration.

## Considered Options

- **Separate import and resource resolution (Chosen)**: Package identity governs module composition; provider status and host publication govern external resources.
- **Direct runtime filesystem and network access (Rejected)**: It simplifies desktop setup but binds the runtime to ambient I/O and complicates embedded use and replay.
- **One unrestricted URI lookup for both (Rejected)**: A uniform lookup obscures the difference between package-relative imports and host-authorized resources with their own readiness lifecycle.
