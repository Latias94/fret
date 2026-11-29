use std::sync::{Arc, Mutex};

use fret_render::UiSurface;
use fret_wgpu::{FontSource, PassTargetKey, WgpuUiRenderer};
use winit::event_loop::EventLoopProxy;

use super::window::NativeWindow;
use super::{HostError, HostEvent, HostedSurface};
use crate::dock::records;

records! {
    /// The last device error, shared by every window on this device.
    #[derive(Debug, Default)]
    pub struct DeviceErrorState(Mutex<Option<Arc<str>>>);
    impl DeviceErrorState {
        pub fn latest(&self) -> Option<Arc<str>> { self.0.lock().ok()?.clone() }
    }
}

records! {
    #[derive(Debug)]
    pub struct SharedGpuContext {
        pub device: wgpu::Device, pub queue: wgpu::Queue, pub renderer: WgpuUiRenderer,
        pub errors: Arc<DeviceErrorState>, pub(super) adapter: wgpu::Adapter,
    }
}

impl SharedGpuContext {
    records! {
        pub(super) fn new(
            instance: &wgpu::Instance, surface: &wgpu::Surface<'_>, wake: EventLoopProxy<HostEvent>,
        ) -> Result<Self, HostError> {
            let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(surface),
                ..Default::default()
            }))
            .map_err(gpu_error)?;
            let (device, queue) =
                pollster::block_on(adapter.request_device(&Default::default())).map_err(gpu_error)?;
            let errors = Arc::new(DeviceErrorState::default());
            let shared = errors.clone();
            let report = move |error: String| {
                let error: Arc<str> = error.into();
                *shared.0.lock().expect("device error state") = Some(error.clone());
                let _ = wake.send_event(HostEvent::GpuError(error));
            };
            let uncaptured = report.clone();
            device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
                uncaptured(error.to_string())
            }));
            device.set_device_lost_callback(move |reason, message| {
                report(format!("device lost ({reason:?}): {message}"))
            });
            Ok(Self {
                renderer: WgpuUiRenderer::new(&device), device, queue, adapter, errors,
            })
        }

        pub(super) fn prepare(&mut self, ui: &mut HostedSurface, window: &mut NativeWindow, screen: UiSurface) -> Result<(), HostError> {
            ui.frame_stats = self.renderer.prepare_with_fonts(
                &mut window.pass,
                &self.queue,
                &ui.list,
                PassTargetKey::new(window.config.format, None, 1),
                screen,
                |id| {
                    ui.text.font(id).map(|font| FontSource {
                        data: font.face.data.data(), index: font.face.index,
                        normalized_coords: &font.normalized_coords, embolden: font.synthesis.embolden(),
                        skew_degrees: font.synthesis.skew(),
                    })
                },
            )?;
            Ok(())
        }
    }
}

records! {
    #[cfg(feature = "vello")]
    #[derive(Debug)]
    pub struct VectorFrame<'a, 'r> {
        pub renderer: &'a mut WgpuUiRenderer,
        pub prepass: &'a mut fret_wgpu::VelloPrepass<'r>,
        pub encoder: &'a mut wgpu::CommandEncoder, pub screen: UiSurface,
    }
}

pub(super) fn gpu_error(error: impl std::fmt::Display) -> HostError {
    HostError::Gpu(error.to_string())
}
