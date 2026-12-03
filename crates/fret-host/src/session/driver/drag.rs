//! Cross-window pointer and docking drag sessions.

use std::collections::HashMap;

use fret_core::input::{DragKindId, DragSession, DropReceipt, DropZone, PointerPhase as Mouse};
use fret_core::{InputEvent, InputResponse, PointerButton, PointerId};
use winit::dpi::PhysicalPosition;
use winit::event::Modifiers as NativeModifiers;
use winit::event_loop::{ActiveEventLoop, DeviceEvents};
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::super::{HostApp, HostSession, HostedSurface, LockOwner, NativeDockPreview, Surfaces};
use super::super::{key::input_modifiers, window::native_drop_target};
use super::Driver;
use crate::dock::{
    DockRect, Dockspace, DropViewport, HostWindowId, PointerClearance, PointerPassthroughAck,
    PresentationOutcome, PresentationReceipt, PresentationTicket, SurfaceId, SurfaceMoveReceipt,
    records,
};

#[cfg(test)]
use super::super::HostCommand;
#[cfg(test)]
use super::{drain_actions, redraw::finish_presentation};

records! {
    pub(super) enum Drag { Attached { transferable: bool }, Transfer(DragSession), Floating(DragSession) }
    pub(super) struct ActiveDrag {
        pub(super) window: HostWindowId, pub(super) surface: SurfaceId, pub(super) state: Drag,
    }
    #[derive(Default)]
    pub(in crate::session) struct MouseDrag {
        pub(super) active: Option<ActiveDrag>, pub(super) released: bool,
        docking: HashMap<PresentationTicket, (DragSession, DropReceipt)>,
        preview_destination: Option<(HostWindowId, SurfaceId)>,
    }
}

struct FloatingDropHit {
    point: [f32; 2],
    viewport: DropViewport,
    clearance: PointerClearance,
    active: Option<SurfaceId>,
}

impl FloatingDropHit {
    fn new(
        dock: &Dockspace,
        window: HostWindowId,
        container: DockRect,
        point: [f32; 2],
        floating_bounds: DockRect,
        clearance: PointerClearance,
        active: Option<SurfaceId>,
    ) -> Option<Self> {
        let pane = dock.layout(window)?.pane_hit(container, point);
        Some(Self {
            point,
            viewport: DropViewport {
                window,
                container,
                pane,
                floating_bounds,
            },
            clearance,
            active,
        })
    }

    fn hover(&self, dock: &mut Dockspace) -> Option<NativeDockPreview> {
        let ghost = dock.hover_drag(self.point, self.viewport, self.clearance)?;
        Some(NativeDockPreview {
            container: self.viewport.container,
            pane: self.viewport.pane,
            target: ghost.target?,
            bounds: ghost.bounds?,
        })
    }
}

impl ActiveDrag {
    fn cancel(self, surfaces: &mut Surfaces) -> Option<InputResponse> {
        drop(self.state);
        let (ui, _) = surfaces.get_mut(&self.surface)?;
        Some(ui.controls.dispatch(
            &mut ui.tree,
            &mut ui.store,
            ui.root,
            MOUSE_CANCEL,
            Default::default(),
        ))
    }

    fn session<'a>(&'a self, surfaces: &'a Surfaces) -> Option<&'a DragSession> {
        match &self.state {
            Drag::Attached { .. } => surfaces.get(&self.surface)?.0.tree.drag_session(),
            Drag::Transfer(session) | Drag::Floating(session) => Some(session),
        }
    }
}

impl MouseDrag {
    pub(super) fn attached_to(&self, window: HostWindowId) -> bool {
        matches!(&self.active, Some(ActiveDrag { window: owner, state: Drag::Attached { .. }, .. }) if *owner == window)
    }

    pub(super) fn is_transferable(&self) -> bool {
        matches!(
            self.active,
            Some(ActiveDrag {
                state: Drag::Attached { transferable: true } | Drag::Transfer(_),
                ..
            })
        )
    }

    pub(super) fn set_modifiers(
        &mut self,
        surfaces: &mut Surfaces,
        modifiers: NativeModifiers,
        focused: bool,
    ) -> Option<HostWindowId> {
        // Winit may emit an empty modifier state as part of losing keyboard focus.
        if !focused && modifiers.state().is_empty() {
            return None;
        }
        let modifiers = input_modifiers(modifiers);
        let active = self.active.as_mut()?;
        match &mut active.state {
            Drag::Attached { .. } => {
                let (ui, _) = surfaces.get_mut(&active.surface)?;
                ui.tree.set_input_modifiers(modifiers);
                Some(active.window)
            }
            Drag::Transfer(session) | Drag::Floating(session) => {
                session.set_modifiers(modifiers);
                None
            }
        }
    }

    pub(super) fn rebind(
        &mut self,
        from: HostWindowId,
        to: HostWindowId,
        surface: SurfaceId,
    ) -> bool {
        if let Some(active) = &mut self.active
            && active.window == from
            && active.surface == surface
            && matches!(
                active.state,
                Drag::Attached { transferable: true } | Drag::Transfer(_)
            )
        {
            active.window = to;
            return true;
        }
        false
    }

    pub(super) fn note_release(&mut self) {
        self.released = self.active.is_some();
    }

    fn take(&mut self, window: Option<HostWindowId>) -> Option<ActiveDrag> {
        let drag = self
            .active
            .take_if(|active| window.is_none_or(|id| id == active.window))?;
        self.released = false;
        Some(drag)
    }

    fn take_live_floating(&mut self, window: HostWindowId) -> Option<DragSession> {
        let Drag::Floating(session) = self.take(Some(window))?.state else {
            return None;
        };
        session.is_live().then_some(session)
    }

    fn stage_floating_drop(
        &mut self,
        dock: &mut Dockspace,
        surfaces: &mut Surfaces,
        source: HostWindowId,
        surface: SurfaceId,
        hit: FloatingDropHit,
    ) -> Option<PresentationTicket> {
        let ticket = (|| {
            let session = self.take_live_floating(source)?;
            let (ui, _) = surfaces.get_mut(&hit.active.unwrap_or(surface))?;
            let destination =
                ui.tree
                    .capture_drop_destination(ui.root, ui.root, DropZone::Inside)?;
            let ticket = dock.drop_drag(hit.point, hit.viewport, hit.clearance)?;
            self.docking.insert(ticket, (session, destination));
            Some(ticket)
        })();
        if ticket.is_none() {
            dock.cancel_drag();
        }
        ticket
    }

    fn attach_transfer(
        &mut self,
        window: HostWindowId,
        surface: SurfaceId,
        ui: &mut HostedSurface,
        point: [f32; 2],
    ) -> bool {
        let Some(ActiveDrag {
            window: previous_window,
            surface: previous_surface,
            state: Drag::Transfer(session),
        }) = self
            .active
            .take_if(|active| matches!(active.state, Drag::Transfer(_)))
        else {
            return false;
        };
        match ui.tree.resume_drag_session(ui.root, session, point) {
            Ok(()) => {
                self.active = Some(ActiveDrag {
                    window,
                    surface,
                    state: Drag::Attached { transferable: true },
                });
                true
            }
            Err(session) => {
                self.active = Some(ActiveDrag {
                    window: previous_window,
                    surface: previous_surface,
                    state: Drag::Transfer(session),
                });
                false
            }
        }
    }

    fn take_for_surface(&mut self, surfaces: &Surfaces, surface: SurfaceId) -> Option<ActiveDrag> {
        let active = self.active.as_ref()?;
        if active.surface == surface
            || active.session(surfaces)?.origin().tree == surfaces.get(&surface)?.0.tree.id()
        {
            self.take(None)
        } else {
            None
        }
    }

    fn dock_from(&self, surfaces: &Surfaces, surface: SurfaceId) -> Option<PresentationTicket> {
        let tree = surfaces.get(&surface)?.0.tree.id();
        self.docking
            .iter()
            .find_map(|(&ticket, (session, _))| (session.origin().tree == tree).then_some(ticket))
    }

    pub(super) fn expired_dock(&self, ticket: PresentationTicket) -> bool {
        self.docking
            .get(&ticket)
            .is_some_and(|(session, destination)| !session.is_live() || !destination.is_live())
    }

    pub(in crate::session) fn settle_dock(
        &mut self,
        dock: &mut Dockspace,
        ticket: PresentationTicket,
        presented: bool,
    ) -> Option<(PresentationOutcome, Vec<SurfaceMoveReceipt>)> {
        let receipt = if presented && !self.expired_dock(ticket) {
            PresentationReceipt::Presented(ticket.target())
        } else {
            PresentationReceipt::Dropped(ticket.target())
        };
        let moved = dock.acknowledge_with_handoffs(ticket, receipt);
        if let Some((session, destination)) = self.docking.remove(&ticket)
            && matches!(moved, Some((PresentationOutcome::Presented { .. }, _)))
        {
            session.complete(destination);
        }
        moved
    }
}

fn has_active_overlay(ui: &HostedSurface) -> bool {
    use fret_core::{behaviors::LayerKind, semantics::SemanticsFlags};

    ui.tree.surface_layers(ui.root).any(|layer| {
        matches!(
            layer.kind,
            LayerKind::Popover | LayerKind::HoverCard | LayerKind::Menu | LayerKind::Modal
        ) && !ui
            .tree
            .semantic_flags(layer.root)
            .intersects(SemanticsFlags::HIDDEN | SemanticsFlags::DISABLED)
    })
}

impl<A: HostApp> Driver<A> {
    pub(super) fn leave_drag_window(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
        if self.session.drag.attached_to(id) {
            self.detach_drag(event_loop, id);
        }
    }
    pub(super) fn detach_drag(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
        let host = &mut self.session;
        let Some((window, surface, ui, _)) = host.active_mut(id) else {
            return;
        };
        let Some(drag) = ui.tree.take_drag_session() else {
            host.clear_drag(event_loop, Some(id));
            return;
        };
        window.extracted = None;
        window.window.request_redraw();
        if drag.payload().kind != DragKindId::DOCK {
            host.drag.active = Some(ActiveDrag {
                window: id,
                surface,
                state: Drag::Transfer(drag),
            });
        } else if id != HostWindowId::PRIMARY
            && drag.payload().handles.as_slice() == [surface.0]
            && host.dock.begin_drag(surface)
        {
            host.drag.active = Some(ActiveDrag {
                window: id,
                surface,
                state: Drag::Floating(drag),
            });
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            if let Some(window) = host.windows.get(&id)
                && matches!(
                    window.window.window_handle().map(|handle| handle.as_raw()),
                    Ok(RawWindowHandle::Wayland(_))
                )
            {
                if window.window.drag_window().is_err() {
                    host.clear_drag(event_loop, Some(id));
                }
                return;
            }
            if !host.passthrough(id, true) {
                host.clear_drag(event_loop, Some(id));
            }
        } else {
            host.clear_drag(event_loop, Some(id));
        }
    }
    // Check the candidate against the client bounds and UI drop policy.
    fn drag_clearance(&mut self, id: HostWindowId, point: [f32; 2]) -> PointerClearance {
        let host = &self.session;
        let window = &host.windows[&id];
        if window.lock != LockOwner::None || window.occluded || window.popup.is_some() {
            return PointerClearance::Obstructed;
        }
        if let Some(surface) = window.active {
            let Some((ui, _)) = host.surfaces.get(&surface) else {
                return PointerClearance::Unknown;
            };
            if has_active_overlay(ui) {
                return PointerClearance::Obstructed;
            }
            self.app.pointer_clearance(surface, ui, point)
        } else {
            PointerClearance::Unobstructed
        }
    }

    fn drag_destination(
        &mut self,
        id: HostWindowId,
        cursor: PhysicalPosition<f64>,
    ) -> Option<[f32; 2]> {
        let point = self.session.windows.get(&id)?.point(cursor)?;
        let clearance = self.drag_clearance(id, point);
        self.session
            .dock
            .destination_window(id, clearance)
            .map(|_| point)
    }

    fn floating_drop_hit(
        &mut self,
        source: HostWindowId,
        hit: Option<(HostWindowId, PhysicalPosition<f64>)>,
    ) -> Option<FloatingDropHit> {
        let (id, cursor) = hit?;
        if id == source || !self.presentation_available(Some(source), id, false) {
            return None;
        }
        let window = self.session.windows.get(&id)?;
        let point = window.point(cursor)?;
        let container = window.dock_container();
        let active = window.active;
        let size = self.session.windows.get(&source)?.dock_container().size;
        let bounds = DockRect::new(
            std::array::from_fn(|axis| point[axis] - size[axis] / 2.0),
            size,
        );
        let clearance = self.drag_clearance(id, point);
        FloatingDropHit::new(
            &self.session.dock,
            id,
            container,
            point,
            bounds,
            clearance,
            active,
        )
    }

    pub(super) fn refresh_floating_hover(&mut self) {
        if let Some(ActiveDrag {
            window: source,
            state: Drag::Floating(_),
            ..
        }) = self.session.drag.active
        {
            let hit = native_drop_target(&self.session, source);
            let preview = if let Some(hit) = self.floating_drop_hit(source, hit) {
                hit.hover(&mut self.session.dock)
                    .zip(hit.active)
                    .map(|(preview, active)| ((hit.viewport.window, active), preview))
            } else {
                self.session.dock.clear_drag_hover();
                None
            };
            self.session.update_dock_preview(preview);
        }
    }

    pub(super) fn mouse(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId, event: Mouse) {
        if matches!(event, Mouse::Down(PointerButton::Primary)) {
            self.cancel_drag(event_loop);
        }
        let released = matches!(event, Mouse::Up(PointerButton::Primary));
        let moving = released || matches!(event, Mouse::Move(_));
        if let Some(ActiveDrag {
            window: source,
            surface,
            state: Drag::Floating(_),
        }) = self.session.drag.active
        {
            if released {
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                if source == id {
                    self.session.drag.note_release();
                    return;
                }
                let hit = native_drop_target(&self.session, source);
                self.drop_floating(event_loop, source, surface, hit);
            } else if moving {
                self.refresh_floating_hover();
            }
            return;
        }

        if moving && self.session.drag.is_transferable() {
            let hit = if released {
                None
            } else {
                self.session.single_window_transfer_hit(id)
            }
            .or_else(|| native_drop_target(&self.session, id));
            self.route_transfer(event_loop, event, hit);
            if released {
                self.cancel_drag(event_loop);
            }
            return;
        }
        if moving
            && let Some(ActiveDrag {
                window: owner,
                state: Drag::Attached { .. },
                ..
            }) = self.session.drag.active
            && owner != id
        {
            self.detach_drag(event_loop, owner);
        }
        if let Some(window) = self.session.windows.get(&id)
            && let Some(cursor) = window.cursor
        {
            let point = window.coordinates.logical([cursor.x, cursor.y]);
            self.dispatch(event_loop, id, event.at(PointerId::Mouse, point));
        }
        if released {
            self.cancel_drag(event_loop);
        }
    }

    pub(super) fn drop_floating(
        &mut self,
        event_loop: &ActiveEventLoop,
        source: HostWindowId,
        surface: SurfaceId,
        hit: Option<(HostWindowId, PhysicalPosition<f64>)>,
    ) {
        let Some(hit) = self.floating_drop_hit(source, hit) else {
            self.cancel_drag(event_loop);
            return;
        };
        let id = hit.viewport.window;
        event_loop.listen_device_events(DeviceEvents::WhenFocused);
        let host = &mut self.session;
        let ticket =
            host.drag
                .stage_floating_drop(&mut host.dock, &mut host.surfaces, source, surface, hit);
        host.update_dock_preview(None);
        host.passthrough(source, false);
        if let Some(ticket) = ticket {
            let window = host.windows.get_mut(&id).expect("validated drop window");
            window.pending = Some((surface, Some(ticket)));
            window.window.request_redraw();
        }
    }

    pub(super) fn route_transfer(
        &mut self,
        event_loop: &ActiveEventLoop,
        event: Mouse,
        hit: Option<(HostWindowId, PhysicalPosition<f64>)>,
    ) {
        // The press window can still receive events while another native window is under the cursor.
        let hit = hit.and_then(|(id, cursor)| {
            let host = &self.session;
            let local = host.drag.active.as_ref().is_some_and(|active| {
                active.window == id
                    && matches!(active.state, Drag::Attached { .. })
                    && host.surfaces.get(&active.surface).is_some_and(|(ui, _)| {
                        ui.tree
                            .drag_session()
                            .is_some_and(|drag| drag.origin().tree == ui.tree.id())
                    })
            });
            let point = if local {
                let window = host.windows.get(&id)?;
                Some(window.coordinates.logical([cursor.x, cursor.y]))
            } else {
                self.drag_destination(id, cursor)
            }?;
            Some((id, cursor, point))
        });
        if let Some(ActiveDrag {
            window: owner,
            state: Drag::Attached { .. },
            ..
        }) = self.session.drag.active
            && hit.is_none_or(|(id, _, _)| id != owner)
        {
            self.detach_drag(event_loop, owner);
        }
        let Some((id, cursor, point)) = hit else {
            return;
        };
        let host = &mut self.session;
        let Some(window) = host.windows.get_mut(&id) else {
            return;
        };
        let Some((surface, ui)) = window.active_surface(&mut host.surfaces) else {
            return;
        };
        if host.drag.attached_to(id) || host.drag.attach_transfer(id, surface, ui, point) {
            window.cursor = Some(cursor);
            self.dispatch(event_loop, id, event.at(PointerId::Mouse, point));
        }
    }

    pub(super) fn cancel_drag(&mut self, event_loop: &ActiveEventLoop) {
        if let Some((id, response)) = self.session.clear_drag(event_loop, None) {
            self.actions(event_loop, id, Some(&MOUSE_CANCEL), response);
        }
    }

    pub(super) fn settle_surface_drag(&mut self, event_loop: &ActiveEventLoop, surface: SurfaceId) {
        if let Some(ticket) = self.session.drag.dock_from(&self.session.surfaces, surface) {
            self.drop_frame(event_loop, ticket.target());
        }
        if let Some(drag) = self
            .session
            .drag
            .take_for_surface(&self.session.surfaces, surface)
        {
            self.session.cancel_active_drag(event_loop, drag);
        }
    }

    pub(super) fn drain_transferred_drag_events(&mut self, event_loop: &ActiveEventLoop) {
        let origins: Vec<_> = self
            .session
            .surfaces
            .iter()
            .filter_map(|(&id, (ui, _))| ui.tree.has_pending_drag_events().then_some(id))
            .collect();
        for origin in origins {
            let active = self.session.dock.window(origin).filter(|id| {
                self.session
                    .windows
                    .get(id)
                    .is_some_and(|window| !window.retiring && window.active == Some(origin))
            });
            if let Some(id) = active {
                self.actions(event_loop, id, None, InputResponse::default());
            } else if let Some((ui, _)) = self.session.surfaces.get_mut(&origin) {
                let commands = super::drain_actions(
                    &mut self.app,
                    &mut self.session.clipboard,
                    (
                        self.session
                            .dock
                            .window(origin)
                            .unwrap_or(HostWindowId::PRIMARY),
                        origin,
                    ),
                    ui,
                    None,
                    &mut InputResponse::default(),
                    &mut self.session.text,
                );
                self.commands(event_loop, commands);
            }
        }
    }
}

pub(super) const MOUSE_CANCEL: InputEvent = InputEvent::PointerCancel {
    id: PointerId::Mouse,
};

impl HostSession {
    fn update_dock_preview(
        &mut self,
        preview: Option<((HostWindowId, SurfaceId), NativeDockPreview)>,
    ) {
        let destination = preview.map(|(destination, _)| destination);
        let previous = std::mem::replace(&mut self.drag.preview_destination, destination);
        if let Some(previous) = previous.filter(|&previous| Some(previous) != destination) {
            self.set_dock_preview(previous, None);
        }
        if let Some((destination, preview)) = preview {
            self.set_dock_preview(destination, Some(preview));
        }
    }

    fn set_dock_preview(
        &mut self,
        (window, surface): (HostWindowId, SurfaceId),
        preview: Option<NativeDockPreview>,
    ) {
        if let Some((ui, _)) = self.surfaces.get_mut(&surface)
            && ui.native_dock_preview != preview
        {
            ui.native_dock_preview = preview;
            ui.tree.mark_dirty(ui.root, fret_core::DirtyFlags::PAINT);
            if let Some(window) = self.windows.get(&window) {
                window.window.request_redraw();
            }
        }
    }

    fn single_window_transfer_hit(
        &self,
        id: HostWindowId,
    ) -> Option<(HostWindowId, PhysicalPosition<f64>)> {
        let window = self.windows.get(&id).filter(|window| !window.retiring)?;
        let cursor = window.cursor?;
        window.point(cursor)?;
        self.windows
            .iter()
            .all(|(&other, window)| other == id || window.retiring)
            .then_some((id, cursor))
    }

    records! {
        pub(super) fn drag_has_window(&self) -> bool {
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            if let Some(ActiveDrag { window: id, state: Drag::Floating(_), .. }) = self.drag.active
                && let Some(window) = self.windows.get(&id)
                && matches!(window.window.window_handle().map(|h| h.as_raw()), Ok(RawWindowHandle::Wayland(_)))
            {
                // A peer window can receive CursorEntered later in the current event batch.
                return self.windows.values().any(|w| !w.retiring && w.cursor_entered);
            }
            self.windows.values().any(|w| !w.retiring && w.window.has_focus())
        }

        pub(in crate::session) fn clear_drag(&mut self, event_loop: &ActiveEventLoop, window: Option<HostWindowId>) -> Option<(HostWindowId, InputResponse)> {
            if let Some((destination, _)) = self.drag.preview_destination
                && Some(destination) == window
            {
                self.dock.clear_drag_hover();
                self.update_dock_preview(None);
            }
            let drag = self.drag.take(window)?;
            self.cancel_active_drag(event_loop, drag)
        }

        fn cancel_active_drag(&mut self, event_loop: &ActiveEventLoop, drag: ActiveDrag) -> Option<(HostWindowId, InputResponse)> {
            let id = drag.window;
            let surface = drag.surface;
            let attached = matches!(drag.state, Drag::Attached { .. });
            event_loop.listen_device_events(DeviceEvents::WhenFocused);
            if matches!(drag.state, Drag::Floating(_)) {
                self.dock.cancel_drag();
                self.update_dock_preview(None);
                self.passthrough(id, false);
            }
            let response = drag.cancel(&mut self.surfaces);
            if let Some(window) = self.windows.get_mut(&id) {
                if attached && window.active == Some(surface) {
                    window.set_modifiers(window.modifiers, &mut self.surfaces);
                }
                if response.as_ref().is_some_and(|response| response.pointer_lock == Some(false)) {
                    window.pointer_lock(false, true);
                }
                window.extracted = None;
                window.window.request_redraw();
            }
            response.map(|response| (id, response))
        }

        fn passthrough(&mut self, id: HostWindowId, enabled: bool) -> bool {
            let Some(window) = self.windows.get(&id) else { return false; };
            let Some(effect) = self.dock.set_pointer_passthrough(id, enabled) else { return false; };
            let applied = window.window.set_cursor_hittest(!effect.enabled()).is_ok();
            let ack = if applied { PointerPassthroughAck::Applied } else { PointerPassthroughAck::Failed };
            self.dock.acknowledge_pointer_passthrough(effect, ack);
            applied
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/support/native_drag.rs"]
mod native_drag;
