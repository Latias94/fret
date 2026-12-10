# ADR-0009: Resolve Canonical Package Imports and Host Assets Separately

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Module imports affect linking and package boundaries. Images, fonts, and other resources have independent readiness and lifetime.
- Hosts need filesystem, memory and embedded delivery without introducing ambient I/O into the runtime.
- Imports, assets and grants need normalized identities that survive reload.

## Decision Outcome

Each source package is identified by its canonical `fret.toml` manifest and
lowercase package identity, such as `@fret_ui/app`. Relative module imports
resolve within the declaring package's `src/` boundary. Cross-package imports
resolve through declared dependencies and the target manifest's explicit
`[exports]` subpaths. The compiler validates source paths, dependency edges,
and exports before emission. [Package and binary ABI specification](../fret-pkg-abi-spec.md) |
[Language specification](../fret-language-spec.md)

External resources are normalized asset references resolved by a host-injected
`AssetProvider`. The provider reports readiness and revisions. The host owns
I/O, asynchronous completion, renderer registration and resource lifetime.
Scheme-qualified URIs are available only when the provider supports the scheme
and the restricted-mount policy grants it. The compiler references binary
assets by content digest. `verify_fretpak_envelope` checks the 48 B header, the
ordered directory and its digest, 16 B zero-gap alignment, and the payload
digest of entry 0 (`mod.fretb`). Full archive admission checks each asset payload
digest in `entries[1..]`. Mount admission uses
`AssetProvider::probe_decoded_gpu_bytes` to enforce decoded VRAM budgets.
After registering a ready texture with the renderer, the host publishes its
resolution through `DataStore`. Unresolved resources retain their authored
fallback or omit the draw.

The compiler resolves manifest imports and the current runtime has
provider-based asset resolution. The runtime cutover connects both through
verified bundle mounting. [Cutover plan](../plans/23-fret-v1-cutover.md)

## Consequences & Trade-offs

| Gains | Costs |
| --- | --- |
| Package composition has a stable exported surface, while external resources can resolve asynchronously through host policy. | Hosts configure package roots, providers and scheme grants, and coordinate ready resource handles with rendering. |

## Considered Options

| Option | Outcome | Reason |
| --- | --- | --- |
| Separate canonical imports from provider-resolved assets | Chosen | Source identity and resource readiness have distinct, verifiable contracts. |
| Runtime-owned filesystem and network access | Rejected | Ambient I/O would couple embedding, replay and restricted mounts to one environment. |
| One unrestricted URI resolver for both | Rejected | It would blur package visibility, host authorization and resource readiness. |
