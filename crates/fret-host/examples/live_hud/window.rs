use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use fret_core::input::PointerPhase;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use fret_core::{ActiveInputDevice, NavDirection};
use fret_core::{InputEvent, Modifiers, PointerButton, PointerId};
use fret_host::session::{NativeKey, SurfaceCoordinates};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{
    ElementState, Ime, Modifiers as NativeModifiers, MouseButton, MouseScrollDelta, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

use super::gpu::{Gpu, ShaderChange, adapter};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use super::hud::Pad;
use super::{Live, Result};

pub(super) fn run(root: PathBuf) -> Result<()> {
    let event_loop = EventLoop::with_user_event().build()?;
    let mut app = App {
        root,
        proxy: event_loop.create_proxy(),
        state: None,
        startup_error: None,
    };
    event_loop.run_app(&mut app)?;
    app.startup_error.map_or(Ok(()), Err)
}

struct App {
    root: PathBuf,
    proxy: EventLoopProxy<()>,
    state: Option<Windowed>,
    startup_error: Option<Box<dyn std::error::Error>>,
}

struct Windowed {
    window: Arc<Window>,
    proxy: EventLoopProxy<()>,
    instance: wgpu::Instance,
    surface: Option<wgpu::Surface<'static>>,
    config: wgpu::SurfaceConfiguration,
    coordinates: SurfaceCoordinates,
    inner_size: PhysicalSize<u32>,
    live: Live,
    cursor: Option<PhysicalPosition<f64>>,
    modifiers: NativeModifiers,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    gamepads: Option<gilrs::Gilrs>,
}

impl ApplicationHandler<()> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.state.is_none() {
            match Windowed::new(event_loop, &self.root, self.proxy.clone()) {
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
            if state.live.gpu.errors.is_lost() {
                state.window.request_redraw();
                return;
            }
            match state.live.reload() {
                Ok(Some(reload)) => {
                    let shader = match reload.shader {
                        Some(ShaderChange::Parameters) => " (updated shader parameters)",
                        Some(ShaderChange::Pipeline) => " (compiled shader pipeline)",
                        None => "",
                    };
                    eprintln!(
                        "HUD reload committed in {:.2} ms{shader}",
                        reload.elapsed.as_secs_f64() * 1000.0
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
            WindowEvent::Resized(size) => state.resize(size),
            WindowEvent::ScaleFactorChanged {
                scale_factor,
                mut inner_size_writer,
            } => {
                let limit = (!state.window.is_maximized()
                    && state.window.fullscreen().is_none()
                    && state.window.is_minimized() != Some(true))
                .then(|| state.texture_limit());
                if let Some(size) =
                    state
                        .coordinates
                        .change_dpi(scale_factor, state.inner_size, limit)
                {
                    let _ = inner_size_writer.request_inner_size(size);
                }
                state.window.request_redraw();
            }
            WindowEvent::Occluded(false) => state.window.request_redraw(),
            WindowEvent::RedrawRequested => {
                if state.live.gpu.errors.is_lost() {
                    if let Err(error) = state.recover_gpu() {
                        self.startup_error = Some(error);
                        event_loop.exit();
                    }
                } else if let Err(error) = state.redraw() {
                    eprintln!("HUD frame failed ({error})");
                }
            }
            WindowEvent::Focused(focused) => {
                if !focused {
                    state.modifiers = NativeModifiers::default();
                }
                state.dispatch(InputEvent::WindowFocus(focused));
            }
            WindowEvent::CursorMoved { position, .. } => {
                let previous = state.cursor.replace(position).unwrap_or(position);
                let delta = state.logical(PhysicalPosition::new(
                    position.x - previous.x,
                    position.y - previous.y,
                ));
                state.pointer(PointerPhase::Move(delta));
            }
            WindowEvent::CursorLeft { .. } => {
                state.cursor = None;
                if state
                    .live
                    .hud
                    .tree
                    .pointer_capture(PointerId::Mouse)
                    .is_none()
                {
                    state.dispatch(
                        PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [-f32::MAX; 2]),
                    );
                }
            }
            WindowEvent::MouseInput {
                state: press,
                button,
                ..
            } => {
                let button = match button {
                    MouseButton::Left => PointerButton::Primary,
                    MouseButton::Right => PointerButton::Secondary,
                    MouseButton::Middle => PointerButton::Middle,
                    MouseButton::Back => PointerButton::Other(4),
                    MouseButton::Forward => PointerButton::Other(5),
                    MouseButton::Other(value) => PointerButton::Other(value),
                };
                let phase = if press == ElementState::Pressed {
                    PointerPhase::Down(button)
                } else {
                    PointerPhase::Up(button)
                };
                state.pointer(phase);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let delta = match delta {
                    MouseScrollDelta::LineDelta(x, y) => [-x * 24.0, -y * 24.0],
                    MouseScrollDelta::PixelDelta(position) => {
                        state.logical(PhysicalPosition::new(-position.x, -position.y))
                    }
                };
                let keys = state.modifiers.state();
                state.pointer(PointerPhase::Wheel(
                    delta,
                    Modifiers {
                        shift: keys.shift_key(),
                        ctrl: keys.control_key(),
                        alt: keys.alt_key(),
                        meta: keys.super_key(),
                        ..Default::default()
                    },
                ));
            }
            WindowEvent::ModifiersChanged(modifiers) => state.modifiers = modifiers,
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } => {
                let key = NativeKey::from_winit(&event, state.modifiers, false);
                match state.live.hud.key(key, Instant::now()) {
                    Ok(response)
                        if !response.consumed
                            && event.state.is_pressed()
                            && !event.repeat
                            && event.logical_key == Key::Named(NamedKey::Escape) =>
                    {
                        event_loop.exit()
                    }
                    Ok(_) => state.window.request_redraw(),
                    Err(error) => eprintln!("HUD input failed ({error})"),
                }
            }
            WindowEvent::Ime(event) => {
                let input = match event {
                    Ime::Preedit(text, range) => {
                        let utf16 =
                            |byte| text.get(..byte).map(|prefix| prefix.encode_utf16().count());
                        let selection_utf16 = range.and_then(|(start, end)| {
                            Some(fret_core::Utf16Range::new(utf16(start)?, utf16(end)?))
                        });
                        InputEvent::ImePreedit {
                            text: text.into(),
                            selection_utf16,
                        }
                    }
                    Ime::Commit(text) => InputEvent::TextCommit(text.into()),
                    Ime::Disabled => InputEvent::ImePreedit {
                        text: Default::default(),
                        selection_utf16: None,
                    },
                    Ime::Enabled => return,
                };
                state.dispatch(input);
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
    fn new(event_loop: &ActiveEventLoop, root: &Path, proxy: EventLoopProxy<()>) -> Result<Self> {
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
        let mut config = surface_config(&surface, &adapter, size)?;
        let gpu = Gpu::new(&adapter, config.format)?;
        let limit = gpu.device.limits().max_texture_dimension_2d;
        let [width, height] = renderable_size(size, limit);
        config.width = width.max(1);
        config.height = height.max(1);
        surface.configure(&gpu.device, &config);
        watch_gpu(&gpu, proxy.clone());
        let live = Live::new(gpu, root, wake_loop(proxy.clone()))?;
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
        let coordinates = SurfaceCoordinates::new([width, height], window.scale_factor(), 1.0);
        Ok(Self {
            window,
            proxy,
            instance,
            surface: Some(surface),
            config,
            coordinates,
            inner_size: size,
            live,
            cursor: None,
            modifiers: NativeModifiers::default(),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            gamepads,
        })
    }

    fn recover_gpu(&mut self) -> Result<()> {
        self.surface = None;
        let instance = wgpu::Instance::default();
        let surface = instance.create_surface(self.window.clone())?;
        let adapter = adapter(&instance, Some(&surface))?;
        let size = self.window.inner_size();
        let mut config = surface_config(&surface, &adapter, size)?;
        let gpu = self.live.gpu.rebuild(&adapter, config.format)?;
        watch_gpu(&gpu, self.proxy.clone());
        let pixels @ [width, height] =
            renderable_size(size, gpu.device.limits().max_texture_dimension_2d);
        config.width = width.max(1);
        config.height = height.max(1);
        surface.configure(&gpu.device, &config);
        self.instance = instance;
        self.config = config;
        self.surface = Some(surface);
        self.live.gpu = gpu;
        self.inner_size = size;
        self.coordinates.pixels = pixels;
        self.window.request_redraw();
        let _ = self.proxy.send_event(());
        Ok(())
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn input(&mut self, input: Pad, device: ActiveInputDevice) {
        if let Err(error) = self.live.hud.input(input, device, Instant::now()) {
            eprintln!("HUD input failed ({error})");
        }
        self.window.request_redraw();
    }

    fn logical(&self, position: PhysicalPosition<f64>) -> [f32; 2] {
        self.coordinates.logical([position.x, position.y])
    }

    fn pointer(&mut self, phase: PointerPhase) {
        if let Some(position) = self.cursor {
            self.dispatch(phase.at(PointerId::Mouse, self.logical(position)));
        } else if matches!(phase, PointerPhase::Up(_)) {
            self.dispatch(InputEvent::PointerCancel {
                id: PointerId::Mouse,
            });
        }
    }

    fn dispatch(&mut self, event: InputEvent) {
        if let Err(error) = self.live.hud.dispatch(event, Instant::now()) {
            eprintln!("HUD input failed ({error})");
        }
        self.window.request_redraw();
    }

    fn texture_limit(&self) -> u32 {
        self.live.gpu.device.limits().max_texture_dimension_2d
    }

    fn resize(&mut self, size: PhysicalSize<u32>) {
        self.inner_size = size;
        let [width, height] = renderable_size(size, self.texture_limit());
        self.coordinates.pixels = [width, height];
        if width > 0
            && height > 0
            && let Some(surface) = &self.surface
        {
            self.config.width = width;
            self.config.height = height;
            surface.configure(&self.live.gpu.device, &self.config);
            self.window.request_redraw();
        }
    }

    fn redraw(&mut self) -> Result<()> {
        if self.inner_size.width == 0 || self.inner_size.height == 0 {
            return Ok(());
        }
        let Some(surface) = &self.surface else {
            self.surface = Some(self.instance.create_surface(self.window.clone())?);
            self.resize(self.window.inner_size());
            return Ok(());
        };
        let (frame, suboptimal) = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) => (frame, false),
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => (frame, true),
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.resize(self.window.inner_size());
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                self.surface = None;
                self.window.request_redraw();
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                self.window.request_redraw();
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Occluded => return Ok(()),
            wgpu::CurrentSurfaceTexture::Validation => return Err("invalid HUD surface".into()),
        };
        let surface = self.coordinates.surface();
        let view = frame.texture.create_view(&Default::default());
        self.live
            .gpu
            .draw(&mut self.live.hud, &view, surface, Instant::now())?;
        let query = self.live.hud.ime_query();
        self.window.set_ime_allowed(query.is_some());
        if let Some(query) = query {
            let bounds = query.cursor_area;
            self.window.set_ime_cursor_area(
                LogicalPosition::new(bounds.x, bounds.y),
                LogicalSize::new(bounds.width, bounds.height),
            );
        }
        self.window.pre_present_notify();
        self.live.gpu.queue.present(frame);
        if suboptimal {
            self.resize(self.window.inner_size());
        } else if self.live.hud.needs_redraw() {
            self.window.request_redraw();
        }
        Ok(())
    }
}

fn surface_config(
    surface: &wgpu::Surface<'_>,
    adapter: &wgpu::Adapter,
    size: PhysicalSize<u32>,
) -> Result<wgpu::SurfaceConfiguration> {
    let mut config = surface
        .get_default_config(adapter, size.width.max(1), size.height.max(1))
        .ok_or("no compatible HUD surface configuration")?;
    if let Some(format) = surface
        .get_capabilities(adapter)
        .formats
        .into_iter()
        .find(wgpu::TextureFormat::is_srgb)
    {
        config.format = format;
    }
    Ok(config)
}

fn wake_loop(proxy: EventLoopProxy<()>) -> impl Fn() + Send + 'static {
    move || {
        let _ = proxy.send_event(());
    }
}

fn watch_gpu(gpu: &Gpu, proxy: EventLoopProxy<()>) {
    gpu.observe_loss(wake_loop(proxy));
}

fn renderable_size(size: PhysicalSize<u32>, limit: u32) -> [u32; 2] {
    [size.width.min(limit), size.height.min(limit)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpi_updates_preserve_the_last_drawable_extent_until_platform_resize() {
        let mut coordinates = SurfaceCoordinates::new([1000, 690], 1.25, 1.0);
        let old_size = PhysicalSize::new(1000, 690);
        assert_eq!(coordinates.change_dpi(1.5, old_size, Some(4096)), None);
        assert_eq!(coordinates.pixels, [1000, 690]);
        assert_eq!(coordinates.logical([150.0, 300.0]), [100.0, 200.0]);
        coordinates.pixels = renderable_size(PhysicalSize::new(10_000, 828), 4096);
        assert_eq!(coordinates.pixels, [4096, 828]);
        assert_eq!(coordinates.surface().logical_size().1, 552.0);
    }
}
