# ADR-0019: Capture One Authorized Command Route

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Keyboard focus, pointer hover, and an open menu can refer to different documents
  or entities at the same time.
- A chord or overlay selection can outlive the context in which it was offered.
  Availability and execution need to agree on the target and its authorization.

## Decision Outcome

`CommandContext` captures one target route in one tree, surface, and seat. A binding
chooses focus or tries hover before focus. Hover routing preserves keyboard focus.
The first stroke captures the chord's scope, including timeout execution. A mismatched
stroke ends the chord and takes the ordinary key route once. A disabled match consumes
the shortcut and preserves its availability reason.

Resolve each context key from its nearest provider on the captured route. A mask ends
resolution for that key. For an unmasked missing key, use the first live host fallback
that provides it. Domain-bound values agree with the route and one another. Explicitly
shared fallback values can represent workspace-wide context.

In a `command-context` block a missing key inherits, a present null resolves the
key and `mask` stops lookup. A declared `@shortcut` resolves under the seat and
surface snapshot. IME composition keeps its confirm and cancel keys. A portal
uses its logical opener's command context across presentation reparenting.

Layers inherit their opening context for display and capture a selection snapshot for
execution, tied to the current `LayerStack` opening generation. This applies to the
logical layer chain as well as standalone overlays. Evaluation and execution share argument
resolution and availability rules. Before dispatch, recheck route and focus identity,
fallback lifetimes, domain consistency, and host authorization. A closing selection
also validates post-close eligibility before dismissal, focus restoration, or enqueue.
The [core contracts](../contracts.md) specify these checks and fallback behavior.

## Consequences & Trade-offs

- **Gains**: Display and dispatch describe the same command, and delayed input stays
  tied to the context in which it began.
- **Costs**: Hosts maintain fallback lifetimes and validate their own handles. A
  context change can invalidate a pending chord or selection.

## Considered Options

- **Capture one route and revalidate it (Chosen)**: A snapshot gives delayed input
  a stable meaning while execution still checks current authority.
- **Merge hover, focus, and global context (Rejected)**: Independently selected
  values can combine a document and target that never belonged together.
- **Rematch each stroke or fall through after a disabled match (Rejected)**: One
  gesture can silently switch targets or invoke a different command.
