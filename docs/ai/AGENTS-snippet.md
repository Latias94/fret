## Fret authoring

Load `.agents/skills/fret-authoring/SKILL.md` from the project's pinned Fret
checkout before editing source, skins, themes, or manifests. Use the CLI built
for that revision. Check the control contract with `fret docs <symbol>` and the
pinned schema with `fret check <file.fret> --schema-json`.

- Start each module with `@fret(1)` and place it under an exact lowercase
  `fret.toml`. Use the manifest's dependency names and `[exports]` paths. Add
  `--builtin` when resolving official `@fret_ui/*` packages with the v1 CLI.
- Use `row`, `col`, `flow`, `grid`, `stack`, and `frame` with one `w`/`h` size
  slot per axis. Bound scroll viewports and keep eager loops keyed by stable
  identity. A `@virtual` adapter supplies its own keys.
- Use typed `tokens` and `theme ... for` with lexical `@theme`. Style headless
  controls with pure-static `skin` and single-node `when` predicates. Declare
  public skinning endpoints as `as export part name: Skin<...>` and keep
  controller ownership of focus, semantics, and writes.
- Connect `inout!` ports with `<=>` and forward optional channels with `<=>?`.
  Mark sensitive fields `Secret<T>`. Keep public effects driven by public
  inputs and give secret text extrinsic width, constant height, and clipping
  on both axes.

With the v1 CLI, run these from the project workspace. Add `--builtin` to
checks and previews that need official registry imports.

```sh
fret fmt path/to/module.fret --check
fret check path/to/module.fret --deny-warnings
fret preview path/to/module.fret --check --backend cpu
```

In the Fret source checkout, `cargo nextest run -p fret-compiler --test skill_examples --test ai_eval_references`
checks frozen examples through the compiler and loader APIs. In that checkout,
`docs/plans/23-fret-v1-cutover.md` tracks CLI and runtime integration.

For typed patches, follow the edit and publication contract in the Fret
checkout's `docs/adr/0024-validated-tooling.md`. If using MCP, launch
`fret mcp --workspace .` with the same pinned CLI.
