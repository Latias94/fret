# Plan 21: Component Extension Cookbook, Debug DX & Zero-Drift Doc Hygiene

- **Priority**: P2 (bounded parallel tracks alongside Plans 15–20; ongoing App/Studio/Game visual & UX audits continue in the standing [Component Craft Standards](../component-craft-standards.md) ledger rather than an open-ended plan)
- **Status**: Planned ([execution index](README.md#plan-index-by-priority))
- **Owning ADRs**: [ADR-0002](../adr/0002-capability-placement.md), [ADR-0012](../adr/0012-skin-agnostic-controls.md), [ADR-0024](../adr/0024-validated-tooling.md), [ADR-0025](../adr/0025-source-registries.md)
- **Crates & Paths**: `docs/custom-controls-cookbook.md`, `docs/component-craft-standards.md`, `crates/fret-devtools`, `kits/fret-cli`, `kits/fret-lsp`, `tools/`, `.github/workflows/`

---

## Goal

Give external teams a clear, example-backed path to build custom brand skins and domain widgets on top of Fret's primitives, sharpen day-to-day debugging/diagnostic ergonomics, and enforce a **zero-bloat, zero-drift documentation system** where examples are compiled and prose stays short.

---

## 1. Parallel Tracks

### Track `21a` — 3-Tier Component Extension Cookbook & Brand Token Customization
Extend [docs/custom-controls-cookbook.md](../custom-controls-cookbook.md) (staying concise and pointing directly to CI-compiled test/example files rather than hand-maintained prose) across the three progressive extension tiers external teams actually use:
1. **Tier 1 (Zero Rust — Pure `.fret` Composition & Theme Overrides)**: Customizing `@fret-ui/app` or `@fret-ui/studio` via `@tokens`, `forward root`, `export @part`, and slots without forking official skins; add an OKLCH semantic token derivation helper, `fret tokens check` WCAG contrast gate, `fret tokens import --from shadcn <theme.json>` (converting `shadcn/ui` & `tweakcn` `cssVars` JSON incl. OKLCH/HSL/hex into `@fret(1)` `@tokens`/`@theme`), expand existing `fret tokens dtcg-to-fret` / `fret-to-dtcg` with **Figma Variables / Tokens Studio multi-mode expansion** (emitting multiple `theme` blocks from `$extensions`/`modes` with Display-P3/OKLCH color fidelity), and add **`fret icons import <svg-dir> --select ...`** (tree-shaken conversion of 24x24 stroke-centerline SVGs such as Lucide/Tabler into `@fret(1)` `@tokens { export icon.<name>: String = "..." }`, keeping `@fret-ui/icons` lean at ~80–120 curated App/Studio/Game chrome glyphs while game multi-color/illustrated icons use `sprite` + `.atlas`).
2. **Tier 2 (Zero Rust Controller — Headless `fret-base` Primitives + Custom Skin)**: Pairing existing headless primitives (`base_button`, `slider`, `combobox`, `dialog`, `tree_view`, `radial_menu`, `hold_button`) with a custom game or brand skin, backed by a minimal L1 dual-skin test example.
3. **Tier 3 (Custom Rust Controller)**: Keep the existing `CustomTagSpec` + `PaintOverlay` + `MountDelta` + `Begin/Live/Commit/Cancel` Undo recipe (`crates/fret-canvas/tests/custom_control_cookbook.rs`) current and cross-linked from Tiers 1–2.

### Track `21b` — Code-First Fret Workbench, Visual Debug Overlays, Top-20 Diagnostics & Zero-Compile Distribution
- **Code-first companion Workbench (explicitly NOT a drag-and-drop canvas Studio)**: Keep plain-text `.fret` as the single source of truth (`@fret-ui/studio` + `fret-dockspace` dogfooding) and focus on the three real pain points plain text cannot solve alone:
  1. **Zero-host Auto-Mock, Auto-Loopback & Deterministic Chaos Bench**: scan a `.fret` file's `extern`/`action` declarations to auto-generate sliders, enum switchers, and `Consensus` multi-select controls with default **Auto-Loopback** (automatically accepting `write_intent` back into the mock `DataStore` so host-settled controlled widgets stay interactive out of the box), plus one-click chaos toggles (zero-value division test, long Arabic RTL overflow, PS5/Xbox/Keyboard `$(input.glyph-family)` flip, elevated `$(env.hdr-headroom)`, simulated host rejection / N-frame latency, and a copyable deterministic **Chaos Seed** for 100% CI reproduction alongside the live `UiAction`/Undo lease stream).
  2. **Lease-decoupled AST literal surgical writeback, pointer-lock scrubbing & atomic shortcut preemption**: provide visual sliders for `choreography` (`wait-exit`/`overlap`) windows, OKLCH swatches, and 64-byte `@material` uniforms driven by Fret's `Begin / Live / Commit / Cancel` edit lease — `Live` frames update only a zero-alloc in-memory **Literal Override Table** (zero disk writes, zero CST churn, zero external-editor Undo spam), `Commit` emits a single surgical CST literal `ByteRange` `TextEdit` (leaving 99.9% of source bytes and comments untouched rather than reformatting the entire file) + atomic write, `Cancel` discards the override cleanly, and derived expressions (non-literal / non-standalone-token AST nodes) automatically lock into read-only inspect mode. Wire `CursorGrab::Lock` infinite pointer-lock scrubbing (with cursor restore on `Commit`/`Cancel`), enforce **mandatory `Cancel` injection before Undo** whenever `Esc`/`Ctrl+Z` preempts an active `Begin -> Live` drag lease, and allow host reflection bridges (`fret-bindgen` / inspector) to skip `extern` sync for collapsed/inactive inspector sections.
  3. **Observer-isolated `fret-devtools.fretb` F12 overlay & in-canvas visual overlays**: compile the inspector/debugger itself as a drop-in `.fretb` package running inside a strictly isolated **`InspectorSession`** (never sharing the target app's `UiTree`, `DamageRegion`, `0 B` heap telemetry, or `GpuAdmissionLimits` budget — fed a fixed-layout post-Phase-B telemetry snapshot and composited in an unbudgeted overlay sub-pass with top-priority input routing when toggled) exposing `DamageRegion` dirty rects, `BoundsTree` GPU batch breaks, isolated-layer boundaries, `@container` axes, `AlphaHitMask` hit regions, per-node SoA byte budgets, `PatchImpactReport` survivors, `Secret` taint paths, and a non-fatal hot-reload error corner overlay on atomic rollback.
- **Elm/Rust-grade diagnostic polish & Hardware-Cost LSP Inlay Hints (`fret-syntax`, `fret-data`, `fret-lsp`)**: Build incrementally on Fret's existing `fret-syntax` + `fret-tooling` formatter + `fret-lsp` (no rewrite onto `typst-syntax`/`biome_formatter`, zero `rust-analyzer` library dependency): audit the Top-20 beginner and Coding Agent `.fret` mistakes (e.g. trailing `&ref`, concave `clip-path: polygon`, undeclared `extern`, missing `inout` forwarding, quoting mismatches, Taffy zero-size traps such as `%` height inside unbounded `scroll` or long text in horizontal flex missing `min-width: 0`) and pair each with concise `help:` text and an `fret-lsp` quick-fix; add static **Hardware Cost Inlay Hints** (`⚠ triggers offscreen isolation (1/4 mobile budget)` vs `✓ pure fs_simple · tabular-ascii fastpath`), `Secret` taint provenance hover chains, and **`.fret` ⇄ Rust bidirectional Go-to-Definition** via a lightweight `target/.fret-index.json` symbol anchor map emitted by `fret-bindgen`.
- **Minimal scaffolding & prebuilt binaries**: Add `fret init --template <app|studio|hud>` (CI-smoke-tested so templates never bitrot) and prebuilt `fret-cli` / `fret-lsp` GitHub Release archives so VS Code and Zed users get zero-compile IDE setup.

### Track `21c` — Zero-Bloat, Zero-Drift Documentation Hygiene (Anti-Rot Contract)
Prevent documentation from silently drifting or growing unbounded as Fret evolves:
1. **Single Source of Truth (SSOT)**: Every rule has exactly one owner doc (`contracts.md` = runtime invariants/budgets, `fret-language-spec.md` = syntax/semantics, `architecture.md` = topology, `engine-integration.md` = embedding, `custom-controls-cookbook.md` = Tiers 1–3 extension, `component-craft-standards.md` = living App/Studio/Game craft & audit ledger). Other docs link instead of copying.
2. **Edit-in-Place, Never Append-Only**: Rewrite the owning paragraph in place and delete superseded prose when behavior changes; enforce soft line ceilings (`README.md <= 200 lines`, each cookbook/guide `<= 180 lines`).
3. **Defer Broad Tutorials Until Post-Plan-19 API Freeze**: Pre-freeze, maintain only canonical specs + compiled minimal examples; author the thin Day-0 quickstart guides only after Plan 19 locks public Rust APIs.
4. **Mechanical CI Drift Check (`tools/check_docs.py`) & Self-Contained Agent Skills (`skills/`)**:
   - Verify zero dead relative links across `README.md` and `docs/`, and parse-check fenced ` ```fret ` code blocks in key user-facing docs (`README.md`, `docs/custom-controls-cookbook.md`, `skills/fret-authoring/SKILL.md`) against `fret-syntax` in CI.
   - Make `skills/fret-authoring/` and `skills/fret-component-craft/` strictly self-contained standalone Agent Skill packages (`references/` with single-page `@fret(1)` EBNF quickref, section map, CI-tested App/Studio/HUD `.fret` recipes verified by `fret check` + `fret preview --check`, and a **Figma MCP × `fret mcp` visual-comparison workflow recipe** replacing brittle Figma-to-code dump plugins; zero escaping `../../` links and verbatim doc↔skill parity enforced in `tools/check_boundaries.py`).

---

## 2. Standing Dogfooding & Craft Cadence (Owned by `docs/component-craft-standards.md`)

Ongoing polish of `@fret-ui/app`, `@fret-ui/studio`, and `@fret-ui/game` is intentionally **not** a blocking milestone in this plan; instead, after each major Plan merges, run one lightweight three-pillar visual & real-window sweep (`gallery`, `editor`, `phantom_hud` / `three_kingdoms_menu` across DPI scales, CJK/RTL, and narrow panes) and promote every recurring defect into a permanent DSL lint or Headless QA Oracle rule in [Component Craft Standards Section 5](../component-craft-standards.md).

---

## 3. Acceptance Criteria

- Tiers 1–3 component extension recipes all map to CI-compiled tests/examples and pass `cargo test` + `fret check --builtin`.
- `fret-devtools` debug overlays, Top-20 diagnostic quick-fixes, `fret init` template smoke tests, and prebuilt `fret-cli`/`fret-lsp` release packaging pass CI.
- `tools/check_docs.py` runs in `preflight` CI confirming zero broken relative markdown links and 100% valid `@fret(1)` fenced blocks in user-facing docs.
- All [shared plan checks](README.md#shared-non-negotiable-invariants-every-plan) pass 100%.
