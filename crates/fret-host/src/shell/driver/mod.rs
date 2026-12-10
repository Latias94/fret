//! Native event-loop orchestration and docking commands.

mod dock_paint;
mod drag;
#[cfg(test)]
mod hostile;
mod input;
mod multiview;
mod redraw;

pub(super) use drag::MouseDrag;
pub(super) use input::DockScroll;

use std::time::Instant;

use accesskit_xplat::WindowEvent as AccessEventKind;
use fret_core::behaviors::KeepLifecycle;
use fret_core::{FrameClockSample, FrameStage, InputEvent, InputResponse, UiCue};
use fret_data::frame::{PublishedAction, SurfaceFrameInput};
use fret_render::DrawList;
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::window::{WindowAttributes, WindowId};

#[cfg(feature = "backend-wgpu")]
use super::gpu::GpuRecovery;
use super::window::{WindowOptions, live_window, window_attributes};
use super::{
    ActiveDocumentPane, ClipboardService, CloseDecision, ClosePlan, CloseReason, HostApp,
    HostCommand, HostError, HostEvent, HostSession, HostedSurface, SurfaceRole, Surfaces,
    restore_surface,
};
use crate::{HostWindowId, SurfaceId};

pub(super) struct Driver<A> {
    pub(super) session: HostSession,
    pub(super) app: A,
    pub(super) check_popup_lifetimes: bool,
    #[cfg(feature = "backend-wgpu")]
    pub(super) gpu_recovery: GpuRecovery,
}

#[derive(Clone, Copy)]
struct ModalInputLock {
    window: HostWindowId,
    pane: Option<SurfaceId>,
}

impl ModalInputLock {
    fn blocks_window(
        self,
        mut window: HostWindowId,
        authorized_popup_owner: impl Fn(HostWindowId) -> Option<(HostWindowId, SurfaceId)>,
    ) -> bool {
        while window != self.window {
            let Some((owner, owner_surface)) = authorized_popup_owner(window) else {
                return true;
            };
            if owner == self.window {
                return self.blocks_pane(owner, Some(owner_surface));
            }
            // A native popup is allocated after its owner.
            if owner >= window {
                return true;
            }
            window = owner;
        }
        false
    }

    fn blocks_pane(self, window: HostWindowId, target: Option<SurfaceId>) -> bool {
        self.window == window && self.pane.is_some_and(|pane| Some(pane) != target)
    }

    fn blocks_target(
        self,
        host: &HostSession,
        window: HostWindowId,
        target: Option<SurfaceId>,
    ) -> bool {
        self.blocks_pane(window, target.or_else(|| host.windows.get(&window)?.active))
            || !host.popup_route_is_live(window)
            || self.blocks_window(window, |window| host.authorized_popup_owner(window))
    }
}

impl HostSession {
    fn surface_has_modal(&self, surface: SurfaceId) -> bool {
        self.surfaces
            .get(&surface)
            .is_some_and(|(ui, _)| ui.tree.active_modal_for(ui.root, ui.root).is_some())
    }

    fn dock_modal_pane(&self) -> Option<SurfaceId> {
        let dock = self.dock.as_ref()?;
        let frame = dock.presented.as_ref()?;
        let active = self.windows.get(&HostWindowId::PRIMARY)?.active;
        active
            .filter(|&surface| dock.placement(surface).is_some() && self.surface_has_modal(surface))
            .or_else(|| {
                frame
                    .surface
                    .panes()
                    .iter()
                    .filter(|pane| dock.is_primary_item(pane.item))
                    .map(|pane| dock.surface(pane.item))
                    .find(|&surface| self.surface_has_modal(surface))
            })
    }

    fn window_modal(&self, id: HostWindowId) -> Option<ModalInputLock> {
        let window = self.windows.get(&id).filter(|window| !window.retiring)?;
        if !self.popup_route_is_live(id) {
            return None;
        }
        let pane = if id == HostWindowId::PRIMARY && self.dock.is_some() {
            Some(self.dock_modal_pane()?)
        } else if window
            .active
            .is_some_and(|surface| self.surface_has_modal(surface))
        {
            None
        } else {
            return None;
        };
        (window.window.is_minimized() != Some(true)).then_some(ModalInputLock { window: id, pane })
    }

    fn modal_input_lock(&mut self) -> Option<ModalInputLock> {
        let lock = self
            .modal_lock_window_id
            .and_then(|id| self.window_modal(id))
            .or_else(|| {
                self.windows
                    .keys()
                    .filter_map(|&id| self.window_modal(id))
                    .min_by_key(|lock| lock.window)
            });
        self.modal_lock_window_id = lock.map(|lock| lock.window);
        lock
    }

    fn modal_blocks_window(&mut self, id: HostWindowId) -> bool {
        !self.window_input_is_live(id)
            || !self.popup_route_is_live(id)
            || self.modal_input_lock().is_some_and(|lock| {
                lock.blocks_window(id, |window| self.authorized_popup_owner(window))
            })
    }

    pub(super) fn modal_blocks_target(
        &mut self,
        id: HostWindowId,
        surface: Option<SurfaceId>,
    ) -> bool {
        !self.window_input_is_live(id)
            || !self.popup_route_is_live(id)
            || self
                .modal_input_lock()
                .is_some_and(|lock| lock.blocks_target(self, id, surface))
    }

    fn window_input_is_live(&self, id: HostWindowId) -> bool {
        self.dock
            .as_ref()
            .is_none_or(|dock| dock.native.route_is_live(id))
    }
}

struct PostPublishHostEffects {
    actions: Vec<PublishedAction>,
    cues: Vec<UiCue>,
    has_settlements: bool,
    error: Option<HostError>,
}

fn publish_host_effects(
    app: &mut impl HostApp,
    surface: SurfaceId,
    ui: &mut HostedSurface,
    response: &mut InputResponse,
    text: &mut fret_core::text::TextLayoutCache,
    frame: Option<(SurfaceFrameInput, FrameClockSample)>,
) -> Result<PostPublishHostEffects, HostError> {
    let frame = frame.map(|(mut input, clock)| {
        input.root = ui.root;
        (input, clock)
    });
    let epoch = frame.map_or_else(
        || ui.next_native_frame_epoch(),
        |(_, clock)| clock.frame_epoch,
    );
    ui.tree
        .flush_diagnostics(epoch, FrameStage::InputArbitration);
    let result = ui.publish_mounts_with_app(surface, text, app, frame);
    if frame.is_none() {
        ui.tree.flush_diagnostics(epoch, FrameStage::Publication);
    }
    let (batch, error) = result?;
    let revision = ui.store.value_revision();
    if error.is_none() {
        let attempts: Vec<_> = ui.tree.drain_dismiss_attempts().collect();
        for attempt in attempts {
            if !ui.tree.is_current_dismiss_attempt(attempt) {
                let _ = ui.tree.resolve_dismiss_attempt(attempt, false);
                continue;
            }
            let accept = app.accept_dismiss_attempt(surface, ui, attempt);
            if accept && ui.controls.manages_dismissal(attempt.root) {
                response.consumed |=
                    ui.controls
                        .dismiss_attempt(&mut ui.tree, &mut ui.store, attempt);
            } else {
                let _ = ui.tree.resolve_dismiss_attempt(attempt, accept);
            }
        }
    }
    for request in batch.confirmations {
        if !request.event().input_is_current(&ui.tree) {
            continue;
        }
        let approved = request.actions().iter().all(|(action, prompt)| {
            app.confirm_authored_action(surface, request.event(), *action, prompt)
        });
        ui.store.resolve_confirmation(&ui.tree, request, approved);
    }
    ui.request_publication_after(revision);
    Ok(PostPublishHostEffects {
        actions: batch.actions,
        cues: ui.tree.drain_cues().collect(),
        has_settlements: !batch.settlements.is_empty(),
        error: error.map(Into::into),
    })
}

fn report_publication_error(
    app: &mut impl HostApp,
    window: HostWindowId,
    ui: &mut HostedSurface,
    response: &mut InputResponse,
    error: &HostError,
) {
    response.suppressed = true;
    response.pointer_lock = ui
        .tree
        .take_pointer_lock_request()
        .or(response.pointer_lock)
        .filter(|lock| !lock);
    app.on_error(window, &error.to_string());
}

pub(super) struct ActionServices<'a> {
    clipboard: &'a mut ClipboardService,
    hooks: Option<(
        &'a mut Option<crate::app_host::ActionHandler>,
        &'a mut crate::TextureUploads,
    )>,
}

impl<'a> From<&'a mut ClipboardService> for ActionServices<'a> {
    fn from(clipboard: &'a mut ClipboardService) -> Self {
        Self {
            clipboard,
            hooks: None,
        }
    }
}

impl<'a>
    From<(
        &'a mut ClipboardService,
        &'a mut Option<crate::app_host::ActionHandler>,
        &'a mut crate::TextureUploads,
    )> for ActionServices<'a>
{
    fn from(
        (clipboard, handler, textures): (
            &'a mut ClipboardService,
            &'a mut Option<crate::app_host::ActionHandler>,
            &'a mut crate::TextureUploads,
        ),
    ) -> Self {
        Self {
            clipboard,
            hooks: Some((handler, textures)),
        }
    }
}

impl ActionServices<'_> {
    fn reborrow(&mut self) -> ActionServices<'_> {
        ActionServices {
            clipboard: self.clipboard,
            hooks: self
                .hooks
                .as_mut()
                .map(|(handler, textures)| (&mut **handler, &mut **textures)),
        }
    }
}

pub(super) fn drain_actions<'a>(
    app: &mut impl HostApp,
    services: impl Into<ActionServices<'a>>,
    (window, surface): (HostWindowId, SurfaceId),
    ui: &mut HostedSurface,
    event: Option<&InputEvent>,
    response: &mut InputResponse,
    text: &mut fret_core::text::TextLayoutCache,
) -> Vec<HostCommand> {
    let effects = match publish_host_effects(app, surface, ui, response, text, None) {
        Ok(effects) => effects,
        Err(error) => {
            report_publication_error(app, window, ui, response, &error);
            return Vec::new();
        }
    };
    let (commands, error) = deliver_host_effects(
        app,
        services.into(),
        surface,
        ui,
        event,
        response,
        text,
        effects,
    );
    if let Some(error) = error {
        report_publication_error(app, window, ui, response, &error);
    }
    response.pointer_lock = ui
        .tree
        .take_pointer_lock_request()
        .or(response.pointer_lock);
    commands
}

#[allow(clippy::too_many_arguments)]
fn deliver_host_effects(
    app: &mut impl HostApp,
    services: ActionServices<'_>,
    surface: SurfaceId,
    ui: &mut HostedSurface,
    event: Option<&InputEvent>,
    response: &mut InputResponse,
    text: &mut fret_core::text::TextLayoutCache,
    effects: PostPublishHostEffects,
) -> (Vec<HostCommand>, Option<HostError>) {
    let PostPublishHostEffects {
        mut actions,
        cues,
        error,
        ..
    } = effects;
    #[cfg(feature = "devtools")]
    let error = error.or(ui
        .inspector_actions(surface, app, event, response, &mut actions)
        .err()
        .map(Into::into));
    ui.delivered_edits.authorize(&mut actions, &ui.tree);
    ui.published_actions = actions;
    response.suppressed |= error.is_some();
    let revision = ui.store.value_revision();
    let mut commands = app.on_actions(surface, ui, event, response, services.clipboard, text);
    let remaining = ui.take_published_actions();
    if let Some((Some(handler), textures)) = services.hooks {
        let mut context = crate::ActionContext {
            surface,
            ui,
            textures,
            commands: &mut commands,
        };
        for item in &remaining {
            handler(&mut context, item);
        }
    } else {
        for item in remaining {
            app.unhandled_published_action(surface, item);
        }
    }
    if !cues.is_empty() {
        #[cfg(feature = "devtools")]
        ui.inspector_cues(&cues);
        app.on_cues(surface, &cues);
    }
    ui.request_publication_after(revision);
    (commands, error)
}

fn preempt_edit_leases(
    app: &mut impl HostApp,
    mut services: ActionServices<'_>,
    (window, surface): (HostWindowId, SurfaceId),
    ui: &mut HostedSurface,
    response: &mut InputResponse,
    text: &mut fret_core::text::TextLayoutCache,
) -> Vec<HostCommand> {
    ui.delivered_edits
        .cancel_input(&mut ui.tree, &mut ui.store, &mut ui.controls, ui.root);
    let mut commands = drain_actions(
        app,
        services.reborrow(),
        (window, surface),
        ui,
        None,
        response,
        text,
    );
    if !ui.delivered_edits.is_empty() {
        let effects = PostPublishHostEffects {
            actions: ui.delivered_edits.cancel_all(),
            cues: Vec::new(),
            has_settlements: false,
            error: None,
        };
        commands.extend(
            deliver_host_effects(app, services, surface, ui, None, response, text, effects).0,
        );
    }
    commands
}

pub(super) fn suspend_surface<'a>(
    app: &mut impl HostApp,
    services: impl Into<ActionServices<'a>>,
    surfaces: &mut Surfaces,
    (window, surface): (HostWindowId, SurfaceId),
    text: &mut fret_core::text::TextLayoutCache,
) -> Vec<HostCommand> {
    let Some((ui, lifecycle)) = surfaces.get_mut(&surface) else {
        return Vec::new();
    };
    let mut services = services.into();
    let mut commands = Vec::new();
    if ui.tree.has_pending_drag_events() {
        commands.extend(drain_actions(
            app,
            services.reborrow(),
            (window, surface),
            ui,
            None,
            &mut InputResponse::default(),
            text,
        ));
    }
    ui.suspend();
    commands.extend(drain_actions(
        app,
        services.reborrow(),
        (window, surface),
        ui,
        None,
        &mut InputResponse::default(),
        text,
    ));
    if *lifecycle == KeepLifecycle::Destroy && !ui.delivered_edits.is_empty() {
        let actions = ui.delivered_edits.cancel_all();
        let effects = PostPublishHostEffects {
            actions,
            cues: Vec::new(),
            has_settlements: false,
            error: None,
        };
        commands.extend(
            deliver_host_effects(
                app,
                services.reborrow(),
                surface,
                ui,
                None,
                &mut InputResponse::default(),
                text,
                effects,
            )
            .0,
        );
    }
    match lifecycle {
        KeepLifecycle::Release => ui.list = DrawList::new(),
        KeepLifecycle::Destroy => remove_surface(app, surfaces, surface),
        KeepLifecycle::Keep => {}
    }
    commands
}

pub(super) fn remove_surface(app: &mut impl HostApp, surfaces: &mut Surfaces, surface: SurfaceId) {
    if let Some((mut ui, _)) = surfaces.remove(&surface) {
        let tree = ui.tree.id();
        app.on_surface_destroyed(surface, &mut ui);
        ui.store.remove_tree(tree);
    }
}

impl<A: HostApp> Driver<A> {
    fn open_startup_windows(&mut self, event_loop: &dyn ActiveEventLoop) -> Result<(), HostError> {
        let id = HostWindowId::PRIMARY;
        let host = &mut self.session;
        let attributes = window_attributes(&host.config);
        let options = WindowOptions::from(&host.config);
        host.open(event_loop, id, attributes, options)?;
        let window = host
            .windows
            .get_mut(&id)
            .ok_or(HostError::WindowUnavailable(id))?;
        if host.dock.is_none() {
            window.pending = Some(SurfaceId::ROOT);
        }
        window.request_redraw();
        self.restore_dock_windows(event_loop);
        Ok(())
    }

    fn commands(&mut self, event_loop: &dyn ActiveEventLoop, commands: Vec<HostCommand>) {
        for command in commands {
            if let Err(error) = self.command(event_loop, command) {
                self.app.on_error(HostWindowId::PRIMARY, &error.to_string());
            }
        }
        self.run_dock_effects(event_loop, Vec::new());
        self.session.wake_texture_consumers();
    }

    fn command(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        command: HostCommand,
    ) -> Result<(), HostError> {
        use HostCommand::*;
        let host = &mut self.session;
        match command {
            OpenWindow { surface, config } => {
                let id = HostWindowId(host.next_window);
                host.next_window += 1;
                self.open_independent(
                    event_loop,
                    surface,
                    id,
                    window_attributes(&config),
                    WindowOptions::from(&config),
                )?;
            }
            FloatPane(surface) => {
                host.dock.as_mut().ok_or(HostError::Dock)?.float(surface)?;
                self.request_dock_redraw();
            }
            TearOutPane(surface) => self.tear_out_dock_pane(event_loop, surface)?,
            DockPane(surface) => {
                self.dock_native_pane(event_loop, surface)?;
            }
            Show(surface) => {
                if let Some(id) = host.prepare_show(&mut self.app, surface)? {
                    let staged = !host.window_input_is_live(id);
                    let window = live_window(&mut host.windows, id)
                        .ok_or(HostError::WindowUnavailable(id))?;
                    if staged {
                        if let Some(binding) = host
                            .dock
                            .as_mut()
                            .and_then(|dock| dock.native.windows.get_mut(&id))
                        {
                            binding.activate = true;
                        }
                    } else {
                        window.activate();
                    }
                    window.request_redraw();
                } else if host.dock.is_some() {
                    self.request_dock_redraw();
                } else {
                    let id = HostWindowId::PRIMARY;
                    let window = live_window(&mut host.windows, id)
                        .ok_or(HostError::WindowUnavailable(id))?;
                    window.pending = (window.active != Some(surface)).then_some(surface);
                    window.request_redraw();
                }
            }
            CloseTab(surface) => self.close_tab(event_loop, surface)?,
            OpenPopup(popup) => self.open_popup(event_loop, popup)?,
            ClosePopup(surface) => self.close_popup(event_loop, surface),
            Zoom { window: id, factor } => {
                if let Some(window) = live_window(&mut host.windows, id)
                    && factor.is_finite()
                    && window.coordinates.zoom() != factor.clamp(0.25, 4.0)
                {
                    window.coordinates.set_zoom(factor.clamp(0.25, 4.0));
                    window.extracted = None;
                    window.request_redraw();
                }
                self.sync_environment(id, None, false);
            }
            SnapshotWorkspace => self.app.workspace_snapshot(host.snapshot_workspace()?),
            SnapshotBlackbox => {
                let frames: Vec<_> = host.driver.blackbox(Instant::now()).copied().collect();
                self.app.blackbox_snapshot(&frames);
            }
            #[cfg(feature = "backend-wgpu")]
            SuspendGraphics => {
                host.suspend_graphics(&mut self.app);
                for (&id, window) in &mut host.windows {
                    window.clear_compositor_layers(id, &mut self.app);
                }
                let retiring: Vec<_> = host
                    .windows
                    .iter()
                    .filter_map(|(&id, window)| window.retiring.then_some(id))
                    .collect();
                for id in retiring {
                    self.finish_retirement(id);
                }
            }
            #[cfg(feature = "backend-wgpu")]
            ResumeGraphics
                if host.rendering.gpu_suspended && self.gpu_recovery.deadline().is_some() =>
            {
                host.rendering.gpu_suspended = false;
            }
            #[cfg(feature = "backend-wgpu")]
            ResumeGraphics => host.resume_graphics(&mut self.app)?,
            Redraw(surface) | FlushSemantics(surface) => {
                let flush = matches!(command, FlushSemantics(_));
                if let Some(id) = host.window_for_surface(surface)
                    && let Some(window) = live_window(&mut host.windows, id)
                {
                    window.semantic_flush |= flush;
                    window.request_redraw();
                }
            }
            #[cfg(feature = "vello")]
            RemoveVelloLayer(texture) => {
                let _ = host.remove_vello_layer(texture);
            }
            SetPointerLock { window: id, owner } => {
                let window =
                    live_window(&mut host.windows, id).ok_or(HostError::WindowUnavailable(id))?;
                if !window.set_lock(owner) {
                    return Err(HostError::PointerLockRejected(id));
                }
            }
            Exit => self.request_exit(event_loop),
            command => {
                let unhandled = super::commands::dispatch_window_action(
                    command,
                    &mut self.app,
                    |id, action| {
                        live_window(&mut host.windows, id)
                            .map_or(Ok(()), |window| action.apply(window.window.as_ref()))
                    },
                );
                debug_assert!(unhandled.is_none());
            }
        }
        Ok(())
    }

    pub(super) fn request_dock_redraw(&self) {
        if let Some(window) = self.session.windows.get(&HostWindowId::PRIMARY) {
            window.request_redraw();
        }
    }

    pub(super) fn open_independent(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        surface: SurfaceId,
        id: HostWindowId,
        attributes: WindowAttributes,
        options: WindowOptions,
    ) -> Result<(), HostError> {
        let host = &mut self.session;
        if host.exiting || host.exit_pending.is_some() {
            return Err(HostError::SessionClosing);
        }
        if host.window_for_surface(surface).is_some() {
            return Err(HostError::SurfaceAlreadyPresented(surface));
        }
        if !restore_surface(&mut self.app, &mut host.surfaces, surface) {
            return Err(HostError::MissingSurface(surface));
        }
        host.open(event_loop, id, attributes, options)?;
        let window = host
            .windows
            .get_mut(&id)
            .ok_or(HostError::WindowUnavailable(id))?;
        window.pending = Some(surface);
        window.request_redraw();
        Ok(())
    }

    fn make_close_plan(&mut self, window: HostWindowId, surfaces: Vec<SurfaceId>) -> ClosePlan {
        self.session.next_close += 1;
        ClosePlan {
            window,
            generation: self.session.next_close,
            surfaces,
        }
    }

    fn close_tab(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        surface: SurfaceId,
    ) -> Result<(), HostError> {
        if self.session.exiting || self.session.exit_pending.is_some() {
            return Err(HostError::SessionClosing);
        }
        let id = self
            .session
            .window_for_surface(surface)
            .ok_or(HostError::SurfaceNotPresented(surface))?;
        if id == HostWindowId::PRIMARY
            && let Some(dock) = &mut self.session.dock
        {
            dock.request_close(surface)?;
            self.approve_dock_closes(event_loop)?;
        } else {
            self.request_close(event_loop, id);
        }
        Ok(())
    }

    pub(super) fn approve_dock_closes(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
    ) -> Result<(), HostError> {
        let Some(dock) = &mut self.session.dock else {
            return Ok(());
        };
        let mut active_items: Vec<dockspace::ItemId> = self
            .session
            .deferred_pane_close
            .values()
            .flat_map(|(_, pending)| pending.pending_items.iter().map(|entry| entry.item))
            .collect();
        let mut duplicate_plans = Vec::new();
        let mut plans = Vec::new();
        for plan in std::mem::take(&mut dock.pending_closes) {
            if self
                .session
                .deferred_pane_close
                .values()
                .any(|(_, pending)| pending.request_id == plan.request_id)
            {
                continue;
            }
            if plan
                .pending_items
                .iter()
                .any(|entry| active_items.contains(&entry.item))
            {
                duplicate_plans.push(plan);
                continue;
            }
            active_items.extend(plan.pending_items.iter().map(|entry| entry.item));
            let surfaces: Vec<_> = plan
                .pending_items
                .iter()
                .map(|entry| dock.surface(entry.item))
                .collect();
            plans.push((plan, surfaces));
        }
        for duplicate in duplicate_plans {
            let _ = dock.resolve_close(&duplicate, CloseDecision::Cancel);
        }
        for (plan, surfaces) in plans {
            let window = surfaces
                .first()
                .and_then(|&surface| self.session.window_for_surface(surface))
                .filter(|&window| {
                    surfaces
                        .iter()
                        .all(|&surface| self.session.window_for_surface(surface) == Some(window))
                })
                .unwrap_or(HostWindowId::PRIMARY);
            let host_plan = self.make_close_plan(window, surfaces);
            let decision = self.app.on_close(&host_plan, CloseReason::Window);
            self.session
                .deferred_pane_close
                .insert(host_plan.generation, (host_plan.clone(), plan));
            self.close(event_loop, host_plan, decision);
        }
        self.run_dock_effects(event_loop, Vec::new());
        self.request_dock_redraw();
        Ok(())
    }

    fn close(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        plan: ClosePlan,
        decision: CloseDecision,
    ) {
        let host = &mut self.session;
        if let Some(waiting) = &mut host.exit_pending
            && let Some((expected, previous)) = waiting.get_mut(&plan.window)
            && *expected == plan
        {
            *previous = decision;
            self.resolve_exit(event_loop);
            return;
        }
        if let Some((expected, _)) = host.deferred_pane_close.get(&plan.generation) {
            if *expected != plan || decision == CloseDecision::Defer {
                return;
            }
            if host.exit_pending.is_some() {
                host.pane_close_during_exit
                    .insert(plan.generation, (plan, decision));
                return;
            }
            let (_, upstream) = host
                .deferred_pane_close
                .remove(&plan.generation)
                .expect("matched close plan");
            if let Some(dock) = &mut host.dock {
                match dock.resolve_close(&upstream, decision) {
                    Ok(()) => {
                        self.run_dock_effects(event_loop, Vec::new());
                        self.request_dock_redraw();
                    }
                    Err(error) => self.app.on_error(plan.window, &error.to_string()),
                }
            }
            return;
        }
        if host.exit_pending.is_some()
            || host.deferred_close.get(&plan.window) != Some(&plan)
            || decision == CloseDecision::Defer
        {
            return;
        }
        host.deferred_close.remove(&plan.window);
        if decision == CloseDecision::Allow {
            host.retire(event_loop, plan.window);
            self.publish_document_context();
            for surface in plan.surfaces {
                self.destroy_surface(event_loop, surface);
            }
            self.sync_popups(event_loop, plan.window);
        }
    }

    pub(super) fn remember_document(&mut self, window: HostWindowId, surface: SurfaceId) {
        let previous = self.session.active_document_context();
        self.record_document(window, surface);
        self.publish_document_change(previous);
    }

    fn record_document(&mut self, window: HostWindowId, surface: SurfaceId) {
        if self.app.surface_role(surface) == SurfaceRole::Document
            && self
                .session
                .windows
                .get(&window)
                .is_some_and(|window| window.popup.is_none())
        {
            let document = ActiveDocumentPane { window, surface };
            self.session.documents.retain(|stored| *stored != document);
            self.session.documents.push(document);
        }
    }

    fn publish_document_change(&mut self, previous: Option<ActiveDocumentPane>) {
        if self.session.active_document_context() != previous {
            self.publish_document_context();
        }
    }

    fn publish_document_context(&mut self) {
        self.app
            .active_document_context(self.session.active_document_context());
    }

    pub(super) fn suspend(&mut self, event_loop: &dyn ActiveEventLoop, surface: SurfaceId) {
        self.settle_surface_drag(event_loop, surface);
        let host = &mut self.session;
        let id = host
            .window_for_surface(surface)
            .unwrap_or(HostWindowId::PRIMARY);
        let commands = suspend_surface(
            &mut self.app,
            (
                &mut host.clipboard,
                &mut host.on_action,
                &mut host.rendering.uploads,
            ),
            &mut host.surfaces,
            (id, surface),
            &mut host.text,
        );
        self.commands(event_loop, commands);
    }

    fn destroy_surface(&mut self, event_loop: &dyn ActiveEventLoop, surface: SurfaceId) {
        if let Some((_, lifecycle)) = self.session.surfaces.get_mut(&surface) {
            *lifecycle = KeepLifecycle::Destroy;
        }
        self.suspend(event_loop, surface);
    }

    fn request_close(&mut self, event_loop: &dyn ActiveEventLoop, id: HostWindowId) {
        if self.session.exiting || self.session.exit_pending.is_some() {
            return;
        }
        if id == HostWindowId::PRIMARY {
            self.request_exit(event_loop);
        } else if let Some(binding) = self
            .session
            .dock
            .as_ref()
            .and_then(|dock| dock.native.binding(id))
        {
            let scope = dockspace::CloseScope::Surface(binding.surface);
            if self
                .session
                .deferred_pane_close
                .values()
                .any(|(_, pending)| pending.scope == scope)
            {
                return;
            }
            if self
                .session
                .dock
                .as_ref()
                .is_some_and(|dock| dock.native.route_is_live(id))
            {
                let result = self
                    .session
                    .dock
                    .as_mut()
                    .expect("detached dock pane")
                    .request_close_scope(scope)
                    .and_then(|()| self.approve_dock_closes(event_loop));
                if let Err(error) = result {
                    self.app.on_error(id, &error.to_string());
                }
            } else {
                self.drop_frame(event_loop, id);
            }
        } else if !self.session.deferred_close.contains_key(&id) {
            let surfaces = self.session.window_surfaces(id);
            let plan = self.make_close_plan(id, surfaces);
            let decision = self.app.on_close(&plan, CloseReason::Window);
            self.session.deferred_close.insert(id, plan.clone());
            self.close(event_loop, plan, decision);
        }
    }

    fn request_exit(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.session.exiting || self.session.exit_pending.is_some() {
            return;
        }
        self.cancel_dock_pointer(event_loop, HostWindowId::PRIMARY);
        self.run_dock_effects(event_loop, Vec::new());
        let mut windows: Vec<_> = self
            .session
            .windows
            .iter()
            .filter_map(|(&id, window)| (!window.retiring && window.popup.is_none()).then_some(id))
            .collect();
        windows.sort_unstable();
        let pending = windows
            .into_iter()
            .map(|id| {
                let (plan, decision) = if let Some(plan) = self.session.deferred_close.get(&id) {
                    (plan.clone(), CloseDecision::Defer)
                } else {
                    let plan = self.make_close_plan(id, self.session.window_surfaces(id));
                    let decision = self.app.on_close(&plan, CloseReason::SessionExit);
                    (plan, decision)
                };
                (id, (plan, decision))
            })
            .collect();
        self.session.exit_pending = Some(pending);
        self.resolve_exit(event_loop);
    }

    fn resolve_exit(&mut self, event_loop: &dyn ActiveEventLoop) {
        let Some(pending) = &self.session.exit_pending else {
            return;
        };
        if pending
            .values()
            .any(|(_, decision)| *decision == CloseDecision::Cancel)
        {
            self.session.exit_pending = None;
            let mut decisions: Vec<_> = std::mem::take(&mut self.session.pane_close_during_exit)
                .into_values()
                .collect();
            decisions.sort_unstable_by_key(|(plan, _)| plan.generation);
            for (plan, decision) in decisions {
                self.close(event_loop, plan, decision);
            }
        } else if pending
            .values()
            .all(|(_, decision)| *decision == CloseDecision::Allow)
        {
            self.force_shutdown(event_loop);
        }
    }

    fn force_shutdown(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.session.exiting {
            return;
        }
        self.session.exit_pending = None;
        self.session.deferred_close.clear();
        self.session.deferred_pane_close.clear();
        self.session.pane_close_during_exit.clear();
        self.session.shutdown(event_loop);
        self.publish_document_context();
        let surfaces: Vec<_> = self.session.surfaces.keys().copied().collect();
        for surface in surfaces {
            self.destroy_surface(event_loop, surface);
        }
    }
}

impl<A: HostApp> Driver<A> {
    pub(super) fn handle_host_event(&mut self, event_loop: &dyn ActiveEventLoop, event: HostEvent) {
        self.flush_mouse_motion(event_loop);
        match event {
            HostEvent::Accessibility { window_id, event } => {
                let Some(&id) = self.session.native.get(&window_id) else {
                    return;
                };
                if matches!(event, AccessEventKind::ActionRequested(_))
                    && self.session.modal_blocks_window(id)
                {
                    return;
                }
                if id == HostWindowId::PRIMARY
                    && let Some(dock) = &mut self.session.dock
                {
                    match event {
                        AccessEventKind::InitialTreeRequested => {
                            dock.a11y.set_active(true);
                            self.request_dock_redraw();
                        }
                        AccessEventKind::AccessibilityDeactivated => dock.a11y.set_active(false),
                        AccessEventKind::ActionRequested(request) => {
                            if !dock
                                .presented
                                .as_ref()
                                .is_some_and(|frame| frame.surface.matches(&dock.dock))
                            {
                                return;
                            }
                            if request.target_tree == accesskit::TreeId::ROOT {
                                let Some(action) = dock.a11y.chrome_action(request.target_node)
                                else {
                                    return;
                                };
                                if self.session.dock_modal_pane().is_some() {
                                    return;
                                }
                                let dock = self.session.dock.as_mut().expect("dock window");
                                match (action, request.action) {
                                    (
                                        super::docking::DockChromeAction::ActivateTab {
                                            tabs_node,
                                            key,
                                        },
                                        accesskit::Action::Click | accesskit::Action::Focus,
                                    ) => {
                                        if dock.dock.select_tab(tabs_node, key).is_err() {
                                            return;
                                        }
                                        if let Some(strip) = dock
                                            .presented
                                            .as_ref()
                                            .and_then(|frame| frame.surface.strip(tabs_node))
                                        {
                                            dock.chrome.ensure_tab_visible(tabs_node, key, strip);
                                        }
                                        dock.chrome.close_popup();
                                        dock.popup_highlight = None;
                                        dock.pending_focus = key.item();
                                        dock.pending_reveal = key.item();
                                        let target_surface =
                                            key.item().map(|item| dock.surface(item));
                                        let effects = dock.dock.drain_effects();
                                        self.run_dock_effects(event_loop, effects);
                                        if let Some(surface) = target_surface {
                                            let previous = self.session.active_document_context();
                                            self.change_dock_focus(event_loop, Some(surface));
                                            self.publish_document_change(previous);
                                        }
                                        self.request_dock_redraw();
                                    }
                                    (
                                        super::docking::DockChromeAction::CloseTab { key },
                                        accesskit::Action::Click,
                                    ) => {
                                        let scope = match key {
                                            dockspace::TabKey::Item(item) => {
                                                dockspace::CloseScope::Item(item)
                                            }
                                            dockspace::TabKey::Layout(node) => {
                                                dockspace::CloseScope::Node(node)
                                            }
                                        };
                                        if let Err(error) = dock.request_close_scope(scope) {
                                            self.app.on_error(id, &error.to_string());
                                            return;
                                        }
                                        dock.chrome.close_popup();
                                        dock.popup_highlight = None;
                                        if let Err(error) = self.approve_dock_closes(event_loop) {
                                            self.app.on_error(id, &error.to_string());
                                        }
                                        self.request_dock_redraw();
                                    }
                                    (
                                        super::docking::DockChromeAction::ToggleOverflow {
                                            tabs_node,
                                        },
                                        accesskit::Action::Click,
                                    ) => {
                                        if dock.chrome.open_popup_node() == Some(tabs_node) {
                                            dock.chrome.close_popup();
                                            dock.popup_highlight = None;
                                        } else if let Some(frame) = dock.presented.as_ref()
                                            && let Some(anchor) = frame
                                                .surface
                                                .strip(tabs_node)
                                                .and_then(|strip| strip.overflow_menu)
                                                .or_else(|| {
                                                    frame
                                                        .surface
                                                        .layout()
                                                        .all_tabs()
                                                        .find(|tabs| tabs.node == tabs_node)
                                                        .and_then(|tabs| tabs.header_bounds)
                                                })
                                        {
                                            dock.chrome.open_popup(tabs_node, anchor);
                                            dock.popup_highlight = frame
                                                .surface
                                                .layout()
                                                .all_tabs()
                                                .find(|tabs| tabs.node == tabs_node)
                                                .and_then(|tabs| {
                                                    tabs.members
                                                        .iter()
                                                        .find(|m| m.selected)
                                                        .or_else(|| tabs.members.first())
                                                        .map(|m| m.key)
                                                });
                                        }
                                        self.request_dock_redraw();
                                    }
                                    _ => {}
                                }
                                return;
                            }
                            let target =
                                dock.a11y.panes.keys().copied().find(|surface| {
                                    dock.placement(*surface).is_some()
                                        && self.session.surfaces.get(surface).is_some_and(
                                            |(ui, _)| ui.tree_id == request.target_tree,
                                        )
                                });
                            let Some(surface) = target else {
                                return;
                            };
                            if self.session.modal_blocks_target(id, Some(surface)) {
                                return;
                            }
                            let focus = request.action == accesskit::Action::Focus;
                            let host = &mut self.session;
                            let bridge = &host.dock.as_ref().expect("dock window").a11y.panes
                                [&surface]
                                .bridge;
                            let (ui, _) = host.surfaces.get_mut(&surface).expect("published pane");
                            if !ui.accessibility_action(surface, &mut self.app, bridge, request) {
                                return;
                            }
                            if focus {
                                let previous = self.session.active_document_context();
                                self.change_dock_focus(event_loop, Some(surface));
                                self.publish_document_change(previous);
                            }
                            let host = &mut self.session;
                            if host.windows[&id].active == Some(surface) {
                                self.actions(event_loop, id, None, InputResponse::default());
                            } else if let Some((ui, _)) = host.surfaces.get_mut(&surface) {
                                let commands = drain_actions(
                                    &mut self.app,
                                    (
                                        &mut host.clipboard,
                                        &mut host.on_action,
                                        &mut host.rendering.uploads,
                                    ),
                                    (id, surface),
                                    ui,
                                    None,
                                    &mut InputResponse::default(),
                                    &mut host.text,
                                );
                                self.commands(event_loop, commands);
                            }
                            self.request_dock_redraw();
                        }
                    }
                    return;
                }
                let Some(window) = live_window(&mut self.session.windows, id) else {
                    return;
                };
                match event {
                    AccessEventKind::InitialTreeRequested => {
                        window.set_accessibility_active(true);
                        window.semantic_flush = true;
                    }
                    AccessEventKind::AccessibilityDeactivated => {
                        window.set_accessibility_active(false)
                    }
                    AccessEventKind::ActionRequested(request) => {
                        let Some((surface, ui)) = window.active_surface(&mut self.session.surfaces)
                        else {
                            return;
                        };
                        let caret_changed = window.caret_clock.tick(ui, Instant::now());
                        let handled =
                            ui.accessibility_action(surface, &mut self.app, &window.a11y, request);
                        if handled {
                            self.actions(event_loop, id, None, InputResponse::default());
                        } else if caret_changed {
                            window.request_redraw();
                        }
                    }
                }
            }
            HostEvent::Commands(commands) => self.commands(event_loop, commands),
            HostEvent::ResolveClose { plan, decision } => self.close(event_loop, plan, decision),
            HostEvent::GpuDrained(ticket) => self.finish_retirement(ticket),
            #[cfg(feature = "backend-wgpu")]
            HostEvent::GpuError {
                device,
                error,
                lost,
            } => {
                // Terminal callbacks wake the loop. The recovery path also sees losses reported
                // before an event-loop proxy was attached, and handles each device once.
                if !lost
                    && self.session.rendering.gpu.as_ref().is_some_and(|gpu| {
                        !gpu.errors.is_lost() && std::sync::Arc::ptr_eq(&gpu.errors, &device)
                    })
                {
                    self.gpu_error(&error);
                }
            }
        }
    }
}

impl<A: HostApp> ApplicationHandler for Driver<A> {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.session.fatal.is_some() || self.session.windows.contains_key(&HostWindowId::PRIMARY)
        {
            return;
        }
        if let Err(error) = self.open_startup_windows(event_loop) {
            self.session.fatal = Some(error);
            event_loop.exit();
        }
    }

    fn proxy_wake_up(&mut self, event_loop: &dyn ActiveEventLoop) {
        while let Some(event) = self
            .session
            .events
            .as_ref()
            .and_then(|events| events.try_recv().ok())
        {
            self.handle_host_event(event_loop, event);
        }
    }

    fn window_event(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        native: WindowId,
        event: WindowEvent,
    ) {
        self.route_window_event(event_loop, native, event);
    }

    fn device_event(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        device: Option<DeviceId>,
        event: DeviceEvent,
    ) {
        self.route_device_event(event_loop, device, event);
    }

    fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        self.wait(event_loop);
    }
}

#[cfg(test)]
#[path = "../../../tests/support/native_shutdown.rs"]
mod native_shutdown;

#[cfg(test)]
mod publication_tests {
    use fret_base::{BaseRuntime, WriteRejection};
    use fret_core::{
        ChangeSource, EditMode, EditPhase, NodeId, PathId, UiAction, UiTree, text::TextLayoutCache,
    };
    use fret_data::{UiValue, parse_blueprint, patch::MountedBlueprint};
    use fret_inspector::{
        DocumentEdit, DocumentId, EditHistory, EditReceipt, EditValue, TargetEdit, TargetId,
        TargetRef, TransactionSink,
    };

    use super::*;

    #[derive(Default)]
    struct Sink {
        value: i64,
        calls: usize,
    }

    impl TransactionSink<DocumentEdit> for Sink {
        type Receipt = EditReceipt;
        type Rejection = WriteRejection;

        fn apply(&mut self, edit: DocumentEdit) -> Result<EditReceipt, WriteRejection> {
            let [change] = edit.changes.as_slice() else {
                panic!("expected one document edit");
            };
            assert_eq!(change.before, EditValue::Field(self.value.into()));
            let EditValue::Field(UiValue::I64(next)) = change.after else {
                panic!("expected an integer edit");
            };
            self.calls += 1;
            self.value = next;
            Ok(EditReceipt { applied: edit })
        }
    }

    struct App {
        mount: MountedBlueprint,
        source: NodeId,
        host_path: PathId,
        sink: Sink,
        history: EditHistory<DocumentEdit>,
        callbacks: Vec<&'static str>,
        errors: Vec<String>,
        fail_receive: bool,
    }

    impl HostApp for App {
        fn frame_mounts(&mut self, _: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
            std::iter::once(&mut self.mount)
        }

        fn flush_surface_mounts(
            &mut self,
            _: SurfaceId,
            runtime: &mut fret_base::UiSurfaceRuntime<'_>,
        ) -> Result<(), fret_data::BlueprintError> {
            runtime.flush([&mut self.mount])?;
            if self.fail_receive {
                return Err(fret_data::BlueprintError::new(
                    Default::default(),
                    "after admission",
                ));
            }
            Ok(())
        }

        fn on_actions(
            &mut self,
            _: SurfaceId,
            ui: &mut HostedSurface,
            _: Option<&InputEvent>,
            _: &mut InputResponse,
            _: &mut ClipboardService,
            _: &mut TextLayoutCache,
        ) -> Vec<HostCommand> {
            let published = ui.tree.find_by_key(ui.root, "published").unwrap();
            assert!(self.mount.is_live_node(published));
            assert!(matches!(ui.published_actions(),
                [PublishedAction { action: UiAction::SetPath { path, phase: EditPhase::Commit, .. }, .. }]
                if *path == self.host_path));
            self.callbacks.push("on_actions");
            if self.sink.calls == 0 {
                queue_edit(ui, self.source, self.host_path, 2.into());
            }
            Vec::new()
        }

        fn unhandled_action(&mut self, _: SurfaceId, action: UiAction) {
            let UiAction::SetPath {
                path,
                mode: EditMode::Absolute(value),
                phase: EditPhase::Commit,
                ..
            } = action
            else {
                panic!("expected a published host intent");
            };
            assert_eq!(path, self.host_path);
            self.callbacks.push("unhandled_action");
            let before = self.sink.value.into();
            self.history
                .recording(&mut self.sink)
                .apply(DocumentEdit {
                    label: "Change value".into(),
                    path: "value".into(),
                    changes: vec![TargetEdit {
                        target: TargetRef {
                            document: DocumentId(1),
                            target: TargetId(1),
                        },
                        before: EditValue::Field(before),
                        after: EditValue::Field(value),
                    }],
                })
                .unwrap();
        }

        fn on_error(&mut self, _: HostWindowId, error: &str) {
            self.errors.push(error.into());
        }
    }

    fn queue_edit(ui: &mut HostedSurface, source: NodeId, path: PathId, value: UiValue) {
        ui.tree.emit_path_edit(
            source,
            path,
            EditMode::Absolute(value),
            EditPhase::Commit,
            ChangeSource::Programmatic,
        );
    }

    fn publication_fixture() -> (HostedSurface, App, PathId, PathId) {
        let mut tree = UiTree::new();
        let mut store = fret_data::DataStore::new();
        let host_path = store.path("document.value");
        assert!(store.set(host_path, 0.into()));
        let divisor = store.path("divisor");
        assert!(store.set(divisor, 1.into()));
        let mut controls = BaseRuntime::default();
        let blueprint = parse_blueprint(
            r#"
@fret(1)
extern divisor: Int
state visible: Bool = false
template Main {
    box {
        key: "source"
        if (1 / divisor > 0) {
            if (visible) { box { key: "published" } }
        }
    }
}
"#,
        )
        .unwrap();
        let mount = controls
            .mount(&mut tree, &mut store, blueprint, "Main", Default::default())
            .unwrap();
        let root = mount.root();
        let source = tree.find_by_key(root, "source").unwrap();
        let local = store
            .find_path(&mount.namespace().qualify("visible"))
            .unwrap();
        let ui = HostedSurface::new(tree, store, controls, root);
        let app = App {
            mount,
            source,
            host_path,
            sink: Sink::default(),
            history: EditHistory::default(),
            callbacks: Vec::new(),
            errors: Vec::new(),
            fail_receive: false,
        };
        (ui, app, divisor, local)
    }

    fn batch() -> (HostedSurface, App, PathId) {
        let (mut ui, app, divisor, local) = publication_fixture();
        queue_edit(&mut ui, app.source, local, true.into());
        queue_edit(&mut ui, app.source, app.host_path, 1.into());
        (ui, app, divisor)
    }

    fn settle(ui: &mut HostedSurface, app: &mut App) -> InputResponse {
        let mut response = InputResponse::default();
        let commands = drain_actions(
            app,
            &mut ClipboardService::default(),
            (HostWindowId::PRIMARY, SurfaceId::ROOT),
            ui,
            None,
            &mut response,
            &mut TextLayoutCache::new(),
        );
        assert!(commands.is_empty());
        response
    }

    #[test]
    fn phase_a_rejection_retains_the_batch_before_callbacks_and_sink() {
        let (mut ui, mut app, divisor) = batch();
        assert!(ui.store.set(divisor, 0.into()));
        let revision = ui.store.value_revision();
        assert!(settle(&mut ui, &mut app).suppressed);
        assert!(matches!(app.errors.as_slice(), [error] if error.contains("zero")));
        assert!(app.callbacks.is_empty());
        assert_eq!((app.sink.calls, app.sink.value), (0, 0));
        assert_eq!(app.history.undo_len(), 0);
        assert_eq!(app.history.version(), 0);
        assert_eq!(ui.store.value_revision(), revision);
        assert!(ui.tree.find_by_key(ui.root, "published").is_none());
        assert!(ui.tree.has_input_output());
        assert!(ui.store.set(divisor, 1.into()));
        assert!(!settle(&mut ui, &mut app).suppressed);
        assert_eq!((app.sink.calls, app.sink.value), (1, 1));
    }

    #[test]
    fn confirmation_runs_after_admission_and_its_decision_survives_rejection() {
        use fret_core::EventKind;
        use fret_data::{ActionPermission, BlueprintDraft, MountId, SandboxPolicy};

        struct ConfirmApp {
            mounts: [MountedBlueprint; 2],
            confirmations: usize,
            actions: usize,
            errors: usize,
        }

        impl HostApp for ConfirmApp {
            fn frame_mounts(
                &mut self,
                _: SurfaceId,
            ) -> impl Iterator<Item = &mut MountedBlueprint> {
                self.mounts.iter_mut()
            }

            fn confirm_authored_action(
                &mut self,
                _: SurfaceId,
                _: &fret_core::AuthoredEvent,
                _: fret_core::ActionId,
                prompt: &str,
            ) -> bool {
                assert_eq!(prompt, "Save?");
                self.confirmations += 1;
                true
            }

            fn unhandled_published_action(&mut self, _: SurfaceId, item: PublishedAction) {
                assert!(matches!(item.action, UiAction::Trigger { .. }));
                self.actions += 1;
            }

            fn on_error(&mut self, _: HostWindowId, error: &str) {
                assert!(error.contains("zero"), "{error}");
                self.errors += 1;
            }
        }

        let (mut ui, fixture, divisor, _) = publication_fixture();
        let namespace = MountId("mod.editor".into());
        let mut policy = SandboxPolicy::for_mount(namespace.clone());
        policy.allow_action(
            "mod.editor.save",
            ActionPermission {
                confirmation: Some("Save?".into()),
            },
        );
        let mount = BlueprintDraft::new(
            parse_blueprint(
                r#"
@fret(1)
action save() = "save"
state saved: Bool = false
template Main {
    button {
        key: "save"
        on click => {
            set saved = true
            emit save()
        }
    }
}
"#,
            )
            .unwrap(),
        )
        .mount(
            &mut ui.tree,
            &mut ui.store,
            "Main",
            Some(namespace),
            &policy,
        )
        .unwrap();
        let saved = ui
            .store
            .find_path(&mount.namespace().qualify("saved"))
            .unwrap();
        let save = ui.tree.find_by_key(mount.root(), "save").unwrap();
        assert!(
            ui.tree
                .trigger(save, &EventKind::Click, ChangeSource::Mouse)
        );
        let mut app = ConfirmApp {
            mounts: [mount, fixture.mount],
            confirmations: 0,
            actions: 0,
            errors: 0,
        };
        let mut clipboard = ClipboardService::default();
        let mut text = TextLayoutCache::new();
        for (divisor_value, expected) in [
            (0, (0, 0, 1)),
            (1, (1, 0, 1)),
            (0, (1, 0, 2)),
            (1, (1, 1, 2)),
        ] {
            assert!(ui.store.set(divisor, divisor_value.into()));
            let mut response = InputResponse::default();
            drain_actions(
                &mut app,
                &mut clipboard,
                (HostWindowId::PRIMARY, SurfaceId::ROOT),
                &mut ui,
                None,
                &mut response,
                &mut text,
            );
            assert_eq!(response.suppressed, divisor_value == 0);
            assert_eq!((app.confirmations, app.actions, app.errors), expected);
            assert_eq!(ui.store.get(saved), Some(&UiValue::Bool(app.actions == 1)));
        }
    }

    #[test]
    fn phase_b_publication_precedes_host_delivery_and_defers_callback_edits() {
        let (mut ui, mut app, _) = batch();
        assert!(ui.tree.find_by_key(ui.root, "published").is_none());
        assert!(!settle(&mut ui, &mut app).suppressed);
        assert!(app.errors.is_empty());
        assert_eq!(app.callbacks, ["on_actions", "unhandled_action"]);
        assert_eq!((app.sink.calls, app.sink.value), (1, 1));
        assert_eq!(app.history.undo_len(), 1);
        assert!(matches!(ui.tree.pending_actions(),
            [UiAction::SetPath { path, mode: EditMode::Absolute(UiValue::I64(2)), .. }] if *path == app.host_path));

        assert!(!settle(&mut ui, &mut app).suppressed);
        assert!(app.errors.is_empty());
        assert_eq!(
            app.callbacks,
            [
                "on_actions",
                "unhandled_action",
                "on_actions",
                "unhandled_action"
            ]
        );
        assert_eq!((app.sink.calls, app.sink.value), (2, 2));
        assert_eq!(app.history.undo_len(), 2);
        assert!(!ui.tree.has_input_output());
    }

    #[test]
    fn error_after_admission_keeps_the_committed_host_effects() {
        let (mut ui, mut app, _) = batch();
        app.fail_receive = true;
        assert!(settle(&mut ui, &mut app).suppressed);
        assert_eq!((app.sink.calls, app.sink.value), (1, 1));
        assert!(matches!(app.errors.as_slice(), [error] if error.contains("after admission")));
        assert_eq!(app.callbacks, ["on_actions", "unhandled_action"]);
    }

    #[test]
    fn rejected_terminal_retries_or_cancels_on_destroy_with_the_delivered_begin_identity() {
        struct TerminalApp {
            mount: MountedBlueprint,
            actions: Vec<PublishedAction>,
            changes: usize,
            errors: usize,
        }

        impl HostApp for TerminalApp {
            fn flush_surface_mounts(
                &mut self,
                _: SurfaceId,
                runtime: &mut fret_base::UiSurfaceRuntime<'_>,
            ) -> Result<(), fret_data::BlueprintError> {
                runtime.flush_with_mount_deltas([&mut self.mount], |_, _, _, _| self.changes += 1)
            }

            fn unhandled_published_action(&mut self, _: SurfaceId, action: PublishedAction) {
                self.actions.push(action);
            }

            fn on_error(&mut self, _: HostWindowId, _: &str) {
                self.errors += 1;
            }
        }

        for (terminal, destroy) in [
            (EditPhase::Commit, false),
            (EditPhase::Cancel, false),
            (EditPhase::Commit, true),
        ] {
            let (mut ui, fixture, divisor, local) = publication_fixture();
            let mut app = TerminalApp {
                mount: fixture.mount,
                actions: Vec::new(),
                changes: 0,
                errors: 0,
            };
            let mut clipboard = ClipboardService::default();
            let mut text = TextLayoutCache::new();
            let mut deliver = |ui: &mut HostedSurface, app: &mut TerminalApp| {
                let mut response = InputResponse::default();
                drain_actions(
                    app,
                    &mut clipboard,
                    (HostWindowId::PRIMARY, SurfaceId::ROOT),
                    ui,
                    None,
                    &mut response,
                    &mut text,
                );
                response.suppressed
            };
            let emit = |ui: &mut HostedSurface, phase, value| {
                ui.tree.emit_path_edit(
                    fixture.source,
                    fixture.host_path,
                    EditMode::RelativeDelta(value),
                    phase,
                    ChangeSource::Mouse,
                );
            };
            emit(&mut ui, EditPhase::Begin, 0.0);
            assert!(!deliver(&mut ui, &mut app));
            let initial = &app.actions[0];
            let tx = crate::driver_core::edit_transaction(initial).unwrap();
            let occupant = initial.occupant;
            assert_eq!(initial.edit_phase(), Some(EditPhase::Begin));
            let changes = app.changes;

            assert!(ui.store.set(divisor, 0.into()));
            queue_edit(&mut ui, fixture.source, local, true.into());
            emit(
                &mut ui,
                terminal,
                if terminal == EditPhase::Commit {
                    2.5
                } else {
                    0.0
                },
            );
            assert!(deliver(&mut ui, &mut app));
            assert_eq!(
                (app.actions.len(), app.errors, app.changes),
                (1, 1, changes)
            );
            assert_eq!(ui.store.get(local), Some(&UiValue::Bool(false)));

            if destroy {
                let mut surfaces =
                    Surfaces::from([(SurfaceId::ROOT, (Box::new(ui), KeepLifecycle::Destroy))]);
                assert!(
                    suspend_surface(
                        &mut app,
                        &mut clipboard,
                        &mut surfaces,
                        (HostWindowId::PRIMARY, SurfaceId::ROOT),
                        &mut text,
                    )
                    .is_empty()
                );
                assert!(surfaces.is_empty());
                assert_eq!(app.errors, 2);
            } else {
                assert!(ui.store.set(divisor, 1.into()));
                assert!(!deliver(&mut ui, &mut app));
                assert!(!deliver(&mut ui, &mut app));
                assert!(ui.delivered_edits.is_empty());
            }
            assert_eq!(app.actions.len(), 2);
            let expected = if destroy { EditPhase::Cancel } else { terminal };
            assert_eq!(app.actions[1].edit_phase(), Some(expected));
            assert_eq!(
                crate::driver_core::edit_transaction(&app.actions[1]),
                Some(tx)
            );
            assert_eq!(app.actions[1].occupant, occupant);
        }
    }

    #[test]
    fn an_identical_action_queued_by_on_actions_is_delivered_in_the_next_batch() {
        #[derive(Default)]
        struct Reenter {
            delivered: Vec<PublishedAction>,
        }

        impl HostApp for Reenter {
            fn on_actions(
                &mut self,
                _: SurfaceId,
                ui: &mut HostedSurface,
                _: Option<&InputEvent>,
                _: &mut InputResponse,
                _: &mut ClipboardService,
                _: &mut TextLayoutCache,
            ) -> Vec<HostCommand> {
                let [item] = ui.published_actions() else {
                    panic!("expected a sealed action")
                };
                assert!(std::ptr::eq(
                    ui.published_action(&item.action).unwrap(),
                    item
                ));
                let action = item.action.clone();
                assert!(ui.published_action(&action).is_none());
                if self.delivered.is_empty() {
                    ui.tree.emit_action(action);
                }
                Vec::new()
            }

            fn unhandled_published_action(&mut self, _: SurfaceId, action: PublishedAction) {
                self.delivered.push(action);
            }
        }

        let (mut ui, fixture, _, _) = publication_fixture();
        queue_edit(&mut ui, fixture.source, fixture.host_path, 1.into());
        let mut app = Reenter::default();
        for count in 1..=2 {
            let mut response = InputResponse::default();
            drain_actions(
                &mut app,
                &mut ClipboardService::default(),
                (HostWindowId::PRIMARY, SurfaceId::ROOT),
                &mut ui,
                None,
                &mut response,
                &mut TextLayoutCache::new(),
            );
            assert!(!response.suppressed);
            assert_eq!(app.delivered.len(), count);
        }
        assert_eq!(app.delivered[0].action, app.delivered[1].action);
        assert!(!ui.tree.has_input_output());
    }

    #[test]
    fn native_publisher_keeps_a_transactional_row_projection_as_a_host_intent() {
        use fret_base::{ControlEvent, ControlInput, WriterAuthority};
        use fret_core::SeatId;

        struct ProjectedApp {
            mount: MountedBlueprint,
            delivered: Vec<PublishedAction>,
        }
        impl HostApp for ProjectedApp {
            fn frame_mounts(
                &mut self,
                _: SurfaceId,
            ) -> impl Iterator<Item = &mut MountedBlueprint> {
                std::iter::once(&mut self.mount)
            }

            fn on_actions(
                &mut self,
                _: SurfaceId,
                ui: &mut HostedSurface,
                _: Option<&InputEvent>,
                _: &mut InputResponse,
                _: &mut ClipboardService,
                _: &mut TextLayoutCache,
            ) -> Vec<HostCommand> {
                self.delivered = ui.take_published_actions();
                Vec::new()
            }
        }

        let mut tree = UiTree::new();
        let mut store = fret_data::DataStore::new();
        let mut controls = BaseRuntime::default();
        let initial = store.path("initial");
        let rows = UiValue::from(vec![UiValue::from(std::collections::BTreeMap::from([
            ("id".into(), UiValue::U64(7)),
            ("checked".into(), UiValue::Bool(false)),
        ]))]);
        assert!(store.set(initial, rows.clone()));
        let mount = controls
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(
                    r#"
            @fret(1)
            struct Row { id: RowKey; checked: Bool }
            state rows: List<Row> = initial
            template Main {
                for row in (rows) key (row.id) {
                    toggle { key: "toggle"; value <=> row.checked
                        box @part(trigger) { key: "trigger" }
                    }
                }
            }
        "#,
                )
                .unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        let root = mount.root();
        let toggle = tree.find_by_key(root, "toggle").unwrap();
        let trigger = tree.find_by_key(root, "trigger").unwrap();
        let local = mount.write_binding(toggle, "value").unwrap().path;
        let host = mount.module_local_path(&store, toggle, "rows").unwrap();
        assert!(store.register_transactional_row_source(&mount, host));
        let key = controls
            .handle(
                &mut tree,
                &mut store,
                root,
                ControlInput {
                    target: trigger,
                    seat: SeatId::PRIMARY,
                    source: ChangeSource::Keyboard,
                    event: ControlEvent::Activate,
                },
            )
            .unwrap();
        let mut ui = HostedSurface::new(tree, store, controls, root);
        let mut app = ProjectedApp {
            mount,
            delivered: Vec::new(),
        };
        let mut response = InputResponse::default();
        ui.settle_input_with_app(
            &mut app,
            &mut ClipboardService::default(),
            (HostWindowId::PRIMARY, SurfaceId::ROOT),
            None,
            &mut response,
            &mut TextLayoutCache::new(),
        );
        assert!(!response.suppressed);
        assert_eq!(app.delivered.len(), 2);
        for (item, phase) in app
            .delivered
            .iter()
            .zip([EditPhase::Begin, EditPhase::Commit])
        {
            assert_eq!(item.edit_phase(), Some(phase));
            assert_eq!(
                item.writer,
                Some(WriterAuthority::ProjectedHostPath { local, host })
            );
            assert_eq!(item.occupant, ui.tree.occupant_id(toggle));
            assert!(
                matches!(item.action, UiAction::SetPath { path, tx, .. } if path == local && tx.0 == key.tx)
            );
        }
        assert_eq!(ui.store.get(host), Some(&rows));
    }
}

#[cfg(test)]
mod workspace_tests {
    use fret_core::{NodeKind, NodeStyle, UiTree};

    use super::*;
    use crate::HostConfig;

    fn surface() -> HostedSurface {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        HostedSurface::new(tree, Default::default(), Default::default(), root)
    }

    #[test]
    fn modal_input_allows_only_the_owner_pane_and_owned_native_popups() {
        let owner = HostWindowId::PRIMARY;
        let background = HostWindowId(2);
        let parent = HostWindowId(3);
        let child = HostWindowId(4);
        let sibling_popup = HostWindowId(5);
        let sibling_child = HostWindowId(6);
        let unrelated_popup = HostWindowId(7);
        let retired_parent = HostWindowId(8);
        let orphan = HostWindowId(9);
        let pane = SurfaceId(7);
        let other_pane = SurfaceId(8);
        let lock = ModalInputLock {
            window: owner,
            pane: Some(pane),
        };
        let popups = |id| match id {
            id if id == parent => Some((owner, pane)),
            id if id == child => Some((parent, SurfaceId(9))),
            id if id == sibling_popup => Some((owner, other_pane)),
            id if id == sibling_child => Some((sibling_popup, SurfaceId(10))),
            id if id == unrelated_popup => Some((background, SurfaceId(11))),
            id if id == orphan => Some((retired_parent, SurfaceId(12))),
            _ => None,
        };
        for id in [owner, parent, child] {
            assert!(!lock.blocks_window(id, popups));
        }
        for id in [
            background,
            sibling_popup,
            sibling_child,
            unrelated_popup,
            orphan,
        ] {
            assert!(lock.blocks_window(id, popups));
        }
        assert!(!lock.blocks_pane(child, Some(other_pane)));
        assert!(lock.blocks_pane(owner, Some(other_pane)));
        assert!(lock.blocks_pane(owner, None));
        assert!(!lock.blocks_pane(owner, Some(pane)));
    }

    #[test]
    fn modal_routing_requires_live_credentials_at_every_popup_hop() {
        use crate::session::popup::{NativePopupHop, authorizes_popup_hop, popup_opener};
        use fret_core::behaviors::{Layer, LayerKind};
        use fret_render::Rect;

        let m = HostWindowId::PRIMARY;
        let p = HostWindowId(2);
        let q = HostWindowId(3);
        let sibling = HostWindowId(4);
        let pane = SurfaceId(7);
        let lock = ModalInputLock {
            window: m,
            pane: Some(pane),
        };
        let [mut modal_ui, mut parent_ui, child_ui, sibling_ui] =
            std::array::from_fn(|_| surface());
        let modal = modal_ui.tree.spawn(NodeKind::Box, NodeStyle::default());
        let opener = modal_ui
            .tree
            .spawn_child(modal, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let background = modal_ui
            .tree
            .spawn_child(modal_ui.root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let layout = |tree: &mut UiTree, node| {
            tree.node_mut(node)
                .unwrap()
                .set_bounds(Rect::new(0.0, 0.0, 80.0, 40.0))
                .unwrap();
        };
        for node in [modal_ui.root, modal, opener, background] {
            layout(&mut modal_ui.tree, node);
        }
        layout(&mut parent_ui.tree, parent_ui.root);
        let credential = |window, child: &HostedSurface, parent: &HostedSurface, node| {
            let mut edge = NativePopupHop::new(window, child, popup_opener(parent, node).unwrap());
            edge.presentation.presented = true;
            edge
        };
        let sibling_edge = credential(sibling, &sibling_ui, &modal_ui, background);
        assert!(authorizes_popup_hop(
            sibling_edge,
            sibling,
            &sibling_ui,
            &modal_ui
        ));
        modal_ui
            .tree
            .open_layer(modal_ui.root, Layer::new(modal, LayerKind::Modal))
            .unwrap();

        let p_edge = credential(p, &parent_ui, &modal_ui, opener);
        let q_edge = credential(q, &child_ui, &parent_ui, parent_ui.root);
        let blocked = |window, modal_ui: &HostedSurface, p_edge, q_edge| {
            lock.blocks_window(window, |hop| {
                let (edge, owner, surface, child, parent) = match hop {
                    hop if hop == p => (p_edge, m, pane, &parent_ui, modal_ui),
                    hop if hop == q => (q_edge, p, SurfaceId(8), &child_ui, &parent_ui),
                    hop if hop == sibling => (sibling_edge, m, pane, &sibling_ui, modal_ui),
                    _ => return None,
                };
                authorizes_popup_hop(edge, hop, child, parent).then_some((owner, surface))
            })
        };
        assert!(!blocked(p, &modal_ui, p_edge, q_edge));
        assert!(!blocked(q, &modal_ui, p_edge, q_edge));
        assert!(blocked(sibling, &modal_ui, p_edge, q_edge));

        let mut stale = p_edge;
        stale.presentation.opening_generation = p.0 - 1;
        assert!(blocked(q, &modal_ui, stale, q_edge));
        let mut unpresented = q_edge;
        unpresented.presentation.presented = false;
        assert!(blocked(q, &modal_ui, p_edge, unpresented));
        let mut wrong_surface = q_edge;
        wrong_surface.presentation.tree = parent_ui.tree.id();
        assert!(blocked(q, &modal_ui, p_edge, wrong_surface));

        modal_ui.tree.retire_occupant(opener).unwrap();
        let replacement = modal_ui.tree.occupant_id(opener).unwrap();
        assert_ne!(replacement.epoch, p_edge.presentation.logical_opener.epoch);
        assert!(blocked(q, &modal_ui, p_edge, q_edge));
        let reissued = credential(p, &parent_ui, &modal_ui, opener);
        assert!(!blocked(q, &modal_ui, reissued, q_edge));
    }

    #[test]
    fn six_panels_share_the_registered_font_and_draw_list_namespace() {
        struct App;
        impl HostApp for App {}

        let panel = |count: usize| {
            let mut ui = surface();
            let label = ui.tree.spawn(
                NodeKind::Text("A".repeat(count).into()),
                NodeStyle::default(),
            );
            ui.tree.append_child(ui.root, label).unwrap();
            ui
        };
        let mut session = HostSession::new_with_fonts(
            HostConfig::default(),
            panel(1),
            crate::FontPolicy::BundledOnly,
        );
        *session.text_cache_mut() = fret_core::text::TextLayoutCache::new();
        assert!(
            session
                .text_cache_mut()
                .register_font_bytes(ttf_noto_sans::REGULAR)
                > 0
        );
        let namespace = session.text_cache_mut().font_namespace();
        let ids = [
            SurfaceId::ROOT,
            SurfaceId(2),
            SurfaceId(3),
            SurfaceId(4),
            SurfaceId(5),
            SurfaceId(6),
        ];
        for (index, &id) in ids.iter().enumerate().skip(1) {
            assert!(session.add_tab(id, panel(index + 1), KeepLifecycle::Keep));
        }

        let mut font_id = None;
        for (index, id) in ids.into_iter().enumerate() {
            let (ui, _) = session.surfaces.get_mut(&id).unwrap();
            let viewport = fret_core::layout::ViewportMetrics::new([240.0, 64.0]);
            let input = fret_data::frame::SurfaceFrameInput::new(
                ui.root,
                viewport,
                1.0 + (index % 2) as f32,
                0.0,
            );
            ui.step_with_app(id, input, &mut session.text, &mut App)
                .unwrap();
            let list = ui.draw_list();
            assert_eq!(list.font_scope().namespace, namespace);
            assert_eq!(list.glyphs().len(), index + 1);
            let resolved_font = list.glyphs()[0].key.font_id;
            assert_eq!(*font_id.get_or_insert(resolved_font), resolved_font);
        }
    }
}
