# ADR-0002: Three-Tier State, Static-DAG `CompiledExpr` & `UiAction`

- **Status**: Accepted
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
3. **Transient interaction state (`UiTree` and `BaseRuntime`).** The core `UiTree` owns hover, press, focus, scroll, text-editor state (draft, caret, and IME preedit), pseudo-state, and sparse transforms in SoA columns. `BaseRuntime` owns each controller's `ControlState`, including control drafts, the current accepted value, change source, and edit generation. `DataStore` supplies the bound values.
   - Visual-only transient updates (`hovered`, `opacity`, `transform`, active drag offsets) set only `DirtyFlags::PAINT` (plus `HIT` for transforms) and skip `taffy` layout.
   - Style cascade precedence is owned solely by [ADR-0003](./0003-fret-kdl-grammar-and-hot-reload.md).

### 2. Zero-Bloat Typed Rust Ergonomics (`PathKey<T>`, `UiValueCodec`, `ActionInterner`)
- `#[repr(transparent)] pub struct PathKey<T>(PathId, PhantomData<fn() -> T>)` provides compile-time type safety over `PathId(u32)` with zero runtime cost and zero proc-macro dependencies in core.
- A closed `UiValueCodec` trait + `ValueKind` discriminant maps Rust primitives (`bool`, `i32`/`i64`, `f32`/`f64`, `[f32; 2..=4]`, `Color`, `Length`, `SmolStr`/`Arc<str>`, `TextureId`) cleanly to `UiValue` via `DataStore::key<T>`, `set_typed`, and `get_typed`.
- `extern` contracts apply to shared host paths. A mount rejects conflicting declarations and retains a reference to each active contract through unmount. `try_key`, `set`, and `set_typed` enforce the declared kind. `bind:*` and action routing enforce `read-only` across mounts.
- `ActionInterner` interns action names into `ActionId(u32)`. `UiBlueprint::extract_manifest()` exports every read/write path, action, template, and asset reference with `SourceSpan` so mismatches fail fast at mount, reload, or test time and feed manifest-only handle generators without AOT UI-tree codegen.

### 3. Static-DAG `CompiledExpr` & Glitch-Free Frame Flush
Because `.fret` templates and `UiSchema` rows are declarative, binding dependencies are statically known at mount time (zero thread-local tracking, zero closures):
- `{...}` expressions compile once into `CompiledExpr` with static dependency lists: direct path reads, reusable-buffer formatted strings, bounded stack-evaluated pure expressions, and hostless localization reads subscribing to `$locale.rev` ([ADR-0008](./0008-theming-i18n-assets-and-sandbox.md)).
- `computed` derived paths store static topological `rank = 1 + max(dep.rank)` (cycle-checked on registration).
- Before layout, `DataStore::flush(&mut UiTree)`:
  1. Evaluates dirty `Derived` paths in ascending `rank` order with equality cutoff. Authored `computed` work can stay queued when its only readers are parked or hidden. Live readers, structural readers, and bindings that can reveal a branch keep the work eligible. When a branch becomes visible, pending bindings catch up from the latest values before layout.
  2. Drains binding work and marks exact `DirtyFlags` for `tree.id()` only. The first flush settles shared derived writes and queues their changed readers in every subscribed tree. Each tree retains its own pending selector changes until it flushes.
- **Tree and mount partitioning.** Each `TreeId` owns its node reverse links, binding slots, readers, and work queues. A mounted flush drains only its entries in that tree. A mount requires the `StoreId` that created its paths. `remove_tree` releases a retired tree's subscription partition.
- The store owns active properties and pending deltas for each `MountToken`. Unmount removes the mount's structural watchers and pending work. `RemovalCursor` lets node-removal subscribers prune retired IDs independently. [Lifecycle decision](./0017-retained-sync-invariants-lifecycle-primitives-and-stateful-verification.md)
- **Local structural work.** Write notifications mark structural readers by path. Runtime flow refreshes and token updates work against live store values with a touched-path journal. Hot-reload validates before publishing subscription changes and restores touched store state on failure. Replacing computed definitions sorts only the computed subgraph.
- Shared `ui.input.device` and `$env.reduced-motion` values follow the latest input activity and motion preference revision. A newly mounted idle tree preserves the last active settings.
- **Selector costs**. A write checks the path index once per subscribed tree. Each affected tree looks up the previous and current `ValueKey` buckets in `O(1)` and visits their `k` readers in `O(k)`.
- **Reverse unsubscribe**. Per-node reverse indices support swap-removal in time proportional to the node's subscriptions and expression dependencies.

### 4. Unified Two-Way Bindings, `UiAction` Enum & Separate `UiCue` Queue
- One-way `value="{x}"` vs two-way `bind:value="{transform.pos.x}"` with explicit commit policies (`Change`, `Blur`, `Enter`, and continuous `Session` edits in Rust controllers; authored syntax is documented in [`.fret` language reference](../fret-language-spec.md)).
- **Read gating**: Incoming `DataStore` updates skip writing back into a node while `TextEditState::is_editing` is active.
- **Write path**: All user commands emit a single canonical `UiAction` enum tagged with `ChangeSource` (`Mouse | Touch | Pen | Ray3D | Gamepad | Keyboard | Programmatic | Agent`), `EditPhase` (`Begin | Live | Commit | Cancel`), `SeatId`, `SurfaceOrigin { tree, root }`, and `TransactionId`:
  - `UiAction::Trigger` carries an optional authored `UiValue` argument independently of its action ID alongside an optional captured `CommandContext`.
  - `UiAction::SetPath` carries `EditMode::Absolute` or `EditMode::RelativeDelta` and optional vector `channel`.
  - `UiAction::DragDrop`, `UiAction::DragEnd`, `UiAction::DragCancel`, and `UiAction::ExternalFileDrop`.
- `PathOrigin::Local` writes auto-apply inside `fret-data` before host drain; `PathOrigin::Host` writes are drained once per frame by the host engine, enabling single-transaction Undo/Redo coalescing (`Begin..Live..Commit`) and canonical clamping with zero echo loops.
- Non-command audio/haptic cues (`cue-hover`, `cue-click`, etc.) drain via a separate `UiTree::drain_cues()` queue ([ADR-0007](./0007-unified-input-focus-keymaps-and-dnd.md)) so sensory feedback never pollutes Undo/Redo or game-command logs.

## Consequences

- Reactive bindings, typed handles, expressions, and action queuing remain hostless in `fret-data` with zero `unsafe` and zero UI proc-macros.
- Native sandbox safety holds for WASM plugins, game mod scripts, and AI streaming UI patches.
