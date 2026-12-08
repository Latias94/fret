# fret-fluent

`fret-fluent` implements Fret's host-provided `Localizer` using Project Fluent.
Pass FTL as strings from your embedded assets or asset loader. Each catalog uses
its locale's CLDR cardinal rules.

```rust
use fret_data::DataStore;
use fret_fluent::{CatalogError, FluentCatalog, FluentLocalizer};

fn install_localizer(store: &mut DataStore) -> Result<(), CatalogError> {
    let primary = FluentCatalog::new("fr", ["greeting = Bonjour, { $name } !"])?;
    let fallback = FluentCatalog::new("en", [
        "greeting = Hello, { $name }!\n    .short = Hi, { $name }!",
    ])?;
    let mut localizer = FluentLocalizer::new(primary);
    localizer.set_fallbacks([fallback]);
    store.set_localizer(Some(Box::new(localizer)));
    Ok(())
}
```

Use `t('greeting', name=user.name)` for the message value or
`t('greeting', attr='short', name=user.name)` for the attribute. The primary
catalog supplies the canonical Unicode language identifier and horizontal
direction. `set_primary`, `set_fallbacks`, and successful
`FluentLocalizer::add_resource_overriding` calls advance the revision. To switch
an installed localizer, publish its replacement through `DataStore::set_localizer`.

Register a named catalog chain with `localizer.set_domain("inventory", primary, fallbacks)`.
`t('items', domain='inventory', context='toolbar', plural=selected_count)` selects
the `inventory` chain and makes `$context` and `$count` available to the Fluent
pattern. A context can select a wording variant through a Fluent select expression.
`plural` evaluates to an integer or finite float and takes precedence over an
explicit `count` argument in Fluent. A missing or invalid plural count uses the
binding's fallback. An explicit domain searches its own catalog chain. A request
without a domain uses the default chain.

Lookups try the requested value or attribute in each catalog in order. An
absent pattern or a reported resolver error advances to the next catalog. Each
failed attempt rolls back the output to its original length. `try_format`
returns the first formatting error, or `MissingPattern` if no catalog has that
value or attribute. The `Localizer` trait reports failure as `false` so Fret can
use the binding's fallback text. Register `on_missing_key(|key, attr| ...)` to
observe absent values or attributes after all catalogs miss. Resolution errors
and successful fallback lookups do not call it. Catalog creation reports invalid
locale IDs, FTL parse errors, and Fluent registration conflicts.

Use `FluentCatalog::add_resource_overriding` before installing a catalog, or
`FluentLocalizer::add_resource_overriding` to update the primary catalog. A new
entry replaces the old value and all its attributes; names not mentioned in
the resource are untouched. If the update cannot be loaded, the old entries
remain available.

Named arguments accept borrowed `UiValue::Str`, `I64`, finite `F64`, and `Bool`.
Booleans become the strings `true` and `false`. Integer arguments render without
rounding, and compiled numeric selectors preserve exact integer keys. Null,
non-finite numbers, and other value types are treated as absent arguments.
Unicode bidi isolation follows `fluent-bundle` defaults; disable it on a catalog
with `set_use_isolating(false)`. Use `set_formatter(Some(formatter))` to override
placeable rendering in that catalog and `set_formatter(None)` to restore the
default. The formatter receives `FluentInteger` inside `FluentValue::Custom`
when an integer is outside the safe `f64` range. It does not change select
matching.

## Formatting allocation budget

`FluentCatalog::new` guarantees zero Rust heap allocations in `Localizer::format`
with enough spare capacity in the caller's output `String` and no custom hooks.
Keep all catalogs in the fallback chain on this constructor to preserve the
guarantee during lookup.

Compiled messages and attributes can contain text, variables, string and number
literals, nested placeables, and selects using those values. They also accept
`NUMBER($arg)` or `NUMBER(literal)` with literal options, including ordinal
selects. Selects preserve Fluent's source-order matching for strings, exact
numbers, and CLDR plural categories. Compilation accepts up to 100 placeables
across a pattern and its branches. Dynamic arguments are borrowed at formatting
time. Fractional plural operands use a fixed stack buffer.
`FluentCatalog::with_full_resolver` also accepts patterns that require
`FluentBundle::write_pattern`. This includes message and term references,
host functions, more complex `NUMBER` calls, and patterns beyond the compilation
limit. When the upstream resolver handles a select, it treats `FluentInteger`
as a custom value and uses the select's default arm. Floats at or above `2^64`
also retain the upstream resolver's plural-operand limit. Keep selectors over
these values in compiled messages for exact matching.
With named arguments, Fluent 0.16 allocates its `FluentArgs` vector once per
attempt. Number rendering, owned selector strings, function calls, resolver
tracking, and errors can add allocations. A fallback through multiple catalogs
accumulates the cost of the attempts it makes. `FluentCatalog::new` reports
`UnsupportedPattern` at construction if a message requires that resolver.

The kit extends Fluent 0.16's `NUMBER` built-in to preserve wide integer arguments
also on the resolver path. Register additional host functions via
`FluentCatalog::add_function` on a full-resolver catalog.

The allocation test sends changing strings, booleans, integers, and fractional
counts through compiled Fret expressions. It uses `allocation-counter` around
the formatting call and checks both the rendered results and zero allocation
counts. Fret expression evaluation and ownership of the resulting UI string
are outside that measurement.

## Compact CLDR data

Use `fret_fluent::cldr::LocaleData::for_locale` to look up number symbols, currency symbols and
placement, short decimal patterns, list conjunctions, relative-time patterns, and Gregorian
calendar labels. Lookups match the primary language case-insensitively and fall back to `en-US`.
The tables return static CLDR strings for use in host formatters.

The default `all-locales` feature includes `en-US`, `zh-CN`, `ja-JP`, `de-DE`, `fr-FR`, `es-ES`,
and `ar-EG`. Set `default-features = false` for `en-US` alone, and add individual features such as
`locale-ja-jp` to compile only the locales the application needs.

The data comes from Unicode CLDR 48.0.0 and is distributed under the Unicode License v3.
Run `python3 kits/fret-fluent/tools/generate_cldr.py --check` from the repository root to verify
the calendar projection used by `fret-datetime`. Add `--source /path/to/cldr-json` to also verify
against a local checkout of the CLDR JSON `48.0.0` release. Use `--source` without `--check` to
regenerate both kits' tables. [Data license](LICENSE-UNICODE)
