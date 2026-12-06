# fret-ui-assets

Embed the official `@fret-ui/app`, `@fret-ui/studio`, and `@fret-ui/icons` packages with
`BuiltinAssetProvider`. The provider serves static bytes through `fret_data::asset::AssetProvider`.
The crate builds from its own `assets/` directory, and applications can load these packages
without a registry directory at runtime.

```rust
use fret_data::asset::{AssetProvider, load_blueprint};
use fret_ui_assets::BuiltinAssetProvider;

let mut assets = BuiltinAssetProvider::new();
let uri = assets.package_roots().resolve("@fret-ui/app/gallery.fret")?;
let gallery = load_blueprint(&mut assets, &uri)?;
let manifest = assets.manifest();
```

Import a matching theme alongside the App or Studio catalog. Register the controller tags
from the package's `required_kits`. The full App catalog uses `fret-base`, `fret-datetime`,
`fret-grid`, and `fret-table`. The Studio public catalog uses `fret-base`, `fret-grid`, and
`fret-inspector`. The Stories package uses these kits and `fret-devtools`.

```rust
let tags: Vec<_> = fret_base::CONTROL_TAGS.iter().copied()
    .chain(fret_datetime::mount::DATETIME_TAGS.iter().copied())
    .chain([fret_grid::DATA_GRID_TAG, fret_table::DATA_TABLE_TAG])
    .collect();
```

This tag list compiles the full App catalog. Attach `fret_base::BaseRuntime` to a
change-tracked mount to drive Base controls. For the date and time controls, publish views
from the host's `fret-datetime` controllers and use `fret_datetime::mount::DateTimeMount`
to project their state and route input.
To substitute assets, use a `CompositeAssetProvider` with a memory or filesystem provider
first and `BuiltinAssetProvider` as the fallback. Register the same package root in the
overlay when replacing files in an embedded package.

## App core

`@fret-ui/app/core.fret` exposes the App components that use Fret primitives and `fret-base`
controls. The full `@fret-ui/app/index.fret` also exports `Calendar`, `DatePicker`, `TimePicker`,
`DataTable`, and `DataGrid`.

```fret
@fret(1)
import "@fret-ui/app/core.fret" as app
theme dark {
    import "@fret-ui/app/themes/dark.fret" as app
}

template Main { app::Button(label: "Apply") }
```

Enable `app-core` to use `fret_ui_assets::app_core::CONTROL_TAGS` for linking,
`app_core::descriptor_catalog()` for authoring tools, and `app_core::BaseRuntime` for control
attachment. The feature adds `fret-base` to the provider's dependencies.

```toml
fret-ui-assets = { version = "0.2", default-features = false, features = ["app-core"] }
```

## Icons

The catalog exports named SVG paths and the `Icon` template. Icons default to 16 logical
pixels, with a 1.5-unit stroke inside a 24 × 24 view box and round caps and joins. Set
`color` with a token or a color literal such as `#2563eb`, or override `icon.default-color` in
a subtree. Imports with aliases qualify both the template and the corresponding tokens.

```fret
@fret(1)

import "@fret-ui/icons/index.fret" as icons

template Main {
    row {
        icons::Icon(path: $(icons::icon.search))
        icons::Icon(path: $(icons::icon.check), size: 24px, color: #2563eb) {
            root { aria-label: "Complete" }
        }
    }
}
```

## Bundle manifest

Schema version 1 describes each package, its required external kits, and its assets in
canonical URI order. Each asset carries a SHA-256 hex digest, a byte count, and a revision
derived from the first eight digest bytes in big-endian order. `sprite_uris` covers both
images and atlas descriptors. `cue_uris` also lists logical cues for which the application
supplies audio or haptics. The provider serves the files listed in `assets`.

`BuiltinAssetProvider::manifest()` always provides the typed Rust manifest. The default
`manifest-json` feature enables Serde and `AssetBundleManifest::to_json()`. Set
`default-features = false` on the dependency to use the Rust manifest alone.

When updating a registry, copy the new source bytes to the matching crate-local asset
directory. The parity suite checks file lists and exact bytes, mounts the Studio public
catalog and tools story with their declared kits, and mounts App core with Base controls.

## Registry tests

Run the App and Studio suites for behavior, accessibility, contrast, geometry, and frame budgets.
Enable `registry-goldens` to compare rendered PNGs with a native `wgpu` adapter. Set
`FRET_UPDATE_GOLDENS=1` when running the golden cases to refresh the baseline images.

```sh
cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --test registries
cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --test registries --features registry-goldens
```
