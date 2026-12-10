# ADR-0007: Resolve Theme Contexts Through Lexical Scope

- **Status**: Accepted
- **Date**: 2026-12-04

## Context & Decision Drivers

- Two surfaces can present different preferences while sharing component packages.
- Projected slot content and overlays retain authoring scope distinct from visual parentage.
- Palette changes need a compact context switch and targeted refresh of geometry-dependent readers.

## Decision Outcome

The host supplies the reserved `$env` and `$view` schemas. `tokens` defines
package token types. `theme ... for` overlays token expressions before
compile-time dependency evaluation. `@theme(apply: [...])` introduces a local
lexical context. When applied themes define the same schema, the rightmost
entry wins.

Projected slot content keeps caller scope and slot fallback keeps declaration
scope. `@portal` changes the overlay's layout parent. Theme, direction, and
context follow lexical ownership through that move, and typography resets to
the nearest scope's captured `theme_baseline`. [Language specification](../fret-language-spec.md)

`ThemeScopePool` stores contexts and lexical parent links outside per-node
storage. A retained node therefore adds **0 B/node** for theme membership.
Changing a context is `O(1)` at the scope entry. Paint readers use token
handles and scoped dynamic subscriptions. A change to layout or metrics uses a
pruned, allocation-free cursor walk of the marked lexical subtree. A child
scope that masks every changed schema ends that branch. Theme entries and
local scope slots have their own bounded pool cost.

`fret-core` provides `ThemeScopePool`, lexical scope frames, and the subtree
geometry marker. The runtime cutover connects package theme scopes to
presentation. [Cutover plan](../plans/23-fret-v1-cutover.md)

## Consequences & Trade-offs

| Gains | Costs |
| --- | --- |
| Surfaces share preferences without conflating lexical ownership, and ordinary nodes carry no theme-scope bytes. | Mount expansion tracks lexical scope, and geometry-affecting changes revisit the dependent lexical subtree. |

## Considered Options

| Option | Outcome | Reason |
| --- | --- | --- |
| Pooled contexts with lexical ownership | Chosen | Presentation context and projected source scope remain explicit and independently updateable. |
| One process-wide theme | Rejected | Concurrent surfaces could not present distinct preferences. |
| Visual-parent inheritance alone | Rejected | Slots and overlays would change meaning when projected to another parent. |
