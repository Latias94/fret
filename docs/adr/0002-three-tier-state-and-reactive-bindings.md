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
   - `.fret` templates declare `state "tab" "scene"` compiled into scoped `PathId`s (`PathOrigin::Local`, prefixed by `MountId` when supplied). Local state survives compiler-free in-place hot-reload. Use distinct mount namespaces for independent local, computed, and token declarations in a shared store.
   - Design tokens (`tokens` / `theme`), responsive environment variables (`$env.vw`, `$env.vh`, `$env.safe-*`, `$env.bp`, `$env.reduced-motion`), locale revision (`$locale.rev`), and active input device (`ui.input.device`) live in `PathOrigin::Token` (excluded from host Undo drains).
3. **Transient Widget State (`UiTree` SoA `SecondaryMap` columns)**: Hover, press, focus, scroll offsets, `TextEditState` (draft text, caret, IME preedit, `is_editing`), `PseudoState`, sparse `Transform2d`, and fold flags live exclusively in `UiTree`, never in `DataStore`.
   - Style precedence stack (4 compact tiers): `BaseStyle < PseudoState (:hover/:active/:focus/:disabled/:drag-over) < Inline/BoundProp < ActiveTransition`.
   - Visual-only transient updates (`hovered`, `opacity`, `transform`, active drag offsets) set only `DirtyFlags::PAINT` (plus `HIT` for transforms) and skip `taffy` layout (inspired by `vercel-ui`'s `live` vs structural split).

### 2. Zero-Bloat Typed Rust Ergonomics (`PathKey<T>`, `UiValueCodec`, `ActionInterner`)
- `#[repr(transparent)] pub struct PathKey<T>(PathId, PhantomData<fn() -> T>)` provides compile-time type safety over `PathId(u32)` with zero runtime cost and zero proc-macro dependencies in core.
- A closed `UiValueCodec` trait + `ValueKind` discriminant maps Rust primitives (`bool`, `i32`/`i64`, `f32`/`f64`, `[f32; 2..=4]`, `Color`, `Length`, `SmolStr`/`Arc<str>`, `TextureId`) cleanly to `UiValue` via `DataStore::key<T>`, `set_typed`, and `get_typed`.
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
- **Tree partitioning**. `TreeId` is process-unique and identifies the owner of a `NodeId`. Each partition owns node reverse links, binding slots, readers, and work queues. Path values, both interners, the DAG, and the localizer are shared. Unmounting releases the mount's subscriptions and declarations. Shared computed and token declarations retain their values while another mount uses them. `remove_tree` releases a retired tree's subscription partition.
- Shared `ui.input.device` and `$env.reduced-motion` values reflect each tree's first sync and later changes to its device or motion preference. Repeatedly flushing idle trees does not republish their settings.
- **Selector costs**. A write checks the path index once per subscribed tree. Each affected tree looks up the previous and current `ValueKey` buckets in `O(1)` and visits their `k` readers in `O(k)`. Subsequent stages pay for the affected Taffy layout, clip-culled draw extraction, and GPU uploads independently.
- **Reverse unsubscribe**. Per-node reverse indices support swap-removal in time proportional to the node's subscriptions and expression dependencies.

### 4. Unified Two-Way Bindings, `UiAction` Enum & Separate `UiCue` Queue
- One-way `value="{x}"` vs two-way `bind:value="{transform.pos.x}"` with optional `commit="change|blur|enter"` (`Avalonia`).
- **Read gating**: Incoming `DataStore` updates skip writing back into a node while `TextEditState::is_editing` is active.
- **Write path**: All user commands emit a single canonical `UiAction` enum (no legacy flat-struct compat wrapper) tagged with `ChangeSource` (`Mouse | Touch | Gamepad | Keyboard | Programmatic | Agent`) and `EditPhase` (`Begin | Live | Commit | Cancel`) (`vercel-ui`):
  - `UiAction::Trigger { source, action, source_kind }`
  - `UiAction::SetPath { source, path, value, phase, source_kind }`
  - `UiAction::DragDrop { source, target, payload, zone, source_kind }` (M4)
- `PathOrigin::Local` writes auto-apply inside `fret-data` before host drain; `PathOrigin::Host` writes are drained once per frame by the host engine, enabling single-transaction Undo/Redo coalescing (`Begin..Live..Commit`) and canonical clamping with zero echo loops.
- Non-command audio/haptic cues (`cue-hover`, `cue-click`, etc.) drain via a separate `UiTree::drain_cues()` queue ([ADR-0007](./0007-unified-input-focus-keymaps-and-dnd.md)) so sensory feedback never pollutes Undo/Redo or game-command logs.

## Consequences

- Entire reactive + typed handles + expression + binding core fits cleanly inside `fret-data`'s 5,000 LOC cap with zero `unsafe` and zero proc-macros.
- Native sandbox safety for WASM plugins (`extism`), game mod scripts, and AI streaming UI patches.
