# ADR-0016: Share Shaped Text Geometry with Editing and Host IME

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Shaping can produce ligatures, fallback glyphs, and bidirectional runs. Visual
  caret and selection positions cannot be inferred from character counts.
- A native input method editor (IME) needs accurate range geometry and a platform
  session, while the same editor must also work in headless and embedded UIs.

## Decision Outcome

The retained text editor owns the draft, selection, and composition state. The
shared shaped layout and one surface-snapped text origin determine glyph
placement, caret and selection geometry, and pointer-to-text hit testing.
Structured inline rich text (`RichSpan` styled runs and shaped glossary hit-rects)
and dynamic inline sprites (`parley::InlineBox` over `U+FFFC` with optical
cap-height alignment and clean localized semantic projection) share this same
shaping pipeline without introducing an HTML parser or PUA icon fonts.

Resolve editing operations against Unicode text boundaries and shaped positions.
Derive IME range geometry from the same layout, translating between native
UTF-16 offsets and the editor's text positions at the query boundary.

The host owns the native IME session. It forwards preedit and commit input to the
retained editor and uses the editor's geometry to position native UI on the
presenting surface. See [Core Contracts](../contracts.md) for the editing and IME
behavior exposed at the boundary.

## Consequences & Trade-offs

- **Gains**: The caret, selection, and native composition UI align with rendered
  text across scripts, and headless tests exercise the same editing model.
- **Costs**: Geometry queries need current shaping and surface mapping, and host
  adapters must translate offsets and coordinates consistently.

## Considered Options

- **Share shaped geometry and adapt IME in the host (Chosen)**: Paint, editing,
  and native integration agree on where text is displayed.
- **Measure characters separately for editing (Rejected)**: Independent widths
  diverge from shaped clusters, ligatures, and bidirectional placement.
- **Delegate editing state to native controls (Rejected)**: Each host would own
  a separate editor, causing embedded and headless behavior to diverge.
