# ADR-0014: Scoped Command Context & Routing

- **Status**: Accepted
- **Date**: 2026-12-02
- **Builds On**: [ADR-0002](./0002-three-tier-state-and-reactive-bindings.md), [ADR-0007](./0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0012](./0012-foundation-contracts-overlays-and-local-actions.md)
- **References**: `crates/fret-core/src/input/{commands.rs,keymap.rs,keyboard.rs,hover.rs}`, `https://docs.blender.org/api/current/bpy.types.Context.html`

## Context

Multi-pane and multi-window editors (such as a pinned Inspector torn out into a floating window alongside a 3D viewport and a detached Material Editor) cannot determine command ownership from layout-tree geometry or a single untyped entity handle alone. A property row, a pinned inspector pane, an active document, and a detached utility window each provide distinct context keys, while property and viewport shortcuts often target the hovered region without moving keyboard focus.

## Decision

A command invocation captures one eligible target route for one seat and surface. Each context key resolves from the nearest eligible provider along that route, while document and workspace ownership semantics remain strictly in the host application.

### 1. One Route Per Invocation & Hover-First Arbitration
- By default, a shortcut or command resolves along the seat's active **focus route**.
- A key binding may explicitly opt into **hover-first routing** (`HoverThenFocus`), which first evaluates the active surface's eligible pointer-hit route (using the re-validated last pointer position even if keyboard input cleared visual `:hover`) and falls back to the focus route **only when no binding matches on the hover route**.
- If a command matches on the hover route and evaluates as disabled, dispatch preserves that disabled result rather than silently falling through to mutate a different document on the focus route. Hover-first routing never moves keyboard focus.

### 2. Per-Key Resolution, Cross-Key Consistency & Explicit Masking
- Nodes sparsely attach interned keyed context slots (such as `"document"`, `"target"`, `"pane"`, `"field"`) carrying lightweight stable handles rather than copying documents or drafts.
- Within a route, each key resolves independently to its nearest eligible provider, explicitly distinguishing **missing**, **explicitly masked**, and **type-mismatched** slots.
- Overlays and popups resolve against their captured opening opener/context rather than conflating layer-root event truncation with authored-parent lookup.
- Cross-key consistency is mandatory: a command never stitches keys from incompatible domains (for example, when a pinned inspector points to an object in closed document A, commands disable cleanly rather than combining A's `"target"` with active document B's `"document"`). Explicit masking lets a pane prevent foreign fallback inheritance.

### 3. Authorized, Ordered, Lifetime-Bounded Fallback
- Local route slots always take precedence; only unmasked missing keys fall back through host-declared workspace fallback layers in explicit priority order (supporting detached utility windows such as floating color pickers or command palettes without embedding a document manager in `fret-core`).
- Cross-tree context handles carry stable host identities and origins; core node targets identify by `(TreeId, NodeId)` and semantic identity. Closing a window, unmounting a blueprint, recycling a virtual row, or deleting a host target invalidates affected command snapshots immediately.

### 4. Editing/Modal Precedence & Multi-Stroke Chord Locking
- IME preedit, active text editing, modal `block_shortcuts` layers, unfocused windows, and captured pointer/edit sessions gate command eligibility before route selection.
- Gamepad and assistive-technology commands without a seat pointer always use their focus route.
- The first stroke of a multi-stroke chord captures the `CommandContext` snapshot; subsequent strokes, repeats, and timeouts reuse that snapshot and cancel cleanly if the captured scope becomes invalid.

### 5. Shared Availability & Zero-Side-Effect Pre-Execution Re-Validation
- Command evaluation returns structured availability — **`Enabled`**, **`Disabled { reason }` (localizable)**, or **`Hidden`** — shared identically across menus, toolbars, command palettes, tooltips, and keyboard shortcuts.
- Display and execution evaluate against the same captured snapshot and resolved arguments. Before producing any side effect (including closing a menu/palette, restoring focus via `Interaction::Restore`, or emitting `UiAction`), execution re-validates snapshot liveness, permissions, and target eligibility so failed or rejected executions have zero side effects and valid executions publish exactly once.

## Consequences

- Pinned inspectors, detached floating windows, hover-targeted property/viewport shortcuts, and multi-document workspaces resolve deterministically with zero document-manager bloat in `fret-core`.
- Menus, palettes, tooltips, and shortcuts stay 100% consistent in both enablement and human-readable disabled reasons.
