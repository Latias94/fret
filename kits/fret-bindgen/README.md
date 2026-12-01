# fret-bindgen

Generate Rust handles and name constants from a `.fret` manifest without compiling a UI tree into Rust.

```sh
fret-bindgen ui/hud.fret --root assets --package '@kit=vendor/kit' \
  --entry Hud --module hud_bindings -o src/hud_bindings.rs \
  --path-type 'player.level=crate::Level' \
  --action-name hud.cast=cast_spell
```

The command writes Rust source to stdout unless given `-o`. Relative input paths are resolved under `--root`; when omitted, the input file's directory is the logical root. Imports resolve relative to their declaring files. A repeatable `--package @pkg=<dir>` maps `@pkg/...` to a separate directory, relative to the working directory if not absolute. A package URI can also be the input file. `--entry` selects a canonical template name (such as `hud::Hud`) and its reachable bindings; omit it to describe the whole document. `--module` wraps the output in a public Rust module; omit it to emit the items directly.

```rust
use fret_bindgen::{Options, generate};
use fret_data::parse_blueprint;

let blueprint = parse_blueprint("extern \"player.hp\" f32\naction \"hud.cast\"\n")?;
let generated = generate(&blueprint, &Options::default())?;
assert!(generated.code.contains("pub const PLAYER_HP"));
assert!(generated.code.contains("pub const HUD_CAST"));
assert!(generated.dependencies.is_empty());
# Ok::<(), Box<dyn std::error::Error>>(())
```

`generate` accepts an inline document or a blueprint from `fret_data::asset::load_blueprint`. `generate_with_provider` also loads imports and returns `Ok(None)` while a source is pending. For a build script, write `Generated::code` to `OUT_DIR` for `include!`, and map the sorted, unique `Generated::dependencies` back to files for `cargo:rerun-if-changed`. Dependencies include the root and all transitive source documents, not referenced images, shaders, or sounds; their logical URIs are independent of the CLI's on-disk roots.

## Generated API

- `Paths::intern(&mut store, mount.namespace())` always takes the store and mount namespace, even for an empty or host-only manifest. Local state and authored tokens use the mount namespace; shared host paths, system tokens, and assets do not. For example, `state "draft"` produces `paths.draft`, and `$draft` produces `paths.token_draft`.
- Writable fields (writable `extern`s, local `state`, and otherwise undeclared two-way targets) are `PathKey<T>` or `PathId`. Read-only fields (`extern ... read-only=#true`, computed paths, tokens, or otherwise undeclared read paths) are `ReadKey<T>` or `ReadPath`, with `get(&store)` and `id()`, but no typed write key. The trusted `DataStore` API can still update a read-only `extern` explicitly; the `extern` flag controls writes from the UI.
- `extern` types preserve `i32` and `f32`; `int` aliases `i64`, `float` aliases `f64`, and `str` aliases `string`. Repeated declarations must agree on the exact type and write policy. `list`, `object`, `null`, and undeclared paths use dynamic handles unless a type is supplied through `Options::path_types` or `--path-type`. The runtime storage kind may have a wider range than a narrow Rust codec; reading an out-of-range value yields `None`.
- `Actions::intern(&mut store)` interns action IDs. Pass the ID from `UiAction::Trigger` to `actions.decode(id)` for a variant such as `Action::CastSpell`; unrelated IDs return `None`. Always use the store that mounted the blueprint.
- `Templates`, `Themes`, `Slots`, and `Assets` expose manifest names as string constants. `Slots` lists template projection slots and literal `host_slot` IDs. `Assets` includes import URIs and other named asset references, resolved against their source documents.

The generated code only needs `fret-data` at runtime, plus `fret-render` for `color` or `texture` and `fret-core` for `length`. A type override must be valid in the generated module and implement `UiValueCodec`; use a qualified path such as `crate::Level` to refer to a host alias.

Generated fields use snake case, constants use uppercase, and action variants use PascalCase. Field keywords receive a trailing underscore. Use `Options::path_names` and `Options::action_names` or the matching CLI flags to resolve collisions or pick different names. Overrides never change the strings used for interning. For example, `hud.cast` can be exposed as `actions.cast_spell`, `Actions::CAST_SPELL`, and `Action::CastSpell`.
