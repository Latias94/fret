use std::{
    sync::{Arc, mpsc},
    time::Duration,
};

use fret_render::{
    BlendMode, Color, DrawCmd, DrawList, Icon, IconPath, IconStyle, Rect, TextureId, UiSurface,
    UvRect,
};
use fret_wgpu::{BackdropSource, PassTargetKey, UiPassState, UiRenderPass};

use super::*;

const SIZE: [u32; 2] = [64, 16];
const TILE: TextureId = TextureId(23);
const TIMEOUT: Duration = Duration::from_secs(5);

#[test]
fn checked_configuration_catches_validation_and_observes_terminal_device_loss() {
    let instance = wgpu::Instance::default();
    let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
        return;
    };
    let (device, _queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let errors = Arc::new(DeviceErrorState::default());
    let observer = Arc::clone(&errors);
    device.set_device_lost_callback(move |reason, message| observer.report_loss(reason, &message));
    let result = pollster::block_on(super::gpu::checked_surface_configuration(
        &device,
        &errors,
        || {
            let _ = device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 3,
                usage: wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: true,
            });
        },
    ));
    assert!(result.is_err());
    assert!(!errors.is_lost());
    assert!(
        errors
            .latest()
            .unwrap()
            .contains("surface configuration failed")
    );
    assert!(
        !pollster::block_on(super::gpu::checked_surface_configuration(
            &device,
            &errors,
            || device.destroy()
        ))
        .unwrap()
    );
    assert!(errors.is_lost());
}

#[test]
fn vram_rebuild_renders_retained_content_in_one_frame_and_parks_between_frames() {
    let instance = wgpu::Instance::default();
    let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
        eprintln!("Skipping surface lifecycle test because no headless GPU adapter is available");
        return;
    };
    eprintln!("Surface lifecycle adapter: {:?}", adapter.get_info());
    let make_config = || {
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        SharedGpuConfig {
            instance: instance.clone(),
            adapter: adapter.clone(),
            device,
            queue,
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            errors: Arc::new(DeviceErrorState::default()),
        }
    };
    let mut runtime = SurfaceRuntime::default();
    let wake = runtime.resume_gpu(Some(make_config())).unwrap();
    runtime
        .uploads
        .upload_rgba8(TILE, 1, 1, &[255, 0, 0, 255])
        .unwrap();
    let mut list = DrawList::new();
    let rect = Rect::new(0.0, 0.0, SIZE[0] as f32, SIZE[1] as f32);
    list.push(DrawCmd::PushLayer {
        opacity: 0.5,
        blend_mode: BlendMode::SrcOver,
        bounds: rect,
        color_matrix: None,
    });
    list.push_external_texture(rect, TILE, UvRect::FULL, Color::WHITE, Default::default());
    list.push(DrawCmd::PopLayer);
    let icon = Icon::new([IconPath::new("M0 0H24V24H0Z", IconStyle::Fill)]);
    list.push_icon(&icon, Rect::new(24.0, 4.0, 8.0, 8.0), Color::WHITE);

    let mut pass = None;
    let mut render =
        |gpu: &mut SharedGpuContext, _: Option<&mut WindowGpu>, _: &mut RenderSlots| {
            let state = pass.get_or_insert_with(|| gpu.renderer.create_pass_state());
            let pixels = render_and_readback(gpu, state, &list);
            assert_eq!(gpu.renderer.external_texture_count(), 1);
            pixels
        };
    let pixels = runtime
        .frame_gpu(SurfaceId::ROOT, wake, 0, &mut render)
        .unwrap()
        .unwrap();
    // Opacity 0.5 over 8-bit UNORM yields 127.5, which GPUs legitimately round to 127 or 128.
    assert!(
        pixels[0].abs_diff(128) <= 1
            && pixels[1] == 0
            && pixels[2] == 0
            && pixels[3].abs_diff(128) <= 1,
        "unexpected premultiplied pixel: {:?}",
        &pixels[..4]
    );
    for tick in 1..120 {
        assert!(
            runtime
                .frame_gpu(SurfaceId::ROOT, WakeDemand::Parked, tick, |_, _, _| panic!(
                    "parked frame"
                ))
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(runtime.gpu.as_ref().unwrap().window_submissions(), 1);

    let gpu = runtime.gpu.as_mut().unwrap();
    let mut state = pass.take().unwrap();
    assert_eq!(gpu.renderer.glyph_atlas_page_count(), 1);
    gpu.renderer.purge_vram([&mut state], false);
    assert_eq!(gpu.renderer.glyph_atlas_page_count(), 1);
    gpu.renderer.purge_vram([&mut state], true);
    assert_eq!(gpu.renderer.glyph_atlas_page_count(), 0);
    assert_eq!(render_and_readback(gpu, &mut state, &list), pixels);
    drop(state);
    runtime.purge_vram(true);
    let gpu = runtime.gpu.as_ref().unwrap();
    assert_eq!(gpu.renderer.glyph_atlas_page_count(), 0);

    let old_errors = Arc::clone(&gpu.errors);
    runtime.suspend_gpu();
    assert!(runtime.gpu.is_none());
    assert!(
        runtime
            .frame_gpu(
                SurfaceId::ROOT,
                WakeDemand::ContinuousFrame,
                121,
                |_, _, _| panic!("suspended frame")
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(runtime.uploads.revision(), 1);
    let render_fresh =
        |gpu: &mut SharedGpuContext, _: Option<&mut WindowGpu>, _: &mut RenderSlots| {
            let mut state = gpu.renderer.create_pass_state();
            render_and_readback(gpu, &mut state, &list)
        };
    let wake = runtime.resume_gpu(None).unwrap();
    assert_eq!(
        runtime
            .frame_gpu(SurfaceId::ROOT, wake, 122, render_fresh)
            .unwrap()
            .unwrap(),
        pixels
    );
    assert_eq!(runtime.gpu.as_ref().unwrap().window_submissions(), 1);
    runtime.suspend_gpu();
    old_errors.report_loss(
        wgpu::DeviceLostReason::Unknown,
        "test suspended device loss",
    );
    assert!(runtime.resume_gpu(None).is_err());
    assert!(runtime.gpu_suspended);

    let wake = runtime.resume_gpu(Some(make_config())).unwrap();
    let rebuilt = runtime
        .frame_gpu(SurfaceId::ROOT, wake, 123, render_fresh)
        .unwrap()
        .unwrap();
    if let Some(dir) = std::env::var_os("FRET_GOLDEN_ARTIFACT_DIR") {
        let dir = std::path::Path::new(&dir);
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("surface-before-suspend.rgba8"), &pixels).unwrap();
        std::fs::write(dir.join("surface-after-rebuild.rgba8"), &rebuilt).unwrap();
    }
    assert_eq!(rebuilt, pixels);
    assert_eq!(runtime.gpu.as_ref().unwrap().window_submissions(), 1);
}

fn render_and_readback(
    gpu: &mut SharedGpuContext,
    state: &mut UiPassState,
    list: &DrawList,
) -> Vec<u8> {
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let surface = UiSurface::Offscreen {
        width: SIZE[0] as f32,
        height: SIZE[1] as f32,
        scale_factor: 1.0,
    };
    gpu.renderer.set_gpu_admission_limits(mobile_tbdr_limits());
    gpu.renderer
        .prepare(state, &gpu.queue, list, PassTargetKey::new(format), surface)
        .unwrap();
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("surface lifecycle test target"),
        size: wgpu::Extent3d {
            width: SIZE[0],
            height: SIZE[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    gpu.renderer
        .prepare_layers(
            state,
            &mut encoder,
            SIZE,
            BackdropSource::Clear(wgpu::Color::TRANSPARENT),
        )
        .unwrap();
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        gpu.renderer
            .render_screen(state, &mut UiRenderPass::new(&mut pass, SIZE))
            .unwrap();
    }
    let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(SIZE[0] * SIZE[1] * 4),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(SIZE[0] * 4),
                rows_per_image: None,
            },
        },
        texture.size(),
    );
    let submission = gpu.submissions.submit(&gpu.queue, encoder.finish());
    let (send, receive) = mpsc::sync_channel(1);
    readback.map_async(wgpu::MapMode::Read, .., move |result| {
        send.send(result).unwrap()
    });
    gpu.device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(TIMEOUT),
        })
        .unwrap();
    receive.recv_timeout(TIMEOUT).unwrap().unwrap();
    readback.get_mapped_range(..).unwrap().to_vec()
}
