# fret-bindgen

Generate Rust paths and action handles for a `.fret` blueprint. The output contains the `Paths` and `Actions` structs, associated constants for the manifest names, and an `intern(&mut DataStore)` method on each struct. Use the same `DataStore` for generated handles and blueprint mounting.

```sh
fret-bindgen assets/hud.fret -o src/hud_bindings.rs \
  --path-type 'player.score=crate::Score' \
  --action-name hud.cast=cast_spell
```

The command writes to stdout by default. It resolves imports relative to their source files and resolves `@package/path` from the entry file's directory. Use `generate_with_provider` for package sources supplied by the host.

```rust
use fret_bindgen::{Options, generate};
use fret_data::parse_blueprint;

let blueprint = parse_blueprint("extern \"player.hp\" f64\naction \"hud.cast\"\n")?;
let source = generate(&blueprint, &Options::default())?;
assert!(source.contains("pub const PLAYER_HP"));
assert!(source.contains("pub const HUD_CAST"));
# Ok::<(), Box<dyn std::error::Error>>(())
```

`generate` accepts a parsed document without imports or a blueprint returned by `fret_data::asset::load_blueprint`. `generate_with_provider` combines loading with generation and returns `Ok(None)` while any asset is pending. A build script can write the returned source to `OUT_DIR` for use with `include!`. Use it in a dedicated module so each blueprint has its own `Paths` and `Actions` types.

An `extern` declaration supplies a `PathKey<T>` for its canonical `UiValue` kind when that kind has a `UiValueCodec`. The `int`, `i32`, and `i64` aliases generate `PathKey<i64>`, and `float`, `f32`, and `f64` generate `PathKey<f64>`. A host can override or supply the Rust type with `Options::path_types` or `--path-type`. If the host chooses `i32` or `f32` explicitly, `get_typed` can return `None` for a value outside that type's range even when mounting accepts the value. The generated code uses `fret-data`, and generated color, texture, and length keys also use `fret-render` or `fret-core` as applicable. Unknown paths and `list`, `object`, and `null` paths use `PathId`, which works with `DataStore::get` and `DataStore::set` for `UiValue`. Action handles use the store's `ActionInterner`. Names are the canonical names in the manifest before any mount-specific scoping.

Generated fields use snake case and their associated constants use uppercase. Keywords receive a trailing underscore. Use `Options::path_names` and `Options::action_names` or the matching CLI flags to resolve collisions or pick different names. Overrides keep the original strings used for interning. For example, `hud.cast` can be exposed as `actions.cast_spell` and `Actions::CAST_SPELL`.
