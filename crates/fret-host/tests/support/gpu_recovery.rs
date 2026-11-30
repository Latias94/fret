use std::{sync::mpsc, time::Duration};

use fret_core::{NodeKind, NodeStyle, UiTree};
use fret_data::DataStore;
use fret_render::{
    AlphaMode, Color, ColorTransfer, DrawCmd, DrawList, Rect, TextureId, UiSurface, UvRect,
};
use fret_wgpu::{ExternalTextureDesc, PassTargetKey};
use fret_widgets::Widgets;
use wgpu::util::{DeviceExt, TextureDataOrder};

use super::*;
use crate::session::{HostConfig, HostedSurface};

const TILE: TextureId = TextureId(19);
const INK: [u8; 4] = [37, 148, 205, 255];
const TIMEOUT: Duration = Duration::from_secs(5);

fn shared_device() -> Option<SharedGpuConfig> {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).ok()?;
    let required_features = adapter.features() & wgpu::Features::TIMESTAMP_QUERY;
    let required_limits = wgpu::Limits::default();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features,
        required_limits: required_limits.clone(),
        ..Default::default()
    }))
    .unwrap();
    Some(SharedGpuConfig {
        instance,
        adapter,
        device,
        queue,
        required_features,
        required_limits,
        errors: Arc::new(DeviceErrorState::default()),
    })
}

fn hosted(config: SharedGpuConfig) -> Result<HostSession, HostError> {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let primary = HostedSurface::new(tree, DataStore::new(), Widgets::default(), root);
    HostSession::with_gpu(HostConfig::default(), primary, config)
}

#[cfg(feature = "vello")]
#[test]
fn host_vello_eviction_removes_the_layer_and_its_texture_registration() {
    use crate::session::VectorFrame;
    use fret_wgpu::{VelloLayerId, VelloLayerRenderer, vello_layer::vello_gpu};

    let Some(config) = shared_device() else {
        return;
    };
    let mut host = hosted(config).unwrap();
    host.ensure_gpu(None, None).unwrap();
    let gpu = host.gpu.as_mut().unwrap();
    let layers = host
        .vectors
        .insert(VelloLayerRenderer::new(&gpu.device, &gpu.queue));
    let scene = vello_gpu::Scene::new(17, 15);
    let bindings = vello_gpu::TextureBindings::new();
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let screen = UiSurface::Offscreen {
        width: 17.0,
        height: 15.0,
        scale_factor: 1.0,
    };
    let mut prepass = layers.begin_prepass();
    let uv = VectorFrame::new(&mut prepass, &mut encoder, screen)
        .render(TILE, 1, &scene, &bindings, Default::default())
        .unwrap();
    assert!(uv.u1 < 1.0);
    let mut registry = gpu.renderer.texture_transaction();
    let staged = prepass
        .stage_registry(|id, desc| registry.stage(TextureId(id.0), desc))
        .unwrap();
    let submission = gpu.queue.submit([encoder.finish()]);
    staged.submitted(&submission);
    registry.submitted(&submission);
    assert_eq!(gpu.renderer.external_texture_count(), 1);
    assert!(layers.external_texture(VelloLayerId(TILE.0)).is_some());

    assert!(host.remove_vello_layer(TILE));
    assert!(!host.remove_vello_layer(TILE));
    assert!(
        host.vectors
            .as_ref()
            .unwrap()
            .external_texture(VelloLayerId(TILE.0))
            .is_none()
    );
    assert_eq!(
        host.gpu.as_ref().unwrap().renderer.external_texture_count(),
        0
    );
}

struct Engine {
    recovered: u32,
}

impl HostApp for Engine {
    fn on_gpu_recovered(&mut self, gpu: &mut SharedGpuContext) {
        assert_eq!(gpu.renderer.external_texture_count(), 0);
        self.recovered += 1;
        let source = gpu.device.create_texture_with_data(
            &gpu.queue,
            &wgpu::TextureDescriptor {
                label: Some("Replacement engine texture"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            TextureDataOrder::LayerMajor,
            &INK,
        );
        let desc = ExternalTextureDesc::from_texture(
            source,
            ColorTransfer::Srgb,
            AlphaMode::Straight,
            fret_wgpu::TextureSamplerDesc::default(),
        );
        gpu.renderer.register_external_texture(TILE, desc);
    }
}

fn present_pixel(gpu: &mut SharedGpuContext) -> [u8; 4] {
    let mut list = DrawList::new();
    list.push(DrawCmd::ExternalTexture {
        bounds: Rect::new(0.0, 0.0, 1.0, 1.0),
        texture: TILE,
        uv: UvRect::FULL,
        tint: Color::WHITE,
        corners: Default::default(),
    });
    let mut state = gpu.renderer.create_pass_state();
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let size = wgpu::Extent3d {
        width: 1,
        height: 1,
        depth_or_array_layers: 1,
    };
    let screen = UiSurface::ScreenOverlay {
        width: 1.0,
        height: 1.0,
        scale_factor: 1.0,
    };
    gpu.renderer
        .prepare(
            &mut state,
            &gpu.queue,
            &list,
            PassTargetKey::new(format, None, 1),
            screen,
        )
        .unwrap();
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Recovered UI readback"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 4,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut commands = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = commands.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        gpu.renderer
            .render_screen(&state, &mut pass, [size.width, size.height])
            .unwrap();
    }
    commands.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: Default::default(),
        },
        size,
    );
    let submission = gpu.queue.submit([commands.finish()]);
    let (tx, rx) = mpsc::channel();
    buffer.map_async(wgpu::MapMode::Read, .., move |result| {
        tx.send(result).unwrap();
    });
    gpu.device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(TIMEOUT),
        })
        .unwrap();
    rx.recv_timeout(TIMEOUT).unwrap().unwrap();
    buffer.get_mapped_range(..).unwrap()[..4]
        .try_into()
        .unwrap()
}

#[test]
fn shared_device_recovery_rebuilds_engine_textures_and_renders_pixels() {
    let Some(config) = shared_device() else {
        return;
    };
    let old = config.device.clone();
    let features = config.required_features;
    let limits = config.required_limits.clone();
    let errors = Arc::clone(&config.errors);
    let mut session = hosted(config).unwrap();
    session.ensure_gpu(None, None).unwrap();
    let initial = session.gpu.as_mut().unwrap();
    assert_eq!(initial.device, old);
    assert!(Arc::ptr_eq(&initial.errors, &errors));
    let mut app = Engine { recovered: 0 };
    app.on_gpu_recovered(initial);
    assert_eq!(present_pixel(initial), INK);
    app.recovered = 0;
    #[cfg(feature = "vello")]
    {
        use fret_wgpu::vello_layer::{
            VelloLayerId,
            vello_gpu::{Scene, TextureBindings},
        };
        let mut vectors = fret_wgpu::VelloLayerRenderer::new(&initial.device, &initial.queue);
        let mut commands = initial.device.create_command_encoder(&Default::default());
        let mut prepass = vectors.begin_prepass();
        assert!(
            prepass
                .render(
                    &mut commands,
                    VelloLayerId(3),
                    0,
                    &Scene::new(8, 8),
                    &TextureBindings::default(),
                    Default::default(),
                )
                .unwrap()
        );
        let index = initial.queue.submit([commands.finish()]);
        prepass.submitted(&index);
        assert!(vectors.external_texture(VelloLayerId(3)).is_some());
        session.vectors = Some(vectors);
    }

    errors.report_loss(wgpu::DeviceLostReason::Unknown, "simulated adapter reset");
    session.recover_gpu(&mut app).unwrap();
    assert_eq!(app.recovered, 1);
    let replacement = session.gpu.as_mut().unwrap();
    assert_ne!(replacement.device, old);
    assert!(replacement.device.features().contains(features));
    assert!(limits.check_limits(&replacement.device.limits()));
    assert!(replacement.errors.latest().is_none());
    assert_eq!(present_pixel(replacement), INK);
    #[cfg(feature = "vello")]
    assert!(
        session
            .vectors
            .as_ref()
            .unwrap()
            .external_texture(fret_wgpu::vello_layer::VelloLayerId(3))
            .is_none()
    );
    session.recover_gpu(&mut app).unwrap();
    assert_eq!(
        app.recovered, 1,
        "a stale loss cannot retire the replacement"
    );
}

#[test]
fn injected_device_keeps_its_callbacks_and_destruction_is_quiet() {
    let Some(config) = shared_device() else {
        return;
    };
    let errors = Arc::clone(&config.errors);
    let observer = Arc::clone(&errors);
    let device = config.device.clone();
    let (tx, rx) = mpsc::channel();
    device.set_device_lost_callback(move |reason, message| {
        observer.report_loss(reason, &message);
        let _ = tx.send(reason);
    });
    let mut session = hosted(config).unwrap();
    session.ensure_gpu(None, None).unwrap();
    device.destroy();
    let _ = device.poll(wgpu::PollType::Poll);
    assert_eq!(
        rx.recv_timeout(TIMEOUT).unwrap(),
        wgpu::DeviceLostReason::Destroyed
    );
    assert!(!errors.is_lost());
    assert!(errors.latest().is_none());
}

#[test]
fn shared_device_rejects_limits_the_current_device_did_not_enable() {
    let Some(mut config) = shared_device() else {
        return;
    };
    config.required_limits.max_texture_dimension_2d =
        config.device.limits().max_texture_dimension_2d + 1;
    assert!(
        matches!(hosted(config), Err(HostError::Gpu(message)) if message.contains("required features and limits"))
    );
}
