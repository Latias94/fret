use fret_cpu::{
    CpuMaterialHook, CpuMaterialSample, CpuPixelFormat, CpuTarget, CpuTexture, CpuUiRenderer,
};
use fret_render::{BlendMode, DamageRegion};
use fret_wgpu::{BackdropSource, UiRenderPass};

use super::*;

struct SolidMaterial(MaterialId);

impl CpuMaterialHook for SolidMaterial {
    fn supports(&self, material: MaterialId) -> bool {
        material == self.0
    }

    fn sample(&self, sample: CpuMaterialSample<'_>) -> Color {
        bytemuck::pod_read_unaligned(sample.payload)
    }
}

fn capture_layer_pixels(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &WgpuUiRenderer,
    state: &mut UiPassState,
) -> Vec<[u8; 4]> {
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer
        .prepare_layers(
            state,
            &mut encoder,
            [SIDE; 2],
            BackdropSource::Clear(wgpu::Color::TRANSPARENT),
        )
        .unwrap();
    let readback = record_pixels(device, &mut encoder, TARGET, None, |pass| {
        renderer
            .render_screen(state, &mut UiRenderPass::new(pass, [SIDE; 2]))
            .unwrap();
    });
    read_pixels(device, queue.submit([encoder.finish()]), &readback)
}

#[test]
fn ancestor_opacity_culls_and_composites_materials_and_external_textures() {
    let (adapter, device, queue) = headless_gpu();
    let mut gpu = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = gpu.create_pass_state();
    let layer_target = gpu.isolated_layer_target().unwrap();
    let material = register_solid_material(
        &device,
        &mut gpu,
        "@test/ancestor-opacity",
        layer_target,
        true,
        true,
    );
    let image = texture(
        &device,
        1,
        1,
        FORMAT,
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let green = [0, 255, 0, 255];
    let id = TextureId(1);
    put(&queue, &image, &green);
    gpu.register_external_texture(id, texture_desc(&image))
        .unwrap();
    let mut cpu = CpuUiRenderer::new();
    cpu.register_texture(id, CpuTexture::from_rgba8(1, 1, &green).unwrap());
    cpu.set_material_hook(Some(Box::new(SolidMaterial(material))));

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32))
        .unwrap();
    let group = spawn_bounded_child(
        &mut tree,
        root,
        NodeKind::Box,
        Rect::new(0.0, 0.0, 64.0, 48.0),
        NodeStyle::default(),
    );
    let custom = spawn_bounded_child(
        &mut tree,
        group,
        NodeKind::custom(material),
        Rect::new(8.0, 8.0, 32.0, 32.0),
        NodeStyle::default(),
    );
    tree.node_mut(custom)
        .unwrap()
        .set_material_parameters(Some(bytemuck::bytes_of(&RED)))
        .unwrap();
    spawn_bounded_child(
        &mut tree,
        group,
        NodeKind::viewport(Some(id), UvRect::FULL, false),
        Rect::new(24.0, 8.0, 32.0, 32.0),
        NodeStyle::default(),
    );

    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let mut cpu_pixels = vec![0; (SIDE * SIDE * 4) as usize];
    for opacity in [0.5, 0.0] {
        tree.node_mut(group).unwrap().set_opacity(opacity).unwrap();
        extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut list);
        let visible = opacity > 0.0;
        if visible {
            assert!(matches!(
                list.commands(),
                [DrawCmd::PushLayer { opacity: 0.5, blend_mode: BlendMode::SrcOver, .. },
                 DrawCmd::CustomMaterial { opacity: 1.0, .. },
                 DrawCmd::ExternalTexture { tint, .. }, DrawCmd::PopLayer]
                if *tint == Color::WHITE
            ));
        } else {
            assert!(list.commands().is_empty());
        }
        let stats = gpu
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap();
        assert_eq!(stats.custom_materials, u32::from(visible));
        assert_eq!(stats.external_textures, u32::from(visible));
        assert_eq!(state.layer_count(), usize::from(visible));
        let gpu_pixels = capture_layer_pixels(&device, &queue, &gpu, &mut state);
        let cpu_stats = cpu
            .render(
                &list,
                CpuTarget {
                    pixels: &mut cpu_pixels,
                    width: SIDE,
                    height: SIDE,
                    stride: (SIDE * 4) as usize,
                    format: CpuPixelFormat::Rgba8Srgb,
                    scale_factor: 1.0,
                },
                DamageRegion::FULL,
                &text,
            )
            .unwrap();
        assert_eq!(cpu_stats.commands_drawn, 2 * usize::from(visible));
        assert_eq!(
            (cpu_stats.unsupported_materials, cpu_stats.missing_textures),
            (0, 0)
        );
        let cpu_pixels = cpu_pixels.as_chunks::<4>().0;
        // The overlap at x=32 is green with the same alpha as both single-draw regions.
        for (x, straight, premul) in [
            (12, [255, 0, 0, 128], [128, 0, 0, 128]),
            (32, [0, 255, 0, 128], [0, 128, 0, 128]),
            (48, [0, 255, 0, 128], [0, 128, 0, 128]),
            (60, [0; 4], [0; 4]),
        ] {
            assert_eq!(
                at(cpu_pixels, x, 16),
                if visible { straight } else { [0; 4] }
            );
            let expected = if visible { premul } else { [0; 4] };
            let actual = at(&gpu_pixels, x, 16);
            if expected == [0; 4] {
                assert_eq!(actual, expected);
            } else {
                assert!(
                    actual
                        .into_iter()
                        .zip(expected)
                        .all(|(a, b)| a.abs_diff(b) <= 1),
                    "opacity {opacity}, pixel at ({x}, 16): {actual:?}, expected {expected:?}"
                );
            }
        }
    }
}

#[test]
fn texture_content_revision_refreshes_isolation_without_uploading_instances() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let image = texture(
        &device,
        1,
        1,
        FORMAT,
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let id = TextureId(1);
    put(&queue, &image, &[255, 0, 0, 128]);
    renderer
        .register_external_texture(id, texture_desc(&image))
        .unwrap();
    let bounds = Rect::new(20.0, 24.0, 36.0, 28.0);
    let mut list = DrawList::new();
    list.push(DrawCmd::PushLayer {
        opacity: 0.5,
        blend_mode: BlendMode::SrcOver,
        bounds,
        color_matrix: None,
    });
    list.push(external(id.0, bounds, Color::WHITE));
    list.push(DrawCmd::PopLayer);

    let first = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert!(first.instance_upload_bytes > 0);
    assert_eq!(state.layer_count(), 1);
    let before = capture_layer_pixels(&device, &queue, &renderer, &mut state);
    assert_eq!(at(&before, 32, 32), [64, 0, 0, 64]);
    assert_eq!(at(&before, 19, 32), [0; 4]);

    put(&queue, &image, &[0, 0, 255, 64]);
    assert_no_upload(
        renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap(),
    );
    // A queue write alone leaves the previously rendered layer reusable.
    let unmarked = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(unmarked, before);

    assert!(renderer.mark_texture_updated(id));
    let updated = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_no_upload(updated);
    assert_eq!(updated.external_textures, first.external_textures);
    assert_eq!(updated.draw_calls, first.draw_calls);
    assert_eq!(renderer.external_texture_count(), 1);
    assert_eq!(state.layer_count(), 1);
    let mut stale_encoder = device.create_command_encoder(&Default::default());
    record_pixels(&device, &mut stale_encoder, TARGET, None, |pass| {
        assert!(matches!(
            renderer.render_screen(&state, &mut UiRenderPass::new(pass, [SIDE; 2])),
            Err(RenderError::LayersNotPrepared)
        ));
    });
    drop(stale_encoder);

    let after = capture_layer_pixels(&device, &queue, &renderer, &mut state);
    assert_eq!(at(&after, 32, 32), [0, 0, 32, 32]);
    assert_eq!(at(&after, 19, 32), [0; 4]);
}
