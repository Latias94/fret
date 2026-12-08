# Custom controls cookbook

| Tier | Use it when | Compiled example |
| --- | --- | --- |
| 1. Compose in `.fret` | Registry components already provide the behavior. | [Cookbook CLI check](../kits/fret-cli/tests/skill_sync.rs) |
| 2. Skin a headless control | A Base primitive provides the interaction, and you own the visual tree. | [Dual-skin input and semantics test](../crates/fret-devtools/tests/cookbook_skins.rs) |
| 3. Write a Rust controller | The interaction or paint is specific to your domain. | [Keyframe timeline](../crates/fret-canvas/tests/custom_control_cookbook.rs) |

## Tier 1. Compose and theme a registry component

Import the registry package and its default palette, then declare brand overrides in the app. The example
forwards a layout grant to the card, exports a caption part for instance styling, and supplies
its named content slot. Slot content keeps the caller's lexical theme. [Component boundaries](fret-language-spec.md#32-component-boundaries-and-control-ports)

```fret
@fret(1)

import "@fret-ui/app/index.fret" as app
import "@fret-ui/app/themes/light.fret"

theme brand @theme(palette: "light") {
    import "@fret-ui/app/themes/light.fret" as app
    @tokens {
        override app::accent.primary: #254994
    }
}

template BrandCard {
    forward root: Props<Layout>
    col ...root {
        gap: 8px
        text("Launch settings") export @part(caption)
        slot content {
            text("Ready")
        }
    }
}

export template Main {
    box @theme(apply: brand) {
        BrandCard {
            root { width: 240px }
            style (::part(caption)) { color: $(app::accent.primary) }
            slot content {
                app::Button(label: "Launch")
            }
        }
    }
}
```

Use `fret check panel.fret --builtin` with the App or Studio registry.
`fret tokens derive --accent '#254994' --neutral '#64748b'` generates light and dark App palettes.
`fret tokens import --from shadcn theme.json` converts the light and dark `cssVars` in a
shadcn/ui or tweakcn export. Use `fret tokens dtcg-to-fret` to import DTCG colors, aliases,
and modes. Export the theme layers together with `fret tokens fret-to-dtcg --all-modes`.
Run `fret tokens check panel.fret --builtin --wcag aa` to check foreground and background
pairs in the assembled theme. Use `--wcag aaa` for the 7:1 text threshold.
[Button theme using a generated palette](../kits/fret-cli/tests/fixtures/tokens/app-button.fret)

Use `fret icons import ./svg --select arrow-left circle-check -o icons.fret` to import a
subset of 24×24 stroke icons. Import that module or its named alias and use an icon token
as the `path` of an `icon`. Use sprites and an atlas for multicolor artwork.
[Icon package](../registries/README.md)

## Tier 2. Skin a Base controller

Run `fret docs base_button` (or `slider`, `combobox`, `dialog`, or `tree_view`) for the
registered parts, events, and value ports. Author the visual tree with the required
private `@part` attachments. Style a local class or use `@visual-from(&control, output)`
for a declared read-only output. Forward a writable port with `param inout` and `<=>?`
when the caller controls the value. [Headless control contracts](adr/0012-skin-agnostic-controls.md)

The [two button skins](../crates/fret-devtools/tests/fixtures/button_skins.fret) use the same
`base_button` contract. One styles the root. The other nests a custom `@part(trigger)`
beside a decorative marker. The L1 test mounts both templates with `BaseRuntime` and checks
button semantics, pointer activation, and Enter activation. If a Base controller cannot
express the interaction, use the [timeline controller](../crates/fret-canvas/tests/custom_control_cookbook.rs)
as a starting point.

## Tier 3. Register a Rust controller

The [keyframe timeline](../crates/fret-canvas/tests/custom_control_cookbook.rs) pans with the
horizontal wheel, zooms around the pointer with the vertical wheel, and drags a keyframe
through one Undo transaction. The [mount test](../crates/fret-devtools/tests/custom_control_lifecycle.rs)
reuses that controller with a declarative mount.

1. Register `CustomTagSpec::new("timeline", &[])` at compile time. Seed the host's `key_time`
   path before mount. Attach one `ViewPanner` per spawned track. Enable `MountOptions::track_changes`
   and consume the initial `MountDelta` before layout. [Runtime contracts](contracts.md)
2. Paint with `PaintOverlay` through `extract_draw_list_with_overlay` or `HostApp::paint_overlay`.
   `PaintOverlayContext::bounds` is the pane in pre-transform logical pixels. Clip to it and
   apply the supplied opacity. Mark paint dirty when the viewport or keyframe changes.
3. Route input through `UiTree`, then hand the routed target to the controller. Convert the
   pointer with `UiTree::layout_point`. Use `ViewPanner::data_to_screen` for both paint and
   hit testing. Capture on a primary-button hit and keep the grab offset in document units.
4. Call `UiTree::emit_path_edit` with `Begin`, `Live`, then `Commit` or `Cancel` on the same
   transaction, seat, and surface. The host previews `Live`, records one Undo entry on
   `Commit`, and restores the baseline on Escape or capture loss. Publish accepted values
   through the `DataStore`. [Host-settled edits](adr/0011-host-settled-edits.md)
5. Preserve the view on a compatible keyed reload. Apply `sessions_reset` before rebinding and
   remove the entries reported in `removed`, including during unmount. For raw tree removals,
   keep a `RemovalCursor` per subscriber. If its journal lagged, retain only entries whose node
   IDs still resolve, then resume incremental drains. [Retained lifecycle](adr/0013-retained-lifecycle.md)

Use `DrawCmd::CustomMaterial` or `Painter2D::emit_material` for shader-backed geometry. Reuse the
`StrokeMesh`, `PathBuilder`, and upload buffer for animated wires. Cull with
`ViewPanner::visible_data_rect()` and pass `zoom × device_scale` for a one-physical-pixel feather.
Use `DrawCmd::RenderSlot` when the host must draw external content in paint order.
[Vertex-pulling test](../crates/fret-wgpu/tests/support/feathered_wires.rs) |
[Slot recording example](../crates/fret-host/examples/phantom_hud/gpu.rs)

```sh
cargo test -p fret-devtools --test cookbook_skins --test custom_control_lifecycle
cargo test -p fret-canvas --test custom_control_cookbook
```
