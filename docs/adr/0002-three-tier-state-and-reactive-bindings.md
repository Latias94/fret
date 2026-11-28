# ADR-0002: Three-Tier State, Static-DAG `CompiledExpr` & `UiAction`

- **Status**: Accepted
- **Date**: 2026-11-28
- **References**: `repo-ref/vercel-ui/packages/core/src/foundation/kernel/{store,selects,live,change,details}.ts`, `repo-ref/json-render/packages/core/src/`, `repo-ref/nsh/crates/nsh-core/src/reactive.rs`, `repo-ref/slint/internal/core/properties.rs`, `repo-ref/Avalonia/src/Avalonia.Base/Data/`

## Context

Closure-heavy reactive models (`Rc<dyn Fn>`, generic `Entity<V>` callback trees, `Pin<Rc<Property>>` with `unsafe` vtables) introduce generic/compile bloat, borrow-checker friction, or broken hot-reload. Conversely, naive path stores glitch on diamond dependencies and over-dirty 10k-row lists whenever a single `selected_id` changes.

## Decision

### 1. Three-Tier State Split (Zero Separate Signal Runtime)
1. **Host / Domain State (`DataStore`, `PathOrigin::Host`)**: Dense `Vec<UiValue>` indexed by interned `PathId(u32)`. `DataStore::set` suppresses no-op writes via `PartialEq`.
2. **UI-Local State (`DataStore`, `PathOrigin::Local`)**: `.fret` templates declare `state "tab" "scene"` compiled into scoped `PathId`s inside the exact same `DataStore`. Local state automatically survives 0ms `.fret` hot-reload with zero extra runtime.
3. **Transient Widget State (`UiTree` SoA `SecondaryMap` columns)**: Hover, press, focus, scroll offsets, `TextEditState` (draft text, caret, IME preedit, `is_editing`), and fold flags live exclusively in `UiTree`, never in `DataStore`.
   - Style precedence stack (4 compact tiers): `BaseStyle < PseudoState (:hover/:active/:focus) < Inline/BoundProp < ActiveTransition`.
   - Visual-only transient updates (`hovered`, `highlighted`, active drag offsets) set only `DirtyFlags::PAINT` and skip `taffy` layout (inspired by `vercel-ui`'s `live` vs structural split).

### 2. Static-DAG `CompiledExpr` & Glitch-Free Frame Flush
Because `.fret` templates and `UiSchema` rows are declarative, binding dependencies are statically known at mount time (zero thread-local tracking, zero closures):
- `{...}` expressions compile once into `CompiledExpr`:
  - `Direct(PathId)` (zero-overhead fast path),
  - `Format { segments, args }` (reusable scratch `String`, zero steady-frame allocs),
  - `StackOps { ops: SmallVec<[ExprOp; 8]>, deps: SmallVec<[PathId; 4]> }` (compact RPN ops: `+ - * / % == != < <= > >= && || ! ?: clamp min max round`).
- `computed` derived paths store static topological `rank = 1 + max(dep.rank)` (cycle-checked on registration).
- Once per frame before layout, `DataStore::flush(&mut UiTree)`:
  1. Evaluates dirty `Derived` paths in ascending `rank` order (strictly topological, zero diamond glitches) with equality cutoff (no downstream propagation when recomputed value equals old).
  2. Patches subscribed `BindingTarget { node, prop, expr }` with exact `DirtyFlags`.
- **O(1) Value-Indexed Selector Fanout** (`vercel-ui/selects.ts`): Selection/highlight bindings register in `FxHashMap<PathId, FxHashMap<ValueKey, SmallVec<[NodeId; 2]>>>`. When a value moves `prev -> next`, only the nodes matching `prev` and `next` are dirtied — never all `N` rows.
- **O(k) Reverse Unsubscribe** (`nsh`): Maintain `node_bindings: SecondaryMap<NodeId, SmallVec<[(PathId, u32); 2]>>` with swap-remove back-indices so node removal and hot-reload never scan the full store.

### 3. Unified Two-Way Bindings & `UiAction` Queue
- One-way `value="{x}"` vs two-way `bind:value="{transform.pos.x}"` with optional `commit="change|blur|enter"` (`Avalonia`).
- **Read gating**: Incoming `DataStore` updates skip writing back into a node while `TextEditState::is_editing` is active.
- **Write path**: All user interactions emit serializable `UiAction`s tagged with `ChangeSource` (`Mouse | Touch | Gamepad | Keyboard | Programmatic | Agent`) and `EditPhase` (`Begin | Live | Commit | Cancel`) (`vercel-ui`):
  - `UiAction::Trigger { source, action, source_kind }`
  - `UiAction::SetPath { source, path, value, phase, source_kind }`
- `PathOrigin::Local` writes auto-apply inside `fret-data` before host drain; `PathOrigin::Host` writes are drained once per frame by the host engine, enabling single-transaction Undo/Redo coalescing (`Begin..Live..Commit`) and canonical clamping with zero echo loops.

## Consequences

- Entire reactive + expression + binding core fits in ~1,000 LOC of safe Rust (`fret-data`).
- Native sandbox safety for WASM plugins (`extism`), game mod scripts, and AI streaming UI patches.
