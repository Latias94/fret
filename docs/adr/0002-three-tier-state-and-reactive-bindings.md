# ADR-0002: Three-Tier State, Static-DAG `CompiledExpr` & `UiAction`

- **Status**: Partially Superseded by [ADR-0014](./0014-declarative-cascade-color-algebra-rendering-and-scoped-context.md) (style cascade precedence & color algebra) and [ADR-0013](./0013-modular-layering-skin-agnostic-contracts-and-portable-core.md) (numeric LOC cap)
- **Date**: 2026-11-28
- **References**: `repo-ref/vercel-ui/packages/core/src/foundation/kernel/{store,selects,live,change,details}.ts`, `repo-ref/json-render/packages/core/src/`, `repo-ref/nsh/crates/nsh-core/src/reactive.rs`, `repo-ref/slint/internal/interpreter/api.rs`, `repo-ref/Avalonia/src/Avalonia.Base/Data/`

## Context

Closure-heavy reactive models (`Rc<dyn Fn>`, generic `Entity<V>` callback trees, `Pin<Rc<Property>>` with `unsafe` vtables) introduce generic/compile bloat, borrow-checker friction, or broken hot-reload. Conversely, naive path stores glitch on diamond dependencies, rely on typo-prone raw strings in Rust, and over-dirty 10k-row lists whenever a single `selected_id` changes.

## Decision

### 1. Three-Tier State Split (Zero Separate Signal Runtime)
1. **Host / Domain State (`DataStore`, `PathOrigin::Host`)**: Dense `Vec<UiValue>` indexed by interned `PathId(u32)`. `DataStore::set` suppresses no-op writes via `PartialEq`.
2. **UI-Local & Token State (`DataStore`, `PathOrigin::Local` & `PathOrigin::Token`)**:
   - Every mount has a distinct `MountId`. `state` and `computed` compile into mount-local paths. Authored `tokens` and theme overrides also belong to the mount. Reload preserves compatible state and unmount resets its values. The origin and privacy of an existing path are respected when resolving a declaration.
   - Design tokens and shared system tokens such as `$env.bp`, `$locale.rev`, and `ui.input.device` use `PathOrigin::Token` and stay out of host Undo drains.
3. **Transient Widget State (`UiTree` SoA `SecondaryMap` columns)**: Hover, press, focus, scroll offsets, `TextEditState` (draft text, caret, IME preedit, `is_editing`), `PseudoState`, sparse `Transform2d`, and fold flags live exclusively in `UiTree`, never in `DataStore`.
   - Style precedence stack (4 compact tiers): `BaseStyle < Inline/BoundProp < StateRule (:hover/:active/:focus/:disabled/:drag-over) < ActiveTransition`.
   - Visual-only transient updates (`hovered`, `opacity`, `transform`, active drag offsets) set only `DirtyFlags::PAINT` (plus `HIT` for transforms) and skip `taffy` layout (inspired by `vercel-ui`'s `live` vs structural split).

### 2. Zero-Bloat Typed Rust Ergonomics (`PathKey<T>`, `UiValueCodec`, `ActionInterner`)
- `#[repr(transparent)] pub struct PathKey<T>(PathId, PhantomData<fn() -> T>)` provides compile-time type safety over `PathId(u32)` with zero runtime cost and zero proc-macro dependencies in core.
- A closed `UiValueCodec` trait + `ValueKind` discriminant maps Rust primitives (`bool`, `i32`/`i64`, `f32`/`f64`, `[f32; 2..=4]`, `Color`, `Length`, `SmolStr`/`Arc<str>`, `TextureId`) cleanly to `UiValue` via `DataStore::key<T>`, `set_typed`, and `get_typed`.
- `extern` contracts apply to shared host paths. A mount rejects conflicting declarations and retains a reference to each active contract through unmount. `try_key`, `set`, and `set_typed` enforce the declared kind. `bind:*` and action routing enforce `read-only` across mounts.
- `ActionInterner` interns action names into `ActionId(u32)` cleanly; `UiBlueprint::extract_manifest()` exports every read/write path, action, template, and asset reference with `SourceSpan` so mismatches fail fast at mount/reload/test time (and optionally power a thin downstream `fret-bindgen` handle generator without AOT UI-tree codegen).

### 3. Static-DAG `CompiledExpr` & Glitch-Free Frame Flush
Because `.fret` templates and `UiSchema` rows are declarative, binding dependencies are statically known at mount time (zero thread-local tracking, zero closures):
- `{...}` expressions compile once into `CompiledExpr`:
  - `Direct(PathId)` (zero-overhead fast path),
  - `Format { segments, args }` (reusable scratch `String`, zero steady-frame allocs),
  - `StackOps { ops: SmallVec<[ExprOp; 8]>, deps: SmallVec<[PathId; 4]> }` (compact RPN ops: `+ - * / % == != < <= > >= && || ! ?: clamp min max round`),
  - `Localize { key, attr, args, fallback }` (subscribes to `$locale.rev` + arg `PathId`s, evaluates into a reusable scratch buffer via hostless `Localizer`; see [ADR-0008](./0008-theming-i18n-assets-and-sandbox.md)).
- `computed` derived paths store static topological `rank = 1 + max(dep.rank)` (cycle-checked on registration).
- Before layout, `DataStore::flush(&mut UiTree)`:
  1. Evaluates dirty `Derived` paths in ascending `rank` order (strictly topological, zero diamond glitches) with equality cutoff (no downstream propagation when recomputed value equals old).
  2. Drains binding work and marks exact `DirtyFlags` for `tree.id()` only. The first flush settles shared derived writes and queues their changed readers in every subscribed tree. Each tree retains its own pending selector changes until it flushes.
- **Tree and mount partitioning.** Each `TreeId` owns its node reverse links, binding slots, readers, and work queues. A mounted flush drains only its entries in that tree. A mount requires the `StoreId` that created its paths. `remove_tree` releases a retired tree's subscription partition.
- The store owns active properties and pending deltas for each `MountToken`. Read properties and drain deltas through the owning store. Unmount removes the mount's structural watchers and pending work. `RemovalCursor` lets each owner prune retired node IDs at its own pace without waiting on a channel.
- **Local structural work.** Write notifications mark structural readers by path. Runtime flow refreshes and token updates work against live store values with a touched-path journal. Hot-reload validates before publishing subscription changes and restores touched store state on failure. Replacing computed definitions sorts only the computed subgraph.
- Shared `ui.input.device` and `$env.reduced-motion` values follow the latest input activity and motion preference revision. A newly mounted idle tree preserves the last active settings.
- **Selector costs**. A write checks the path index once per subscribed tree. Each affected tree looks up the previous and current `ValueKey` buckets in `O(1)` and visits their `k` readers in `O(k)`. Subsequent stages pay for the affected Taffy layout, clip-culled draw extraction, and GPU uploads independently.
- **Reverse unsubscribe**. Per-node reverse indices support swap-removal in time proportional to the node's subscriptions and expression dependencies.

### 4. Unified Two-Way Bindings, `UiAction` Enum & Separate `UiCue` Queue
- One-way `value="{x}"` vs two-way `bind:value="{transform.pos.x}"` with optional `commit="change|blur|enter|session"` (`Avalonia`).
- **Read gating**: Incoming `DataStore` updates skip writing back into a node while `TextEditState::is_editing` is active.
- **Write path**: All user commands emit a single canonical `UiAction` enum (no legacy flat-struct compat wrapper) tagged with `ChangeSource` (`Mouse | Touch | Pen | Ray3D | Gamepad | Keyboard | Programmatic | Agent`) and `EditPhase` (`Begin | Live | Commit | Cancel`) (`vercel-ui`):
  - `UiAction::Trigger { source, action, payload, source_kind, seat, surface, tx, point, command_context }` carries an optional authored `UiValue` argument independently of its action ID.
  - `UiAction::SetPath { source, path, mode, phase, source_kind, seat, surface, tx, channel }` carries `EditMode::Absolute` or `EditMode::RelativeDelta`.
  - `UiAction::DragDrop`, `UiAction::DragEnd`, `UiAction::DragCancel`, and `UiAction::ExternalFileDrop`.
- `PathOrigin::Local` writes auto-apply inside `fret-data` before host drain; `PathOrigin::Host` writes are drained once per frame by the host engine, enabling single-transaction Undo/Redo coalescing (`Begin..Live..Commit`) and canonical clamping with zero echo loops.
- Non-command audio/haptic cues (`cue-hover`, `cue-click`, etc.) drain via a separate `UiTree::drain_cues()` queue ([ADR-0007](./0007-unified-input-focus-keymaps-and-dnd.md)) so sensory feedback never pollutes Undo/Redo or game-command logs.

## Consequences

- Entire reactive + typed handles + expression + binding core stays hostless in `fret-data` with zero `unsafe` and zero proc-macros (per-crate LOC caps retired by [ADR-0013](./0013-modular-layering-skin-agnostic-contracts-and-portable-core.md)).
- Native sandbox safety for WASM plugins (`extism`), game mod scripts, and AI streaming UI patches.
