#![cfg(all(feature = "vello", not(target_arch = "wasm32")))]

use fret_render::{Color, DrawCmd, DrawList, Rect, TextureId, UiSurface, UvRect};
use fret_wgpu::{
    AlphaMode, ColorTransfer, PassTargetKey, UiPassState, VelloLayerError, VelloLayerId,
    VelloLayerRenderer, WgpuUiRenderer, ortho_projection, vello_layer::vello_gpu,
};
use vello_gpu::{
    Scene, TextureBindings,
    color::AlphaColor,
    kurbo::{BezPath, Rect as VelloRect},
    peniko::Gradient,
};

const SIDE: u32 = 64;
const ROW_BYTES: u32 = SIDE * 4;
const SIZE: f32 = SIDE as f32;
const ID: VelloLayerId = VelloLayerId(1);
const TEXTURE: TextureId = TextureId(1);
const TARGET: PassTargetKey = PassTargetKey::new(wgpu::TextureFormat::Rgba8Unorm, None, 1);
const WORLD_TARGET: PassTargetKey = PassTargetKey::new(
    TARGET.color_format,
    Some(wgpu::TextureFormat::Depth32Float),
    1,
);
const BLUE: [u8; 4] = [0, 0, 255, 255];
// Half-alpha sRGB red (128) contributes about 27 linear red over opaque blue.
const BLENDED_RED: [u8; 4] = [27, 0, 127, 255];

#[test]
fn vello_layer_composites_and_tracks_submitted_revisions() {
    let (device, queue) = device_and_queue();
    let mut layers = VelloLayerRenderer::new(&device, &queue);
    let mut ui = WgpuUiRenderer::new(&device);
    let bindings = TextureBindings::new();
    let mut list = DrawList::new();
    list.push(DrawCmd::ExternalTexture {
        bounds: Rect::new(0.0, 0.0, SIZE, SIZE),
        texture: TEXTURE,
        uv: UvRect::FULL,
        tint: Color::WHITE,
        corners: Default::default(),
    });

    let mut scene = Scene::new(SIDE as u16, SIDE as u16);
    let mut triangle = BezPath::new();
    triangle.move_to((8.0, 8.0));
    triangle.line_to((56.0, 8.0));
    triangle.line_to((8.0, 56.0));
    triangle.close_path();
    scene.set_paint(AlphaColor::from_rgba8(128, 0, 0, 128));
    scene.fill_path(&triangle);

    let mut encoder = device.create_command_encoder(&Default::default());
    let mut prepass = layers.begin_prepass();
    assert!(
        prepass
            .render(&mut encoder, ID, 1, &scene, &bindings)
            .unwrap()
    );
    let desc = prepass.external_texture(ID).unwrap();
    assert_eq!(desc.transfer, ColorTransfer::Srgb);
    assert_eq!(desc.alpha, AlphaMode::Premultiplied);
    assert_eq!(desc.sampler, fret_wgpu::TextureSamplerDesc::LINEAR);
    assert!(desc.owner.is_some());
    let original_view = desc.view.clone();
    ui.register_external_texture(TEXTURE, desc.clone());

    let mut overlay = ui.create_pass_state();
    ui.prepare(
        &mut overlay,
        &queue,
        &list,
        TARGET,
        UiSurface::ScreenOverlay {
            width: SIZE,
            height: SIZE,
            scale_factor: 1.0,
        },
    )
    .unwrap();
    let mut world = ui.create_pass_state();
    ui.prepare(
        &mut world,
        &queue,
        &list,
        WORLD_TARGET,
        UiSurface::WorldSpace3D {
            width: SIZE,
            height: SIZE,
            pixels_per_unit: 32.0,
            model_matrix: glam::Mat4::from_translation(glam::vec3(0.0, 0.0, -3.0))
                .to_cols_array_2d(),
        },
    )
    .unwrap();
    let ortho = ortho_projection(SIZE, SIZE);
    let perspective =
        glam::camera::rh::proj::directx::perspective(60_f32.to_radians(), 1.0, 0.1, 10.0)
            .to_cols_array_2d();
    let screen_pixels = record_composite(&device, &mut encoder, &ui, &overlay, ortho, None);
    let visible_pixels =
        record_composite(&device, &mut encoder, &ui, &world, perspective, Some(1.0));
    let occluded_pixels =
        record_composite(&device, &mut encoder, &ui, &world, perspective, Some(0.5));
    let submission = queue.submit([encoder.finish()]);
    prepass.submitted(&submission);
    assert_pixels(
        &device,
        &submission,
        &screen_pixels,
        &[(16, 16, BLENDED_RED), (48, 48, BLUE)],
    );
    assert_pixels(
        &device,
        &submission,
        &visible_pixels,
        &[(24, 24, BLENDED_RED), (42, 42, BLUE)],
    );
    assert_pixels(&device, &submission, &occluded_pixels, &[(24, 24, BLUE)]);

    scene.reset();
    {
        let mut prepass = layers.begin_prepass();
        let mut encoder = device.create_command_encoder(&Default::default());
        assert!(
            !prepass
                .render(&mut encoder, ID, 1, &scene, &bindings)
                .unwrap()
        );
        assert_eq!(prepass.external_texture(ID).unwrap().view, original_view);
        assert!(
            !prepass
                .render(&mut encoder, ID, 2, &scene, &bindings)
                .unwrap()
        );
    }
    assert_eq!(layers.external_texture(ID).unwrap().view, original_view);

    let mut encoder = device.create_command_encoder(&Default::default());
    let mut prepass = layers.begin_prepass();
    assert!(
        !prepass
            .render(&mut encoder, ID, 2, &scene, &bindings)
            .unwrap()
    );
    assert_eq!(prepass.external_texture(ID).unwrap().view, original_view);
    let mut offscreen = ui.create_pass_state();
    ui.prepare(
        &mut offscreen,
        &queue,
        &list,
        TARGET,
        UiSurface::Offscreen {
            width: SIZE,
            height: SIZE,
            scale_factor: 1.0,
        },
    )
    .unwrap();
    let cleared_pixels = record_composite(&device, &mut encoder, &ui, &offscreen, ortho, None);
    let submission = queue.submit([encoder.finish()]);
    prepass.submitted(&submission);
    assert_pixels(&device, &submission, &cleared_pixels, &[(16, 16, BLUE)]);

    let mut last_view = original_view;
    for side in [32, 128] {
        let mut resized = Scene::new(side, side);
        let inset = f64::from(side) / 4.0;
        resized.set_paint(AlphaColor::from_rgba8(0, 255, 0, 255));
        resized.fill_rect(&VelloRect::new(inset, inset, 3.0 * inset, 3.0 * inset));
        let mut encoder = device.create_command_encoder(&Default::default());
        let mut prepass = layers.begin_prepass();
        assert!(
            prepass
                .render(&mut encoder, ID, 2, &resized, &bindings)
                .unwrap()
        );
        let desc = prepass.external_texture(ID).unwrap();
        assert_ne!(desc.view, last_view);
        assert_eq!(desc.view.texture().width(), u32::from(side));
        assert!(ui.update_external_texture(TEXTURE, desc.clone()));
        last_view = desc.view.clone();
        let resized_pixels = record_composite(&device, &mut encoder, &ui, &offscreen, ortho, None);
        let submission = queue.submit([encoder.finish()]);
        prepass.submitted(&submission);
        let committed = layers.external_texture(ID).unwrap();
        assert_eq!(committed.view, last_view);
        assert_eq!(committed.view.texture().height(), u32::from(side));
        assert_pixels(
            &device,
            &submission,
            &resized_pixels,
            &[(32, 32, [0, 255, 0, 255]), (8, 8, BLUE)],
        );
    }
    assert!(layers.remove(ID));
    assert!(layers.external_texture(ID).is_none());
    assert!(ui.unregister_external_texture(TEXTURE));
    drop((overlay, world, offscreen));
}

#[test]
fn vello_prepass_rejects_invalid_sizes() {
    let (device, queue) = device_and_queue();
    let limit = device.limits().max_texture_dimension_2d;
    let above_limit = u16::try_from(limit + 1).expect("default device limit fits in u16");
    let mut layers = VelloLayerRenderer::new(&device, &queue);
    let mut prepass = layers.begin_prepass();
    let mut encoder = device.create_command_encoder(&Default::default());
    let bindings = TextureBindings::new();
    for (width, height) in [(0, 1), (1, 0), (above_limit, 1), (1, above_limit)] {
        let scene = Scene::new(width, height);
        assert!(matches!(
            prepass.render(&mut encoder, ID, 1, &scene, &bindings),
            Err(VelloLayerError::InvalidSize {
                width: rejected_width,
                height: rejected_height,
                limit: reported_limit,
            }) if (rejected_width, rejected_height, reported_limit) == (width, height, limit)
        ));
        assert!(prepass.external_texture(ID).is_none());
    }
}

#[test]
fn vello_prepass_preserves_pending_layers_on_invalid_size() {
    let (device, queue) = device_and_queue();
    let mut layers = VelloLayerRenderer::new(&device, &queue);
    let bindings = TextureBindings::new();
    let scene = Scene::new(16, 16);
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut prepass = layers.begin_prepass();
    assert!(
        prepass
            .render(&mut encoder, ID, 1, &scene, &bindings)
            .unwrap()
    );
    let view = prepass.external_texture(ID).unwrap().view.clone();

    let invalid = Scene::new(0, 16);
    assert!(matches!(
        prepass.render(&mut encoder, ID, 2, &invalid, &bindings),
        Err(VelloLayerError::InvalidSize {
            width: 0,
            height: 16,
            ..
        })
    ));
    assert_eq!(prepass.external_texture(ID).unwrap().view, view);

    let second = VelloLayerId(2);
    assert!(
        prepass
            .render(&mut encoder, second, 1, &scene, &bindings)
            .unwrap()
    );
    let submission = queue.submit([encoder.finish()]);
    prepass.submitted(&submission);
    assert_eq!(layers.external_texture(ID).unwrap().view, view);
    assert!(layers.external_texture(second).is_some());
}

#[test]
fn vello_prepass_composites_distinct_layers_with_opacity_in_one_submit() {
    let (device, queue) = device_and_queue();
    let mut layers = VelloLayerRenderer::new(&device, &queue);
    let mut ui = WgpuUiRenderer::new(&device);
    let bindings = TextureBindings::new();
    let gradient_id = VelloLayerId(2);

    let mut group = Scene::new(32, 32);
    group.push_opacity_layer(0.5);
    group.set_paint(AlphaColor::from_rgba8(128, 0, 0, 255));
    group.fill_rect(&VelloRect::new(4.25, 4.25, 20.25, 28.25));
    group.set_paint(AlphaColor::from_rgba8(0, 255, 0, 255));
    group.fill_rect(&VelloRect::new(12.25, 8.25, 28.25, 24.25));
    group.pop_layer();

    let mut gradient = Scene::new(64, 64);
    gradient.set_paint(Gradient::new_linear((36.0, 0.0), (52.0, 0.0)).with_stops([
        AlphaColor::from_rgba8(0, 255, 255, 255),
        AlphaColor::from_rgba8(255, 255, 0, 255),
    ]));
    gradient.fill_rect(&VelloRect::new(20.25, 12.25, 60.25, 52.25));

    let mut list = DrawList::new();
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut prepass = layers.begin_prepass();
    for (id, texture, x, scene) in [
        (ID, TEXTURE, 0.0, &group),
        (gradient_id, TextureId(2), SIZE / 2.0, &gradient),
    ] {
        assert!(
            prepass
                .render(&mut encoder, id, 1, scene, &bindings)
                .unwrap()
        );
        ui.register_external_texture(texture, prepass.external_texture(id).unwrap().clone());
        list.push(DrawCmd::ExternalTexture {
            bounds: Rect::new(x, 0.0, SIZE / 2.0, SIZE / 2.0),
            texture,
            uv: UvRect::FULL,
            tint: Color::WHITE,
            corners: Default::default(),
        });
    }
    assert_ne!(
        prepass.external_texture(ID).unwrap().view,
        prepass.external_texture(gradient_id).unwrap().view
    );
    group.reset();
    assert!(
        !prepass
            .render(&mut encoder, ID, 1, &group, &bindings)
            .unwrap()
    );

    let mut offscreen = ui.create_pass_state();
    ui.prepare(
        &mut offscreen,
        &queue,
        &list,
        TARGET,
        UiSurface::Offscreen {
            width: SIZE,
            height: SIZE,
            scale_factor: 1.0,
        },
    )
    .unwrap();
    let pixels = record_composite(
        &device,
        &mut encoder,
        &ui,
        &offscreen,
        ortho_projection(SIZE, SIZE),
        None,
    );
    let submission = queue.submit([encoder.finish()]);
    prepass.submitted(&submission);
    assert!(layers.external_texture(ID).is_some());
    assert!(layers.external_texture(gradient_id).is_some());
    assert_pixels(
        &device,
        &submission,
        &pixels,
        &[
            (2, 2, BLUE),
            (8, 12, BLENDED_RED),
            // The overlapping group is composited once, so red does not leak through green.
            (16, 12, [0, 128, 127, 255]),
            (36, 16, BLUE),
            (46, 16, [0, 255, 255, 255]),
            (60, 16, [255, 255, 0, 255]),
        ],
    );
}

#[test]
fn vello_prepass_discards_pending_layers_on_render_error() {
    let (device, queue) = device_and_queue();
    let mut layers = VelloLayerRenderer::new(&device, &queue);
    let bindings = TextureBindings::new();
    let image_id = vello_gpu::TextureId(1);
    let mut scene = Scene::new(16, 16);
    {
        let mut prepass = layers.begin_prepass();
        let mut encoder = device.create_command_encoder(&Default::default());
        assert!(
            prepass
                .render(&mut encoder, ID, 1, &scene, &bindings)
                .unwrap()
        );
        assert!(prepass.external_texture(ID).is_some());

        scene.set_paint(vello_gpu::Image {
            image: vello_gpu::ImageSource::external_texture(
                image_id,
                vello_gpu::TextureRegion::Full,
                false,
            ),
            sampler: Default::default(),
        });
        scene.fill_rect(&VelloRect::new(0.0, 0.0, 16.0, 16.0));
        assert!(matches!(
            prepass.render(&mut encoder, VelloLayerId(2), 1, &scene, &bindings),
            Err(VelloLayerError::Render(vello_gpu::RenderError::MissingTextureBinding(id)))
                if id == image_id
        ));
        assert!(prepass.external_texture(ID).is_none());
    }
    assert!(layers.external_texture(ID).is_none());
}

fn device_and_queue() -> (wgpu::Device, wgpu::Queue) {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .expect("headless GPU adapter");
    pollster::block_on(adapter.request_device(&Default::default())).expect("headless GPU device")
}

fn record_composite(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    ui: &WgpuUiRenderer,
    state: &UiPassState,
    projection: [[f32; 4]; 4],
    depth: Option<f32>,
) -> wgpu::Buffer {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Vello composite"),
        size: wgpu::Extent3d {
            width: SIDE,
            height: SIDE,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: TARGET.color_format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let depth_view = depth.map(|_| {
        device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("Vello composite scene depth"),
                size: texture.size(),
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Depth32Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
            .create_view(&Default::default())
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLUE),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: depth_view.as_ref().zip(depth).map(|(view, value)| {
                wgpu::RenderPassDepthStencilAttachment {
                    view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(value),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }
            }),
            ..Default::default()
        });
        ui.render_with_projection(state, &mut pass, projection)
            .unwrap();
    }
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Vello composite readback"),
        size: u64::from(SIDE * ROW_BYTES),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ROW_BYTES),
                rows_per_image: None,
            },
        },
        texture.size(),
    );
    readback
}

fn assert_pixels(
    device: &wgpu::Device,
    submission: &wgpu::SubmissionIndex,
    readback: &wgpu::Buffer,
    samples: &[(u32, u32, [u8; 4])],
) {
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    readback.map_async(wgpu::MapMode::Read, .., move |result| {
        send.send(result).unwrap();
    });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission.clone()),
            timeout: None,
        })
        .unwrap();
    receive.recv().unwrap().unwrap();
    let mapped = readback.get_mapped_range(..).unwrap();
    for &(x, y, expected) in samples {
        let offset = (y * ROW_BYTES + x * 4) as usize;
        let pixel = &mapped[offset..offset + 4];
        assert!(
            pixel
                .iter()
                .zip(expected)
                .all(|(&actual, expected)| actual.abs_diff(expected) <= 2),
            "pixel ({x}, {y}) was {pixel:?}, expected {expected:?}"
        );
    }
}
