# First-attempt Fret authoring evaluation

This corpus measures whether an agent's first complete `@fret(1)` submission meets a task's authoring contract. It contains 15 tasks, including 11 accepted modules, two typed-action compiler rejections, and two Secret privacy rejections at mount. The evaluator runs offline with the checkout's CLI and embedded packages. It takes saved submissions as input and makes no model calls.

[The corpus index](cases.json) pins each entry point and its expected result. Each task directory contains a standalone `prompt.md` and a `reference.fret`. The localization task also supplies two Fluent catalogs.

| Task | Exercise |
| --- | --- |
| [app-delete-dialog](tasks/app-delete-dialog/prompt.md) | Host-owned confirmation and a positional `u64` project ID |
| [app-profile-form](tasks/app-profile-form/prompt.md) | Writable form bindings and a named save payload |
| [game-ability-radial](tasks/game-ability-radial/prompt.md) | Keyed, disabled and selectable radial items |
| [game-cooldown](tasks/game-cooldown/prompt.md) | Cooldown state, guarded progress and a `u64` ability ID |
| [game-shield-hud](tasks/game-shield-hud/prompt.md) | Accessible meter and safe division |
| [i18n-rich-shortcut](tasks/i18n-rich-shortcut/prompt.md) | Localized inline input prompt and seat routing |
| [secret-action-control](tasks/secret-action-control/prompt.md) | Secret control taint on the occurrence of a payload-free action |
| [secret-public-write](tasks/secret-public-write/prompt.md) | Secret data taint through a derived Boolean into public state |
| [studio-dock-tabs](tasks/studio-dock-tabs/prompt.md) | Split pane, dock tabs and a typed close request |
| [studio-property-inspector](tasks/studio-property-inspector/prompt.md) | Reflected rows, bounded channels and mixed values |
| [theme-status-card](tasks/theme-status-card/prompt.md) | Light and dark palettes with a high-contrast overlay |
| [virtual-asset-list](tasks/virtual-asset-list/prompt.md) | Paired adapter directives, bounded overscan and stable row keys |
| [wire-action-envelopes](tasks/wire-action-envelopes/prompt.md) | Absent, explicit null, maximum `u64` and named `Map<u64?>` payloads |
| [wire-missing-payload](tasks/wire-missing-payload/prompt.md) | Nullable positional action called without an argument |
| [wire-wrong-field](tasks/wire-wrong-field/prompt.md) | Named action called with an obsolete field |

## Validate the checked-in references

Run from the repository root with the toolchain and locked dependencies already cached.

```sh
cargo nextest run --offline --locked --manifest-path kits/Cargo.toml \
  -p fret-cli --test zero_shot_ai_eval
```

The default test evaluates every `reference.fret` and reports deviations by task ID. Each candidate runs in a fresh directory under Cargo's integration-test output directory. Set `FRET_EVAL_TMP_DIR` to an existing task scratch directory to choose a different location. The runner removes its temporary directories on exit.

## Collect and score first attempts

1. Start a fresh agent context per task. Give it `prompt.md` and the common instruction, “Return one complete `@fret(1)` file. You may import the embedded Fret packages.” Supply the two `.ftl` files with the localization task as fixed inputs. Keep the references, [corpus index](cases.json), and grader output outside that context.
2. For a prompt-only baseline, capture the first complete response before running a check or presenting any diagnostic. For comparisons with the Fret authoring skill or LSP, record which materials or editor assistance the agent could use while drafting. Freeze each first complete file before giving feedback on that file. Record the commit, corpus version, model, model settings, and assistance policy for each run.
3. Save the first response as `<task-id>.fret` in your submissions directory, with only the Fret source. Score the frozen files by pointing the environment variable at that directory.

```sh
FRET_EVAL_CANDIDATES_DIR="$submissions" \
  cargo nextest run --offline --locked --manifest-path kits/Cargo.toml \
  -p fret-cli --test zero_shot_ai_eval --run-ignored only --no-capture
```

The scorer prints one `FRET_EVAL_SCORE` line with JSON containing the corpus version, `passed`, `total`, `pass_rate` as a fraction, and each task's result and failure reason. The denominator is all 15 tasks. A missing or unreadable submission earns zero for that task. The scoring command exits successfully once it produces a report, regardless of the measured rate. Compare rates within the same corpus version and reported assistance conditions.

## What earns a pass

- Static acceptance requires exit 0 and an empty diagnostic list from `fret check --deny-warnings`. The CLI schema must expose the exact extern names, types, and write grants and action IDs in the index. The linked module must have actual write routes for those writable externs. `fret-bindgen` must generate the selected entry and match every action's payload shape and types. Authored node gates check the requested control, directive, or property in the reachable entry and its local themes.
- A typed-action rejection requires exit 1 and the single expected `fret check` diagnostic, matched by code, severity, URI, and message. `fret bindgen` must also reject the payload and emit no bindings. A Secret case must pass the static and manifest gates, then produce the single expected privacy diagnostic from a failed mount in `fret preview --check --backend cpu`.
- The wire task mounts headlessly, triggers each keyed button, and requires one emitted action per click. It compares exact envelope values after schema-guided encoding and verifies decoding back to the same envelope. The host seed includes a maximum `u64`, a null map value, and an ordinary map key named `$u64`.
- The localization task runs `fret l10n` against both pinned catalogs. The theme task runs `fret tokens check` and requires passing foreground/background pairs in dark, light, and high contrast.

Each task earns one point when all of its gates pass. The score measures checked source and host-facing contracts, with the explicit runtime probes above. Visual polish and full interaction coverage are outside this metric. For example, the virtual task checks the authored viewport, loop and payload contract without allocating a host catalog.

When changing the benchmark, update the prompt, reference and expected gates together. Increment `version` in the corpus index for a change to the task set or scoring criteria and record the new version with subsequent runs.
