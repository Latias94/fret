---
name: fret-component-craft
description: Audit, rewrite, or polish a Fret component's interaction state machine, semantics, visual geometry, layout, motion, or focus, and turn recurring defects into DSL lints and preview oracles.
---

# Fret Component Craft & Rewrite Playbook

Pair this skill with `fret-authoring` (`.agents/skills/fret-authoring/SKILL.md` and its `references/best-practices.md`) whenever auditing, rewriting, or polishing `@fret-ui/app`, `@fret-ui/studio`, `@fret-ui/game`, `@fret-ui/hud`, or custom component skins.

1. **Read the [craft checklist](references/craft-checklist.md) first.** Identify the component family and all live App, Studio, and Game HUD specimens before changing code.
2. **Run a 3-perspective audit on complex components:**
   - *Headless behavior & semantics* (`fret-base`, `fret-a11y`): keyboard matrix, focus trap/return, controlled receipts/veto, dismissal, ARIA roles/relations.
   - *Skin craft, layout & motion* (`.fret`): flat `grid`/`row`/`col`/`stack` structure, `min-width/height: 0px`, `flex-shrink: 0`, `@style-facts` + `@visual-from` + `<=>?` projection, 2× `rem` scaling, RTL logical edges, concentric radii, focus-ring contrast, `0ms` `:active` response, and matched enter/exit motion.
   - *Engine & chaos edges* (`fret-core`, `fret-host`, vertical kits): pointer capture & window-blur recovery, multi-seat / multi-device isolation, scroll chaining & trackpad momentum handoff, virtualization, and idle quiescence (`WakeDemand::Parked`).
3. **Rewrite cleanly instead of layering patches.** Eliminate duplicated 500-line skins with `export(package)` helpers, move visual-state branching onto `@style-facts` + `@visual-from`, remove skin-side checks that duplicate controller logic, and keep trees flat on the `fs_simple` path.
4. **Verify visually and behaviorally across all matrices.** Replay real interactions (`open -> navigate -> select/dismiss -> restore`, live preference switches, rapid reopens) and inspect rendered PNGs in Light, Dark, High Contrast, RTL, and `--text-scale 2`. For official registry changes, mirror `registries/` byte-for-byte into `kits/fret-ui-assets/assets/` and pass `parity`, `craft_lints`, and affected GPU goldens.
5. **Fix Once, Ratchet Forever.** Whenever an audit uncovers a systemic authoring, styling, or layout trap, record the smallest failing-before case and lock it into `fret check`, `fret preview --check`, `check_boundaries.py`, or the `fret-test` / `fret-base` conformance matrix in the same change.
