# fret-data

`fret-data` connects declarative `.fret` documents to Fret's retained trees. It provides the KDL v2 parser, reactive `DataStore`, in-place blueprint editing, and the `UiReflect` schema bridge.

1. Parse standalone source with `parse_blueprint`, or use `asset::load_blueprint` with an application-provided `AssetProvider` to load imports.
2. Compile a `UiBlueprint` once and mount the resulting `CompiledModule` into one or more trees. Each mount retains its own runtime state.
3. Update the application model through `DataStore` paths and flush the mounts to apply dependent bindings. Use `BlueprintDraft` and `SandboxPolicy` for validated changes to a live mount.

The optional `atlas` feature parses and validates sprite atlas metadata independently of GPU texture creation. See the [.fret language reference](https://github.com/Latias94/fret/blob/main/docs/fret-language-spec.md) for templates, bindings, and styling.

Licensed under either MIT or Apache-2.0, at your option.
