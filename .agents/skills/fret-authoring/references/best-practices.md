# `@fret(1)` Layout & Modern Component Best Practices

This reference is the authoritative playbook for writing and rewriting `.fret` packages and components across `@fret_ui/app`, `@fret_ui/studio`, `@fret_ui/game`, and `@fret_ui/hud`. Every pattern aligns with the frozen `@fret(1)` language specification (`docs/fret-language-spec.md`), package & ABI v1 specification (`docs/fret-pkg-abi-spec.md`), encapsulated single-pass Taffy `0.16` layout bridge, `fret-base` headless controllers, and the built-in compiler lint / preview oracle suite.

---

## 1. Layout Constitution (6 Topologies, Single-Slot `Size`, Overlays & Queries)

### Choose the Right Flat Container Primitive
Avoid React/HTML-style wrapper stacks (`div` inside `div`). Extra wrapper nodes bloat per-node memory and knock simple cards/buttons off the `fs_simple` GPU fast path.

| Layout need | Preferred primitive | Avoid |
| --- | --- | --- |
| Horizontal linear strip (auto-reverses in RTL) | `row` | Nested horizontal wrappers |
| Vertical stack | `col` | Faking vertical flow with non-vertical primitives |
| Wrapping horizontal/vertical chips or tool palettes | `flow` | Manual row chunking in host state |
| Aligned 2D columns / key-value forms / dense grids | `grid(cols: [minmax(110dp, 180dp), 1fr])` | Parallel `row` trees trying to fake column alignment |
| Overlapping visual layers (focus overlays, badges, canvas + HUD) | `stack` | Manual absolute coordinates everywhere |
| Single-child styled / clipped frame | `frame` | Wrapping a single child in a full flex `row`/`col` |
| Scrollable viewport | `scroll_view` | Putting scroll properties on non-scrolling primitives |
| Transparent semantic / conditional wrapper | `display: .contents` | Adding an extra layout box just to group children |

### Single-Slot `Size` Algebra & Overflow Hygiene
`@fret(1)` replaces competing CSS `min-width`/`width`/`max-width`/`flex-grow`/`flex-shrink` with one `w` slot and one `h` slot per node:

- **Use `w: 1fr` (or `clamp(min, 1fr, max)`) for flexible / truncating children** inside `row` and `grid`. In Fret's Taffy projection, `1fr` natively maps to a zero-minimum flexible track (`minmax(0, 1fr)`), so text with `truncate: true` shrinks cleanly without overflowing its parent. Avoid combining `truncate: true` with inline margins that squeeze siblings (`truncate_with_inline_margin`).
- **Keep icons, badges, keycap hints, dividers, and headers at explicit `dp` or `.fit`** so long sibling labels never crush them.
- **Never put `.fill` or `1fr` directly inside a `.fit` container without a minimum** (`empty_stretch_in_fit`), and **never put `scroll_view` inside an unconstrained `.fit` parent** (`unbounded_scroll_viewport`).
- **Bound popup lists elastically**: attach both `@portal(to: &host)` and `@anchor_to(&trigger, placement: .bottom_start, collision: .flip_shift)` to the overlay node (`@anchor_to` requires co-located `@portal` per `E310`). Because `.flip_shift` handles collision placement without constraining height on its own, give the popup or its inner `scroll_view` a definite/clamped height bound (e.g., `h: clamp(0dp, .fit, 320dp)` on the container with a bounded inner `scroll_view`) so short lists hug their content and long lists scroll internally to the last enabled item.
- **Never overconstrain `aspect_ratio`**: when setting `aspect_ratio`, leave the derived axis at `.auto` (`aspect_ratio_overconstrained`). Fret locks both axes deterministically so `aspect_ratio` never reverse-inflates its parent.
- **Use `split_scope` + `w: .split_lead` for aligned Studio inspectors**: configure an outer panel with `split_scope: { ratio: lead_ratio, min: 120dp, max: 320dp }` and mark label columns `w: .split_lead` instead of hardcoding magic label widths. Always supply both `min` and `max` (`split_scope_unbounded_lead`).
- **Use `@container` for local responsive layouts**: attach `@container(...)` to size-providing parents (avoid mutating the container's own sizing inside its own breakpoint rule).

### Responsive 2× Text Scaling (WCAG 1.4.4), Inherited Typography & Concentric Geometry
- **Rely on bounded typography inheritance**: `color`, `font_size`, `line_height`, `font_family`, `font_weight`, `letter_spacing`, `text_align`, `direction`, and `lang` inherit cleanly down the tree into `text` and `rich_text` leaves. Set typography defaults on the container or theme token and override only where hierarchy changes.
- **Scalable typography**: declare UI font sizes in `rem` tokens and pair them with typed `RatioScale` line heights (`line_height: 1.4x`, never string `"1.4x"` or fixed `px` line heights).
- **Elastic row height**: never lock single-line controls, scrub handles, or badges holding `rem` text to a rigid `h: 24dp`. Use `h: clamp(24dp, .fit, 64dp)` (or direct `Length` math `h: 0.875rem * 1.4 + 8dp` — there is no `calc(...)` function) so 1× layout stays pixel-exact while 2× text scale expands cleanly without clipping glyphs or collapsing sibling tracks.
- **Single-edge hairline dividers**: prefer `border_width` / single-edge borders (physically snapped at DPR) over extra 1px dummy nodes.
- **Concentric corner radii**: nested rounded children inside padded rounded parents must satisfy `inner_radius <= max(0, outer_radius - inset_padding)`. For flush top headers inside a rounded popup (e.g., an embedded search input), use a borderless top bar + bottom divider.

### RTL Logical Edges & Single-Pass `@portal` / `@anchor_to`
- Default to logical edges (`pad_start`/`pad_end`, `text_align: .start`, logical radii). Packages declaring RTL locales can enable `physical_edge_in_rtl_project` in `fret.toml [lints]` to catch accidental physical left/right offsets.
- Explicitly pin `direction: .ltr` on **physical-order islands** that must never mirror in RTL: time digits (`HH : MM : SS`), numeric coordinates, code/file paths, and physical gamepad clusters (`LT`/`RT`, `X`/`B`).
- Never flip an RTL icon twice: pick either automatic RTL mirroring or an explicit `when .rtl` rule, never both.
- For panel-scoped modals, popovers, or split-screen HUD layers, pair `@portal_host(space: .local, clip: .panel, modal: .local)` on the host surface with `@portal(to: &host)` and `@anchor_to(&trigger, placement: .bottom_start, collision: .flip_shift)`. Assign `@input_seat(.hud)` on seat-scoped hosts so disconnecting a seat retires only that seat's layers.

### Runnable Layout Exemplar (`split_scope` + `rem`/`1.4x` + RTL Physical Island)

```fret
@fret(1)

export component InspectorCard() {
    state lead_ratio: Ratio = 0.36

    col(
        w: 360dp,
        h: 240dp,
        pad: 12dp,
        gap: 8dp,
        bg: #181c24,
        radius: 8dp,
        color: #f1f5f9,
        font_size: 0.875rem,
        line_height: 1.4x,
    ) {
        row(w: 1fr, pad_bottom: 6dp, gap: 8dp, align_y: .center, align_x: .space_between) {
            text("Transform", w: 1fr, truncate: true, selectable: false)
            frame(
                h: clamp(20dp, .fit, 36dp),
                pad_x: 6dp,
                bg: #243045,
                radius: 4dp,
                color: #93c5fd,
                font_size: 0.75rem,
                line_height: 1.3x,
            ) {
                text("LOCAL", selectable: false)
            }
        }

        col(
            w: 1fr,
            h: 1fr,
            gap: 6dp,
            split_scope: { ratio: lead_ratio, min: 96dp, max: 180dp },
        ) {
            row(w: 1fr, gap: 8dp, align_y: .center) {
                text("Position X", w: .split_lead, color: #94a3b8, truncate: true, selectable: false)
                row(
                    w: 1fr,
                    h: clamp(24dp, .fit, 48dp),
                    pad_x: 8dp,
                    align_y: .center,
                    bg: #212733,
                    radius: 4dp,
                    border: { width: 1dp, color: #ef4444 },
                    direction: .ltr,
                ) {
                    text("-4.182 m", w: 1fr, color: #e2e8f0, selectable: true)
                }
            }
        }
    }
}
```

---

## 2. Pure-Static `skin`, `@theme`, State Priority & Motion Discipline

### Pure-Static Skins Instead of CSS Selectors
Fret has **zero CSS selectors, zero cascade layers, and zero `@style-facts`**. Every visual rule evaluates in `O(1)` against one node:

- Factor reusable visual styles into `export skin Name(variant: MyEnum = .Default) { ... }`. Skins are pure-static (`E504`/`E505` forbid runtime heap/state side effects) and compile into flat ROM tables.
- Express interactive state changes using `when` over the **15 closed canonical pseudo-states**:
  - Universal (7): `.hover`, `.pressed`, `.focused`, `.focus_visible`, `.disabled`, `.readonly`, `.rtl`
  - Control projections (8): `.selected`, `.checked`, `.indeterminate`, `.open`, `.active`, `.dragging`, `.drop_target`, `.invalid`
- Never mirror transient visual state (`hovered`, `focused`, animation progress) into `extern` / `DataStore`.

### State-Indicator Preservation, Focus-Ring Integrity & Tactile Motion
- **State-indicator preservation**: `.hover` must never overwrite `.focus_visible`, `.selected`, `.checked`, or `.dragging` cues. Exclude higher-priority states (`when .hover && !.disabled && !.selected`) or order higher-priority `when` blocks last.
- **Instant tactile press**: because `@transition` deduplicates per `prop:`, apply `@transition(prop: <changed_prop>, duration: 0ms, curve: .linear)` in `when .pressed` to each animated property that actually changes on press (e.g., `.bg`, `.border_color`, or `.transform`); keep hover/border/thumb micro-transitions at `80ms`–`120ms` `.ease_out`.
- **Focus-ring contrast**:
  - In `@fret_ui/app`, prefer outward focus rings with >= 3:1 contrast against both surface and accent fills so `clip_children` never slices them.
  - In `@fret_ui/studio`, use physically snapped inset borders inside dense rows; for opaque canvas widgets (`NodeGraph`, `TimelineEditor`), place the focus indicator as a sibling overlay *after* the canvas in a `stack`.
- **`@theme` zero-allocation switching**: define one canonical `export tokens ...` schema and derive `export theme light for ...`, `export theme high_contrast for ...` overrides. Apply `@theme(apply: ...)` at subtree boundaries. Keep high-frequency subtrees on paint/color token overrides so `@theme` stays layout-free (`theme_geom_invalidation_hotspot`).
- **120 Hz HUD motion & exiting snapshots**:
  - Drive enter/exit overlays with `keyframes` / `choreography` `phase: .enter` / `phase: .exit` (paint/transform/composite only on exit; layout animation on exit is a compile error `E212`).
  - Keep `phase: .exit` animations brisk (`<= 260ms` UX target) so detached exiting snapshots release exclusive pool slots promptly; the compiler lint `exit_snapshot_long_duration` warns when total exit duration (including `delay`, `iterations`, or choreography offset) exceeds `500ms`.
  - Honor `$env.prefers_reduced_motion` (automatic engine fast-forward); reserve `reduced_motion: .keep` strictly for first-party gameplay readouts (e.g., cast bars, QTE rings) — `@mod override` always obeys reduced motion.
  - Avoid building dynamic gradients inside repeated `for` loops (`hot_list_dynamic_gradient`); prefer static token inks or shared skin gradients.

---

## 3. Headless Ownership, `<=>` / `<=>?` Ports, `Secret<T>` & Mod/ABI Hygiene

### Headless Controllers & Controlled State
- **Single source of truth**: controllers (`wraps headless::Button`, `wraps headless::Slider`, `wraps headless::Combobox`, etc.) own interaction, keyboard matrices, focus return, receipts, and boundary clamping. Never duplicate clamping or selection bookkeeping inside `.fret` event handlers.
- **Controlled / uncontrolled forwarding**: use `inout!` (`<=>` only) for required writable bindings and `inout` (`<=>?`) to forward optional caller bindings cleanly with frozen `using` commit policies (`.change` default, `.blur`, `.enter`, combinable via `|`).
- **Stable retained identity**: key eager dynamic loops with stable `RowKey` (`for item in items key item.id`); never bake selection state or list index into `key ...`, or toggling selection destroys focus, IME sessions, and active transitions. Virtualized `@virtual(...)` loops obtain stable keys directly from their `VirtualAdapter<T>` and do not take a `key` clause.
- **Single `...root` receiver & `export(package)` helpers**: accept `...root: Props<Layout, Paint, A11y>` and forward it to the single semantic host node callers expect to size/position. Share complex internal structures across sibling skins with `export(package) component` instead of duplicating 500-line files.
- **Pure helpers**: move formatting, clamping, and derived labels into pure module `fn` / `const` / `let` bindings (`f"{value:.2}"` — `:.N` precision `0..=18` is valid only on `Number | Ratio` and their `Secret` wraps, `E210`).

### Two-Level `Secret<T>` Firewall
- **Wrap sensitive fields, not whole structs**: prefer `struct Credentials { username: String, password: Secret<String> }` over `Secret<Credentials>` (`overbroad_secret_struct`). Nested `Secret<Secret<T>>` is forbidden (`E506`).
- **Never branch on or leak `Secret<U>`**: outer-secret values (including `Secret<T?>`) cannot drive `if`, `match`, `when`, `??`, public `emit`, or writes to public `extern` state (`E501`). Use branchless `?.` projection on `Secret<T?>` (`sec_opt?.field`), and reserve `??` (with automatic secret promotion of public fallbacks) for **public outer optionals** such as `Secret<String>?`.
- **Lock secret text geometry & dual-axis clipping**: any `text`, `rich_text`, or `wraps` secret input bound to `Secret<...>` must statically prove extrinsic `w`, satisfy a constant-height bound (`truncate: true`, `max_lines: 1`, constant single-line input height, or explicit extrinsic `h` — mandatory for multi-line `max_lines >= 2`), and enforce dual-axis clipping so secret length or line count can never leak through sibling layout or overflow bounds.

### Runnable Controlled-Port & `Secret<T>` Exemplar

```fret
@fret(1)

export enum PillTone { Neutral, Accent }

export struct OptionItem {
    id: RowKey
    label: String
    disabled: Bool
}

export struct AccountDraft {
    username: String
    api_token: Secret<String>
}

export skin OptionRowSkin(tone: PillTone = .Neutral, chosen: Bool = false) {
    h: clamp(28dp, .fit, 56dp)
    pad_x: 10dp
    gap: 8dp
    radius: 6dp
    border: { width: 1dp, color: #334155 }
    bg: #1e293b
    when tone == .Accent {
        border_color: #3b82f6
    }
    @transition(prop: .bg, duration: 80ms, curve: .ease_out)
    when .hover && !.disabled {
        bg: #273449
    }
    when chosen {
        bg: #1d4ed8
        border_color: #60a5fa
        when .hover && !.disabled {
            bg: #1d4ed8
        }
    }
    when .pressed && !.disabled {
        bg: #1e40af
        @transition(prop: .bg, duration: 0ms, curve: .linear)
    }
    when .focus_visible {
        border_color: #93c5fd
    }
    when .disabled {
        opacity: 0.45
    }
}

fn option_aria(label: String, chosen: Bool) -> String {
    chosen ? f"{label} (selected)" : label
}

export component OptionStackDemo() {
    state active_key: RowKey = 1u64
    state draft: AccountDraft = { username: "ada", api_token: "tok-demo" }
    OptionStack(
        items: [
            { id: 1u64, label: "Primary", disabled: false },
            { id: 2u64, label: "Archive", disabled: true },
        ],
        draft: draft,
        active_key <=> active_key,
        tone: .Accent,
    )
}

export component OptionStack(
    items: List<OptionItem>,
    draft: AccountDraft,
    inout! active_key: RowKey,
    tone: PillTone = .Neutral,
) {
    col(w: 320dp, pad: 8dp, gap: 6dp, bg: #0f172a, color: #f8fafc, font_size: 0.875rem, line_height: 1.4x) {
        row(w: 1fr, gap: 8dp, align_y: .center) {
            text(draft.username, w: 100dp, truncate: true, selectable: true)
            // Extrinsic fixed box + clipping prevents secret length from affecting sibling layout.
            text(draft.api_token, w: 180dp, h: 24dp, truncate: true, selectable: false)
        }
        for item in items key item.id {
            row(
                w: 1fr,
                align_y: .center,
                skin: OptionRowSkin(tone: tone, chosen: active_key == item.id),
                disabled: item.disabled,
                a11y_label: option_aria(item.label, active_key == item.id),
            ) as export part row_surface: Skin<Paint> {
                on press => emit write_intent(active_key, item.id)
                text(item.label, w: 1fr, truncate: true, selectable: false)
            }
        }
    }
}
```

### Package Manifests (`fret.toml`), `[lints]` & Mod Compatibility
- Root every package with exact lowercase `fret.toml` (`role = "library" | "app" | "mod"`). Libraries cannot export public `extern`/`action` bindings (`E109`); Mods cannot declare `Secret` types or escape `MountProfile` budgets (`E507`).
- Configure team-wide rules via `[workspace.lints]` and per-package overrides in `[lints]` (`allow | warn | deny | forbid`, optional `priority`). Hard errors `E1xx`–`E6xx` can never be weakened.
- Treat `as export part <name>: Skin<...>` and exported `tokens` (including `DiscreteEnum` token schemas) as public Mod ABI, checked before release by `fret-compiler::diff_app_abi` (`fret semver-check` in Wave 4 CLI):
  - `mod_breaking_part_removed`: removing or renaming an `export part` (at mount, any Mod that actually overrides that removed part degrades via `W601` graceful skip).
  - `mod_breaking_cap_narrowed`: narrowing a part's capability mask (at mount, any Mod whose override requires a removed capability triggers `W602` whole-Mod rollback).
  - `mod_breaking_token_abi`: removing or retyping an exported token or its `DiscreteEnum` token ABI (at mount, any Mod importing that token triggers `E612` whole-Mod rollback).

---

## 4. Fret ≠ CSS/HTML Hard Divergences (Top Traps to Avoid)

| Trap | Why it breaks in `@fret(1)` | Required pattern | Guard |
| --- | --- | --- | --- |
| Writing CSS selectors, `style (.cls)`, `layer`, or `@style-facts` | Legacy CSS syntax does not exist in `@fret(1)` | Use pure-static `skin` + `when .hover && !.disabled` + `@theme` | `E101` |
| Using `visible: false` / `display: .none` when only hiding from screen readers (or vice versa) | `visible: false` hides painting; screen-reader hiding is orthogonal | Use `a11y: .decorative` for visible decorative chrome (hides from AccessKit/focus only, paints normally); use `visible: false` / `display: .none` to hide visuals | Spec §3.2 |
| Combining `min-width` / `width` / `max-width` or `flex-direction` | `@fret(1)` has single-slot `w`/`h` and explicit topology primitives | Pick `row`/`col`/`flow`/`grid`/`stack`/`frame` and single-slot `w: clamp(min, val, max)` or `w: 1fr` | `E101`, `layout` lints |
| Putting `1fr`/`.fill` or `scroll_view` directly inside `.fit` | Unconstrained parent collapses or yields zero scroll range | Give the parent a definite or clamped axis (`h: clamp(0dp, .fit, 320dp)` or `h: 1fr`) | `empty_stretch_in_fit`, `unbounded_scroll_viewport` |
| Leaving `Secret<String>` text/rich_text with intrinsic `.fit` sizing | Secret length or line count leaks through layout geometry | Prove extrinsic `w`, use single-line `truncate: true` or explicit extrinsic `h` (for multi-line), with dual-axis clipping | `E501` |
| Publishing duplicate interactive roles on wrapper + wrapped control | Causes double announcements and duplicate Tab stops | Use `wraps headless::<Control>`, avoid redundant `role`, and keep one focus owner | `redundant_accessible_role` |
| Dynamic gradients inside `for` loops or long `phase: .exit` animations | Exhausts `dynamic_gradient_slots` or holds detached exiting snapshots too long | Hoist static token/skin gradients and keep exit tracks brisk (`<= 260ms` UX target; lint warns `> 500ms` total) | `hot_list_dynamic_gradient`, `exit_snapshot_long_duration` |
| Formatting integers/strings with `:.2` in `f"..."` | Precision specifiers `:.N` (`0..=18`) apply strictly to `Number | Ratio` (and their `Secret` wraps) | Pass `Number` or `Ratio` to `:.N`, or omit precision for `Int`/`u64`/`String` | `E210` |
| Narrowing `export part` caps or retyping exported `tokens` in an App minor release | Breaks loaded Mods that target the narrowed part or import the changed token (`W602` / `E612`) | Diff App ABI before release via `diff_app_abi` (`fret semver-check` in Wave 4 CLI) | `mod_compat` lints |

---

## 5. Pre-Ship Verification Checklist for Component Rewrites

1. **Format, lint & compile**: run `fret fmt <file>`, `fret check <file> --deny-warnings`, and `fret-compiler` package/ABI verification (once Wave 4 CLI completes cutover, `fret build` and `fret semver-check`).
2. **Preview & visual matrix**: `fret preview <file> --entry <Comp> --builtin --check --backend cpu --format json` across Light, Dark, High Contrast, RTL, and 2× text scale.
3. **Official registry parity & GPU goldens**: mirror every `registries/` edit byte-for-byte into `kits/fret-ui-assets/assets/` and pass `parity`, behavioral `registries` tests, and affected Metal GPU goldens (`pixel_goldens` / `dynamic_state_goldens`) with visual PNG inspection.
