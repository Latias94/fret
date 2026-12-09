#![cfg(not(target_arch = "wasm32"))]

//! Public bridge coverage on headless wgpu, with a validation fallback.

use std::{
    future::Future,
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    thread,
    time::Duration,
};

use fret_bevy::{BevyViewport, FretBevyBridge};
use fret_core::{
    NodeKind, NodeStyle, UiTree,
    layout::{LayoutPass, Length, RootSizing, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_render::{Color, DrawList, Icon, IconPath, IconStyle, Rect};
use fret_wgpu::{PassTargetKey, RenderError, WgpuUiRenderer};
use wgpu::TextureFormat;

const SIZE: [u32; 2] = [64, 48];
const WORK_TIMEOUT: Duration = Duration::from_secs(30);

#[test]
fn records_fret_and_host_draws_in_sdr_and_hdr_msaa_passes() {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends.remove(wgpu::Backends::NOOP);
    let instance = wgpu::Instance::new(descriptor);
    let adapter = block_on(instance.request_adapter(&Default::default())).unwrap_or_else(|error| {
        assert!(
            std::env::var_os("FRET_BEVY_REQUIRE_GPU").is_none(),
            "a real headless wgpu adapter is required: {error}"
        );
        eprintln!("Headless GPU unavailable ({error}); running command validation on NOOP");
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::NOOP;
        descriptor.backend_options.noop = wgpu::NoopBackendOptions::enabled();
        block_on(wgpu::Instance::new(descriptor).request_adapter(&Default::default()))
            .expect("NOOP validation adapter")
    });
    let info = adapter.get_info();
    eprintln!("Headless adapter: {} ({:?})", info.name, info.backend);
    let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: WgpuUiRenderer::required_limits(),
        required_features: WgpuUiRenderer::required_features(),
        ..Default::default()
    }))
    .unwrap();
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut bridge = FretBevyBridge::new(&device, &queue, &adapter).unwrap();

    for (format, samples, depth_format) in [
        (TextureFormat::Rgba8UnormSrgb, 1, None),
        (
            TextureFormat::Rgba16Float,
            4,
            Some(TextureFormat::Depth32Float),
        ),
    ] {
        let color = attachment_view(&device, format, samples);
        let resolve = (samples > 1).then(|| attachment_view(&device, format, 1));
        let depth = depth_format.map(|format| attachment_view(&device, format, samples));
        let mut viewport = BevyViewport::new(SIZE, 2.0);
        viewport.content = Rect::new(8.0, 4.0, 48.0, 36.0);
        viewport.sdr_white_scale = 2.0;
        viewport.hdr_headroom = 4.0;
        let mut key = PassTargetKey::new(format);
        if let Some(format) = depth_format {
            key = key
                .with_depth_format(format)
                .with_depth_compare(wgpu::CompareFunction::GreaterEqual);
        }
        let target = bridge.view_target(&color, key, viewport).unwrap();
        assert_eq!(target.key().sample_count(), samples);
        assert_eq!(target.key().depth_format(), depth_format);
        assert_eq!(target.key().color_format(), format);
        assert_eq!(target.attachment_size(), SIZE);
        assert_eq!(target.mapping().logical_size(), [24.0, 18.0]);
        assert_eq!(target.mapping().hit_point([12.0, 14.0]), Some([2.0, 5.0]));
        assert!(matches!(
            bridge.view_target(&color, key, BevyViewport::new([0, SIZE[1]], 2.0)),
            Err(RenderError::InvalidAttachmentExtent)
        ));
        assert!(matches!(
            bridge.view_target(&color, key, BevyViewport::new([SIZE[0] + 1, SIZE[1]], 2.0)),
            Err(RenderError::InvalidAttachmentExtent)
        ));

        let mapping = target.mapping();
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.background = Color::WHITE;
            }),
        );
        let icon = Icon::new([IconPath::new("M3 21L12 3L21 21Z", IconStyle::Fill)]);
        tree.spawn_child(
            root,
            NodeKind::Icon(icon),
            NodeStyle::default().with(|style| {
                style.width = Length::Px(8.0);
                style.height = Length::Px(8.0);
                style.text_color = Color::from_linear(0.0, 0.0, 0.0, 1.0);
            }),
        )
        .unwrap();
        tree.layout(
            LayoutPass::new(ViewportMetrics::from(mapping))
                .for_root(root, RootSizing::Surface)
                .with_mapping(mapping),
        );
        let mut fonts = TextLayoutCache::default();
        let mut draws = DrawList::new();
        extract_draw_list(
            &tree,
            root,
            &mut fonts,
            &mut PaintCache::default(),
            mapping.scale(),
            &mut draws,
        );

        let mut state = bridge.create_pass_state();
        let host_pipeline = host_pipeline(&device, target.key());
        for (frame, white_scale) in [2.0, 3.0].into_iter().enumerate() {
            viewport.sdr_white_scale = white_scale;
            let target = bridge.view_target(&color, key, viewport).unwrap();
            let stats = bridge.prepare(&mut state, &draws, target, &fonts).unwrap();
            assert!(stats.draw_calls > 0);
            if frame == 0 {
                assert!(stats.instance_upload_bytes > 0);
                assert!(stats.atlas_upload_bytes > 0);
            } else {
                assert_eq!(stats.instance_upload_bytes, 0);
                assert_eq!(stats.atlas_upload_bytes, 0);
            }

            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &color,
                        resolve_target: resolve.as_ref(),
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: depth.as_ref().map(|view| {
                        wgpu::RenderPassDepthStencilAttachment {
                            view,
                            depth_ops: Some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(0.0),
                                store: wgpu::StoreOp::Store,
                            }),
                            stencil_ops: None,
                        }
                    }),
                    ..Default::default()
                });
                pass.set_pipeline(&host_pipeline);
                pass.draw(0..3, 0..1);
                bridge
                    .record(&state, &mut target.wrap_pass(&mut pass))
                    .unwrap();
                pass.set_pipeline(&host_pipeline);
                pass.draw(0..3, 0..1);
            }
            let submission = queue.submit([encoder.finish()]);
            device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: Some(WORK_TIMEOUT),
                })
                .unwrap();
        }
        eprintln!("Submitted {format:?} at {samples}x with depth format {depth_format:?}");
    }
    let error = block_on(validation.pop());
    assert!(
        error.is_none(),
        "unexpected wgpu validation error: {error:?}"
    );
}

fn attachment_view(
    device: &wgpu::Device,
    format: TextureFormat,
    samples: u32,
) -> wgpu::TextureView {
    let [width, height] = SIZE;
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("Host attachment"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default())
}

fn host_pipeline(device: &wgpu::Device, key: PassTargetKey) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("Host triangle"),
        source: wgpu::ShaderSource::Wgsl(
            r#"
            @vertex fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
                let points = array(vec2f(-1.0, -1.0), vec2f(0.0, -1.0), vec2f(-1.0, 0.0));
                return vec4f(points[i], 0.5, 1.0);
            }
            @fragment fn fragment() -> @location(0) vec4f {
                return vec4f(0.0, 0.0, 1.0, 1.0);
            }
        "#
            .into(),
        ),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("Host triangle"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vertex"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fragment"),
            compilation_options: Default::default(),
            targets: &[Some(key.color_format().into())],
        }),
        primitive: Default::default(),
        depth_stencil: key.depth_stencil(),
        multisample: wgpu::MultisampleState {
            count: key.sample_count(),
            ..Default::default()
        },
        multiview_mask: None,
        cache: None,
    })
}

fn block_on<F: Future>(future: F) -> F::Output {
    struct ThreadWake(thread::Thread);
    impl Wake for ThreadWake {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    let waker = Waker::from(Arc::new(ThreadWake(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(result) => return result,
            Poll::Pending => thread::park(),
        }
    }
}
