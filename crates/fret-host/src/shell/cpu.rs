use std::sync::Arc;

use fret_cpu::CpuFrameStats;
use fret_render::Color;
use winit::event_loop::OwnedDisplayHandle;
use winit::window::Window;

use crate::cpu::PresentFrame;
use crate::{CpuPresentError, CpuPresenter};

use super::SurfacePaintIdentity;

pub use crate::surface::SharedCpuContext;

pub(super) struct WindowCpu {
    presenter: CpuPresenter,
    presented: Option<(Option<SurfacePaintIdentity>, u64)>,
}

impl WindowCpu {
    pub(super) fn new(
        display: &softbuffer::Context<OwnedDisplayHandle>,
        window: Arc<dyn Window>,
    ) -> Result<Self, CpuPresentError> {
        Ok(Self {
            presenter: CpuPresenter::with_display(display, window)?,
            presented: None,
        })
    }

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
