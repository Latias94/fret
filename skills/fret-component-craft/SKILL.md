---
name: fret-component-craft
description: Systematic per-component auditing, visual and interaction debugging, and dogfooding-driven DSL lint discovery for official Fret components (`@fret-ui/app`, `@fret-ui/studio`, `@fret-ui/game`) and their backing `fret-base` / `fret-core` controllers. Use whenever auditing, polishing, or debugging component behavior, styling, motion, focus rings, popups, or visual defects.
---

# Fret Component Craft, Visual Debugging & DSL Feedback Loop

Use this workflow whenever auditing a component family, fixing a component UX/style bug, or debugging visual/focus/scroll anomalies in `@fret-ui/app`, `@fret-ui/studio`, `crates/fret-base`, or `crates/fret-core`.

Always read [Component Craft Standards](../../docs/component-craft-standards.md) first for the benchmark stack, default-behavior constitution, and active sign-off tracker.

## 1. Three-Perspective Cross-Audit (For Component Polishing Waves)

Audit one cohesive component family at a time from three independent perspectives (ideally in parallel read-only passes sharing the main working copy, without launching concurrent Cargo builds):

1. **Perspective A (Headless Interaction & Semantics)**
   - Targets: `crates/fret-base/src/controls/*`, `crates/fret-base/src/spec.rs`, `crates/fret-base/src/projector.rs`, `crates/fret-a11y`.
   - Benchmarks: Base UI, React Aria, WAI-ARIA APG, Radix Primitives.
   - Check: complete keyboard matrix, focus ownership & restoration, roving tabindex vs `aria-activedescendant`, controlled vs uncontrolled receipts & vetoes, dismissal stacking, typeahead, ARIA roles/relations.
2. **Perspective B (Skin Defaults, Visual Geometry, Motion, RTL & Themes)**
   - Targets: `registries/fret-ui-{app,studio}/components/*.fret`, `overlay_motion.fret`, theme files, `registries/stories/`.
   - Benchmarks: coss-ui, Apple HIG, Fluent 2 (and Blender 4.x / Zed / Figma / Godot 4 for Studio).
   - Check: `selectable` defaults, concentric corner radii, focus-ring vs parent clip clearance, adaptive popup `max-height`, `data-state="closed"` motion baseline, `0ms` `:active` press feedback, `reduced-motion` / `high-contrast` / light / dark / RTL mirroring, live gallery wiring.
3. **Perspective C (Self-Drawn Engine, Geometry, Capture & Chaos Edges)**
   - Targets: `crates/fret-core/src/{behaviors,input,layout,paint,text}/*`, `crates/fret-host`.
   - Benchmarks: Flutter, Floating UI, WinUI 3, LoopUI.
   - Check: safe corridor geometry (including RTL / left-flipped submenus), press-drag-release grace guard, viewport flip/shift/size collisions, wheel & trackpad momentum isolation across overlay boundaries, detached/removed anchor policies, `WindowFocus(false)` / pointer-capture recovery, rapid mid-exit reopen storms, and idle redraw silence.

Triage every finding against live source into `Accept` / `Downgrade` / `Reject` (`P0` / `P1` / `P2`). Fix all confirmed `P0`, `P1`, and low-churn high-value `P2` items together in one cohesive pass.

## 2. Visual-State & Geometry Inspection Checklist

Passing unit tests never replaces inspecting rendered pixels in interactive states. Whenever a change affects styling, layout, focus rings, clipping, or overlays:

1. **Concentric Radius & Clipped Focus Check**:
   - Inspect every focusable element inside an ancestor with `clip-children: true` or `radius > 0`.
   - Verify neither outward `ring-width` / `ring-offset` nor flush 0-radius `inset-shadow-spread` gets sliced at rounded parent corners.
   - Apply `inner_radius <= max(0, outer_radius - inset_padding)`, or use a borderless divider-separated header when an input sits flush inside a rounded popup card.
2. **Adaptive Overlay Sizing**:
   - Popup result lists (`Combobox`, `Autocomplete`, `CommandPalette`, `Menu`, `Select`) should size with `max-height` + viewport-fit (`FIT_AVAILABLE_MAIN`) rather than fixed `height` so short lists never leave dead blank space at the bottom.
3. **Visual Proof**:
   - Render interactive states (open, focused / `:focus-visible`, hover, disabled, light, dark, high-contrast, RTL where relevant) via `fret preview` or the GPU golden/gallery harness and visually inspect the resulting PNGs before declaring done.
4. **Asset Mirror & Parity**:
   - Mirror every change in `registries/fret-ui-{app,studio,icons}` verbatim to `kits/fret-ui-assets/assets/` and pass `cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --test parity` plus GPU goldens.

## 3. Mandatory Dogfooding-to-DSL Feedback Step

Every real bug found in official Fret components is also a diagnostic signal about Fret's DSL, compiler, linter, and preview oracle. Before closing any component fix or visual debug task, ask:

> **Could a human or AI authoring a new `.fret` component reasonably hit this same trap again?**

If **yes**, do not stop at fixing the individual `.fret` skin:
1. Classify where the guardrail belongs:
   - **`fret check` / `fret-lsp` static lint**: syntactically or structurally detectable in AST/styles (e.g., duplicate `@part(...)`, fixed `height` on popup `scroll_view`, slow transition inherited on `:active`, missing `[data-state="closed"]` baseline).
   - **`fret preview --check` / `fret skin check` geometric or semantic oracle**: detectable from computed layout rects, corner radii, clip regions, focus paint bounds, contrast, or runtime states (e.g., focus ring clipped by ancestor rounded clip, unconstrained overlay overflow, idle frame redraw leak).
   - **DSL / controller primitive improvement**: repeated awkward workarounds across skins indicate a missing first-class primitive or default in `fret-base` / `fret-core` / `@fret(1)`.
2. Append or update the rule entry in **Section 5 (Dogfooding-Driven DSL Lint & Preview Oracle Candidate Ledger)** of [Component Craft Standards](../../docs/component-craft-standards.md) with:
   - Rule ID, target tool (`fret check` / `fret-lsp` / `fret preview --check` / `fret skin check`), exact trigger condition, real component example(s), and recommended fix hint.
3. When batching tooling work (Plan `14b` / `14d`), promote high-signal `Candidate` rules from Section 5 into live warnings/checks and flip their status to `Implemented`.
