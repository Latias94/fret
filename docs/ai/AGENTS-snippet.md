## Fret authoring

For changes to `.fret` templates, themes, bindings, or control skins, load
`fret-authoring` before editing. Read `.agents/skills/fret-authoring/SKILL.md` from
the project's pinned Fret checkout, or install that version as an agent skill.
Keep the skill and the `fret` CLI on the same Fret revision as the project.

Use `fret docs <symbol>` to look up properties and control contracts.
Use `fret check <file.fret> --schema-json` for the live schema.
Add `--builtin` for official registry imports.

Validate edits from the project workspace.

```sh
fret check <file.fret> --deny-warnings
fret preview <file.fret> --check --backend cpu
```

Follow the skill's sandbox and publication steps for typed patches. When using
MCP, launch `fret mcp --workspace .` with the same pinned CLI.
