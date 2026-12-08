# Fret component craft checklist

## Benchmark stack

| Responsibility | References | Evidence to compare |
|---|---|---|
| Headless interaction and accessibility | Base UI, React Aria, WAI-ARIA APG | Keyboard matrix, roving focus or `aria-activedescendant`, focus restoration, receipts, dismissal and semantic relations. |
| App defaults and motion | coss-ui, shadcn/ui, Linear, Raycast, Apple HIG, Fluent 2 | Selection defaults, density, state styling, press feedback, popup movement and scrim continuity. |
| Studio workbench | Blender 4.x, Zed, Figma, Godot Editor | Scrub precision, split panes, virtual outliners, inline ranges, color picking and dense keyboard workflows. |
| Self-drawn engines and OS input | Flutter, WinUI 3, LoopUI | Capture and window blur, gesture arbitration, momentum handoff, IME placement, scroll feedback and physical pixel snapping. |

## Default behavior

- **App** uses `selectable: false` on interactive chrome, labels and badges. Set `selectable: true` on diagnostic details, alert bodies, read-only paths or identifiers, logs and code. Keep diagnostic text wrapping and copyable. Editable Combobox retains typing focus and projects the active option through `aria-activedescendant`. Give selected, active, hovered and pressed rows distinct cues in light, dark and high contrast.
- **Studio** keeps dense rows efficient by tying each numeric range and semantic adjustment route to the actual focus owner. A scrub distinguishes click-to-edit from drag via slop, gives `Shift` fine, `Alt` coarse and `Ctrl` snap across input modes, and cancels on Escape or capture loss. Replay a relative multi-selection scrub with two starting values to verify their delta survives. Splitters honor bounds and double-click reset and use `ew-resize` or `ns-resize` by axis.
- **Game HUD** gives each target one primary focus and activation owner. Exercise touch, keyboard and gamepad transitions for the presenting seat. Use its glyph family and an accessible prompt name. Keep hit targets, safe areas and local overlay coordinates aligned with the presentation surface. Test hold cancellation, reduced motion and focus return as well as the successful activation.
- **Collections and forms** keep typed `RowKey` values end to end across reorder, virtualization and receipts. Test range extension, platform-primary toggle, Home/End, typeahead and the final item in a long list. Test controlled writes under host acceptance, veto and delayed receipts. Protect password content with an opaque revision and redact observations. Single-line forms ignore lock-key modifiers on Enter submit. An inline scroller with zero range passes wheel and keyboard scrolling to the ancestor, including with `overscroll-behavior: "contain"`.
- **Overlays** close from an already-open trigger press. An editable search input in an open popup keeps focus for typing. Menus close a sibling's submenu outside the safe corridor, including while the child held keyboard focus. Hover must leave check state unchanged. Replay placement flip, safe corridors, outside press, Escape stacking and trackpad momentum at dismissal. A modal traps focus and restores it to the invoker. A nonmodal popup follows its outside-press and dismissal policy.

## Geometry and visual states

- For a rounded child inset by padding, enforce `inner_radius <= max(0, outer_radius - inset_padding)`. Inspect flush zero-radius children at rounded parent corners. A flush popup search can use a borderless header and bottom divider.
- Inspect the actual `:focus-visible` stroke with the ancestor clip and the composited backdrop. Outward `ring-width` bypasses rounded `clip-children` and stays bounded by viewport and isolated layers. Borders and inset shadows follow ancestor rounded padding clips. Leave clearance for the stroke and offset, or use a physically snapped inset. Check App's 1px focus border and 3px halo, cleared resting shadow, solid high-contrast cue and invalid-state ring. Check Studio's hard inset rings in dense rows for physical snapping at the presentation scale.
- Use `max-height` with `placement-size: "fit-available-main"` for popup lists. Short lists shrink to their content. Long lists scroll internally with the final enabled item reachable and actionable. Check tight viewport edges, narrow panes, placement flips and transformed local portals.
- Check logical edges and flip icons once in RTL. Inspect submenu aim geometry and the scrollbar on logical end. Sample long localized content, mixed CJK baselines and 2× text scale with `rem` font tokens. Check the full glyph coverage after clipping and sibling layout changes. Use single-edge borders for hairline dividers and the icon template for small strokes when available.
- Test focus indication and contrast under resolved fill, clip and overlap. Target WCAG AA text contrast and at least 3:1 for relevant non-text boundaries and state cues. An icon-only action needs an accessible name. An editable combobox must expose its active option while retaining editor focus. Check validation and description relations on the actual focus owner.

## Motion and replay

| State | Default |
|---|---|
| Press | Immediate `0ms` feedback on `:active`. |
| Hover, border, thumb and focus feedback | `80ms`–`120ms` ease-out for changes that benefit from a transition. |
| Anchored popup | `100ms`–`150ms` opacity and slight scale or `4px`–`8px` offset. Define the closed pose and test reopening mid-exit. |
| Sheet or drawer | Slide from the actual edge. Enter in `200ms`–`260ms` ease-out, exit in `160ms`–`200ms` ease-in. Coordinate scrim and blur across nested modals. |
| Preferences and idle | Snap spatial movement and long ramps with reduced motion. Disable blur with reduced transparency or high contrast. Check quiescence after settle and while persistent widgets are paused. |

Render open, focused, hovered, pressed, disabled and resting states as applicable. Inspect PNGs in light, dark, high contrast and RTL and at representative physical scales. Replay open → navigate → select/dismiss → restore using real input. Include a live preference change and a rapid reopen. Inspect semantics, interaction, and paint through the same state transitions. For official App, Studio and icon registry changes, mirror the embedded assets and run `cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --test parity` plus the affected GPU goldens.

## Turn repeat defects into checks

1. Reproduce the smallest case and identify the owner. Confirm severity and evidence against the linked skin, controller and host. Record a candidate whenever an author could hit the same trap again.
2. Use `fret check` or `fret-lsp` for source-provable conditions such as two private `@part` attachments, fixed popup scroll height or missing focus semantics. Use `fret preview --check` or `fret skin check` for resolved geometry, contrast, clipping, overflow, idle wake or behavior through multiple states. Use a controller regression for response, focus or receipt transitions. Repeated source workarounds can indicate a missing primitive or default.
3. Record rule ID, tool, exact trigger, real component and state, reproduction, suggested fix, and `Candidate` or `Implemented` status. Use the project's shared audit ledger when available. Preserve evidence such as fixture, viewport, scale, direction, preference and input replay. Mark coverage limits and unknown contrast backdrops as requiring review.
4. Add a failing-before and passing-after check where the defect is systemic, then rerun the affected cases and inspect their evidence. Mark a rule implemented after the check catches the original reproduction.
