# Fret Design System

Official App, Studio, Game, HUD, and icon packages share the `@fret(1)` compiler,
headless control protocol, and retained renderer. Each package owns its token
namespace and density choices. [Language specification](fret-language-spec.md) |
[Package ABI specification](fret-pkg-abi-spec.md) | [Core contracts](contracts.md) |
[Skin-agnostic controls](adr/0012-skin-agnostic-controls.md) | [Lexical themes](adr/0007-lexical-themes.md)

## 1. Design principles

1. **Make intent legible.** Pair labels with commands, units, shortcut hints,
   and disabled reasons. Never rely on color alone; add shape, icon, or text.
2. **Reveal detail progressively.** Keep resting rows scannable. Reveal secondary
   information on focus, selection, or hover without moving the primary action.
3. **Preserve spatial continuity.** Coupled panes use the same semantic color and
   shape grammar. Anchor each overlay to its opener and resolve its theme and
   direction through lexical ownership.
4. **Keyboard and gamepad first.** Keep focus visible, preserve the active seat,
   and expose command and shortcut hints through the controller contract.
5. **Reflect accepted intent.** Host-settled writes can show a pending cue and
   must preserve a rejected draft with a selectable recovery message.
6. **Prefer undo to confirmation.** Reversible actions use an Undo cue. Reserve
   `ConfirmDialog` for irreversible or high-impact actions and show the impact.
7. **Craft edge states.** Empty, loading, error, rejected, mixed, zero-results,
   disabled, overflow, RTL, 2× text scale, reduced motion, and high contrast are
   designed and verified with the resting state.
8. **Organize around goals.** Group actions by user intent rather than storage
   layout: presets, save flows, selection summaries, and contextual drop zones.

## 2. Tokens, themes, and styling

Declare typed `tokens` and `theme ... for` schemas. Use namespace aliases such as
`$app.surface.base` or `$studio.text.primary`; token paths are statically linked
and cannot contain secret values. A selected palette and an optional high-contrast
overlay are applied with lexical `@theme`. A list applies same-schema themes from
left to right, so the last applicable theme wins. `ThemeScopePool` keeps theme
state outside the node SoA (`0 B/node`) and paint-only switching updates indexed
paint payloads without rebuilding nodes.

Use pure-static `skin` for reusable visual data. A skin may vary over its discrete
parameters and one-node `when` predicates from the closed pseudo-state set:
`.hover`, `.pressed`, `.focused`, `.focus_visible`, `.disabled`, `.readonly`,
`.rtl`, `.selected`, `.checked`, `.indeterminate`, `.open`, `.active`,
`.dragging`, `.drop_target`, and `.invalid`. `@visual_from` makes a controller's
read-only projection explicit. `as export part name: Skin<...>` is the public
customization seam and its capability mask is part of the App ABI.

Keep the precedence model visible in the source: primitive defaults, resting
skin/node values, dynamic pseudo-state responses, then authorized `override part`
or Mod changes. A `.pressed` declaration for an animated property uses `0ms`.
Hover never erases a focus, selection, or checked indicator.

## 3. Shared metric and color language

Use logical edges (`pad_start`, `pad_end`, `text_align: .start`) by default.
Use `dp` for logical control metrics and `rem` for scalable typography. Pair
scalable font sizes with a typed `RatioScale`, such as `line_height: 1.4x`.
Use `.fit`, `.fill`, `1fr`, or `clamp(...)` in the single `w`/`h` slots and give
all scroll axes a bounded viewport.

The App palette is calm and neutral. Quiet surfaces use subtle borders; controls
use stronger borders only when needed for affordance. Selection uses a distinct
accent from the primary action. Destructive states use a tinted resting surface
and a stronger final confirmation state. Text, focus, and disabled colors are
checked against the composited background in light, dark, and high contrast.

The Studio palette is compact graphite with a clear accent and axis colors. Keep
inspector rows dense but readable, align fields to shared columns, and reserve a
diamond for animation keyframes. A short accent bar and reset affordance indicate
an override; a dashed outline indicates an empty assignable reference; a lock,
copy affordance, and reason indicate read-only state.

Game and HUD palettes prioritize peripheral legibility. Use deep slate panels and
an outline over bright scenes, tabular counters, segmented vitals, radial or
sweep cooldowns, and input-device-specific shortcut glyphs. Pair faction and
rarity hues with geometry or text for color-vision independence.

## 4. Component defaults

### Text and focus

- Interactive chrome, labels, tabs, badges, and menu items default to
  `selectable: false`.
- Diagnostics, log bodies, error details, read-only IDs, paths, versions, hashes,
  code, and alert body copy default to `selectable: true`.
- Focus-visible rings use an outward, high-contrast indicator that remains
  visible through ordinary ancestor clips. Invalid state keeps its danger border
  while focus remains independently visible.
- A decorative node uses `a11y: .decorative` to leave painting intact while
  removing semantics and focus. Use `display: .none` or `visible: false` for
  visual hiding.

### Motion

| Interaction | Default | Reduced motion |
| --- | --- | --- |
| Hover and focus color | `80–120ms` ease-out | Apply immediately. |
| Press, check, radio, and selected snap | `0ms` | `0ms`. |
| Switch thumb and disclosure affordance | About `120ms` spring | Settle on the same tick. |
| Anchored popup | `100–150ms` opacity and short offset/scale | Snap to the terminal pose. |
| Edge panel | `160–260ms` directional slide and scrim | Snap and disable nonessential blur. |

Finite essential work keeps its host clock. Nonessential looping motion holds at
its resting frame when reduced motion is active. An interrupted exit can reopen
from its current sample without producing a flash. [Motion ADR](adr/0020-data-driven-motion.md)

### Menus, overlays, forms, and collections

- A modal traps keyboard focus and restores it to its opener. An outside press or
  Escape requests dismissal; close side effects wait for host acceptance.
- A submenu follows a safe corridor and closes when a sibling is intentionally
  entered. A search field inside a live popup retains focus and does not select an
  option merely because it was clicked.
- Long popup content uses a bounded `scroll_view`. Fit short content with a
  capped `h: clamp(0dp, .fit, 320dp)` and verify reachability of the last item
  with long content. A zero-overflow contained axis passes wheel or momentum to
  the next eligible target. [Input contract](contracts.md#contract-3-unified-input-cues-semantics--dock-host-fret-core-fret-a11y-fret-host)
- A `Combobox` keeps focus in its editor while its active option is projected.
  Keyed collections preserve typed `RowKey` values. Range selection uses the
  primary platform modifier and `Shift` extension.
- A secret field uses an opaque revision, fixed geometry, clipping, and redacted
  semantics. It never compares byte length as a public signal.

### Studio ergonomics

`ScrubNumber` separates click-to-edit from drag-to-scrub, uses consistent precision
and snap modifiers across pointer, wheel, and keyboard input, and restores the
baseline on Escape or capture loss. `SplitPanel` advertises its axis-specific
resize cursor, clamps a ratio, and provides a reset gesture. Idle or paused widgets
do not keep an on-demand surface drawing.

## 5. Registry composition

App and Studio can coexist in one `UiTree`, one `DataStore`, and one window.
They can share a host palette preference while retaining lexical token, radius,
and density scopes.

- `@fret_ui/app` provides comfortable forms, dialogs, menus, fields, buttons,
  selection controls, overlays, feedback, and text editors.
- `@fret_ui/studio` provides dense inspector rows, dock tabs, split panels,
  outliner and asset collections, scrubbers, color controls, logs, and toolbars.
- `@fret_ui/game` and `@fret_ui/hud` provide tactical HUD primitives, input
  prompts, meters, cooldowns, radial choices, markers, and gamepad legends.
- `@fret_ui/icons` provides named path data and one `Icon` component. Icon paths
  use a 24×24 view box, physical snapping, and an accessible name when not
  decorative.

Source packages publish only deliberate exports through `[exports]`. Registry
assets are validated like application sources and embedded by `fret-ui-assets`;
the host may layer an authorized source provider for development.

## 6. Craft and verification gates

A component is ready when its controller and at least two independent skins have
been checked for keyboard, pointer, gamepad, IME, semantics, receipts, reduced
motion, RTL, high contrast, and 2× text scale. A visual change also requires
rendered PNG inspection for light, dark, high contrast, and RTL states. The
component craft standard keeps the recurring lint and preview-oracle ledger.
[Component craft standards](component-craft-standards.md) |
[Testing](testing.md) |
[Plan index](plans/README.md)

Use the v1 CLI for the source check and mounted preview. Run the registry parity
test from the Fret checkout after changes to official assets.

```sh
fret check ui/main.fret --builtin --deny-warnings
fret preview ui/main.fret --builtin --check --backend cpu
cargo nextest run --manifest-path kits/Cargo.toml -p fret-ui-assets --test parity
```
