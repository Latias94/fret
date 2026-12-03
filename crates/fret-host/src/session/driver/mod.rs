//! Native event-loop orchestration and docking commands.

mod drag;
mod input;
mod redraw;

pub(super) use drag::MouseDrag;
pub(super) use input::MouseMotionBatch;

use std::time::Instant;

use accesskit_winit::WindowEvent as AccessEventKind;
use fret_core::behaviors::KeepLifecycle;
use fret_core::{InputEvent, InputResponse};
use fret_render::DrawList;
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::monitor::MonitorHandle;
use winit::window::{WindowAttributes, WindowId};

use super::gpu::GpuRecovery;
use super::window::{
    WindowOptions, live_window, restored_window_attributes, window_attributes,
    workspace_monitor_bounds,
};
use super::{
    ClipboardService, CloseReason, HostApp, HostCommand, HostError, HostEvent, HostSession,
    HostedSurface, Surfaces, restore_surface,
};
use crate::dock::{
    CloseDecision, CloseOutcome, ClosePlan, DockPlacement, DockRect, HostWindowId, MonitorBounds,
    PresentationReceipt, SurfaceId, SurfaceRole, records,
};

pub(super) struct Driver<A> {
    pub(super) session: HostSession,
    pub(super) app: A,
    pub(super) check_popup_lifetimes: bool,
    pub(super) gpu_recovery: GpuRecovery,
}

struct StartupWindow {
    id: HostWindowId,
    active: Option<SurfaceId>,
    attributes: WindowAttributes,
    container: Option<DockRect>,
}

impl HostSession {
    fn startup_windows(
        &self,
        monitors: &[MonitorHandle],
        work_areas: &[MonitorBounds],
    ) -> Vec<StartupWindow> {
        if self.restored_windows.is_empty() {
            return vec![StartupWindow {
                id: HostWindowId::PRIMARY,
                active: Some(SurfaceId::ROOT),
                attributes: window_attributes(&self.config),
                container: None,
            }];
        }
        self.restored_windows
            .iter()
            .map(|&(id, geometry)| {
                let (geometry, monitor) = geometry.clamped(work_areas);
                let monitor = monitor.and_then(|index| monitors.get(index)).cloned();
                StartupWindow {
                    id,
                    active: self.dock.active_surface(id),
                    attributes: restored_window_attributes(&self.config, geometry, monitor),
                    container: Some(DockRect::new(
                        [0.0; 2],
                        geometry.size.map(|extent| extent as f32),
                    )),
                }
            })
            .collect()
    }
}

pub(super) fn drain_actions(
    app: &mut impl HostApp,
    clipboard: &mut ClipboardService,
    (_window, surface): (HostWindowId, SurfaceId),
    ui: &mut HostedSurface,
    event: Option<&InputEvent>,
    response: &mut InputResponse,
    text: &mut fret_core::text::TextLayoutCache,
) -> Vec<HostCommand> {
    let attempts: Vec<_> = ui.tree.drain_dismiss_attempts().collect();
    for attempt in attempts {
        let accept = app.accept_dismiss_attempt(surface, ui, attempt);
        if accept && ui.controls.manages_dismissal(attempt.root) {
            response.consumed |= ui
                .controls
                .dismiss_attempt(&mut ui.tree, &mut ui.store, attempt);
        } else {
            let _ = ui.tree.resolve_dismiss_attempt(attempt, accept);
        }
    }
    ui.store
        .resolve_authored_events(&mut ui.tree, |event, action, prompt| {
            app.confirm_authored_action(surface, event, action, prompt)
        });
    #[cfg(feature = "devtools")]
    if let Err(error) = ui.inspector_actions(surface, app, event, response) {
        app.on_error(_window, &error.to_string());
    }
    let commands = app.on_actions(surface, ui, event, response, clipboard, text);
    for action in ui.store.drain_actions(&mut ui.tree) {
        app.unhandled_action(surface, action);
    }
    let cues = ui.tree.drain_cues().collect::<Vec<_>>();
    if !cues.is_empty() {
        #[cfg(feature = "devtools")]
        ui.inspector_cues(&cues);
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
    (_window, surface): (HostWindowId, SurfaceId),
    text: &mut fret_core::text::TextLayoutCache,
) -> Vec<HostCommand> {
    let Some((ui, lifecycle)) = surfaces.get_mut(&surface) else {
        return Vec::new();
    };
    let mut commands = Vec::new();
    if ui.tree.has_pending_drag_events() {
        commands.extend(drain_actions(
            app,
            clipboard,
            (_window, surface),
            ui,
            None,
            &mut InputResponse::default(),
            text,
        ));
    }
    ui.suspend();
    commands.extend(drain_actions(
        app,
        clipboard,
        (_window, surface),
        ui,
        None,
        &mut InputResponse::default(),
        text,
    ));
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
    fn open_startup_windows(&mut self, event_loop: &ActiveEventLoop) -> Result<(), HostError> {
        let monitors = if self.session.restored_windows.is_empty() {
            Vec::new()
        } else {
            event_loop.available_monitors().collect()
        };
        let primary = (!monitors.is_empty())
            .then(|| event_loop.primary_monitor())
            .flatten();
        #[cfg(target_os = "linux")]
        let desktop_work_area = (!monitors.is_empty())
            .then(|| super::window::workspace_x11_work_area(event_loop))
            .flatten();
        let work_areas: Vec<_> = monitors
            .iter()
            .map(|monitor| {
                workspace_monitor_bounds(
                    monitor,
                    primary.as_ref() == Some(monitor),
                    #[cfg(target_os = "macos")]
                    &self.session.config,
                    #[cfg(target_os = "linux")]
                    desktop_work_area,
                )
            })
            .collect();
        let windows = self.session.startup_windows(&monitors, &work_areas);
        let options = WindowOptions::from(&self.session.config);
        let mut opened = Vec::with_capacity(windows.len());
        for StartupWindow {
            id,
            active,
            attributes,
            container,
        } in windows
        {
            if let Some(container) = container {
                self.session.dock.clamp_contained(id, container);
            }
            self.session.open(event_loop, id, attributes, options)?;
            opened.push((id, active));
        }
        if self.session.restored_windows.is_empty() {
            let _ = self
                .session
                .dock
                .register(SurfaceId::ROOT, HostWindowId::PRIMARY);
        }
        self.session.restored_windows.clear();
        for &surface in self.session.surfaces.keys() {
            self.session
                .dock
                .set_surface_role(surface, self.app.surface_role(surface));
        }
        let now = Instant::now();
        for (id, active) in opened {
            let window = self.session.windows.get_mut(&id).expect("opened window");
            self.session
                .dock
                .clamp_contained(id, window.dock_container());
            window.show(active, &mut self.session.surfaces, now);
            // An empty window has no panel frame to trigger the normal reveal.
            if active.is_none() {
                window.window.set_visible(true);
                window.revealed = true;
            }
            window.window.request_redraw();
            self.sync_environment(id, event_loop.system_theme(), false);
            self.sync_window_input(event_loop, id);
            self.report_layout(id);
        }
        self.publish_document_context();
        Ok(())
    }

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
                        None,
                        Some((
                            window_attributes(&config),
                            zoom,
                            WindowOptions::from(&config),
                        )),
                    )
                    .map(|_| ())
                }
                Dock {
                    surface,
                    window,
                    placement,
                } => self
                    .present_at(event_loop, surface, window, placement, None, None)
                    .map(|_| ()),
                CloseTab(surface) => self.close_tab(event_loop, surface),
                OpenPopup(popup) => self.open_popup(event_loop, popup),
                ClosePopup(surface) => {
                    self.close_popup(event_loop, surface);
                    Ok(())
                }
                Show(surface) => {
                    let window = host.dock.window(surface).unwrap_or(HostWindowId::PRIMARY);
                    self.present_at(event_loop, surface, window, DockPlacement::Tab, None, None)
                        .map(|_| ())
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
                        self.sync_dock_container(id);
                    }
                    self.sync_environment(id, None, false);
                    Ok(())
                }
                command @ (SetSplitRatio { .. } | SnapshotWorkspace) => {
                    self.workspace_command(command)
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
                command @ (SetTitle { .. }
                | SetIcon { .. }
                | SetMaximized { .. }
                | SetMinimized { .. }
                | SetFullscreen { .. }
                | DragWindow { .. }
                | DragResizeWindow { .. }
                | SetWindowLevel { .. }
                | RequestUserAttention { .. }
                | SetDocumentEdited { .. }) => {
                    let unhandled = super::commands::dispatch_window_action(
                        command,
                        &mut self.app,
                        |id, action| {
                            live_window(&mut host.windows, id)
                                .map_or(Ok(()), |window| action.apply(&window.window))
                        },
                    );
                    debug_assert!(unhandled.is_none());
                    Ok(())
                }
            };
            if let Err(error) = result {
                self.app.on_error(HostWindowId::PRIMARY, &error.to_string());
            }
        }
    }

    fn workspace_command(&mut self, command: HostCommand) -> Result<(), HostError> {
        match command {
            HostCommand::SetSplitRatio {
                window,
                path,
                ratio,
            } => {
                if !self.session.dock.set_split_ratio(window, &path, ratio) {
                    return Err(HostError::Dock);
                }
                self.report_layout(window);
            }
            HostCommand::SnapshotWorkspace => {
                let layout = self
                    .session
                    .snapshot_workspace(|surface| self.app.workspace_panel_key(surface));
                self.app.workspace_snapshot(layout);
            }
            _ => return Err(HostError::Dock),
        }
        Ok(())
    }

    records! {
        pub(super) fn present_at(
            &mut self, event_loop: &ActiveEventLoop, surface: SurfaceId, id: HostWindowId,
            placement: DockPlacement, role: Option<SurfaceRole>,
            create: Option<(WindowAttributes, f64, WindowOptions)>,
        ) -> Result<Option<crate::dock::PresentationTicket>, HostError> {
            let source = self.session.dock.window(surface);
            if !self.presentation_available(source, id, create.is_some()) {
                return Err(HostError::Dock);
            }
            let role = role.or_else(|| source.is_none().then(|| self.app.surface_role(surface)));
            let host = &mut self.session;
            if !host.surfaces.contains_key(&surface)
                    && (source.is_none()
                        || !restore_surface(&mut self.app, &mut host.surfaces, surface))
            {
                return Err(HostError::Dock);
            }
            let transfer = (source != Some(id) || placement != DockPlacement::Tab || role.is_some()).then(|| {
                    match role {
                        Some(role) => host.dock.begin_presentation_with_role(surface, id, placement, role),
                        None => host.dock.begin_presentation_at(surface, id, placement),
                    }.ok_or(HostError::Dock)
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
                let window = host.windows.get_mut(&id).ok_or(HostError::Dock)?;
                window.coordinates.set_zoom(zoom);
                host.dock.clamp_contained(id, window.dock_container());
            }
            let window = host.windows.get_mut(&id).ok_or(HostError::Dock)?;
            if window.active != Some(surface) || transfer.is_some() {
                window.pending = Some((surface, transfer));
            } else {
                window.pending = None;
            }
            window.window.request_redraw();
            Ok(transfer)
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
            self.publish_document_context();
            self.session.clear_drag(event_loop, Some(plan.window()));
            self.session.retire(event_loop, plan.window());
            let commands = surfaces.into_iter().flat_map(|surface| self.destroy_surface(event_loop, surface)).collect();
            self.sync_popups(event_loop, plan.window());
            self.commands(event_loop, commands);
        }
        pub(super) fn suspend(&mut self, event_loop: &ActiveEventLoop, surface: SurfaceId) {
            let commands = self.suspend_tab(event_loop, surface);
            self.commands(event_loop, commands);
        }
    }

    fn presentation_available(
        &self,
        source: Option<HostWindowId>,
        id: HostWindowId,
        creating: bool,
    ) -> bool {
        let host = &self.session;
        !host.exiting
            && host.exit_pending.is_none()
            && !host.deferred_close.contains_key(&id)
            && !source
                .and_then(|id| host.windows.get(&id))
                .is_some_and(|w| w.popup.is_some())
            && host.windows.get(&id).map_or(creating, |w| {
                !w.retiring
                    && !w.occluded
                    && w.popup.is_none()
                    && !matches!(w.pending, Some((_, Some(_))))
            })
    }

    fn suspend_tab(
        &mut self,
        event_loop: &ActiveEventLoop,
        surface: SurfaceId,
    ) -> Vec<HostCommand> {
        if self
            .session
            .surfaces
            .get(&surface)
            .is_some_and(|(_, lifecycle)| *lifecycle == KeepLifecycle::Destroy)
        {
            self.settle_surface_drag(event_loop, surface);
        }
        suspend_surface(
            &mut self.app,
            &mut self.session.clipboard,
            &mut self.session.surfaces,
            (
                self.session
                    .dock
                    .window(surface)
                    .unwrap_or(HostWindowId::PRIMARY),
                surface,
            ),
            &mut self.session.text,
        )
    }

    fn destroy_surface(
        &mut self,
        event_loop: &ActiveEventLoop,
        surface: SurfaceId,
    ) -> Vec<HostCommand> {
        if let Some((_, lifecycle)) = self.session.surfaces.get_mut(&surface) {
            *lifecycle = KeepLifecycle::Destroy;
        }
        self.suspend_tab(event_loop, surface)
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
        let commands = self.destroy_surface(event_loop, surface);
        self.publish_document_context();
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

    fn publish_document_context(&mut self) {
        self.app
            .active_document_context(self.session.active_document_context());
    }

    fn sync_dock_container(&mut self, id: HostWindowId) {
        if let Some(window) = self.session.windows.get(&id)
            && self
                .session
                .dock
                .clamp_contained(id, window.dock_container())
        {
            self.report_layout(id);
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
        self.publish_document_context();
        let surfaces: Vec<_> = self.session.surfaces.keys().copied().collect();
        for surface in surfaces {
            self.destroy_surface(event_loop, surface);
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

impl<A: HostApp> ApplicationHandler<HostEvent> for Driver<A> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.session.fatal.is_some() || self.session.windows.contains_key(&HostWindowId::PRIMARY)
        {
            return;
        }
        if let Err(error) = self.open_startup_windows(event_loop) {
            self.session.fatal = Some(error);
            event_loop.exit();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: HostEvent) {
        self.flush_mouse_motion(event_loop);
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

#[cfg(test)]
#[path = "../../../tests/support/native_shutdown.rs"]
mod native_shutdown;

#[cfg(test)]
mod workspace_tests {
    use std::collections::HashMap;

    use fret_core::{NodeKind, NodeStyle, UiTree};
    use winit::dpi::{LogicalSize, PhysicalPosition};
    use winit::window::Fullscreen;

    use super::*;
    use crate::dock::{SavedWorkspaceLayout, SplitBranch, WindowMode, WorkspaceLayout};
    use crate::session::{HostConfig, gpu::GpuOwnership, window::workspace_position};

    fn surface() -> HostedSurface {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        HostedSurface::new(tree, Default::default(), Default::default(), root)
    }

    fn headless_session(config: HostConfig) -> HostSession {
        HostSession::with_instance(
            config,
            surface(),
            GpuOwnership::Owned(Default::default()),
            None,
        )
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
        let mut session = HostSession::with_instance(
            HostConfig::default(),
            panel(1),
            GpuOwnership::Owned(Default::default()),
            None,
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

    #[test]
    fn restored_workspace_maps_installed_surfaces_to_startup_windows() {
        let saved: SavedWorkspaceLayout = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "windows": [
                {"mode": "maximized", "size": [1100, 720], "position": [-80, 40], "active": "inspect", "layout": {
                    "kind": "split", "axis": "horizontal", "ratio": 0.625,
                    "first": {"kind": "tabs", "panels": ["editor"], "active": "editor"},
                    "second": {"kind": "tabs", "panels": ["uninstalled", "inspect"], "active": "inspect"}
                }},
                {"mode": "windowed", "size": [640, 480], "layout": {"kind": "tabs", "panels": ["uninstalled"]}},
                {"mode": "fullscreen", "size": [960, 540], "layout": {"kind": "tabs", "panels": ["preview"]}}
            ]
        })).unwrap();
        let mut config = HostConfig::new("Restored workspace", 800, 600);
        config.position = Some([20, 30]);
        let mut session = headless_session(config);
        let inspect = SurfaceId(87);
        let preview = SurfaceId(94);
        assert!(session.add_tab(inspect, surface(), KeepLifecycle::Keep));
        assert!(session.add_tab(preview, surface(), KeepLifecycle::Keep));
        let panels = HashMap::from([
            ("editor", SurfaceId::ROOT),
            ("inspect", inspect),
            ("preview", preview),
            ("uninstalled", SurfaceId(99)),
        ]);

        session
            .restore_workspace(&saved, |key| panels.get(key).copied(), &[])
            .unwrap();

        let startup = session.startup_windows(&[], &[]);
        let [primary, floating] = startup.as_slice() else {
            panic!("expected two startup windows");
        };
        assert_eq!(primary.id, HostWindowId::PRIMARY);
        assert_eq!(primary.active, Some(inspect));
        assert_eq!(
            primary.attributes.inner_size,
            Some(LogicalSize::new(1100_u32, 720).into())
        );
        assert_eq!(
            primary.attributes.position,
            Some(workspace_position([-80, 40]))
        );
        assert!(primary.attributes.maximized);
        assert_eq!(floating.id, HostWindowId(2));
        assert_eq!(floating.active, Some(preview));
        assert_eq!(
            floating.attributes.inner_size,
            Some(LogicalSize::new(960_u32, 540).into())
        );
        assert_eq!(floating.attributes.position, None);
        assert_eq!(
            floating.attributes.fullscreen,
            Some(Fullscreen::Borderless(None))
        );
        assert_eq!(session.next_window, 3);
        assert!(session.windows.is_empty());
        assert!(session.instance.is_none());

        assert!(
            matches!(session.dock.layout(primary.id), Some(WorkspaceLayout::Split { ratio, .. }) if *ratio == 0.625)
        );
        assert_eq!(
            session.dock.surfaces(primary.id).collect::<Vec<_>>(),
            [SurfaceId::ROOT, inspect]
        );
        assert_eq!(session.dock.window(SurfaceId(99)), None);
        let keys: HashMap<_, _> = panels.into_iter().map(|(key, id)| (id, key)).collect();
        let snapshot = session.snapshot_workspace(|id| keys.get(&id).copied());
        assert_eq!(snapshot.windows.len(), 2);
        assert_eq!(snapshot.windows[0].active.as_deref(), Some("inspect"));
        assert_eq!(snapshot.windows[1].geometry.mode, WindowMode::Fullscreen);
    }

    #[test]
    fn startup_reclamps_a_workspace_restored_without_monitors() {
        let preview = SurfaceId(2);
        let saved: SavedWorkspaceLayout = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "windows": [
                {"mode": "windowed", "size": [800, 600], "position": [40, 80], "layout": {"kind": "tabs", "panels": ["editor"]}},
                {"mode": "windowed", "size": [1600, 1000], "position": [2200, -200], "layout": {"kind": "tabs", "panels": ["preview"]}}
            ]
        })).unwrap();
        let mut session = headless_session(HostConfig::default());
        assert!(session.add_tab(preview, surface(), KeepLifecycle::Keep));
        session
            .restore_workspace(
                &saved,
                |key| match key {
                    "editor" => Some(SurfaceId::ROOT),
                    "preview" => Some(preview),
                    _ => None,
                },
                &[],
            )
            .unwrap();
        assert_eq!(session.restored_windows[1].1.position, Some([2200, -200]));

        let live = [MonitorBounds {
            position: [0, 32],
            size: [1400, 870],
            scale_factor: 1.0,
            primary: true,
        }];
        let startup = session.startup_windows(&[], &live);
        let [primary, floating] = startup.as_slice() else {
            panic!("expected two startup windows")
        };
        assert_eq!(
            primary.attributes.position,
            Some(workspace_position([40, 80]))
        );
        assert_eq!(
            floating.attributes.position,
            Some(workspace_position([0, 32]))
        );
        assert_eq!(
            floating.attributes.inner_size,
            Some(LogicalSize::new(1400_u32, 870).into())
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_workspace_uses_desktop_points_across_mixed_dpi_monitors() {
        use winit::dpi::PhysicalSize;

        use crate::session::window::sampled_workspace_geometry;

        let work_areas = [
            MonitorBounds {
                position: [0, 30],
                size: [1920, 1000],
                scale_factor: 1.0,
                primary: true,
            },
            MonitorBounds {
                position: [1920, -180],
                size: [1512, 980],
                scale_factor: 1.0,
                primary: false,
            },
        ];
        for (scale, position, size, expected_monitor) in [
            (1.0, [1600, 75], [300, 400], 0),
            (2.0, [2220, -100], [780, 500], 1),
        ] {
            let [x, y] = position;
            let geometry = sampled_workspace_geometry(
                WindowMode::Windowed,
                LogicalSize::new(size[0], size[1]).to_physical::<u32>(scale),
                Some(winit::dpi::LogicalPosition::new(x, y).to_physical::<i32>(scale)),
                scale,
            );
            assert_eq!(geometry.position, Some(position));
            assert_eq!(geometry.size, size);
            assert_eq!(
                geometry.clamped(&work_areas),
                (geometry, Some(expected_monitor))
            );
            let attributes = restored_window_attributes(&HostConfig::default(), geometry, None);
            for startup_scale in [1.0, 2.0] {
                assert_eq!(
                    attributes
                        .position
                        .unwrap()
                        .to_logical::<i32>(startup_scale),
                    winit::dpi::LogicalPosition::new(x, y)
                );
                assert_eq!(
                    attributes
                        .inner_size
                        .unwrap()
                        .to_physical::<u32>(startup_scale),
                    PhysicalSize::new(
                        (f64::from(size[0]) * startup_scale) as u32,
                        (f64::from(size[1]) * startup_scale) as u32
                    )
                );
            }
        }
    }

    #[test]
    fn split_ratio_command_reports_layout_and_round_trips_through_workspace_snapshot() {
        #[derive(Default)]
        struct App {
            layouts: Vec<(HostWindowId, WorkspaceLayout)>,
            snapshot: Option<SavedWorkspaceLayout>,
        }
        impl HostApp for App {
            fn dock_layout(&mut self, window: HostWindowId, layout: &WorkspaceLayout) {
                self.layouts.push((window, layout.clone()));
            }

            fn workspace_panel_key(&self, surface: SurfaceId) -> Option<&str> {
                match surface.0 {
                    1 => Some("editor"),
                    2 => Some("inspector"),
                    3 => Some("preview"),
                    _ => None,
                }
            }

            fn workspace_snapshot(&mut self, snapshot: SavedWorkspaceLayout) {
                self.snapshot = Some(snapshot);
            }
        }
        let saved: SavedWorkspaceLayout = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "windows": [{"mode": "windowed", "size": [800, 600], "layout": {
                "kind": "split", "axis": "horizontal", "ratio": 0.5,
                "first": {"kind": "tabs", "panels": ["editor"]},
                "second": {"kind": "split", "axis": "vertical", "ratio": 0.5,
                    "first": {"kind": "tabs", "panels": ["inspector"]},
                    "second": {"kind": "tabs", "panels": ["preview"]}
                }
            }}]
        }))
        .unwrap();
        let mut session = headless_session(HostConfig::default());
        let mut fresh = headless_session(HostConfig::default());
        for (host, inspector, preview) in [
            (&mut session, SurfaceId(2), SurfaceId(3)),
            (&mut fresh, SurfaceId(4), SurfaceId(5)),
        ] {
            assert!(host.add_tab(inspector, surface(), KeepLifecycle::Keep));
            assert!(host.add_tab(preview, surface(), KeepLifecycle::Keep));
        }
        let panels = |key: &str, ids: [SurfaceId; 2]| match key {
            "editor" => Some(SurfaceId::ROOT),
            "inspector" => Some(ids[0]),
            "preview" => Some(ids[1]),
            _ => None,
        };
        session
            .restore_workspace(&saved, |key| panels(key, [SurfaceId(2), SurfaceId(3)]), &[])
            .unwrap();
        let mut driver = Driver {
            session,
            app: App::default(),
            check_popup_lifetimes: false,
            gpu_recovery: Default::default(),
        };
        let primary = HostWindowId::PRIMARY;
        assert!(
            driver
                .workspace_command(HostCommand::SetSplitRatio {
                    window: primary,
                    path: vec![SplitBranch::First],
                    ratio: 0.4
                })
                .is_err()
        );
        assert!(driver.app.layouts.is_empty());
        driver
            .workspace_command(HostCommand::SetSplitRatio {
                window: primary,
                path: vec![SplitBranch::Second],
                ratio: 0.375,
            })
            .unwrap();
        let check = |layout: &WorkspaceLayout, preview| {
            let WorkspaceLayout::Split { ratio, second, .. } = layout else {
                panic!("expected a split")
            };
            assert_eq!(*ratio, 0.5);
            let WorkspaceLayout::Split { ratio, second, .. } = second.as_ref() else {
                panic!("expected nested split")
            };
            assert_eq!(*ratio, 0.375);
            assert_eq!(second.surfaces().collect::<Vec<_>>(), [preview]);
        };
        let [(window, layout)] = driver.app.layouts.as_slice() else {
            panic!("expected one layout update")
        };
        assert_eq!(*window, primary);
        check(layout, SurfaceId(3));
        driver
            .workspace_command(HostCommand::SnapshotWorkspace)
            .unwrap();
        let snapshot = driver.app.snapshot.unwrap();
        fresh
            .restore_workspace(
                &snapshot,
                |key| panels(key, [SurfaceId(4), SurfaceId(5)]),
                &[],
            )
            .unwrap();
        check(fresh.dock.layout(primary).unwrap(), SurfaceId(5));
    }

    #[test]
    fn startup_without_saved_windows_uses_the_primary_config() {
        let mut config = HostConfig::new("Default startup", 712, 492);
        config.position = Some([50, 80]);
        let session = headless_session(config);
        let startup = session.startup_windows(&[], &[]);
        let [primary] = startup.as_slice() else {
            panic!("expected a primary window");
        };
        assert_eq!(primary.id, HostWindowId::PRIMARY);
        assert_eq!(primary.active, Some(SurfaceId::ROOT));
        assert_eq!(
            primary.attributes.inner_size,
            Some(LogicalSize::new(712_u32, 492).into())
        );
        assert_eq!(
            primary.attributes.position,
            Some(PhysicalPosition::new(50, 80).into())
        );
        assert_eq!(session.next_window, 2);
    }
}
