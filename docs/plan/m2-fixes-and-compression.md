# Plan `M2-Fix`: M2 Code-Review Fixes, Layering Cleanup & LOC Compression

- **Status**: `[NEXT]` (blocks `M2` sign-off and `M3` start)
- **Owning ADRs**: [ADR-0001](../adr/0001-hostless-topology-and-budgets.md), [ADR-0002](../adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](../adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0005](../adr/0005-incremental-layout-text-ime-and-a11y.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md)
- **Target Files**:
  - `crates/fret-core/src/{value.rs,input.rs,tree.rs,layout.rs,text.rs,paint.rs,lib.rs}`
  - `crates/fret-core/tests/` (extracted public-API integration tests)
  - `crates/fret-data/src/{value.rs,blueprint.rs,expr.rs,store.rs,patch.rs,asset.rs,lib.rs}`
  - `crates/fret-data/tests/` (extracted public-API integration tests)
  - `crates/fret-render/src/types.rs` (only if `Rect::contains` is tightened for empty rects)
  - `crates/fret-wgpu/{src/renderer.rs,benches/local_update_10k.rs,examples/embedded_3d_sandbox.rs}` (only if re-export paths change)

---

## Why This Unit Exists

`M2` (`fafab26`) passes all 56 tests and checks, but deep code review uncovered:
1. **7 `[P0]` correctness / memory-leak / perf bugs** across `fret-core` and `fret-data`;
2. **An urgent LOC budget ceiling in `fret-data` (`4,991 / 5,000` LOC = 99.8%)**, leaving only 9 lines for `M3` (`macros.rs`, `MountDelta`) and `M6` (`PatchOp` sandbox), plus ~160 LOC of `fret-data`-only types parked inside `fret-core/src/input.rs`.

Because Fret is pre-release, refactor cleanly without backwards-compatibility shims.

---

## Deliverables

### 1. Fix All 7 `[P0]` Bugs

1. **Compound subtree `opacity` in `extract_draw_list` (`crates/fret-core/src/paint.rs`)**:
   - Maintain a reusable `opacity_stack: Vec<f32>` in `PaintScratch` (0 steady-frame allocs) with subtree scope exit (`PopOpacity` / `PopScope`) so `effective_opacity = parent_opacity * sanitize(local_opacity)` (clamping `NaN` to `0.0` via `0.0_f32.max(v).min(1.0)`).
   - Skip emitting draws (and child subtree work when appropriate) when `effective_opacity == 0.0`.
2. **Unify clipping across `layout`, `hit_test`, and `paint` (`crates/fret-core/src/{tree.rs,paint.rs,layout.rs}`)**:
   - Add `NodeStyle::clips_children(&self) -> bool { self.clip_children || self.overflow != Overflow::Visible }`.
   - Use it consistently in `paint.rs` (`PaintScratch::order`), `tree.rs` (`set_style` `order_changed` & `hit_test`), and `layout.rs` so `scroll_view` and `overflow="hidden"|"clip"|"scroll"` clip painted children just as they clip layout and hit-testing.
3. **Fix KDL literal over-coercion for text strings & `locale="es"` (`crates/fret-data/src/blueprint.rs`)**:
   - In `literal_string`, require at least one ASCII digit (`number.bytes().any(|b| b.is_ascii_digit())`) before interpreting unit suffixes so `"es"`, `"ems"`, `"-s"`, `".%"` never mis-parse as broken durations/lengths.
   - Gate hex/unit/duration coercion strictly to style/token/theme/keyframes/state/numeric fields — **never** coerce text content (`value`, `text`, `label`, `font-family`, `locale`, `haptic`, or positional args of `text`/`button`/`text_input`), so `text value="50%"`, `text "#1"`, `button label="#ff0000"`, `text value="10s"`, and `locale="es"` all preserve their exact string value.
4. **Fix `CompiledExpr` quoted interpolations & whitespace preservation (`crates/fret-data/src/expr.rs`)**:
   - Split bare-expression compilation (`compile_expr` for `computed`, `if`, `for in`, `bind:`) from template interpolation (`compile_template` for text/string props) so `"'{player.name}'"` and `"\"{player.name}\""` interpolate cleanly instead of silently becoming literal strings.
   - Only unwrap a single `{expr}` when `prefix.is_empty() && suffix.is_empty()` (never `.trim().is_empty()`, preserving intentional spaces in `" {name} "`).
5. **Eliminate `for`/`use` `DataStore` `PathId` leaks & 60fps `use`-prop full-tree re-expansion (`crates/fret-data/src/patch.rs`)**:
   - For `use "<Template>" prop="{expr}"`, bind template parameter names in `Scope` directly to the caller's `CompiledExpr`/literal instead of calling `self.evaluate` + inserting into `self.watched` (so dynamic prop changes update only the bound leaf via normal `DataStore::flush` with **zero re-expansion and zero `draft()` clone**).
   - For `for` row fields (`row.label`, `row.hp`), avoid interning unbounded permanent `@group.*` `PathId`s in `DataStore` (substitute row literals directly on `for` expansion or store row-scoped values on the mounted row without polluting `DataStore::interner`).
   - Explicitly reject `bind:*` targeting a `for` loop variable with a clear `BlueprintError`.
6. **Prevent dropped pseudo-state updates across `clear_dirty()` (`crates/fret-core/src/tree.rs`, `crates/fret-data/src/patch.rs`)**:
   - Add a dedicated `pseudo_dirty` queue on `UiTree` (mirroring `finished_editing`, untouched by `clear_dirty()`) drained by `MountedBlueprint::flush()` so `:hover`/`:active`/`:focus` cascade updates never get lost if `clear_dirty()` runs first.
7. **Eliminate double binding evaluation on mount / reload / `refresh_node` (`crates/fret-data/src/{patch.rs,store.rs}`)**:
   - Allow `DataStore::replace_bindings` to accept pre-applied `Option<UiValue>` seeds so already-written values populate `binding.previous` without enqueueing redundant `binding_work` for the immediately following `store.flush(tree)`.

---

### 2. Fix `[P1]` Correctness & Steady-Frame Performance Issues

- **`fret-core`**:
  1. Add `SafeEdge::{InlineStart, InlineEnd}` (`"safe-start"` / `"safe-end"` in `blueprint.rs`), thread `Direction` into `Length::length_percentage` / `length_auto`, and mirror `InlineStart`/`InlineEnd` against `safe_area.{left, right}` in RTL.
  2. Fix `dispatch_click` (`tree.rs`): abort bubbling if ANY ancestor has `PseudoState::DISABLED` (not just the hit leaf), and call `set_focus` ONLY on the nearest focusable ancestor.
  3. Fix `UiTree::apply_property` (`tree.rs`, `text.rs`): mutate fields **in place** without cloning `NodeStyle` (avoiding per-frame Grid `Vec` heap allocs), reuse `SmolStr::from(Arc::clone(value))` after comparing strings, return immediately on no-op, allow `UiValue::Null` to clear physical edge overrides (`padding-left`, etc.) / `locale` / `tab-index`, and support `Length::Rem` on `font-size` (or resolve cleanly via `root_font_size`).
  4. Fix dirty & hit-test invariants: `style_mut` marks `DirtyFlags::ALL`; `remove_subtree` prunes dead `NodeId`s from `dirty_queue` and `finished_editing` (and `set_kind` clears `editing` when leaving `Text`); `set_pseudo_state` checks `changed = state ^ previous` before marking `A11Y`; `hit_test` ignores `0x0` unrendered nodes (`width > 0.0 && height > 0.0`); add `EdgeInsets::ZERO`; avoid cloning `TextStyle` per label per frame in `resolve_text_style` (pass borrowed direction/locale into `TextShaper::prepare` / `shape_glyph_runs`) and deduplicate `CachedTextLayout::matches(...)`.
- **`fret-data`**:
  1. Allow digits after `-`/`.` inside `{...}` token references in `expr.rs` so `{$color-500}` and `{$space.2}` parse as tokens (not subtraction).
  2. Settle `computed` before evaluating `state` initializers in `Program::install`, and reject duplicate `state` + `computed` names on the same path.
  3. Upgrade style cascade specificity to count `(id, class_count, tag, pseudo_count)` so `.btn:hover:active` beats `.btn:hover`; reject malformed selectors (`style ".a .b"`, `style "#"`); preserve shorthand (`padding`/`margin`/`inset`) vs longhand tier ordering so base `padding-top` never clobbers `:hover { padding 8; }`; validate subtree `theme="..."` against declared themes.
  4. Propagate `fallback` into `Localize` segments inside `Format`; resolve relative `AssetUri` on `font`/`image`/`src`/`cue-*`; reject empty `t("")`, whitespace-only `AssetUri`, and `./@pkg/...` relative-to-package promotion; poll all sibling `Pending` imports in `load_blueprint` before returning `Ok(false)`; reject valueless tokens inside `theme { ... }`; fix aliased `extract_manifest` `read_paths`.
  5. Stop keying `Program::expressions` by `SourceSpan` (key by AST node/entry index so programmatic `M6` `PatchOp` blueprints with default spans never collide).

---

### 3. Clean Layering & Aggressive LOC Compression

- **Layering**:
  - Move `PathInterner`, `ValueKind`, `UiValueCodec`, `ValueKey`, and `ValueKeyError` (~160 LOC) out of `fret-core::input` back to `fret-data::value` (with consistent re-exports).
  - Split `PathId` and `UiValue` into `crates/fret-core/src/value.rs` so `crates/fret-core/src/input.rs` stays focused for `M3`.
- **Compression targets (checked by `python3 tools/check_boundaries.py`)**:
  - Move public-API inline tests out of `crates/fret-data/src/*.rs` (~780 LOC) to `crates/fret-data/tests/` and out of `crates/fret-core/src/*.rs` (~550 LOC) to `crates/fret-core/tests/` (keep debug-mode `hot_reload_of_500_nodes` fast, < 0.3s total `fret-data` test time, while strengthening assertions on mutated width, `HOVERED`/`ACTIVE` + `Host` state preservation, and structural insert/reorder).
  - Compress `fret-data/src/` production code: extract shared `stage_transaction(...)` & `Scope::child(...)` in `patch.rs`, replace custom `RankQueue` (`[Vec; 33]`) with `BinaryHeap<Reverse<(u32, PathId)>>` and derive `Clone` on `StoreState` in `store.rs`, share `is_system_token`, deduplicate numeric ops in `expr.rs`, and tighten `blueprint.rs` unit parsing.
  - **Hard LOC Targets after `M2-Fix`**:
    - `fret-data/src/`: **`≤ 3,600 / 5,000 LOC`** (down from `4,991`, freeing ≥ 1,400 LOC for `M3` + `M6`)
    - `fret-core/src/`: **`≤ 2,900 / 6,000 LOC`** (down from `3,607`, freeing ≥ 3,100 LOC for `M3`–`M5`)

---

## Acceptance Gate

1. Focused regression tests covering every `[P0]` and `[P1]` fix above (subtree `opacity` compounding + `NaN`, `overflow="scroll"`/`"hidden"` paint clipping, `locale="es"` + `text value="50%"` + `text "#1"`, `"'{name}'"` + `" {name} "`, `use` dynamic prop zero re-expansion + `for` zero `PathId` leak + `bind:` on loop var rejected, `clear_dirty()` before `mounted.flush()` pseudo-state cascade, single binding evaluation per mount/reload, RTL `SafeEdge::InlineStart`/`InlineEnd`, disabled ancestor click blocking, `{$color-500}`, `.btn:hover:active` specificity, shorthand vs longhand hover override, 0-alloc `DataStore::flush -> apply_property` on Grid node).
2. All 4 required checks + `wasm32-unknown-unknown` pass, with `fret-data ≤ 3,600 LOC` and `fret-core ≤ 2,900 LOC`.
3. Once green, mark `M2` and `M2-Fix` `[DONE]` in `docs/development-plan.md`.
