# `.fret` Language Reference (KDL v2)

Fret `0.2.0` UI files (`.fret`) use **KDL v2**. `fret-data` has its own borrowing parser with a
128-level nesting limit and source-located diagnostics. Typed colors and lengths come from Fret's
property schema rather than the KDL parser.
Fret reconciles layouts, styles, semantic tokens, motion, cues, localization, and bindings in place
without recompiling Rust. Invalid reloads leave the live UI intact.

---

## 1. Strict KDL v2 Lexical Rules

| Concept | Valid `.fret` (KDL v2) | Invalid (Will Fail Parse) |
| --- | --- | --- |
| Booleans & null | `#true`, `#false`, `#null` | `true`, `false`, `null` |
| Hex colors | `"#18181b"`, `"#77f5dfcc"` (must be quoted) | `#18181b` |
| Design tokens | `$accent`, `$surface.raised`, `$ns::token` (bare identifier) | `"$accent"` (treated as literal string) |
| Logical `px` / numbers | `16`, `1.5`, `"16px"` | `16px` (bare unit is illegal in KDL v2) |
| Responsive lengths | `"50%"`, `"100vw"`, `"100vh"`, `"10vmin"`, `"10vmax"`, `"1.5rem"`, `"safe-top+12"` or `(pct)50`, `(vw)100`, `(rem)1.5` | `50%`, `100vw` |
| Durations | `"180ms"`, `"0.2s"`, `(ms)180`, `(s)1` | `180ms`, `180` (bare number rejected in `transition`/`animation`) |
| Localization | `(t)"hud.title"` or `"{t('inv.items', count=player.count)}"` | — |
| Comments | `// line`, `/* block */`, `/- node` (slashdash) | `# comment` |

---

## 2. Top-Level Declarations

| Declaration | Syntax | Purpose |
| --- | --- | --- |
| `import` | `import "theme.fret"` / `import "@fret-ui/app/button.fret" as="ui"` | Multi-file composition via hostless `AssetProvider`; tracked for transitive hot-reload |
| `tokens` | `tokens { surface.base "#101419"; accent.primary "#77f5df"; }` | Base design tokens lowered into `PathOrigin::Token` |
| `theme` | `theme "amber" { tokens { ... }; style ".panel" { ... }; }` | Runtime layer. `color-scheme` and `high-contrast` can select separate layers from the presenting surface's preferences |
| `style` | `style ".btn:hover" { bg $accent.hover; transition bg "160ms" ease-out; }` | File-private selector rules, pseudo-states, transitions, animations, and cues. Use `export style` to share a rule through imports |
| `layer` | `layer "reset" "base" "components" "overrides"` / `layer "base" { style "box" { gap 4; }; }` | Declare cascade order or place rules in a named layer |
| `state` | `state "draft_note" "Hello"` | UI-local state defaults (`PathOrigin::Local`), preserved across hot-reload |
| `computed` | `computed "hp_pct" "{clamp(player.hp / player.max_hp, 0, 1)}"` | Glitch-free static-DAG derived paths evaluated in topological `rank` order |
| `keyframes` | `keyframes "pulse" { at 0.0 { opacity 0.4; }; at 1.0 { opacity 1; }; }` | Timeline animations (`offset` in `0.0..=1.0`, paint/transform properties only) |
| `keymap` / `key-context` | `key-context Outliner { bind "F2" "studio.rename"; }` | Installs command shortcuts for one mount |
| `template` | `export template "PlayerHud" { ... }` | Reusable UI subtree with optional `slot "name"` projection points. `export` makes it accessible through imports |
| `extern` *(opt)* | `extern "player.hp" f64 read-only=#true` | Shared host path kind and UI write policy, also recorded in `UiBlueprint::extract_manifest()` |
| `action` *(opt)* | `action "hud.cast"` | Optional action contract recorded in `UiBlueprint::extract_manifest()` |

Each mount owns its `state`, `computed`, and authored token declarations in a unique `MountId`.
Trusted mounts can let Fret allocate that namespace. Theme switches affect that mount's tokens.
Compatible local state survives reload and resets on unmount. Host paths and system tokens are
shared. Conflicting `extern` declarations are rejected, including conflicts across imports or
with another active mount. The declared kind constrains host and UI writes until the final mount
releases the contract. `read-only=#true` blocks UI writes while allowing host updates.

Register `@kit` or `@org/pkg` roots with `PackageRoots` and resolve assets against that table. An
import is resolved from its declaring file, with `..` confined to the current package. Registering a
scope and a nested package under that same scope is an error.
Providers can opt in to lowercase `scheme://path` references such as `asset://sprites/hero.png`
or `rt://preview`. A relative reference from a scheme-qualified file stays under the first path
segment after `://`.

---

## 3. Built-In Tags, Flow Directives & Custom Tags

### Core Visual & Interactive Tags
- **Containers** include `box` and `host_slot id="..."`. Use `scroll_view` (also `scroll-view`) for a built-in scrolling region. It defaults to `scroll-axis=vertical` and also accepts `horizontal` and `both`.
- **Text & Actions** include `text` and the focusable `button`. Use `button "Save"` for a label or `button { icon …; text "Save"; }` for a flex container.
  - `icon` takes SVG `d` data through one or more positional strings or a `path=` value. `view-box="0 0 24 24"` sets the coordinate rectangle and is the default. A positive `stroke-width` draws a stroke in view-box units. Choose `stroke-linecap` (`round`, `butt`, `square`) and `stroke-linejoin` (`round`, `bevel`, `miter`) to control the stroke. With no stroke width, `fill-rule` selects `nonzero` or `evenodd` fill.
  - `mirror-rtl=#true` mirrors icon and sprite content for RTL layouts.
  - Use `text "Release notes" selectable=#true` for read-only prose that users can select by dragging or double-clicking and then copy. `selectable` takes a KDL boolean literal and defaults to `#false`.
- `text_input` (or `text-input`) defaults to single-line editing. `text_area` (or `text-area`) defaults to multiline editing. Both are focusable.
  - Set `multiline=#true` or `multiline=#false` on the editor to select the mode.
  - Enter inserts a newline in multiline mode. Set `primary-enter-submit=#true` on the editor to submit with Command+Enter on macOS or Control+Enter on other platforms. With `bind:value` and `commit="enter"`, this shortcut commits the draft.
  - Both options take KDL boolean literals on the element.
  - `select-all-on-focus=#true` selects the draft once when the editor gains focus. `deselect-on-focus-loss=#false` keeps the highlight on blur. `max-length` limits typed, pasted, and IME-committed text by Unicode scalar count. `caret-blink-ms` sets the half-period in milliseconds, defaults to `530`, and accepts `0` or `#null` for a solid caret. `middle-mouse-paste=#true` requests paste from the host's primary selection. `ime-purpose` accepts `normal`, `password`, `number`, `decimal`, `email`, `url`, `phone`, or `search`.
- **Authored controls** use `fret_base::CONTROL_TAGS` at compile time. Mount with `MountOptions::track_changes` and attach with `BaseRuntime::attach`, or use `BaseRuntime::mount` to compile, mount, and attach in one step. The template supplies the nodes and styles.
- **Media & Engine Seams**:
  - `viewport` can display a `texture`. Set `interactive=#true` to route surface-local pointer coordinates even when the texture is absent.
  - `sprite` and `nine_slice` sample `texture` at the supplied `uv`. `fit` defaults to `fill`. `contain` centers the entire region, and `cover` crops the centered region to the destination. `nine-slice` supplies left, right, top, and bottom insets in source texels. `inset-scale` sets the number of source texels per logical pixel and defaults to `1`.
  - `nine-slice-x` and `nine-slice-y` control the middle slice on each axis with `stretch`, `tile`, or `tile-fit`. `tile-fit` sizes the tiles to fit the nearest whole count. `omit-center=#true` skips the middle cell. `radial-fill` reveals a fraction of a turn from `0` to `1`. `radial-start-angle` uses radians or a string such as `"90deg"`, measured clockwise from the top. `radial-clockwise=#false` reverses the sweep.
  - `viewport` shows a zero-copy external texture. It accepts `texture`, `uv`, `interactive`, and `fit` (`contain` by default, or `cover` and `fill`). The host supplies the sampled region's size for aspect fitting and hit mapping.
  - When a texture asset on a sprite or viewport is loading or has failed, a ready `fallback-texture` takes precedence over `fallback-color`.
  - `src` and `font-src` require an explicit custom tag property. Use `texture` for built-in media nodes and `font-family` to select a font registered by the host.
  - `render-slot id=7` inserts a caller draw at that point in the UI paint order. The integer ID selects the callback's content. Put slots outside isolated opacity and blend layers, or use `viewport` to display a separately rendered texture inside those layers.
  - `custom`: `material="hud_glow.wgsl"` (or `"@pkg/mat"`), supports custom WGSL & vertex-pulled particles

### Flow & Composition Directives (Inside `template`)
- `if "{cond}" { ... }`, followed by `else-if` or `else`, picks one branch. `when="{$env.bp == 'sm'}"` guards an individual element.
- `for item="row" in="{items}" key="meta.id" { ... }` exposes `index` and the current row. A direct list source also supports `bind:value="{row.name}"`. That write addresses the keyed row regardless of reorder. Declare `item-type=int` for scalar items or `field:meta.id=int field:name=string` for object fields. Fret checks access and property types against those declarations even when the list is empty.
- `use "TemplateName" prop=val { ... }` instantiates a template. Declare `param prop "default"` or `param prop required=#true`. An element with `...rest` forwards remaining caller properties. The roots accumulate and deduplicate classes from nested calls. Handlers declared on `use` append to the root's handlers, from the innermost declaration out to the caller.
- Compound template names use dots, as in `template Dialog.Trigger { ... }`. Use `use Dialog.Trigger` locally and `use app::Dialog.Trigger` for a template exported through an import aliased as `app`.
- Use `param disabled: bool = #false` or `state count: int = 0` to declare a type. Types include `bool`, `int`, `float`, `string`, `color`, `action`, `vec2`, `vec3`, `vec4`, `list`, and `any`. An `action` can default to `#null`. Declare `state` directly inside a template for one value per live instance. Use `MountedBlueprint::instance` to obtain a node's instance and `local_path`, `get_local`, or `set_local` to access its declarations. Keyed reorder and compatible reload retain the instance. Removing an instance retires its handles and local paths.
- A `use` body may mix ordinary content for `slot default` and named content such as `slot footer { ... }`. Named inputs must match a slot in the target template. A template can check `has_slot('footer')` and supply `slot cell item="{row}"` to expose `item` to projected content.
- `slot trigger merge-props=#true role=button class=trigger { ... }` applies its properties and handlers directly to a single projected element. The projected element keeps its tag and identity. Its properties take precedence over slot defaults, including for the sole write binding of each property. Classes accumulate and deduplicate. Projected handlers run before slot handlers. An empty slot renders its fallback body. Multiple roots and ambiguous roots such as a bare `if` or `for` are errors.
- Classes can interpolate strings (`class="button {variant}"`) or depend on booleans (`class:is-open="{open}"`). Style selectors support attributes (`[variant='outline']`), `:rtl`, and exposed component parts (`::part(header)` matches `part="header"`).
- Declare `layer="popover" anchor="#trigger" placement="below-start" bind:open="{is_open}"` for an anchored overlay. `layer` accepts `modal`, `popover`, `menu`, `tooltip`, and `persistent`; Escape and backdrop dismissal update the open binding when enabled.
- Give interactive nodes an explicit `id="..."`. Sibling flow nodes require distinct IDs when present. A row key also identifies a single root when its loop has an `id` or a distinct direct source path among siblings. On source reload, focus, scroll, IME drafts, and gestures migrate when the explicit identity, tag, write bindings, and editor configuration match and the enclosing scope survives. A positional `slot` resets sessions in its projected children on reload. Runtime flow or theme refreshes can also preserve unchanged unkeyed sessions.

#### Lexical context

Use `provide "name" "{expr}"` to expose a read-only value to the lexical body. `consume "name"`
introduces that value into expressions in the consuming body. Use `as=alias` to give it a local
name. `writable=#true` exports the original writable path, so the consumer may use `bind:` or
local write actions. A consumer without a provider is diagnosed at its declaration. Each nested
provider shadows the same name within its own scope.

Projected content inherits the caller's providers plus the target template's top-level providers.
A provider inside the target's private implementation does not change the projected scope.
Each template instance also owns its own reactive `computed` declarations.

```kdl
template Dialog.Root {
    state open #false
    provide "dialog.open" "{open}" writable=#true
    computed caption "{open ? 'Close' : 'Open'}"
    text "{caption}"
    slot
}
template Dialog.Trigger {
    consume "dialog.open" as=open
    button "Toggle" { on click { set open "{!open}"; }; }
}
template Main {
    use Dialog.Root { use Dialog.Trigger; }
}
```

### Third-Party Extension Tags (`CustomTagSpec`)
External crates register `TagSpec` descriptors with `PropSpec` and `PartSpec` entries for custom tags. Static checks and candidate mounts use the same tag descriptors as the controller. Controllers that consume incremental `MountDelta` updates compile with the tag specs and set `MountOptions::track_changes` when mounting.

### Control Parts

| Tag | Controller Parts and State |
| --- | --- |
| `slider` | `track`, `thumb`, optional `fill`; `bind:value`, `min`, `max`, `step`, `orientation` |
| `drag_number` | `input`, optional `handle`, `decrease`, `increase`, `fill`, and `feedback`. Bind the number with `bind:value`. Configure the numeric range and presentation with `min`, `max`, `step`, `precision`, `unit`, and `drag-speed`. |
| `select` | `trigger` and `content`, with keyed `option` parts and optional `value-label`, `option-label`, and `group` parts. Use `bind:value` for the selected key. Place long option lists in a `scroll_view`. |
| `menu` | `content`, optional `trigger`, and `item` or `entry` parts. Use `bind:open` for open state and `menu_item_checkbox` or `menu_item_radio` for selectable entries. Use `menu_bar` for keyboard navigation and share `menu-group` across menus that switch on hover. |
| `tabs` | One or more `tab` parts, with optional `strip`, `panel`, `close`, and `indicator` parts. Tabs and panels share an `item-key` or `id`, and `bind:value` holds the selected key. `on-close` requests closure. |
| `tree_view` | `content` plus row `item` parts and optional `trigger`, `indent`, and `input` parts. Use stable row keys and `bind:value` for selection. Select an authored row with `row-template`. |
| `split_pane` | `first`, `second`, and `handle`. `bind:value` is the first pane’s fraction. |
| `scroll_bar` | `track`, `thumb`; optional `viewport` part, or virtual `content-size` / `viewport-size` and a bound offset in `bind:value`. With a `scroll_view part=viewport`, the track overlays the viewport without taking layout space. `visibility` accepts `scrolling`, `hover`, or `always`. |
| `toggle` | `trigger`. Use `bind:value` for checked state. |
| `dialog` | `content`, optional `trigger`, and optional `close` parts. Use `bind:open` for open state. |

Give interactive parts explicit IDs for session-preserving hot reload. Keep the underlying value
in `DataStore`; apply host-owned `UiAction::SetPath` edits there, then flush `BaseRuntime`.
The runtime updates the presentation for engine edits and Undo without replacing an active draft.

### Accessibility

```kdl
template Field {
    text_input id=control labelled-by="#name" described-by="#hint" aria-invalid="{invalid}"
    text "Roughness" id=name
    text "Enter a value from 0 to 1" id=hint
    button "−" role=button aria-label="Decrease roughness"
}
```

`labelled-by` and `described-by` each refer to one explicit `id` with a `#` prefix. A link can point
forward or across containers in the same template instance and keyed `for` row. Each mount, `use`
instance, and row has its own scope. Ordinary slot content keeps the caller's link scope. A scoped
slot with exported arguments can pass a reference to a node in the projecting template, for
example `slot control label_ref="#field-label"`. Ordinary nested wrappers preserve that link scope.
Missing, ambiguous, and self references resolve to an empty link. Mount reconciliation updates
the links when targets appear, disappear, or change on reload.

`aria-label` sets the accessible name and `aria-invalid=#true` sets the invalid semantics flag and
matches `:invalid`. `aria-hidden` is a boolean on any element. In Fret, `#true` excludes the subtree
from paint, input, focus, and accessibility projection without removing it from layout. `#false`
clears authored hiding and makes the node eligible again unless another rule or an ancestor hides
it. Clearing the flag does not move focus back automatically.

Supported `role` values include `box`, `text`, `textbox`,
`textarea`, `button`, `img`, `viewport`, `custom`, `scroll-view`, `scrollbar`, `checkbox`, `switch`,
`radio`, `radiogroup`, `combobox`, `listbox`, `option`, `menu`, `menuitem`, `menuitemcheckbox`,
`separator`, `tree`, `treeitem`, `tablist`, `tab`, `tabpanel`, `spinbutton`, `slider`, `splitter`,
`dialog`, `alertdialog`, `table`, `row`, `columnheader`, `cell`, `progressbar`, `alert`, `status`,
`menubar`, `menuitemradio`, `toolbar`, `tooltip`, `meter`, `form`, `heading`, `link`, `list`,
`listitem`, `grid`, `gridcell`, `navigation`, `main`, `region`, and `group`.
Use `auto` or `#null` to infer the role. Unknown literal role names are errors.
Semantic properties accept one-way expressions. `aria-orientation` sets a radio group's navigation
axis. `aria-valuenow` sets a progress indicator's numeric value on the 0–100 scale. Flush the mount
to apply reactive changes to its semantic nodes.

### Attaching Rust Subtrees

Use `host_slot id="viewport_tools"` for a plain host container in a trusted mount, or register a custom tag when the controller needs authored props. Rust children retain their sibling order while the container survives a reload. Removing or retagging a `host_slot` removes its attached subtree. Mounts that track changes report the old slot in `MountDelta::removed`. `slot "name"` projects template content and belongs to the blueprint. `MountedBlueprint::check_ownership` reports Rust attachments to ordinary blueprint nodes. Write blueprint-bound values through `DataStore`. [Tree ownership](./adr/0003-fret-kdl-grammar-and-hot-reload.md#5-tree-ownership--single-patch-path)

For a `tree_view`, put a `host_slot` with `part=content` inside a vertical `scroll_view`. Set
`row-template="MyRow"` to mount fixed-structure row instances with writable string state
`row_key` and `label` and one `part=item`. The name first matches an entry in the current module
exactly, then resolves in the `tree_view` element's file namespace. Imported row templates must
be exported. The host still supplies the model with `BaseRuntime::set_tree_view_rows` for each
mount. `row-capacity` defaults to 32 and must cover the visible rows and any pinned row. Values
below 1 are clamped to 1. `row-overscan` defaults to 2 and is clamped to `0..row-capacity`.
An empty or unresolved name leaves the logical rows in place without rendering a row skin.
Bindings and source reloads update the declarative skin. An explicit `set_tree_view_skin`
override takes precedence across reloads.

---

## 4. Bindings, Expressions & Events

### One-Way & Two-Way Bindings
- **One-way**: `value="{player.name}"`, `bg="{is_ready ? '#16a34a' : '#334155'}"`, `text="HP: {player.hp}/{player.max_hp}"`
- A whole binding such as `row-template="{row-template}"` resolves an exact hyphenated declaration in the template. Put spaces around `-` to subtract values with the same names.
- **Two-way**: `bind:value="{crew_note}" commit="change"` (`commit` accepts `"change"`, `"blur"`, or `"enter"`). The last declaration of the canonical property supplies the binding and value. A caller's forwarded property overrides template defaults. A literal or one-way property clears the write target. Direct authored children of a toggle can read its effective `checked` value using `$self.checked`.
- `UiAction::SetPath` carries the originating `seat`, presenting root (`surface`), `tx`, and optional `channel`. An explicitly declared flat key such as `position.x` takes precedence over the dotted vector component. `position[0]` always selects the first channel of a declared vector. For host edits, use the canonical `path` to fetch the latest vector and merge the action's channel onto it. Capture that channel's baseline on `Begin` and merge it back on `Cancel`.
- **Events** use `on-click="hud.cast"` or `on-click="{on_click}"`. Use `<pkg>.<action>` namespacing in reusable packages. `arg="{row.id}"` supplies the `UiAction::Trigger` payload. Triggers include the seat, presenting root, and transaction. A container with `pointer-filter="ignore-self"` passes empty space through while its children can receive hits. `stop-propagation=#true` ends pointer bubbling at that container. `on-context-menu` handles a secondary press, Context Menu, Shift+F10, and accessible invocation. Its action also carries the opening point.
- **Drag and drop** uses `draggable=#true` with an application-defined integer `drag-kind`. `drag-handle` accepts a nonnegative integer, a decimal string for the full `u64` range, or a bound list of handles. `drag-effect` defaults to `move` and also accepts `copy` and `link`. `drag-preview="self"` paints the source subtree under the pointer. Use `drag-preview="#preview"` to reference another laid-out subtree in the same template scope. A drop target supplies `drop-kinds` as an integer, comma-separated kinds, or a bound list. Include `external-files` for OS file drops. `drop-zones` accepts `inside`, `horizontal` or `vertical` thirds, `vertical-split` halves, and `vertical-inset` quarters around an `inside` zone. `on-drag-start`, `on-drag-end`, `on-drag-cancel`, and `on-drop` use the normal action routing. `drop-allow-ui-descendant=#true` enables descendant targets for controls whose host validates the model hierarchy.
- `on-double-click="studio.open"` emits a `UiAction::Trigger` on a primary-button double-click.
- `on-submit` on a single-line editor runs on Enter and receives only the authored action argument.
- `clear-text="#query"` activates the linked editor, clears its draft, and applies its write policy.
  `clear-on-escape=#true` uses the same edit path. Active IME preedit receives Escape first.

```kdl
button "Save" {
    on "click" {
        set "saved" "{true}"
        emit "document.save" arg="{draft}"
    }
}
```

Each bounded `on` block evaluates in source order against its staged local values. A host path
written in the block cannot be read by a later operation. Fret validates the entire block and any
required confirmation before publishing local writes or host actions. Host writes from a single
invocation share a transaction ID.

### Shortcuts and Commands

```kdl
keymap {
    key-context Outliner {
        bind "F2" "studio.rename" route="hover-then-focus"
        bind "Primary+K R" "studio.rename"
    }
}
template Main {
    box key-context=Outliner context-slot:document="{document_id}" {
        box focusable=#true context-slot:target="{selection_id}"
        box context-slot:document=#null context-slot:pane="workspace"
    }
}
```

Each `context-slot:<key>` accepts a literal or one-way binding. Use small IDs or values. Each key
inherits independently from the nearest provider on the command route. `#null` masks that key,
blocking inheritance from ancestors and workspace fallbacks.

`bind` defaults to `route="focus"`. `route="hover-then-focus"` first tries the live hit at the
seat's remembered pointer position on the active surface. A disabled match consumes the shortcut
and preserves its reason on either route. Hidden commands are excluded from initial matching. The
hover route leaves keyboard focus in place. A gamepad stroke cancels a pending hover chord and uses
the focus route.

When a complete shortcut is also a prefix, Fret waits one second for another stroke. The first
stroke captures the context for the whole chord, including timeout execution. The pending chord
cancels when that context becomes invalid. Active editing restricts shortcuts to bindings marked
`allow-in-text-input=#true`, with priority given to the editor's own edit keys. Active IME preedit
blocks shortcuts. `UiTree::pending_key_chord` exposes the current prefix.

Register command descriptions, default arguments, and availability with `UiTree::commands_mut`.
When a command opens an authored menu or palette, pass its captured context to
`UiTree::set_next_layer_command_context` before setting the open binding. Once the panel is open,
evaluate with `UiTree::evaluate_overlay_command` and the snapshot from `UiTree::layer_command_context`.
Pass the snapshot carried by the selection action to `UiTree::execute_overlay_command`. It is valid
only for that opening of the panel. Context-menu triggers carry their opening context and point.
`placement="context-menu"` inherits the trigger's captured hit route, including any slots from a
child of the event handler's node.

### Native Overlays and Focus

- An overlay's `placement` can be relative to `anchor="#trigger"` (for example, `below-start`), `viewport-center`, `viewport-top` with `placement-inset`, `point` with a Vec2 `placement-point`, or `context-menu` with the point from its anchor's last context invocation. `placement-size` accepts space-separated `match-anchor-width`, `min-anchor-width`, `fit-available-main`, and `fit-available-cross`. `hide-when-detached` also tracks the opener's identity across virtual row reuse.
- Resolved placement projects `data-side` (`top`, `bottom`, `left`, `right`) and `data-align` (`start`, `center`, `end`) for selectors. `data-popup-open="true"` clears when closing starts. Side and alignment remain available until the layer closes. `UiTree::layer_placement` exposes the arrow edge, its offset along the popup edge in logical pixels, and `[available_width, available_height]` in logical pixels. An anchored popup scales and rotates around the arrow point by default. Set `transform-origin="center"`, `transform-origin="left bottom"`, or a normalized Vec2 binding to override that pivot.
- `--available-width` and `--available-height` are numeric, popup-local expression inputs in logical pixels. Use them in element properties or style declarations such as `max-height "{--available-height}"`. Bindings update when placement changes. Both inputs evaluate to `#null` before placement settles and after the layer closes.
- A `layer=modal` places `scrim-color` and `backdrop-blur` behind the topmost active dialog. Escape and primary backdrop presses request dismissal. The host decides before focus or drafts change. An exiting dialog no longer owns the scrim or blocks new input. `block-shortcuts=#true` confines shortcut matching to the active layer.
- `focus-scope=#true` groups navigation, and `focus-scope=trap` also contains sequential focus. `nav-up`, `nav-down`, `nav-left`, and `nav-right` take a scope-local `"#id"` or `block`. `nav-trap` contains automatic focus movement along `horizontal`, `vertical`, or `both`. `forward-focus="#id"` delegates focus to a descendant in the same instance.
- `tooltip="Text"` registers a native tooltip. Pointer dwell, focus-visible without delay, and warm transfer across gaps share the surface clock.

### Expression Grammar (`CompiledExpr` Static DAG)
- **Operators** (lowest to highest precedence):
  - Ternary and coalescing: `cond ? yes : no`, `value ?? fallback`
  - Logical: `||`, `&&`, unary `!`
  - Equality & comparison: `==`, `!=`, `<=`, `>=`, `<`, `>`
  - Arithmetic: `+`, `-`, `*`, `/`, `%`, unary `-`
  - Field, vector component, and index access: `row.stats.hp`, `position.x`, `items[index]`
- **Built-in Functions** include `clamp`, `min`, `max`, `round`, `len`, `abs`, `floor`, `ceil`, `lerp`, `pct`, `px`, `contains`, `lower`, `trim`, and `t('key', domain='inventory', context='toolbar', plural=count, fallback='…')`. Format a number with `{value:.2}` and escape braces with `{{` or `}}`.
- `filter_contains(items, 'label', query)` returns the records whose named text field contains the trimmed query, ignoring case. It preserves order and returns the original list for an empty query.
- `$self.width`, `$self.height`, `$self.content-width`, and `$self.content-height` read the current node's last settled layout in logical pixels. They read as zero before its first layout. Width and height describe the border box. Content extents include overflowing content and the natural size of a revealed box. Each metric can refresh each subscribing property once per independent layout update. A change can propagate to other bindings through later layout passes within that limit.
- **No loops, closures, or arbitrary side effects**: All expressions compile to a flat bounded RPN instruction stream (`max_expr_ops`), guaranteeing deterministic sandbox execution.

#### Color Functions

Color expressions use straight linear RGBA. `rgba(red, green, blue, alpha)` decodes sRGB channels in
`[0, 255]` and takes opacity in `[0, 1]`.

- `alpha(color, factor)` multiplies the existing opacity. Use `with_alpha(color, opacity)` to assign an absolute opacity.
- `mix(from, to, amount)` interpolates alpha and premultiplied OKLab components. The result keeps straight linear RGB, including HDR values. Mixing transparent red with opaque blue halfway produces blue at half opacity. Zero-alpha mixes return transparent black.
- `lighten(color, delta)` and `darken(color, delta)` adjust OKLCH lightness. They preserve opacity and reduce chroma as needed to fit the linear sRGB gamut at the input's peak range.

Factors, opacity, mix amounts, and lightness deltas clamp to `[0, 1]`. Non-finite arguments evaluate to `null`.

---

## 5. Style Properties, Canonical Aliases, Pseudo-States, Motion & Cues

### Canonical Property Aliases
| Shorthand | Canonical Property | Scope |
| --- | --- | --- |
| `bg` | `background` | All nodes |
| `color` | `text-color` | All nodes |
| `color-matrix` | `filter` | All nodes |
| `align` | `align-items` | All nodes |
| `atlas` | `texture` | `sprite`, `nine_slice`, `viewport` |
| `text`, `label` | `value` | `text`, `button`, `text_input` / `text-input`, `text_area` / `text-area` |

### Supported Style & Text Properties
- **Layout (`taffy 0.16`)** includes `display` (`none|flex|grid`), `width`, `height`, `min-width`, `max-width`, `min-height`, `max-height`, and `aspect-ratio` (a positive number or width-to-height string such as `"16 / 9"`). Flex and positioning properties include `direction` (`ltr|rtl|inherit`), `flex-direction` (`row|column|row-reverse|column-reverse`), `flex-wrap` (`wrap|nowrap|wrap-reverse`), `flex-grow`, `flex-shrink`, `flex-basis`, and `position` (`relative|absolute|sticky`). `align-items` accepts `start|center|end|stretch|baseline`. `align-self`, `justify-items`, and `justify-self` also accept `auto`. `align-content` adds `auto` to the `justify-content` values of `start|center|end|stretch|space-between|space-around|space-evenly`. `row-gap` and `column-gap` set spacing per axis. `border-start-width` and `border-end-width` follow the layout direction. Edge groups `padding`, `margin` and `inset` support `-start`, `-end`, `-top`, `-bottom`, `-left`, `-right`, `-x`, and `-y`.
- **Grid** accepts `grid-template-columns` and `grid-template-rows` such as `"repeat(auto-fit, minmax(12rem, 1fr))"`. Use `auto-fill` to keep empty tracks. `grid-auto-columns` and `grid-auto-rows` size implicit tracks. `grid-auto-flow` accepts `row`, `column`, `"row dense"`, and `"column dense"`. `grid-column` and `grid-row` accept `auto`, a nonzero line number, `"span 2"`, `"1 / 3"`, or `"2 / span 2"`. Set `justify-items` for the container and `justify-self` for an individual item.
- **Lengths** accept `min-content` and `max-content` for width, height, flex basis, and supported grid track sizes. Taffy 0.16 accepts numeric lengths, percentages, and `auto` for the `min-*` and `max-*` constraints. Quote composite lengths such as `"clamp(12rem, calc(50% - 8px), 90vw)"`. The expressions support nested `calc`, `min`, `max`, `clamp`, arithmetic, and `px`, `%`, `rem`, `vw`, `vh`, `vmin`, and `vmax`. Percentages use the property's layout basis. Non-finite arithmetic resolves to zero.
- **Clipping and scrolling** use `clip-children=#true` to clip descendants on both axes. `reveal-width` and `reveal-height` scale the corresponding outer layout axis by a fraction from zero to one. Descendants keep their natural layout and are clipped on the revealed axes. `scroll-axis` accepts `vertical`, `horizontal`, and `both`. `scroll-mode=reserve` keeps scrollbar space allocated even when the content fits. `overflow-anchor=auto` preserves visible content when preceding content shifts. Set `overflow-anchor=none` to opt out. `overscroll-behavior=contain` stops scroll chaining at the container boundary. The default is `auto`.
- **Sticky positioning** keeps the node in flow and offsets it visually as its scroll viewport moves. Use `inset-top`, `inset-bottom`, `inset-left`, or `inset-right` to select the pinned edges. Percentages use the nearest scroll viewport. The parent's content box limits the offset.
- **Embedded viewports** accept `stretch-shrink` as a positive target-resolution divisor. For example, `stretch-shrink=2` halves both dimensions reported by `UiTree::viewport_target_size` while keeping the fitted display region unchanged.
- **Polygon clipping** uses `clip-path="polygon(15% 0%, 100% 0%, 85% 100%, 0% 100%)"` to clip the node and its inline descendants, including pointer hits, without an intermediate texture. Supply three to eight strictly convex vertices in either winding. Each coordinate is a percentage of the corresponding border-box dimension or a logical `px` offset from its origin. Mixed units are checked in a `100 × 100` reference box and resolved again at layout size. If the resolved shape is no longer convex, it is empty. `clip-path=none` removes the clip.
- **Visual & Hit-Test** properties include `background` (`bg`), `border-color`, `radius`, `shadow-blur`, `text-color` (`color`), `tint`, `opacity` (`0.0..=1.0`), `cursor` (CSS-style names such as `auto`, `pointer`, `text`, and `ew-resize`), `pointer-filter` (`pass|stop|stop-scroll|ignore-self|ignore-tree`), `stop-propagation` (`#true|#false`), `z-index`, `focus-mode` (`none|click|all|accessibility`), `focusable` (`#true|#false`), `tab-index`, `translate-x`, `translate-y`, `scale-x`, `scale-y`, and `rotation`.
- **2.5D transforms** add `skew-x`, `skew-y`, `rotate-x`, `rotate-y`, `translate-z`, and `perspective`. Angles use radians or strings such as `"12deg"`. Depth and camera distance use logical pixels. Positive `translate-z` approaches the camera, and non-positive `perspective` disables the camera effect. The default `origin-x` and `origin-y` are both `0.5`. Transforms affect paint and pointer geometry, not layout.
- Use `hit-slop` with a length to expand a pointer target on all four sides without changing layout or paint. For example, `width 1; hit-slop 2.5` makes a 6px-wide divider target. Ancestor clips and input eligibility still apply.
- **Quad decoration** supports `border-style` (`solid|dashed`) and `background-clip` (`border-box|padding-box`). The default `border-box` places the border over the fill. `padding-box` keeps the fill inside a solid border. Dashed borders always use `border-box` so their gaps still show the fill. `ring-color`, `ring-width`, and `ring-offset` paint a focus ring around a visible quad.
- **Shadows** use `box-shadow` with `"[inset] <x> <y> [blur] [spread] <color>"` entries separated by commas. Up to eight entries paint in declaration order. `none` clears the stack. Lengths are logical pixels and may use a `px` suffix. Blur cannot be negative. Zero blur produces a sharp edge. The `shadow-*` properties edit the first outer entry, and `inset-shadow-*` properties edit the first inset entry. This lets a theme set a bevel with `inset-shadow-offset-y 1` and `inset-shadow-color $rim.highlight`.
- **Gradients** use `gradient` with `linear-gradient(...)`, `radial-gradient(...)`, `conic-gradient(...)`, or `none`. A leading `in linear`, `in srgb`, or `in oklab` selects the interpolation space. Linear gradients accept an optional angle. Radial gradients accept `at <x> <y>`. Conic gradients accept `from <angle>` and `at <x> <y>`. Separate these headers from the stops with commas. Angles measure clockwise from positive X and accept `deg`, `rad`, or `turn`. Unitless angles are radians. Centers default to `0.5 0.5` and accept normalized numbers or percentages. Supply two to eight hex, `rgb(...)`, or `transparent` stops. Offsets accept `0..1` or `0%..100%`, and omitted offsets are evenly spaced between their neighbors. `gradient-start`, `gradient-end`, and `gradient-angle` provide a two-stop linear fill.
- **Backdrop blur** takes a radius in logical pixels and samples earlier paint under any visible node on a screen overlay or offscreen texture. A declarative modal applies its radius once to the full backdrop. `backdrop-saturation` defaults to `1` and uses `0` for a grayscale blur.
- **Isolated compositing** uses `isolate-layer=#true` or a non-default `blend-mode`. Modes include `src-over`, `multiply`, `screen`, `additive`, `darken`, `lighten`, `subtract`, and `dst-in`. To mask a subtree, isolate a parent, paint its content first, then place a `blend-mode=dst-in` child last. The mask can be an icon, a gradient, or a texture. Its alpha keeps or removes the earlier content without painting the mask's color. A faded node also isolates when its paint overlaps its contents, applying group opacity once.
- **Color filters** compose `grayscale`, `saturate`, `brightness`, `contrast`, `hue-rotate`, and `sepia` in authored order. For example, `filter "grayscale(1) brightness(1.2)"` filters the isolated subtree. Use `none` to clear the filter.
- **Initial overlay focus** uses `autofocus=#true` on a descendant. A modal or popover picks the first available candidate in tree order when it opens. An available `Layer::initial_focus` supplied by the host takes precedence. A popover without an initial target leaves focus where it was.
- **Typography (`parley 0.13`)** includes `font-family`, `font-size`, `font-weight`, `font-style` (`normal`, `italic`, `oblique`, or `"oblique 12deg"`), `text-overflow` (`clip|ellipsis|middle-ellipsis`), `max-lines`, `text-align`, `vertical-align` (`top|center|bottom`), `text-direction` (`auto|inherit|ltr|rtl`), and `locale` (BCP-47, for example `"he-IL"` or `"zh-Hans"`). `line-height 20` uses logical pixels and `(x)1.4` or `"1.4x"` multiplies the font's line height. `letter-spacing` accepts `normal` and signed logical pixels. `font-features "tnum, ss01, liga=0"` accepts comma-separated OpenType tags with optional unsigned values. An explicit `tnum` value overrides `font-variant-numeric "tabular"`. `font-variations "wght 550, wdth 90"` sets available variable-font axes.
- **Text wrapping** uses `overflow-wrap` (`normal|anywhere|break-word`), `word-break` (`normal|break-all|keep-all`), and `white-space` (`normal|nowrap|pre|pre-wrap|pre-line`). `word-spacing` uses logical pixels. `font-width` accepts a ratio such as `0.75` or a percentage string such as `"75%"`.
- **Text reveal and effects** count extended grapheme clusters with `visible-chars` or use `visible-ratio` from `0` to `1`. `visible-chars-mode` defaults to `after-shaping` to keep line breaks stable. `before-shaping` lays out only the revealed prefix. `text-effect` accepts `wave`, `shake`, `pulse`, `fade`, `rainbow`, and `jitter`, with numeric arguments as in `text-effect "wave(4, 0.5, 6)"`. Reduced motion restores the neutral appearance.
- **Optical text bounds** use `text-box-trim "auto"` by default. Single-line text inputs and leaf buttons trim from their cap top to the alphabetic baseline. Ordinary and multiline text keep their line boxes. Use `none` to opt out, `cap-alphabetic` to trim explicitly on any text node, or `cap-baseline` to keep the space below the final baseline. Trimming adjusts layout and the shared text origin. It does not remove ascender or descender ink.
- **Text paint** supports `text-shadow-offset-x`, `text-shadow-offset-y`, and `text-shadow-color` for a hard offset shadow. `text-stroke-width` and `text-stroke-color` draw an outline behind the fill. `text-decoration` accepts `none` or a space-separated combination of `underline`, `line-through`, and `overline`. `text-decoration-color` defaults to the text color and `text-decoration-thickness` defaults to font metrics. `text-underline-offset` sets the baseline distance below for underline and above for line-through when specified. Overline follows the line ascenders. Distances use logical pixels and effect colors accept theme tokens.
- **Text input and semantics** expose `placeholder`, `secret`, `test-id`, `aria-expanded` and `aria-live`. `caret-color`, `selection-color`, and `placeholder-color` accept theme tokens. `secret` masks the visual value. Configure the backing host path as secret to enforce data privacy.

### Selectors & Pseudo-States

Selectors combine tags, classes, IDs, attributes, parts, and pseudo-states on one node.
`:not(.quiet:hover, [data-side='top'], ::part(header))` excludes a node when any argument matches.
Each argument must be a single compound selector. Combinators and nested `:not(...)` are invalid.

The supported pseudo-states are `:hover`, `:active`, `:focus`, `:focus-visible`, `:focus-within`,
`:focus-visible-within`, `:engaged`, `:disabled`, `:drag-over`, `:checked`, `:selected`, `:invalid`,
`:read-only`, `:indeterminate`, `:open`, `:exiting`, `:starting`, `:ending`, `:empty`,
`:placeholder-shown`, `:dragging`, and `:resizing`. Motion drives `:starting` and `:ending`.

`[data-key]` and `[data-key='value']` match authored attributes and runtime attributes supplied by
controllers. Each runtime channel owns its own value. A selector matches any owner's matching entry,
and a change to a watched key refreshes only its node.

`disabled=#true` sets the disabled state for input, focus, and accessibility. It also accepts a
boolean binding. Descendants match `:disabled` while an ancestor is disabled. A node matches
`:focus-within` when it or a descendant holds focus. `:focus-visible-within` applies when that focus is visible.
`:engaged` marks a node whose focused gamepad seat has engaged it.

### Cascade Layers

Declare the order with `layer "reset" "base" "components" "overrides"` and put rules in blocks such
as `layer "components" { style ".button" { gap 4; }; }`. Layers are shared by name within the loaded
document. Order declarations register names first in import resolution order. A block with an
undeclared name registers it on first occurrence after the explicitly ordered layers. Repeated names
retain their assigned position. Use `export style` inside a layer to opt into cross-file visibility.

Unlayered rules win over layered rules. A later layer wins over an earlier layer. Within a layer,
compare specificity by IDs, then classes plus attributes and pseudo-classes (including `:rtl`), then
tag or part. `:not(...)` adds the greatest specificity among its arguments. Ties favor selectors
that match caller-supplied classes, then the last rule in source order. Inline literals and bindings
win over stylesheets. Active transitions interpolate on top of the resolved value without changing
the write target.

### Motion & Sensory Cues (Inside `style` Blocks; `cue-*` Also Allowed Inline)
- **Animatable properties (`MotionProperty`)** include `opacity`, `background`/`bg`, `border-color`, `color`/`text-color`, `tint`, `translate-x`/`translate-y`/`translate-z`, `scale-x`/`scale-y`, `rotation`, `skew-x`/`skew-y`, `rotate-x`/`rotate-y`, `perspective`, and `origin-x`/`origin-y` (normalized to the layout rectangle).
- **Custom material channels** use `material-param.float.0` and `material-param.vec4.16`, with an aligned byte offset in the 64-byte payload shared with the shader. The same property name works for literal values, bindings, transitions, springs, and keyframes.
- **Transition**: `transition bg "160ms" ease-out` or `transition opacity duration="200ms" curve=linear`
  - Supported curves: `linear`, `ease`, `ease-in`, `ease-out`, `ease-in-out`, `cubic-bezier x1 y1 x2 y2`, `spring response damping`, `steps count start|end`.
- **Animation** uses a named `keyframes` block. For example, `animation pulse "1s" linear delay="80ms" iterations=2 direction=alternate fill=both`. Iterations default to one and also accept `infinite`. Direction defaults to `normal`. Keyframes accept theme tokens and interpolate colors in premultiplied linear space. Use `track=pulse` and a distinct track name on a second `animation` declaration to play them concurrently. `animation #null` clears the default track, and `animation #null track=pulse` clears the named track. `animation-delay="{index * 35}ms"` or a numeric millisecond binding overrides the node's delay. `UiTree` can pause, resume, seek, or change the playback rate of a selected track using caller-clocked playback. `None` selects the default track, zero rate holds, and negative rates play backward.
- **Fill** defaults to `none` and restores the underlying value when the timeline ends. Use `backwards` to apply the first sample during a delay, `forwards` to retain the last sample until the next update, or `both` to combine them.
- **Enter and exit** can share a resting `transition opacity "160ms"` with `:starting` and `:ending` rules setting opacity to zero. `:starting` lasts until the next animation tick. Departing `if` branches, keyed `for` rows, and overlays match `:ending` and `:exiting` while inert. They may also use a finite timeline such as `exit fade-out "160ms" ease-in`. Reopening during exit continues from the current interpolated value.
- **Layout motion** is opt-in with `layout-transition "180ms" ease-out`. Layout solves at the destination, and a temporary transform interpolates from the previous visual bounds. Use `on-animation-start`, `on-animation-end`, `on-animation-cancel`, and `on-transition-end` for lifecycle events. Inside `keyframes`, `at 0.35 { cue "cues/ready"; emit "hud.ready"; }` queues markers when playback crosses that point.
- **Sensory cues** use an asset URI or `#null` and optional `haptic="none|light|medium|heavy"` and numeric `param`. In addition to pointer, focus, and overlay cues, controls can configure `cue-navigate`, `cue-confirm`, `cue-cancel`, `cue-invalid`, and `cue-boundary`. `UiTree::drain_cues()` includes the originating `SeatId` and keeps cues separate from Undo.

---

## 6. The 36 Canonical Semantic Tokens (`ADR-0009`)

Official `.fret` registries (`fret-ui-app`, `fret-ui-studio`) share these 36 semantic tokens. A registry may add names for its own density, rim treatment, tinted statuses, and axes. Import its templates and themes under the same alias to isolate those names, for example `$app::control.height` and `$studio::control.height`.

| Group | Canonical Token Names |
| --- | --- |
| **Surface (5)** | `surface.base`, `surface.raised`, `surface.elevated`, `surface.overlay`, `surface.input` |
| **Text (5)** | `text.primary`, `text.secondary`, `text.muted`, `text.disabled`, `text.on-accent` |
| **Accent (4)** | `accent.primary`, `accent.hover`, `accent.active`, `accent.subtle` |
| **Border (4)** | `border.subtle`, `border.default`, `border.strong`, `border.focus` |
| **Status (4)** | `status.info`, `status.success`, `status.warning`, `status.danger` |
| **Space (5)** | `space.xs`, `space.sm`, `space.md`, `space.lg`, `space.xl` |
| **Radius (4)** | `radius.sm`, `radius.md`, `radius.lg`, `radius.pill` |
| **Font (5)** | `font.ui`, `font.mono`, `font.size-sm`, `font.size-md`, `font.size-lg` |

### Surface palettes and density

Trusted documents can register one palette for each of `color-scheme=light` and `color-scheme=dark`, plus one separate layer with `high-contrast=#true`. On mount and flush, Fret selects the palette and then the contrast layer from the presenting surface's `$env.color-scheme` and `$env.high-contrast`. Layers supplied to `MountedBlueprint::set_themes` apply afterward in the given order. A palette can import both registries under separate aliases. Sandboxed modules use explicit layers.

Keep density in a named layer that sets metric tokens such as `control.height` and `space.sm`. Apply it to a mount with `set_themes` or to a subtree with `theme="compact"`. The selected palette and contrast continue to supply colors while the density layer supplies its metrics.

### Lexical subtree tokens

```kdl
tokens { accent "#336699"; control.height 36; }
theme compact { control.height 28; }
theme contrast high-contrast=#true { accent "#ffffff"; }

template Toolbar {
    box theme=compact {
        tokens { accent "{project_accent}"; }
        box bg=$accent height=$control.height
    }
}
```

An inline `tokens` block applies to its containing element and descendants, or to the body of its enclosing template or flow. Fret looks up the nearest inline declaration, then searches named subtree layers from inner to outer, then the active mount layers and package defaults. Imported references first try their source namespace. Inline expressions use the declaring scope's bindings and update only readers of that token. A literal `$token` alias inside the block uses the same lookup rules.

Projected slot content keeps its caller's theme scope. A slot's fallback content uses the template's scope. An overlay presented in a layer inherits the theme of a unique active opener in the same authored body. The opener can sit under a different parent or be declared later. `anchor` accepts a literal `"#id"` or a binding that resolves to that reference. Changes to a bound anchor re-resolve the opener and its theme. Local tokens and named layers on the overlay extend the inherited scope.

Fret prepares opener paths through ordinary containers and conditional branches during candidate expansion. Template instances, loop rows, slot bodies, and toggle bodies that introduce `$self.checked` are prepared independently. An overlay keeps its declaration theme when its opener is outside that authored body or cannot be resolved. Anchor placement follows the regular link scope rules.

---

## 7. Sandbox & Security Invariants

Untrusted `.fret` files (game mods, plugins, AI streaming `PatchOp`s) run under `SandboxPolicy` + `SandboxLimits`:
- Sandbox mounts accept only the granted primitive categories. `host_slot` is disallowed.
- Textures come from allowlisted host paths, exact `allow_asset` grants, or schemes granted through `allow_scheme`.
- Limits cover expanded edge shorthand bindings and operations as well as authored entries. Reactive inline token definitions count toward the computed path limit.
- Every `Format`/`Localize`/`state` output enforces `max_string_bytes` before allocation.
- `AssetUri` accepts relative, package-qualified, and scheme-qualified paths. Canonical paths exclude control characters and traversal segments.
- `BlueprintDraft::apply` validates into a shadow copy first — any syntax, limit, or policy failure rolls back atomically without touching the live UI.
