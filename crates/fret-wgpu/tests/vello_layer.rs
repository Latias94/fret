#![cfg(all(feature = "vello", not(target_arch = "wasm32")))]

use fret_render::{Color, DrawCmd, DrawList, Rect, TextureId, UiSurface, UvRect};
use fret_wgpu::{
    AlphaMode, ColorTransfer, PassTargetKey, UiPassState, VelloLayerError, VelloLayerId,
    VelloLayerRenderer, WgpuUiRenderer, ortho_projection,
    vello_layer::{VelloLayerFormat, VelloLayerOptions, vello_gpu},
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
const TARGET: PassTargetKey = PassTargetKey::new(wgpu::TextureFormat::Rgba8Unorm);
const WORLD_TARGET: PassTargetKey =
    PassTargetKey::new(TARGET.color_format()).with_depth_format(wgpu::TextureFormat::Depth32Float);
const BLUE: [u8; 4] = [0, 0, 255, 255];
// Half-alpha sRGB red (128) contributes about 27 linear red over opaque blue.
const BLENDED_RED: [u8; 4] = [27, 0, 127, 255];

#[test]
fn vello_layer_composites_and_tracks_submitted_revisions() {
    let (adapter, device, queue) = device_and_queue();
    let mut layers = VelloLayerRenderer::new(&device, &queue);
    let mut ui = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let bindings = TextureBindings::new();
    let mut list = DrawList::new();
    list.push_external_texture(
        Rect::new(0.0, 0.0, SIZE, SIZE),
        TEXTURE,
        UvRect::FULL,
        Color::WHITE,
        Default::default(),
    );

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
            .render(&mut encoder, ID, 1, &scene, &bindings, Default::default())
            .unwrap()
    );
    let desc = prepass.external_texture(ID).unwrap();
    assert_eq!(desc.transfer, ColorTransfer::Srgb);
    assert_eq!(desc.alpha, AlphaMode::Premultiplied);
    assert_eq!(desc.sampler, fret_wgpu::TextureSamplerDesc::LINEAR);
    assert_eq!(desc.texture().width(), SIDE);
    let original_view = desc.view().unwrap().clone();
    ui.register_external_texture(TEXTURE, desc.clone()).unwrap();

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
            raster_scale: 1.0,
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
                .render(&mut encoder, ID, 1, &scene, &bindings, Default::default())
                .unwrap()
        );
        assert_eq!(
            *prepass.external_texture(ID).unwrap().view().unwrap(),
            original_view
        );
        assert!(
            !prepass
                .render(&mut encoder, ID, 2, &scene, &bindings, Default::default())
                .unwrap()
        );
    }
    assert_eq!(
        *layers.external_texture(ID).unwrap().view().unwrap(),
        original_view
    );

    let mut encoder = device.create_command_encoder(&Default::default());
    let mut prepass = layers.begin_prepass();
    assert!(
        !prepass
            .render(&mut encoder, ID, 2, &scene, &bindings, Default::default())
            .unwrap()
    );
    assert_eq!(
        *prepass.external_texture(ID).unwrap().view().unwrap(),
        original_view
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
    let cleared_pixels = record_composite(&device, &mut encoder, &ui, &offscreen, ortho, None);
    let submission = queue.submit([encoder.finish()]);
    prepass.submitted(&submission);
    assert_pixels(&device, &submission, &cleared_pixels, &[(16, 16, BLUE)]);

    let mut last_view = original_view;
    for (side, backing, view_changed) in [
        (63, 64, false),
        (65, 128, true),
        (64, 128, false),
        (17, 32, true),
    ] {
        let mut resized = Scene::new(side, side);
        let inset = f64::from(side) / 4.0;
        resized.set_paint(AlphaColor::from_rgba8(0, 255, 0, 255));
        resized.fill_rect(&VelloRect::new(inset, inset, 3.0 * inset, 3.0 * inset));
        let edge = f64::from(side);
        resized.fill_rect(&VelloRect::new(edge - 2.0, 0.0, edge, edge));
        let mut encoder = device.create_command_encoder(&Default::default());
        let mut prepass = layers.begin_prepass();
        assert_eq!(
            prepass
                .render(&mut encoder, ID, 2, &resized, &bindings, Default::default())
                .unwrap(),
            view_changed,
        );
        let desc = prepass.external_texture(ID).unwrap();
        assert_eq!(*desc.view().unwrap() != last_view, view_changed);
        assert_eq!(desc.texture().width(), backing);
        last_view = desc.view().unwrap().clone();
        let uv = prepass.uv_rect(ID).unwrap();
        assert_eq!(uv.u1, f32::from(side) / backing as f32);
        assert_eq!(uv.u1, uv.v1);
        list.clear();
        list.push(layer_draw(TEXTURE, Rect::new(0.0, 0.0, SIZE, SIZE), uv));
        let mut registry = ui.texture_transaction();
        let staged = prepass
            .stage_registry(|id, candidate| {
                assert_eq!(id, ID);
                assert!(view_changed);
                registry.stage(TEXTURE, candidate)
            })
            .unwrap();
        registry
            .prepare(&mut offscreen, &queue, &list, TARGET, offscreen_surface())
            .unwrap();
        let resized_pixels =
            record_composite(&device, &mut encoder, &registry, &offscreen, ortho, None);
        let submission = queue.submit([encoder.finish()]);
        staged.submitted(&submission);
        registry.submitted(&submission).unwrap();
        let committed = layers.external_texture(ID).unwrap();
        assert_eq!(*committed.view().unwrap(), last_view);
        assert_eq!(committed.texture().height(), backing);
        assert_eq!(layers.uv_rect(ID), Some(uv));
        assert_pixels(
            &device,
            &submission,
            &resized_pixels,
            &[
                (32, 32, [0, 255, 0, 255]),
                (8, 8, BLUE),
                (63, 32, [0, 255, 0, 255]),
            ],
        );
    }
    assert!(layers.remove(ID));
    assert!(layers.external_texture(ID).is_none());
    assert!(ui.unregister_external_texture(TEXTURE));
    drop((overlay, world, offscreen));
}

#[test]
fn vello_prepass_rejects_invalid_sizes() {
    let (_, device, queue) = device_and_queue();
    let limit = device.limits().max_texture_dimension_2d;
    let above_limit = u16::try_from(limit + 1).expect("default device limit fits in u16");
    let mut layers = VelloLayerRenderer::new(&device, &queue);
    let mut prepass = layers.begin_prepass();
    let mut encoder = device.create_command_encoder(&Default::default());
    let bindings = TextureBindings::new();
    for (width, height) in [(0, 1), (1, 0), (above_limit, 1), (1, above_limit)] {
        let scene = Scene::new(width, height);
        assert!(matches!(
            prepass.render(&mut encoder, ID, 1, &scene, &bindings, Default::default()),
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
    let (_, device, queue) = device_and_queue();
    let mut layers = VelloLayerRenderer::new(&device, &queue);
    let bindings = TextureBindings::new();
    let scene = Scene::new(16, 16);
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut prepass = layers.begin_prepass();
    assert!(
        prepass
            .render(&mut encoder, ID, 1, &scene, &bindings, Default::default())
            .unwrap()
    );
    let view = prepass
        .external_texture(ID)
        .unwrap()
        .view()
        .unwrap()
        .clone();

    let invalid = Scene::new(0, 16);
    assert!(matches!(
        prepass.render(&mut encoder, ID, 2, &invalid, &bindings, Default::default()),
        Err(VelloLayerError::InvalidSize {
            width: 0,
            height: 16,
            ..
        })
    ));
    assert_eq!(*prepass.external_texture(ID).unwrap().view().unwrap(), view);

    let second = VelloLayerId(2);
    assert!(
        prepass
            .render(
                &mut encoder,
                second,
                1,
                &scene,
                &bindings,
                Default::default()
            )
            .unwrap()
    );
    let submission = queue.submit([encoder.finish()]);
    prepass.submitted(&submission);
    assert_eq!(*layers.external_texture(ID).unwrap().view().unwrap(), view);
    assert!(layers.external_texture(second).is_some());
}

#[test]
fn vello_prepass_composites_distinct_layers_with_opacity_in_one_submit() {
    let (adapter, device, queue) = device_and_queue();
    let mut layers = VelloLayerRenderer::new(&device, &queue);
    let mut ui = WgpuUiRenderer::new(&device, &adapter).unwrap();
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
                .render(&mut encoder, id, 1, scene, &bindings, Default::default())
                .unwrap()
        );
        ui.register_external_texture(texture, prepass.external_texture(id).unwrap().clone())
            .unwrap();
        list.push_external_texture(
            Rect::new(x, 0.0, SIZE / 2.0, SIZE / 2.0),
            texture,
            UvRect::FULL,
            Color::WHITE,
            Default::default(),
        );
    }
    assert_ne!(
        *prepass.external_texture(ID).unwrap().view().unwrap(),
        *prepass
            .external_texture(gradient_id)
            .unwrap()
            .view()
            .unwrap()
    );
    group.reset();
    assert!(
        !prepass
            .render(&mut encoder, ID, 1, &group, &bindings, Default::default())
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
    let (adapter, device, queue) = device_and_queue();
    let mut layers = VelloLayerRenderer::new(&device, &queue);
    let mut ui = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let bindings = TextureBindings::new();
    let image_id = vello_gpu::TextureId(1);
    let solid = solid_scene(16, 16, [0, 255, 0, 255]);
    let mut gradient = Scene::new(16, 16);
    gradient.set_paint(Gradient::new_linear((4.0, 0.0), (12.0, 0.0)).with_stops([
        AlphaColor::from_rgba8(255, 0, 0, 255),
        AlphaColor::from_rgba8(255, 255, 0, 255),
    ]));
    gradient.fill_rect(&VelloRect::new(0.0, 0.0, 16.0, 16.0));
    let mut broken = Scene::new(16, 16);
    broken.set_paint(vello_gpu::Image {
        image: vello_gpu::ImageSource::external_texture(
            image_id,
            vello_gpu::TextureRegion::Full,
            false,
        ),
        sampler: Default::default(),
    });
    broken.fill_rect(&VelloRect::new(0.0, 0.0, 16.0, 16.0));

    let original = {
        let mut prepass = layers.begin_prepass();
        let mut encoder = device.create_command_encoder(&Default::default());
        assert!(
            prepass
                .render(&mut encoder, ID, 1, &solid, &bindings, Default::default())
                .unwrap()
        );
        let desc = prepass.external_texture(ID).unwrap();
        let original = desc.view().unwrap().clone();
        ui.register_external_texture(TEXTURE, desc.clone()).unwrap();
        prepass.submitted(&queue.submit([encoder.finish()]));
        original
    };

    let mut list = DrawList::new();
    list.push(layer_draw(
        TEXTURE,
        Rect::new(0.0, 0.0, SIZE, SIZE),
        UvRect::FULL,
    ));
    let mut state = ui.create_pass_state();
    ui.prepare(&mut state, &queue, &list, TARGET, offscreen_surface())
        .unwrap();

    for fail in [false, true] {
        let mut prepass = layers.begin_prepass();
        let mut encoder = device.create_command_encoder(&Default::default());
        assert!(
            !prepass
                .render(
                    &mut encoder,
                    ID,
                    2,
                    &gradient,
                    &bindings,
                    Default::default()
                )
                .unwrap()
        );
        assert!(
            prepass
                .render(
                    &mut encoder,
                    VelloLayerId(2),
                    1,
                    &solid,
                    &bindings,
                    Default::default()
                )
                .unwrap()
        );
        if fail {
            assert!(matches!(
                prepass.render(&mut encoder, VelloLayerId(3), 1, &broken, &bindings, Default::default()),
                Err(VelloLayerError::Render(vello_gpu::RenderError::MissingTextureBinding(id)))
                    if id == image_id
            ));
            assert_eq!(
                *prepass.external_texture(ID).unwrap().view().unwrap(),
                original
            );
            assert!(prepass.external_texture(VelloLayerId(2)).is_none());
            assert!(!prepass.remove(ID));
            assert!(matches!(
                prepass.render(&mut encoder, ID, 3, &solid, &bindings, Default::default()),
                Err(VelloLayerError::Aborted)
            ));
        }
        let staged = prepass.stage_registry(|id, _| {
            assert!(!fail);
            assert_eq!(id, VelloLayerId(2));
            Ok(())
        });
        match (fail, staged) {
            (false, Ok(staged)) => drop(staged),
            (true, Err(VelloLayerError::Aborted)) => {}
            (_, result) => panic!("unexpected result {result:?}"),
        }
        drop(encoder);

        assert_eq!(
            *layers.external_texture(ID).unwrap().view().unwrap(),
            original
        );
        assert!(layers.external_texture(VelloLayerId(2)).is_none());
        let mut encoder = device.create_command_encoder(&Default::default());
        let pixels = record_composite(
            &device,
            &mut encoder,
            &ui,
            &state,
            ortho_projection(SIZE, SIZE),
            None,
        );
        let submission = queue.submit([encoder.finish()]);
        assert_pixels(&device, &submission, &pixels, &[(4, 32, [0, 255, 0, 255])]);
    }

    let mut prepass = layers.begin_prepass();
    let mut encoder = device.create_command_encoder(&Default::default());
    assert!(
        !prepass
            .render(
                &mut encoder,
                ID,
                2,
                &gradient,
                &bindings,
                Default::default()
            )
            .unwrap()
    );
    let pixels = record_composite(
        &device,
        &mut encoder,
        &ui,
        &state,
        ortho_projection(SIZE, SIZE),
        None,
    );
    let submission = queue.submit([encoder.finish()]);
    prepass.submitted(&submission);
    assert_pixels(
        &device,
        &submission,
        &pixels,
        &[(4, 32, [255, 0, 0, 255]), (56, 32, [255, 255, 0, 255])],
    );
}

#[test]
fn vello_prepass_evictions_commit_with_the_batch() {
    let (adapter, device, queue) = device_and_queue();
    let mut layers = VelloLayerRenderer::new(&device, &queue);
    let bindings = TextureBindings::new();
    let scene = solid_scene(16, 16, [0, 255, 0, 255]);
    let canceled = VelloLayerId(2);
    let mut ui = WgpuUiRenderer::new(&device, &adapter).unwrap();

    let mut encoder = device.create_command_encoder(&Default::default());
    let mut prepass = layers.begin_prepass();
    assert!(
        prepass
            .render(&mut encoder, ID, 1, &scene, &bindings, Default::default())
            .unwrap()
    );
    assert!(
        prepass
            .render(
                &mut encoder,
                canceled,
                1,
                &scene,
                &bindings,
                Default::default()
            )
            .unwrap()
    );
    assert!(prepass.remove(canceled));
    let mut registry = ui.texture_transaction();
    let staged = prepass
        .stage_registry(|id, desc| {
            assert_eq!(id, ID);
            registry.stage(TEXTURE, desc)
        })
        .unwrap();
    let index = queue.submit([encoder.finish()]);
    staged.submitted(&index);
    registry.submitted(&index).unwrap();
    assert!(layers.external_texture(canceled).is_none());
    let original_view = layers.external_texture(ID).unwrap().view().unwrap().clone();

    {
        let mut prepass = layers.begin_prepass();
        assert!(prepass.remove(ID));
        assert!(!prepass.remove(ID));
        assert!(prepass.external_texture(ID).is_none());
        assert!(prepass.uv_rect(ID).is_none());
        let mut registry = ui.texture_transaction();
        let staged = prepass
            .stage_registry(|id, desc| {
                assert_eq!(id, ID);
                assert!(desc.is_none());
                registry.stage(TEXTURE, desc)
            })
            .unwrap();
        assert_eq!(registry.external_texture_count(), 0);
        drop(staged);
    }
    assert_eq!(
        *layers.external_texture(ID).unwrap().view().unwrap(),
        original_view
    );
    assert_eq!(ui.external_texture_count(), 1);

    let mut encoder = device.create_command_encoder(&Default::default());
    let mut prepass = layers.begin_prepass();
    assert!(prepass.remove(ID));
    assert!(
        prepass
            .render(&mut encoder, ID, 1, &scene, &bindings, Default::default())
            .unwrap()
    );
    assert_ne!(
        *prepass.external_texture(ID).unwrap().view().unwrap(),
        original_view
    );
    let mut registry = ui.texture_transaction();
    let owner = std::sync::Arc::new(());
    let lease = std::sync::Arc::downgrade(&owner);
    let staged = prepass
        .stage_registry(|id, desc| {
            assert_eq!(id, ID);
            assert!(desc.is_some());
            registry.stage(TEXTURE, desc.map(|desc| desc.with_owner(owner.clone())))
        })
        .unwrap();
    let index = queue.submit([encoder.finish()]);
    staged.submitted(&index);
    registry.submitted(&index).unwrap();

    drop(owner);
    assert!(lease.strong_count() > 0);
    let mut prepass = layers.begin_prepass();
    assert!(prepass.remove(ID));
    let mut registry = ui.texture_transaction();
    let staged = prepass
        .stage_registry(|id, desc| {
            assert_eq!(id, ID);
            assert!(desc.is_none());
            registry.stage(TEXTURE, desc)
        })
        .unwrap();
    let index = queue.submit([]);
    staged.submitted(&index);
    registry.submitted(&index).unwrap();
    assert!(layers.external_texture(ID).is_none());
    assert_eq!(ui.external_texture_count(), 0);
    assert!(lease.upgrade().is_none());
}

#[test]
fn vello_registry_keeps_prepared_slots_isolated_until_submission() {
    let (adapter, device, queue) = device_and_queue();
    let mut layers = VelloLayerRenderer::new(&device, &queue);
    let mut ui = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let bindings = TextureBindings::new();
    let green = [0, 255, 0, 255];
    let red = [255, 0, 0, 255];
    let small = solid_scene(16, 16, green);
    let large = solid_scene(64, 64, red);

    let mut encoder = device.create_command_encoder(&Default::default());
    let mut prepass = layers.begin_prepass();
    assert!(
        prepass
            .render(&mut encoder, ID, 1, &small, &bindings, Default::default())
            .unwrap()
    );
    let first_view = prepass
        .external_texture(ID)
        .unwrap()
        .view()
        .unwrap()
        .clone();
    let mut registry = ui.texture_transaction();
    let staged = prepass
        .stage_registry(|_, desc| registry.stage(TEXTURE, desc))
        .unwrap();
    let index = queue.submit([encoder.finish()]);
    staged.submitted(&index);
    registry.submitted(&index).unwrap();

    let mut list = DrawList::new();
    list.push(layer_draw(
        TEXTURE,
        Rect::new(0.0, 0.0, SIZE, SIZE),
        UvRect::FULL,
    ));
    let mut committed_pass = ui.create_pass_state();
    ui.prepare(
        &mut committed_pass,
        &queue,
        &list,
        TARGET,
        offscreen_surface(),
    )
    .unwrap();
    let ortho = ortho_projection(SIZE, SIZE);
    let pixels = |encoder: &mut wgpu::CommandEncoder, ui: &WgpuUiRenderer, state: &UiPassState| {
        record_composite(&device, encoder, ui, state, ortho, None)
    };
    let mut candidate_pass = ui.create_pass_state();
    ui.prepare(
        &mut candidate_pass,
        &queue,
        &list,
        TARGET,
        offscreen_surface(),
    )
    .unwrap();

    for submit in [false, true] {
        let mut encoder = device.create_command_encoder(&Default::default());
        let mut prepass = layers.begin_prepass();
        assert!(
            prepass
                .render(&mut encoder, ID, 2, &large, &bindings, Default::default())
                .unwrap()
        );
        let mut registry = ui.texture_transaction();
        let staged = prepass
            .stage_registry(|_, desc| registry.stage(TEXTURE, desc))
            .unwrap();
        registry
            .prepare(
                &mut candidate_pass,
                &queue,
                &list,
                TARGET,
                offscreen_surface(),
            )
            .unwrap();
        let candidate = pixels(&mut encoder, &registry, &candidate_pass);
        let committed = pixels(&mut encoder, &registry, &committed_pass);
        if submit {
            let index = queue.submit([encoder.finish()]);
            staged.submitted(&index);
            registry.submitted(&index).unwrap();
            assert_pixels(&device, &index, &candidate, &[(32, 32, red)]);
            assert_pixels(&device, &index, &committed, &[(32, 32, green)]);
            assert_ne!(
                *layers.external_texture(ID).unwrap().view().unwrap(),
                first_view
            );
        } else {
            drop((staged, registry, encoder));
            assert_eq!(
                *layers.external_texture(ID).unwrap().view().unwrap(),
                first_view
            );
        }

        let mut encoder = device.create_command_encoder(&Default::default());
        if !submit {
            assert!(matches!(
                ui.prepare_layers(
                    &mut candidate_pass,
                    &mut encoder,
                    [SIDE; 2],
                    fret_wgpu::BackdropSource::Clear(wgpu::Color::BLUE),
                ),
                Err(fret_wgpu::RenderError::InvalidatedTextureCandidate)
            ));
            let stats = ui
                .prepare(
                    &mut candidate_pass,
                    &queue,
                    &list,
                    TARGET,
                    offscreen_surface(),
                )
                .unwrap();
            assert_eq!(stats.instance_upload_bytes, 0);
        }
        let committed = pixels(&mut encoder, &ui, &committed_pass);
        let previously_staged = pixels(&mut encoder, &ui, &candidate_pass);
        let index = queue.submit([encoder.finish()]);
        let expected = [(32, 32, if submit { red } else { green })];
        assert_pixels(&device, &index, &committed, &expected);
        assert_pixels(&device, &index, &previously_staged, &expected);
    }
}

#[test]
fn vello_layer_clear_and_reset_return_retired_ids_and_allow_reuse() {
    let (_, device, queue) = device_and_queue();
    let mut layers = VelloLayerRenderer::new(&device, &queue);
    let bindings = TextureBindings::new();
    let scene = solid_scene(16, 16, [0, 255, 0, 255]);
    let mut last_view = None;
    for reset in [Some(false), Some(true), None] {
        let mut encoder = device.create_command_encoder(&Default::default());
        let mut prepass = layers.begin_prepass();
        assert!(
            prepass
                .render(&mut encoder, ID, 1, &scene, &bindings, Default::default())
                .unwrap()
        );
        let view = prepass
            .external_texture(ID)
            .unwrap()
            .view()
            .unwrap()
            .clone();
        assert_ne!(last_view.as_ref(), Some(&view));
        last_view = Some(view);
        prepass.submitted(&queue.submit([encoder.finish()]));
        let ids = match reset {
            Some(true) => layers.reset_and_shrink(),
            Some(false) => layers.clear(),
            None => break,
        };
        assert_eq!(ids, [ID]);
        assert!(layers.external_texture(ID).is_none());
    }
    assert!(layers.external_texture(ID).is_some());
}

#[test]
fn vello_layer_srgb_and_hdr_outputs_keep_premultiplied_color_with_depth() {
    let (adapter, device, queue) = device_and_queue();
    let mut layers = VelloLayerRenderer::new(&device, &queue);
    let mut ui = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let bindings = TextureBindings::new();
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut prepass = layers.begin_prepass();
    let mut list = DrawList::new();
    let mut scene = Scene::new(17, 31);
    scene.set_paint(AlphaColor::from_rgba8(128, 0, 0, 128));
    scene.fill_rect(&VelloRect::new(0.0, 0.0, 17.0, 16.0));
    scene.set_paint(AlphaColor::from_rgba8(0, 255, 0, 255));
    scene.fill_rect(&VelloRect::new(0.0, 16.0, 17.0, 31.0));
    for (id, x, format, wgpu_format) in [
        (
            ID,
            0.0,
            VelloLayerFormat::Rgba8UnormSrgb,
            wgpu::TextureFormat::Rgba8UnormSrgb,
        ),
        (
            VelloLayerId(2),
            SIZE / 2.0,
            VelloLayerFormat::Rgba16Float,
            wgpu::TextureFormat::Rgba16Float,
        ),
    ] {
        let options = VelloLayerOptions {
            format,
            depth: true,
            mipmaps: false,
        };
        assert!(
            prepass
                .render(&mut encoder, id, 1, &scene, &bindings, options)
                .unwrap()
        );
        let desc = prepass.external_texture(id).unwrap();
        assert_eq!(desc.texture().format(), wgpu_format);
        assert_eq!(desc.transfer, ColorTransfer::Linear);
        assert_eq!(desc.alpha, AlphaMode::Premultiplied);
        assert_eq!(desc.texture().mip_level_count(), 1);
        list.push(layer_draw(
            TextureId(id.0),
            Rect::new(x, 0.0, SIZE / 2.0, SIZE),
            prepass.uv_rect(id).unwrap(),
        ));
    }
    let mut registry = ui.texture_transaction();
    let staged = prepass
        .stage_registry(|id, desc| registry.stage(TextureId(id.0), desc))
        .unwrap();
    let mut state = registry.create_pass_state();
    registry
        .prepare(&mut state, &queue, &list, TARGET, offscreen_surface())
        .unwrap();
    let pixels = record_composite(
        &device,
        &mut encoder,
        &registry,
        &state,
        ortho_projection(SIZE, SIZE),
        None,
    );
    let submission = queue.submit([encoder.finish()]);
    registry.submitted(&submission).unwrap();
    staged.submitted(&submission);
    assert_pixels(
        &device,
        &submission,
        &pixels,
        &[
            (4, 14, BLENDED_RED),
            (36, 14, BLENDED_RED),
            (4, 48, [0, 255, 0, 255]),
            (36, 48, [0, 255, 0, 255]),
        ],
    );
}

#[test]
fn vello_layer_mips_average_linear_color_and_extend_the_padding() {
    let (adapter, device, queue) = device_and_queue();
    let mut layers = VelloLayerRenderer::new(&device, &queue);
    let mut ui = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let bindings = TextureBindings::new();
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut prepass = layers.begin_prepass();
    let mut list = DrawList::new();
    let mut stripes = solid_scene(33, 19, [255, 255, 255, 255]);
    stripes.set_paint(AlphaColor::from_rgba8(0, 0, 0, 255));
    for x in (0..32).step_by(2) {
        stripes.fill_rect(&VelloRect::new(f64::from(x), 0.0, f64::from(x + 1), 19.0));
    }
    let solid = solid_scene(33, 19, [0, 255, 0, 255]);
    let options = VelloLayerOptions {
        format: VelloLayerFormat::Rgba8UnormSrgb,
        mipmaps: true,
        ..Default::default()
    };
    for (id, x, scene) in [(ID, 0.0, &stripes), (VelloLayerId(2), 16.0, &solid)] {
        assert!(
            prepass
                .render(&mut encoder, id, 1, scene, &bindings, options)
                .unwrap()
        );
        let desc = prepass.external_texture(id).unwrap();
        assert_eq!(desc.texture().mip_level_count(), 7);
        assert_eq!(desc.sampler.mipmap_filter, wgpu::MipmapFilterMode::Linear);
        list.push(layer_draw(
            TextureId(id.0),
            Rect::new(x, 0.0, 4.0, 4.0),
            prepass.uv_rect(id).unwrap(),
        ));
    }
    let mut registry = ui.texture_transaction();
    let staged = prepass
        .stage_registry(|id, desc| registry.stage(TextureId(id.0), desc))
        .unwrap();
    let mut state = registry.create_pass_state();
    registry
        .prepare(
            &mut state,
            &queue,
            &list,
            WORLD_TARGET,
            UiSurface::WorldSpace3D {
                width: SIZE,
                height: SIZE,
                pixels_per_unit: 1.0,
                raster_scale: 1.0,
                model_matrix: glam::Mat4::from_scale(glam::vec3(2.0 / SIZE, 2.0 / SIZE, 1.0))
                    .to_cols_array_2d(),
            },
        )
        .unwrap();
    let pixels = record_composite(
        &device,
        &mut encoder,
        &registry,
        &state,
        glam::Mat4::IDENTITY.to_cols_array_2d(),
        Some(1.0),
    );
    let submission = queue.submit([encoder.finish()]);
    registry.submitted(&submission).unwrap();
    staged.submitted(&submission);
    assert_pixels(
        &device,
        &submission,
        &pixels,
        &[
            (1, 1, [128, 128, 128, 255]),
            (2, 2, [128, 128, 128, 255]),
            (16, 0, [0, 255, 0, 255]),
            (19, 3, [0, 255, 0, 255]),
        ],
    );
}

fn solid_scene(width: u16, height: u16, [r, g, b, a]: [u8; 4]) -> Scene {
    let mut scene = Scene::new(width, height);
    scene.set_paint(AlphaColor::from_rgba8(r, g, b, a));
    scene.fill_rect(&VelloRect::new(
        0.0,
        0.0,
        f64::from(width),
        f64::from(height),
    ));
    scene
}

fn layer_draw(texture: TextureId, bounds: Rect, uv: UvRect) -> DrawCmd {
    DrawCmd::ExternalTexture {
        bounds,
        texture,
        uv,
        tint: Color::WHITE,
        paint: None,
    }
}

fn offscreen_surface() -> UiSurface {
    UiSurface::Offscreen {
        width: SIZE,
        height: SIZE,
        scale_factor: 1.0,
    }
}

fn device_and_queue() -> (wgpu::Adapter, wgpu::Device, wgpu::Queue) {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .expect("headless GPU adapter");
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))
        .expect("headless GPU device");
    (adapter, device, queue)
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
        format: TARGET.color_format(),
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
        ui.render_with_projection(
            state,
            &mut fret_wgpu::UiRenderPass::new(&mut pass, [SIDE, SIDE]),
            projection,
        )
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
