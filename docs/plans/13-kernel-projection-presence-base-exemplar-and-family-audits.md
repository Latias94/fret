# Plan 13: Kernel Projection & Presence Primitives, `fret-base` Exemplar Refactor & 6-Family Reference Audits

- **Priority**: P1, before 1.0. Follows Plan 11 (`11b`/`11c`) and Plan 12 (`12a`/`12b`) so every family refactor is mechanically protected by shrinkable stateful `UiOp` fuzzing, clean-cache Taffy equivalence, and live `accesskit_consumer::Tree` replay.
- **Status**: In Progress ([execution index](README.md#active-sub-tracks))
- **Owning ADRs**: [ADR-0002](../adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](../adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0007](../adr/0007-unified-input-focus-keymaps-and-dnd.md), [ADR-0010](../adr/0010-performance-registries-and-non-goals.md), [ADR-0011](../adr/0011-design-system-ui-state-and-composability.md), [ADR-0012](../adr/0012-foundation-contracts-overlays-and-local-actions.md), [ADR-0013](../adr/0013-modular-layering-skin-agnostic-contracts-and-portable-core.md), [ADR-0014](../adr/0014-declarative-cascade-color-algebra-rendering-and-scoped-context.md)
- **Crates & Paths**: `crates/fret-core`, `crates/fret-data`, `crates/fret-base`, `crates/fret-inspector`, `crates/fret-host`, `kits/fret-table`, `kits/fret-grid`, `kits/fret-tooling`, `registries/fret-ui-{app,studio}`, `kits/fret-ui-assets`

---

## Goal

Push four high-leverage component-driven primitives cleanly down into the hostless kernel (preserving O(1) single-node selectors with zero `:has()` or CSS combinators), refactor `fret-base` into the canonical zero-closure exemplar that external engineers can copy and extend directly, wire every official `@fret-ui/app` and `@fret-ui/studio` skin through real `fret-base` controllers, and systematically audit and harden all 6 control families against mature open-source reference implementations (`Base UI`, `React Aria`, `Ariakit`, `Zag.js`, `Bevy`, `Godot`, `Blender`, `Zed`, `gpui-component`).

**Admission Philosophy (Zero Arbitrary Count Cap)**: Just as Fret imposes no arbitrary crate-count ceiling, `fret-base` imposes **no fixed component-count cap**. Admission is governed strictly by responsibility and coupling criteria: a primitive belongs in `fret-base` when it encapsulates non-trivial cross-OS, multimodal, accessibility, or virtualization state-machine invariants shared across product verticals (App / Studio / Game HUD) or WAI-ARIA composite patterns AND exposes a skin-agnostic, host-model-agnostic contract (`ControlSpec` + `ValuePort` + `UiAction`). Purely visual variants live in `.fret` skins/recipes; heavy domain engines (code editors, rich-text CRDTs, node evaluators, charts) live in dedicated crates or external packages.

---

## 1. Kernel Primitives Driven by Component & Skin Experience (`13a` Serial Gate)

Preserve the single-node selector firewall (strictly NO `:has()`, descendant/sibling CSS combinators, arbitrary subtree subscriptions, or per-frame member scans). Every projection must answer: *who writes, which fixed targets dirty, and who unbinds on exit/recycle*.

1. **Instance-Scoped Read-Only Visual Part Projection (`fret-core`, `fret-data`, `fret-base`)**
   - Resolve fixed source -> fixed target visual projections at instance or keyed-row mount time in `fret-data`, notify only bound targets O(k) on source state changes in `fret-core`, and unbind cleanly on unmount, hot reload, or virtual slot key rebind.
   - Keep visual projections strictly read-only and separate from `ControlSemantics` so decorative parts (chevrons, row-trailing action strips, dirty-tab close badges) never gain accidental `expanded` semantics, keyboard focus, or activation ownership.
   - Validate pure-`.fret` Studio `PropertyRow` (row hover / row focus-within / selection reveals trailing reset/keyframe actions without shifting focus or command targets), `DockTabBar` dirty-tab close affordance, `Accordion` multi-open chevron rotation, and `Field` label/helper sync.
2. **Unified `Presence` Closing Pipeline (`fret-core`, `fret-data`, `fret-base`)**
   - Route ALL normal close paths (`.fret if`, declarative `layer`, Base `Dialog`/`Popover`/`Sheet`/`Drawer`/`Tooltip`/`HoverCard`, `Select` option pick, `Menu` close) through one unified exit retirement protocol.
   - Enforce same-batch ordering: when closing and clearing payload data occur in the same flush, enter `EXITING` and freeze the last valid visual projection BEFORE releasing subscriptions or applying cleared data (preventing white-flash on frame 1 of exit).
   - Stamp lifecycle transitions with `transition_epoch` so mid-exit reopen reverses smoothly from the active sample and drops stale completion callbacks; cascade forced termination immediately on parent unmount.
   - Fix `overlay_motion.fret` hard-coded `origin-y 0` so flipped popups honor placement-computed transform origin.
3. **Unified `LayerStack` Logical Graph, Descendant Hover Lock & Outside-Press Policy (`fret-core`, `fret-base`)**
   - Generalize logical parent-child layer links across all overlay kinds (not just same-surface menus): track `open_child_layers` (driving parent `Dialog` `data-nested-open`) and `active_descendant_lock` (pausing ancestor hover-close timers across 3+ nested hover levels).
   - Separate device-aware outside-press policies (`intentional` down+up outside for mouse vs `sloppy` for touch, honoring trigger, logical descendants, and exempt areas such as toasts) and isolate wheel-outside dismissal into an explicit opt-in policy while ensuring safe-corridor lets wheel events pass through to real scroll targets.
4. **Unified Per-Seat Input Source Normalization, Multi-Level Focus Restoration & IME Confirm Ownership (`fret-core`, `fret-base`, `fret-host`)**
   - Carry explicit input origin (`Real`, `TouchEmulated`, `Programmatic`) and preserve `PointerId::Pen` end-to-end (never losing Pen identity through Touch modality).
   - Share ONE hover/active eligibility predicate across `fret-core` and `fret-base` so touch moves never stick `:hover`, IME preedit never flips modality to `Keyboard`, and `Collection` `PointerMove` never updates `active` while core suppresses hover.
   - Distinguish IME composition confirm/cancel `Enter`/`Escape` even when empty preedit or `Commit` arrives immediately prior in the same host sequence (preventing accidental form submission on CJK candidate confirmation).
   - Share one multi-level focus restoration chain across overlays and removals: `[explicit return_focus -> OpenerNodeId -> LogicalItemKey -> NearestSiblingKey -> ParentScopeContainer]`, resolving virtualized keys via `12a`'s two-phase `focus_item(key)`.

---

## 2. `fret-base` Canonical Exemplar & Public Authoring Seam (`13b`)

Make `crates/fret-base` the textbook zero-closure SoA reference that external engineers read and directly extend:

1. **Single-Entry Readable Control Modules**
   - Unify the split `controls/` vs `runtime/` layout so each control or cohesive family exposes one readable home (`SPEC` + pure-data `step(state, event, view) -> StepOutput { changes, effects, proposal }` + `project(state, parts) -> patch`), while `runtime/` owns central mounting, dispatch, timers, port settlement, and cleanup.
2. **Shared Public Authoring Interface (Built-In & External Parity)**
   - Expose the constrained part-query, `ControlProjector`, `ControlledPort` transaction, and `MountDelta`/lifecycle hooks as a clean public authoring seam so external crates (`fret-inspector` `ColorPicker`, `fret-table`, `fret-grid`, user `TimelineScrubber`/`RadialMenu`/`InventorySlot`) reuse the exact same protocol as built-in controls with zero closures and zero generic builder trees.
   - Verify with a compact external-crate `TimelineScrubber` test covering compile, mount, rebind, capture cancel, receipt settlement, and unmount.
3. **Hardened State & Protocol Primitives**
   - Separate `ChangeReason` (Escape, OutsidePress, TriggerToggle, Programmatic, Drag, Typing, ImeCommit, StepKey, Wheel, Blur, CaptureLost) from `ChangeSource` (device).
   - Fix late-receipt revision regression in `runtime/transaction.rs` (compare against already-observed revision so a late rev-11 accept never rewinds `accepted` behind rev-12!) and align compatible-reload `Local` port default refresh with `ADR-0017`.
   - Extract shared clocked `Typeahead` matcher (repeat-char cycling, non-empty-buffer Space append, committed-text routing, disabled-item skipping) across `Collection`, `Menu`, and `TreeView`.
   - Add generation-stamped `ValidationKey` on `Field` (dropping stale async host validation responses) and keep feedback slot layout-stable so error appearance never shifts buttons under an active pointer press.
   - Expand `ControlSpec` descriptors with focus owner, active-descendant target, keyed-part ownership, visual outputs, and parked-input keepalive declarations shared by `fret check`, mount validation, and hot reload.

---

## 3. Six-Family Reference Audits & Official Skin Convergence (`13c` Parallel Tracks)

Conduct 6 parallel, code-and-reference-grounded audits comparing `fret-base` + `@fret-ui/app` + `@fret-ui/studio` directly against `repo-ref/` implementations, fix every real P0/P1 discrepancy, and verify each family against **two structurally different skins** under L1–L3 checks (interaction, AccessKit consumer replay, shrinkable stateful `UiOp` sequences):

1. **Family 1 — Forms, Numbers & Ranges** (`DragNumber`, `Slider`, `SplitPane`, `ScrollBar`, `ScrollArea`, `Field`, `Fieldset`, `Form`):
   - References: `repo-ref/base-ui` (`number-field`, `slider`, `field`, `form`), `repo-ref/godot` (`editor_spin_slider`), Blender handlers.
   - Key fixes: migrate App `Field` skin onto real `field` controller (removing `gallery.fret` bare-tag workaround); add `Pressed` slop arbitration on shared scrub/text surfaces, Pen auto-disable pointer-wrap, arithmetic constants (`pi`), and `ValidationKey` async race guard; fix `workbench_inspector.fret` `read_only_reason` vs `driven` badge distinction.
2. **Family 2 — Collections & Selection** (`Listbox`, `Select`, `Combobox`, `Autocomplete`, `CommandPalette`):
   - References: `repo-ref/base-ui` (`select`, `combobox`, `autocomplete`), `repo-ref/vercel-ui`, Ariakit Composite.
   - Key fixes: migrate App `Combobox`, App `CommandPalette`, and Studio `CommandPalette` skins off ad-hoc `box`/`set` onto real `fret-base` controllers; convert Collection highlight projection from O(N) full-row reprojection to O(1) old-row + new-row + owner updates; route Select option-pick close through unified `Presence`; project `data-member-edge` where needed.
3. **Family 3 — Overlays & Feedback** (`Dialog`, `AlertDialog`, `Sheet`, `Drawer`, `Popover`, `Tooltip`, `HoverCard`, `ToastViewport`, `Meter`):
   - References: `repo-ref/base-ui` (`dialog`, `popover`, `tooltip`, `preview-card`, `toast`), Floating UI, Zag Presence.
   - Key fixes: unify single authoritative open/exit state across `Layers` & Core `LayerStack`; verify nested Dialog `data-nested-open`, same-batch close+clear frame-1 freeze, mid-exit reversal, and flipped placement origin.
4. **Family 4 — Menus & Toolbars** (`Menu`, `MenuBar`, `ContextMenu`, `MenuItem*`, `RadialMenu`, `Toolbar`):
   - References: `repo-ref/base-ui` (`menu`, `menubar`, `context-menu`, `toolbar`), `repo-ref/godot`, `repo-ref/zed`.
   - Key fixes: verify 3-level nested hover menus with `active_descendant_lock` + safe-corridor wheel passthrough; fix menu radio-group multi-`accepted=true` divergence; wire shared `Typeahead`; pass explicit seat & surface on `aim_radial_menu`.
5. **Family 5 — Disclosure, Tabs & Choice Groups** (`Tabs`, `Accordion`, `Collapsible`, `Button`, `HoldButton`, `Toggle`, `ToggleGroup`, `Checkbox`, `CheckboxGroup`, `Switch`, `RadioGroup`):
   - References: `repo-ref/base-ui` (`tabs`, `accordion`, `collapsible`, `checkbox-group`, `radio-group`, `switch`, `toggle-group`), `repo-ref/bevy` (`bevy_ui_widgets`).
   - Key fixes: fix App `Accordion` multi-open chevron rotation via read-only part projection; replace redundant `RadioGroup` / `Slider` class bindings with projected states; verify single-tab-stop roving tabindex repair when active item disables or unmounts.
6. **Family 6 — Virtualized Trees, Tables & Grids** (`TreeView`, `VirtualAxis`, `NodePool`, `fret-table`, `fret-grid`):
   - References: `repo-ref/zed`, `repo-ref/gpui-component`, `repo-ref/nsh`, WAI-ARIA TreeView/Grid.
   - Key fixes: factor reusable slot-generation, active-edit pinning, key-based focus, and semantic-ID retirement primitives out of `tree_view.rs` for shared use across trees, tables, grids, and inventory/asset views; wire shared `Typeahead` and keyboard/gamepad reorder intents.

---

## 4. ADR & Positioning Alignment (Strictly Positive Current-State Prose)

Update affected ADRs in lockstep once landed (zero historical debt narration):
- `ADR-0002`, `ADR-0003`, `ADR-0006`, `ADR-0007`, `ADR-0010` (refine Game HUD from rigid visual skin pack to unstyled HUD behavior primitives + copyable wireframe starter recipes), `ADR-0011`, `ADR-0012`, `ADR-0013`, `ADR-0014`.

---

## Mandatory Acceptance Criteria

- All 4 kernel primitives (`13a`) pass targeted unit, layout, motion, input, and AccessKit replay tests with zero `:has()` / CSS combinator creep and zero regression to `authored_tree_heap` or warmed `B1`/`B3` zero-alloc budgets.
- `fret-base` public authoring seam (`13b`) is verified by an external-crate `TimelineScrubber` test and passes late-receipt revision ordering, `CaptureLost` idempotency, and `ValidationKey` out-of-order async tests.
- All 6 control families (`13c`) pass dual-skin L1–L3 checks (interaction + `accesskit_consumer::Tree` replay + Plan 12b shrinkable `UiOp` sequences); App `Combobox`, App/Studio `CommandPalette`, App `Field`, and App `Accordion` run on real `fret-base` controllers with 100% passing Metal & CPU goldens.
- All [shared plan checks](README.md#shared-non-negotiable-invariants-every-plan), plus `kits`, `fuzz`, `wasm32`, and packaging smoke pass 100%.
