use std::sync::mpsc;
use std::time::Duration;

use fret_render::{Color, DrawList, Rect};
use fret_wgpu::{PassTargetKey, WgpuUiRenderer};
use wgpu::TextureFormat::{Bgra8Unorm, Bgra8UnormSrgb, Rgba8Unorm, Rgba8UnormSrgb};
use winit::dpi::PhysicalSize;

use super::{
    SurfaceCoordinates, clamped_pixels, config_from_capabilities, configured_pixels, native_pass,
};

fn capabilities(formats: Vec<wgpu::TextureFormat>) -> wgpu::SurfaceCapabilities {
    wgpu::SurfaceCapabilities {
        formats,
        present_modes: vec![wgpu::PresentMode::Fifo],
        ..Default::default()
    }
}

#[test]
fn native_config_prefers_the_first_supported_srgb_format() {
    let size = PhysicalSize::new(600, 400);
    let caps = capabilities(vec![Bgra8Unorm, Rgba8UnormSrgb, Bgra8UnormSrgb]);
    let config = config_from_capabilities(&caps, size, 4096).unwrap();
    assert_eq!(config.format, Rgba8UnormSrgb);
    let caps = capabilities(vec![Bgra8Unorm, Rgba8Unorm]);
    assert_eq!(
        config_from_capabilities(&caps, size, 4096).unwrap().format,
        Bgra8Unorm
    );
    assert!(config_from_capabilities(&capabilities(vec![]), size, 4096).is_none());
}

#[test]
fn native_extents_clamp_each_axis_and_preserve_a_suspended_viewport() {
    let caps = capabilities(vec![Bgra8UnormSrgb]);
    for (size, expected) in [
        (PhysicalSize::new(u32::MAX, 576), [4096, 576]),
        (PhysicalSize::new(960, 8192), [960, 4096]),
        (PhysicalSize::new(0, 8192), [0, 4096]),
    ] {
        let config = config_from_capabilities(&caps, size, 4096).unwrap();
        assert_eq!(
            [config.width, config.height],
            expected.map(|pixels| pixels.max(1))
        );
        assert_eq!(configured_pixels(size, &config), expected);
        assert_eq!(clamped_pixels(size, 4096), expected);
    }
}

#[test]
fn fractional_dpi_only_overrides_the_platform_size_to_clamp_to_the_device_limit() {
    let mut coordinates = SurfaceCoordinates::new([800, 450], 1.25, 1.25);
    assert_eq!(
        coordinates.change_dpi(1.5, PhysicalSize::new(800, 450), Some(4096)),
        None
    );
    assert_eq!(coordinates.pixels, [800, 450]);
    assert_eq!(coordinates.zoom(), 1.25);
    assert_eq!(coordinates.scale(), 1.875);
    assert_eq!(coordinates.logical([240.0, 120.0]), [128.0, 64.0]);

    coordinates.pixels = clamped_pixels(PhysicalSize::new(900, 480), 4096);
    assert_eq!(coordinates.surface().logical_size(), (480.0, 256.0));
    assert_eq!(
        coordinates.change_dpi(8.0, PhysicalSize::new(900, 480), Some(4096)),
        Some(PhysicalSize::new(4096, 2560))
    );

    let mut clamped = SurfaceCoordinates::new([4096, 1000], 2.0, 1.25);
    assert_eq!(
        clamped.change_dpi(1.0, PhysicalSize::new(10_000, 1000), Some(4096)),
        Some(PhysicalSize::new(4096, 500))
    );

    let mut minimized = SurfaceCoordinates::new([0, 0], 1.0, 1.25);
    assert_eq!(
        minimized.change_dpi(2.0, PhysicalSize::new(0, 0), Some(4096)),
        None
    );
    assert_eq!(minimized.scale(), 2.5);
    assert_eq!(minimized.pixels, [0, 0]);
}

#[test]
fn popup_dpi_can_change_even_when_the_platform_size_writer_is_disabled() {
    let mut coordinates = SurfaceCoordinates::new([900, 480], 1.5, 1.25);
    assert_eq!(
        coordinates.change_dpi(8.0, PhysicalSize::new(900, 480), None),
        None
    );
    assert_eq!(coordinates.scale(), 10.0);
    assert_eq!(coordinates.pixels, [900, 480]);
}

#[test]
fn native_unorm_pass_matches_the_srgb_swapchain_pixel() {
    let instance = wgpu::Instance::default();
    let adapter = match pollster::block_on(instance.request_adapter(&Default::default())) {
        Ok(adapter) => adapter,
        Err(error) => {
            eprintln!("Native color readback requires a GPU adapter: {error}");
            return;
        }
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let golden = [43, 117, 201, 255];
    let size = PhysicalSize::new(4, 4);
    let screen = SurfaceCoordinates::new([size.width, size.height], 1.0, 1.0).surface();
    let mut list = DrawList::new();
    list.push_quad(
        Rect::new(0.0, 0.0, 4.0, 4.0),
        Color::from_srgb8(golden[0], golden[1], golden[2], golden[3]),
        Default::default(),
        1.0,
        fret_render::QuadPaint {
            border_color: Color::TRANSPARENT,
            corners: Default::default(),
            shadow_blur: 0.0,
            decoration: None,
        },
    );

    let [unorm, srgb] = [vec![Rgba8Unorm], vec![Rgba8Unorm, Rgba8UnormSrgb]].map(|formats| {
        let config = config_from_capabilities(
            &capabilities(formats),
            size,
            device.limits().max_texture_dimension_2d,
        )
        .unwrap();
        let mut pass_state = native_pass(&renderer, config.format);
        renderer
            .prepare(
                &mut pass_state,
                &queue,
                &list,
                PassTargetKey::new(config.format),
                screen,
            )
            .unwrap();
        read_pixel(&device, &queue, &renderer, &pass_state, &config)
    });
    for pixel in [unorm, srgb] {
        assert!(
            pixel
                .into_iter()
                .zip(golden)
                .all(|(actual, expected)| actual.abs_diff(expected) <= 1),
            "expected sRGB {golden:?}, read {pixel:?}"
        );
    }
    assert!(
        unorm
            .into_iter()
            .zip(srgb)
            .all(|(linear, encoded)| linear.abs_diff(encoded) <= 1),
        "shader sRGB {unorm:?}, hardware sRGB {srgb:?}"
    );
}

fn read_pixel(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &WgpuUiRenderer,
    pass_state: &fret_wgpu::UiPassState,
    config: &wgpu::SurfaceConfiguration,
) -> [u8; 4] {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Native surface color test"),
        size: wgpu::Extent3d {
            width: config.width,
            height: config.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: config.format,
        usage: config.usage | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Native surface test pixel"),
        size: 4,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        renderer
            .render_screen(
                pass_state,
                &mut fret_wgpu::UiRenderPass::new(&mut pass, [config.width, config.height]),
            )
            .unwrap();
    }
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            origin: wgpu::Origin3d { x: 2, y: 2, z: 0 },
            ..texture.as_image_copy()
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: Default::default(),
        },
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    let submission = queue.submit([encoder.finish()]);
    let (send, receive) = mpsc::sync_channel(1);
    readback.map_async(wgpu::MapMode::Read, .., move |result| {
        send.send(result).unwrap()
    });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(Duration::from_secs(10)),
        })
        .unwrap();
    receive
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
        .unwrap();
    let bytes = readback.get_mapped_range(..).unwrap();
    bytes[..4].try_into().unwrap()
}

#[test]
fn initial_window_visibility_respects_accesskit_and_macos_reveal_policy() {
    let config = super::HostConfig::new("Fret", 640, 480);
    let attrs = super::window_attributes(&config);
    assert!(!attrs.visible);
    assert_eq!(super::DEFER_WINDOW_REVEAL, !cfg!(target_os = "macos"));
}
