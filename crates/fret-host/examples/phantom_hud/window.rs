use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use accesskit_xplat::{Adapter, EventHandler, WindowEvent as AccessEvent};
use fret_a11y::{Accessibility, GraftTarget};
use fret_core::{InputEvent, InputResponse, PointerButton, PointerId, input::PointerPhase};
use fret_host::session::{NativeKey, SurfaceCoordinates};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ButtonSource, Modifiers, MouseButton, PointerKind, PointerSource, WindowEvent},
    event_loop::run_on_demand::EventLoopExtRunOnDemand,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    raw_window_handle::HasWindowHandle,
    window::{Window, WindowAttributes, WindowId},
};

use super::{
    gpu::Gpu,
    hud::{Hud, Result, SIZE},
};

pub fn capture_reel(dir: &std::path::Path) -> Result<()> {
    use std::fmt::Write as _;

    use fret_core::{KeyCode, KeyStroke, Modifiers as CoreModifiers, SeatId, input::GamepadAxis};
    use fret_render::UiSurface;

    std::fs::create_dir_all(dir)?;
    let mut hud = Hud::new()?;
    let surface = UiSurface::ScreenOverlay {
        width: SIZE[0] as f32,
        height: SIZE[1] as f32,
        scale_factor: 1.0,
    };
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let mut gpu = Gpu::new(&adapter, format, &hud)?;

    let extent = wgpu::Extent3d {
        width: SIZE[0],
        height: SIZE[1],
        depth_or_array_layers: 1,
    };
    let target = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Phantom reel target"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let stride = (SIZE[0] * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
        * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let staging = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Phantom reel readback"),
        size: u64::from(stride) * u64::from(SIZE[1]),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut delays = String::new();
    let mut index = 0usize;
    let mut snap = |hud: &mut Hud, gpu: &mut Gpu, dt_ms: u64, delay_ms: u32| -> Result<()> {
        hud.advance(surface, Duration::from_millis(dt_ms))?;
        gpu.draw(hud, &view, surface)?;
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            extent,
        );
        let submission = gpu.queue.submit([encoder.finish()]);
        let (tx, rx) = mpsc::channel();
        staging.map_async(wgpu::MapMode::Read, .., move |res| {
            let _ = tx.send(res);
        });
        gpu.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(Duration::from_secs(10)),
            })
            .map_err(|e| format!("GPU poll failed: {e:?}"))?;
        rx.recv()??;
        let rgba: Vec<u8> = {
            let mapped = staging.get_mapped_range(..)?;
            mapped
                .chunks_exact(stride as usize)
                .flat_map(|row| row[..SIZE[0] as usize * 4].iter().copied())
                .collect()
        };
        staging.unmap();
        let name = format!("f{index:03}.png");
        let file = std::fs::File::create(dir.join(&name))?;
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), SIZE[0], SIZE[1]);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()?.write_image_data(&rgba)?;
        let _ = writeln!(delays, "{name} {delay_ms}");
        index += 1;
        Ok(())
    };

    // 1. Live Reverse-Z 3D arena orbit + radial cooldown filling to Ready
    for _ in 0..10 {
        snap(&mut hud, &mut gpu, 95, 75)?;
    }

    // 2. Press R -> Dialogue box with wave-effect typewriter reveal
    let _ = hud.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Character("r".into()), CoreModifiers::default()),
        repeat: false,
    })?;
    for step in 0..12 {
        snap(&mut hud, &mut gpu, 140, if step == 11 { 180 } else { 75 })?;
    }
    let _ = hud.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Character("r".into()), CoreModifiers::default()),
        repeat: false,
    })?;

    // 3. Focus HoldButton and hold 750ms in <=50ms steps -> triggers frosted BackdropBlur + DstIn alpha cut-in!
    if let Some(trigger) = hud.node("ult-trigger") {
        let _ = hud.tree.set_focus_in(hud.root(), trigger);
    }
    let _ = hud.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::GamepadSouth, CoreModifiers::default()),
        repeat: false,
    })?;
    for step in 0..16 {
        if step % 2 == 1 {
            snap(&mut hud, &mut gpu, 50, 70)?;
        } else {
            hud.advance(surface, Duration::from_millis(50))?;
        }
    }
    let _ = hud.dispatch(InputEvent::KeyUp {
        stroke: KeyStroke::logical(KeyCode::GamepadSouth, CoreModifiers::default()),
    })?;
    // Capture frosted BackdropBlur cut-in over live orbiting 3D arena
    for step in 0..10 {
        snap(&mut hud, &mut gpu, 95, if step == 4 { 240 } else { 85 })?;
    }
    // Let cut-in finish
    hud.advance(surface, Duration::from_millis(800))?;

    // 4. Open RadialMenu via Gamepad Right Stick and sweep sectors
    for &(sx, sy) in &[
        (0.0_f32, -0.9_f32),
        (0.9, 0.0),
        (0.0, 0.9),
        (-0.9, 0.0),
        (0.7, -0.7),
    ] {
        let _ = hud.dispatch(InputEvent::GamepadAxis {
            seat: SeatId::PRIMARY,
            axis: GamepadAxis::RightStickX,
            value: sx,
        })?;
        let _ = hud.dispatch(InputEvent::GamepadAxis {
            seat: SeatId::PRIMARY,
            axis: GamepadAxis::RightStickY,
            value: sy,
        })?;
        snap(&mut hud, &mut gpu, 95, 110)?;
        snap(&mut hud, &mut gpu, 95, 110)?;
    }
    let _ = hud.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Enter, CoreModifiers::default()),
        repeat: false,
    })?;
    for _ in 0..4 {
        snap(&mut hud, &mut gpu, 95, 95)?;
    }

    std::fs::write(dir.join("delays.txt"), delays)?;
    println!(
        "Captured {index} phantom_hud reel frames to {}",
        dir.display()
    );
    Ok(())
}

pub fn run() -> Result<()> {
    let mut event_loop = EventLoop::new()?;
    let (sender, events) = mpsc::channel();
    let mut app = App {
        access: Arc::new(AccessHandler {
            sender,
            proxy: event_loop.create_proxy(),
        }),
        events,
        window: None,
        error: None,
    };
    event_loop.run_app_on_demand(&mut app)?;
    app.error.map_or(Ok(()), Err)
}

struct App {
    access: Arc<AccessHandler>,
    events: mpsc::Receiver<AccessEvent>,
    window: Option<ArenaWindow>,
    error: Option<Box<dyn std::error::Error>>,
}

struct AccessHandler {
    sender: mpsc::Sender<AccessEvent>,
    proxy: EventLoopProxy,
}

impl EventHandler for AccessHandler {
    fn handle_accesskit_event(&self, event: AccessEvent) {
        if self.sender.send(event).is_ok() {
            self.proxy.wake_up();
        }
    }
}

impl App {
    fn stop(&mut self, event_loop: &dyn ActiveEventLoop, error: Box<dyn std::error::Error>) {
        self.error = Some(error);
        event_loop.exit();
    }

    fn accessibility_event(&mut self, event_loop: &dyn ActiveEventLoop, event: AccessEvent) {
        let Some(window) = self.window.as_mut() else {
            return;
        };
        let result = match event {
            AccessEvent::InitialTreeRequested => {
                window.a11y.set_active(true);
                Ok(())
            }
            AccessEvent::AccessibilityDeactivated => {
                window.a11y.set_active(false);
                Ok(())
            }
            AccessEvent::ActionRequested(request) => {
                window.hud.accessibility_action(&window.a11y, request)
            }
        };
        if let Err(error) = result.and_then(|()| window.redraw()) {
            self.stop(event_loop, error);
        }
    }
}

impl ApplicationHandler for App {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.window.is_none() {
            match ArenaWindow::new(event_loop, self.access.clone()) {
                Ok(window) => self.window = Some(window),
                Err(error) => self.stop(event_loop, error),
            }
        }
    }

    fn window_event(&mut self, event_loop: &dyn ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(window) = self.window.as_mut().filter(|w| w.window.id() == id) else {
            return;
        };
        if let WindowEvent::Focused(focused) = &event {
            window.adapter.set_focus(*focused);
        }
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            event => {
                if let Err(error) = window.event(event) {
                    self.stop(event_loop, error);
                }
            }
        }
    }

    fn proxy_wake_up(&mut self, event_loop: &dyn ActiveEventLoop) {
        while let Ok(event) = self.events.try_recv() {
            self.accessibility_event(event_loop, event);
        }
    }

    fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        let Some(window) = &mut self.window else {
            return;
        };
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if let Err(error) = window.poll_gamepad() {
            self.stop(event_loop, error);
            return;
        }
        window.window.request_redraw();
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(16),
        ));
    }
}

struct ArenaWindow {
    adapter: Adapter,
    window: Arc<dyn Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    gpu: Gpu,
    hud: Hud,
    a11y: Accessibility,
    clock: Instant,
    cursor: Option<[f32; 2]>,
    modifiers: Modifiers,
    trace_cues: bool,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    gamepads: Option<gilrs::Gilrs>,
}

impl ArenaWindow {
    fn new(event_loop: &dyn ActiveEventLoop, access: Arc<AccessHandler>) -> Result<Self> {
        let window: Arc<dyn Window> = Arc::from(
            event_loop.create_window(
                WindowAttributes::default()
                    .with_title("Phantom // Rift — The Cinder Vault")
                    .with_visible(false)
                    .with_surface_size(LogicalSize::new(SIZE[0], SIZE[1]))
                    .with_min_surface_size(LogicalSize::new(960, 640)),
            )?,
        );
        let mut adapter = Adapter::with_combined_handler(window.window_handle()?.as_raw(), access);
        adapter.set_focus(window.has_focus());
        let instance = wgpu::Instance::default();
        let surface = instance.create_surface(Arc::clone(&window))?;
        let device = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))?;
        let size = window.surface_size();
        let mut config = surface
            .get_default_config(&device, size.width.max(1), size.height.max(1))
            .ok_or("no compatible Vault surface")?;
        if let Some(format) = surface
            .get_capabilities(&device)
            .formats
            .into_iter()
            .find(wgpu::TextureFormat::is_srgb)
        {
            config.format = format;
        }
        let hud = Hud::new()?;
        let gpu = Gpu::new(&device, config.format, &hud)?;
        surface.configure(&gpu.device, &config);
        window.set_visible(true);
        Ok(Self {
            window,
            surface,
            config,
            gpu,
            hud,
            adapter,
            a11y: Accessibility::default(),
            clock: Instant::now(),
            cursor: None,
            modifiers: Modifiers::default(),
            trace_cues: std::env::var_os("FRET_PHANTOM_HUD_CUES").is_some(),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            gamepads: gilrs::Gilrs::new().ok(),
        })
    }

    fn coordinates(&self) -> SurfaceCoordinates {
        SurfaceCoordinates::new(
            [self.config.width, self.config.height],
            self.window.scale_factor(),
            1.0,
        )
    }

    fn resize(&mut self) {
        let size = self.window.surface_size();
        if size.width > 0 && size.height > 0 {
            let limit = self.gpu.device.limits().max_texture_dimension_2d;
            self.config.width = size.width.min(limit);
            self.config.height = size.height.min(limit);
            self.surface.configure(&self.gpu.device, &self.config);
        }
    }

    fn event(&mut self, event: WindowEvent) -> Result<()> {
        match event {
            WindowEvent::SurfaceResized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.resize()
            }
            WindowEvent::RedrawRequested => self.redraw()?,
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers,
            WindowEvent::Focused(focused) => {
                self.hud.dispatch(InputEvent::WindowFocus(focused))?;
            }
            WindowEvent::PointerMoved {
                position,
                source: PointerSource::Mouse,
                ..
            } => {
                let dpi = self.window.scale_factor();
                let point = [
                    position.x as f32 / dpi as f32,
                    position.y as f32 / dpi as f32,
                ];
                let previous = self.cursor.replace(point).unwrap_or(point);
                let delta = [point[0] - previous[0], point[1] - previous[1]];
                self.hud
                    .dispatch(PointerPhase::Move(delta).at(PointerId::Mouse, point))?;
            }
            WindowEvent::PointerLeft {
                kind: PointerKind::Mouse,
                ..
            } => {
                self.cursor = None;
                self.hud.dispatch(InputEvent::PointerLeave {
                    id: PointerId::Mouse,
                })?;
            }
            WindowEvent::PointerButton {
                state,
                position,
                button: ButtonSource::Mouse(MouseButton::Left),
                ..
            } => {
                let dpi = self.window.scale_factor() as f32;
                let point = [position.x as f32 / dpi, position.y as f32 / dpi];
                self.cursor = Some(point);
                let phase = if state.is_pressed() {
                    PointerPhase::Down(PointerButton::Primary)
                } else {
                    PointerPhase::Up(PointerButton::Primary)
                };
                self.hud.dispatch(phase.at(PointerId::Mouse, point))?;
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                let mut error = None;
                NativeKey::from_winit(&event, self.modifiers, is_synthetic).dispatch(|event| {
                    match self.hud.dispatch(event) {
                        Ok(response) => response,
                        Err(failure) => {
                            error = Some(failure);
                            InputResponse::default()
                        }
                    }
                });
                if let Some(error) = error {
                    return Err(error);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn redraw(&mut self) -> Result<()> {
        let size = self.window.surface_size();
        if size.width == 0 || size.height == 0 {
            return Ok(());
        }
        let (frame, suboptimal) = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) => (frame, false),
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => (frame, true),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.resize();
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Validation => return Err("invalid Vault surface".into()),
        };
        let now = Instant::now();
        let dt = now
            .saturating_duration_since(std::mem::replace(&mut self.clock, now))
            .min(Duration::from_millis(50));
        let surface = self.coordinates().surface();
        self.hud.advance(surface, dt)?;
        self.gpu.draw(
            &mut self.hud,
            &frame.texture.create_view(&Default::default()),
            surface,
        )?;
        self.a11y.update_if_active(
            &self.hud.tree,
            self.hud.root(),
            &mut self.hud.text,
            GraftTarget {
                tree_id: accesskit::TreeId::ROOT,
                scale: self.window.scale_factor(),
            },
            |update| self.adapter.update_if_active(update),
        );
        for cue in self.hud.tree.drain_cues() {
            if self.trace_cues {
                eprintln!("{} ({:?}, {:?})", cue.cue.0, cue.source_kind, cue.haptic);
            }
        }
        self.window.pre_present_notify();
        self.gpu.queue.present(frame);
        if suboptimal {
            self.resize();
        }
        Ok(())
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn poll_gamepad(&mut self) -> Result<()> {
        use fret_core::{
            ActiveInputDevice, KeyCode, KeyStroke, NavDirection, SeatId, input::GamepadAxis,
        };
        use gilrs::{Axis, Button, EventType};
        while let Some(event) = self.gamepads.as_mut().and_then(gilrs::Gilrs::next_event) {
            if !self.window.has_focus() {
                continue;
            }
            let input = match event.event {
                EventType::AxisChanged(axis, value, _) => {
                    let (axis, value) = match axis {
                        Axis::LeftStickX => (GamepadAxis::LeftStickX, value),
                        Axis::LeftStickY => (GamepadAxis::LeftStickY, -value),
                        Axis::RightStickX => (GamepadAxis::RightStickX, value),
                        Axis::RightStickY => (GamepadAxis::RightStickY, -value),
                        _ => continue,
                    };
                    InputEvent::GamepadAxis {
                        seat: SeatId::PRIMARY,
                        axis,
                        value,
                    }
                }
                EventType::ButtonPressed(button, _) => {
                    let direction = match button {
                        Button::DPadUp => NavDirection::Up,
                        Button::DPadDown => NavDirection::Down,
                        Button::DPadLeft => NavDirection::Left,
                        Button::DPadRight => NavDirection::Right,
                        Button::South | Button::East | Button::Start => {
                            let key = match button {
                                Button::South => KeyCode::GamepadSouth,
                                Button::East => KeyCode::GamepadEast,
                                _ => KeyCode::GamepadStart,
                            };
                            self.hud.dispatch(InputEvent::KeyDown {
                                stroke: KeyStroke::logical(key, Default::default()),
                                repeat: false,
                            })?;
                            continue;
                        }
                        _ => continue,
                    };
                    InputEvent::Navigate {
                        seat: SeatId::PRIMARY,
                        direction,
                        device: ActiveInputDevice::Gamepad,
                    }
                }
                EventType::ButtonReleased(Button::South, _) => InputEvent::KeyUp {
                    stroke: KeyStroke::logical(KeyCode::GamepadSouth, Default::default()),
                },
                EventType::Disconnected => {
                    self.hud.dispatch(InputEvent::WindowFocus(false))?;
                    InputEvent::WindowFocus(true)
                }
                _ => continue,
            };
            self.hud.dispatch(input)?;
        }
        Ok(())
    }
}
