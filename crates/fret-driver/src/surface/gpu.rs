use crate::driver_core::Instant;

#[cfg(not(target_arch = "wasm32"))]
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

#[cfg(feature = "vello")]
use fret_render::{TextureId, UiSurface, UvRect};
use fret_wgpu::{GammaParams, WgpuUiRenderer};

use super::{GpuError, TextureUploadError, TextureUploads, gpu_error, textures::GpuTextureCache};

type DeviceWake = dyn Fn(Arc<DeviceErrorState>, Arc<str>, bool) + Send + Sync;

#[derive(Default)]
struct DeviceStatus {
    latest: Option<Arc<str>>,
    pending: Option<(Arc<str>, bool)>,
    wake: Option<Arc<DeviceWake>>,
}

impl std::fmt::Debug for DeviceStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceStatus").finish_non_exhaustive()
    }
}

/// A per-device observer shared between the native host and an embedding engine.
#[derive(Default)]
pub struct DeviceErrorState {
    lost: AtomicBool,
    status: Mutex<DeviceStatus>,
}

impl std::fmt::Debug for DeviceErrorState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceErrorState")
            .field("lost", &self.is_lost())
            .finish_non_exhaustive()
    }
}

impl DeviceErrorState {
    pub fn latest(&self) -> Option<Arc<str>> {
        self.lock_status().latest.clone()
    }

    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    pub fn if_live<T>(&self, operation: impl FnOnce() -> T) -> Option<T> {
        (!self.is_lost()).then(operation)
    }

    /// Forward an uncaptured error from the device's existing error fan-out.
    pub fn report_error(self: &Arc<Self>, error: impl Into<Arc<str>>) {
        self.report(error.into(), false);
    }

    /// Forward the terminal device callback. Explicit destruction does not schedule recovery.
    pub fn report_loss(self: &Arc<Self>, reason: wgpu::DeviceLostReason, message: &str) {
        if reason == wgpu::DeviceLostReason::Destroyed {
            let mut status = self.lock_status();
            self.lost.store(true, Ordering::Release);
            status.pending = None;
        } else {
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
            wake(Arc::clone(self), error, lost);
        } else {
            status.pending = Some((error, lost));
        }
    }

    pub fn attach(self: &Arc<Self>, wake: Arc<DeviceWake>) {
        let mut status = self.lock_status();
        status.wake = Some(wake.clone());
        let pending = status.pending.take();
        drop(status);
        if let Some((error, lost)) = pending {
            wake(Arc::clone(self), error, lost);
        }
    }

    fn lock_status(&self) -> MutexGuard<'_, DeviceStatus> {
        self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(not(target_arch = "wasm32"))]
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

pub(super) async fn checked_surface_configuration(
    device: &wgpu::Device,
    errors: &Arc<DeviceErrorState>,
    configure: impl FnOnce(),
) -> Result<bool, GpuError> {
    if errors.is_lost() {
        return Ok(false);
    }
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    configure();
    let validation = validation.pop();
    let memory = memory.pop();
    let internal = internal.pop();
    let error = memory.await.or(validation.await).or(internal.await);
    if let Some(error) = error {
        let error_message = format!("surface configuration failed: {error}");
        errors.report_error(error_message.as_str());
        return Err(GpuError(error_message));
    }
    #[cfg(not(target_arch = "wasm32"))]
    if !errors.is_lost() {
        match catch_unwind(AssertUnwindSafe(|| device.poll(wgpu::PollType::Poll))) {
            Ok(result) => {
                result.map_err(gpu_error)?;
            }
            Err(_) if errors.is_lost() => return Ok(false),
            Err(_) => {
                return Err(gpu_error(
                    "device polling failed after surface configuration",
                ));
            }
        }
    }
    Ok(!errors.is_lost())
}

#[test]
fn explicit_destruction_does_not_turn_a_pending_diagnostic_into_recovery() {
    let errors = Arc::new(DeviceErrorState::default());
    errors.report_error("validation failure");
    errors.report_loss(wgpu::DeviceLostReason::Destroyed, "explicit destroy");
    let delivered = Arc::new(AtomicBool::new(false));
    let observed = Arc::clone(&delivered);
    errors.attach(Arc::new(move |_, _, _| {
        observed.store(true, Ordering::Release)
    }));
    assert!(errors.is_lost());
    assert_eq!(errors.latest().as_deref(), Some("validation failure"));
    assert!(!delivered.load(Ordering::Acquire));
}

#[cfg(not(target_arch = "wasm32"))]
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

#[derive(Clone, Debug, Default)]
pub struct GpuRequirements {
    features: wgpu::Features,
    limits: wgpu::Limits,
}

impl GpuRequirements {
    pub fn validate(&self, device: &wgpu::Device) -> Result<(), GpuError> {
        if !device.features().contains(self.features) || !self.limits.check_limits(&device.limits())
        {
            return Err(gpu_error(
                "shared device does not provide the required features and limits",
            ));
        }
        Ok(())
    }

    #[cfg(any(not(target_arch = "wasm32"), test))]
    fn descriptor(&self, backend: wgpu::Backend) -> wgpu::DeviceDescriptor<'static> {
        let mut limits = self.limits.clone();
        if backend == wgpu::Backend::Dx12 {
            // DX12 allocates this descriptor heap up front. Fret does not need
            // the default million live bindings on a standalone device.
            limits.max_non_sampler_bindings = limits.max_non_sampler_bindings.min(65_536);
        }
        wgpu::DeviceDescriptor {
            required_features: self.features,
            required_limits: limits,
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }
    }
}

impl SharedGpuConfig {
    pub fn requirements(&self) -> GpuRequirements {
        GpuRequirements {
            features: self.required_features,
            limits: self.required_limits.clone(),
        }
    }
}

#[derive(Debug)]
pub enum GpuOwnership {
    Owned(GpuRequirements),
    External {
        requirements: GpuRequirements,
        startup: Option<Box<SharedGpuConfig>>,
    },
}

impl Default for GpuOwnership {
    fn default() -> Self {
        Self::Owned(GpuRequirements::default())
    }
}

impl GpuOwnership {
    pub fn external(config: SharedGpuConfig) -> Result<Self, GpuError> {
        let requirements = config.requirements();
        requirements.validate(&config.device)?;
        Ok(Self::External {
            requirements,
            startup: Some(Box::new(config)),
        })
    }

    pub fn initial_instance(&self) -> Option<wgpu::Instance> {
        match self {
            Self::Owned(_) => Some(wgpu::Instance::default()),
            Self::External { startup, .. } => Some(startup.as_ref()?.instance.clone()),
        }
    }

    pub fn startup_errors(&self) -> Option<&Arc<DeviceErrorState>> {
        match self {
            Self::Owned(_) => None,
            Self::External { startup, .. } => Some(&startup.as_ref()?.errors),
        }
    }

    pub fn retain_external_device(&mut self, instance: &wgpu::Instance, gpu: &SharedGpuContext) {
        if let Self::External {
            requirements,
            startup,
        } = self
        {
            *startup = Some(Box::new(SharedGpuConfig {
                instance: instance.clone(),
                adapter: gpu.adapter.clone(),
                device: gpu.device.clone(),
                queue: gpu.queue.clone(),
                required_features: requirements.features,
                required_limits: requirements.limits.clone(),
                errors: Arc::clone(&gpu.errors),
            }));
        }
    }
}

/// Device, renderer, and retained GPU uploads for presentation on a shared queue.
///
/// Apply retained uploads through [`Self::sync_uploads`] before preparing the frame.
///
/// ```compile_fail,E0432
/// use fret_driver::surface::GpuTextureCache;
/// ```
#[derive(Debug)]
pub struct SharedGpuContext {
    /// Device backing the renderer, queue, and synchronized textures.
    pub device: wgpu::Device,
    /// Queue used for texture uploads and frame submission.
    pub queue: wgpu::Queue,
    /// UI renderer for this device and its shared attachments.
    pub renderer: WgpuUiRenderer,
    /// Device-scoped validation and loss observation.
    pub errors: Arc<DeviceErrorState>,
    /// Adapter used to initialize the device and select surface formats.
    pub adapter: wgpu::Adapter,
    /// Presentation submission state for native windows sharing this context.
    pub submissions: WindowSubmissions,
    textures: GpuTextureCache,
}

/// Submission state shared by the windows using one context.
#[derive(Debug, Default)]
pub struct WindowSubmissions(u64);

impl WindowSubmissions {
    /// Submits a completed frame to the device's queue and returns its submission index.
    pub fn submit(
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
    /// Publishes new texture views and queues changed pixels before frame preparation.
    pub fn sync_uploads(&mut self, uploads: &TextureUploads) -> Result<(), TextureUploadError> {
        self.textures
            .sync(uploads, &self.device, &self.queue, &mut self.renderer)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn request(
        instance: &wgpu::Instance,
        surface: Option<&wgpu::Surface<'_>>,
        requirements: &GpuRequirements,
        prefer_hardware: bool,
    ) -> Result<Self, GpuError> {
        #[cfg(target_os = "windows")]
        {
            let mut adapters =
                pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
            adapters.sort_by_key(|adapter| {
                let info = adapter.get_info();
                let backend = match info.backend {
                    wgpu::Backend::Dx12 => 0,
                    wgpu::Backend::Vulkan => 1,
                    _ => 2,
                };
                (is_software_adapter(&info), backend)
            });
            let mut error = gpu_error("no compatible graphics adapter");
            for adapter in adapters {
                if (prefer_hardware && is_software_adapter(&adapter.get_info()))
                    || surface.is_some_and(|surface| !adapter.is_surface_supported(surface))
                {
                    continue;
                }
                match Self::request_device(adapter, requirements) {
                    Ok(gpu) => return Ok(gpu),
                    Err(failed) => error = failed,
                }
            }
            Err(error)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let adapter =
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    compatible_surface: surface,
                    power_preference: if prefer_hardware {
                        wgpu::PowerPreference::LowPower
                    } else {
                        wgpu::PowerPreference::default()
                    },
                    ..Default::default()
                }))
                .map_err(gpu_error)?;
            if prefer_hardware && is_software_adapter(&adapter.get_info()) {
                return Err(gpu_error("no compatible hardware adapter"));
            }
            Self::request_device(adapter, requirements)
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn request_device(
        adapter: wgpu::Adapter,
        requirements: &GpuRequirements,
    ) -> Result<Self, GpuError> {
        let descriptor = requirements.descriptor(adapter.get_info().backend);
        let (device, queue) =
            pollster::block_on(adapter.request_device(&descriptor)).map_err(gpu_error)?;
        let errors = Arc::new(DeviceErrorState::default());
        errors.install(&device);
        Self::from_device(adapter, device, queue, errors)?
            .ok_or_else(|| gpu_error("device lost before renderer initialization"))
    }

    pub fn from_shared(config: &SharedGpuConfig) -> Result<Option<Self>, GpuError> {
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
    ) -> Result<Option<Self>, GpuError> {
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
            textures: Default::default(),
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

#[cfg(not(target_arch = "wasm32"))]
fn is_software_adapter(info: &wgpu::AdapterInfo) -> bool {
    info.device_type == wgpu::DeviceType::Cpu || (info.vendor, info.device) == (0x1414, 0x008c)
}

#[cfg(test)]
#[test]
fn standalone_device_caps_the_dx12_heap_only() {
    let requirements = GpuRequirements::default();
    let dx12 = requirements.descriptor(wgpu::Backend::Dx12);
    assert_eq!(dx12.required_limits.max_non_sampler_bindings, 65_536);
    assert!(matches!(dx12.memory_hints, wgpu::MemoryHints::MemoryUsage));
    assert_eq!(
        requirements
            .descriptor(wgpu::Backend::Vulkan)
            .required_limits,
        requirements.limits
    );
}

pub const GPU_RECOVERY_ATTEMPTS: u8 = 4;
pub const GPU_RETRY_DELAY: Duration = Duration::from_millis(250);
pub const GPU_STABLE_PERIOD: Duration = Duration::from_secs(10);

#[derive(Debug, Default)]
pub struct GpuRecovery {
    pending: Option<(Arc<DeviceErrorState>, Instant)>,
    attempts: u8,
    recovered_at: Option<Instant>,
}

impl GpuRecovery {
    pub fn begin(
        &mut self,
        device: Arc<DeviceErrorState>,
        now: Instant,
        reason: &str,
    ) -> Result<(), GpuError> {
        if self
            .recovered_at
            .take()
            .is_some_and(|at| now.saturating_duration_since(at) >= GPU_STABLE_PERIOD)
        {
            self.attempts = 0;
        }
        self.schedule(device, now, reason)
    }

    pub fn schedule(
        &mut self,
        device: Arc<DeviceErrorState>,
        now: Instant,
        reason: &str,
    ) -> Result<(), GpuError> {
        if self.attempts == GPU_RECOVERY_ATTEMPTS {
            return Err(gpu_error(format!(
                "GPU recovery exhausted after {GPU_RECOVERY_ATTEMPTS} attempts: {reason}"
            )));
        }
        self.pending = Some((device, now + GPU_RETRY_DELAY * (1 << self.attempts)));
        Ok(())
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.pending.as_ref().map(|(_, at)| *at)
    }

    pub fn take_due(&mut self, now: Instant) -> Option<Arc<DeviceErrorState>> {
        let (device, _) = self.pending.take_if(|(_, at)| now >= *at)?;
        self.attempts += 1;
        Some(device)
    }

    pub fn recovered(&mut self, now: Instant) {
        self.recovered_at = Some(now);
    }
}

#[cfg(feature = "vello")]
#[derive(Debug)]
pub struct VectorFrame<'a, 'r> {
    prepass: &'a mut fret_wgpu::VelloPrepass<'r>,
    encoder: &'a mut wgpu::CommandEncoder,
    pub screen: UiSurface,
    validation: Option<(&'a wgpu::Device, &'a mut Option<wgpu::ErrorScopeGuard>)>,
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

    pub fn with_validation(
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
