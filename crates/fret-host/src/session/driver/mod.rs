//! Native event-loop orchestration and docking commands.

mod dock_paint;
mod drag;
#[cfg(test)]
mod hostile;
mod input;
mod redraw;

pub(super) use drag::MouseDrag;
pub(super) use input::{DockScroll, MouseMotionBatch};

use std::time::Instant;

use accesskit_winit::WindowEvent as AccessEventKind;
use fret_core::behaviors::KeepLifecycle;
use fret_core::{EditPhase, InputEvent, InputResponse, OccupantId, UiAction, UiCue, UiTree};
use fret_data::{DataStore, PathOrigin, WriterAuthority};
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
                    .panes
                    .panes()
                    .iter()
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
        !self.popup_route_is_live(id)
            || self.modal_input_lock().is_some_and(|lock| {
                lock.blocks_window(id, |window| self.authorized_popup_owner(window))
            })
    }

    pub(super) fn modal_blocks_target(
        &mut self,
        id: HostWindowId,
        surface: Option<SurfaceId>,
    ) -> bool {
        !self.popup_route_is_live(id)
            || self
                .modal_input_lock()
                .is_some_and(|lock| lock.blocks_target(self, id, surface))
    }
}

#[derive(Clone, Copy)]
struct EditWriter {
    occupant: Option<OccupantId>,
    authority: WriterAuthority,
    // Application-owned controllers can arbitrate their own mounted row projections.
    external_projection: bool,
}

fn select_edit_writer(
    controls: &fret_base::BaseRuntime,
    tree: &UiTree,
    store: &DataStore,
    action: &UiAction,
) -> Option<EditWriter> {
    let UiAction::SetPath {
        source,
        path,
        phase,
        reason,
        surface,
        ..
    } = *action
    else {
        return None;
    };
    let occupant = (surface.tree == tree.id())
        .then(|| tree.occupant_id(source))
        .flatten();
    let controller_writer = occupant
        .filter(|_| controls.edit_key_for_action(action).is_some())
        .map(|occupant| controls.resolve_writer_authority(tree, store, occupant));
    let authority = controller_writer
        .filter(|writer| match *writer {
            WriterAuthority::HostPath(port)
            | WriterAuthority::MountedLocalPath(port)
            | WriterAuthority::ProjectedHostPath { local: port, .. } => {
                path == port
                    || store
                        .vector_projection(port)
                        .is_some_and(|(base, _)| base == path)
            }
            _ => reason != fret_core::ChangeReason::Programmatic,
        })
        .unwrap_or_else(|| WriterAuthority::for_path(store, path, None));
    // A terminal cancellation can refer to a projection retained for its receipt.
    let authority = if phase == EditPhase::Cancel && store.origin(path) == Some(PathOrigin::Host) {
        WriterAuthority::HostPath(path)
    } else {
        authority
    };
    let base = store.vector_projection(path).map_or(path, |(base, _)| base);
    let external_projection = controller_writer.is_none()
        && (matches!(authority, WriterAuthority::MountedLocalPath(_))
            || phase == EditPhase::Cancel && store.origin(base) == Some(PathOrigin::Local))
        && store.row_projection(base).is_some();
    Some(EditWriter {
        occupant,
        authority,
        external_projection,
    })
}

impl EditWriter {
    fn is_host_owned(self) -> bool {
        matches!(
            self.authority,
            WriterAuthority::HostPath(_) | WriterAuthority::ProjectedHostPath { .. }
        )
    }

    fn is_live(self, tree: &UiTree, action: &UiAction) -> bool {
        matches!(
            action,
            UiAction::SetPath {
                phase: EditPhase::Cancel,
                ..
            }
        ) || self
            .occupant
            .is_some_and(|occupant| occupant.is_live_in(tree))
    }
}

type SelectedWriters = Vec<(UiAction, EditWriter)>;

fn select_pending_writers(ui: &mut HostedSurface) -> SelectedWriters {
    ui.tree.flush_drag_events();
    ui.tree
        .pending_actions()
        .iter()
        .filter_map(|action| {
            select_edit_writer(&ui.controls, &ui.tree, &ui.store, action)
                .map(|writer| (action.clone(), writer))
        })
        .collect()
}

fn take_selected_writer(writers: &mut SelectedWriters, action: &UiAction) -> Option<EditWriter> {
    let index = writers.iter().position(|(queued, _)| queued == action)?;
    Some(writers.remove(index).1)
}

// The data resolver visits local writes, authored events and actions in source order.
// Preserve that order while selecting host writers before any local path routing.
enum HostIntent {
    Action,
    Edit(UiAction, EditWriter),
}

/// Host effects released by a successful Data/Base publication (PublicationStage::PostPublishHostEffects).
/// The atomic publisher can supply its ordered intents at this boundary.
struct PostPublishHostEffects {
    actions: Vec<UiAction>,
    writers: SelectedWriters,
    cues: Vec<UiCue>,
}

fn stage_action_queue(
    app: &mut impl HostApp,
    surface: SurfaceId,
    ui: &mut HostedSurface,
    mut writers: SelectedWriters,
) -> SelectedWriters {
    let mut intents = Vec::new();
    let controls = &ui.controls;
    let forwarded = ui.store.drain_actions_intercepting(
        &mut ui.tree,
        |event, action, prompt| app.confirm_authored_action(surface, event, action, prompt),
        |tree, store, action| {
            let selected = take_selected_writer(&mut writers, action)
                .or_else(|| select_edit_writer(controls, tree, store, action));
            let Some(writer) = selected else {
                intents.push(HostIntent::Action);
                return false;
            };
            if !writer.is_live(tree, action) {
                return true;
            }
            if writer.is_host_owned() || writer.external_projection {
                intents.push(HostIntent::Edit(action.clone(), writer));
                return true;
            }
            if let UiAction::SetPath { path, .. } = action {
                return !matches!(writer.authority, WriterAuthority::MountedLocalPath(_))
                    || store.origin(*path) != Some(PathOrigin::Local);
            }
            false
        },
    );
    let mut forwarded = forwarded.into_iter();
    let mut selected = Vec::new();
    for intent in intents {
        let (action, writer) = match intent {
            HostIntent::Action => (forwarded.next(), None),
            HostIntent::Edit(action, writer) => {
                let action = if let (WriterAuthority::HostPath(_), UiAction::SetPath { path, .. }) =
                    (writer.authority, &action)
                {
                    if ui.store.origin(*path) == Some(PathOrigin::Host) {
                        ui.store.route_action(ui.tree.id(), action)
                    } else {
                        None
                    }
                } else {
                    Some(action)
                };
                (action, Some(writer))
            }
        };
        if let Some(action) = action {
            // Keep the path alive through reconciliation. In particular, Data retains
            // retired projections while their terminal actions remain queued.
            if ui.tree.try_emit_action(action.clone())
                && let Some(writer) = writer
            {
                selected.push((action, writer));
            }
        }
    }
    debug_assert!(forwarded.next().is_none());
    selected
}

fn publish_host_effects(
    app: &mut impl HostApp,
    surface: SurfaceId,
    ui: &mut HostedSurface,
    response: &mut InputResponse,
    text: &mut fret_core::text::TextLayoutCache,
    writers: SelectedWriters,
) -> Result<PostPublishHostEffects, HostError> {
    // The successful return from the runtime releases the publication guard. No
    // settlement callback or sink sees an intent when a mount rejects this batch.
    ui.flush_mounts_with_app(surface, text, app)?;

    // Dismissal and authored-action approvals run against the admitted state.
    // Their writes start a subsequent batch, with its own publication barrier.
    let revision = ui.store.value_revision();
    let attempts: Vec<_> = ui.tree.drain_dismiss_attempts().collect();
    let had_dismissals = !attempts.is_empty();
    for attempt in attempts {
        if !ui.tree.is_current_dismiss_attempt(attempt) {
            let _ = ui.tree.resolve_dismiss_attempt(attempt, false);
            continue;
        }
        let accept = app.accept_dismiss_attempt(surface, ui, attempt);
        if accept && ui.controls.manages_dismissal(attempt.root) {
            response.consumed |= ui
                .controls
                .dismiss_attempt(&mut ui.tree, &mut ui.store, attempt);
        } else {
            let _ = ui.tree.resolve_dismiss_attempt(attempt, accept);
        }
    }
    let mut writers = stage_action_queue(app, surface, ui, writers);
    if had_dismissals || ui.store.value_revision() != revision {
        ui.flush_mounts_with_app(surface, text, app)?;
    }
    ui.tree.flush_drag_events();
    let mut selected = Vec::new();
    let mut actions = Vec::new();
    let keep: Vec<_> = ui
        .tree
        .pending_actions()
        .iter()
        .map(|action| {
            let writer = take_selected_writer(&mut writers, action)
                .or_else(|| select_edit_writer(&ui.controls, &ui.tree, &ui.store, action));
            if writer.is_some_and(|writer| !writer.is_live(&ui.tree, action)) {
                return false;
            }
            if let Some(writer) = writer {
                selected.push((action.clone(), writer));
            }
            actions.push(action.clone());
            true
        })
        .collect();
    let mut keep = keep.into_iter();
    ui.tree
        .retain_actions(|_| keep.next().expect("queued action"));
    Ok(PostPublishHostEffects {
        actions,
        writers: selected,
        cues: ui.tree.drain_cues().collect(),
    })
}

pub(super) fn discard_unpublished_effects(ui: &mut HostedSurface) {
    let attempts: Vec<_> = ui.tree.drain_dismiss_attempts().collect();
    for attempt in attempts {
        let _ = ui.tree.resolve_dismiss_attempt(attempt, false);
    }
    ui.tree.take_authored_events();
    ui.tree.drain_actions().count();
    ui.tree.drain_cues().count();
}

fn reject_host_effects(
    app: &mut impl HostApp,
    window: HostWindowId,
    ui: &mut HostedSurface,
    response: &mut InputResponse,
    error: &HostError,
) -> Vec<HostCommand> {
    discard_unpublished_effects(ui);
    response.suppressed = true;
    response.pointer_lock = ui
        .tree
        .take_pointer_lock_request()
        .or(response.pointer_lock)
        .filter(|lock| !lock);
    app.on_error(window, &error.to_string());
    Vec::new()
}

pub(super) fn drain_actions(
    app: &mut impl HostApp,
    clipboard: &mut ClipboardService,
    (window, surface): (HostWindowId, SurfaceId),
    ui: &mut HostedSurface,
    event: Option<&InputEvent>,
    response: &mut InputResponse,
    text: &mut fret_core::text::TextLayoutCache,
) -> Vec<HostCommand> {
    let writers = select_pending_writers(ui);
    let effects = match publish_host_effects(app, surface, ui, response, text, writers) {
        Ok(effects) => effects,
        Err(error) => return reject_host_effects(app, window, ui, response, &error),
    };
    #[cfg(feature = "devtools")]
    let effects = {
        let has_inspector_actions = ui.inspector.is_open() && !effects.actions.is_empty();
        if let Err(error) = ui.inspector_actions(surface, app, event, response) {
            return reject_host_effects(app, window, ui, response, &error.into());
        }
        if has_inspector_actions {
            // An inspector reset can retire a queued Live write and issue its Cancel.
            // Publish that internal change before the application's sink sees the queue.
            match publish_host_effects(app, surface, ui, response, text, effects.writers) {
                Ok(mut next) => {
                    let mut cues = effects.cues;
                    cues.append(&mut next.cues);
                    next.cues = cues;
                    next
                }
                Err(error) => return reject_host_effects(app, window, ui, response, &error),
            }
        } else {
            effects
        }
    };
    deliver_host_effects(app, clipboard, surface, ui, event, response, text, effects)
}

#[allow(clippy::too_many_arguments)]
fn deliver_host_effects(
    app: &mut impl HostApp,
    clipboard: &mut ClipboardService,
    surface: SurfaceId,
    ui: &mut HostedSurface,
    event: Option<&InputEvent>,
    response: &mut InputResponse,
    text: &mut fret_core::text::TextLayoutCache,
    mut effects: PostPublishHostEffects,
) -> Vec<HostCommand> {
    let commands = app.on_actions(surface, ui, event, response, clipboard, text);
    // Only deliver actions from this sealed publication. A callback can queue
    // further edits or authored requests for the next settlement.
    let mut unhandled = Vec::new();
    ui.tree.retain_actions(|action| {
        if let Some(index) = effects
            .actions
            .iter()
            .position(|published| published == action)
        {
            unhandled.push(effects.actions.remove(index));
            false
        } else {
            true
        }
    });
    for action in unhandled {
        let writer = take_selected_writer(&mut effects.writers, &action);
        if writer.is_some_and(|writer| !writer.is_live(&ui.tree, &action)) {
            continue;
        }
        if writer.is_some_and(|writer| !writer.is_host_owned()) {
            // An application-owned projection may be left to its normal local writer.
            if let Some(action) = ui.store.route_action(ui.tree.id(), action) {
                app.unhandled_action(surface, action);
            }
        } else {
            app.unhandled_action(surface, action);
        }
    }
    if !effects.cues.is_empty() {
        #[cfg(feature = "devtools")]
        ui.inspector_cues(&effects.cues);
        app.on_cues(surface, &effects.cues);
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
                if matches!(event.window_event, AccessEventKind::ActionRequested(_))
                    && self.session.modal_blocks_window(id)
                {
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
                            if self.session.modal_blocks_target(id, Some(surface)) {
                                return;
                            }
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

    fn device_event(&mut self, event_loop: &ActiveEventLoop, device: DeviceId, event: DeviceEvent) {
        self.route_device_event(event_loop, device, event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.wait(event_loop);
    }
}

#[cfg(test)]
#[path = "../../../tests/support/native_shutdown.rs"]
mod native_shutdown;

#[cfg(test)]
mod publication_tests {
    use fret_base::{BaseRuntime, WriteRejection};
    use fret_core::{ChangeSource, EditMode, NodeId, PathId, text::TextLayoutCache};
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
    }

    impl HostApp for App {
        fn frame_mounts(&mut self, _: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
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
            let published = ui.tree.find_by_key(ui.root, "published").unwrap();
            assert!(self.mount.is_live_node(published));
            assert!(matches!(ui.tree.pending_actions(),
                [UiAction::SetPath { path, phase: EditPhase::Commit, .. }] if *path == self.host_path));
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

    fn batch() -> (HostedSurface, App, PathId) {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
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
        let mut ui = HostedSurface::new(tree, store, controls, root);
        queue_edit(&mut ui, source, local, true.into());
        queue_edit(&mut ui, source, host_path, 1.into());
        let app = App {
            mount,
            source,
            host_path,
            sink: Sink::default(),
            history: EditHistory::default(),
            callbacks: Vec::new(),
            errors: Vec::new(),
        };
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
    fn phase_a_rejection_discards_the_batch_before_callbacks_and_sink() {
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
        assert!(!ui.tree.has_input_output());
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
}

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
        use crate::session::popup::authorizes_popup_hop;
        use fret_core::behaviors::{Layer, LayerKind, PopupHopCredential};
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
        let credential =
            |window: HostWindowId, child: &HostedSurface, logical_opener| PopupHopCredential {
                presented: true,
                tree: child.tree.id(),
                surface_root: child.root,
                logical_opener,
                opening_generation: window.0,
            };
        let sibling_edge = credential(
            sibling,
            &sibling_ui,
            modal_ui.tree.occupant_id(background).unwrap(),
        );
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

        let p_edge = credential(p, &parent_ui, modal_ui.tree.occupant_id(opener).unwrap());
        let q_edge = credential(
            q,
            &child_ui,
            parent_ui.tree.occupant_id(parent_ui.root).unwrap(),
        );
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

        let stale = PopupHopCredential {
            opening_generation: p.0 - 1,
            ..p_edge
        };
        assert!(blocked(q, &modal_ui, stale, q_edge));
        let unpresented = PopupHopCredential {
            presented: false,
            ..q_edge
        };
        assert!(blocked(q, &modal_ui, p_edge, unpresented));
        let wrong_surface = PopupHopCredential {
            tree: parent_ui.tree.id(),
            ..q_edge
        };
        assert!(blocked(q, &modal_ui, p_edge, wrong_surface));

        modal_ui.tree.retire_occupant(opener).unwrap();
        let replacement = modal_ui.tree.occupant_id(opener).unwrap();
        assert_ne!(replacement.epoch, p_edge.logical_opener.epoch);
        assert!(blocked(q, &modal_ui, p_edge, q_edge));
        let reissued = PopupHopCredential {
            logical_opener: replacement,
            ..p_edge
        };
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
