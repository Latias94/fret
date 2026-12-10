# Custom Controls Cookbook

Use the smallest extension seam that owns the behavior you need. Registry
components are source packages, while controllers remain headless and hostless.
[Language specification](fret-language-spec.md) | [Skin-agnostic controls ADR](adr/0012-skin-agnostic-controls.md)

| Tier | Use it when | Primary contract |
| --- | --- | --- |
| 1. Compose a component | Existing source packages provide behavior and semantics. | Typed props, slots, events, tokens, and actions. |
| 2. Wrap a headless controller | A controller provides interaction, focus, receipts, and semantics while the visual tree is yours. | `wraps headless::<Control>`, ports, and `as export part`. |
| 3. Register a Rust controller | The interaction or domain geometry is not expressible by a first-party controller. | `CONTROL_TAGS`/`CustomTagSpec`, retained state, and `UiTree` input. |

## Tier 1: Compose a source package

Import the public `Button` through the App manifest's `[exports]` facade.
Declare a typed token schema and a theme for the consuming panel. A component
call can supply the root capabilities granted by its `...root: Props<...>`
declaration.

```fret
@fret(1)

import { Button } from "@fret_ui/app"

export tokens SettingsTokens as settings {
    surface { panel: Color = #202630 }
    text { primary: Color = #f8fafc }
    space { md: Length = 12dp }
}

export theme light for SettingsTokens {
    surface { panel = #f5f8fd }
    text { primary = #172033 }
}

action save() = "settings.save"

export component SettingsPanel() {
    col(
        w: 320dp,
        pad: $settings.space.md,
        gap: $settings.space.md,
        bg: $settings.surface.panel,
        color: $settings.text.primary,
    ) @theme(apply: light) {
        Button(label: "Save") {
            on activate => emit save()
        }
    }
}
```

With the v1 CLI, run `fret check panel.fret --builtin --deny-warnings` using
that package's pinned toolchain. Use `fret preview --check --backend cpu` for
hostless layout, semantics, and paint oracles. The embedded provider delivers
official packages in memory. A host can layer an authorized filesystem provider
ahead of it for development. [Cutover plan](plans/23-fret-v1-cutover.md)

## Tier 2: Wrap a headless controller

Read the controller descriptor from `CONTROL_TAGS` or `fret docs <symbol>`.
The descriptor defines ports, parts, projections, properties, events, and
capability requirements. Give one primary part ownership of focus, activation,
role, and writes. Keep decorative descendants out of the semantic and focus
projections with `a11y: .decorative`.

```fret
@fret(1)

action save() = "settings.save"

skin ActionButtonSkin {
    h: clamp(32dp, .fit, 48dp)
    pad_x: 12dp
    pad_y: 8dp
    bg: #2563eb
    @transition(prop: .bg, duration: 100ms, curve: .ease_out)
    when .hover && !.disabled {
        bg: #1d4ed8
    }
    when .pressed && !.disabled {
        bg: #1e40af
        @transition(prop: .bg, duration: 0ms, curve: .linear)
    }
    when .focus_visible {
        outline: { width: 2dp, offset: 2dp, color: #fff }
    }
}

component ActionButton(label: String, ...root: Props<Layout, Paint>) wraps headless::Button {
    event activate()

    row &surface(
        ...root,
        skin: ActionButtonSkin(),
        a11y_label: label,
    ) as export part surface: Skin<Paint> {
        on press => emit self::activate()
        text(label, selectable: false) as export part caption: Skin<Paint, Typography>
    }
}

export component SavePanel() {
    ActionButton(label: "Save") {
        on activate => emit save()
    }
}
```

Use `inout!` for a required writable port and `<=>` at its call site. Use
`inout` with `<=>?` when a wrapper must preserve channel presence or a commit
policy. Use stable non-secret keys for eager loops and use the adapter's keys
for `@virtual`. Keep high-frequency visual state in `when` predicates and
read-only projections.

## Tier 3: Register a Rust controller

The keyframe timeline pans and zooms around the pointer and groups a keyframe
drag into one Undo transaction. Its mount test reuses the same controller with
a declarative mount. [Timeline controller](../crates/fret-canvas/tests/custom_control_cookbook.rs) |
[Mount test](../crates/fret-devtools/tests/custom_control_lifecycle.rs)

1. Register `CustomTagSpec::new("timeline", &[])`. Seed the host-owned `key_time`
   path and attach one `ViewPanner` per track. Enable `MountOptions::track_changes`
   and consume the initial `MountDelta` before layout.
2. Paint with `PaintOverlay` through `extract_draw_list_with_overlay` or
   `HostApp::paint_overlay`. Clip to `PaintOverlayContext::bounds`, the pane in
   pre-transform logical pixels, and apply the supplied opacity. Mark paint
   dirty on a viewport or keyframe change.
3. Route input through `UiTree` and pass the routed target to the controller.
   Convert the pointer with `UiTree::layout_point`. Use
   `ViewPanner::data_to_screen` for paint and hit testing. Capture an eligible
   primary-button hit and keep the grab offset in document units. Losing edit
   eligibility releases the capture and pointer lock.
4. Use `UiTree::emit_path_edit` for `Begin`, `Live`, and `Commit` or `Cancel`
   with the same transaction, seat, and surface. The host previews `Live`,
   records one Undo entry on `Commit`, and restores the baseline on Escape or
   capture loss. Publish accepted values through `DataStore`. [Host-settled edits](adr/0011-host-settled-edits.md)
5. Preserve the view on a compatible keyed reload. Apply `sessions_reset`
   before rebinding and release controller state and receipts for `removed`
   nodes. Give each subscriber a `RemovalCursor` for raw tree removals. If it
   falls behind, retain entries whose node IDs still resolve and resume the
   incremental drain. [Survivor Map](adr/0005-keyed-reconciliation.md) | [Retained lifecycle](adr/0013-retained-lifecycle.md)

Use `DrawCmd::CustomMaterial` or `Painter2D::emit_material` for shader-backed
geometry. Reuse `StrokeMesh`, `PathBuilder`, and upload storage. Cull with
`ViewPanner::visible_data_rect()` and use `zoom × device_scale` for a
one-physical-pixel feather. Use `RenderSlot` for host-owned scene draws in the
caller's pass. The host also owns clocks, windows, and platform services.
[Vertex-pulling test](../crates/fret-wgpu/tests/support/feathered_wires.rs) |
[Slot recording example](../crates/fret-host/examples/phantom_hud/gpu.rs)

## Validation checklist

- `cargo nextest run -p fret-compiler --test ai_eval_references` formats and
  compiles the cookbook's Fret examples and verifies their `.fretb` envelopes.
- `cargo test -p fret-compiler --test skill_examples` covers source examples,
  formatting idempotence, compilation, and `.fretb` envelope verification.
- With the v1 CLI, use `fret check <file.fret> --deny-warnings` for source and
  manifest contracts and `fret preview <file.fret> --check --backend cpu` for
  mounted hostless output.
- `cargo nextest run -p fret-devtools --test cookbook_skins --test custom_control_lifecycle`
  covers two independent skins and the custom controller's mount lifecycle.
  `cargo nextest run -p fret-canvas --test custom_control_cookbook` exercises
  the timeline directly. Inspect incremental AccessKit updates, including
  recycled-row removal and relation cleanup.
- For rendering or skin changes, run the GPU goldens and inspect rendered PNGs,
  diffs, allocation counters, and ABI budgets.
