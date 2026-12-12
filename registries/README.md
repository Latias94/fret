# Official Fret registries

These `@fret(1)` registries ship declarative components, typed skins, and semantic themes. The app pack uses clear focus rings, roomy spacing, and raised surfaces. The studio pack uses compact rows, hairline rules, and mono readouts. Every theme defines the canonical semantic tokens described in [Core Contracts](../docs/contracts.md) and [Component Craft Standards](../docs/component-craft-standards.md), plus its registry's density and decoration tokens.

Use `@fret_ui/app`, `@fret_ui/studio`, `@fret_ui/icons`, `@fret_ui/game`, `@fret_ui/hud_recipes`, and `@fret_ui/stories` through `fret_ui_assets::BuiltinAssetProvider`, mount them from disk with `FsAssetProvider::mount_package`, or copy their `.fret` sources into your project. To override embedded assets, put your filesystem or memory provider first in a `CompositeAssetProvider` and register the same package roots. Declare the packages in `[dependencies]` and import them by package ID or by a subpath listed in `[exports]`. [App manifest](fret-ui-app/fret.toml) · [Icons manifest](fret-ui-icons/fret.toml)

Package installation and upgrade workflows are tracked in the [plan index](../docs/plans/README.md).

```fret
@fret(1)

import { AppTokens, light } from "@fret_ui/app/themes/light.fret"
import { Icon, Icons } from "@fret_ui/icons"

export component SearchMark() {
    frame(w: 24dp, h: 24dp) @theme(apply: light) {
        Icon(glyph: $Icons.search, color: $AppTokens.text.primary)
    }
}
```

Copied components can use relative imports inside the package's `src/` tree.

```fret
@fret(1)

import { dark } from "./themes/dark.fret"
import { Button } from "./components/button.fret"

export component SaveMark() {
    frame @theme(apply: dark) {
        Button(label: "Save")
    }
}
```

For both App and Studio packs in one window, import the token schemas separately and apply the palettes with lexical `@theme` scopes. The two packs' control heights and density tokens remain independent. [Same-window coexistence story](stories/src/coexistence.fret)

Compile with `fret_base::CONTROL_TAGS` and mount with `MountOptions::track_changes` (or mount a compiled ABI v1 `.fretb` bundle via `FretBundle::mount`). Attach the mount to `fret_base::BaseRuntime` and step it with `fret_base::UiSurfaceRuntime`. App's `Field` wires semantic links through explicit handles (`&field_label`, `&field_hint`, `&field_error_text`). `Input` and `NumberField` project their editors and affixes into an `InputGroup` frame, while sliders and numeric steppers write to their value bindings. Studio's `PropertyRow` takes a shared `label_width` and a scoped `control` slot.

`TreeOutliner` uses `TreeOutlinerRow` by default. Supply your tree model through `BaseRuntime::set_tree_view_rows` on each mount. Set `row_template` to select another authored row component, or install an explicit `TreeViewSkin` from Rust to override it. Asset picker results use `AssetPickerRow` with the same row model protocol. `AssetPickerPopover` defaults to hiding its empty message; bind `empty` to whether the same result set passed to `set_tree_view_rows` is empty, and update both when the search results change.

Route value edits through `DataStore`, handle application actions with the payload carried by `UiAction::Trigger`, and drain `UiCue` separately. Registry actions are namespaced; feedback identifiers are host-resolved and the packs do not bundle audio files.

Table and grid skins declare `data_table` and `data_grid` roots. Register `DATA_TABLE_TAG` and `DATA_GRID_TAG`, enable `MountOptions::track_changes`, and forward mount deltas to both kits before layout. Populate the visible rows and tiles from your model and leave the preview row or tile slots empty when the kit supplies nodes. The [app](fret-ui-app/src/gallery.fret) and [studio](fret-ui-studio/src/gallery.fret) galleries demonstrate arguments and slots; their sample host paths are initialized in the [registry harness](../kits/fret-ui-assets/tests/registries.rs).

Keep one panel per file and declare its host paths with `extern`. Generate typed Rust handles and actions in `build.rs` with `fret-bindgen`, then validate the project with `fret check ui/ --builtin --schema-json schema.json`. Use `fret tokens dtcg-to-fret` and `fret tokens fret-to-dtcg` to exchange W3C DTCG 2025.10 palettes with design tools.

The registry suite compiles all `@fret(1)` assets, validates tokens and parity with `kits/fret-ui-assets/assets/`, exercises hot reload and input, and compares offscreen sRGB fixtures. The fixtures embed Noto Sans and a Fira Mono subset for repeatable font selection (distributed under the SIL Open Font License in [test fixtures](../kits/fret-test/tests/fixtures/FiraMono-LICENSE)). Enable `registry-goldens` for native `wgpu` comparisons:

```bash
cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --test parity
cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --test registries
cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --features registry-goldens --test registries
FRET_UPDATE_GOLDENS=1 cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --features registry-goldens --test registries goldens
```
