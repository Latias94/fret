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
`--sandbox` preflights authored tags, style rules, and backdrop blur requests against the default
sandbox limits. Override the node and blur ceilings with `--max-nodes` and `--max-backdrop-blurs`.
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

Add `--oracle` to measure viewport overflow and contrast against supported solid backdrops.
`--overlay audit.png --format json` enables the same audit and writes a CPU-rendered PNG.
The numbered boxes match the `overlay` array, whose `finding` indexes `oracle.findings`.
Box positions are in physical image pixels and `overflow_px` gives left, top, right, and bottom
overrun in logical pixels. Use `--check` to exit nonzero on enforced failures and still write the PNG.
Exported PNGs omit secret input text, masks, selections, and carets.
`preview --check` and `skin check` report glyph descender clipping, resting quad eligibility for the
simple shader, and per-step work. The GPU backend measures uploads on a repeated settled frame.
`warmed_frame_allocs` reports `null` with status `unsupported` until allocator instrumentation is
available. `preview --trace` and `stress --trace` include frame-level work in the report.

Source commands use the nearest `fret.toml` and resolve its package dependencies and exports.
Relative imports begin with `./` or `../` and resolve from the declaring module. `--root` sets
the command's working directory. `fret-lock.json` and `--package @org/pkg=<dir>` provide asset
locations for installed packages. Use `--builtin` to preview an embedded source URI such as
`@fret_ui/stories/src/app/pin_input.fret`.

### Custom controllers

Export the host's `TagDescriptor` JSON and declare its path in the project's `fret.toml`.

```toml
[controls]
catalog = "controls/editor.fret-controls.json"
```

The catalog path is literal and relative to the package directory. Use the `.fret-controls.json`
suffix for editor watching. The authoring tools merge the file with the standard control
catalog. Use `--catalog <path>` on a source command, `fret mcp`, or `fret-lsp` to override it while
keeping the standard controls. A descriptor can be a single record or part of a catalog, with an
optional digest to pin its canonical JSON. Malformed descriptors, repeated IDs, and names that
resolve to the same runtime controller raise a catalog error. Preview uses descriptor-backed
registrations for static structure and reports limits for behavior supplied by your host.

## Patch a workspace

Save this Native source as `hud.fret`.

```fret
@fret(1)

state selected: Bool = false
export component GameHud() {
    row &boost(w: 160dp, h: 36dp, role: .button, a11y_label: selected ? "Boost armed" : "Arm boost") {
        on press => set selected = !selected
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

## Get context, fix, and verify

```sh
fret context-pack text_input select '$app.space.md' --format json
fret context-pack --source src/settings.fret Settings --format json
fret fixes src/settings.fret --format json
fret apply-and-verify src/settings.fret --edits fixes.json --format json
fret stress src/settings.fret --size 800x600 --format json
```

The context pack fits a 1,200-token estimate in both text and compact JSON. It includes grammar,
contracts, and selected control, component, or token information. `truncated` indicates omitted detail.
`fixes` reports byte-span edits, source versions, and confidence. To apply a fix, put its `uri`,
`version`, and `edits` into a `{ "files": [...] }` batch. Combine nonoverlapping edits from the
same source version in one file record and review edits whose confidence is `needs_review`.

`apply-and-verify` also accepts the Protocol 2 batch through `--ops`. It compiles, lints, mounts,
and runs CPU and oracle checks on an in-memory candidate before publishing the changed files.
A failed check leaves every file unchanged. Use `--verify <entry.fret>` for additional entry
files and `--data <mock.json>` when host values are required. Every edited source must be loaded
by a verified entry. `stress` needs no fixture file. It supplies typed inputs to parameterized
components in memory and runs Empty, Dense, Overflow, RTL, 2× text, and High Contrast cases. The
report identifies any limits to synthesized data or preview coverage.

## Install a registry recipe

```sh
fret add @fret_ui/app --mode import
fret add @example/controls --from ./recipes --mode copy --dest ui
```

Use a local manifest, a directory with `fret-registry.json`, an HTTPS manifest URL, or
`git+https://example.org/recipes.git#v1`. HTTPS uses `curl` and Git sources use `git`.
The version-1 manifest contains a `recipes` array. Each recipe has a scoped package `id`,
`version`, `license`, `.fret` `entry`, `files`, and optional `dependencies` and `required_kits`.
Each file record has a package-relative `path`, source-relative `uri`, and lowercase `sha256`.
Dependencies name a `recipe` in the catalog and its exact `version`. The integration
fixtures include a multi-package manifest. [Registry fixtures](tests/suite/add.rs) · [Official registries](../../registries/README.md)

The command verifies files and imports before publishing. Copy mode rewrites package references
into editable sources under `ui/<org>/<pkg>` by default. Import mode installs packages under
`.fret/packages/<org>/<pkg>` and retains `@org/pkg/...` imports. The resolved `fret-lock.json`
records the source, dependency versions, checksums, and import mappings. Reruns preserve local
changes by default. Use `--force` to replace them explicitly.

```sh
fret diff @fret_ui/app --format json
fret upgrade @fret_ui/app --plan --from ./new-registry --format json
fret upgrade @fret_ui/app --apply --from ./new-registry
fret upgrade @fret_ui/app --rollback
```

`diff` compares an Import-mode install with its pinned baseline. `upgrade` merges against the new
registry projection, preserving nonconflicting local edits. Plans and unresolved conflicts do not
change the install or lockfile. Rollback restores the last applied upgrade when its published state
is still unchanged. For an older Import lock without a stored baseline, rerun `add --mode import`
against the originally pinned registry version.

## Local MCP

Start `fret mcp --workspace <dir>` for newline-delimited JSON-RPC over stdio. It exposes `check`,
`docs`, `patch_sandbox`, `preview_check`, `add`, `fret_context_pack`, `fret_fixes`,
`fret_apply_and_verify`, and `fret_stress`. `tools/list` describes the arguments.
`preview_check` uses the active in-memory draft. Call `patch_sandbox` with the same entry and
`"rollback": true` to restore the previous draft. Its `audit_history` records applied batches
and rollbacks for the entry during the session. `fret_apply_and_verify` publishes a verified batch
to the workspace. To publish an approved sandbox batch instead, pass its approval digest to the CLI
and pass the server's workspace as `--root` for a nested entry. Launch with
`--allow-add` to permit registry installation. [Fret authoring skill](../../.agents/skills/fret-authoring/SKILL.md)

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

`fret tokens dtcg-to-fret` and `fret tokens fret-to-dtcg` convert between W3C DTCG 2025.10 JSON and `@fret(1)` typed `tokens` blocks. Use `--theme` to select a named layer, including a theme re-exported by the entry. When imported schemas overlap, their declared aliases or names keep their token paths distinct. Asset references export as path strings. Fret-specific values without a portable DTCG equivalent, such as a partial `TextStyle`, export as authored source strings.

`fret tokens import --from shadcn` and `fret tokens derive` emit `AppPalette`
with `app_palette_light` and, when dark colors are present, `app_palette_dark`.
These names let the generated themes coexist with the built-in App's `light`
and `dark` themes.

File-writing options accept `-o`, `--output`, and `--out`. For `add`, the output path is the lockfile.

## Localization

```sh
fret l10n ui locales/en locales/fr \
  --domain inventory=locales/inventory/en.ftl \
  --domain inventory=locales/inventory/fr.ftl
```

Pass a `.fret` file or a directory of `.fret` sources, followed by one or more Fluent catalogs. Each catalog is an `.ftl` file or a directory whose `.ftl` files form one catalog. Catalog paths are relative to the working directory. Positional catalogs serve the default domain, and `--domain name=path` supplies a catalog for calls with `domain: "name"`.

The command follows `.fret` imports and checks each supplied catalog independently. It reports missing and unused message values and attributes, plus missing and unexpected parameters. A call can supply parameters with `t("key", args: { name: value })`. Fluent message references count as uses and contribute their required parameters. Findings cause a nonzero exit status.
