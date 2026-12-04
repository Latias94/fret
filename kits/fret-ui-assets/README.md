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
let manifest_json = assets.manifest().to_json()?;
```

Import a matching theme alongside the App or Studio catalog. Both catalogs use
`fret-base` controls alongside the table and grid kits.

```rust
let tags: Vec<_> = fret_base::CONTROL_TAGS.iter().copied()
    .chain([fret_table::DATA_TABLE_TAG, fret_grid::DATA_GRID_TAG])
    .collect();
```

Pass `&tags` to blueprint compilation and attach `fret_base::BaseRuntime` to the
change-tracked mount to drive the controls. Add the inspector and DevTools descriptors
when loading their Studio skins.
To substitute assets, use a `CompositeAssetProvider` with a memory or filesystem provider
first and `BuiltinAssetProvider` as the fallback. Register the same package root in the
overlay when replacing files in an embedded package.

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

When updating a registry, copy the new source bytes to the matching crate-local asset
directory. The parity suite checks both file lists and exact bytes.

## Registry tests

Run the App and Studio suites for behavior, accessibility, contrast, geometry, and frame budgets.
Enable `registry-goldens` to compare rendered PNGs with a native `wgpu` adapter. Set
`FRET_UPDATE_GOLDENS=1` when running the golden cases to refresh the baseline images.

```sh
cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --test registries
cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --test registries --features registry-goldens
```
