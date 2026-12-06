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
With `--entry`, it also looks up exported enums, structs, themes, and keyframes by name,
including names qualified by an import alias.
Save a control's minimal skin snippet to a `.fret` file and preview it with `--entry MinimalSkin`.
`fmt` edits Native sources in place and preserves comments. `--check` lists sources
that need formatting.

Preview runs offscreen with a bundled font, a fixed frame clock, and a CPU renderer by default.
Set the fixture with `--theme light|dark|high-contrast`, `--size WxH`, `--scale S`, `--rtl`,
`--pseudo-l10n`, or `--data mock.json`. JSON reports separate static, mount, layout, semantic,
and pixel results. A limited phase identifies unavailable host resources, controller coverage,
or skipped CPU draws. Build with `--features gpu` to use `--backend gpu` on a host with a GPU.
Both backends use public paint extraction. Password fields retain their chrome while the
preview redacts their text, placeholders, selections, and carets.

Source commands resolve relative input paths under `--root`, or use the input file's directory by
default. The nearest `fret-lock.json` supplies installed package directories. Imports resolve
relative to the declaring file. Repeat `--package @org/pkg=<dir>` to
mount a package directory explicitly. You can pass a package URI as the source file. `--builtin`
adds the embedded App, Studio, and icon registries below filesystem mappings.

## Patch a workspace

Save this Native source as `hud.fret`.

```fret
@fret(1)

state selected: Bool = false
template GameHud {
    button &boost {
        width: 160px
        height: 36px
        value: selected ? "Boost armed" : "Arm boost"
        on click => set selected = !selected
    }
}
```

Run `fret patch hud.fret --format json` to get the current `baseline`. Save the following
protocol 2 batch as `ops.json` and substitute the returned baseline for `<baseline>`.

```json
{"protocol":2,"baseline":"<baseline>","ops":[{"op":"UpdateState","target":{"document":"hud.fret","owner":"$module","kind":"module"},"name":"selected","expect":{"presence":"present","declaration":"state selected: Bool = false"},"replacement":"state selected: Bool = true"}]}
```

```sh
fret patch hud.fret --ops ops.json --sandbox --format json
fret patch hud.fret --ops ops.json --commit --approval "$approval" --writable hud.fret
```

The sandbox returns layout and semantic diffs, preview checks, and an `approval` digest that pins
the batch and its source revisions. Use the digest with `--commit` and repeat `--writable` for each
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
changes by default. Use `--force` to replace them explicitly.

## Local MCP

Start `fret mcp --workspace <dir>` for newline-delimited JSON-RPC over stdio. It exposes `check`,
`docs`, `patch_sandbox`, `preview_check`, and `add`. `tools/list` describes the arguments.
`preview_check` uses the active in-memory draft. Call `patch_sandbox` with the same entry and
`"rollback": true` to restore the previous draft. Its `audit_history` records applied batches
and rollbacks for the entry during the session. Publish an approved batch through the CLI
using its approval digest and pass the server's workspace as `--root` for a nested entry. Launch with
`--allow-add` to permit registry installation. [Fret authoring skill](../../skills/fret-authoring/SKILL.md)

Send the following requests after substituting the source baseline as above.

```jsonl
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"fret-authoring","version":"1"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"docs","arguments":{"symbol":"tree_view"}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"check","arguments":{"path":"hud.fret","deny_warnings":true}}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"patch_sandbox","arguments":{"entry":"hud.fret","ops":{"protocol":2,"baseline":"<baseline>","ops":[{"op":"UpdateState","target":{"document":"hud.fret","owner":"$module","kind":"module"},"name":"selected","expect":{"presence":"present","declaration":"state selected: Bool = false"},"replacement":"state selected: Bool = true"}]}}}}
{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"preview_check","arguments":{"entry":"hud.fret"}}}
{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"patch_sandbox","arguments":{"entry":"hud.fret","rollback":true}}}
{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"preview_check","arguments":{"entry":"hud.fret"}}}
```

## Generate bindings and convert tokens

```sh
fret bindgen ui/hud.fret --root assets --package '@org/pkg=vendor/pkg' \
  --entry Hud --module hud_bindings -o src/hud_bindings.rs \
  --path-type 'player.level=crate::Level' \
  --action-name hud.cast=cast_spell
```

`fret bindgen` writes Rust source to stdout unless given an output path. `--entry` selects a
canonical template and its reachable bindings. Omit it to describe the whole document.
`--module` wraps the output in a public Rust module. Use `--edition` to select the target Rust
edition for identifier validation. For handle generation from `build.rs`, use
the library. [fret-bindgen](../fret-bindgen/README.md)

`fret tokens dtcg-to-fret` and `fret tokens fret-to-dtcg` convert between W3C DTCG 2025.10 JSON and Native `@tokens` blocks. Use `--theme` to select a named layer.

File-writing options accept `-o`, `--output`, and `--out`. For `add`, the output path is the lockfile.

## Localization

```sh
fret l10n ui locales/en locales/fr \
  --domain inventory=locales/inventory/en.ftl \
  --domain inventory=locales/inventory/fr.ftl
```

Pass a `.fret` file or a directory of `.fret` sources, followed by one or more Fluent catalogs. Each catalog is an `.ftl` file or a directory whose `.ftl` files form one catalog. Catalog paths are relative to the working directory. Positional catalogs serve the default domain, and `--domain name=path` supplies a catalog for calls with `domain: "name"`.

The command follows `.fret` imports and checks each supplied catalog independently. It reports missing and unused message values and attributes, plus missing and unexpected parameters. A call can supply parameters with `t("key", args: { name: value })`. Fluent message references count as uses and contribute their required parameters. Findings cause a nonzero exit status.
