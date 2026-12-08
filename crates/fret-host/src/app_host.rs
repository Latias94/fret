use std::fmt;

use fret_data::frame::PublishedAction;

use crate::session::HostedSurface;
use crate::{
    FontPolicy, HostApp, HostCommand, HostConfig, HostError, HostSession, PresentGear, SurfaceId,
    TextureUploads,
};
#[cfg(feature = "backend-wgpu")]
use crate::{RenderSlotContext, RenderSlots};

/// App services available while handling a published action.
pub struct ActionContext<'a> {
    pub surface: SurfaceId,
    pub ui: &'a mut HostedSurface,
    pub(crate) textures: &'a mut TextureUploads,
    pub(crate) commands: &'a mut Vec<HostCommand>,
}

impl fmt::Debug for ActionContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActionContext")
            .field("surface", &self.surface)
            .finish_non_exhaustive()
    }
}

impl ActionContext<'_> {
    /// Updates shared pixel resources before the next presentation.
    pub fn textures(&mut self) -> &mut TextureUploads {
        self.textures
    }

    pub fn command(&mut self, command: HostCommand) {
        self.commands.push(command);
    }
}

pub(crate) type ActionHandler = Box<dyn FnMut(&mut ActionContext<'_>, &PublishedAction)>;

/// Entry point for a standalone Fret application.
///
/// ```no_run
/// use fret_core::{NodeKind, NodeStyle, UiTree};
/// use fret_host::{AppHost, FontPolicy, HostConfig, PresentGear, session::HostedSurface};
///
/// # fn run() -> Result<(), fret_host::HostError> {
/// let mut tree = UiTree::new();
/// let root = tree.spawn(NodeKind::Box, NodeStyle::default());
/// let ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
/// AppHost::new(HostConfig::new("Workbench", 960, 600), ui)
///     .with_fonts(FontPolicy::SystemFallback)
///     .with_present_gear(PresentGear::ReactiveDemand)
///     .on_action(|ctx, _| {
///         let _ = ctx.textures().upload_rgba8(fret_render::TextureId(1), 1, 1, &[255; 4]);
///     })
///     .run(())
/// # }
/// ```
pub struct AppHost {
    config: HostConfig,
    primary: Box<HostedSurface>,
    fonts: FontPolicy,
    driver: crate::HostSessionDriver,
    on_action: Option<ActionHandler>,
    #[cfg(feature = "backend-wgpu")]
    slots: RenderSlots,
}

impl fmt::Debug for AppHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppHost")
            .field("config", &self.config)
            .field("fonts", &self.fonts)
            .field("driver", &self.driver)
            .finish_non_exhaustive()
    }
}

impl AppHost {
    pub fn new(config: HostConfig, primary: impl Into<Box<HostedSurface>>) -> Self {
        Self {
            config,
            primary: primary.into(),
            fonts: FontPolicy::default(),
            driver: Default::default(),
            on_action: None,
            #[cfg(feature = "backend-wgpu")]
            slots: RenderSlots::default(),
        }
    }

    pub fn with_fonts(mut self, policy: FontPolicy) -> Self {
        self.fonts = policy;
        self
    }

    pub fn with_present_gear(mut self, gear: PresentGear) -> Self {
        self.driver.set_present_gear(gear);
        self
    }

    pub fn with_surface_gear(mut self, surface: SurfaceId, gear: PresentGear) -> Self {
        self.driver.set_surface_gear(surface, gear);
        self
    }

    pub fn with_blackbox(mut self) -> Self {
        self.driver.enable_blackbox();
        self
    }

    /// Binds a GPU draw to a retained slot with the ID returned by [`crate::render_slot_id`].
    #[cfg(feature = "backend-wgpu")]
    pub fn bind_render_slot(
        mut self,
        name: &str,
        render: impl for<'pass> FnMut(RenderSlotContext<'_>, &mut wgpu::RenderPass<'pass>) + 'static,
    ) -> Self {
        self.slots.bind(name, render);
        self
    }

    /// Sends a named slot's placement to [`HostApp::compositor_layers`].
    #[cfg(feature = "backend-wgpu")]
    pub fn bind_compositor_plane(mut self, name: &str) -> Self {
        self.slots
            .bind_compositor_plane(crate::render_slot_id(name));
        self
    }

    /// Handles published actions left after `HostApp::on_actions` claims its batch items.
    pub fn on_action(
        mut self,
        handle: impl FnMut(&mut ActionContext<'_>, &PublishedAction) + 'static,
    ) -> Self {
        self.on_action = Some(Box::new(handle));
        self
    }

    /// Runs with an application-provided model, or `()` for a closure-only application.
    pub fn run(self, app: impl HostApp + 'static) -> Result<(), HostError> {
        self.into_session().run(app)
    }

    fn into_session(self) -> HostSession {
        let mut shell = HostSession::new_with_fonts(self.config, self.primary, self.fonts);
        shell.install_app_hooks(
            self.driver,
            self.on_action,
            #[cfg(feature = "backend-wgpu")]
            self.slots,
        );
        shell
    }
}

#[cfg(test)]
mod tests {
    use fret_core::{NodeKind, NodeStyle, UiTree};

    use super::*;

    #[test]
    fn builder_installs_hooks_and_per_surface_gear_before_startup() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
        let mut config = HostConfig::new("Workbench", 960, 600);
        config.backend = crate::HostBackend::Cpu;
        let idle = SurfaceId(2);
        let builder = AppHost::new(config, ui);
        assert_eq!(
            builder.driver.present_gear(SurfaceId::ROOT),
            PresentGear::ReactiveDemand
        );

        let builder = builder
            .with_fonts(FontPolicy::BundledOnly)
            .with_present_gear(PresentGear::ContinuousSim)
            .with_surface_gear(idle, PresentGear::ReactiveDemand)
            .with_blackbox()
            .on_action(|_, _| {});
        #[cfg(feature = "backend-wgpu")]
        let builder = builder.bind_render_slot("viewport", |_, _| {});

        let mut host = builder.into_session();
        assert_eq!(
            host.text_cache_mut().has_fonts(),
            cfg!(feature = "bundled-fonts")
        );
        assert!(host.driver_mut().continues(SurfaceId::ROOT, true, false));
        assert!(!host.driver_mut().continues(idle, true, true));
        #[cfg(feature = "backend-wgpu")]
        {
            let mut list = fret_render::DrawList::new();
            list.push(fret_render::DrawCmd::RenderSlot {
                id: crate::render_slot_id("viewport"),
                bounds: fret_render::Rect::new(0.0, 0.0, 32.0, 24.0),
            });
            assert!(host.render_slots().has_active(&list));
        }
    }
}
