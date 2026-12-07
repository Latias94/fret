use std::fmt;
use std::sync::Arc;

use fret_cpu::{CpuFrameStats, CpuUiRenderer};
use fret_render::Color;
use winit::event_loop::OwnedDisplayHandle;
use winit::window::Window;

use crate::cpu::PresentFrame;
use crate::{CpuPresentError, CpuPresenter};

use super::SurfacePaintIdentity;

/// Software renderer and resource cache shared by the session's windows.
pub struct SharedCpuContext {
    renderer: CpuUiRenderer,
    display: softbuffer::Context<OwnedDisplayHandle>,
    generation: u64,
}

impl fmt::Debug for SharedCpuContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedCpuContext").finish_non_exhaustive()
    }
}

impl SharedCpuContext {
    pub(super) fn new(display: OwnedDisplayHandle) -> Result<Self, CpuPresentError> {
        Ok(Self {
            display: softbuffer::Context::new(display)?,
            renderer: CpuUiRenderer::new(),
            generation: 0,
        })
    }

    /// Configures the renderer or updates shared resources, such as sprite textures.
    /// This invalidates each window's pixels on its next frame. Request affected sibling
    /// frames through [`super::FrameRequests`] when resources are shared across windows.
    pub fn renderer_mut(&mut self) -> &mut CpuUiRenderer {
        self.generation = self.generation.wrapping_add(1);
        &mut self.renderer
    }

    pub(super) fn create_window(
        &self,
        window: Arc<dyn Window>,
    ) -> Result<WindowCpu, CpuPresentError> {
        Ok(WindowCpu {
            presenter: CpuPresenter::with_display(&self.display, window)?,
            presented: None,
        })
    }
}

pub(super) struct WindowCpu {
    presenter: CpuPresenter,
    presented: Option<(Option<SurfacePaintIdentity>, u64)>,
}

impl WindowCpu {
    pub(super) fn invalidate(&mut self) {
        self.presenter.invalidate();
        self.presented = None;
    }

    pub(super) fn present(
        &mut self,
        cpu: &mut SharedCpuContext,
        identity: Option<SurfacePaintIdentity>,
        clear_color: Color,
        frame: PresentFrame<'_>,
        can_present: impl FnOnce() -> bool,
    ) -> Result<Option<CpuFrameStats>, CpuPresentError> {
        let stamp = (identity, cpu.generation);
        if self.presented != Some(stamp) {
            self.invalidate();
        }
        cpu.renderer.set_clear_color(clear_color);
        let stats = self
            .presenter
            .present_if(&mut cpu.renderer, frame, can_present)?;
        if stats.is_some() {
            self.presented = Some(stamp);
        }
        Ok(stats)
    }
}
