use super::*;
use fret_render::{BlendMode, Color, Corners, DrawCmd, DrawList, Rect, UiSurface};

#[test]
fn moving_glass_reuses_all_capture_textures_and_seed_bindings() {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let target = PassTargetKey::new(wgpu::TextureFormat::Rgba8Unorm);
    let surface = UiSurface::ScreenOverlay {
        width: 160.0,
        height: 96.0,
        scale_factor: 1.0,
    };
    let mut snapshot = None;
    // The blur's 8px padding yields capture widths of 65px and 64px at the left edge.
    for (x, capture_width) in [(8.0, 65), (7.0, 64), (8.0, 65)] {
        list.clear();
        list.push_quad(
            Rect::new(0.0, 0.0, 80.0, 96.0),
            Color::WHITE,
            Default::default(),
            1.0,
            Default::default(),
        );
        let bounds = Rect::new(x, 32.0, 49.0, 20.0);
        list.push(DrawCmd::PushLayer {
            opacity: 0.8,
            blend_mode: BlendMode::SrcOver,
            bounds,
        });
        list.push(DrawCmd::BackdropBlur {
            bounds,
            corners: Corners::all(4.0),
            radius: 3.0,
            opacity: 1.0,
        });
        list.push(DrawCmd::PopLayer);
        renderer
            .prepare(&mut state, &queue, &list, target, surface)
            .unwrap();
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer
            .prepare_layers(
                &mut state,
                &mut encoder,
                [160, 96],
                BackdropSource::Clear(wgpu::Color::BLACK),
            )
            .unwrap();
        let backdrop = state.backdrop.as_ref().unwrap();
        let capture = backdrop.captures[0].as_ref().unwrap();
        assert_eq!(capture.composite.current.unwrap().extent[0], capture_width);
        assert_eq!(capture.sharp.width(), 128);
        let seed = &backdrop.seeds[&0].1;
        let current = (
            backdrop.scratch.clone().unwrap(),
            state.layers.as_ref().unwrap().textures[0]
                .as_ref()
                .unwrap()
                .view
                .clone(),
            capture.sharp.clone(),
            capture
                .passes
                .iter()
                .map(|pass| {
                    (
                        pass.view.clone(),
                        pass.binding.uniform.clone(),
                        pass.binding.group.clone(),
                    )
                })
                .collect::<Vec<_>>(),
            capture.composite.group.clone(),
            seed.uniform.clone(),
            seed.group.clone(),
        );
        if let Some(prior) = &snapshot {
            assert_eq!(prior, &current);
        }
        snapshot = Some(current);
        assert_eq!(state.layer_count(), 1);
        assert_eq!(state.backdrop_count(), 1);
        let submit = queue.submit([encoder.finish()]);
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submit),
                timeout: None,
            })
            .unwrap();
    }
}
