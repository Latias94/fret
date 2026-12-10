# fret-bindgen

Generate host bindings from the five verified ABI v1 tables of a compiled `@fret(1)` App. Use `fret-bindgen` from `build.rs` or in a test that checks generated source into version control.

```rust
use fret_bindgen::{Options, generate};
use fret_data::parse_blueprint;

let blueprint = parse_blueprint(r#"@fret(1)
extern readonly hp: Number = "player.hp"
action cast(u64) = "hud.cast"
export component Hud() { text(f"HP {hp}") }
"#)?;
let generated = generate(&blueprint, &Options::default())?;
assert!(generated.code.contains("pub const PLAYER_HP"));
assert!(generated.code.contains("pub const HOST_SCHEMA_HASH"));
# Ok::<(), Box<dyn std::error::Error>>(())
```

Use `generate_with_provider` for source closures loaded through an `AssetProvider`. `Generated::dependencies` contains their deduplicated source URIs and `Generated::manifest.dependencies` preserves provider revisions. A package with a `fret.toml` can be loaded with `UiBlueprint::from_package_files`. Set `Options::entry` to select one exported component name in `Entries`. Externs, actions and port descriptors describe the App-wide bus in every output.

## Bind and mount

Pass a verified `fret_data::runtime::FretBundle` to `Bindings::bind(&bundle, &mut store)`. It checks the full 128-bit `HOST_SCHEMA_HASH` before interning paths and actions. Use `Bindings::verify_schema` when another part of the host owns the store. Supply `bindings.paths.extern_paths()`, `HOST_ACTION_NAMES`, and `Some(HOST_SCHEMA_HASH)` in `BundleMountOptions` when mounting or reloading an App bundle.

```rust,ignore
let bindings = Bindings::bind(&bundle, &mut store)?;
let paths = bindings.paths.extern_paths();
let mut mount = bundle.mount(Entries::HUD, &mut tree, &mut store, BundleMountOptions {
    extern_paths: &paths,
    actions: HOST_ACTION_NAMES,
    host_schema_hash: Some(HOST_SCHEMA_HASH),
    ..Default::default()
})?;
```

- `ENTRY_PORTS` gives the verified IDs, kind, flags, and type hashes for parameters, events and outputs. An output ID can be passed to `MountedBundle::output`.
- Writable externs expose typed setters via `bindings.paths.writer(&mut store)`. Read-only handles provide `get` and `id`. `ViewModel::bind(&bundle, &mut store)` provides host setters for public externs, including those that are read-only from Fret. `sync_to_store` publishes queued fields and retains rejected and pending fields for retry.
- Scalar types use `UiValueCodec`. Linked record, enum, list and nullable types have generated conversions. Records encode in verified field order. Enums use numeric tags and, for payload variants, an ordinal tag/payload pair. Secret-bearing externs and actions have no public value handles.
- `bindings.decode_action(&event)` validates the payload of a known `UiAction::Trigger`. `Action::from_envelope`, `Action::from_json`, `Action::from_js_safe_json` and `Action::into_envelope` use the generated shape. Unit actions preserve an absent payload, nullable actions preserve explicit null, and named arguments use `ActionWirePayload::Fields`.
- `Options::path_names`, `Options::action_names` and `Options::path_types` customize host identifiers and scalar `UiValueCodec` types. `Options::edition` controls Rust keyword handling. Use `Options::engine_schema` or `generate_with_descriptor_catalog` to check registered runtime descriptors.

## Synchronize generated source

Call `Generated::write_if_changed` in a build script or use `assert_bindings_in_sync` to verify a checked-in module. A presentation edit that preserves the generated contract keeps the file bytes and modification time. `abi_signatures` exposes stable per-descriptor signatures for ABI comparisons.

```bash
fret bindgen ui/hud.fret --entry Hud --module hud_ui -o src/generated/hud.rs
```

For native hosts, select `TargetLanguage::C99`, `Cpp20` or `CSharp`. Each output embeds the full hash and the verified `EntryPortDesc` records. C and C++ headers expose `EntryPortCount` and emit `EntryPorts` when the count is positive. C# exposes a read-only `EntryPorts` span. Supported public read-only records produce POD declarations that follow the verified `ExternSlotDesc`. Booleans occupy one byte, integers and numbers occupy eight bytes, and colors contain four premultiplied linear `f32` channels. C and C++ headers check size, alignment and field offsets. C# uses explicit field offsets and reports storage alignment in `AbiAlignment`.
