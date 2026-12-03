# Plan 11: `.fret` DX, Anti-Muscle-Memory Grammar Polish, `fret-lsp`, Open `fret add`, AI-Native Loop & Sharp Positioning

- **Priority**: P1 (Follows Plan 10 so grammar, schema, LSP, and AI artifacts target the clean single-runtime post-`fret-widgets` architecture)
- **Status**: Ready
- **Owning ADRs**: [ADR-0003](../adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md), [ADR-0013](../adr/0013-modular-layering-skin-agnostic-contracts-and-portable-core.md)
- **Crates & Paths**: `crates/fret-data`, `kits/fret-cli`, `kits/fret-lsp` (new), `editors/` (VS Code / Zed grammars & extension config), `llms.txt`, `README.md`, `docs/why-fret.md`, `docs/fret-language-spec.md`, `tools/check_boundaries.py`

---

## Goal
Turn `.fret` (KDL v2) from a custom-DSL adoption tax into an ergonomic advantage for both human engineers and AI coding agents — while sharpening Fret's public narrative around its strongest differentiators: **Pure-Rust, hostless Game HUD & 3D/GPU Studio UI engine** (with `@fret-ui/app` + optional `fret-cpu` delivering same-engine native launchers, settings dialogs, and lightweight companion tools).

---

## 1. Pre-1.0 Anti-Muscle-Memory Naming Audit (`crates/fret-data`, `registries/`)
Before freezing the `.fret` grammar, audit high-frequency CSS/UI enum spellings that repeatedly trip both humans and LLMs:
- **Standardize industry-DNA spellings cleanly** (decide one canonical spelling per property, zero dual-generation bloat):
  - `flex-wrap`: evaluate & standardize `nowrap` (matching CSS/Taffy/Tailwind muscle memory across every web & UI developer; also align `white-space: nowrap` / `pre-wrap` / `pre-line`).
  - `aria-hidden`: decide whether declarative `aria-hidden=#true` should be a first-class boolean semantic property projecting `SemanticsFlags::HIDDEN` on any element (eliminating the surprise seen in `workbench_outliner.fret`), rather than forcing Rust-side workarounds.
  - Audit all other enum values and property names in `crates/fret-data/src/schema.rs` (`align-items`, `justify-content`, `overflow-wrap`, `word-break`, `text-overflow`, `pointer-filter`, `cursor`, `role`) for unnecessary spelling friction.
- Update `docs/fret-language-spec.md`, `registries/`, and `kits/fret-ui-assets/assets/` in lockstep with reverse schema-effectiveness tests.

## 2. World-Class `fret check` Diagnostics, `--format=compact`, Safe `--fix`, `fret fmt` & Zero-Rebuild `fret-bindgen` (`kits/fret-cli`, `kits/fret-bindgen`)
1. **Did-You-Mean & CSS-Habit Diagnostics**:
   - Emit structured diagnostic codes (e.g., `E001_KDL_BARE_BOOL`, `E012_INVALID_ENUM`, `E021_UNKNOWN_PROP`, `E031_DISALLOWED_CSS_COMBINATOR`) with edit-distance suggestions AND curated CSS/HTML habit hints (`>` / `+` / `~` / `::before`, `true`/`false`/`null` -> `#true`/`#false`/`#null`, `16px` -> `16` or `"16px"`, `#18181b` -> `"#18181b"`, `pointer-events` -> `pointer-filter`, `overflow: hidden` -> `clip-children #true`).
   - Specifically for `E031_DISALLOWED_CSS_COMBINATOR`, emit concrete O(1) rewrite guidance pointing authors and AI to Fret's three canonical cross-level patterns (`provide`/`consume`, `:checked`/`data-*` state projection, or semantic `part` in a `ControlSpec`).
   - **Skin Contract Lints (Zero-Runtime Static Guardrails from `ControlSpec`)**: leverage `ControlSpec`'s authoritative `parts`, `ports`, and `projections` metadata inside `fret check` to catch silent skin wiring mistakes at edit/CI time:
     - `W101_UNSTYLED_CONTROL_STATE` / dead-pseudo lint (e.g., styling `:focus-visible` on `select`'s `part=option` when `SELECT` keeps focus on `part=trigger` and projects `[data-active="true"]` onto active options, with an exact `fix:` hint).
     - `W102_ACTION_WITHOUT_PART` (e.g., binding `on-rename` on `tree_view` whose row template omits `part=input`, or `on-close` on `tabs` omitting `part=close`).
     - `W103_CONTROL_PART_AFFORDANCE` (e.g., `drag_number` `part=input` authored as plain `text` instead of `text_input` when styling `:indeterminate` without a `placeholder`).
   - **Declarative `tree_view` Row Template Ergonomics**: support optional declarative `row-template=<TemplateName>` directly on `tree_view` (reducing mandatory Rust `set_tree_view_skin` boilerplate so multi-surface mounts like Dual views cannot silently render blank outliners).
2. **AI-Optimized Machine Output (`--format=compact` & `--format=json`)**:
   - `--format=compact` prints one token-lean, zero-ANSI line per issue:
     `path:line:col [CODE] message | fix: <exact suggestion>`
   - `--format=json` prints structured diagnostics with byte spans, severity, code, and machine-applicable `edits: [{ start, end, replacement }]`.
3. **100% Unambiguous Safe Auto-Fix (`fret check --fix`)**:
   - Applies ONLY provably safe, unambiguous mechanical fixes in place (e.g., bare KDL v1 `true`/`false`/`null` -> `#true`/`#false`/`#null`, unquoted hex color literals `#rrggbb` -> `"#rrggbb"`, unambiguous enum typo when edit distance == 1 with a single match) and re-checks cleanly.
4. **Canonical Formatter (`fret fmt`)**:
   - Deterministic, comment-preserving KDL v2 formatter for `.fret` files (`--check` mode for CI), eliminating style churn in human and AI edits.
5. **On-Demand Symbol Lookup (`fret docs <symbol>`)**:
   - Queries the live compiler schema (`PropSpec`, `CustomTagSpec`, parts, ports, projections, enum values, built-in expressions, and standard tokens) and prints compact, machine-friendly definitions for any tag, property, expression op, or registry template.
6. **Zero-Rebuild `fret-bindgen` (`write_if_changed` & Modular `ModuleAction` Discipline)**:
   - Add content-identical skip-write (`Generated::write_if_changed(path) -> io::Result<bool>`) in `kits/fret-bindgen` and use it in `fret bindgen --out` so style/layout/animation-only `.fret` edits NEVER touch the generated `.rs` `mtime` or trigger spurious `cargo` rebuilds (preserving 0ms hot-reload!).
   - Extend `fret-bindgen` beyond `PathKey<T>` + exhaustive `pub enum Action` (`Actions::decode` — intentionally WITHOUT `#[non_exhaustive]` on project-local generated enums so Rust `match` catches added/removed `.fret` actions at compile time!) with a zero-overhead typed single-source-of-truth projection helper and a `build.rs` + CLI sync recipe.
   - Codify **modular per-feature `ModuleAction` discipline** in `fret-bindgen` docs and `llms.txt`: generate scoped action enums per `.fret` feature module via `--entry` and keep low-level interaction noise (hover, popup open state, edit drafts) inside `fret-base` instead of flooding a giant flat host enum.

## 3. Dual-Track Offscreen Verification (`fret preview --check`) (`kits/fret-cli`, `fret-cpu`, `fret-test`)
- Single CLI command compiling & mounting any `.fret` entry (with optional `--theme light|dark|high-contrast`, `--size WxH`, `--scale 2`, `--rtl`, `--pseudo-l10n`, `--data mock.json`, `--backend cpu|gpu`, `--out preview.png`):
  1. **Structured Text Report (Microscopic Precision)**: runs `fret check`, `FretTester::check_layout_anomalies()` (zero-size visible nodes, text truncation/overflow, clipping outside bounds), and `check_a11y_invariants()` (missing names, broken focusables, role/property violations), returning compact pass/fail lines with exact node keys and rects.
  2. **Deterministic Offscreen PNG (Macroscopic Visual Inspection)**: renders via pure-Rust `fret-cpu` by default (zero GPU requirement, works in headless CI, Linux containers, and remote sandboxes!) or Metal/wgpu when `--backend gpu` is requested.

## 4. Semantic `fret-lsp` & Editor Highlighting (`kits/fret-lsp`, `editors/`)
- New focused workspace kit `kits/fret-lsp` (registered in `tools/check_boundaries.py`, depending ONLY on `fret-data`, `fret-bindgen`, `fret-base`, `fret-inspector`, `fret-devtools`, `fret-table`, `fret-grid`, `fret-ui-assets`, and `tower-lsp` — strictly hostless, zero `wgpu`/`winit`/`accesskit`):
  - Real-time diagnostics directly from `fret-data` + `fret check` (with quick-fix `CodeAction`s sharing the exact same edit engine as `fret check --fix`).
  - Context-aware completion for tags, parts, properties, enum values, `$design.tokens`, `$ns::tokens`, imported templates, `param`s, `slot`s, and `state`/`extern` paths.
  - Hover documentation (sharing `fret docs` renderer), Go-to-Definition, Find References, and Rename across imports, templates, styles, tokens, and `state`/`computed` declarations.
  - Document formatting wired to `fret fmt`.
- Minimal editor packages in `editors/` (TextMate grammar + Tree-sitter/Zed language config for `.fret` KDL v2 highlighting and `fret-lsp` activation).

## 5. Open-Ecosystem `fret add` Registry Distribution (`kits/fret-cli`)
- Design an open, vendor-neutral registry manifest schema (`fret-registry.json` / `registry.kdl`) so `fret add` works identically with:
  - Built-in official registries (`@fret-ui/app`, `@fret-ui/studio`, `@fret-ui/icons`, future `@fret-ui/hud`), AND
  - Any third-party community or private registry (local path, Git repository, or HTTPS manifest URL) with explicit source-copy mode (shadcn-style direct ownership) or package-import mode (`@org/pkg/...`) plus transitive dependency resolution and checksum/sandbox verification.

## 6. Transactional `fret patch --sandbox`, CI-Pinned `llms.txt`, `SKILL.md`/`AGENTS.md` Kit & Ultra-Thin Local `fret mcp`
- **Transactional Sandbox Patch Loop (`fret patch --sandbox` / `--commit`)**:
  - Overcomes the empirical low-resource DSL blind-generation cliff (`DSL-Bench` ~11.6% semantic pass rate on raw low-resource DSLs) by exposing Fret's existing sandboxed `PatchOp` engine as a deterministic CLI pipeline: accept typed JSON `PatchOp`s, apply them transactionally to an in-memory `.fret` blueprint, emit the layout-geometry + semantic-tree JSON diff plus anomaly/a11y checks (and optional `fret-cpu` PNG), and on `--commit` deterministically serialize back to canonical formatted KDL v2 (or roll back atomically on failure).
- **Explicit Agent Routing (`SKILL.md` + `AGENTS.md` Templates) & CI-Pinned `llms.txt`**:
  - Ship repo-root `llms.txt` (`< 300` lines) paired with drop-in **`SKILL.md` & `AGENTS.md` routing templates** (`docs/ai/fret-skill.md`, `docs/ai/AGENTS-snippet.md`) for Claude Code, Codex CLI, Cursor, and Gemini CLI so agents explicitly route to `llms.txt` + CLI tools rather than letting `llms.txt` sit unread.
  - Include a high-density KDL v2 & Fret pitfall card + exact canonical syntax + O(1) cross-level styling patterns + 3 minimal runnable starter templates (Game HUD, Studio Inspector Panel, App Settings Form).
  - **Zero-Drift CI Enforcement**: automated tests in `kits/fret-cli/tests/` extract and run `fret check --deny-warnings` + `fret preview --check` on EVERY fenced `.fret` template in `llms.txt`, and verify the embedded enum/property reference matches `fret check --schema-json` (CI fails immediately if compiler and `llms.txt` diverge!).
- **Ultra-Thin, Security-Hardened Local `fret mcp` Bridge**:
  - Keep local high-frequency agent inner loops on **CLI + progressive-disclosure `SKILL.md`** (fast, low-token), and expose an ultra-thin stdio/local (`127.0.0.1`) `fret mcp` server with strictly **5 core primitives** (`check`, `docs`, `patch_sandbox`, `preview_check`, `add`) sharing the exact same internal functions — enforcing a strict canonical workspace path allowlist (blocking path traversal / arbitrary file writes) and an atomic rollback stack.

## 7. Sharp External Positioning (`README.md`, `docs/why-fret.md`) — Done
- Lead with Fret's sharpest uncontested wedge: **Pure-Rust, hostless Game HUD & 3D/GPU Studio UI engine** (showcasing `Phantom // Rift` 11–19 µs 0-alloc 3D-interleaved HUD and `@fret-ui/studio` + `editor` 4.3 ms p95 120Hz workbench with live `fret-dock`/`fret-inspector`/`fret-canvas`).
- Position `@fret-ui/app` + optional `fret-cpu` clearly as **same-engine modern native UI for launchers, settings dialogs, and lightweight 25 MB companion tools** — zero second framework needed.
- Include an explicit, honest **"When to pick something else"** section in `docs/why-fret.md` (ad-hoc debug panels -> `egui`; web-ecosystem SaaS apps -> existing web/desktop stacks; pure-Rust single-language refactoring -> pure-Rust code-driven UI) so engine teams immediately see Fret's exact sweet spot and trade-offs.

## Mandatory Acceptance Criteria
- `fret check --format=compact`, `fret check --fix`, `fret fmt --check`, `fret docs <symbol>`, `fret patch --sandbox` (with `--commit` and rollback), and `fret preview --check --backend cpu` all have deterministic integration tests in `kits/fret-cli/tests/`.
- `fret mcp` enforces strict workspace root allowlisting (rejecting path traversal) and exposes strictly the 5 thin core primitives with zero duplicated logic.
- `fret-bindgen` `write_if_changed` + `fret bindgen --out` have a deterministic test proving style/layout-only `.fret` edits do not rewrite the output `.rs` file or touch its `mtime`.
- `llms.txt` is `< 300` lines (including the canonical O(1) cross-level styling patterns), paired with `docs/ai/fret-skill.md`, and CI verifies all its embedded `.fret` snippets + schema tables pass zero-warning checks and anomaly-free offscreen preview.
- `fret-lsp` has deterministic in-process LSP protocol tests (diagnostics, quick-fix code actions, completion, hover, go-to-definition, references, rename, formatting) and passes `tools/check_boundaries.py`.
- `fret add` supports both built-in `@fret-ui/*` and an external local/custom test registry manifest with transitive dependencies.
- All 4 mandatory workspace checks + `kits` + `fuzz` + `wasm32` + packaging smoke pass 100%.
