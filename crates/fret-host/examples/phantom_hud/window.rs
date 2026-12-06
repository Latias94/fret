use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use accesskit_winit::{Adapter, Event as AccessEvent, WindowEvent as AccessWindowEvent};
use fret_a11y::{Accessibility, GraftTarget};
use fret_core::{InputEvent, InputResponse, PointerButton, PointerId, input::PointerPhase};
use fret_host::session::{NativeKey, SurfaceCoordinates};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{Modifiers, MouseButton, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    window::{Window, WindowId},
};

use super::{
    gpu::Gpu,
    hud::{Hud, Result, SIZE},
};

pub fn run() -> Result<()> {
    let event_loop = EventLoop::<AccessEvent>::with_user_event().build()?;
    let mut app = App {
        proxy: event_loop.create_proxy(),
        window: None,
        error: None,
    };
    event_loop.run_app(&mut app)?;
    app.error.map_or(Ok(()), Err)
}

struct App {
    proxy: EventLoopProxy<AccessEvent>,
    window: Option<ArenaWindow>,
    error: Option<Box<dyn std::error::Error>>,
}

impl App {
    fn stop(&mut self, event_loop: &ActiveEventLoop, error: Box<dyn std::error::Error>) {
        self.error = Some(error);
        event_loop.exit();
    }
}

impl ApplicationHandler<AccessEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            match ArenaWindow::new(event_loop, self.proxy.clone()) {
                Ok(window) => self.window = Some(window),
                Err(error) => self.stop(event_loop, error),
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(window) = self.window.as_mut().filter(|w| w.window.id() == id) else {
            return;
        };
        window.adapter.process_event(&window.window, &event);
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            event => {
                if let Err(error) = window.event(event) {
                    self.stop(event_loop, error);
                }
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: AccessEvent) {
        let Some(window) = self
            .window
            .as_mut()
            .filter(|w| w.window.id() == event.window_id)
        else {
            return;
        };
        let result = match event.window_event {
            AccessWindowEvent::InitialTreeRequested => {
                window.a11y.set_active(true);
                Ok(())
            }
            AccessWindowEvent::AccessibilityDeactivated => {
                window.a11y.set_active(false);
                Ok(())
            }
            AccessWindowEvent::ActionRequested(request) => {
                window.hud.accessibility_action(&window.a11y, request)
            }
        };
        if let Err(error) = result.and_then(|()| window.redraw()) {
            self.stop(event_loop, error);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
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
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    gpu: Gpu,
    hud: Hud,
    adapter: Adapter,
    a11y: Accessibility,
    clock: Instant,
    cursor: Option<[f32; 2]>,
    modifiers: Modifiers,
    trace_cues: bool,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    gamepads: Option<gilrs::Gilrs>,
}

impl ArenaWindow {
    fn new(event_loop: &ActiveEventLoop, proxy: EventLoopProxy<AccessEvent>) -> Result<Self> {
        let window = Arc::new(
            event_loop.create_window(
                Window::default_attributes()
                    .with_title("Phantom // Rift — The Cinder Vault")
                    .with_visible(false)
                    .with_inner_size(LogicalSize::new(SIZE[0], SIZE[1]))
                    .with_min_inner_size(LogicalSize::new(960, 640)),
            )?,
        );
        let adapter = Adapter::with_event_loop_proxy(event_loop, &window, proxy);
        let instance = wgpu::Instance::default();
        let surface = instance.create_surface(Arc::clone(&window))?;
        let device = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))?;
        let size = window.inner_size();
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
        let size = self.window.inner_size();
        if size.width > 0 && size.height > 0 {
            let limit = self.gpu.device.limits().max_texture_dimension_2d;
            self.config.width = size.width.min(limit);
            self.config.height = size.height.min(limit);
            self.surface.configure(&self.gpu.device, &self.config);
        }
    }

    fn event(&mut self, event: WindowEvent) -> Result<()> {
        match event {
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => self.resize(),
            WindowEvent::RedrawRequested => self.redraw()?,
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers,
            WindowEvent::Focused(focused) => {
                self.hud.dispatch(InputEvent::WindowFocus(focused))?;
            }
            WindowEvent::CursorMoved { position, .. } => {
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
            WindowEvent::CursorLeft { .. } => {
                self.cursor = None;
                self.hud.dispatch(InputEvent::PointerLeave {
                    id: PointerId::Mouse,
                })?;
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                if let Some(point) = self.cursor {
                    let phase = if state.is_pressed() {
                        PointerPhase::Down(PointerButton::Primary)
                    } else {
                        PointerPhase::Up(PointerButton::Primary)
                    };
                    self.hud.dispatch(phase.at(PointerId::Mouse, point))?;
                }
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
        let size = self.window.inner_size();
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
            &self.hud,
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
