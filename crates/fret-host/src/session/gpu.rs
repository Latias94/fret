use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

#[cfg(feature = "vello")]
use fret_render::{TextureId, UiSurface, UvRect};
use fret_wgpu::WgpuUiRenderer;
use winit::event_loop::EventLoopProxy;

use super::window::surface_config;
use super::{HostApp, HostError, HostEvent, HostSession};
use crate::dock::records;

#[derive(Debug, Default)]
struct DeviceStatus {
    latest: Option<Arc<str>>,
    wake: Option<EventLoopProxy<HostEvent>>,
}

/// A per-device observer shared between the native host and an embedding engine.
#[derive(Debug, Default)]
pub struct DeviceErrorState {
    lost: AtomicBool,
    status: Mutex<DeviceStatus>,
}

impl DeviceErrorState {
    pub fn latest(&self) -> Option<Arc<str>> {
        self.status.lock().ok()?.latest.clone()
    }

    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    /// Forward an uncaptured error from the device's existing error fan-out.
    pub fn report_error(self: &Arc<Self>, error: impl Into<Arc<str>>) {
        self.report(error.into(), false);
    }

    /// Forward the terminal device callback. Explicit destruction is a normal shutdown path.
    pub fn report_loss(self: &Arc<Self>, reason: wgpu::DeviceLostReason, message: &str) {
        if reason != wgpu::DeviceLostReason::Destroyed {
            self.report(format!("device lost ({reason:?}): {message}").into(), true);
        }
    }

    fn report(self: &Arc<Self>, error: Arc<str>, lost: bool) {
        let Ok(mut status) = self.status.lock() else {
            return;
        };
        if self.is_lost() {
            return;
        }
        status.latest = Some(error.clone());
        self.lost.store(lost, Ordering::Release);
        if let Some(wake) = status.wake.clone() {
            drop(status);
            self.wake(&wake, error, lost);
        }
    }

    fn attach(self: &Arc<Self>, wake: EventLoopProxy<HostEvent>) {
        let Ok(mut status) = self.status.lock() else {
            return;
        };
        status.wake = Some(wake.clone());
        let pending = status.latest.clone();
        let lost = self.is_lost();
        drop(status);
        if let Some(error) = pending {
            self.wake(&wake, error, lost);
        }
    }

    fn wake(self: &Arc<Self>, wake: &EventLoopProxy<HostEvent>, error: Arc<str>, lost: bool) {
        let _ = wake.send_event(HostEvent::GpuError {
            device: Arc::clone(self),
            error,
            lost,
        });
    }

    fn install(self: &Arc<Self>, device: &wgpu::Device) {
        let uncaptured = Arc::clone(self);
        device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            uncaptured.report_error(error.to_string());
        }));
        let dropped = Arc::clone(self);
        device
            .set_device_lost_callback(move |reason, message| dropped.report_loss(reason, &message));
    }
}

/// The engine supplies an associated instance, adapter, device and queue. Forward the
/// device's callbacks to `errors`; installing Fret does not replace engine callbacks.
#[derive(Debug)]
pub struct SharedGpuConfig {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub required_features: wgpu::Features,
    pub required_limits: wgpu::Limits,
    pub errors: Arc<DeviceErrorState>,
}

impl SharedGpuConfig {
    pub(super) fn validate(&self) -> Result<(), HostError> {
        if !self.device.features().contains(self.required_features)
            || !self.required_limits.check_limits(&self.device.limits())
        {
            return Err(gpu_error(
                "shared device does not provide the required features and limits",
            ));
        }
        Ok(())
    }

    fn requirements(&self) -> wgpu::DeviceDescriptor<'static> {
        wgpu::DeviceDescriptor {
            required_features: self.required_features,
            required_limits: self.required_limits.clone(),
            ..Default::default()
        }
    }
}

#[derive(Debug)]
pub struct SharedGpuContext {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub renderer: WgpuUiRenderer,
    pub errors: Arc<DeviceErrorState>,
    pub(super) adapter: wgpu::Adapter,
    requirements: wgpu::DeviceDescriptor<'static>,
}

impl Drop for SharedGpuContext {
    fn drop(&mut self) {
        if let Ok(mut status) = self.errors.status.lock() {
            status.wake = None;
        }
    }
}

impl SharedGpuContext {
    fn request(
        instance: &wgpu::Instance,
        surface: Option<&wgpu::Surface<'_>>,
        requirements: wgpu::DeviceDescriptor<'static>,
    ) -> Result<Self, HostError> {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: surface,
            ..Default::default()
        }))
        .map_err(gpu_error)?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&requirements)).map_err(gpu_error)?;
        let errors = Arc::new(DeviceErrorState::default());
        errors.install(&device);
        Ok(Self::from_device(
            adapter,
            device,
            queue,
            errors,
            requirements,
        ))
    }

    fn from_device(
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
        errors: Arc<DeviceErrorState>,
        requirements: wgpu::DeviceDescriptor<'static>,
    ) -> Self {
        Self {
            renderer: WgpuUiRenderer::new(&device),
            device,
            queue,
            adapter,
            errors,
            requirements,
        }
    }

    pub fn adapter(&self) -> &wgpu::Adapter {
        &self.adapter
    }
}

impl HostSession {
    /// Evicts a host-owned vector layer and its texture registration. Remove UI references
    /// to this ID before preparing that surface again.
    #[cfg(feature = "vello")]
    #[must_use]
    pub fn remove_vello_layer(&mut self, texture: TextureId) -> bool {
        if !self
            .vectors
            .as_mut()
            .is_some_and(|layers| layers.remove(fret_wgpu::VelloLayerId(texture.0)))
        {
            return false;
        }
        if let Some(gpu) = &mut self.gpu {
            let _ = gpu.renderer.unregister_external_texture(texture);
        }
        true
    }

    pub(super) fn ensure_gpu(
        &mut self,
        surface: Option<&wgpu::Surface<'_>>,
        wake: Option<EventLoopProxy<HostEvent>>,
    ) -> Result<(), HostError> {
        if self.gpu.is_some() {
            return Ok(());
        }
        let gpu = if let Some(config) = self.startup_gpu.take() {
            let requirements = config.requirements();
            if config.errors.is_lost() {
                SharedGpuContext::request(&self.instance, surface, requirements)?
            } else {
                SharedGpuContext::from_device(
                    config.adapter,
                    config.device,
                    config.queue,
                    config.errors,
                    requirements,
                )
            }
        } else {
            SharedGpuContext::request(&self.instance, surface, Default::default())?
        };
        if let Some(wake) = wake {
            gpu.errors.attach(wake);
        }
        self.gpu = Some(gpu);
        Ok(())
    }

    pub(super) fn recover_gpu(&mut self, app: &mut impl HostApp) -> Result<(), HostError> {
        let Some(previous) = self.gpu.as_ref().filter(|gpu| gpu.errors.is_lost()) else {
            return Ok(());
        };
        let surface = self
            .windows
            .values()
            .find(|window| !window.retiring)
            .map(|window| &window.surface);
        let mut gpu =
            SharedGpuContext::request(&self.instance, surface, previous.requirements.clone())?;
        let configs = self
            .windows
            .iter()
            .filter(|(_, window)| !window.retiring)
            .map(|(&id, window)| {
                Ok((
                    id,
                    surface_config(&window.surface, &gpu, window.window.inner_size())?,
                ))
            })
            .collect::<Result<Vec<_>, HostError>>()?;
        if let Some(wake) = self.proxy.clone() {
            gpu.errors.attach(wake);
        }
        #[cfg(feature = "vello")]
        if self.vectors.is_some() {
            self.vectors = Some(fret_wgpu::VelloLayerRenderer::new(&gpu.device, &gpu.queue));
        }
        for (id, config) in configs {
            self.windows
                .get_mut(&id)
                .expect("configured window")
                .reset_gpu(&gpu, config);
        }
        app.on_gpu_recovered(&mut gpu);
        self.gpu = Some(gpu);
        Ok(())
    }
}

records! {
    #[cfg(feature = "vello")]
    #[derive(Debug)]
    pub struct VectorFrame<'a, 'r> {
        prepass: &'a mut fret_wgpu::VelloPrepass<'r>,
        encoder: &'a mut wgpu::CommandEncoder, pub screen: UiSurface,
    }
}

#[cfg(feature = "vello")]
impl<'a, 'r> VectorFrame<'a, 'r> {
    pub fn new(
        prepass: &'a mut fret_wgpu::VelloPrepass<'r>,
        encoder: &'a mut wgpu::CommandEncoder,
        screen: UiSurface,
    ) -> Self {
        Self {
            prepass,
            encoder,
            screen,
        }
    }

    /// Draws a cached layer directly into this frame's encoder. Use the returned sampling
    /// rectangle on the `Viewport` or `ExternalTexture` that references `texture`.
    pub fn render(
        &mut self,
        texture: TextureId,
        revision: u64,
        scene: &fret_wgpu::vello_layer::vello_gpu::Scene,
        bindings: &fret_wgpu::vello_layer::vello_gpu::TextureBindings,
        options: fret_wgpu::vello_layer::VelloLayerOptions,
    ) -> Result<UvRect, fret_wgpu::VelloLayerError> {
        let layer = fret_wgpu::VelloLayerId(texture.0);
        self.prepass
            .render(self.encoder, layer, revision, scene, bindings, options)?;
        Ok(self
            .prepass
            .uv_rect(layer)
            .expect("encoded layer has a sampling rectangle"))
    }

    /// Removes a layer and its UI registration when the current frame is submitted.
    #[must_use]
    pub fn remove(&mut self, texture: TextureId) -> bool {
        self.prepass.remove(fret_wgpu::VelloLayerId(texture.0))
    }
}

pub(super) fn gpu_error(error: impl std::fmt::Display) -> HostError {
    HostError::Gpu(error.to_string())
}

#[cfg(test)]
#[path = "../../tests/support/gpu_recovery.rs"]
mod tests;
