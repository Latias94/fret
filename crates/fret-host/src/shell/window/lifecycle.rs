use std::sync::Arc;
use std::time::{Duration, Instant};

use fret_core::LockOwner;
#[cfg(target_os = "macos")]
use winit::platform::macos::WindowAttributesMacOS;
use winit::{
    dpi::{LogicalSize, PhysicalPosition},
    event_loop::ActiveEventLoop,
    window::{Window, WindowAttributes},
};

#[cfg(all(feature = "backend-cpu", feature = "backend-wgpu"))]
use super::super::HostBackend;
#[cfg(feature = "backend-wgpu")]
use super::super::gpu::gpu_error;
use super::super::{HostConfig, HostError, HostEvent, HostSession};
#[cfg(feature = "backend-cpu")]
use super::super::{SharedCpuContext, cpu::WindowCpu};
#[cfg(feature = "backend-wgpu")]
use super::WindowGpu;
use super::{NativeWindow, WindowOptions, accessibility, live_window};
use crate::{HostWindowId, records};

// AccessKit requires every window to start hidden until its adapter is attached.
// - On macOS, wgpu 30 checks NSWindow occlusionState and returns SurfaceError::Occluded while
//   hidden, so the window must be revealed immediately after attaching AccessKit.
// - On Windows, winit delivers `RedrawRequested` exclusively from `WM_PAINT` via
//   `RedrawWindow(..., RDW_INTERNALPAINT)`, and Win32 does not dispatch `WM_PAINT` to a hidden
//   (`!WS_VISIBLE`) window, which would deadlock waiting for the first presented frame.
//   (`winit` still honors `.with_active(false)` via `SW_SHOWNOACTIVATE` for popups.)
pub(in crate::session) const DEFER_WINDOW_REVEAL: bool =
    !cfg!(any(target_os = "macos", target_os = "windows"));

pub(in crate::session) fn window_attributes(config: &HostConfig) -> WindowAttributes {
    let mut attributes = WindowAttributes::default()
        .with_title(&config.title)
        .with_visible(false)
        .with_resizable(config.resizable)
        .with_decorations(config.decorations)
        .with_transparent(config.transparent)
        .with_theme(config.theme)
        .with_surface_size(LogicalSize::new(config.width, config.height));
    if let Some([width, height]) = config.min_size {
        attributes = attributes.with_min_surface_size(LogicalSize::new(width, height));
    }
    if let Some([width, height]) = config.max_size {
        attributes = attributes.with_max_surface_size(LogicalSize::new(width, height));
    }
    if let Some([x, y]) = config.position {
        return attributes.with_position(PhysicalPosition::new(x, y));
    }
    attributes
}

impl HostSession {
    pub(in crate::session) fn open(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        attributes: WindowAttributes,
        options: WindowOptions,
    ) -> Result<(), HostError> {
        #[cfg(all(feature = "backend-cpu", feature = "backend-wgpu"))]
        let window = self.open_with_backend(event_loop, attributes, options)?;
        #[cfg(all(feature = "backend-cpu", not(feature = "backend-wgpu")))]
        let window = self.open_cpu_window(event_loop, attributes, options)?;
        #[cfg(not(feature = "backend-cpu"))]
        let window = {
            let window = self.create_native_window(event_loop, attributes, options)?;
            #[cfg(feature = "backend-wgpu")]
            let window = {
                let mut window = window;
                self.open_gpu_window(&mut window)?;
                window
            };
            window
        };
        if !DEFER_WINDOW_REVEAL {
            window.window.set_visible(true);
        }
        self.native.insert(window.window.id(), id);
        self.windows.insert(id, window);
        Ok(())
    }

    fn create_native_window(
        &self,
        event_loop: &dyn ActiveEventLoop,
        attributes: WindowAttributes,
        options: WindowOptions,
    ) -> Result<NativeWindow, HostError> {
        #[cfg(feature = "backend-wgpu")]
        let options = WindowOptions {
            transparent: attributes.transparent,
            ..options
        };
        #[cfg(target_os = "macos")]
        let attributes = if !attributes.decorations
            && !attributes.resizable
            && attributes.window_level == winit::window::WindowLevel::AlwaysOnTop
        {
            attributes.with_platform_attributes(Box::new(
                WindowAttributesMacOS::default().with_fullscreen_auxiliary(true),
            ))
        } else {
            attributes
        };
        let window: Arc<dyn Window> = event_loop
            .create_window(attributes.with_theme(options.theme))?
            .into();
        if options.theme.is_some() {
            window.set_theme(options.theme);
        }
        let proxy = self.proxy.as_ref().expect("running host").clone();
        let accesskit = accessibility::attach(event_loop, window.as_ref(), proxy)?;
        Ok(NativeWindow::new(window, accesskit, options))
    }

    #[cfg(feature = "backend-wgpu")]
    fn open_gpu_window(&mut self, window: &mut NativeWindow) -> Result<(), HostError> {
        if let Some(instance) = &self.rendering.instance
            && self.lost_gpu().is_none()
        {
            let surface = crate::surface::create_surface(instance, Arc::clone(&window.window))?;
            self.ensure_gpu(Some(&surface))?;
            let size = window.inner_size;
            if let Some(gpu) = &self.rendering.gpu
                && let Some(graphics) =
                    WindowGpu::new(surface, gpu, size.into(), window.options.gpu())?
            {
                window.install_gpu(graphics, size);
            }
            if self.windows.is_empty() && self.prefers_hardware_gpu() && self.lost_gpu().is_some() {
                return Err(gpu_error("device lost during startup"));
            }
        }
        Ok(())
    }

    #[cfg(all(feature = "backend-cpu", feature = "backend-wgpu"))]
    fn open_with_backend(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        attributes: WindowAttributes,
        options: WindowOptions,
    ) -> Result<NativeWindow, HostError> {
        if self.config.backend == HostBackend::Cpu || self.rendering.cpu.is_some() {
            return self.open_cpu_window(event_loop, attributes, options);
        }
        let mut window = self.create_native_window(event_loop, attributes.clone(), options)?;
        match self.open_gpu_window(&mut window) {
            Err(error) if self.windows.is_empty() && self.prefers_hardware_gpu() => {
                // Release the GPU's window surface before initializing software presentation.
                drop(window);
                self.rendering.gpu = None;
                self.rendering.instance = None;
                self.open_cpu_window(event_loop, attributes, options)
                    .map_err(|cpu| HostError::BackendStartup {
                        gpu: error.to_string(),
                        cpu: Box::new(cpu),
                    })
            }
            result => result.map(|()| window),
        }
    }

    #[cfg(feature = "backend-cpu")]
    fn open_cpu_window(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        attributes: WindowAttributes,
        options: WindowOptions,
    ) -> Result<NativeWindow, HostError> {
        let mut window =
            self.create_native_window(event_loop, attributes.with_transparent(false), options)?;
        let display = match &mut self.cpu_display {
            Some(display) => display,
            slot => slot.insert(
                softbuffer::Context::new(event_loop.owned_display_handle())
                    .map_err(crate::CpuPresentError::from)?,
            ),
        };
        window.cpu = Some(WindowCpu::new(display, Arc::clone(&window.window))?);
        self.rendering.cpu.get_or_insert_with(SharedCpuContext::new);
        Ok(window)
    }

    records! {
        pub(in crate::session) fn retire(&mut self, event_loop: &dyn ActiveEventLoop, id: HostWindowId) {
            self.clear_drag(event_loop, Some(id));
            self.drag.native.forget_window(id);
            let Some(window) = live_window(&mut self.windows, id) else { return; };
            window.show(None, &mut self.surfaces, Instant::now());
            window.pending = None;
            window.retiring = true;
            window.window.set_visible(false);
            window.set_lock(LockOwner::None);
            let proxy = self.proxy.as_ref().expect("running host").clone();
            #[cfg(feature = "backend-wgpu")]
            if let Some(gpu) = self.rendering.gpu.as_ref().filter(|gpu| !gpu.errors.is_lost()) {
                gpu.queue.on_submitted_work_done(move || {
                    let _ = proxy.send_event(HostEvent::GpuDrained(id));
                });
                return;
            }
            let _ = proxy.send_event(HostEvent::GpuDrained(id));
        }

        pub(in crate::session) fn shutdown(&mut self, event_loop: &dyn ActiveEventLoop) {
            self.clear_drag(event_loop, None);
            self.exiting = true;
            self.shutdown_deadline = Some(Instant::now() + Duration::from_secs(2));
            for id in self.windows.keys().copied().collect::<Vec<_>>() {
                self.retire(event_loop, id);
            }
        }
    }
}
