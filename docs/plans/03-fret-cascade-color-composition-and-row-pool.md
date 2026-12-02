# Plan 03: `.fret` Layered Cascade, Perceptual Color Algebra, Composition, Motion & Anti-ABA `VirtualRowPool`

- **Priority**: P0 (Foundation Spine 3/4 — Serial, after Plan 02)
- **Status**: Ready
- **Owning ADRs**: [ADR-0002](../adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](../adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0006](../adr/0006-headless-behaviors-widgets-and-reflection.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0011](../adr/0011-design-system-ui-state-and-composability.md), [ADR-0012](../adr/0012-foundation-contracts-overlays-and-local-actions.md)
- **Crates**: `fret-core` (`state.rs`, `behaviors/{placement,motion}.rs`), `fret-data`, `kits/fret-test`

---

## 1. Layered Single-Node Style Cascade, Widened `PseudoState` & Sparse `StateAttrs`
1. **Standard Specificity + `@layer` (`crates/fret-data/src/patch/style.rs`)**:
   - Remove the inverted `state_priority` MSB tie-breaker.
   - Support top-level `layer "reset" "base" "components" "overrides"` order declarations and `layer "components" { style ... }` blocks (with deterministic import and hot-reload ordering; unlayered rules outrank layered rules).
   - Sort rules within a layer by `(ids, classes + attrs + pseudos, tag | part)`, followed by deterministic caller-class precedence and source order.
   - Keep inline/bound properties above ordinary stylesheet rules without letting visual style overrides alter a property's write target; active transitions interpolate above static resolved styles.
2. **Single-Node `:not(...)` (Strictly Preserving Anti-Combinator Firewall)**:
   - Parse and evaluate single-node `:not(.class)`, `:not(:pseudo)`, `:not([attr='val'])`, `:not(tag)` using compact forbidden bitmasks/predicates with zero ancestor/descendant/sibling traversal; `:not(...)` contributes the specificity of its inner single-node selector.
3. **`PseudoState` (`u16` -> `u32`) & Channel-Owned Sparse `StateAttrs`**:
   - Widen `PseudoState` from `u16` to `u32` (adding `STARTING`, `ENDING`, `EMPTY`, `PLACEHOLDER_SHOWN`, `FOCUSED_WITHIN`, `DRAGGING`, `RESIZING`, etc.; verify `authored_tree_heap <= 8.35 MB`!).
   - Add sparse interned runtime `StateAttrs` (`SparseSecondaryMap<NodeId, SmallVec<[(AttrKeyId, AttrValId, AttrChannel); 4]>>`) on `UiTree` so controllers can project `data-side`, `data-align`, `data-orientation`, `data-highlighted`, `data-dirty`, `data-touched`, `data-popup-open`, `data-override`, `data-keyframe` with **per-channel ownership** (preventing Tooltip + Popover sharing a trigger from clobbering each other's attributes) and single-node `[data-*='...']` selector matching invalidating only the affected node.

## 2. Linear-Safe Perceptual Color Algebra (`crates/fret-data/src/expr/ops.rs`)
Breaking pre-1.0 fix obeying [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md) §2:
- `alpha(color, factor)`: strictly multiplicative (`color.a * clamp(factor, 0.0, 1.0)`), rejecting non-finite factors.
- `with_alpha(color, abs)`: assigns absolute opacity (`clamp(abs, 0.0, 1.0)`).
- `mix(a, b, t)`: clamp `t` to `[0.0, 1.0]`, convert straight linear `Color` endpoints to OKLab, premultiply `(L, a, b)` by each endpoint's alpha, interpolate premultiplied components and alpha, unpremultiply when resulting alpha `> 0.0` (canonical zero-alpha transparent when `== 0.0`), convert back to straight linear RGB (transparent red + opaque blue at `0.5` -> half-transparent blue with zero red fringe).
- `lighten(color, delta)` / `darken(color, delta)`: adjust OKLCH lightness `L` by normalized delta in `[0.0, 1.0]`, preserving hue/alpha and cleanly mapping out-of-gamut colors back to linear RGB.
- Update existing `crates/fret-data/tests/expr.rs` tests and add explicit translucent/zero-alpha/HDR test cases.

## 3. Composable Templates (`class` Concat, `slot merge-props`, Lexical `provide`/`consume`)
1. **Multi-wrapper `class` accumulation**: Accumulate and deduplicate `class` lists across nested wrapper templates cleanly.
2. **Zero-wrapper `slot ... merge-props` (`crates/fret-data/src/patch/expand.rs`)**:
   - Merge outer trigger/part `role`, `aria-*`, `data-*`, deduplicated `class`, and ordered action handlers directly onto a single projected child element (zero double `<button>` wrappers).
   - Empty slots render fallback content; multiple projected roots produce a static compile/mount diagnostic; single-winner `bind:` write ownership is preserved.
3. **Compile-time Lexical `provide` / `consume` & Compound Namespaces**:
   - Generalize `$self.checked` into compile-time lexical `provide "<name>" "{expr}"` / `consume "<name>"` resolved to `PathId`s at expansion time (default read-only, explicit write export opt-in; projected slots retain caller scope; missing provider diagnoses cleanly; zero runtime ancestor walks).
   - Support compound template namespaces (`Dialog.Root` / `Dialog.Trigger` / `Dialog.Popup`), `on` block forwarding across `use`, template-scoped `computed`, and static compile-time checks for `for` item types, `param required`, and valid `slot` names.

## 4. Motion Lifecycle (`:starting`/`:ending`, Stagger, Multi-Track, Playback) & Full Placement Projection
1. **1-Frame `:starting` / `:ending` Transitions**:
   - Set `PseudoState::STARTING` on initial mount frame and clear on next tick (driving symmetric entrance transitions from a single `transition` rule), and `PseudoState::ENDING` / `EXITING` during exit animations with mid-flight reversal continuity.
2. **Dynamic Stagger, Multi-Track Animations & Playback Control**:
   - Allow expression-bound `animation-delay` (e.g. `"{index * 35}ms"`), multiple concurrent named animation tracks per node, and `pause` / `resume` / `seek` / `playback_rate` controls (all driven by caller `dt`).
3. **Full Anchor Placement Projection (`crates/fret-core/src/behaviors/placement.rs`)**:
   - Project resolved `side`, `align`, `ArrowLayout { offset, edge }`, and `available_size` (`--available-width` / `--available-height`) onto popup nodes via `StateAttrs` (`data-side`, `data-align`, `data-popup-open`) and dynamic `transform-origin`.

## 5. Generation-Guarded Anti-ABA `VirtualRowPool` (`fret-data`)
- Build a unified persistent **`VirtualRowPool`** in `fret-data` keeping `K` retained template sub-mounts with fixed `NodeId`s and fixed local `PathId`s, rebinding row data in place across scrolling with **zero unmount/remount churn** (retiring `style-prototype` hacks).
- **Mandatory Anti-ABA & Identity Retirement Protocol**:
  - Each pooled slot tracks `(slot_id, generation: u32, current_key: RowKey)`.
  - On rebind from key A to key B: (1) retire active captures, text drafts, drags, command snapshots, and `active_descendant` on slot; (2) revoke A's semantic mapping and rotate external AccessKit `AccessId`s; (3) increment `generation`; (4) batch-update row `PathId`s and project B's state/semantics.
  - Any late `SetPath`, drop target, or command snapshot carrying stale `(slot_id, old_generation)` is rejected cleanly so recycled local `PathId`s never corrupt row B.

## 6. Governance, Sandbox, Serialization & Test Harnesses (`fret-data`, `kits/fret-test`)
- Host-configurable `$env.bp` breakpoint thresholds (`sm`/`md`/`lg`/`xl`).
- `#[derive(Serialize, Deserialize)]` on `PatchOp` (for network/MCP/replay tooling).
- Prefix allowlists + style/keyframe limits in `SandboxPolicy`, and move sandbox tag capability bits onto `CustomTagSpec::sandbox_tag` (purging hardcoded widget tag names from `crates/fret-data/src/sandbox.rs:125` and `patch/style.rs:796`!).
- `DataStore` serializable snapshot/hydrate for host/local paths (skipping `PathPrivacy::Secret`).
- Reverse schema-effectiveness contract test (every property in `schema.rs` must have a proven runtime effect or diagnostic!) and `FretTester::check_layout_anomalies()` (zero-size visible nodes, unexpected clipping/overflow/truncation).
- Add a **mounted + controller retained-bytes & warmed-alloc benchmark baseline** alongside `authored_tree_heap.rs`.

## Acceptance Criteria
- Unit tests for `@layer` order, specificity without `state_priority` MSB, caller-class precedence, single-node `:not(...)`, `PseudoState` `u32`, channel-isolated `StateAttrs` (Tooltip + Popover on same node).
- Unit tests for multiplicative `alpha()`, `with_alpha()`, premultiplied OKLab `mix()` (transparent red + opaque blue = half-transparent blue), OKLCH `lighten()`/`darken()`.
- Unit tests for multi-wrapper `class` concat, `slot ... merge-props` (single root, empty fallback, multi-root diagnostic, preserved `bind:`), lexical `provide`/`consume` (nested same-type isolation + caller slot scope), `:starting`/`:ending` reversible transitions, multi-track & playback controls, and full `PlacedLayer` projection.
- Stress test for `VirtualRowPool` (10k logical rows, `<= 32` resident slots, `0` sub-mount recreations during continuous scroll, stale `generation` `SetPath` rejected cleanly, AccessKit `AccessId` rotated).
- Zero hardcoded widget tag names remaining in `fret-data`; `authored_tree_heap <= 8.35 MB` + new mounted baseline recorded; all 4 mandatory checks + `wasm32-unknown-unknown` green.
