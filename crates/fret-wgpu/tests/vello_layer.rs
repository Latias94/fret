#![cfg(all(feature = "vello", not(target_arch = "wasm32")))]

use fret_render::{Color, DrawCmd, DrawList, Rect, TextureId, UiSurface, UvRect};
use fret_wgpu::{
    AlphaMode, ColorTransfer, PassTargetKey, UiPassState, WgpuUiRenderer, ortho_projection,
    vello_layer::{VelloLayerRenderer, vello_gpu},
};
use vello_gpu::{Scene, TextureBindings, color::AlphaColor, kurbo::BezPath};

const SIDE: u32 = 64;
const ROW_BYTES: u32 = SIDE * 4;
const SIZE: f32 = SIDE as f32;
const ID: TextureId = TextureId(1);
const TARGET: PassTargetKey = PassTargetKey {
    color_format: wgpu::TextureFormat::Rgba8Unorm,
    depth_format: None,
    sample_count: 1,
};
const WORLD_TARGET: PassTargetKey = PassTargetKey {
    depth_format: Some(wgpu::TextureFormat::Depth32Float),
    ..TARGET
};
const BLUE: [u8; 4] = [0, 0, 255, 255];
// Half-alpha sRGB red (128) contributes about 27 linear red over opaque blue.
const BLENDED_RED: [u8; 4] = [27, 0, 127, 255];

#[test]
fn vello_layer_composites_and_tracks_submitted_revisions() {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .expect("headless GPU adapter");
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))
        .expect("headless GPU device");
    let mut layers = VelloLayerRenderer::new(&device, &queue);
    let mut ui = WgpuUiRenderer::new(&device);
    let bindings = TextureBindings::new();
    let mut list = DrawList::new();
    list.push(DrawCmd::ExternalTexture {
        bounds: Rect::new(0.0, 0.0, SIZE, SIZE),
        texture: ID,
        uv: UvRect::FULL,
        tint: Color::WHITE,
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
    let update = layers
        .render(&mut encoder, ID, 1, &scene, &bindings)
        .unwrap()
        .unwrap();
    assert!(update.view_changed());
    let desc = update.external_texture();
    assert_eq!(desc.transfer, ColorTransfer::Srgb);
    assert_eq!(desc.alpha, AlphaMode::Premultiplied);
    assert!(desc.owner.is_some());
    let original_view = desc.view.clone();
    ui.register_external_texture(ID, desc.clone());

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
    update.submitted(&submission);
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
    let mut encoder = device.create_command_encoder(&Default::default());
    assert!(
        layers
            .render(&mut encoder, ID, 1, &scene, &bindings)
            .unwrap()
            .is_none()
    );
    let abandoned = layers
        .render(&mut encoder, ID, 2, &scene, &bindings)
        .unwrap()
        .unwrap();
    assert!(!abandoned.view_changed());
    drop(encoder);
    drop(abandoned);

    let mut encoder = device.create_command_encoder(&Default::default());
    let update = layers
        .render(&mut encoder, ID, 2, &scene, &bindings)
        .unwrap()
        .unwrap();
    assert!(!update.view_changed());
    assert_eq!(update.external_texture().view, original_view);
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
    update.submitted(&submission);

    let mut resized = Scene::new(32, 32);
    resized.set_paint(AlphaColor::from_rgba8(0, 255, 0, 255));
    resized.fill_rect(&vello_gpu::kurbo::Rect::new(8.0, 8.0, 24.0, 24.0));
    let mut encoder = device.create_command_encoder(&Default::default());
    let update = layers
        .render(&mut encoder, ID, 2, &resized, &bindings)
        .unwrap()
        .unwrap();
    assert!(update.view_changed());
    let desc = update.external_texture();
    assert_ne!(desc.view, original_view);
    assert_eq!(desc.view.texture().width(), 32);
    assert!(ui.update_external_texture(ID, desc.clone()));
    let resized_pixels = record_composite(&device, &mut encoder, &ui, &offscreen, ortho, None);
    let submission = queue.submit([encoder.finish()]);
    update.submitted(&submission);
    assert_eq!(
        layers.external_texture(ID).unwrap().view.texture().height(),
        32
    );
    assert!(layers.remove(ID));
    assert!(layers.external_texture(ID).is_none());
    assert!(ui.unregister_external_texture(ID));
    drop((overlay, world, offscreen));
    assert_pixels(&device, &submission, &cleared_pixels, &[(16, 16, BLUE)]);
    assert_pixels(
        &device,
        &submission,
        &resized_pixels,
        &[(32, 32, [0, 255, 0, 255]), (8, 8, BLUE)],
    );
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
        ui.render(state, &mut pass, projection);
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
