use std::sync::Arc;
use std::time::Instant;

use fret_core::{ActiveInputDevice, NavDirection};
use fret_render::UiSurface;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

use super::gpu::{Gpu, adapter};
use super::hud::Pad;
use super::{Live, Paths, Result};

pub(super) fn run(paths: Paths) -> Result<()> {
    let event_loop = EventLoop::with_user_event().build()?;
    let mut app = App {
        paths,
        proxy: event_loop.create_proxy(),
        state: None,
        startup_error: None,
    };
    event_loop.run_app(&mut app)?;
    app.startup_error.map_or(Ok(()), Err)
}

struct App {
    paths: Paths,
    proxy: EventLoopProxy<()>,
    state: Option<Windowed>,
    startup_error: Option<Box<dyn std::error::Error>>,
}

struct Windowed {
    window: Arc<Window>,
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    live: Live,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    gamepads: Option<gilrs::Gilrs>,
}

impl ApplicationHandler<()> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.state.is_none() {
            match Windowed::new(event_loop, &self.paths, self.proxy.clone()) {
                Ok(state) => self.state = Some(state),
                Err(error) => {
                    self.startup_error = Some(error);
                    event_loop.exit();
                }
            }
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, (): ()) {
        if let Some(state) = &mut self.state {
            match state.live.reload() {
                Ok(Some(elapsed)) => {
                    eprintln!(
                        "HUD reload committed in {:.2} ms",
                        elapsed.as_secs_f64() * 1000.0
                    );
                    state.window.request_redraw();
                }
                Ok(None) => {}
                Err(error) => eprintln!("HUD edit rejected ({error})"),
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(state) = self.state.as_mut().filter(|state| state.window.id() == id) else {
            return;
        };
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => state.resize(),
            WindowEvent::Occluded(false) => state.window.request_redraw(),
            WindowEvent::RedrawRequested => {
                if let Err(error) = state.redraw() {
                    eprintln!("HUD frame failed ({error})");
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let input = match event.logical_key {
                    Key::Named(NamedKey::ArrowUp) => Pad::Move(NavDirection::Up),
                    Key::Named(NamedKey::ArrowDown) => Pad::Move(NavDirection::Down),
                    Key::Named(NamedKey::ArrowLeft) => Pad::Move(NavDirection::Left),
                    Key::Named(NamedKey::ArrowRight) => Pad::Move(NavDirection::Right),
                    Key::Named(NamedKey::Enter) if !event.repeat => Pad::Confirm,
                    Key::Named(NamedKey::Escape) => return event_loop.exit(),
                    _ => return,
                };
                state.input(input, ActiveInputDevice::Keyboard);
            }
            _ => {}
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        use gilrs::{Button, EventType};
        use winit::event_loop::ControlFlow;

        let Some(state) = &mut self.state else { return };
        if state.gamepads.is_none() {
            return;
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + std::time::Duration::from_millis(8),
        ));
        while let Some(event) = state.gamepads.as_mut().and_then(gilrs::Gilrs::next_event) {
            if !state.window.has_focus() {
                continue;
            }
            let input = match event.event {
                EventType::ButtonPressed(Button::DPadUp, _) => Pad::Move(NavDirection::Up),
                EventType::ButtonPressed(Button::DPadDown, _) => Pad::Move(NavDirection::Down),
                EventType::ButtonPressed(Button::DPadLeft, _) => Pad::Move(NavDirection::Left),
                EventType::ButtonPressed(Button::DPadRight, _) => Pad::Move(NavDirection::Right),
                EventType::ButtonPressed(Button::South, _) => Pad::Confirm,
                _ => continue,
            };
            state.input(input, ActiveInputDevice::Gamepad);
        }
    }
}

impl Windowed {
    fn new(event_loop: &ActiveEventLoop, paths: &Paths, proxy: EventLoopProxy<()>) -> Result<Self> {
        let window = Arc::new(
            event_loop.create_window(
                Window::default_attributes()
                    .with_title("Fret · Field operations")
                    .with_inner_size(LogicalSize::new(800.0, 550.0))
                    .with_min_inner_size(LogicalSize::new(576.0, 464.0)),
            )?,
        );
        let instance = wgpu::Instance::default();
        let surface = instance.create_surface(window.clone())?;
        let adapter = adapter(&instance, Some(&surface))?;
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .ok_or("no compatible HUD surface configuration")?;
        if let Some(format) = surface
            .get_capabilities(&adapter)
            .formats
            .into_iter()
            .find(wgpu::TextureFormat::is_srgb)
        {
            config.format = format;
        }
        let gpu = Gpu::new(&adapter, config.format)?;
        surface.configure(&gpu.device, &config);
        let live = Live::new(gpu, paths, move || {
            let _ = proxy.send_event(());
        })?;
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let gamepads = match gilrs::Gilrs::new() {
            Ok(gamepads) => Some(gamepads),
            Err(error) => {
                eprintln!(
                    "Gamepad initialization failed ({error}). Arrow keys and Enter are available."
                );
                None
            }
        };
        window.request_redraw();
        Ok(Self {
            window,
            instance,
            surface,
            config,
            live,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            gamepads,
        })
    }

    fn input(&mut self, input: Pad, device: ActiveInputDevice) {
        if let Err(error) = self.live.hud.input(input, device, Instant::now()) {
            eprintln!("HUD input failed ({error})");
        }
        self.window.request_redraw();
    }

    fn resize(&mut self) {
        let size = self.window.inner_size();
        if size.width > 0 && size.height > 0 {
            self.config.width = size.width;
            self.config.height = size.height;
            self.surface.configure(&self.live.gpu.device, &self.config);
            self.window.request_redraw();
        }
    }

    fn redraw(&mut self) -> Result<()> {
        let size = self.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return Ok(());
        }
        let (frame, suboptimal) = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) => (frame, false),
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => (frame, true),
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.resize();
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                self.surface = self.instance.create_surface(self.window.clone())?;
                self.resize();
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                self.window.request_redraw();
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Occluded => return Ok(()),
            wgpu::CurrentSurfaceTexture::Validation => return Err("invalid HUD surface".into()),
        };
        let scale = self.window.scale_factor() as f32;
        let surface = UiSurface::ScreenOverlay {
            width: self.config.width as f32 / scale,
            height: self.config.height as f32 / scale,
            scale_factor: scale,
        };
        let view = frame.texture.create_view(&Default::default());
        self.live
            .gpu
            .draw(&mut self.live.hud, &view, surface, Instant::now())?;
        self.window.pre_present_notify();
        self.live.gpu.queue.present(frame);
        if suboptimal {
            self.resize();
        } else if self.live.hud.animating() {
            self.window.request_redraw();
        }
        Ok(())
    }
}
