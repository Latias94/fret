//! Native event-loop orchestration and docking commands.

mod drag;
mod input;
mod redraw;

pub(super) use drag::MouseDrag;

use std::time::Instant;

use accesskit_winit::WindowEvent as AccessEventKind;
use fret_core::behaviors::KeepLifecycle;
use fret_core::{InputEvent, InputResponse};
use fret_render::DrawList;
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::window::{WindowAttributes, WindowId};

use super::gpu::GpuRecovery;
use super::window::{WindowOptions, live_window, window_attributes};
use super::{
    ClipboardService, CloseReason, HostApp, HostCommand, HostError, HostEvent, HostSession,
    HostedSurface, Surfaces, restore_surface,
};
use crate::dock::{
    CloseDecision, CloseOutcome, ClosePlan, DockPlacement, HostWindowId, PresentationReceipt,
    SurfaceId, records,
};

pub(super) struct Driver<A> {
    pub(super) session: HostSession,
    pub(super) app: A,
    pub(super) check_popup_lifetimes: bool,
    pub(super) gpu_recovery: GpuRecovery,
}

pub(super) fn drain_actions(
    app: &mut impl HostApp,
    clipboard: &mut ClipboardService,
    surface: SurfaceId,
    ui: &mut HostedSurface,
    event: Option<&InputEvent>,
    response: &mut InputResponse,
) -> Vec<HostCommand> {
    let attempts: Vec<_> = ui.tree.drain_dismiss_attempts().collect();
    for attempt in attempts {
        let accept = app.accept_dismiss_attempt(surface, ui, attempt);
        let _ = ui.tree.resolve_dismiss_attempt(attempt, accept);
    }
    ui.store
        .resolve_authored_events(&mut ui.tree, |event, action, prompt| {
            app.confirm_authored_action(surface, event, action, prompt)
        });
    let commands = app.on_actions(surface, ui, event, response, clipboard);
    for action in ui.store.drain_actions(&mut ui.tree) {
        app.unhandled_action(surface, action);
    }
    let cues = ui.tree.drain_cues().collect::<Vec<_>>();
    if !cues.is_empty() {
        app.on_cues(surface, &cues);
    }
    response.pointer_lock = ui
        .tree
        .take_pointer_lock_request()
        .or(response.pointer_lock);
    commands
}

pub(super) fn suspend_surface(
    app: &mut impl HostApp,
    clipboard: &mut ClipboardService,
    surfaces: &mut Surfaces,
    surface: SurfaceId,
) -> Vec<HostCommand> {
    let Some((ui, lifecycle)) = surfaces.get_mut(&surface) else {
        return Vec::new();
    };
    ui.suspend();
    let commands = drain_actions(
        app,
        clipboard,
        surface,
        ui,
        None,
        &mut InputResponse::default(),
    );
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
    fn commands(&mut self, event_loop: &ActiveEventLoop, commands: Vec<HostCommand>) {
        use HostCommand::*;
        for command in commands {
            let host = &mut self.session;
            let result = match command {
                TearOut {
                    surface,
                    mut config,
                } => {
                    let source = host
                        .dock
                        .window(surface)
                        .and_then(|id| host.windows.get(&id));
                    let zoom = source.map_or(1.0, |window| {
                        if config.position.is_none() {
                            config.position = window
                                .window
                                .outer_position()
                                .ok()
                                .map(|point| [point.x, point.y]);
                        }
                        window.coordinates.zoom()
                    });
                    let id = HostWindowId(host.next_window);
                    host.next_window += 1;
                    self.present_at(
                        event_loop,
                        surface,
                        id,
                        DockPlacement::Tab,
                        Some((
                            window_attributes(&config),
                            zoom,
                            WindowOptions::from(&config),
                        )),
                    )
                }
                Dock {
                    surface,
                    window,
                    placement,
                } => self.present_at(event_loop, surface, window, placement, None),
                CloseTab(surface) => self.close_tab(event_loop, surface),
                OpenPopup(popup) => self.open_popup(event_loop, popup),
                ClosePopup(surface) => {
                    self.close_popup(event_loop, surface);
                    Ok(())
                }
                Show(surface) => {
                    let window = host.dock.window(surface).unwrap_or(HostWindowId::PRIMARY);
                    self.present_at(event_loop, surface, window, DockPlacement::Tab, None)
                }
                Zoom { window: id, factor } => {
                    let zoom = factor.clamp(0.25, 4.0);
                    if let Some(window) = live_window(&mut host.windows, id)
                        && factor.is_finite()
                        && window.coordinates.zoom() != zoom
                    {
                        window.coordinates.set_zoom(zoom);
                        window.extracted = None;
                        window.window.request_redraw();
                    }
                    self.sync_environment(id, None);
                    Ok(())
                }
                Redraw(surface) => {
                    if let Some(window) = host
                        .dock
                        .window(surface)
                        .and_then(|id| live_window(&mut host.windows, id))
                    {
                        window.window.request_redraw();
                    }
                    Ok(())
                }
                FlushSemantics(surface) => {
                    if let Some(window) = host
                        .dock
                        .window(surface)
                        .and_then(|id| live_window(&mut host.windows, id))
                        .filter(|window| window.active == Some(surface))
                    {
                        window.semantic_flush = true;
                    }
                    Ok(())
                }
                #[cfg(feature = "vello")]
                RemoveVelloLayer(texture) => {
                    let _ = host.remove_vello_layer(texture);
                    Ok(())
                }
                SetPointerLock { window, owner } => live_window(&mut host.windows, window)
                    .is_some_and(|window| window.set_lock(owner))
                    .then_some(())
                    .ok_or(HostError::Dock),
                Exit => {
                    self.request_exit(event_loop);
                    Ok(())
                }
            };
            if let Err(error) = result {
                self.app.on_error(HostWindowId::PRIMARY, &error.to_string());
            }
        }
    }

    records! {
        pub(super) fn present_at(
            &mut self, event_loop: &ActiveEventLoop, surface: SurfaceId, id: HostWindowId,
            placement: DockPlacement, create: Option<(WindowAttributes, f64, WindowOptions)>,
        ) -> Result<(), HostError> {
            let host = &mut self.session;
            let source = host.dock.window(surface);
            if host.exiting || host.exit_pending.is_some() || host.deferred_close.contains_key(&id)
                || source.and_then(|id| host.windows.get(&id)).is_some_and(|w| w.popup.is_some())
                || host.windows.get(&id).map_or(create.is_none(), |w| {
                    w.retiring || w.occluded || w.popup.is_some() || matches!(w.pending, Some((_, Some(_))))
                })
                || !host.surfaces.contains_key(&surface)
                    && (source.is_none()
                        || !restore_surface(&mut self.app, &mut host.surfaces, surface))
            {
                return Err(HostError::Dock);
            }
            let transfer = (source != Some(id) || placement != DockPlacement::Tab).then(|| {
                    host.dock
                        .begin_presentation_at(surface, id, placement).ok_or(HostError::Dock)
                })
                .transpose()?;
            if let Some((attributes, zoom, options)) = create {
                if let Err(error) = host.open(event_loop, id, attributes, options) {
                    if let Some(ticket) = transfer {
                        host.dock.acknowledge(ticket, PresentationReceipt::Dropped(id));
                    }
                    if let Some(ticket) = host.dock.begin_retirement(id) {
                        let _ = host.dock.acknowledge_retirement(ticket);
                    }
                    return Err(error);
                }
                host.windows.get_mut(&id).ok_or(HostError::Dock)?.coordinates.set_zoom(zoom);
            }
            let window = host.windows.get_mut(&id).ok_or(HostError::Dock)?;
            if window.active != Some(surface) || transfer.is_some() {
                window.pending = Some((surface, transfer));
            } else {
                window.pending = None;
            }
            window.window.request_redraw();
            Ok(())
        }
        pub(super) fn close(&mut self, event_loop: &ActiveEventLoop, plan: ClosePlan, decision: CloseDecision) {
            if let Some(waiting) = &mut self.session.exit_pending {
                if let Some((expected, previous)) = waiting.get_mut(&plan.window()) && *expected == plan {
                    *previous = decision;
                    self.resolve_exit(event_loop);
                }
                return;
            }
            if decision == CloseDecision::Defer {
                self.session.deferred_close.insert(plan.window(), plan);
                return;
            }
            let Some(CloseOutcome::Approved(surfaces)) = self.session.dock.resolve_close(&plan, decision)
            else {
                if self.session.deferred_close.get(&plan.window()) == Some(&plan) {
                    self.session.deferred_close.remove(&plan.window());
                }
                return;
            };
            self.session.deferred_close.remove(&plan.window());
            self.session.clear_drag(event_loop, Some(plan.window()));
            self.session.retire(event_loop, plan.window());
            let commands = surfaces.into_iter().flat_map(|surface| self.destroy_surface(surface)).collect();
            self.sync_popups(event_loop, plan.window());
            self.commands(event_loop, commands);
        }
        pub(super) fn suspend(&mut self, event_loop: &ActiveEventLoop, surface: SurfaceId) {
            let commands = self.suspend_tab(surface);
            self.commands(event_loop, commands);
        }
    }

    fn suspend_tab(&mut self, surface: SurfaceId) -> Vec<HostCommand> {
        suspend_surface(
            &mut self.app,
            &mut self.session.clipboard,
            &mut self.session.surfaces,
            surface,
        )
    }

    fn destroy_surface(&mut self, surface: SurfaceId) -> Vec<HostCommand> {
        if let Some((_, lifecycle)) = self.session.surfaces.get_mut(&surface) {
            *lifecycle = KeepLifecycle::Destroy;
        }
        self.suspend_tab(surface)
    }

    fn close_tab(
        &mut self,
        event_loop: &ActiveEventLoop,
        surface: SurfaceId,
    ) -> Result<(), HostError> {
        if self.session.exit_pending.is_some() {
            return Err(HostError::Dock);
        }
        let id = self.session.dock.window(surface).ok_or(HostError::Dock)?;
        if self.session.deferred_close.contains_key(&id) {
            return Err(HostError::Dock);
        }
        self.cancel_presentation(event_loop, id);
        self.session
            .dock
            .detach_surface(surface)
            .ok_or(HostError::Dock)?;
        let host = &mut self.session;
        if host
            .windows
            .get(&id)
            .is_some_and(|window| window.active == Some(surface))
        {
            host.clear_drag(event_loop, Some(id));
            let window = host.windows.get_mut(&id).ok_or(HostError::Dock)?;
            window.show(None, &mut host.surfaces, Instant::now());
            window.extracted = None;
            let next = host
                .dock
                .surfaces_by_recency(id)
                .find(|&next| restore_surface(&mut self.app, &mut host.surfaces, next));
            window.pending = next.map(|next| (next, None));
            window.window.request_redraw();
        }
        if id != HostWindowId::PRIMARY && host.dock.surfaces(id).next().is_none() {
            host.retire(event_loop, id);
        }
        let commands = self.destroy_surface(surface);
        self.report_layout(id);
        self.sync_popups(event_loop, id);
        self.commands(event_loop, commands);
        Ok(())
    }

    fn report_layout(&mut self, id: HostWindowId) {
        if let Some(layout) = self.session.dock.layout(id) {
            self.app.dock_layout(id, layout);
        }
    }

    fn request_close(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
        if self.session.exiting || self.session.exit_pending.is_some() {
            return;
        }
        if id == HostWindowId::PRIMARY {
            self.request_exit(event_loop);
        } else {
            self.cancel_presentation(event_loop, id);
            if let Some(plan) = self.session.dock.request_close(id) {
                let decision = self.app.on_close(&plan, CloseReason::Window);
                self.close(event_loop, plan, decision);
            }
        }
    }

    fn request_exit(&mut self, event_loop: &ActiveEventLoop) {
        if self.session.exiting || self.session.exit_pending.is_some() {
            return;
        }
        let mut ids: Vec<_> = self.session.windows.keys().copied().collect();
        ids.sort_unstable_by_key(|id| id.0);
        for id in ids {
            self.cancel_presentation(event_loop, id);
        }
        let pending = exit_plans(
            &mut self.session.dock,
            &mut self.session.deferred_close,
            &mut self.app,
        );
        self.session.exit_pending = Some(pending);
        self.resolve_exit(event_loop);
    }

    fn resolve_exit(&mut self, event_loop: &ActiveEventLoop) {
        let Some(pending) = &self.session.exit_pending else {
            return;
        };
        if pending
            .values()
            .any(|(_, decision)| *decision == CloseDecision::Cancel)
        {
            for (_, (plan, _)) in self.session.exit_pending.take().unwrap_or_default() {
                let _ = self
                    .session
                    .dock
                    .resolve_close(&plan, CloseDecision::Cancel);
            }
        } else if pending
            .values()
            .all(|(_, decision)| *decision == CloseDecision::Allow)
        {
            self.force_shutdown(event_loop);
        }
    }

    fn force_shutdown(&mut self, event_loop: &ActiveEventLoop) {
        if self.session.exiting {
            return;
        }
        self.session.exit_pending = None;
        self.session.deferred_close.clear();
        self.session.shutdown(event_loop);
        let surfaces: Vec<_> = self.session.surfaces.keys().copied().collect();
        for surface in surfaces {
            self.destroy_surface(surface);
        }
    }
}

fn exit_plans(
    dock: &mut crate::dock::Dockspace,
    deferred: &mut std::collections::HashMap<HostWindowId, ClosePlan>,
    app: &mut impl HostApp,
) -> std::collections::HashMap<HostWindowId, (ClosePlan, CloseDecision)> {
    let mut windows: Vec<_> = dock.live_windows().collect();
    windows.sort_unstable_by_key(|window| window.0);
    windows
        .into_iter()
        .filter_map(|window| {
            let (plan, decision) = if let Some(plan) = deferred.remove(&window) {
                (plan, CloseDecision::Defer)
            } else {
                let plan = dock.request_close(window)?;
                let decision = app.on_close(&plan, CloseReason::SessionExit);
                (plan, decision)
            };
            Some((window, (plan, decision)))
        })
        .collect()
}

#[cfg(test)]
#[path = "../../../tests/support/native_shutdown.rs"]
mod native_shutdown;

impl<A: HostApp> ApplicationHandler<HostEvent> for Driver<A> {
    records! {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.session.windows.contains_key(&HostWindowId::PRIMARY) {
                return;
            }
            let config = self.session.config.clone();
            let result = self.session.open(event_loop, HostWindowId::PRIMARY,
                window_attributes(&config), WindowOptions::from(&config));
            if let Err(error) = result {
                self.session.fatal = Some(error);
                event_loop.exit();
                return;
            }
            let _ = self.session.dock.register(SurfaceId::ROOT, HostWindowId::PRIMARY);
            let window = self.session.windows.get_mut(&HostWindowId::PRIMARY).expect("primary window");
            window.show(Some(SurfaceId::ROOT), &mut self.session.surfaces, Instant::now());
            window.window.request_redraw();
            self.sync_environment(HostWindowId::PRIMARY, event_loop.system_theme());
            self.sync_window_input(event_loop, HostWindowId::PRIMARY);
            self.report_layout(HostWindowId::PRIMARY);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: HostEvent) {
        match event {
            HostEvent::Accessibility(event) => {
                let Some(&id) = self.session.native.get(&event.window_id) else {
                    return;
                };
                let Some(window) = live_window(&mut self.session.windows, id) else {
                    return;
                };
                match event.window_event {
                    AccessEventKind::InitialTreeRequested => {
                        window.a11y.set_active(true);
                        window.semantic_flush = true;
                    }
                    AccessEventKind::AccessibilityDeactivated => window.a11y.set_active(false),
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
                            window.window.request_redraw();
                        }
                    }
                }
            }
            HostEvent::Commands(commands) => self.commands(event_loop, commands),
            HostEvent::ResolveClose { plan, decision } => self.close(event_loop, plan, decision),
            HostEvent::GpuDrained(ticket) => self.finish_retirement(ticket),
            HostEvent::GpuError {
                device,
                error,
                lost,
            } => {
                // Terminal callbacks wake the loop. The recovery path also sees losses reported
                // before an event-loop proxy was attached, and handles each device once.
                if !lost
                    && self.session.gpu.as_ref().is_some_and(|gpu| {
                        !gpu.errors.is_lost() && std::sync::Arc::ptr_eq(&gpu.errors, &device)
                    })
                {
                    self.gpu_error(&error);
                }
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, native: WindowId, event: WindowEvent) {
        self.route_window_event(event_loop, native, event);
    }

    fn device_event(&mut self, event_loop: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        self.route_device_event(event_loop, event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.wait(event_loop);
    }
}
