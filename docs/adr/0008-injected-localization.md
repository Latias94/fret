# ADR-0008: Inject Catalog Formatting at the Host Boundary

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Localized expressions depend on both typed arguments and the active locale/catalog revision.
- Applications may use different catalog tooling and formatting implementations.
- Inline content order and text direction must remain correct for shaping and accessibility.

## Decision Outcome

The package manifest's `[i18n]` section identifies its canonical Fluent catalog
and supported locale inputs. The v1 compiler validates message argument and
inline-slot signatures against those catalogs and encodes catalog data in the
bundle's `I18nCatalog` section. Calls use `t(key, args: ..., inline: ...)`, and
translations may reorder named inline slots. [Language specification](../fret-language-spec.md) |
[Package and binary ABI specification](../fret-pkg-abi-spec.md)

At runtime, the host supplies the formatter through the `Localizer` seam. It
reports the active BCP 47 locale, text direction and a revision that changes
with its active catalog data. The runtime reevaluates subscribed localization
bindings when their arguments or locale revision changes, and uses translated
inline order for both rich-text placement and accessible text. If a catalog
cannot resolve a message, it discards partial output before the next admitted
locale is tried. A Fluent adapter can implement the formatter, with catalogs
owned by the host.

The compiler validates and emits catalogs. The runtime cutover connects them to
the `fret-data::Localizer` interface and CLI workflow. [Cutover plan](../plans/23-fret-v1-cutover.md)

## Consequences & Trade-offs

| Gains | Costs |
| --- | --- |
| Hosts choose catalog infrastructure while source contracts catch message mismatches and runtime bindings follow locale changes. | Hosts maintain catalog revisions and language metadata, and supply fonts for their supported scripts. |

## Considered Options

| Option | Outcome | Reason |
| --- | --- | --- |
| Manifest-declared catalogs with a host formatter seam | Chosen | Compile-time signatures and runtime locale choice have distinct owners. |
| One mandatory embedded formatter | Rejected | Every host would inherit a formatter and catalog representation whether needed or not. |
| Host-preformatted literal strings only | Rejected | Locale and argument dependencies would be duplicated in application code. |
