use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

#[cfg(feature = "vello")]
use fret_render::{TextureId, UiSurface, UvRect};
use fret_wgpu::{GammaParams, WgpuUiRenderer};
use winit::event_loop::EventLoopProxy;

use super::window::WindowGpu;
use super::{HostApp, HostBackend, HostError, HostEvent, HostSession};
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
        self.lock_status().latest.clone()
    }

    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    pub(super) fn if_live<T>(&self, operation: impl FnOnce() -> T) -> Option<T> {
        (!self.is_lost()).then(operation)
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
        let mut status = self.lock_status();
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
        let mut status = self.lock_status();
        status.wake = Some(wake.clone());
        let pending = status.latest.clone();
        let lost = self.is_lost();
        drop(status);
        if let Some(error) = pending {
            self.wake(&wake, error, lost);
        }
    }

    fn lock_status(&self) -> MutexGuard<'_, DeviceStatus> {
        self.status.lock().unwrap_or_else(PoisonError::into_inner)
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

#[derive(Debug, Default)]
pub(super) struct GpuRequirements {
    features: wgpu::Features,
    limits: wgpu::Limits,
}

impl GpuRequirements {
    fn validate(&self, device: &wgpu::Device) -> Result<(), HostError> {
        if !device.features().contains(self.features) || !self.limits.check_limits(&device.limits())
        {
            return Err(gpu_error(
                "shared device does not provide the required features and limits",
            ));
        }
        Ok(())
    }

    fn descriptor(&self) -> wgpu::DeviceDescriptor<'static> {
        wgpu::DeviceDescriptor {
            required_features: self.features,
            required_limits: self.limits.clone(),
            ..Default::default()
        }
    }
}

impl SharedGpuConfig {
    fn requirements(&self) -> GpuRequirements {
        GpuRequirements {
            features: self.required_features,
            limits: self.required_limits.clone(),
        }
    }
}

#[derive(Debug)]
pub(super) enum GpuOwnership {
    Owned(GpuRequirements),
    External {
        requirements: GpuRequirements,
        startup: Option<Box<SharedGpuConfig>>,
    },
}

impl GpuOwnership {
    pub(super) fn external(config: SharedGpuConfig) -> Result<Self, HostError> {
        let requirements = config.requirements();
        requirements.validate(&config.device)?;
        Ok(Self::External {
            requirements,
            startup: Some(Box::new(config)),
        })
    }

    pub(super) fn initial_instance(&self) -> wgpu::Instance {
        match self {
            Self::Owned(_) => wgpu::Instance::default(),
            Self::External { startup, .. } => startup
                .as_ref()
                .expect("external startup GPU")
                .instance
                .clone(),
        }
    }

    fn startup_errors(&self) -> Option<&Arc<DeviceErrorState>> {
        match self {
            Self::Owned(_) => None,
            Self::External { startup, .. } => Some(&startup.as_ref()?.errors),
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
    pub(super) submissions: WindowSubmissions,
}

#[derive(Debug, Default)]
pub(super) struct WindowSubmissions(u64);

impl WindowSubmissions {
    pub(super) fn submit(
        &mut self,
        queue: &wgpu::Queue,
        frame: wgpu::CommandBuffer,
    ) -> wgpu::SubmissionIndex {
        let index = queue.submit([frame]);
        self.0 += 1;
        index
    }
}

impl Drop for SharedGpuContext {
    fn drop(&mut self) {
        self.errors.lock_status().wake = None;
    }
}

impl SharedGpuContext {
    fn request(
        instance: &wgpu::Instance,
        surface: Option<&wgpu::Surface<'_>>,
        requirements: &GpuRequirements,
        prefer_hardware: bool,
    ) -> Result<Self, HostError> {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: surface,
            power_preference: if prefer_hardware {
                wgpu::PowerPreference::LowPower
            } else {
                wgpu::PowerPreference::default()
            },
            ..Default::default()
        }))
        .map_err(gpu_error)?;
        if prefer_hardware && adapter.get_info().device_type == wgpu::DeviceType::Cpu {
            return Err(gpu_error("no compatible hardware adapter"));
        }
        let (device, queue) =
            pollster::block_on(adapter.request_device(&requirements.descriptor()))
                .map_err(gpu_error)?;
        let errors = Arc::new(DeviceErrorState::default());
        errors.install(&device);
        Self::from_device(adapter, device, queue, errors)?
            .ok_or_else(|| gpu_error("device lost before renderer initialization"))
    }

    fn from_shared(config: &SharedGpuConfig) -> Result<Option<Self>, HostError> {
        Self::from_device(
            config.adapter.clone(),
            config.device.clone(),
            config.queue.clone(),
            Arc::clone(&config.errors),
        )
    }

    fn from_device(
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
        errors: Arc<DeviceErrorState>,
    ) -> Result<Option<Self>, HostError> {
        let Some(mut renderer) = errors
            .if_live(|| WgpuUiRenderer::new(&device, &adapter))
            .transpose()
            .map_err(gpu_error)?
        else {
            return Ok(None);
        };
        renderer.set_gamma(GammaParams::platform_default());
        Ok(Some(Self {
            renderer,
            device,
            queue,
            adapter,
            errors,
            submissions: WindowSubmissions::default(),
        }))
    }

    pub fn adapter(&self) -> &wgpu::Adapter {
        &self.adapter
    }

    /// Number of native window submissions made by the host on this device.
    pub fn window_submissions(&self) -> u64 {
        self.submissions.0
    }
}

const GPU_RECOVERY_ATTEMPTS: u8 = 4;
const GPU_RETRY_DELAY: Duration = Duration::from_millis(250);
const GPU_STABLE_PERIOD: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct GpuRecovery {
    pending: Option<(Arc<DeviceErrorState>, Instant)>,
    attempts: u8,
    recovered_at: Option<Instant>,
}

impl GpuRecovery {
    pub(super) fn begin(
        &mut self,
        device: Arc<DeviceErrorState>,
        now: Instant,
        reason: &str,
    ) -> Result<(), HostError> {
        if self
            .recovered_at
            .take()
            .is_some_and(|at| now.saturating_duration_since(at) >= GPU_STABLE_PERIOD)
        {
            self.attempts = 0;
        }
        self.schedule(device, now, reason)
    }

    pub(super) fn schedule(
        &mut self,
        device: Arc<DeviceErrorState>,
        now: Instant,
        reason: &str,
    ) -> Result<(), HostError> {
        if self.attempts == GPU_RECOVERY_ATTEMPTS {
            return Err(gpu_error(format!(
                "GPU recovery exhausted after {GPU_RECOVERY_ATTEMPTS} attempts: {reason}"
            )));
        }
        self.pending = Some((device, now + GPU_RETRY_DELAY * (1 << self.attempts)));
        Ok(())
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.pending.as_ref().map(|(_, at)| *at)
    }

    pub(super) fn take_due(&mut self, now: Instant) -> Option<Arc<DeviceErrorState>> {
        let (device, _) = self.pending.take_if(|(_, at)| now >= *at)?;
        self.attempts += 1;
        Some(device)
    }

    pub(super) fn recovered(&mut self, now: Instant) {
        self.recovered_at = Some(now);
    }
}

impl HostSession {
    pub(super) fn prefers_hardware_gpu(&self) -> bool {
        cfg!(feature = "backend-cpu")
            && self.config.backend == HostBackend::Auto
            && matches!(&self.gpu_ownership, GpuOwnership::Owned(_))
    }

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
    ) -> Result<(), HostError> {
        let Some(instance) = &self.instance else {
            return Ok(());
        };
        if self.gpu.is_some() || self.lost_gpu().is_some() {
            return Ok(());
        }
        let prefer_hardware = self.prefers_hardware_gpu();
        let gpu = match &mut self.gpu_ownership {
            GpuOwnership::Owned(requirements) => {
                SharedGpuContext::request(instance, surface, requirements, prefer_hardware)?
            }
            GpuOwnership::External { startup, .. } => {
                let config = startup
                    .as_ref()
                    .ok_or_else(|| gpu_error("engine startup GPU is unavailable"))?;
                let Some(gpu) = SharedGpuContext::from_shared(config)? else {
                    return Ok(());
                };
                *startup = None;
                gpu
            }
        };
        self.install_gpu(gpu);
        Ok(())
    }

    pub(super) fn lost_gpu(&self) -> Option<&Arc<DeviceErrorState>> {
        self.gpu
            .as_ref()
            .map(|gpu| &gpu.errors)
            .or_else(|| self.gpu_ownership.startup_errors())
            .filter(|errors| errors.is_lost())
    }

    fn install_gpu(&mut self, gpu: SharedGpuContext) {
        if let Some(wake) = self.proxy.clone() {
            gpu.errors.attach(wake);
        }
        self.gpu = Some(gpu);
    }

    pub(super) fn recover_gpu(
        &mut self,
        app: &mut impl HostApp,
        lost: &DeviceErrorState,
    ) -> Result<(), HostError> {
        self.recovery_observer = None;
        // Release every swapchain and device-scoped resource before creating any replacement.
        for window in self.windows.values_mut() {
            window.gpu = None;
        }
        #[cfg(feature = "vello")]
        {
            self.vectors = None;
        }
        self.gpu = None;
        self.instance = None;

        let (instance, shared) = match &mut self.gpu_ownership {
            GpuOwnership::Owned(_) => (wgpu::Instance::default(), None),
            GpuOwnership::External {
                requirements,
                startup,
            } => {
                *startup = None;
                let config = app
                    .recover_shared_gpu(lost)
                    .ok_or_else(|| gpu_error("engine replacement GPU is unavailable"))?;
                if let Some(wake) = self.proxy.clone() {
                    config.errors.attach(wake);
                }
                self.recovery_observer = Some(Arc::clone(&config.errors));
                config.requirements().validate(&config.device)?;
                requirements.validate(&config.device)?;
                if config.errors.is_lost() {
                    return Err(gpu_error("engine replacement device is already lost"));
                }
                (config.instance.clone(), Some(config))
            }
        };
        let surfaces = self
            .windows
            .iter()
            .filter(|(_, window)| !window.retiring)
            .map(|(&id, window)| {
                instance
                    .create_surface(Arc::clone(&window.window))
                    .map(|surface| (id, window.window.inner_size(), surface, window.options))
                    .map_err(gpu_error)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut gpu = match (&self.gpu_ownership, &shared) {
            (GpuOwnership::Owned(requirements), _) => SharedGpuContext::request(
                &instance,
                surfaces.first().map(|(_, _, surface, _)| surface),
                requirements,
                false,
            )?,
            (GpuOwnership::External { .. }, config) => config
                .as_ref()
                .map(SharedGpuContext::from_shared)
                .transpose()?
                .flatten()
                .ok_or_else(|| gpu_error("engine replacement device is already lost"))?,
        };
        let windows = surfaces
            .into_iter()
            .map(|(id, size, surface, options)| {
                let graphics = WindowGpu::new(surface, &gpu, size, options)?
                    .ok_or_else(|| gpu_error("replacement GPU lost while configuring windows"))?;
                Ok((id, size, graphics))
            })
            .collect::<Result<Vec<_>, HostError>>()?;
        if gpu.errors.is_lost() {
            return Err(gpu_error("replacement GPU lost before recovery completed"));
        }
        #[cfg(feature = "vello")]
        let vectors = fret_wgpu::VelloLayerRenderer::new(&gpu.device, &gpu.queue);
        app.on_gpu_recovered(&mut gpu);
        if gpu.errors.is_lost() {
            return Err(gpu_error(
                "replacement GPU lost during rebuild of application resources",
            ));
        }
        for (id, size, graphics) in windows {
            self.windows
                .get_mut(&id)
                .expect("configured window")
                .install_gpu(graphics, size);
        }
        self.instance = Some(instance);
        #[cfg(feature = "vello")]
        {
            self.vectors = Some(vectors);
        }
        self.install_gpu(gpu);
        self.recovery_observer = None;
        Ok(())
    }
}

records! {
    #[cfg(feature = "vello")]
    #[derive(Debug)]
    pub struct VectorFrame<'a, 'r> {
        prepass: &'a mut fret_wgpu::VelloPrepass<'r>,
        encoder: &'a mut wgpu::CommandEncoder, pub screen: UiSurface,
        validation: Option<(&'a wgpu::Device, &'a mut Option<wgpu::ErrorScopeGuard>)>,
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
            validation: None,
        }
    }

    pub(super) fn with_validation(
        mut self,
        device: &'a wgpu::Device,
        scope: &'a mut Option<wgpu::ErrorScopeGuard>,
    ) -> Self {
        self.validation = Some((device, scope));
        self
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
        if self
            .prepass
            .needs_render(layer, revision, [scene.width(), scene.height()], options)
            && let Some((device, validation)) = &mut self.validation
        {
            validation
                .get_or_insert_with(|| device.push_error_scope(wgpu::ErrorFilter::Validation));
        }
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
