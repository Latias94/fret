# ADR-0008: Inject Localization at the Host Boundary

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Declarative labels need to react to both message argument changes and language changes.
- Hosts differ in how they store catalogs, format plural messages, and select a locale.
- Layout and text shaping need language and direction metadata in addition to the message text.

## Decision Outcome

The host supplies a `Localizer` and pinned message catalogs. Check each `t(...)`
against the base message's scalar and inline signature. On resolver failure,
discard all partial output before trying the next admitted locale. For `rich_text`,
place each named prompt or icon as a Parley `InlineBox` in translation order and
expose its localized alt at the same point in accessible text.
[Localization and rendering values](../fret-language-spec.md#33-evaluation-localization-and-rendering-values)

Localization expressions subscribe to their argument paths and to the locale
revision. The localizer advances that revision when the locale or message data
changes, and the runtime refreshes subscribed expressions during settlement.

The runtime uses the supplied locale and document direction for language-aware
text shaping and directional layout. A lightweight message table or the
optional Fluent adapter can supply the same interface. See
[Core Contracts](../contracts.md) for the localization boundary and
[companion kits](../../kits/README.md) for the Fluent adapter.

## Consequences & Trade-offs

- **Gains**: Hosts can use their own catalogs while retaining reactive declarative text and shared layout behavior.
- **Costs**: Hosts integrate a formatter, keep its revision and language metadata current, and provide appropriate fonts for the languages they support.

## Considered Options

- **Host-injected `Localizer` (Chosen)**: Catalog implementation stays with the host while the runtime owns binding refresh and presentation.
- **Fluent embedded in the runtime (Rejected)**: A default formatter would simplify one integration but impose its dependency and catalog format on all hosts.
- **Only host-preformatted strings (Rejected)**: This keeps translation outside the runtime but pushes declarative argument dependencies and refresh logic into application code.
