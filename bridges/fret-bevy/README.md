# fret-bevy

`fret-bevy` is a standalone Cargo workspace for embedding Fret in a Bevy renderer.
The bridge shares the host's adapter, device, queue and render pass. It records Fret
draws beside the host's draws with zero readback. Bevy owns the frame schedule,
attachments, MSAA resolve, presentation and submission.

## Compatibility

Shared handles require Bevy and Fret to resolve `wgpu` to the same Cargo package
version and source. Check the application's graph with `cargo tree -i wgpu`.
This bridge requires `wgpu >=30.0.2, <31.0.0` and locks `30.0.2` in this checkout.

| Host or test fixture | `wgpu` requirement | Shared-device status |
| --- | --- | --- |
| Standalone headless fixture | `30.0.2` locked | Verified on Metal. Submitted 1× `Rgba8UnormSrgb` and 4× `Rgba16Float` with MSAA resolve and `Depth32Float`. |
| Bevy 0.20.1 | `30` | Mapped from the released manifest and render APIs. Unifies with `30.0.2` when the host resolves the same package. [Manifest][bevy-020] |
| Bevy 0.19.1 | `29.0.3` | Mapped from the released manifest. Different `wgpu` types require a bridge and Fret renderer built for 29. [Manifest][bevy-019] |
| Bevy 0.18.1 | `27` | Mapped from the released manifest. Different `wgpu` types require a bridge and Fret renderer built for 27. [Manifest][bevy-018] |
| Host on `wgpu` 31.x | `31` | Different `wgpu` types require a bridge and Fret renderer built for 31. |

The Bevy rows map the released manifests and APIs to the shared-device
requirements. The workspace has direct dependencies on `wgpu`, `fret-render`,
`fret-wgpu` and `fret-data`. The integration tests also use `fret-core` and `fret-compiler`.

## Render into a Bevy view

Add this package as a path dependency from your Fret checkout. In the render
world, initialize one bridge from Bevy's `RenderDevice`, `RenderQueue` and
`RenderAdapter`. Retain one `UiPassState` per independently prepared view.
`WgpuUiRenderer::required_limits()` and `required_features()` describe the
baseline for the device configuration.

```rust,ignore
use fret_bevy::FretBevyBridge;

let mut bridge = FretBevyBridge::new(
    render_device.wgpu_device(),
    &render_queue,
    &render_adapter,
)?;
let mut ui_state = bridge.create_pass_state();
```

Use the color attachment of the pass where the UI will appear. Bevy's
`ViewTarget::get_color_attachment()` returns the MSAA view and its 1× resolve
destination when MSAA is active. Acquire it when building that pass because the
call advances Bevy's first-use clear bookkeeping. A post-resolve overlay uses a
1× attachment. Use the effective view format, including an sRGB view override,
and supply the attachment's actual pixel extent.

```rust,ignore
use fret_bevy::BevyViewport;
use fret_wgpu::PassTargetKey;

let color = view_target.get_color_attachment();
let mut viewport = BevyViewport::new(attachment_size, ui_scale);
viewport.content = camera_rect_in_attachment_pixels;
viewport.dpi = dpi_scale;
viewport.sdr_white_scale = paper_white_in_linear_units;
viewport.hdr_headroom = display_peak_over_paper_white;

let key = PassTargetKey::new(view_target.main_texture_format());
let target = bridge.view_target(color.view, key, viewport)?;
let mapping = target.mapping();
// Layout with ViewportMetrics::from(mapping) and LayoutPass::with_mapping(mapping).
// Extract the DrawList from that layout using mapping.scale().
bridge.prepare(&mut ui_state, &draw_list, target, &fonts)?;

let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
    color_attachments: &[Some(color)],
    ..Default::default()
});
bridge.record(&ui_state, &mut target.wrap_pass(&mut pass))?;
```

For a pass with depth, build the key with `with_depth_format` and the appropriate
depth comparison. A Reverse-Z scene typically uses `GreaterEqual`. The bridge
validates the color/depth and sample count against the originating adapter and
enabled device features. With a `TrackedRenderPass` already open, pass
`tracked_pass.wgpu_pass()` to `wrap_pass`. This Bevy accessor resets Bevy's
pipeline tracking. Rebind the host's draw state before subsequent host draws.
Reuse the target descriptor while its attachment metadata, geometry and
calibration stay the same.

Mapped Fret paint carries the camera rectangle's offset and clip. Use a
full-attachment hardware viewport for Fret recording and describe any active
scissor with `UiRenderPass::with_scissor`. Use `mapping.hit_point` for fresh
pointer hits and `mapping.logical_point` for captured gestures. Drop the wrapper
and submit the host encoder before preparing the same `UiPassState` again.

For an sRGB compositing pass with a linear-format `Rgba8Unorm` view, set the
state's target encoding to `ColorTransfer::Srgb`. Linear HDR and hardware sRGB
attachments use `ColorTransfer::Linear`, the default. For Bevy's Oklab
compositing mode, schedule Fret at an RGB stage after conversion. Bevy controls
tonemapping. For isolated Fret layers and backdrop blur, use
`bridge.renderer().prepare_layers` with the host encoder before opening the
main pass. Supply a resolved scene texture for a scene-backed blur. [Engine integration][engine]

## Publish asset updates

Map Bevy `AssetId`s to canonical Fret URIs and keep the corresponding Bevy
handles alive while they are needed. Publish `Pending` for an in-flight request,
`Ready` with the current bytes from `Assets` on `AssetEvent::Added` or `Modified`,
`Removed` when the asset is gone, and `Failed` for a load error. Resolve late
events against the host's current request before publishing. `AssetBytes::Shared`
lets the provider share the asset's `Arc<[u8]>` with the Fret loader. Repeated ready
events containing identical bytes keep the same revision.

For compiled `.fretb` assets, poll the provider for the canonical URI and pass the
ready bytes to `FretBundle::from_fretb` with the host's mount profile. Mount the
entry with `FretBundle::mount` and extract a `DrawList` using the Bevy view's
mapping. This path works with `fret-data`'s default features disabled.
[Binary mount test](tests/hot_reload.rs)

Use Fret's `source` and `hot-reload` features in the host if it mounts `.fret`
sources. Start with `load_blueprint`, then watch the mounted dependency set with
`LiveBlueprint`. Publish a batch of asset changes before layout, and reload each
affected mount once. The provider returns the canonical URI for `watches`.

```rust,ignore
use fret_bevy::BevyAssetUpdate;
use fret_data::asset::AssetBytes;

let changed = assets.publish(uri, BevyAssetUpdate::Ready(AssetBytes::Shared(bytes)))?;
if live.watches(&changed) {
    live.reload(&mut assets, &mut tree, surface_root, &mut store, &mut mounted)?;
}
```

Fret retains the current mount while an import is pending or a candidate fails
validation. Subscribe to further changes to retry. The provider handles byte
snapshots, and Bevy owns loading, file watching and GPU image creation.

## Reflect fields

Register the fields you want to expose with a Fret `UiSchema`. In the application,
implement `ExternalReflectAdapter` on a short-lived wrapper around the reflected
component. Use Bevy's `GetPath` or the type registry to translate Fret field paths
and convert values. `ReflectAdapter::new(&mut fields, schema)` implements
`UiReflect` and checks schema paths, writability and value kinds before forwarding
edits. The host setter validates domain rules before mutation and returns
`FieldRejection` to keep the inspector draft and report the reason.

```rust,ignore
use bevy::reflect::{GetPath, Reflect};
use fret_bevy::ExternalReflectAdapter;
use fret_data::{FieldRejection, UiValue};

struct ScoreFields<'a>(&'a mut dyn Reflect);

impl ExternalReflectAdapter for ScoreFields<'_> {
    fn read_field(&self, path: &str) -> Option<UiValue> {
        self.0.path::<u64>(path).ok().copied().map(UiValue::U64)
    }

    fn write_field(&mut self, path: &str, value: UiValue) -> Result<(), FieldRejection> {
        if let UiValue::U64(score) = value
            && score > 0
            && let Ok(field) = self.0.path_mut::<u64>(path)
        {
            *field = score;
            return Ok(());
        }
        Err(FieldRejection {
            code: "score.invalid".into(),
            message: "Expected a positive score in a registered field".into(),
        })
    }
}
```

The host owns ECS borrows, transaction boundaries and Undo. Translate any Bevy
path syntax differences in the wrapper and validate aggregate writes there.

## Verification

The Metal run passed with `FRET_BEVY_REQUIRE_GPU=1`, which requires a rendering
adapter. By default, the headless test reports when it falls back to the
test-only NOOP backend for command validation. Set `CARGO_TARGET_DIR` to a build
directory outside the checkout.

```sh
cargo test --manifest-path bridges/fret-bevy/Cargo.toml --locked --offline -- --nocapture
```

The GPU test records a Fret quad and atlas-backed icon between host draws in one
active pass and waits for the caller's submission under a validation error
scope. It checks zero instance and atlas uploads on a warmed calibration-only
frame. The target textures use render-attachment usage only. The reload test
updates an imported source through `AssetProvider` and checks that pending and
invalid updates keep the mounted node, then verifies an in-place update after
the next valid save.

[bevy-018]: https://docs.rs/crate/bevy_render/0.18.1/source/Cargo.toml
[bevy-019]: https://docs.rs/crate/bevy_render/0.19.1/source/Cargo.toml
[bevy-020]: https://docs.rs/crate/bevy_render/0.20.1/source/Cargo.toml
[engine]: ../../docs/engine-integration.md
