# fret-cli

Install the `fret` developer CLI from a Fret checkout with `cargo install --path kits/fret-cli`.

## Check, document, and preview

```sh
fret docs select
fret docs extern --entry ui/settings.fret --builtin
fret check ui/settings.fret --builtin --format=compact --fix --deny-warnings
fret check ui/settings.fret --builtin --schema-json schema.json
fret fmt ui --check
fret preview ui/settings.fret --check --builtin --data mock.json --out preview.png
```

`check` validates a single entry and its imports or walks a directory. It reports errors and
warnings in human, compact, or JSON format. `--fix` stages versioned, mechanical edits and
publishes them after the candidate passes the check. `--deny-warnings` makes warnings fail the check.
`--schema-json` writes the live compiler and project schema to stdout or to a supplied file.
`docs` reads that same schema for controls, props, expressions, tokens, and entry contracts.
Save a control's minimal skin snippet to a `.fret` file and preview it with `--entry Skin`.
`fmt` edits sources in place and preserves comments and slashdash. `--check` lists sources
that need formatting.

Preview runs offscreen with a bundled font, a fixed frame clock, and a CPU renderer by default.
Set the fixture with `--theme light|dark|high-contrast`, `--size WxH`, `--scale S`, `--rtl`,
`--pseudo-l10n`, or `--data mock.json`. JSON reports separate static, mount, layout, semantic,
and pixel results. A limited phase identifies unavailable host resources, controller coverage,
or skipped CPU draws. Build with `--features gpu` to use `--backend gpu` on a host with a GPU.

Source commands resolve relative input paths under `--root`, or use the input file's directory by
default. The nearest `fret-lock.json` supplies installed package directories. Imports resolve
relative to the declaring file. Repeat `--package @org/pkg=<dir>` or `--package @kit=<dir>` to
mount a package directory explicitly. You can pass a package URI as the source file. `--builtin`
adds the embedded App, Studio, and icon registries below filesystem mappings.

## Patch a workspace

Use a JSON array of typed `fret_data::PatchOp` values. For example, save this batch as `ops.json`
to change the authored default of a module-level boolean `autosave` state.

```json
[{"SetLocalState":{"path":"autosave","value":{"Bool":true}}}]
```

```sh
fret patch ui/settings.fret --ops ops.json --sandbox --format json
fret patch ui/settings.fret --ops ops.json --commit --baseline "$baseline" --writable ui/settings.fret
```

The sandbox returns layout and semantic diffs, preview checks, and the baseline for the entry
and its imports. Use that `baseline` value with `--commit` and repeat `--writable` for each
source file to publish. Use `--ops -` to read the batch from stdin. `--data mock.json` supplies
transient host values for both previews. `--preview-out` saves the candidate as a PNG.

## Install a registry recipe

```sh
fret add @fret-ui/app --mode import
fret add @example/controls --from ./recipes --mode copy --dest ui
```

Use a local manifest, a directory with `fret-registry.json`, an HTTPS manifest URL, or
`git+https://example.org/recipes.git#v1`. HTTPS uses `curl` and Git sources use `git`.
The version-1 manifest contains a `recipes` array. Each recipe has a scoped package `id`,
`version`, `license`, `.fret` `entry`, `files`, and optional `dependencies` and `required_kits`.
Each file record has a package-relative `path`, source-relative `uri`, and lowercase `sha256`.
Dependencies name a `recipe` in the catalog and its exact `version`. See the integration
fixtures for a multi-package manifest. [Registry fixtures](tests/add.rs)

The command verifies files and imports before publishing. Copy mode rewrites package references
into editable sources under `ui/<org>/<pkg>` by default. Import mode installs packages under
`.fret/packages/<org>/<pkg>` and retains `@org/pkg/...` imports. The resolved `fret-lock.json`
records the source, dependency versions, checksums, and import mappings. Reruns preserve local
changes by default. Use `--force` to replace them explicitly. To use a custom `--lock` path,
mount its package directories with `--package` on subsequent source commands.

## Local MCP

Start `fret mcp --workspace <dir>` for newline-delimited JSON-RPC over stdio. It exposes `check`,
`docs`, `patch_sandbox`, `preview_check`, and `add`. `tools/list` describes the arguments.
`preview_check` uses the active in-memory draft. Call `patch_sandbox` with the same entry and
`"rollback": true` to restore the previous draft. Its `audit_history` records applied batches
and rollbacks for the entry during the session. Publish an approved batch through the CLI
using its baseline and pass the server's workspace as `--root` for a nested entry. Launch with
`--allow-add` to permit registry installation. [Fret authoring skill](../../skills/fret-authoring/SKILL.md)

## Generate bindings and convert tokens

```sh
fret bindgen ui/hud.fret --root assets --package '@kit=vendor/kit' \
  --entry Hud --module hud_bindings -o src/hud_bindings.rs \
  --path-type 'player.level=crate::Level' \
  --action-name hud.cast=cast_spell
```

`fret bindgen` writes Rust source to stdout unless given an output path. `--entry` selects a
canonical template and its reachable bindings. Omit it to describe the whole document.
`--module` wraps the output in a public Rust module. For handle generation from `build.rs`, use
the library. [fret-bindgen](../fret-bindgen/README.md)

`fret tokens dtcg-to-fret` and `fret tokens fret-to-dtcg` convert between W3C DTCG 2025.10 JSON and a `.fret` token layer. Use `--theme` to select a named layer.

File-writing options accept `-o`, `--output`, and `--out`. For `add`, the output path is the lockfile.

## Localization

```sh
fret l10n ui locales/en locales/fr \
  --domain inventory=locales/inventory/en.ftl \
  --domain inventory=locales/inventory/fr.ftl
```

Pass a `.fret` file or a directory of `.fret` sources, followed by one or more Fluent catalogs. Each catalog is an `.ftl` file or a directory whose `.ftl` files form one catalog. Catalog paths are relative to the working directory. Positional catalogs serve the default domain, and `--domain name=path` supplies a catalog for calls with `domain='name'`.

The command follows `.fret` imports and checks each supplied catalog independently. It reports missing and unused message values and attributes, plus missing and unexpected parameters. `plural=` supplies `$count` and `context=` supplies `$context`. Fluent message references count as uses and contribute their required parameters. Findings cause a nonzero exit status.
