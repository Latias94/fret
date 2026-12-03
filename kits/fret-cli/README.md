# fret-cli

Install the `fret` developer CLI from a Fret checkout with `cargo install --path kits/fret-cli`.

```sh
fret bindgen ui/hud.fret --root assets --package '@kit=vendor/kit' \
  --entry Hud --module hud_bindings -o src/hud_bindings.rs \
  --path-type 'player.level=crate::Level' \
  --action-name hud.cast=cast_spell
```

`fret bindgen` writes Rust source to stdout unless given `-o`. `--entry` selects a canonical template and its reachable bindings. Omit it to describe the whole document. `--module` wraps the output in a public Rust module. For handle generation from `build.rs`, use the library. [fret-bindgen](../fret-bindgen/README.md)

Run `fret check <file-or-directory>` to validate an import graph or recursively check a project. `--deny-warnings` treats unused private styles as errors. `--schema-json` writes the project schema to stdout or to the supplied file. `check` and `bindgen` use `fret_base::CONTROL_TAGS` and the standard kit descriptors.

`fret tokens dtcg-to-fret` and `fret tokens fret-to-dtcg` convert between W3C DTCG 2025.10 JSON and a `.fret` token layer. Use `--theme` to select a named layer.

Source commands resolve relative input paths under `--root`, or use the input file's directory by default. Imports resolve relative to the declaring file. Repeat `--package @org/pkg=<dir>` or `--package @kit=<dir>` to mount a package directory. You can pass a package URI as the source file. `--builtin` adds official embedded registries below filesystem mappings.

## Localization

```sh
fret l10n ui locales/en locales/fr \
  --domain inventory=locales/inventory/en.ftl \
  --domain inventory=locales/inventory/fr.ftl
```

Pass a `.fret` file or a directory of `.fret` sources, followed by one or more Fluent catalogs. Each catalog is an `.ftl` file or a directory whose `.ftl` files form one catalog. Catalog paths are relative to the working directory. Positional catalogs serve the default domain, and `--domain name=path` supplies a catalog for calls with `domain='name'`.

The command follows `.fret` imports and checks each supplied catalog independently. It reports missing and unused message values and attributes, plus missing and unexpected parameters. `plural=` supplies `$count` and `context=` supplies `$context`. Fluent message references count as uses and contribute their required parameters. Findings cause a nonzero exit status.
