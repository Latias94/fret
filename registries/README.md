# Official Fret registries

These registries ship declarative templates and styles. The app pack uses clear focus rings,
roomy spacing, and raised surfaces. The studio pack uses compact rows, hairline rules, and mono
readouts. Every theme defines the 36 canonical
[semantic tokens](../docs/fret-language-spec.md#6-the-36-canonical-semantic-tokens-adr-0009), plus
its registry's density and decoration tokens.

Use `@fret-ui/app`, `@fret-ui/studio`, and `@fret-ui/icons` today through
`fret_ui_assets::BuiltinAssetProvider`, mount them from disk with `FsAssetProvider::mount_package`,
or copy their `.fret` sources into your project. To override embedded assets, put your filesystem
or memory provider first in a `CompositeAssetProvider` and register the same package roots. Keep
theme and component imports in the same namespace. Import the `index.fret` catalog or individual
`components/<name>.fret` files.

Open third-party installation through `fret add` is specified in
[Plan 11](../docs/plans/11-dx-lsp-ai-loop-open-registry-and-narrative.md).

```kdl
import "@fret-ui/app/themes/light.fret"
import "@fret-ui/app/index.fret"
import "@fret-ui/icons/index.fret"

template SearchMark {
    use "Icon" path=$icon.search color=$text.primary
}
```

```kdl
import "ui/themes/dark.fret"
import "ui/components/button.fret"
```

For both packs in one document, import the catalogs under separate aliases and import their
palettes under the same aliases in each `theme` block. The trusted root selects a palette pair
from `$env.color-scheme`; the two control heights remain independent. See [the same-window
fixture](coexistence.fret).

Compile with `fret_base::CONTROL_TAGS` and mount with `MountOptions::track_changes`. Attach the
mount to `fret_base::BaseRuntime` and step it with `fret_base::UiSurfaceRuntime`. App's `Field`
wires semantic links through scoped slots. `Input` and `NumberField` project their editors and
affixes into an `InputGroup` frame, while sliders and numeric steppers write to their value
bindings. Studio's `PropertyRow` takes a shared `label_width` and a scoped `control` slot.

`TreeOutliner` uses `TreeOutlinerRow` by default. Supply your tree model through
`BaseRuntime::set_tree_view_rows` on each mount. Set `row-template` to select another authored
row template, or install an explicit `TreeViewSkin` from Rust to override it.
Asset picker results use `AssetPickerRow` with the same row model protocol. `AssetPickerPopover` defaults
to hiding its empty message. To show it, bind `empty` to whether the same result set passed to
`set_tree_view_rows` is empty, and update both when the search results change.

Route value edits through `DataStore`, handle application actions with the payload carried by
`UiAction::Trigger`, and drain `UiCue` separately. Registry actions are namespaced. Feedback
identifiers under `@fret-ui/*/cues/` are host-resolved; the packs do not include audio files.

Table and grid skins declare `data_table` and `data_grid` roots. Register `DATA_TABLE_TAG` and
`DATA_GRID_TAG`, enable `MountOptions::track_changes`, and forward mount deltas to both kits before
layout. Override `HostApp::flush_surface_mounts` with `runtime.flush_with_mount_deltas` in a native
host, or use `HostedSurface::step_with_mount_deltas` in a caller-managed frame. Forward the final
delta from an explicit `MountedBlueprint::unmount` when it returns. Populate the visible rows and
tiles from your model and leave the preview row or tile slots empty when the kit supplies nodes.
The [app](fret-ui-app/gallery.fret) and [studio](fret-ui-studio/gallery.fret) galleries demonstrate
arguments and slots. Their sample host paths are initialized in the
[registry harness](../kits/fret-ui-assets/tests/registries.rs).

Keep one panel per file and declare its host paths with `extern`. Generate the panel's Rust
paths and actions in `build.rs` with `fret-bindgen`, then validate the project with
`fret check ui/ --builtin --schema-json schema.json`. Use `fret tokens dtcg-to-fret` and
`fret tokens fret-to-dtcg` to exchange W3C DTCG 2025.10 palettes with design tools.
When checking App or Studio sources directly, register their package roots, or use
`fret check @fret-ui/app/gallery.fret --builtin` to check the embedded package and palettes.

The registry suite parses all assets with Fret, validates tokens, exercises template reload and
input, and compares offscreen sRGB fixtures. The fixtures embed Noto Sans and a Fira Mono subset
for repeatable font selection. The subset is distributed under the SIL Open Font License in the
[test fixtures](../kits/fret-test/tests/fixtures/FiraMono-LICENSE). The default suite runs the
CPU checks. Enable `registry-goldens` for the comparisons on a native `wgpu` adapter.

```bash
cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --test registries
cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --features registry-goldens --test registries
FRET_UPDATE_GOLDENS=1 cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --features registry-goldens --test registries goldens
```
