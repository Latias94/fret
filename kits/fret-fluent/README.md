# fret-fluent

`fret-fluent` implements Fret's host-provided `Localizer` using Project Fluent.
Pass FTL as strings from your embedded assets or asset loader. Each catalog has
its own Fluent bundle and CLDR cardinal rules.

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
direction. `set_primary` and `set_fallbacks` each advance the revision when
publishing catalogs. To switch an installed localizer, publish its replacement
through `DataStore::set_localizer`.

Lookups try the requested value or attribute in each catalog in order. An
absent pattern or a reported resolver error advances to the next catalog. Each
failed attempt rolls back the output to its original length. `try_format`
returns the first formatting error, or `MissingPattern` if no catalog has that
value or attribute. The `Localizer` trait reports failure as `false` so Fret can
use the binding's fallback text. Catalog creation reports invalid locale IDs,
FTL parse errors, and Fluent registration conflicts.

Named arguments accept borrowed `UiValue::Str`, `I64`, finite `F64`, and `Bool`.
Booleans become the strings `true` and `false`. Integers convert to Fluent's
`f64` representation, which can round values that need more than 53 bits of
precision. Null, non-finite numbers, and other value types are treated as absent
arguments. Numeric rendering, variant order, and Unicode directionality
isolation follow `fluent-bundle` 0.16 defaults.

## Formatting allocation budget

The allocation budget applies to `Localizer::format` after catalog construction,
with enough spare capacity in the caller's output `String`.

- **Zero Rust heap allocations** for compiled messages and attributes. These
  can contain text, variables, string and number literals, nested placeables,
  and variable-based selects whose branches use the same syntax. Selects
  preserve Fluent's source-order matching for strings, exact numbers, and
  CLDR cardinal categories. Compilation accepts up to 100 pattern placeables
  across the pattern and all its branches. Dynamic arguments are borrowed at
  formatting time. Fractional plural operands use a fixed stack buffer.
- **Upstream allocation budget** for patterns that reach
  `FluentBundle::write_pattern`. This includes message and term references,
  calls such as `NUMBER` (including ordinal selects and number options),
  selectors other than a variable, and patterns beyond the compilation limit.
  With named arguments, Fluent 0.16 allocates its `FluentArgs` vector once per
  attempt. Number rendering, owned selector strings, function calls, resolver
  tracking, and errors can add allocations. A fallback through multiple
  catalogs accumulates the cost of the attempts it makes.

The kit registers Fluent 0.16's `NUMBER` built-in and accepts additional host
functions via `FluentCatalog::add_function`. Function and number formatting
capabilities on the bundle path follow the registered Fluent runtime.

The allocation test sends changing strings, booleans, integers, and fractional
counts through compiled Fret expressions. It uses `allocation-counter` around
the formatting call and checks both the rendered results and zero allocation
counts. Fret expression evaluation and ownership of the resulting UI string
are outside that measurement.
