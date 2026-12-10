---
name: fret-component-craft
description: Audit, rewrite, or polish a Fret component's interaction state machine, semantics, visual geometry, layout, motion, or focus, and turn recurring defects into DSL lints and preview oracles.
---

# Fret Component Craft & Rewrite Playbook

Pair this skill with `fret-authoring` (`.agents/skills/fret-authoring/SKILL.md` and its `references/best-practices.md`) whenever auditing, rewriting, or polishing `@fret_ui/app`, `@fret_ui/studio`, `@fret_ui/game`, `@fret_ui/hud`, or custom `@fret(1)` component packages.

1. **Read the [craft checklist](references/craft-checklist.md) first.** Identify the component family and all live App, Studio, and Game HUD specimens before changing code.
2. **Run a 3-perspective audit on complex components:**
   - *Headless behavior & semantics* (`fret-base`, `fret-a11y`): keyboard matrix, focus trap/return, controlled receipts/veto, dismissal, ARIA roles/relations, `a11y: .decorative` vs `visible: false`, and `Secret<T>` redaction on sensitive inputs.
   - *Skin craft, layout & motion* (`.fret`): flat `row`/`col`/`flow`/`grid`/`stack`/`frame` structure, single-slot `w`/`h` (`1fr`, `clamp(...)`, `.split_lead`), pure-static `skin` + `when` pseudo-state blocks, inherited `rem` + `RatioScale` (`1.4x`) 2× scaling, RTL logical edges (`pad_start`/`pad_end`) + physical `.ltr` islands, concentric radii, focus-ring contrast, `0ms` `.pressed` response, `@theme` zero-alloc switching, `@anchor_to` popup clamping, and short `phase: .enter`/`.exit` motion honoring `$env.prefers_reduced_motion`.
   - *Engine & chaos edges* (`fret-core`, `fret-host`, vertical kits): pointer capture & window-blur recovery, multi-seat / multi-device isolation, scroll chaining & trackpad momentum handoff, virtualization (`@virtual` + `RowKey`), `IS_EXITING_SNAPSHOT` interaction stripping, and idle quiescence (`WakeDemand::Parked`).
3. **Rewrite cleanly instead of layering patches.** Eliminate duplicated skins with `export(package) component` and typed `skin` helpers, remove skin-side checks that duplicate headless controller logic, expose deliberate `as export part ...: Skin<...>` capability masks for Mod skinning, and keep trees flat on the `fs_simple` path.
4. **Verify visually and behaviorally across all matrices.** Run `fret fmt <file> --check`, `fret check <file> --deny-warnings`, and package/ABI verification (`fret-compiler` / Wave 4 `fret build` & `fret semver-check`); replay real interactions (`open -> navigate -> select/dismiss -> restore`, live preference switches, rapid reopens) and inspect rendered PNGs in Light, Dark, High Contrast, RTL, and 2× text scale. For official registry changes, mirror `registries/` byte-for-byte into `kits/fret-ui-assets/assets/` and pass `parity`, lints, and affected Metal GPU goldens.
5. **Fix Once, Ratchet Forever.** Whenever an audit uncovers a systemic authoring, styling, layout, or Mod-compatibility trap, record the smallest failing-before case in `docs/component-craft-standards.md` Section 5 and lock it into `fret-compiler` (`fret check` lints), `fret fmt`, `fret preview --check`, `tools/check_boundaries.py`, or the `fret-test` / `fret-base` conformance matrix in the same change.
