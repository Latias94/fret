---
name: fret-component-craft
description: Audit or polish a Fret component's interaction, semantics, visual geometry, motion, or focus. Turn recurring component defects into DSL lints and preview checks.
---

# Fret component craft

1. Read the [craft checklist](references/craft-checklist.md) before auditing or changing a component. Select the component family and record each relevant App, Studio or Game HUD specimen.
2. Run three passes on that family. Trace keyboard, focus, receipts and semantics through the controller. Check the skin's state styling, clipping, sizing and themes. Replay capture loss, overlay interruption, scrolling and idle settlement through the host. Triage confirmed findings against live source and fix the highest-impact defects together.
3. Replay the affected interactions and inspect rendered PNGs at relevant scales, directions and preferences. Use `fret preview --check` or `fret skin check` for layout and semantics. Use the real host and GPU goldens for behavior and paint that require them. Record coverage and any remaining defects in the component's sign-off.
4. For each recurring authoring or styling trap, record the smallest valid-trigger and failing-before case. Use the checklist's triage rules to place the regression in `fret check`, `fret preview --check`, `fret skin check` or the controller matrix.

For an official registry change, mirror App, Studio and icon assets to the matching embedded assets and run the project's parity and affected GPU golden checks. For a custom skin, apply the same checklist using its pinned descriptors, fixture and controller.
