use std::sync::Arc;

#[cfg(feature = "vello")]
use fret_render::TextureId;

#[cfg(feature = "vello")]
pub use crate::surface::VectorFrame;
pub use crate::surface::{DeviceErrorState, SharedGpuConfig, SharedGpuContext};
pub(super) use crate::surface::{GpuOwnership, GpuRecovery};

use super::window::WindowGpu;
use super::{HostApp, HostBackend, HostError, HostEvent, HostEventProxy, HostSession};

fn observe_gpu(proxy: Option<&HostEventProxy>, errors: &Arc<DeviceErrorState>) {
    if let Some(proxy) = proxy.cloned() {
        errors.attach(Arc::new(move |device, error, lost| {
            let _ = proxy.send_event(HostEvent::GpuError {
                device,
                error,
                lost,
            });
        }));
    }
}

impl HostSession {
    pub(super) fn prefers_hardware_gpu(&self) -> bool {
        cfg!(feature = "backend-cpu")
            && self.config.backend == HostBackend::Auto
            && matches!(&self.rendering.gpu_ownership, GpuOwnership::Owned(_))
    }

    /// Evicts a host-owned vector layer and its texture registration. Remove UI references
    /// to this ID before preparing that surface again.
    #[cfg(feature = "vello")]
    #[must_use]
    pub fn remove_vello_layer(&mut self, texture: TextureId) -> bool {
        if !self
            .rendering
            .vectors
            .as_mut()
            .is_some_and(|layers| layers.remove(fret_wgpu::VelloLayerId(texture.0)))
        {
            return false;
        }
        if let Some(gpu) = &mut self.rendering.gpu {
            let _ = gpu.renderer.unregister_external_texture(texture);
        }
        true
    }

    pub(super) fn ensure_gpu(
        &mut self,
        surface: Option<&wgpu::Surface<'_>>,
    ) -> Result<(), HostError> {
        let prefer_hardware = self.prefers_hardware_gpu();
        if self.rendering.ensure_gpu(surface, prefer_hardware)?
            && let Some(gpu) = &self.rendering.gpu
        {
            observe_gpu(self.proxy.as_ref(), &gpu.errors);
        }
        Ok(())
    }

    pub(super) fn lost_gpu(&self) -> Option<&Arc<DeviceErrorState>> {
        self.rendering.lost_gpu()
    }

    fn install_gpu(&mut self, gpu: SharedGpuContext) {
        observe_gpu(self.proxy.as_ref(), &gpu.errors);
        self.rendering.gpu = Some(gpu);
    }

    pub(super) fn recover_gpu(
        &mut self,
        app: &mut impl HostApp,
        lost: &DeviceErrorState,
    ) -> Result<(), HostError> {
        self.rebuild_gpu(app, Some(lost))
    }

    pub(super) fn suspend_graphics(&mut self, app: &mut impl HostApp) {
        if self.config.backend == HostBackend::Cpu || self.rendering.gpu_suspended {
            return;
        }
        #[cfg(feature = "backend-cpu")]
        if self.rendering.cpu.is_some() {
            return;
        }
        self.rendering.gpu_suspended = true;
        self.release_gpu(true);
        app.purge_gpu_resources();
    }

    pub(super) fn resume_graphics(&mut self, app: &mut impl HostApp) -> Result<(), HostError> {
        if !self.rendering.gpu_suspended {
            return Ok(());
        }
        let lost = self.lost_gpu().cloned();
        self.rebuild_gpu(app, lost.as_deref())?;
        self.rendering.gpu_suspended = false;
        Ok(())
    }

    fn release_gpu(&mut self, preserve_external_device: bool) {
        // Release every swapchain and device-scoped resource before creating any replacement.
        for window in self.windows.values_mut() {
            window.gpu = None;
            window.frame = None;
        }
        self.rendering.release_gpu(preserve_external_device);
    }

    fn rebuild_gpu(
        &mut self,
        app: &mut impl HostApp,
        lost: Option<&DeviceErrorState>,
    ) -> Result<(), HostError> {
        self.rendering.recovery_observer = None;
        self.release_gpu(lost.is_none());

        let (instance, shared) = match &mut self.rendering.gpu_ownership {
            GpuOwnership::Owned(_) => (wgpu::Instance::default(), None),
            GpuOwnership::External {
                requirements,
                startup,
            } => {
                if let Some(lost) = lost {
                    let config = app
                        .recover_shared_gpu(lost)
                        .ok_or_else(|| gpu_error("engine replacement GPU is unavailable"))?;
                    *startup = Some(Box::new(config));
                }
                let config = startup
                    .as_ref()
                    .ok_or_else(|| gpu_error("engine resume GPU is unavailable"))?;
                observe_gpu(self.proxy.as_ref(), &config.errors);
                self.rendering.recovery_observer = Some(Arc::clone(&config.errors));
                config.requirements().validate(&config.device)?;
                requirements.validate(&config.device)?;
                if config.errors.is_lost() {
                    return Err(gpu_error("engine replacement device is already lost"));
                }
                (config.instance.clone(), Some(config.as_ref()))
            }
        };
        let surfaces = self
            .windows
            .iter()
            .filter(|(_, window)| !window.retiring)
            .map(|(&id, window)| {
                crate::surface::create_surface(&instance, Arc::clone(&window.window))
                    .map(|surface| (id, window.window.surface_size(), surface, window.options))
                    .map_err(HostError::from)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut gpu = if let Some(config) = shared {
            SharedGpuContext::from_shared(config)?
                .ok_or_else(|| gpu_error("engine replacement device is already lost"))?
        } else if let GpuOwnership::Owned(requirements) = &self.rendering.gpu_ownership {
            SharedGpuContext::request(
                &instance,
                surfaces.first().map(|(_, _, surface, _)| surface),
                requirements,
                false,
            )?
        } else {
            unreachable!("engine device supplied above")
        };
        let windows = surfaces
            .into_iter()
            .map(|(id, size, surface, options)| {
                let graphics = WindowGpu::new(surface, &gpu, size.into(), options.gpu())?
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
            app.purge_gpu_resources();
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
        self.rendering.instance = Some(instance);
        #[cfg(feature = "vello")]
        {
            self.rendering.vectors = Some(vectors);
        }
        if let GpuOwnership::External { startup, .. } = &mut self.rendering.gpu_ownership {
            *startup = None;
        }
        self.install_gpu(gpu);
        self.rendering.recovery_observer = None;
        Ok(())
    }
}

pub(super) fn gpu_error(error: impl std::fmt::Display) -> HostError {
    HostError::Gpu(error.to_string())
}

#[cfg(test)]
#[path = "../../tests/support/gpu_recovery.rs"]
mod tests;
