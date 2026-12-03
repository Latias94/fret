---
name: fret-authoring
description: Author and validate `.fret` UI, theme, and binding edits with Fret's live schema, sandbox patches, and offscreen checks.
---

# Fret authoring

Use the `fret` binary from the same Fret revision as the project. Run these commands in the
project workspace. Pass `--builtin` to `check`, `docs`, and `preview` when resolving embedded
App, Studio, or icon imports.

## Verify an edit

1. Look up the control with `fret docs select --builtin` for its parts, ports, state projections,
   and a minimal skin. For a host-backed entry, use `fret docs extern --entry settings.fret
   --builtin` to see its path contracts. Use `fret check settings.fret --builtin --schema-json`
   for the full schema.
2. Run `fret check settings.fret --builtin --deny-warnings --format=compact --fix` to apply safe
   mechanical fixes. Use `--format=json` for diagnostics with byte spans, source versions, and
   edits. Run `fret fmt settings.fret` to format or add `--check` in CI.
3. Run `fret preview settings.fret --builtin --check --backend cpu --format json`. Fix the
   reported `issues`, using their node keys and rectangles to locate failures. Inspect `phases`
   and `coverage` for limited checks. Use `--data mock.json` to supply host paths. For GPU draws,
   build with the CLI's `gpu` feature and use `--backend gpu`. Verify host-owned interaction and
   resources in the host when preview marks them as limited.

## Sandbox and publish a patch

Save the Game HUD block below as `hud.fret` and the following batch as `ops.json`. This `PatchOp`
changes the authored default for `selected`. Its `UiValue` is an externally tagged `{"Bool":true}`.
Preview fixture values supplied with `--data` are transient host data.

```json
[{"SetLocalState":{"path":"selected","value":{"Bool":true}}}]
```

```sh
fret patch hud.fret --ops ops.json --sandbox --format json
```

Inspect `diff.layout`, `diff.semantics`, and `preview` before publishing. The HUD should show
`Boost armed` in the candidate. Copy the JSON `baseline` string into `baseline` and commit the
same ops, listing each allowed source file with `--writable`.

```sh
fret patch hud.fret --ops ops.json --commit --baseline "$baseline" --writable hud.fret
```

Rerun the sandbox if any source in the baseline changed. To discard a CLI sandbox, end the loop
before committing. After publication, rerun `check --deny-warnings` and `preview --check`.

## Local MCP

Start `fret mcp --workspace .` and send newline-delimited JSON-RPC over stdio. The five tools are
`check`, `docs`, `patch_sandbox`, `preview_check`, and `add`. Enable installation with `--allow-add`
only for a workspace where recipe writes are intended. Use `tools/list` for argument schemas.

```jsonl
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"fret-authoring","version":"1"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"docs","arguments":{"symbol":"tree_view"}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"check","arguments":{"path":"hud.fret","deny_warnings":true}}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"patch_sandbox","arguments":{"entry":"hud.fret","ops":[{"SetLocalState":{"path":"selected","value":{"Bool":true}}}]}}}
{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"preview_check","arguments":{"entry":"hud.fret"}}}
{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"patch_sandbox","arguments":{"entry":"hud.fret","rollback":true}}}
{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"preview_check","arguments":{"entry":"hud.fret"}}}
```

Read `result.structuredContent` for machine results. `patch_sandbox` returns the candidate checks
and the `baseline` token. The first `preview_check` reads the current draft and shows `Boost armed`.
The second shows `Arm boost` after rollback. To publish the approved batch, use the CLI with the
same baseline and explicit writable scope.

## KDL v2 syntax

- Write `#true`, `#false`, and `#null` for literals. Quote hex colors as `"#18181b"`. Reference
  tokens as bare `$surface.raised` or `$studio::surface.panel`.
- Use bare `16` for logical pixels, quoted `"50%"` or `(pct)50` for lengths with units, and
  `"180ms"` or `(ms)180` for durations. Use `//`, `/* ... */`, or `/-` for comments.
- Use `flex-wrap nowrap`, `white-space nowrap`, and `align-items baseline`. Set `aria-hidden #true`
  in a style or `aria-hidden=#true` inline to hide a subtree from paint, input, focus, and
  accessibility while retaining its layout. Use `clip-children=#true` for clipping and
  `pointer-filter` for hit testing.
- For a declarative `tree_view`, set `row-template=MyRow` and put a `host_slot part=content` inside
  a vertical `scroll_view`. Declare `state row_key: string = ""` and `state label: string = ""`
  in the row and provide exactly one `part=item`. Add a usable `part=input` for `on-rename`.
  Export imported rows and qualify their names, as in `row-template=studio::MyRow`. Supply the
  model through `BaseRuntime::set_tree_view_rows`.
- Preserve explicit `id`s, `for` keys, tags, and write bindings across compatible reloads. Use
  logical edges for RTL and `labelled-by` or `described-by` for accessible relationships.

## Cross-level styling

Each selector tests one node. These three patterns keep that match O(1) in tree size and depth.

1. **Lexical context.** In the composing template, use `provide "panel.tone" "{tone}"`. In the
   child template, use `consume "panel.tone" as=tone` and bind the child's `color="{tone}"`.
2. **State projections.** Style the part that owns the state. Use `.power:checked` on a toggle's
   `part=trigger` or `.option[data-active='true']` on a select's `part=option`. Bind authored
   `data-*` attributes on the target node for feature-specific state.
3. **Semantic parts.** Look up the control's `ControlSpec` with `fret docs <control>`. For a
   slider, put `part=thumb class=gain-thumb` on the thumb node and target
   `.gain-thumb::part(thumb)`. Keep the part name when changing its skin or position.

For the full grammar, see the [language reference](../../docs/fret-language-spec.md).
For a Rust controller behind a custom skin, see the [custom control cookbook](../../docs/custom-controls-cookbook.md).

## Feature contracts

Give each feature its own entry document and generated Rust module. Declare typed host paths
such as `extern "settings.profile" string` and namespaced actions such as `action "settings.save"`
in that feature. Use `state` for UI-local defaults. The host owns the domain model, applies
accepted `UiAction::SetPath` edits, and projects canonical values back through `DataStore`.

```sh
mkdir -p src/generated
fret bindgen settings.fret --entry Settings --module settings_ui --builtin -o src/generated/settings.rs
```

Alias that module's generated `Action` as `ModuleAction` in the feature handler. Decode triggers
with `bindings.decode_action(&event)` and match every `ModuleAction` variant. Route `None` through
the host's dynamic action policy. Keep hover, edit drafts, and popups in the controls. Regenerate
when the boundary contract changes. Formatting, layout, and paint-only edits that yield the same
generated bytes preserve the Rust file's mtime. [Bindgen guide](../../kits/fret-bindgen/README.md)

## Schema quick reference

`fret check <file.fret> --schema-json` reports schema version `1`.

| Scope | Property | Kind | Enum values |
| --- | --- | --- | --- |
| general | `flex-wrap` | `enum` | `wrap`, `nowrap`, `wrap-reverse` |
| general | `align-items` | `enum` | `start`, `center`, `end`, `stretch`, `baseline` |
| general | `white-space` | `enum` | `normal`, `nowrap`, `pre`, `pre-wrap`, `pre-line` |
| general | `aria-hidden` | `bool` | — |
| general | `clip-children` | `bool` | — |
| general | `pointer-filter` | `enum` | `pass`, `stop`, `stop-scroll`, `ignore-self`, `ignore-tree` |
| `tree_view` | `row-template` | `text` | — |

## Standalone examples

Save each block as its own file. Use that filename in the check and CPU preview commands above.

### Game HUD (`hud.fret`)

```fret
tokens {
    hud.panel "#162535"
    hud.ink "#f0f7ff"
    hud.muted "#acbdd1"
    hud.accent "#63e6bd"
}

state selected #false // Default for a fresh HUD mount.

style ".boost" { bg "#284862"; color $hud.ink; }
style ".boost[data-armed='true']" { bg "#18564b"; }

template GameHud {
    box id=hud width=228 padding=12 gap=8 flex-direction=column bg=$hud.panel pointer-filter=ignore-self {
        box align-items=baseline flex-wrap=nowrap gap=8 {
            text "Shield" font-size=16 color=$hud.ink white-space=nowrap
            text "80 / 100" font-size=12 color=$hud.muted
        }
        box id=shield-meter height=6 bg="#31485e" {
            box width="80%" height=6 bg=$hud.accent
        }
        button "{selected ? 'Boost armed' : 'Arm boost'}" id=boost class=boost height=28 data-armed="{selected ? 'true' : 'false'}" {
            on click { set selected "{!selected}"; }
        }
    }
}
```

### Studio Inspector Panel (`inspector.fret`)

```fret
import "@fret-ui/studio/index.fret" as=studio

theme dark color-scheme=dark {
    import "@fret-ui/studio/themes/dark.fret" as=studio
}

state roughness: float = 0.45

template Inspector {
    box id=inspector width=352 padding=12 flex-direction=column bg=$studio::surface.frame {
        use studio::InspectorSection id=material label="Material" {
            box id=roughness-row padding=8 gap=12 align-items=center {
                text "Roughness" color=$studio::text.secondary
                use studio::ScrubNumber id=roughness target="{roughness}" width=160 \
                    accessible_name="Roughness" label="" min=0 max=1 step=0.01 feedback=#false
            }
        }
    }
}
```

### App Settings Form (`settings.fret`)

```fret
import "@fret-ui/app/components/field.fret" as=app
import "@fret-ui/app/components/form.fret" as=app
import "@fret-ui/app/components/switch.fret" as=app

theme dark color-scheme=dark {
    import "@fret-ui/app/themes/dark.fret" as=app
}

state profile_name "Ada"
state autosave #true
action "settings.save"

template Settings {
    box id=panel width=352 padding=16 bg=$app::surface.base {
        use app::Form id=settings width="100%" label="Settings" on_submit="settings.save" submit_label="Save settings" {
            use app::Input id=profile label="Profile name" description="Shown in the app header" \
                bind:value="{profile_name}"
            use app::Switch id=autosave label="Auto-save" checked="{autosave}"
        }
    }
}
```
