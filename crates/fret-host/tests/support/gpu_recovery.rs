use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::surface::{GPU_RECOVERY_ATTEMPTS, GPU_RETRY_DELAY, GPU_STABLE_PERIOD, GpuError};

use fret_base::BaseRuntime;
use fret_core::{NodeKind, NodeStyle, UiTree};
use fret_data::DataStore;
use fret_render::{Color, DrawList, Rect, TextureId, UiSurface, UvRect};
use fret_wgpu::{PassTargetKey, TextureSamplerDesc, upload_srgb_sprite};

use super::*;
use crate::session::{HostConfig, HostedSurface, driver::Driver};

const TILE: TextureId = TextureId(19);
const INK: [u8; 4] = [188, 0, 0, 255];
const STRAIGHT_SPRITE: [u8; 8] = [255, 0, 0, 255, 0, 255, 0, 0];
const TIMEOUT: Duration = Duration::from_secs(5);

fn shared_device() -> Option<SharedGpuConfig> {
    shared_device_with_limits(wgpu::Limits::default())
}

fn shared_device_with_limits(required_limits: wgpu::Limits) -> Option<SharedGpuConfig> {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).ok()?;
    let required_features = adapter.features() & wgpu::Features::TIMESTAMP_QUERY;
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

fn primary_surface() -> HostedSurface {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    HostedSurface::new(tree, DataStore::new(), BaseRuntime::default(), root)
}

fn hosted(config: SharedGpuConfig) -> Result<HostSession, HostError> {
    HostSession::with_gpu(HostConfig::default(), primary_surface(), config)
}

fn driver<A: HostApp>(session: HostSession, app: A) -> Driver<A> {
    Driver {
        session,
        app,
        check_popup_lifetimes: false,
        gpu_recovery: GpuRecovery::default(),
    }
}

fn schedule_loss(driver: &mut Driver<impl HostApp>) -> Instant {
    let now = Instant::now();
    driver.recover_gpu(now).unwrap();
    let retry = driver.gpu_recovery.deadline().unwrap();
    assert_eq!(retry, now + GPU_RETRY_DELAY);
    driver.recover_gpu(now).unwrap();
    assert_eq!(driver.gpu_recovery.deadline(), Some(retry));
    retry
}

#[test]
fn consecutive_losses_back_off_even_when_every_replacement_succeeds() {
    let mut recovery = GpuRecovery::default();
    let mut now = Instant::now();
    for delay in [250, 500, 1_000, 2_000].map(Duration::from_millis) {
        let lost = Arc::new(DeviceErrorState::default());
        recovery.begin(Arc::clone(&lost), now, "loss").unwrap();
        let due = now + delay;
        assert_eq!(recovery.deadline(), Some(due));
        assert!(recovery.take_due(due - Duration::from_millis(1)).is_none());
        assert!(Arc::ptr_eq(&recovery.take_due(due).unwrap(), &lost));
        assert!(recovery.take_due(due).is_none());
        recovery.recovered(due);
        now = due + Duration::from_millis(1);
    }
    let lost = Arc::new(DeviceErrorState::default());
    assert!(
        matches!(recovery.begin(lost, now, "fifth loss"), Err(GpuError(error)) if error.contains("exhausted after 4 attempts") && error.contains("fifth loss"))
    );
    assert!(recovery.deadline().is_none());
}

#[test]
fn a_stable_replacement_restores_the_initial_cooldown() {
    let mut recovery = GpuRecovery::default();
    let lost = Arc::new(DeviceErrorState::default());
    let now = Instant::now();
    recovery
        .begin(Arc::clone(&lost), now, "first loss")
        .unwrap();
    let recovered = now + GPU_RETRY_DELAY;
    assert!(recovery.take_due(recovered).is_some());
    recovery.recovered(recovered);

    let later = recovered + GPU_STABLE_PERIOD;
    recovery.begin(lost, later, "new loss").unwrap();
    assert_eq!(recovery.deadline(), Some(later + GPU_RETRY_DELAY));
}

#[test]
fn poisoned_error_state_still_records_device_loss() {
    let errors = Arc::new(DeviceErrorState::default());
    let poison = Arc::clone(&errors);
    assert!(
        std::thread::spawn(move || {
            let _status = poison.status.lock().unwrap();
            panic!("poison the device status lock");
        })
        .join()
        .is_err()
    );
    errors.report_error("validation failure");
    assert_eq!(errors.latest().as_deref(), Some("validation failure"));
    errors.report_loss(wgpu::DeviceLostReason::Unknown, "lost after poisoning");
    assert!(errors.is_lost());
    assert!(errors.latest().unwrap().ends_with("lost after poisoning"));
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
    host.ensure_gpu(None).unwrap();
    let gpu = host.rendering.gpu.as_mut().unwrap();
    let layers = host
        .rendering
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
    registry.submitted(&submission).unwrap();
    staged.submitted(&submission);
    assert_eq!(gpu.renderer.external_texture_count(), 1);
    assert!(layers.external_texture(VelloLayerId(TILE.0)).is_some());

    assert!(host.remove_vello_layer(TILE));
    assert!(!host.remove_vello_layer(TILE));
    assert!(
        host.rendering
            .vectors
            .as_ref()
            .unwrap()
            .external_texture(VelloLayerId(TILE.0))
            .is_none()
    );
    assert_eq!(
        host.rendering
            .gpu
            .as_ref()
            .unwrap()
            .renderer
            .external_texture_count(),
        0
    );
}

#[derive(Default)]
struct Engine {
    expected_loss: Option<Arc<DeviceErrorState>>,
    replacement: Option<SharedGpuConfig>,
    purged: u32,
    requested: u32,
    recovered: u32,
}

impl HostApp for Engine {
    fn purge_gpu_resources(&mut self) {
        self.purged += 1;
    }

    fn recover_shared_gpu(&mut self, lost: &DeviceErrorState) -> Option<SharedGpuConfig> {
        assert!(lost.is_lost());
        if let Some(expected) = &self.expected_loss {
            assert!(std::ptr::eq(lost, expected.as_ref()));
        }
        self.requested += 1;
        self.replacement.take()
    }

    fn on_gpu_recovered(&mut self, gpu: &mut SharedGpuContext) {
        assert_eq!(gpu.renderer.external_texture_count(), 0);
        self.recovered += 1;
        let desc = upload_srgb_sprite(
            &gpu.device,
            &gpu.queue,
            Some("Restored sprite"),
            [2, 1],
            &[&STRAIGHT_SPRITE],
            TextureSamplerDesc::LINEAR,
        )
        .unwrap();
        gpu.renderer.register_external_texture(TILE, desc).unwrap();
    }
}

fn present_pixel(gpu: &mut SharedGpuContext) -> [u8; 4] {
    let mut list = DrawList::new();
    list.push_sprite(
        Rect::new(0.0, 0.0, 1.0, 1.0),
        TILE,
        UvRect::FULL,
        Color::WHITE,
        Default::default(),
    );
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
            PassTargetKey::new(format),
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
            .render_screen(
                &state,
                &mut fret_wgpu::UiRenderPass::new(&mut pass, [size.width, size.height]),
            )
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
fn shared_device_recovery_rebuilds_premultiplied_sprites_and_renders_pixels() {
    let (Some(config), Some(replacement)) = (shared_device(), shared_device()) else {
        return;
    };
    let old = config.device.clone();
    let errors = Arc::clone(&config.errors);
    let instance = replacement.instance.clone();
    let device = replacement.device.clone();
    let queue = replacement.queue.clone();
    let replacement_errors = Arc::clone(&replacement.errors);
    let mut session = hosted(config).unwrap();
    session.ensure_gpu(None).unwrap();
    let initial = session.rendering.gpu.as_mut().unwrap();
    assert_eq!(initial.device, old);
    assert!(Arc::ptr_eq(&initial.errors, &errors));
    let mut app = Engine {
        expected_loss: Some(Arc::clone(&errors)),
        replacement: Some(replacement),
        ..Engine::default()
    };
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
        session.rendering.vectors = Some(vectors);
    }

    errors.report_loss(wgpu::DeviceLostReason::Unknown, "simulated adapter reset");
    let mut driver = driver(session, app);
    let retry = schedule_loss(&mut driver);
    assert_eq!(driver.app.purged, 1);
    assert_eq!(driver.app.requested, 0);
    driver.recover_gpu(retry).unwrap();
    assert_eq!(driver.app.requested, 1);
    assert_eq!(driver.app.recovered, 1);
    assert_eq!(driver.session.rendering.instance.as_ref(), Some(&instance));
    let replacement = driver.session.rendering.gpu.as_mut().unwrap();
    assert_eq!(replacement.device, device);
    assert_eq!(replacement.queue, queue);
    assert!(Arc::ptr_eq(&replacement.errors, &replacement_errors));
    assert_eq!(present_pixel(replacement), INK);
    println!("Recovery sprite readback {INK:?} on both devices");
    #[cfg(feature = "vello")]
    assert!(
        driver
            .session
            .rendering
            .vectors
            .as_ref()
            .unwrap()
            .external_texture(fret_wgpu::VelloLayerId(3))
            .is_none()
    );
    errors.report_loss(wgpu::DeviceLostReason::Unknown, "duplicate adapter reset");
    driver.recover_gpu(Instant::now()).unwrap();
    assert_eq!(driver.app.purged, 1);
    assert_eq!(driver.app.recovered, 1);
    assert!(driver.gpu_recovery.deadline().is_none());
}

#[test]
fn already_lost_shared_startup_waits_for_the_engines_replacement() {
    let (Some(config), Some(replacement)) = (shared_device(), shared_device()) else {
        return;
    };
    let errors = Arc::clone(&config.errors);
    errors.report_loss(
        wgpu::DeviceLostReason::Unknown,
        "lost before opening a window",
    );
    let mut session = hosted(config).unwrap();
    session.ensure_gpu(None).unwrap();
    assert!(session.rendering.gpu.is_none());
    assert!(Arc::ptr_eq(session.lost_gpu().unwrap(), &errors));
    let app = Engine {
        expected_loss: Some(errors),
        ..Engine::default()
    };
    let mut driver = driver(session, app);

    let first_try = schedule_loss(&mut driver);
    driver.recover_gpu(first_try).unwrap();
    assert_eq!(driver.app.requested, 1);
    assert_eq!(driver.app.recovered, 0);
    assert!(driver.session.rendering.instance.is_none());
    driver.session.ensure_gpu(None).unwrap();
    assert!(driver.session.rendering.gpu.is_none());

    let device = replacement.device.clone();
    driver.app.replacement = Some(replacement);
    let next_try = driver.gpu_recovery.deadline().unwrap();
    driver.recover_gpu(next_try).unwrap();
    assert_eq!(driver.app.purged, 1);
    assert_eq!(driver.app.requested, 2);
    assert_eq!(driver.app.recovered, 1);
    let gpu = driver.session.rendering.gpu.as_mut().unwrap();
    assert_eq!(gpu.device, device);
    assert_eq!(present_pixel(gpu), INK);
}

#[test]
fn shared_recovery_rejects_reported_loss_and_weaker_device_limits() {
    let (Some(config), Some(weaker)) = (
        shared_device(),
        shared_device_with_limits(wgpu::Limits::downlevel_defaults()),
    ) else {
        return;
    };
    let lost = Arc::clone(&config.errors);
    lost.report_loss(wgpu::DeviceLostReason::Unknown, "already lost");
    let mut app = Engine {
        replacement: Some(weaker),
        ..Engine::default()
    };
    let mut session = hosted(config).unwrap();
    assert!(matches!(
        session.recover_gpu(&mut app, &lost),
        Err(HostError::Gpu(error)) if error.contains("required features and limits")
    ));
    assert!(session.rendering.gpu.is_none());

    let Some(replacement) = shared_device() else {
        return;
    };
    replacement
        .errors
        .report_loss(wgpu::DeviceLostReason::Unknown, "lost candidate");
    app.replacement = Some(replacement);
    assert!(matches!(
        session.recover_gpu(&mut app, &lost),
        Err(HostError::Gpu(error)) if error.contains("already lost")
    ));
    assert!(session.rendering.gpu.is_none());
    assert_eq!(app.recovered, 0);
}

#[test]
fn shared_recovery_exhausts_the_retry_budget_without_adopting_a_private_gpu() {
    struct NoReplacement;
    impl HostApp for NoReplacement {
        fn on_gpu_recovered(&mut self, _: &mut SharedGpuContext) {
            panic!("the host installed a GPU the engine did not supply");
        }
    }

    let Some(config) = shared_device() else {
        return;
    };
    config
        .errors
        .report_loss(wgpu::DeviceLostReason::Unknown, "lost shared GPU");
    let mut driver = driver(hosted(config).unwrap(), NoReplacement);
    let first = schedule_loss(&mut driver);
    driver.recover_gpu(first).unwrap();
    for _ in 1..GPU_RECOVERY_ATTEMPTS - 1 {
        let at = driver.gpu_recovery.deadline().unwrap();
        driver.recover_gpu(at).unwrap();
        assert!(driver.session.rendering.gpu.is_none());
    }
    let at = driver.gpu_recovery.deadline().unwrap();
    assert!(
        matches!(driver.recover_gpu(at), Err(HostError::Gpu(error)) if error.contains("recovery exhausted") && error.contains("unavailable"))
    );
    assert!(driver.session.rendering.gpu.is_none());
    assert!(driver.gpu_recovery.deadline().is_none());
}

#[test]
fn loss_during_app_rebuild_cools_down_before_retrying_the_engine() {
    struct ImmediateLoss(Engine);
    impl HostApp for ImmediateLoss {
        fn recover_shared_gpu(&mut self, lost: &DeviceErrorState) -> Option<SharedGpuConfig> {
            self.0.recover_shared_gpu(lost)
        }

        fn on_gpu_recovered(&mut self, gpu: &mut SharedGpuContext) {
            self.0.recovered += 1;
            gpu.errors
                .report_loss(wgpu::DeviceLostReason::Unknown, "lost in rebuild");
        }
    }
    let (Some(config), Some(replacement)) = (shared_device(), shared_device()) else {
        return;
    };
    config
        .errors
        .report_loss(wgpu::DeviceLostReason::Unknown, "initial loss");
    let app = ImmediateLoss(Engine {
        replacement: Some(replacement),
        ..Engine::default()
    });
    let mut driver = driver(hosted(config).unwrap(), app);
    let retry = schedule_loss(&mut driver);
    driver.recover_gpu(retry).unwrap();
    assert_eq!(driver.app.0.recovered, 1);
    assert!(driver.session.rendering.gpu.is_none());
    let next = driver.gpu_recovery.deadline().unwrap();
    driver.recover_gpu(next - Duration::from_millis(1)).unwrap();
    assert_eq!(driver.app.0.requested, 1);
    driver.recover_gpu(next).unwrap();
    assert_eq!(driver.app.0.requested, 2);
    assert_eq!(driver.app.0.recovered, 1);
}

#[test]
fn host_owned_recovery_rebuilds_the_instance_and_device() {
    let mut session = HostSession::new(HostConfig::default(), primary_surface());
    if let Err(error) = session.ensure_gpu(None) {
        eprintln!("Host GPU recovery requires a GPU adapter: {error}");
        return;
    }
    let instance = session.rendering.instance.clone();
    let gpu = session.rendering.gpu.as_ref().unwrap();
    let device = gpu.device.clone();
    let errors = Arc::clone(&gpu.errors);
    errors.report_loss(wgpu::DeviceLostReason::Unknown, "lost host GPU");
    let mut driver = driver(session, Engine::default());
    let retry = schedule_loss(&mut driver);
    driver.recover_gpu(retry).unwrap();

    assert_ne!(driver.session.rendering.instance, instance);
    assert_eq!(driver.app.requested, 0);
    assert_eq!(driver.app.recovered, 1);
    // WGPU resource IDs can compare equal across different instances.
    device.destroy();
    let gpu = driver.session.rendering.gpu.as_mut().unwrap();
    assert!(!Arc::ptr_eq(&gpu.errors, &errors));
    assert_eq!(present_pixel(gpu), INK);
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[test]
#[ignore = "requires a native window system and a GPU adapter"]
fn live_windows_recreate_surfaces_and_can_open_during_device_loss() {
    use winit::application::ApplicationHandler;
    use winit::event_loop::{ActiveEventLoop, EventLoop, run_on_demand::EventLoopExtRunOnDemand};
    #[cfg(target_os = "windows")]
    use winit::platform::windows::EventLoopBuilderExtWindows;
    #[cfg(target_os = "linux")]
    use winit::platform::x11::EventLoopBuilderExtX11;

    use crate::HostWindowId;
    use crate::session::window::{WindowOptions, window_attributes};

    use crate::session::HostEventProxy;

    struct Smoke(Option<HostEventProxy>);
    impl ApplicationHandler for Smoke {
        fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
            let mut session = HostSession::new(HostConfig::default(), primary_surface());
            session.proxy = self.0.take();
            let attributes = window_attributes(&session.config);
            let options = WindowOptions::from(&session.config);
            let ids = [HostWindowId::PRIMARY, HostWindowId(2)];
            let before = ids.map(|id| {
                session
                    .open(event_loop, id, attributes.clone(), options)
                    .unwrap();
                session.windows[&id].window.id()
            });
            let old_instance = session.rendering.instance.clone();
            let old_device = session.rendering.gpu.as_ref().unwrap().device.clone();
            session.rendering.gpu.as_ref().unwrap().errors.report_loss(
                wgpu::DeviceLostReason::Unknown,
                "test reset with live windows",
            );

            let waiting = HostWindowId(3);
            session
                .open(event_loop, waiting, attributes, options)
                .unwrap();
            let original = session.windows[&waiting].window.id();
            assert!(session.windows[&waiting].gpu.is_none());

            let mut driver = driver(session, Engine::default());
            let retry = schedule_loss(&mut driver);
            driver.recover_gpu(retry).unwrap();
            assert_eq!(driver.app.recovered, 1);
            assert_ne!(driver.session.rendering.instance, old_instance);
            old_device.destroy();
            let recovered = driver.session.rendering.gpu.as_ref().unwrap();
            recovered.device.poll(wgpu::PollType::Poll).unwrap();
            assert!(recovered.errors.latest().is_none());
            for (id, native) in ids.into_iter().zip(before) {
                let window = &driver.session.windows[&id];
                assert_eq!(window.window.id(), native);
                let graphics = window.gpu.as_ref().unwrap();
                assert!(
                    !graphics
                        .surface
                        .get_capabilities(recovered.adapter())
                        .formats
                        .is_empty()
                );
                assert_eq!(
                    graphics.surface.get_configuration().as_ref(),
                    Some(&graphics.config)
                );
            }
            let opened_while_lost = &driver.session.windows[&waiting];
            assert_eq!(opened_while_lost.window.id(), original);
            assert!(
                opened_while_lost
                    .gpu
                    .as_ref()
                    .unwrap()
                    .surface
                    .get_configuration()
                    .is_some()
            );
            assert_eq!(
                present_pixel(driver.session.rendering.gpu.as_mut().unwrap()),
                INK
            );
            event_loop.exit();
        }

        fn window_event(
            &mut self,
            _: &dyn ActiveEventLoop,
            _: winit::window::WindowId,
            _: winit::event::WindowEvent,
        ) {
        }
    }

    let mut builder = EventLoop::builder();
    builder.with_any_thread(true);
    let mut events = builder.build().unwrap();
    let (proxy, _receiver) = HostEventProxy::channel(events.create_proxy());
    let mut smoke = Smoke(Some(proxy));
    events.run_app_on_demand(&mut smoke).unwrap();
    assert!(smoke.0.is_none());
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
    session.ensure_gpu(None).unwrap();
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
