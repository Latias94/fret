# First-attempt Fret authoring evaluation

Corpus version 2 targets frozen `@fret(1)`. Its 15 tasks include 11 accepted modules, two typed-action compiler rejections, and two `Secret<T>` compiler rejections. Every task uses a self-contained App module with explicit host inputs. This lets the compiler test the corpus independently of the registry migration.

Each task directory contains a standalone `prompt.md` and a `reference.fret`. The localization task also supplies two Fluent catalogs. The corpus index records entry names, host contracts, source requirements, and expected diagnostic codes. [Corpus index](cases.json)

| Task | Exercise |
| --- | --- |
| [app-delete-dialog](tasks/app-delete-dialog/prompt.md) | Host-owned confirmation and a positional `u64` project ID |
| [app-profile-form](tasks/app-profile-form/prompt.md) | Writable form bindings and a named save payload |
| [game-ability-radial](tasks/game-ability-radial/prompt.md) | Keyed, disabled and selectable radial items |
| [game-cooldown](tasks/game-cooldown/prompt.md) | Cooldown state, guarded progress and a `u64` ability ID |
| [game-shield-hud](tasks/game-shield-hud/prompt.md) | Accessible meter and safe division |
| [i18n-rich-shortcut](tasks/i18n-rich-shortcut/prompt.md) | Localized inline input prompt and seat routing |
| [secret-action-control](tasks/secret-action-control/prompt.md) | Secret control taint on the occurrence of a payload-free action |
| [secret-public-write](tasks/secret-public-write/prompt.md) | A comparison whose result retains Secret taint at a public write |
| [studio-dock-tabs](tasks/studio-dock-tabs/prompt.md) | Split pane, dock tabs and a typed close request |
| [studio-property-inspector](tasks/studio-property-inspector/prompt.md) | Reflected rows, bounded channels and mixed values |
| [theme-status-card](tasks/theme-status-card/prompt.md) | Light and dark palettes with a high-contrast overlay |
| [virtual-asset-list](tasks/virtual-asset-list/prompt.md) | Host `VirtualAdapter<T>`, bounded viewport and stable row keys |
| [wire-action-envelopes](tasks/wire-action-envelopes/prompt.md) | Absent versus explicit null, maximum `u64`, and a named `List<ReplayMarker>` payload |
| [wire-missing-payload](tasks/wire-missing-payload/prompt.md) | Nullable positional action called without an argument |
| [wire-wrong-field](tasks/wire-wrong-field/prompt.md) | Named action called with an obsolete field |

## Validate the checked-in references

Run from the repository root.

```sh
cargo nextest run -p fret-compiler --test ai_eval_references
```

The test matches the 15 IDs in `cases.json` to the task directories and checks that each has a prompt and a canonically formatted reference. It supplies a minimal `fret.toml` through `MemoryPackageFs` for each module and includes both catalogs and locale configuration for the localization task. It compiles each reference with `compile_package` and reports failures by task ID.

- Each accepted reference must compile with zero diagnostics and emit an App `.fretb` that passes `verify_fretb_envelope`.
- Each rejected reference must produce exactly one source-spanned error and emit no `.fretb` or `.fretpak`. The test pins `E501` for both Secret cases and `E205` for both action cases, along with their messages and the exact byte range of each offending expression.

## Collect first attempts

1. Start a fresh agent context per task. Give it `prompt.md` and ask for one complete, self-contained `@fret(1)` module. Supply the two `.ftl` files with the localization task. Keep the references, index, and grader output outside that context.
2. Save the first complete response as `<task-id>.fret` before giving diagnostic feedback. For a prompt-only baseline, capture the response before running a check. For runs with the authoring skill or LSP, record the materials and editor assistance available while drafting.
3. Record the commit, corpus version, model, model settings, and assistance policy. Compare rates within the same corpus version and assistance conditions.

## Scoring contract

The reference test covers formatting, compiler diagnostics, and binary envelopes. First-attempt scoring for corpus v2 also needs source and host-contract checks and the mounted probes described here. The existing `fret-cli` scorer in `zero_shot_ai_eval.rs` awaits that tooling and mount integration before it can score corpus v2. [Implementation plan](../plans/23-fret-v1-cutover.md)

- For an accepted task, check the exported entry, extern names, types and write grants, live write routes, action payloads, and source requirements recorded in `cases.json`. In `nodes`, a `null` property expectation means the property or directive is present with an authored expression. Literal expectations pin spelling or value.
- For a rejected task, match the single expected compiler diagnostic on the intended control-flow, write, or payload expression.
- For localization, check both Fluent signatures at compile time and verify inline reading order and accessible alternatives when mounted. For theming, sample the resolved foreground and background in dark, light, and high contrast.
- For the wire probe, press each button and round-trip its action through the host codec. Compare the expected envelopes, including a payload-free action, an explicit nullable payload, and nested nullable ticks. The string key `$u64` remains distinct from the tagged unsigned tick representation.

Each task earns one point when its applicable gates pass. Divide by all 15 tasks, counting missing or unreadable submissions as zero. Update the prompt, reference, index, and rejection expectations together. Increment the corpus version when tasks or scoring criteria change.
