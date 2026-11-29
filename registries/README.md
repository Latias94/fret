# Official Fret registries

These registries ship declarative templates and styles. The app pack uses clear focus rings,
roomy spacing, and raised surfaces. The studio pack uses compact rows, hairline rules, and mono
readouts. Use one token theme at the root of the document. Every theme defines the same 36
[semantic tokens](../docs/fret-language-spec.md#6-the-36-canonical-semantic-tokens-adr-0009).

For package imports, map the `@fret-ui/app/` and `@fret-ui/studio/` URI prefixes in your
`AssetProvider` to `fret-ui-app/` and `fret-ui-studio/` respectively. Keep the theme import
unaliased unless you also alias the component imports to the same namespace. Copy ownership uses
the same assets and relative paths instead. You can import the `index.fret` catalog or only
`components/<name>.fret`.

```kdl
import "@fret-ui/app/themes/light.fret"
import "@fret-ui/app/index.fret"
```

```kdl
import "ui/themes/dark.fret"
import "ui/components/button.fret"
```

The registries do not run application actions. Route named actions through `DataStore`, handle
presentation with the existing layer and widget behaviors, and drain `UiCue` separately. For an
editor with a visible label, associate the label and editor node with `SemanticsNode::labelled_by`
when wiring the host. This keeps the accessible name stable as the draft changes. For compact
icon buttons in Studio, `studio-label` carries the optional accessible name. App items with a
shared action carry `app-key` and Studio items carry `studio-key`. Read these properties with
`MountedBlueprint::active_prop` using the `source` in the action. The app slider selects a
discrete stop and the number field increments or decrements through named actions. Feedback
identifiers under `@fret-ui/*/cues/` are host-resolved; the packs do not include audio files.

Table and grid skins declare `data_table` and `data_grid` roots. Register the matching kits' tag
specs, route the mount delta after mount, flush, or reload, and populate the visible rows and
tiles from your model. Leave the preview row or tile slots empty when a kit supplies the nodes.
The [app](fret-ui-app/gallery.fret) and [studio](fret-ui-studio/gallery.fret) galleries demonstrate
arguments and slots. Their sample host paths are initialized in the
[registry harness](../kits/fret-grid/tests/registries.rs).

The registry suite parses all assets with Fret, validates tokens, exercises template reload and
input, and compares offscreen sRGB fixtures. The fixtures embed Noto Sans and a Fira Mono subset
for repeatable font selection. The subset is distributed under the SIL Open Font License in the
[test fixtures](../kits/fret-test/tests/fixtures/FiraMono-LICENSE). The default suite runs the
CPU checks. Enable `registry-goldens` for the comparisons on a native `wgpu` adapter.

```bash
cargo test --manifest-path kits/Cargo.toml -p fret-grid --test registries
cargo test --manifest-path kits/Cargo.toml -p fret-grid --features registry-goldens --test registries
FRET_UPDATE_GOLDENS=1 cargo test --manifest-path kits/Cargo.toml -p fret-grid --features registry-goldens --test registries app_goldens
```
