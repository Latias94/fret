# Fret Component Craft, Defaults & Cross-Library Benchmark Standards

These standards cover official `@fret(1)` App, Studio, Game, and HUD components
and their headless controllers in `fret-base` and `fret-core`. Use the benchmarks
below to choose evidence for interaction, semantics, visuals, and runtime
behavior. [Language specification](fret-language-spec.md) | [Design system](design-system.md)

## 1. Four-Tier Industry Reference Benchmark Stack

| Responsibility | Fret ownership | Reference benchmarks | Evidence to compare |
| --- | --- | --- | --- |
| Headless interaction and semantics | `fret-base`, `fret-a11y` | Base UI, React Aria, WAI-ARIA APG | Keyboard contracts, roving focus, active descendants, focus trap and return, controlled receipts, dismissal, safe corridors, roles, and relations. |
| App defaults, visuals, and motion | `@fret_ui/app` | coss-ui, shadcn/ui, Linear, Raycast, Apple HIG, Microsoft Fluent 2 | Text selection, scroll chaining, disabled/loading/error states, density, press feedback, motion, and scrim continuity. |
| Studio workbenches | `@fret_ui/studio`, `fret-inspector` | Blender 4.x, Zed, Figma, Godot Editor | Dense inspector rows, scrub precision, range fill, multi-row selection, virtualized outliners, drop zones, and color picking. |
| Self-drawn engines and OS input | `fret-core`, `fret-host`, `fret-wgpu`, `fret-cpu` | Flutter, WinUI 3, LoopUI | Capture and window-blur recovery, drag slop, momentum handoff, scrollbar hover, IME placement, snapping, and scale changes. |

## 2. Default-Behavior Constitution

### Text Selection (`selectable`)

Set `selectable: false` on interactive chrome such as buttons, tabs, menu items,
choice and field labels, toolbars, and badges. Set `selectable: true` on
log bodies, validation details, read-only paths, IDs, versions, hashes, Alert
body copy, and code. Let diagnostic text wrap when users need to read or copy it.

### Motion Cadence & Presence

- Give `.pressed` immediate feedback on buttons, menu items, toggles, and tabs.
  Override any animated property that changes in the press state with a
  property-specific `@transition(prop: .bg, duration: 0ms, curve: .linear)` or
  its corresponding property. Use `80ms`–`120ms` ease-out for hover, border,
  thumb, and focus micro-transitions.
- Use `phase: .enter` and `phase: .exit` for anchored popups, with `100ms`–`150ms`
  opacity and a slight scale or `4dp`–`8dp` offset. Replay the first open and a
  reopen during exit. Keep exit tracks paint, transform, or composite only.
- Slide a `Sheet` or `Drawer` from its actual edge. Use `200ms`–`260ms` ease-out
  on entry and `160ms`–`200ms` ease-in on exit. Coordinate scrim opacity and blur
  across nested modals to preserve a continuous backdrop.
- Snap spatial movement and long ramps with `$env.prefers_reduced_motion`.
  Reserve `reduced_motion: .keep` for first-party gameplay readouts. Clear
  backdrop blur when high contrast or the host's reduced-transparency
  preference calls for it. Check `WakeDemand::Parked` after the surface settles.

### Menus, Submenus & Overlays

- A sibling item entered outside the active safe corridor closes an open child
  submenu, including when the submenu held keyboard focus. Hover preserves
  checked state on action, checkbox, radio, and disabled items.
- Pressing an open popup's trigger requests close. Clicking the editor in an
  open `Combobox`, `Autocomplete`, or `CommandPalette` keeps typing focus and
  leaves selection unchanged.
- Pair `@portal(to: &host)` with `@anchor_to(&trigger, placement: .bottom_start,
  collision: .flip_shift)` for anchored overlays. Give the popup or its inner
  `scroll_view` a bounded height. A cap such as `h: clamp(0dp, .fit, 320dp)`
  lets short lists hug content. Check the last enabled item on long lists under
  keyboard and wheel input, including when viewport space tightens.
- Modals trap focus and restore it to the opener after close. Nonmodal popups
  follow their outside-press and Escape stacking policy. Check touch and
  trackpad momentum at dismissal.

### Selection, Forms & Collections

- Editable Combobox keeps focus in the input and projects the active option
  through `aria-activedescendant`. Test typing, Backspace, Up, and Down while open.
- Preserve typed `RowKey` values (`String`, `Int`, `u64`) across eager loops,
  reorder, virtualization, and receipts. Use stable `key` expressions for eager
  loops and adapter-supplied keys for `@virtual`.
- Cover `Shift+Arrow` ranges, platform-primary toggle, and `Home`/`End` in lists
  and trees. Single-line form submit ignores lock-key modifiers. Inline editors
  can use `overscroll: .propagate` when their scroll should chain to the page.
  At zero overflow, wheel and keyboard scrolling reach the next eligible target
  even when the viewport uses `.contain`.
- Required controlled inputs use `<=>` on `inout!` ports. Forward optional
  channels with `<=>?` and preserve `using` commit policies. Test receipt
  acceptance, veto, and delayed acknowledgment.
- Mark password and token fields `Secret<String>`. Track content edits through
  an opaque monotonic revision and an internal baseline. Require extrinsic width,
  constant height, and clipping on both axes, with explicit extrinsic height for
  multiline inputs. Assert masked semantics and telemetry. [Secret data rules](fret-language-spec.md#33-zero-trust-dual-red-team-defenses-two-level-secret-information-flow-lattice--generic-monomorphization-audit--e412-anti-escalation--e507-mod-envelope)

### Studio Workbench Ergonomics

- `ScrubNumber` distinguishes click-to-edit from drag-to-scrub with pointer slop.
  Use `Shift` for fine steps, `Alt` for coarse steps, and `Ctrl` for snap across
  drag, wheel, and keyboard. Restore the baseline on Escape or capture loss.
- Give `SplitPanel` the cursor for its resize axis and a double-click reset. Use
  bounded `split_scope` with `.split_lead` for aligned inspector labels. Publish
  numeric range and adjustment actions on the actual focus owner.
- Persistent, paused, and idle widgets park wake demand once pending work settles.

### Visual Geometry, Concentric Radii, Rendering Parity & Focus-Ring Integrity

- **Corners and clipping.** An inset rounded child uses
  `inner_radius <= max(0, outer_radius - inset_padding)`. Check flush children
  at rounded corners. A popup search header flush with the outer contour uses
  a bottom divider and shares the panel's exposed corners.
- **App focus.** Give `.focus_visible` a crisp edge and outward halo. Clear the
  resting shadow when it obscures the focus stroke. On solid and destructive
  fills, check a 2-physical-pixel outline with a 2-pixel offset against both the
  fill and surrounding surface. Keep a distinct invalid cue and a solid
  high-contrast outline. Target at least 3:1 for relevant non-text boundaries
  and state indicators.
- **Studio focus.** Use a physically snapped hard inset focus cue in dense rows.
  Paint a canvas focus indicator after the canvas in a `stack`. Check the stroke
  under scale changes, rounded ancestor clips, viewport bounds, and isolated
  layers. Outward focus rings bypass ordinary ancestor rounded clips, while
  borders and inset shadows follow the rounded padding box.
- **State preservation.** Reuse pure-static `skin` and set state paint with
  single-node `when` predicates. Keep `.selected`, `.active`, `.hover`,
  `.pressed`, and `.focus_visible` distinguishable in every theme. Publish
  read-only state through the control contract or `@visual_from`. Expose
  `as export part name: Skin<...>` only for deliberate customization points.
- **Text and icons.** Set the inherited font with `rem` tokens and
  `line_height: 1.4x` or another `RatioScale`. Give rows elastic height such as
  `h: clamp(24dp, .fit, 64dp)`. Check full glyph coverage at 2× text scale and
  mixed Latin/CJK baselines. Preserve accessible shortcut text. Use the
  `@fret_ui/icons` `Icon` contract for the matching path, stroke, and view box.
  Paint single-edge dividers using the shared physical-pixel snapping rule.
- **Direction and semantics.** Use `pad_start`/`pad_end` and `text_align: .start`.
  Set `direction: .ltr` on physical-order islands such as coordinates, code,
  timestamps, and gamepad clusters. Mirror directional icons once. Give
  icon-only actions an `a11y_label`. Put `a11y: .decorative` on painted chrome
  outside focus and semantics. Use a typed `export enum` for semantic variants
  such as `MenuItem.kind` or `Button.variant`.

CPU and GPU share glyph coverage and snapping rules. Current regression
coverage includes small-text auto-hinting with preserved linear metrics,
`GlyphInstance` coverage calibration, and exact texel fetch for snapped
monochrome runs. The renderer uses linear sampling for transformed or zoomed
text. Inspect actual paint alongside roles, actions, and focus. [Render contract](contracts.md#contract-1-drawlist--hostless-wgpu-rendering-fret-render--fret-wgpu)

## 3. Per-Component 3-Way Adversarial Cross-Audit Protocol

1. **Headless behavior and semantics.** Exercise the keyboard matrix, focus
   ownership, dismissal, role and relation projection, and controlled and
   uncontrolled receipts in `fret-base` and `fret-a11y`.
2. **Skin, layout, and motion.** Check defaults, hit targets, bounded single-slot
   sizing, `when` precedence, enter/exit/reopen, and live preferences. Inspect
   rendered PNGs for resting, open, focused, and hovered states in light, dark,
   high contrast, and RTL, plus 2× text scale.
3. **Engine and interruption.** Exercise pointer capture, window blur, seat
   retirement, competing gestures, scrolling, clipping, slot recycling, and
   wake quiescence. Include rapid or interrupted transitions.
4. **Closure.** Verify each finding against live source. Fix confirmed P0, P1,
   and focused P2 issues, then replay failing-before and passing-after cases.
   Mirror official registry edits into `kits/fret-ui-assets/assets/` and verify
   parity, affected GPU goldens, and accessibility updates. Record systemic
   checks in Section 5 and the audited component below. [Testing](testing.md)
5. **Re-audit.** Recheck the component after cross-cutting controller, layout,
   or paint changes. Include state precedence and behavior that crosses layers.

## 4. Official Component Craft Sign-Off Tracker

These records cover the component audits completed under Plan 14a hardening.
The commits and diagnostic IDs identify the checks used during those audits.
[Plan index](plans/README.md)

| Order | Component Group | Primary Skin(s) & Controller(s) | Status | Key Known Focus Areas |
| --- | --- | --- | --- | --- |
| **01** | `Menu`, `Submenu`, `ContextMenu`, `MenuBar` | `app/menu.fret`, `studio/context_menu.fret`, `base/controls/menus.rs` | **Done (Pass-2 Re-Audited & Merged)** | Pass-1 (`8e72066`) closed 4 P0s (`M-A-01..04`) + 14 P1s + Gallery `SYS-01`; Pass-2 regressions (`M2-A-01`, `M2-C-02`, `M2-B-01..05`, `M2-A-02`) closed across Waves 2B (`bff9292`), 2.5 (`4b29269`), 3 (`2b6cc47`), and Wave 6 (`4d0f6d1` / `916449d`) |
| **02** | `Sheet`, `Drawer` | `app/edge_overlays.fret`, `base/controls/layers.rs`, `core/paint.rs` | **Done (Pass-2 Re-Audited & Merged)** | Closed in Wave 3 (`2b6cc47`) & Wave 6 Pass-2 (`4d0f6d1`): 4-edge slide motion, edge-based sizing, swipe-linked `scrim_opacity`, single Tab stop (`W107`), nested touch scroll vs swipe arbitration, stale `DismissAttempt` guard, local modal AccessKit scope, read-only modal exit, exposed-corner radius & RTL logical `start`/`end` |
| **03** | `Dialog`, `AlertDialog` | `app/dialog.fret`, `app/confirm_dialog.fret`, `base/controls/layers.rs` | **Done (Pass-2 & Confirmation Verified)** | Closed in Wave 3 (`2b6cc47`), Wave 6 (`4d0f6d1` / `916449d`), and Confirmation Closure (`033b912`): scrollable tall body keeping footer visible, `alert_dialog` policy parity, `autofocus` override, custom trigger popup semantics, delegated dismiss consistency (`W108`), `150-200ms ease-out` enter, nested modal scrim continuity (`SYS-02`), single-event routing for the authored close button and custom footer dismissal with one-way `open`, & diagnostic `selectable: true` |
| **04** | `Popover`, `HoverCard` | `app/popover.fret`, `app/tooltip.fret`, `base/controls/layers.rs` | **Done (Pass-2 Re-Audited & Merged)** | Closed in Wave 3 (`2b6cc47`) & Wave 6 Pass-2 (`4d0f6d1`): keyboard reachability + Shift+Tab return, non-modal outside click/touch passthrough, viewport-constrained scrollable Popover, reverse-side HoverCard corridor, single Tab stop (`W107`), `SYS-03` child Popover Tab escape inside parent Modal, unified anchor clip visibility & stationary-scroll hover |
| **05** | `Tooltip`, `Toast` | `app/tooltip.fret`, `app/toast.fret`, `base/controls/toasts.rs` | **Done (Pass-2 Re-Audited & Merged)** | Closed in Wave 3 (`2b6cc47`) & Wave 6 (`4d0f6d1` / `916449d`): **P0** `T-C-01` persistent/paused `Toast` idle redraw leak, direct `set_focus` Toast resume, swipe capture protection, interactive Tooltip touch/pointer keep-alive, stale hover after stationary-cursor scroll, `FocusCause::Restored` suppression, 4px card gap pause, enter motion, diagnostic `selectable: true`, `Above`/`Left` corridor fix, per-item tone projection |
| **06** | `Combobox`, `Autocomplete` | `app/combobox.fret`, `base/controls/collection.rs` | **Done (Pass-2 Re-Audited & Merged)** | Closed in Wave 2 (`bff9292`), Wave 4+5 (`e6d669d`), and Wave 6 (`4d0f6d1` / `916449d`): **P0** clipped search focus ring & fixed popup height (`W105`), ArrowDown focus on the input part, typed `RowKey`, controlled `open` & veto, `Autocomplete` free text, `KeepPrior` passive regions, `4px` gap, distinct active/selected/hover/press (`W101`), concentric `radius.xs`, `Field` focus-owner validation, unified HC predicate, IME cross-frame guard, post-layout reveal (live-disabled Shift range unified in `14a-core`) |
| **07** | `Select` | `app/select.fret`, `base/controls/collection.rs` | **Done (Pass-2 Re-Audited & Merged)** | Closed in Wave 2 (`bff9292`) & Wave 4+5 (`e6d669d`): typed `RowKey`, controlled `open` & veto, `Field` focus-owner semantics + AccessKit value, redundant re-select suppression, dedicated checkmark column, real drag slop before release commit, post-layout reveal, `coss-ui` outer 3px focus ring clearing `shadow.control` `W106` offset leak, closed typeahead & `PageUp`/`PageDown` |
| **08** | `CommandPalette` | `app/command_palette.fret`, `studio/command_palette.fret`, `base/controls/collection.rs` | **Done (Pass-2 Re-Audited & Merged)** | Closed in Wave 2 (`bff9292`), Wave 2.5 (`4b29269`), Wave 3 (`2b6cc47`), and Wave 6 (`4d0f6d1` / `916449d`): typed `RowKey`, controlled `open` veto, fit-to-content App popup (`W105`), viewport bounds for top-anchored panels, 50-200 command wheel scrolling over reused slots, `Home`/`End` caret preservation + `PageUp`/`PageDown`, `KeepPrior` passive regions, distinct active, hover, and disabled states, live modal blur/scrim sync, narrow-width responsive shortcut hiding, `SYS-04` host momentum handoff |
| **09** | `Tabs`, `Accordion`, `Collapsible` | `app/tabs.fret`, `app/accordion.fret`, `base/controls/{tabs,disclosure}.rs` | **Done (Pass-2 Re-Audited & Merged)** | Closed in Wave 4+5 (`e6d669d`) & Wave 6 (`4d0f6d1` / `916449d`): nested `Tabs` inside collapsed `Accordion`, middle-click close `HitFilter`/slop, narrow `TabList` scroll, typed `RowKey`, static `TabPanel` Tab stop, Shift+Tab re-entry, pending auto-activation receipt, `TabItem.closable`, `Cmd/Ctrl+W` keymap/chord yield, concentric `radius.xs` & HC states |
| **10** | `TextField`, `TextArea`, `PasswordInput`, `Field` | `app/{field,text_area,password_input,search_input}.fret`, `base/controls/form.rs`, `core/text/` | **Done (Pass-2 & Confirmation Verified)** | Closed in Wave 4+5 (`e6d669d`), Wave 6 (`4d0f6d1` / `916449d`), and Confirmation Closure (`033b912`): **P0** `TF-C-01` external value replacement + same-bytes Undo UTF-8 panic, AccessKit `SetValue` Field sync, dynamic bare-editor `disabled` Field refresh + single-pass nested discovery + `state_parent` portal eligibility, password redaction preserving `required`/`error_message`, `TextArea` Primary+Enter submit (`W115`), editor contrast tokens & dark read-only selection (`6.14:1`), wrapping selectable field feedback (`W118`), focused-invalid halo, Linux middle-click paste dirty tracking, drag-select auto-scroll |
| **11** | `Slider`, `NumberInput`, `Switch`, `Checkbox`, `RadioGroup`, `Button` | `app/{slider,stepper,switch,checkbox,radio_group,segmented_control,button,toggle}.fret`, `studio/{icon_button,toggle_button}.fret`, `base/controls/{range,choices,toggle}.rs` | **Done (Pass-2 Re-Audited & Merged)** | Closed in Wave 4+5 (`e6d669d`) & Wave 6 (`4d0f6d1` / `916449d`): **P0** `VC-C-01` hidden `Spinner` frame leak, AccessKit `Increment`/`Decrement`/`SetValue` same-text draft commit, `Field` focus-owner & `RadioGroup` error jump, typed `RowKey`, read-only `CheckboxGroup`, `Button` `loading`/`aria_disabled`, Space press/release split, Slider track `>= 3.0:1` across all 4 surfaces & RangeSlider thumb-center alignment, Studio checkbox geometry & focus, `SegmentedControl`/`Toggle` focus/checked cues, touch/wheel isolation, `U2` unified App focus ring |
| **12** | `ScrollArea`, `DataTable`, `DataGrid`, `TreeOutliner` | `app/{scroll_area,data_table,data_grid}.fret`, `studio/{tree_outliner,outliner_row,workbench_outliner}.fret`, `base/controls/tree_view.rs`, `kits/fret-{table,grid}` | **Done (Pass-2 & Confirmation Verified)** | Closed in Wave 6 (`4d0f6d1` / `916449d`) and Confirmation Closure (`033b912`): Tree `Shift+Arrow` & symmetric `RowKey` round-trip, DataGrid keyboard and active-cell behavior and drop-target feedback (`W112`), passive virtual scroll focus recovery, Editor `AssetGrid` ordinary-click replace & offscreen Space preservation, DataTable sort header forwarding & column alignment, ScrollArea Tab stop / HC thumb `>= 3:1` / hover keep-alive / RTL logical-end track, trackpad scroll propagation, TreeOutliner failed-capacity stop |
| **13** | `Studio Inspector`, `ScrubNumber`, `ColorPicker`, `SplitPanel`, `DockTabBar` | `studio/{workbench_inspector,inspector_section,property_row,scrub_number,vec3_row,color_picker_popover,workbench_color_picker,asset_picker_popover,split_panel,dock_tab_bar,log_console,devtools}.fret`, `crates/fret-inspector`, `kits/fret-dockspace` | **Done (Pass-2 Re-Audited & Merged)** | Closed in Wave 2.5 (`4b29269`) & Wave 6 (`4d0f6d1` / `916449d`): Modern Precision Workbench calibration, `Alt` 10x coarse step & curve-aware rebase, `Mixed` `aria-valuetext` & `RelativeDelta` scrub propagation, `ColorPicker` `Slider` semantics & focus ring, `WorkbenchInspector` live bindings, `ScrubNumber` click-to-edit select-all, `SplitPanel` & dockspace resize cursors + `PointerCaptureFallback` + session scale freeze, `DockTabBar` `Cmd/Ctrl+W`, `DevTools` Base `tabs` controller, direct `selectable: true` on diagnostic details, zero static lint warnings across all 111 official App & Studio `.fret` files |

## 5. Dogfooding-Driven DSL Lint & Preview Oracle Candidate Ledger

Record the smallest reproduction with its source, viewport, scale, theme,
input trace, expected result, and suggested correction. The compiler rules
below run through `fret-compiler` and manifest `[lints]`. Existing preview
oracles cover the current mounted tooling. The v1 tooling plan tracks wiring
those probes to compiled packages. [Component craft skill](../.agents/skills/fret-component-craft/SKILL.md) | [Cutover plan](plans/23-fret-v1-cutover.md)

### v1 compiler and loader checks

| Check | Trigger and evidence | Authoring correction |
| --- | --- | --- |
| `empty_stretch_in_fit`, `truncate_with_inline_margin` | In-flow stretch (including `spacer(1fr)` inside `.fit` or unstretched implicit `.auto` rows) collapses, or truncating text crowds adjacent actions. Seen in Studio table headers and narrow toolbars. | Give stretch and toolbar rows a proven size basis (`w: .fill` or definite skin width). Use `1fr` on flexible text in a bounded row and leave fixed chrome intrinsic or explicitly sized. |
| `misplaced_controller_config`, `incompatible_controller_topology` | Controller configuration declared as an `out` port on a wrapped component (e.g. `HoldButton`/`RadialMenu`), or `SplitPane` authored on a wrapping `flow`. | Pass controller configuration properties directly on the wrapped root node, and keep `SplitPane` on `row`, `col`, or `flow(wrap: false)`. |
| `invalid_a11y_relation_ref`, `overlay_dismiss_deadlock` | A11y relation properties (`labelled_by`, `described_by`, `aria_errormessage`) use legacy `"#id"` strings instead of scoped `&handle`s; or an overlay duplicates exclusive `trigger`/`close` parts or binds read-only `open` with no dismiss route. | Pass scoped `&handle` expressions for accessibility relations, keep `trigger`/`close` parts mutually exclusive, and wire `inout open`, `on dismiss`, or an explicit close action. |
| `unbounded_scroll_viewport` | A `scroll_view` has no finite bound on its scroll axis. Long `Combobox` and `CommandPalette` lists need a cap. | Bound the popup and verify that the internal viewport reaches the last enabled item. |
| `aspect_ratio_overconstrained`, `split_scope_unbounded_lead` | Both aspect-ratio axes are fixed, or an inspector split has no complete clamp. | Leave the derived axis at `.auto`. Supply `min` and `max` for `split_scope` and use `.split_lead` for aligned labels. |
| `physical_edge_in_rtl_project` | A physical edge leaks into a package with RTL locales. | Use logical edges and declare `.ltr` on physical-order islands. |
| `theme_geom_invalidation_hotspot`, `hot_list_dynamic_gradient` | Theme switches change geometry in a frequently updated subtree, or a repeated row builds a gradient per item. | Keep hot palette changes paint-only. Reuse a static token or skin gradient where the appearance can share it. |
| `exit_snapshot_long_duration`, `E212` | A long exit holds a detached snapshot, or an exit animates layout. The compiler lint checks exit duration including delay, iterations, and choreography offsets. | Keep exit tracks short and limit them to paint, transform, and composite effects. |
| `overbroad_secret_struct`, `E501`, `E506` | Whole records hide public fields, nested `Secret` wrappers obscure the boundary, or a secret controls a public effect or geometry. | Mark the sensitive fields. Use public guards and extrinsic text boxes with `overflow: .clip`. |
| `redundant_accessible_role`, `small_coarse_touch_target` | A wrapper and controller both publish interactive roles, or a coarse-input target is smaller than `44dp`. | Give the controller one semantic and focus owner. Size the hit area for the presenting input mode. |
| `E205`, `E211`, `E215` | A state predicate uses an invalid type or position, or a size clamp has reversed constant bounds. | Use the declared enum cases and place canonical states in `when` or `@visual_from`. Use `clamp(min, val, max)`. |
| `E410`, `E412`, `E416`, `E417` | Slot fill cardinality, a part override, or overlapping part hosts violate the declared contract. | Match the slot signature, target a public part, and keep capability masks consistent and within the declared grants. |
| `mod_breaking_part_removed`, `mod_breaking_cap_narrowed`, `mod_breaking_token_abi` | A release removes a public part, narrows its capabilities, or changes the token ABI used by Mods. | Review `diff_app_abi` before release. Check `W601`, `W602`, and `E612` behavior against the ABI evolution rules. |
| `mod_quota_near_default_profile`, `W603` | A Mod nears or exceeds a profile resource ceiling. | Trim resource requests or apply the host's intended profile explicitly. Check cumulative and live reservations. |

### Mounted oracles and proposed checks

| Check | Status | Reproduction and expected behavior |
| --- | --- | --- |
| `concentric-radius-mismatch` | Preview `FRT-RT-006` | Check measured inset and corner radii in Combobox, CommandPalette, and Accordion. Match concentric radii or round the exposed corners. |
| `idle-redraw-leak` | Preview `FRT-RT-008` | A paused Toast parks wake once its visible motion settles. An active finite exit at the sampling cap needs review. |
| `drawlist-focus-indicator`, clipped and offset focus | Preview `FRT-RT-009`, additional geometry cases proposed | Compare Tab-focused and resting DrawLists. Check clippings, physical signed outline offsets, and contrast against the composited backdrop. Include flush Combobox search headers, Studio scrub fields, and transformed local portals. Clear a resting shadow that offsets the focus stroke. |
| `mixed-channel-scrub` | Preview `FRT-RT-010` | Replay a relative edit on two different starting values. Check both value changes, bounds, veto, and cancel. |
| `long-overlay-scrollability` | Preview `FRT-RT-011` | Constrain the popup height and give its options a scroll viewport with positive range. Replay End and wheel to make the last enabled item visible and actionable. Check short lists for unwanted blank space. |
| `interactive-preference-replay` | Preview `FRT-RT-012` | Open, navigate, switch high contrast, reduced motion, or RTL, then select or dismiss. Check live scrim and blur, focus return, receipts, hit geometry, and idle wake. |
| `zero-ink-surface` | Preview `FRT-RT-013` | A settled HUD surface with visible-sized nodes emits visible ink. Use `a11y: .decorative` on passive visual chrome and verify both paint and semantics. |
| `indicator-geometry-alignment` | Preview for supported two-thumb ranges, icon alignment proposed | Align the RangeSlider fill to thumb-center travel. Sample endpoints and midpoint. Match icon stroke to the view box at the presenting scale. |
| `rtl-scrollbar-side` | Preview for overflowing edge-aligned tracks | Verify the track on logical end, including the corner inset. Check custom floating tracks and single RTL icon mirroring separately. |
| `text-scale-2x`, `glyph_descender_self_clip`, `truncated_text` | Preview for supported text samples, full clipped-run coverage proposed | At fixed DPI, compare 1× and 2× glyph coverage after ancestor clipping and sibling reflow. Use `rem`, proportional line height, elastic boxes, and wrapping diagnostics. Include SearchInput descenders, field errors, and InputGroup affixes. |
| `fs_simple_ratio` | Preview metric | Sample resting chrome after warmup. Measure quad eligibility against the 98% target for flat chrome and grids. |
| Focus and state contrast | Proposed | Replay `.hover`, `.pressed`, `.selected`, `.checked`, `.drop_target`, and `.focus_visible` together where relevant. Check the final atomic-slot winners, a dedicated selection indicator, and the composited focus contrast in light, dark, and high contrast. |
| Press and presence motion | Proposed | For each changed press property, measure immediate feedback. Replay first open and mid-exit reopen through enter and exit tracks. Inspect the settled frame separately from transition clipping. |
| Lexical palette resolution | Proposed | Apply `@theme` with a palette and a high-contrast overlay in two subtrees, including a projected slot and portal. Check resolved foreground and background values and independent themed payloads. |
| Field and composite semantics | Proposed | Place required, invalid, and description relations on the actual focus owner. Verify a named icon action, a numeric range with adjustment routes, a single focusable popup trigger, and keyboard navigation for tabs and grouped choices. |
| Overlay dismissal and momentum | Proposed | Exercise one effective close path per opener or dismissal. A read-only `open` needs a handler that reaches the host. Separate a swipeable panel from its inner body scroller and keep late momentum from leaking to the background after close. |
| Editor and collection edit routes | Proposed | Replace external text during IME preedit and discard stale commits. Follow `<=>` or `<=>?` through every wrapper and check the write type and current receipt. Replay keyboard, pointer, and semantic edits, including Primary+Enter on multiline submit. |
| Collection reorder and scroll feedback | Proposed | Reorder adapter keys, recycle the visible window, and check selected and active cues, stale receipts, scrollbar position, and offscreen reveal. Scroll a narrow tab strip and confirm that its indicator shares the active tab's coordinate space. |
| Diagnostic and progress text | Proposed | Keep diagnostics selectable and wrapping. Bind a progress value within the declared range and give the progress indicator a name. Inspect placeholder and selection contrast on the resolved editor fill. |

Preview JSON records `warmup_frames`, `sampled_frames`, and `text_scale` in
`repro`. Findings with unknown contrast backdrops or unproven geometry stay
available for review. `fret preview --check` and `fret skin check` read optional
project-root waivers from `fret-audit-baseline.toml`. A `[[waiver]]` records the
`rule`, relative `file`, optional exact `story` ID, `rationale`, `owner`, and
exclusive UTC `expires` date. Waived findings keep their original evidence in
JSON. Coverage limits retain their own verdict.
