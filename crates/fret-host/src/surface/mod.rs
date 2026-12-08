//! Shared backend resources and per-presentation attachments, independent of the desktop shell.

#[cfg(feature = "backend-cpu")]
mod cpu;
#[cfg(feature = "backend-wgpu")]
mod gpu;
#[cfg(feature = "backend-wgpu")]
mod slots;
#[cfg(feature = "backend-wgpu")]
mod swapchain;
mod textures;

#[cfg(feature = "backend-wgpu")]
pub(crate) use slots::CompositorFrame;
#[cfg(feature = "backend-wgpu")]
pub use slots::{CompositorLayerPlacement, RenderSlotContext, RenderSlots, render_slot_id};
#[cfg(feature = "backend-wgpu")]
pub(crate) use textures::GpuTextureCache;
pub use textures::{TextureUploadError, TextureUploads};

#[cfg(feature = "backend-cpu")]
pub use cpu::SharedCpuContext;
#[cfg(feature = "vello")]
pub use gpu::VectorFrame;
#[cfg(feature = "backend-wgpu")]
pub use gpu::{DeviceErrorState, SharedGpuConfig, SharedGpuContext};
#[cfg(feature = "backend-wgpu")]
pub use swapchain::DisplayColor;

#[cfg(all(test, feature = "backend-wgpu"))]
pub(crate) use gpu::{GPU_RECOVERY_ATTEMPTS, GPU_RETRY_DELAY, GPU_STABLE_PERIOD};
#[cfg(feature = "backend-wgpu")]
pub(crate) use gpu::{GpuOwnership, GpuRecovery};
#[cfg(feature = "backend-wgpu")]
pub(crate) use swapchain::{GpuOptions, WindowGpu};
#[cfg(all(test, feature = "backend-wgpu"))]
pub(crate) use swapchain::{config_from_capabilities, native_pass, window_clear};

/// Device-scoped caches shared by all the native presentations of a session.
/// Each attachment retains its own pass state and can be removed independently.
#[derive(Default)]
pub(crate) struct SurfaceRuntime {
    pub(crate) uploads: TextureUploads,
    #[cfg(feature = "backend-wgpu")]
    pub(crate) slots: RenderSlots,
    #[cfg(feature = "backend-wgpu")]
    pub(crate) gpu_suspended: bool,
    #[cfg(feature = "backend-wgpu")]
    pub(crate) instance: Option<wgpu::Instance>,
    #[cfg(feature = "backend-wgpu")]
    pub(crate) gpu: Option<SharedGpuContext>,
    #[cfg(feature = "backend-wgpu")]
    pub(crate) gpu_ownership: GpuOwnership,
    #[cfg(feature = "backend-wgpu")]
    pub(crate) recovery_observer: Option<std::sync::Arc<DeviceErrorState>>,
    #[cfg(feature = "vello")]
    pub(crate) vectors: Option<fret_wgpu::VelloLayerRenderer>,
    #[cfg(feature = "backend-cpu")]
    pub(crate) cpu: Option<SharedCpuContext>,
}

#[cfg(feature = "backend-wgpu")]
impl SurfaceRuntime {
    pub(crate) fn with_gpu(backend: crate::HostBackend, gpu_ownership: GpuOwnership) -> Self {
        Self {
            instance: if backend == crate::HostBackend::Cpu {
                None
            } else {
                gpu_ownership.initial_instance()
            },
            gpu_ownership,
            ..Default::default()
        }
    }

    pub(crate) fn ensure_gpu(
        &mut self,
        surface: Option<&wgpu::Surface<'_>>,
        prefer_hardware: bool,
    ) -> Result<bool, GpuError> {
        let Some(instance) = &self.instance else {
            return Ok(false);
        };
        if self.gpu.is_some() || self.lost_gpu().is_some() {
            return Ok(false);
        }
        let gpu = match &mut self.gpu_ownership {
            GpuOwnership::Owned(requirements) => {
                SharedGpuContext::request(instance, surface, requirements, prefer_hardware)?
            }
            GpuOwnership::External { startup, .. } => {
                let config = startup
                    .as_ref()
                    .ok_or_else(|| gpu_error("engine startup GPU is unavailable"))?;
                let Some(gpu) = SharedGpuContext::from_shared(config)? else {
                    return Ok(false);
                };
                *startup = None;
                gpu
            }
        };
        self.gpu = Some(gpu);
        Ok(true)
    }

    pub(crate) fn lost_gpu(&self) -> Option<&std::sync::Arc<DeviceErrorState>> {
        self.gpu
            .as_ref()
            .map(|gpu| &gpu.errors)
            .or_else(|| self.gpu_ownership.startup_errors())
            .filter(|errors| errors.is_lost())
    }

    pub(crate) fn release_gpu(&mut self, preserve_external_device: bool) {
        if preserve_external_device && let (Some(instance), Some(gpu)) = (&self.instance, &self.gpu)
        {
            self.gpu_ownership.retain_external_device(instance, gpu);
        }
        #[cfg(feature = "vello")]
        {
            self.vectors = None;
        }
        self.gpu = None;
        self.instance = None;
    }
}

#[cfg(feature = "backend-wgpu")]
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct GpuError(pub(crate) String);

#[cfg(feature = "backend-wgpu")]
fn gpu_error(error: impl std::fmt::Display) -> GpuError {
    GpuError(error.to_string())
}

#[cfg(feature = "backend-wgpu")]
pub(crate) fn create_surface(
    instance: &wgpu::Instance,
    target: impl raw_window_handle::HasWindowHandle
    + raw_window_handle::HasDisplayHandle
    + Send
    + Sync
    + 'static,
) -> Result<wgpu::Surface<'static>, GpuError> {
    instance.create_surface(target).map_err(gpu_error)
}
