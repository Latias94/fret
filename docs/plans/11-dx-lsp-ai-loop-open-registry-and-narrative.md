# Plan 11: `.fret` DX, Anti-Muscle-Memory Grammar Polish, `fret-lsp`, Open `fret add`, AI-Native Loop & Sharp Positioning

- **Priority**: P1, before 1.0. Builds on the shared runtime from Plan 10.
- **Status**: In Progress ([execution index](README.md#active-sub-tracks))
- **Owning ADRs**: [ADR-0003](../adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md), [ADR-0013](../adr/0013-modular-layering-skin-agnostic-contracts-and-portable-core.md), [ADR-0016](../adr/0016-cross-boundary-tooling-ai-loop-and-open-registries.md)
- **Crates & Paths**: `crates/fret-data`, `kits/fret-bindgen`, `kits/fret-tooling` (new), `kits/fret-cli`, `kits/fret-lsp` (new), `registries/`, `editors/`, `skills/fret-authoring/SKILL.md`, `docs/ai/AGENTS-snippet.md`, `benches/fret-bench`, `README.md`, `docs/why-fret.md`, `docs/fret-language-spec.md`, `tools/check_boundaries.py`

---

## Goal
Make `.fret` (KDL v2) easy to author and verify for humans and coding agents. Use the same tooling
for game HUDs, 3D/GPU studio panels, and native companion apps on `@fret-ui/app` and optional `fret-cpu`.

---

## 1. Grammar, row templates, and bindgen (`11a`)

- **Grammar.** The starting schema uses `flex-wrap=no-wrap` and `white-space=nowrap` and has no
  authored `aria-hidden`. Settle `flex-wrap=nowrap` and `aria-hidden=#true` projecting
  `SemanticsFlags::HIDDEN`. Check high-frequency enum and property names for avoidable friction.
  Keep one canonical spelling per feature and update the language reference, source and embedded
  registries, and schema-to-runtime effectiveness tests together.
- **Declarative row templates.** Add optional `row-template=<TemplateName>` to `tree_view` so
  the mount can attach authored rows. Resolve imports, slots, and `...rest` through the same
  compiler path for initial mounts and reloads. Validate that `part=content` is a host slot
  inside a vertical scroll viewport, `part=item` is unique, and `on-rename` has a usable
  `part=input` in the row. Exercise an imported row template and a compatible reload with
  multiple presentations.
- **Content-gated bindgen.** Implement `Generated::write_if_changed` and use it in
  `fret bindgen -o` / `--output` (`--out` alias). Prove style, layout, and motion edits leave
  generated Rust bytes and mtime unchanged. Test build-script reruns separately from generated
  writes, since `build.rs` still watches transitive `.fret` inputs. Show that declared `extern`
  and action changes affect the generated output. Keep typed projection and exhaustive
  `ModuleAction` enums scoped by `--entry`. Strictly validate explicitly declared contracts
  through the manifest while documenting which dynamic paths and actions remain host-checked
  (`Actions::decode` returns `None` for unknown IDs).

## 2. Shared CLI, LSP, and MCP tooling core (`11b`)

Use one hostless core for parsing, diagnostics, mechanical fixes, formatting, and schema lookup.
Identify each source by logical URI and source version. Use UTF-8 byte spans internally and
round-trip LSP UTF-16 positions at the adapter boundary. Apply edits only to their matching source
version and reject duplicate or overlapping edits before modifying a source. Commands that write
an output file use `-o` / `--output`, with `--out` as an alias for the same flag.

1. **Did-You-Mean & CSS-Habit Diagnostics**:
   - Emit structured diagnostic codes (e.g., `E001_KDL_BARE_BOOL`, `E012_INVALID_ENUM`, `E021_UNKNOWN_PROP`, `E031_DISALLOWED_CSS_COMBINATOR`) with edit-distance suggestions AND curated CSS/HTML habit hints (`>` / `+` / `~` / `::before`, `true`/`false`/`null` -> `#true`/`#false`/`#null`, `16px` -> `16` or `"16px"`, `#18181b` -> `"#18181b"`, `pointer-events` -> `pointer-filter`, `overflow: hidden` -> `clip-children #true`).
   - Specifically for `E031_DISALLOWED_CSS_COMBINATOR`, emit concrete O(1) rewrite guidance pointing authors and AI to Fret's three canonical cross-level patterns (`provide`/`consume`, `:checked`/`data-*` state projection, or semantic `part` in a `ControlSpec`).
   - **Skin Contract Lints (Zero-Runtime Static Guardrails from `ControlSpec`)**: leverage `ControlSpec`'s authoritative `parts`, `ports`, and `projections` metadata inside `fret check` to catch silent skin wiring mistakes at edit/CI time:
     - `W101_UNSTYLED_CONTROL_STATE` / dead-pseudo lint (e.g., styling `:focus-visible` on `select`'s `part=option` when `SELECT` keeps focus on `part=trigger` and projects `[data-active="true"]` onto active options, with an exact `fix:` hint).
     - `W102_ACTION_WITHOUT_PART` (e.g., binding `on-rename` on `tree_view` whose row template omits `part=input`, or `on-close` on `tabs` omitting `part=close`).
     - `W103_CONTROL_PART_AFFORDANCE` flags an actual missing affordance, such as a part that cannot support its required editing behavior. `DragNumber` installs text editing on plain `text`, so a working `part=input` need not use `text_input`.
   - Mount an independent composed skin fixture using `import`, typed `param`, `slot`, and
     `provide`/`consume` with real controllers. Assert focus ownership, emitted actions,
     write targets, and AccessKit names and relations after composition. Include a kit-supplied
     table or grid controller so the test covers the effect of host attachment.
2. **AI-Optimized Machine Output (`--format=compact` & `--format=json`)**:
   - `--format=compact` prints one token-lean, zero-ANSI line per issue:
     `path:line:col [CODE] message | fix: <exact suggestion>`
   - `--format=json` prints severity, diagnostic code, logical URI, source version, byte spans,
     and machine-applicable `edits: [{ start, end, replacement }]`.
3. **100% Unambiguous Safe Auto-Fix (`fret check --fix`)**:
   - Applies ONLY provably safe, unambiguous mechanical fixes in place (e.g., bare KDL v1 `true`/`false`/`null` -> `#true`/`#false`/`#null`, unquoted hex color literals `#rrggbb` -> `"#rrggbb"`, unambiguous enum typo when edit distance == 1 with a single match) and re-checks cleanly.
4. **Canonical Formatter (`fret fmt`)**:
   - Add a deterministic KDL v2 formatter with `--check` for CI. Round-trip line comments, block
     comments, and slashdash (`/-`) nodes and entries. Assert equivalent parsed meaning and
     unchanged output on a second format.
5. **On-Demand Symbol Lookup (`fret docs <symbol>`)**:
   - Query the live compiler schema for tags, properties, parts, ports, projections, enums,
     expressions, tokens, and registry templates. Include the compiled entry's `extern` contracts
     with value kinds and read/write capability. Use `fret docs <control>` to show the parts,
     projected states, and a minimal skin.

## 3. Offscreen preview and coverage (`11b`)

- `fret preview --check` compiles and mounts an entry with a reproducible fixture (font bytes,
  locale, viewport, DPI, theme, clock, and data). Expose overrides such as `--theme`, `--size`,
  `--scale`, `--rtl`, `--pseudo-l10n`, `--data mock.json`, and `--output preview.png`.
- Report static checks, layout and semantic checks, and pixels separately. Include node keys
  and rects in anomaly reports. Report each result as passed, failed, or limited by coverage.
  List missing host resources or controllers and CPU-skipped draws, including `RenderSlot`,
  custom `MaterialId` draws, and unsupported transforms. A valid static check does not imply
  that host-dependent behavior or pixels were verified.
- Use `fret-cpu` by default and `--backend gpu` for GPU-only content. Check an App form and
  a Studio panel on CPU and a Phantom `RenderSlot` fixture on GPU. Plan 12 owns incremental
  AccessKit consumer replay and cross-platform golden gates.

## 4. Semantic `fret-lsp` (`11c`)
- New focused workspace kit `kits/fret-lsp` (registered in `tools/check_boundaries.py`, depending ONLY on `fret-data`, `fret-bindgen`, `fret-base`, `fret-inspector`, `fret-devtools`, `fret-table`, `fret-grid`, `fret-ui-assets`, and `tower-lsp` — strictly hostless, zero `wgpu`/`winit`/`accesskit`):
  - Real-time diagnostics directly from `fret-data` + `fret check` (with quick-fix `CodeAction`s sharing the exact same edit engine as `fret check --fix`).
  - Context-aware completion for tags, parts, properties, enum values, `$design.tokens`, `$ns::tokens`, imported templates, `param`s, `slot`s, and `state`/`extern` paths.
  - Hover documentation (sharing `fret docs` renderer), Go-to-Definition, Find References, and Rename across imports, templates, styles, tokens, and `state`/`computed` declarations.
  - Document formatting wired to `fret fmt`.
- Use the existing VS Code and Zed editor packages and stdio launch configuration. Verify
  installation and startup in both, diagnostics for an unsaved imported file, cross-namespace
  navigation, and version-aware quick fixes. The language server stays hostless and delegates
  any future side-pane render to the CLI preview.

## 5. Open `fret add` registry distribution (`11b`)

- Specify a vendor-neutral manifest with recipe entry points, URI and checksum metadata,
  versions, licenses, transitive dependencies, and a resolved lock result. Support official
  registries and third-party sources in both source-copy and package-import (`@org/pkg/...`)
  modes. Verify dependency checksums and sandbox policy before publishing an install.
- Install the same third-party recipe both ways and check that both consumers mount it.
  Verify idempotent reruns, preservation of user edits and rollback after a failed install.
  Exercise a local source and add a contract fixture for each remote source enabled at release
  (Git and HTTPS).

## 6. Transactional `fret patch`, agent routing, and local MCP (`11b`)
- **Transactional Sandbox Patch Loop (`fret patch --sandbox` / `--commit`)**:
  - Apply typed JSON `PatchOp` batches to an in-memory draft. Report layout and semantic
    diffs, anomaly checks, and an optional PNG before offering source publication.
  - Scope each write to an explicitly writable workspace file and an unambiguous target
    within that source and template scope. Pin the preview's source baseline, including
    imports that affect target resolution. Reject stale commits and ambiguous targets.
  - Perform localized KDL edits that preserve comments, imports, and unrelated source.
    Re-parse and revalidate the candidate before publishing. For multi-file writes, stage
    and verify all candidates and restore the original files if publication fails.
  - `SetLocalState` edits an authored `state` declaration. Preview mock values use a separate
    data input and never become source edits.
- **Single-Authority Agent Skill (`skills/fret-authoring/SKILL.md`) & Drop-In `AGENTS.md` Snippet**:
  - Maintain ONE canonical, CI-pinned Agent Skill at `skills/fret-authoring/SKILL.md` (`< 300` lines, natively discovered by Claude Code, Codex CLI, Cursor, and Gemini CLI — zero passive standalone `llms.txt` duplication), paired with a tiny (~20-line) drop-in `docs/ai/AGENTS-snippet.md` for downstream repositories to route agents to `SKILL.md` + CLI tools.
  - Include a KDL v2 pitfall card, canonical syntax and O(1) cross-level styling patterns.
    Keep runnable Game HUD, Studio Inspector, and App Settings snippets in `skills/fret-authoring/SKILL.md`.
  - **Zero-Drift CI Enforcement**: automated tests in `kits/fret-cli/tests/` extract and run `fret check --deny-warnings` + `fret preview --check` on EVERY fenced `.fret` template in `skills/fret-authoring/SKILL.md`, and verify its embedded enum/property reference matches `fret check --schema-json` (CI fails immediately if compiler and `SKILL.md` diverge!).
  - From a downstream checkout, follow the routes to the pinned tool and schema version.
    Exercise one modification through preview and commit or rollback.
- **Ultra-Thin, Security-Hardened Local `fret mcp` Bridge**:
  - Expose five local stdio tools (`check`, `docs`, `patch_sandbox`, `preview_check`, `add`)
    over the same core functions. Pin the workspace server-side, enforce scoped file writes
    (including explicit `add` write permission), and record patch operations and rollback
    outcomes.

## 7. Sharp External Positioning (`README.md`, `docs/why-fret.md`) — Done

The README leads with Phantom // Rift and the Studio workbench. App and optional `fret-cpu`
serve native launchers, settings dialogs, and companion tools on the same runtime. The showcase
page owns the timing scope, reproduction commands, and trade-offs in “When to pick something
else.” [Showcases and trade-offs](../why-fret.md)

## 8. Localized controls, standalone starter, and measured baselines (`11b`)

- **Official control localization.** In App [`field.fret`](../../registries/fret-ui-app/components/field.fret),
  localize `NumberField` stepper names with a named `label` argument. In Studio
  [`tree_outliner.fret`](../../registries/fret-ui-studio/components/tree_outliner.fret), localize
  the expand/collapse and rename-editor names. Use package-namespaced messages and English
  fallback. Verify `fret l10n` extracts the strings and that mounted App and Studio controls
  expose updated accessible names after a runtime locale switch, including fallback when a
  message is absent.
- **Standalone Settings starter.** Ship one copy-paste recipe with pinned dependencies, a
  thin host, one `extern` → `UiAction` → host write-back round trip, and one `.fret` asset
  reload without recompiling Rust. Smoke-test from an empty directory outside the Fret checkout.
- **Fret AI-loop A/B.** Run an assertable HUD, Inspector, and Settings edit both as a raw `.fret`
  edit and via `docs → PatchOp → preview`. Pin the model, tasks, inputs, and pass assertions
  across both arms. Report pass rate, tool calls, token use, and wall time per task and arm.
- **CPU versus GPU companion.** Build the same Settings starter with CPU and GPU release
  configurations. Record stripped executable size, cold start to first frame, and idle RSS on
  the same platform and font/assets. Record features, dependency graphs, and asset size so
  CPU presentation is not mistaken for a binary that links no GPU dependencies.
- Record measurements with commit, commands, platform and adapter where applicable, and phase
  boundaries in [benchmark results](../../benches/fret-bench/RESULTS.md). Include reproducible
  receipts for the showcase frame timings. Publish companion size claims only from the baseline.

## Mandatory Acceptance Criteria

- `11a` passes grammar and row-template tests and the bindgen byte, mtime, and contract checks.
- `11b` passes the deterministic CLI, source transaction, coverage, composed skin, registry,
  and runtime localization tests above. CI verifies the under-300-line `skills/fret-authoring/SKILL.md`
  and its routed snippets. The downstream smoke validates the five MCP operations and workspace scope,
  and the standalone starter and both empirical baselines have reproduction receipts.
- `11c` passes in-process LSP tests for diagnostics, quick fixes, completion, hover, navigation,
  references, rename, and formatting, plus the VS Code and Zed launch checks.
- Pass the [shared plan checks](README.md#shared-non-negotiable-invariants-every-plan), plus
  kits, fuzz, wasm32, and packaging smoke.
