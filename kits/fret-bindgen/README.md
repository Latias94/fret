# fret-bindgen

Generate Rust handles and name constants from a `.fret` manifest without compiling a UI tree into Rust.

```sh
fret-bindgen ui/hud.fret --root assets --package '@kit=vendor/kit' \
  --entry Hud --module hud_bindings -o src/hud_bindings.rs \
  --path-type 'player.level=crate::Level' \
  --action-name hud.cast=cast_spell
```

The command writes Rust source to stdout unless given `-o`. Relative input paths are resolved under `--root`, or under the input file's directory when `--root` is omitted. Imports resolve relative to their declaring files. Repeat `--package @org/pkg=<dir>` or `--package @kit=<dir>` to map packages to directories. A package URI can also be the input file. `--builtin` adds the official embedded registries beneath filesystem mappings. `--entry` selects a canonical template name (such as `hud::Hud`) and its reachable bindings. Omit it to describe the whole document. `--module` wraps the output in a public Rust module.

`fret bindgen` runs the same command. Run `fret check <file-or-directory> --builtin` to validate an import graph or recursively check a project. `--deny-warnings` treats unused private styles as errors. `--schema-json` writes the project schema to stdout or to the supplied file. `fret tokens dtcg-to-fret` and `fret tokens fret-to-dtcg` convert between W3C DTCG 2025.10 JSON and a `.fret` token layer.

Use `--base-controls` with `fret check` or `fret bindgen` for documents mounted by `fret_base::BaseRuntime`. The flag uses `fret_base::CONTROL_TAGS` for validation, handle generation, and schema export. Library callers can pass the same descriptors through `Options::custom_tags`.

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

- `Paths::intern(&mut store, mount.namespace())` always takes the store and mount namespace. Document-level state uses that namespace. For example, `state "draft"` produces `paths.draft`, and `$draft` produces the mounted token lookup `paths.token_draft`.
- Writable paths (writable `extern`s, document state, and otherwise undeclared two-way targets) are `PathKey<T>` or `PathId`. Read-only store paths use `ReadKey<T>` or `ReadPath` with `get(&store)` and `id()`. `extern ... read-only=#true` restricts UI writes and still permits updates through the trusted `DataStore`.
- `extern` types preserve `i32` and `f32`; `int` aliases `i64`, `float` aliases `f64`, and `str` aliases `string`. Repeated declarations must agree on the exact type and write policy. `list`, `object`, `null`, and undeclared paths use dynamic handles unless a type is supplied through `Options::path_types` or `--path-type`. The runtime storage kind may have a wider range than a narrow Rust codec; reading an out-of-range value yields `None`.
- `Locals::DRAFT.path(&mount, instance)`, `.get(&mount, &store, instance)`, and `.set(&mount, &mut store, instance, value)` address one live instance of the declaring template. Use `local:Template::state` or `local:Template::state[0]` for overrides. The template name includes its import namespace and, for imported private templates, its source URI followed by `#`.
- Generated environment and theme paths use `.get(&store, &mount)`. Use `.get_at(&store, &mount, node)` to read an authored node's lexical token override.
- `paths.pos_x` and `paths.pos_y` expose independent `path()`, `channel()`, and `get(&store)` methods. Writable channels expose `set(&mut store, value)`, which merges into the current vector. Channel type overrides accept `f32` and `f64`. Use `pos[0]` for the component when a flat key `pos.x` exists. If `pos[0]` is itself a flat key, use `channel:pos[0]` for the component. Prefix a global name that starts with `local:`, `channel:`, or `global:` with `global:` when overriding it.
- `Actions::intern(&mut store)` interns action IDs. Pass the ID from `UiAction::Trigger` to `actions.decode(id)` for a variant such as `Action::CastSpell`; unrelated IDs return `None`. Always use the store that mounted the blueprint.
- `Templates`, `Themes`, `Slots`, and `Assets` expose manifest names as string constants. `Templates` lists callable entries, and `Slots` lists template projection slots and literal `host_slot` IDs. `Assets` includes import URIs and other named asset references, resolved against their source documents.

The generated code only needs `fret-data` at runtime, plus `fret-render` for `color` or `texture` and `fret-core` for `length`. A type override must be valid in the generated module and implement `UiValueCodec`; use a qualified path such as `crate::Level` to refer to a host alias.

Generated fields use snake case, constants use uppercase, and action variants use PascalCase. Field keywords receive a trailing underscore. Use `Options::path_names` and `Options::action_names` or the matching CLI flags to resolve collisions or pick different names. Overrides never change the strings used for interning. For example, `hud.cast` can be exposed as `actions.cast_spell`, `Actions::CAST_SPELL`, and `Action::CastSpell`.
