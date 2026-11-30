# Plan `W10`: `.fret` Language, Expression Engine, Styling Cascade, Exit Animations, Resilient Hot-Reload/Assets, Localization & `fret-bindgen`

- **Status**: `[PLANNED]`
- **Prerequisite**: `W9-Refactor` (`[DONE]`)
- **Owning ADRs**: [ADR-0002](../adr/0002-three-tier-state-and-reactive-bindings.md), [ADR-0003](../adr/0003-fret-kdl-grammar-and-hot-reload.md), [ADR-0008](../adr/0008-theming-i18n-assets-and-sandbox.md), [ADR-0009](../adr/0009-extension-boundaries-testing-macros-and-ecosystem.md), [ADR-0011](../adr/0011-design-system-ui-state-and-composability.md)
- **Reference Patterns**: `repo-ref/slint`, `repo-ref/RmlUi` (`DataViewDefault.cpp`, `DataExpression.cpp`, `ElementAnimation.cpp`), `repo-ref/tailwindcss`, `repo-ref/bevy_cobweb_ui`, `repo-ref/fluent-rs`

> [!IMPORTANT]
> Execute cleanly `Part 1 -> Part 4` on `main`, landing **one clean, independently verified commit per Part**.

---

## Part 1: `.fret` Type Coercion, Cascade Correctness, Template `param` Defaults, Aliased Tokens & Rich Diagnostics (`fret-data` + `fret-core`)

1. **Fix dynamic color/length coercion & over-eager `state` coercion (`expand.rs`, `blueprint.rs`, `style.rs`)**:
   - Emit property-targeted coercion (or typed expression literals) on `PropertyValue::Bound` so `bg="{is_ready ? '#16a34a' : '#334155'}"`, `width="{compact ? '50%' : '100%'}"`, `font-size="{big ? '1.5rem' : '1rem'}"`, and `use "Badge" tone="#ff0000"` work cleanly at runtime!
   - Stop over-eager string coercion inside untyped `state` declarations so `state "channel" "#general"` and `state "pct" "50%"` parse cleanly as strings (supporting explicit KDL v2 type annotations like `(color)"#123456"`, `(pct)50`, `(ms)180` when typed values are intended).
   - Reject non-finite `#nan`/`#inf` KDL float literals in `blueprint.rs` (preventing endless `NaN != NaN` dirty loops).
2. **Fix reactive `Null` reset & inline vs pseudo-state cascade (`tree.rs`, `text/mod.rs`, `patch/expand.rs`, `patch/style.rs`)**:
   - Define explicit `UiValue::Null` reset semantics in `NodeStyle`, `TextStyle`, and `NodeKind` (and cascade fallback when a higher-tier binding resolves to `Null`) so `bg="{selected ? $accent.subtle : null}"` cleanly resets when `selected` turns `false`.
   - Wire declarative `selected="{...}"` and `checked="{...}"` to `PseudoState::{SELECTED, CHECKED}`; support declarative conditional classes `class:is-selected="{...}"` (finite static selector set, zero full-string re-matching!) and reject non-literal `class`/`id`/`key`/`fallback` instead of silently ignoring them.
   - Order base inline props *before* pseudo-state style rules (or give `:hover`/`:active`/`:focus-visible`/`:selected`/`:disabled` explicit state priority) and fix `Selector::specificity` inversion (`(ids, classes + pseudo_count, tag)`, with `:disabled` taking precedence over `:hover`) + comma-separated selector lists + logical edge overrides clearing prior physical edges (`padding-start` over `padding-left`).
3. **Component Composition & Extensibility: Container `<button>`, Template `param` Defaults, `...rest` Forwarding, Dynamic `class`/Attribute Selectors, Action Forwarding, Mixed Slots & `::part` (`blueprint.rs`, `patch/expand.rs`, `patch/style.rs`, `asset.rs`)**:
   - **Container `<button>`**: allow `button` with children (`button class="app-btn" { icon "save"; text "Save"; text "⌘S" class="kbd"; }`) to spawn a flex container while keeping `button "Save"` as shorthand (eliminating absolute-positioned overlay hacks!).
   - **Explicit template `param` defaults + `...rest` prop forwarding**: declare `param "variant" "default"; param "size" "md"; param "class" "";` inside `template`, bind omitted args to defaults instead of leaking to global `PathOrigin::Host` paths, reject unknown non-rest `use` arg typos, eliminate the `supplied_by_all` heuristic in `extract_manifest`, and support `...rest` forwarding (`use "Button" width="100%" disabled=#true`).
   - **Dynamic `class` interpolation, caller `class` auto-merging & attribute selectors**: evaluate `class="app-btn {class}"` and `class:is-open="{open}"`, auto-merge caller `use "Button" class="my-extra"` onto the template root (applied last so caller overrides win!), and support attribute selectors (`style ".app-btn[variant='outline'][size='sm']"`, `[data-open]`) for clean Coss/CVA-style variants without clobbering `:hover`/`:disabled`.
   - **Dynamic action forwarding (`on-click="{on_click}"`)**: allow `on-*` attributes to bind to string params so reusable components never hardcode a single global action name!
   - **Mixed named + default slots & `has_slot("name")`**: fix `Scope::project_slot` so direct children still project into `slot "default"` alongside named `slot "footer" { ... }` blocks (instead of silently dropping them!), and expose `has_slot("footer")` so compound cards/dialogs omit empty wrapper chrome cleanly.
   - **Cross-namespace `part="..."` / `::part(name)` styling + 2-tier dual-registry token coexistence (`ADR-0011`)**: allow `part="header"` annotations targeted via `::part(header)` across aliased imports; resolve `$token` lexically `[current_namespace::$token, root::$token]` so `import "@fret-ui/app/..." as="app"` and `import "@fret-ui/studio/..." as="studio"` coexist in **one window** keeping independent density/radius/surface tokens (`$app::*` 36px vs `$studio::*` 26–28px) while BOTH react to shared root `$env.color-scheme`; allow `import "themes/dark.fret"` inside `theme "dark" { ... }` (deduplicating diamond imports by canonical `AssetUri`).
4. **Authoring primitives & compiler diagnostics (`blueprint.rs`, `patch/style.rs`, `tree.rs`)**:
   - Expose per-side borders (`border-top-width`, `border-bottom-width`, `border-start-width`, `border-end-width`), per-corner radii (`radius-top-left`..`radius-bottom-right`), `padding-x`/`y` & `margin-x`/`y` shorthands, `align-self` & `grid-template-columns`/`rows`, `else` / `else-if` branches, `when "{$env.bp == 'sm'}"` responsive style blocks, and scoped slots (`slot "cell" item="{cell}"`).
   - Reserve `data-*` for custom host attributes and validate built-in tag names, style properties, and literal enum values at compile time with Levenshtein "did you mean ...?" diagnostics; format errors with `(uri, line, col)` + source snippet + caret + KDL `help` hints and accumulate multiple diagnostics.
5. **Tests**: Spec example `bg="{is_ready ? '#16a34a' : '#334155'}"` renders green/slate dynamically; `state "channel" "#general"` parses as `Str`; `bg="{sel ? $accent : null}"` clears back to transparent; inline `bg` does not clobber `:hover`; omitted `param` uses default without touching global host path or sandbox; `import ... as="ui"` resolves root `$accent.primary`; unknown prop typo emits `(file:line:col)` + hint.

---

## Part 2: Expression Engine Overhaul, Granular `for` Two-Way Bindings, Parameterized `on-*` & Lazy Hidden Subtrees (`fret-data`)

1. **Fix all 5 critical expression flaws & add core authoring primitives (`crates/fret-data/src/expr.rs`)**:
   - Fix `$token-4` lexing hijack (require alpha/underscore after `-` inside `$token` segments so `$font.size-md` works while `{$space.lg-4}` parses as subtraction!) and make kebab-case handling consistent with `import as=` / `state` names.
   - Support dimensioned `Length::Px` / `Length::Rem` arithmetic (`{$space.md * 3}` works whether `$space.md` is `12` or `"12px"`!).
   - Make `t(...)` a first-class expression node supporting nested calls (`{ready ? t('go') : t('wait')}`), full `arg=expr` arguments, and per-call `fallback='...'`.
   - Support `{{` and `}}` literal brace escaping in template strings.
   - Add short-circuit jump opcodes (`JumpIfFalse`, `Jump`) and make `Null` consistently falsy in `? :`, `!`, `&&`, `||` (commutative!).
   - Add `??` (null-coalescing), `len(x)`, `abs`/`floor`/`ceil`/`lerp`, format specifiers (`{val:.2}`, `{count:03}`), `alpha(color, a)` / `mix(c1, c2, t)`, `.x/.y/.z/.w` on `Vec2..4`, and bounds-checked `items[i]` + dotted `for key="meta.id"`.
2. **Granular `for` loops, two-way row bindings, parameterized `on-*` & visibility-aware laziness (`fret-data`)**:
   - Expose loop `index=i`, allow declarative two-way `bind:` on `for` row fields & nested paths, and reconcile single-row field edits without re-expanding untouched rows.
   - Support parameterized `on-*` handlers (`on-click="equip" arg="{row.id}"` + structured `UiAction::Trigger` payload carrying `payload: UiValue`, row key, and event metadata such as pointer button / wheel delta / key modifiers).
   - Defer `flush_bindings` and skip unreferenced `computed` recomputation for `Display::None` subtrees, parked `Tabs`, and closed layers (catching up immediately on reveal); fix `EditPhase::Cancel` on `Local` `CommitPolicy::Session` paths to restore the pre-session snapshot.
3. **Tests**: `{$space.lg-4}` subtracts 4; `{$space.md * 3}` works with `"12px"`; `{ready ? t('go') : t('wait')}` & `{{literal}}` & `??` & `{val:.2}` & `alpha($accent, 0.2)`; `null || true == true`; editable `for` row `bind:value="row.name"` mutates row 3 without re-expanding rows 0..2; `on-click` passes `row.id`; hidden `Display::None` skips binding flushes and catches up on reveal; `Local` `Session` cancel reverts live edits.

---

## Part 3: Exit / Unmount Animations, Real Velocity-Preserving `Spring` & Motion Overhaul (`fret-core/src/behaviors/motion.rs` + `fret-data/src/motion.rs`)

1. **Fix finished one-shot animation hijacking & `motion.active` leak**:
   - Respect `fill="none|forwards|backwards|both"` (default `none` releases property ownership and removes finished players from `self.motion.active`; `forwards` holds value only until superseded by a binding/style update, never permanently silencing `:hover` or reactive bindings!).
   - Prune empty `NodeMotion` entries in `set_animation(id, None)`, and drop finished/snapped reduced-motion spatial players immediately (zero CPU spin).
2. **Real physical velocity-preserving `Spring` + premultiplied color lerp + playback controls**:
   - Separate physical `SpringState { pos, vel, target }` from fixed-duration `0..1` curves: integrate in real seconds `dt`, preserve velocity across mid-flight `retarget`, settle naturally on `|pos - target| < eps && |vel| < eps` (no arbitrary `duration` hard-snap!), and allow omitting `duration` for `spring response damping` in `.fret`.
   - Premultiply RGB by alpha before color interpolation (eliminating dark grey fringes when fading from `TRANSPARENT`).
   - Support `delay`, `iterations`, `direction="alternate"`, `fill`, `origin-x`/`origin-y` (`Transform2d.origin`), and `$token` resolution inside `keyframes`/durations (re-resolving on theme switches).
3. **Declarative Exit / Unmount Animations & `on-animation-end` + opt-in FLIP (`fret-core` + `fret-data`)**:
   - Keep `if`/`for`/closing-layer nodes that declare an `exit` animation/transition alive in an inert (`pointer-events: none`, non-focusable) `Exiting` state until their exit track finishes, then remove/hide them automatically and emit `EventKind::AnimationEnd` / `TransitionEnd`!
   - Add an opt-in paint-only FLIP `layout-transition` helper interpolating `(old_bounds -> new_bounds)` via transform offset without triggering relayout loops.
4. **Tests**: Finished one-shot fade-in does NOT block subsequent reactive `opacity` bindings or `:hover` and drops from `motion.active`; interrupted `Spring` preserves velocity with continuous derivative and settles without hard-snap; transparent-to-white color lerp stays bright (zero dark fringe); closing `if`/`Modal` with `exit` animation plays to completion inertly then unmounts and emits `AnimationEnd`.

---

## Part 4: Resilient Hot-Reload, Non-Crashing Pending Assets, Localization & `fret-bindgen` (`fret-core` + `fret-data` + `fret-host` + `kits/`)

1. **Non-crashing pending/failed assets & `AssetProvider` lifecycle (`paint.rs`, `asset.rs`, `patch/`)**:
   - Treat unloaded `TextureId(0)` / `MaterialId(0)` (or `Option<TextureId>`) as pending in `paint.rs` — skip emitting the GPU draw command (allowing `bg` / `placeholder` / `fallback` to render cleanly!) instead of failing the entire UI frame with `RenderError::MissingTexture`.
   - Return `LoadOutcome::Pending { uris }` from `load_blueprint`, preserve partial dependency graphs on missing transitive imports so creating the missing file triggers hot-reload, support relative `..` resolution inside `AssetUri::resolve_relative` (sandbox-checked *after* canonicalization), and surface released `AssetUri` diffs on `MountedBlueprint::take_delta` / `unmount` + `AssetProvider::release`.
2. **Fix all 4 `[P0]` bugs in `FsAssetProvider` & atlas loader (`crates/fret-host/src/hot_reload/`)**:
   - Switch macOS `notify` backend from `macos_kqueue` (256-FD `EMFILE` bomb!) to FSEvents (or bounded directory-only watcher with explicit `unwatch()` on removal/symlink retarget);
   - Add short debounce + retry queue for Windows `ERROR_SHARING_VIOLATION` and transient 0-byte/`NotFound` atomic-save windows;
   - Fix symlink/atomic-rename TOCTOU race (`open` -> `fstat` -> bounded read with max-byte cap, case-insensitive path matching on macOS/Windows), deduplicate bursty watch events (`O(events + dirty)` not `O(assets * events)`), add `FsAssetProvider::evict`/`retain_active` & `mount_package("@fret-ui/app", path)`;
   - Support trimmed and 90°-rotated sprite atlas frames in `ResourceMap::from_tex_packer` (`hot_reload/atlas.rs`) and 3-slice cap-only sprites.
3. **Localization (`i18n.rs` + `kits/fret-fluent`) & RTL mirroring**:
   - Expose `DataStore::localizer()`, `localizer_mut()`, and `take_localizer()` (plus `.ftl` hot-reload helper);
   - Publish `$locale.dir` (`"ltr"`/`"rtl"`) and `$locale.tag` system tokens, add `:rtl` selector support, and add `mirror-rtl=#true` on `NodeKind::Sprite` (auto-flipping directional icon UVs in RTL);
   - In `kits/fret-fluent`: keep `i64` exact (no `f64` truncation above `2^53`), expose `set_use_isolating`, `add_resource_overriding`, `set_formatter`, and an `on_missing_key` diagnostic callback.
4. **Upgrade `kits/fret-bindgen` CLI & codegen**:
   - Add `--root <dir>`, `--package @pkg=<dir>`, `--entry <Template>`, and `--module` CLI flags;
   - Preserve exact `i32`/`f32` `PathKey` types, reject conflicting `extern`s across imports, distinguish read-only vs writable keys, keep `Paths::intern` signature stable, generate `pub enum Action` + `Actions::decode(&self, ActionId) -> Option<Action>`, emit `#[allow(dead_code)]`, generate `Templates`/`Themes`/`Slots`/`Assets` constants, avoid `$foo` vs `state "foo"` collisions, and return `Generated { code, dependencies }` for `build.rs` `rerun-if-changed`.
5. **Tests**: Unloaded `texture="pending.png"` renders placeholder with zero `MissingTexture` frame error; Windows sharing-violation retry recovers on retry; symlink retarget + eviction leak test; missing transitive import recovers when file is created; `mirror-rtl` flips sprite UVs; `fret-bindgen` resolves `@fret-ui/app/...` with `--package`, emits `enum Action::decode`, and compiles under `-D warnings`.

---

## Verification Gates

Run all workspace, `fret-a11y`, `vello`, `complex-scripts`, `clippy`, `rustdoc`, `wasm32` (including `-p fret-a11y`), `kits`, `benches/fret-bench`, and `python3 tools/check_boundaries.py` gates, then mark `W10` `[DONE]` in `docs/development-plan.md`.
