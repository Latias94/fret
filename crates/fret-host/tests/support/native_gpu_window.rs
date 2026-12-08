use std::sync::mpsc;
use std::time::Duration;

use fret_render::{Color, DrawList, Rect};
use fret_wgpu::{PassTargetKey, WgpuUiRenderer};
use wgpu::TextureFormat::{Bgra8Unorm, Bgra8UnormSrgb, Rgba8Unorm, Rgba8UnormSrgb};
use winit::dpi::PhysicalSize;

use super::{HostConfig, SurfaceCoordinates, WindowOptions, clamped_pixels, configured_pixels};

fn config_from_capabilities(
    caps: &wgpu::SurfaceCapabilities,
    size: PhysicalSize<u32>,
    limit: u32,
    options: WindowOptions,
) -> Option<wgpu::SurfaceConfiguration> {
    crate::surface::config_from_capabilities(
        caps,
        size.into(),
        limit,
        options.gpu(),
        &Default::default(),
    )
    .map(|(config, _)| config)
}

fn native_pass(renderer: &WgpuUiRenderer, format: wgpu::TextureFormat) -> fret_wgpu::UiPassState {
    crate::surface::native_pass(renderer, format, false, 1.0)
}

fn window_clear(color: Color, format: wgpu::TextureFormat) -> wgpu::Color {
    crate::surface::window_clear(color, format, false, 1.0)
}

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
    let options = WindowOptions::from(&HostConfig::default());
    let config = config_from_capabilities(&caps, size, 4096, options).unwrap();
    assert_eq!(config.format, Rgba8UnormSrgb);
    let caps = capabilities(vec![Bgra8Unorm, Rgba8Unorm]);
    assert_eq!(
        config_from_capabilities(&caps, size, 4096, options)
            .unwrap()
            .format,
        Bgra8Unorm
    );
    assert!(config_from_capabilities(&capabilities(vec![]), size, 4096, options).is_none());
}

#[test]
fn native_extents_clamp_each_axis_and_preserve_a_suspended_viewport() {
    let caps = capabilities(vec![Bgra8UnormSrgb]);
    let options = WindowOptions::from(&HostConfig::default());
    for (size, expected) in [
        (PhysicalSize::new(u32::MAX, 576), [4096, 576]),
        (PhysicalSize::new(960, 8192), [960, 4096]),
        (PhysicalSize::new(0, 8192), [0, 4096]),
    ] {
        let config = config_from_capabilities(&caps, size, 4096, options).unwrap();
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
            decoration: None,
        },
    );

    let [unorm, srgb] = [vec![Rgba8Unorm], vec![Rgba8Unorm, Rgba8UnormSrgb]].map(|formats| {
        let config = config_from_capabilities(
            &capabilities(formats),
            size,
            device.limits().max_texture_dimension_2d,
            WindowOptions::from(&HostConfig::default()),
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
        read_pixels(&device, &queue, &renderer, &pass_state, &config, [[2, 2]])[0]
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

#[test]
fn mapped_hud_draws_inside_the_same_letterbox_used_by_input() {
    use fret_core::layout::{LayoutPass, Length, RootSizing};
    use fret_core::paint::{PaintCache, extract_draw_list};
    use fret_core::text::TextLayoutCache;
    use fret_core::{NodeKind, NodeStyle, UiScalePolicy, UiScaleSnap, UiTree};

    let pixel = [233, 40, 20, 255];
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.background = Color::from_srgb8(pixel[0], pixel[1], pixel[2], pixel[3]);
            style.width = Length::Percent(100.0);
            style.height = Length::Px(240.0);
        }),
    );
    let instance = wgpu::Instance::default();
    let adapter = match pollster::block_on(instance.request_adapter(&Default::default())) {
        Ok(adapter) => adapter,
        Err(error) => {
            eprintln!("Mapped HUD readback requires a GPU adapter: {error}");
            return;
        }
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let caps = capabilities(vec![Rgba8UnormSrgb]);
    let mut paint = PaintCache::new();
    let mut text = TextLayoutCache::new();
    let mut draw = DrawList::new();
    for (height, reference, sample_rows) in [
        (600, 180.0, [74, 75, 524, 525]),
        (601, 180.0, [75, 76, 525, 526]),
        (600, 181.0, [73, 74, 525, 526]),
    ] {
        let mapping = UiScalePolicy::ContainAspect {
            reference: [320.0, reference],
        }
        .resolve(
            [800.0, height as f32],
            1.0,
            1.0,
            UiScaleSnap::Continuous,
            Default::default(),
        );
        tree.layout(
            LayoutPass::new(mapping.into())
                .for_root(root, RootSizing::Surface)
                .with_mapping(mapping),
        );
        let config = config_from_capabilities(
            &caps,
            PhysicalSize::new(800, height),
            device.limits().max_texture_dimension_2d,
            WindowOptions::from(&HostConfig::default()),
        )
        .unwrap();
        extract_draw_list(
            &tree,
            root,
            &mut text,
            &mut paint,
            mapping.scale(),
            &mut draw,
        );
        let mut state = native_pass(&renderer, config.format);
        renderer
            .prepare(
                &mut state,
                &queue,
                &draw,
                PassTargetKey::new(config.format),
                mapping.render_surface(),
            )
            .unwrap();
        let points = sample_rows.map(|y| [399, y]);
        let samples = read_pixels(&device, &queue, &renderer, &state, &config, points);
        for ([x, y], sample) in points.into_iter().zip(samples) {
            let center = [x as f32 + 0.5, y as f32 + 0.5];
            let expected = if mapping.hit_point(center).is_some() {
                pixel
            } else {
                [0, 0, 0, 255]
            };
            assert!(
                sample
                    .into_iter()
                    .zip(expected)
                    .all(|(a, b)| a.abs_diff(b) <= 1),
                "{center:?} in {mapping:?}: {sample:?}"
            );
        }
    }
}

fn read_pixels<const N: usize>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &WgpuUiRenderer,
    pass_state: &fret_wgpu::UiPassState,
    config: &wgpu::SurfaceConfiguration,
    points: [[u32; 2]; N],
) -> [[u8; 4]; N] {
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
        size: (4 * N) as u64,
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
    for (index, [x, y]) in points.into_iter().enumerate() {
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                origin: wgpu::Origin3d { x, y, z: 0 },
                ..texture.as_image_copy()
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: (4 * index) as u64,
                    ..Default::default()
                },
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
    }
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
    std::array::from_fn(|index| bytes[4 * index..4 * (index + 1)].try_into().unwrap())
}

#[test]
fn initial_window_visibility_respects_accesskit_and_platform_reveal_policy() {
    let config = super::HostConfig::new("Fret", 640, 480);
    let attrs = super::super::window_attributes(&config);
    assert!(!attrs.visible);
    assert_eq!(
        super::super::lifecycle::DEFER_WINDOW_REVEAL,
        !cfg!(any(target_os = "macos", target_os = "windows"))
    );
}

#[test]
fn desktop_config_reaches_the_native_window_attributes() {
    use winit::dpi::{LogicalSize, Size};
    use winit::window::Theme;

    let mut config = super::HostConfig::new("Workspace", 640, 480);
    assert_eq!(config.present_mode, wgpu::PresentMode::AutoVsync);
    assert!(config.resizable && config.decorations);
    assert!(!config.transparent && !config.visual_inspector);
    assert_eq!(config.theme, None);
    config.min_size = Some([320, 240]);
    config.max_size = Some([960, 720]);
    config.resizable = false;
    config.decorations = false;
    config.transparent = true;
    config.theme = Some(Theme::Dark);
    let attrs = super::super::window_attributes(&config);
    assert_eq!(attrs.title, "Workspace");
    assert_eq!(
        attrs.surface_size,
        Some(Size::Logical(LogicalSize::new(640.0, 480.0)))
    );
    assert_eq!(
        attrs.min_surface_size,
        Some(Size::Logical(LogicalSize::new(320.0, 240.0)))
    );
    assert_eq!(
        attrs.max_surface_size,
        Some(Size::Logical(LogicalSize::new(960.0, 720.0)))
    );
    assert!(!attrs.resizable && !attrs.decorations);
    assert!(attrs.transparent);
    assert_eq!(attrs.preferred_theme, Some(Theme::Dark));
}

#[test]
fn transparent_windows_select_alpha_and_an_adapter_supported_present_mode() {
    use wgpu::{CompositeAlphaMode as Alpha, PresentMode};

    let caps = wgpu::SurfaceCapabilities {
        alpha_modes: vec![Alpha::Opaque, Alpha::PreMultiplied],
        present_modes: vec![PresentMode::Fifo, PresentMode::Mailbox],
        ..capabilities(vec![Bgra8UnormSrgb])
    };
    let mut config = HostConfig {
        transparent: true,
        ..Default::default()
    };
    let size = PhysicalSize::new(640, 480);
    for (requested, expected) in [
        (PresentMode::AutoVsync, PresentMode::AutoVsync),
        (PresentMode::Mailbox, PresentMode::Mailbox),
        (PresentMode::Immediate, PresentMode::AutoVsync),
    ] {
        config.present_mode = requested;
        let actual = config_from_capabilities(&caps, size, 4096, (&config).into()).unwrap();
        assert_eq!(actual.present_mode, expected);
        assert_eq!(actual.alpha_mode, Alpha::PreMultiplied);
    }
    let color = Color::from_linear(0.25, 0.5, 1.0, 0.5);
    let linear = window_clear(color, Bgra8UnormSrgb);
    assert_eq!(
        [linear.r, linear.g, linear.b, linear.a],
        [0.125, 0.25, 0.5, 0.5]
    );
    let encoded = window_clear(color, Bgra8Unorm);
    assert!((encoded.r - 0.268_55).abs() < 0.000_01);
    assert_eq!(
        window_clear(Color::TRANSPARENT, Bgra8Unorm),
        wgpu::Color::TRANSPARENT
    );
}
