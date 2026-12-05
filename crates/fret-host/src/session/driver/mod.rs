//! Native event-loop orchestration and docking commands.

mod dock_paint;
mod drag;
mod input;
mod redraw;

pub(super) use drag::MouseDrag;
pub(super) use input::{DockScroll, MouseMotionBatch};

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
    ActiveDocumentPane, ClipboardService, CloseDecision, ClosePlan, CloseReason, HostApp,
    HostCommand, HostError, HostEvent, HostSession, HostedSurface, SurfaceRole, Surfaces,
    restore_surface,
};
use crate::{HostWindowId, SurfaceId};

pub(super) struct Driver<A> {
    pub(super) session: HostSession,
    pub(super) app: A,
    pub(super) check_popup_lifetimes: bool,
    pub(super) gpu_recovery: GpuRecovery,
}

impl HostSession {
    fn accessibility_blocked(&mut self, id: HostWindowId, event: &AccessEventKind) -> bool {
        let surface_has_modal = |surface| {
            self.surfaces
                .get(&surface)
                .is_some_and(|(ui, _)| ui.tree.active_modal_for(ui.root, ui.root).is_some())
        };
        let owns_modal = |id| {
            self.windows.get(&id).is_some_and(|window| {
                !window.retiring
                    && (window.active.is_some_and(surface_has_modal)
                        || id == HostWindowId::PRIMARY
                            && self.dock.as_ref().is_some_and(|dock| {
                                dock.presented.as_ref().is_some_and(|frame| {
                                    frame
                                        .panes
                                        .panes()
                                        .iter()
                                        .any(|pane| surface_has_modal(dock.surface(pane.item)))
                                })
                            }))
            })
        };
        accessibility_blocked_by_modal(
            id,
            event,
            &mut self.modal_lock_window_id,
            self.windows.keys().copied(),
            owns_modal,
        )
    }
}

fn accessibility_blocked_by_modal(
    id: HostWindowId,
    event: &AccessEventKind,
    lock: &mut Option<HostWindowId>,
    windows: impl Iterator<Item = HostWindowId>,
    owns_modal: impl Fn(HostWindowId) -> bool,
) -> bool {
    if !matches!(event, AccessEventKind::ActionRequested(_)) {
        return false;
    }
    if lock.is_none_or(|owner| !owns_modal(owner)) {
        *lock = windows.filter(|&id| owns_modal(id)).min();
    }
    lock.is_some_and(|owner| owner != id)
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
        let id = HostWindowId::PRIMARY;
        let host = &mut self.session;
        let attributes = window_attributes(&host.config);
        let options = WindowOptions::from(&host.config);
        host.open(event_loop, id, attributes, options)?;
        let window = host.windows.get_mut(&id).ok_or(HostError::Dock)?;
        if host.dock.is_none() {
            window.pending = Some(SurfaceId::ROOT);
        }
        window.window.request_redraw();
        Ok(())
    }

    fn commands(&mut self, event_loop: &ActiveEventLoop, commands: Vec<HostCommand>) {
        for command in commands {
            if let Err(error) = self.command(event_loop, command) {
                self.app.on_error(HostWindowId::PRIMARY, &error.to_string());
            }
        }
    }

    fn command(
        &mut self,
        event_loop: &ActiveEventLoop,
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
            DockPane(surface) => {
                host.dock
                    .as_mut()
                    .ok_or(HostError::Dock)?
                    .dock_back(surface)?;
                self.request_dock_redraw();
            }
            Show(surface) => {
                if let Some(id) = host.window_for_surface(surface)
                    && id != HostWindowId::PRIMARY
                {
                    if let Some(window) = live_window(&mut host.windows, id) {
                        window.window.focus_window();
                        window.window.request_redraw();
                    }
                    return Ok(());
                }
                if !restore_surface(&mut self.app, &mut host.surfaces, surface) {
                    return Err(HostError::Dock);
                }
                if let Some(dock) = &mut host.dock {
                    dock.show(surface)?;
                    self.request_dock_redraw();
                } else if let Some(window) = live_window(&mut host.windows, HostWindowId::PRIMARY) {
                    window.pending = (window.active != Some(surface)).then_some(surface);
                    window.window.request_redraw();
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
                    window.window.request_redraw();
                }
                self.sync_environment(id, None, false);
            }
            SnapshotWorkspace => self.app.workspace_snapshot(host.snapshot_workspace()?),
            Redraw(surface) | FlushSemantics(surface) => {
                let flush = matches!(command, FlushSemantics(_));
                if let Some(id) = host.window_for_surface(surface)
                    && let Some(window) = live_window(&mut host.windows, id)
                {
                    window.semantic_flush |= flush;
                    window.window.request_redraw();
                }
            }
            #[cfg(feature = "vello")]
            RemoveVelloLayer(texture) => {
                let _ = host.remove_vello_layer(texture);
            }
            SetPointerLock { window, owner } => {
                if !live_window(&mut host.windows, window)
                    .is_some_and(|window| window.set_lock(owner))
                {
                    return Err(HostError::Dock);
                }
            }
            Exit => self.request_exit(event_loop),
            command => {
                let unhandled = super::commands::dispatch_window_action(
                    command,
                    &mut self.app,
                    |id, action| {
                        live_window(&mut host.windows, id)
                            .map_or(Ok(()), |window| action.apply(&window.window))
                    },
                );
                debug_assert!(unhandled.is_none());
            }
        }
        Ok(())
    }

    pub(super) fn request_dock_redraw(&self) {
        if let Some(window) = self.session.windows.get(&HostWindowId::PRIMARY) {
            window.window.request_redraw();
        }
    }

    pub(super) fn open_independent(
        &mut self,
        event_loop: &ActiveEventLoop,
        surface: SurfaceId,
        id: HostWindowId,
        attributes: WindowAttributes,
        options: WindowOptions,
    ) -> Result<(), HostError> {
        let host = &mut self.session;
        if host.exiting
            || host.exit_pending.is_some()
            || host.window_for_surface(surface).is_some()
            || !restore_surface(&mut self.app, &mut host.surfaces, surface)
        {
            return Err(HostError::Dock);
        }
        host.open(event_loop, id, attributes, options)?;
        let window = host.windows.get_mut(&id).ok_or(HostError::Dock)?;
        window.pending = Some(surface);
        window.window.request_redraw();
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
        event_loop: &ActiveEventLoop,
        surface: SurfaceId,
    ) -> Result<(), HostError> {
        if self.session.exiting || self.session.exit_pending.is_some() {
            return Err(HostError::Dock);
        }
        let id = self
            .session
            .window_for_surface(surface)
            .ok_or(HostError::Dock)?;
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
        event_loop: &ActiveEventLoop,
    ) -> Result<(), HostError> {
        let Some(dock) = &self.session.dock else {
            return Ok(());
        };
        let plans: Vec<_> = dock
            .host
            .session()
            .pending_content_close_plans()
            .filter_map(|plan| {
                if self
                    .session
                    .deferred_pane_close
                    .values()
                    .any(|(_, pending)| pending.request() == plan.request())
                {
                    return None;
                }
                let surfaces = plan
                    .items()
                    .iter()
                    .map(|item| dock.surface(item.item()))
                    .collect();
                Some((plan, surfaces))
            })
            .collect();
        for (plan, surfaces) in plans {
            let host_plan = self.make_close_plan(HostWindowId::PRIMARY, surfaces);
            let decision = self.app.on_close(&host_plan, CloseReason::Window);
            self.session
                .deferred_pane_close
                .insert(host_plan.generation, (host_plan.clone(), plan));
            self.close(event_loop, host_plan, decision);
        }
        Ok(())
    }

    fn close(&mut self, event_loop: &ActiveEventLoop, plan: ClosePlan, decision: CloseDecision) {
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
                    Ok(()) => self.request_dock_redraw(),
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

    pub(super) fn suspend(&mut self, event_loop: &ActiveEventLoop, surface: SurfaceId) {
        self.settle_surface_drag(event_loop, surface);
        let host = &mut self.session;
        let id = host
            .window_for_surface(surface)
            .unwrap_or(HostWindowId::PRIMARY);
        let commands = suspend_surface(
            &mut self.app,
            &mut host.clipboard,
            &mut host.surfaces,
            (id, surface),
            &mut host.text,
        );
        self.commands(event_loop, commands);
    }

    fn destroy_surface(&mut self, event_loop: &ActiveEventLoop, surface: SurfaceId) {
        if let Some((_, lifecycle)) = self.session.surfaces.get_mut(&surface) {
            *lifecycle = KeepLifecycle::Destroy;
        }
        self.suspend(event_loop, surface);
    }

    fn request_close(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
        if self.session.exiting || self.session.exit_pending.is_some() {
            return;
        }
        if id == HostWindowId::PRIMARY {
            self.request_exit(event_loop);
        } else if !self.session.deferred_close.contains_key(&id) {
            let surfaces = self.session.window_surfaces(id);
            let plan = self.make_close_plan(id, surfaces);
            let decision = self.app.on_close(&plan, CloseReason::Window);
            self.session.deferred_close.insert(id, plan.clone());
            self.close(event_loop, plan, decision);
        }
    }

    fn request_exit(&mut self, event_loop: &ActiveEventLoop) {
        if self.session.exiting || self.session.exit_pending.is_some() {
            return;
        }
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

    fn resolve_exit(&mut self, event_loop: &ActiveEventLoop) {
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

    fn force_shutdown(&mut self, event_loop: &ActiveEventLoop) {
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
                if self.session.accessibility_blocked(id, &event.window_event) {
                    return;
                }
                if id == HostWindowId::PRIMARY
                    && let Some(dock) = &mut self.session.dock
                {
                    match event.window_event {
                        AccessEventKind::InitialTreeRequested => {
                            dock.a11y.set_active(true);
                            self.request_dock_redraw();
                        }
                        AccessEventKind::AccessibilityDeactivated => dock.a11y.set_active(false),
                        AccessEventKind::ActionRequested(request) => {
                            if !dock
                                .presented
                                .as_ref()
                                .is_some_and(|frame| frame.panes.matches(dock.host.session()))
                            {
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
                            let focus = request.action == accesskit::Action::Focus;
                            let host = &mut self.session;
                            let bridge =
                                &host.dock.as_ref().expect("dock window").a11y.panes[&surface];
                            let (ui, _) = host.surfaces.get_mut(&surface).expect("published pane");
                            if !ui.accessibility_action(surface, &mut self.app, bridge, request) {
                                return;
                            }
                            if focus {
                                let previous = self.session.active_document_context();
                                self.change_dock_focus(event_loop, Some(surface));
                                self.publish_document_change(previous);
                                self.report_dock_focus();
                            }
                            let host = &mut self.session;
                            if host.windows[&id].active == Some(surface) {
                                self.actions(event_loop, id, None, InputResponse::default());
                            } else if let Some((ui, _)) = host.surfaces.get_mut(&surface) {
                                let commands = drain_actions(
                                    &mut self.app,
                                    &mut host.clipboard,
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
    use fret_core::{NodeKind, NodeStyle, UiTree};

    use super::*;
    use crate::{HostConfig, session::gpu::GpuOwnership};

    fn surface() -> HostedSurface {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        HostedSurface::new(tree, Default::default(), Default::default(), root)
    }

    #[test]
    fn sibling_accesskit_actions_require_the_modal_lock_owner() {
        use accesskit::{Action, ActionRequest, NodeId, TreeId};

        let owner = HostWindowId::PRIMARY;
        let sibling = HostWindowId(2);
        let event = AccessEventKind::ActionRequested(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: NodeId(1),
            data: None,
        });
        let mut lock = None;
        let windows = [sibling, owner];
        let owns_modal = |id| id == owner;

        assert!(accessibility_blocked_by_modal(
            sibling,
            &event,
            &mut lock,
            windows.into_iter(),
            owns_modal,
        ));
        assert_eq!(lock, Some(owner));
        assert!(!accessibility_blocked_by_modal(
            owner,
            &event,
            &mut lock,
            windows.into_iter(),
            owns_modal,
        ));
        assert!(!accessibility_blocked_by_modal(
            sibling,
            &AccessEventKind::InitialTreeRequested,
            &mut lock,
            windows.into_iter(),
            owns_modal,
        ));
        assert!(!accessibility_blocked_by_modal(
            sibling,
            &event,
            &mut lock,
            windows.into_iter(),
            |_| false,
        ));
        assert_eq!(lock, None);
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
}
