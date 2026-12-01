//! Cross-window pointer and docking drag sessions.

use fret_core::input::{DragKindId, DragSession, PointerPhase as Mouse};
use fret_core::{InputEvent, InputResponse, PointerButton, PointerId};
use winit::dpi::PhysicalPosition;
use winit::event_loop::{ActiveEventLoop, DeviceEvents};
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::super::window::native_drop_target;
use super::super::{HostApp, HostSession, HostedSurface, LockOwner};
use super::Driver;
use crate::dock::{
    DockPlacement, HostWindowId, PointerClearance, PointerPassthrough, PointerPassthroughAck,
    SurfaceId, records,
};

#[cfg(test)]
use super::super::HostCommand;
#[cfg(test)]
use super::{drain_actions, redraw::finish_presentation};

records! {
    pub(super) enum Drag { Attached { transferable: bool }, Transfer(DragSession), Floating(SurfaceId) }
    #[derive(Default)]
    pub(in crate::session) struct MouseDrag { pub(super) active: Option<(HostWindowId, Drag)>, pub(super) released: bool }
    impl MouseDrag {
        pub(super) fn rebind(&mut self, from: HostWindowId, to: HostWindowId) {
            if let Some((owner, Drag::Attached { transferable: true } | Drag::Transfer(_))) = &mut self.active
                && *owner == from { *owner = to; }
        }
        pub(super) fn note_release(&mut self) { self.released = self.active.is_some(); }
        fn take(&mut self, window: Option<HostWindowId>) -> Option<(HostWindowId, Drag)> {
            let drag = self.active.take_if(|(id, _)| window.is_none_or(|window| window == *id))?;
            self.released = false;
            Some(drag)
        }
    }
}

fn has_active_overlay(ui: &HostedSurface) -> bool {
    use fret_core::{behaviors::LayerKind, semantics::SemanticsFlags};

    ui.tree.surface_layers(ui.root).any(|layer| {
        matches!(
            layer.kind,
            LayerKind::Popover | LayerKind::Menu | LayerKind::Modal
        ) && !ui
            .tree
            .semantic_flags(layer.root)
            .intersects(SemanticsFlags::HIDDEN | SemanticsFlags::DISABLED)
    })
}

impl<A: HostApp> Driver<A> {
    pub(super) fn leave_drag_window(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
        if matches!(self.session.drag.active, Some((owner, Drag::Attached { .. })) if owner == id) {
            self.detach_drag(event_loop, id);
        }
    }
    pub(super) fn detach_drag(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
        let host = &mut self.session;
        let Some((window, surface, ui)) = host.active_mut(id) else {
            return;
        };
        let Some(drag) = ui.tree.take_drag_session() else {
            host.clear_drag(event_loop, Some(id));
            return;
        };
        window.extracted = None;
        window.window.request_redraw();
        if drag.payload().kind != DragKindId::DOCK {
            host.drag.active = Some((id, Drag::Transfer(drag)));
        } else if id != HostWindowId::PRIMARY && drag.payload().handle == surface.0 {
            host.drag.active = Some((id, Drag::Floating(surface)));
            if !host.passthrough(id, true) {
                let wayland_handoff = {
                    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                    {
                        host.windows.get(&id).is_some_and(|window| {
                            matches!(
                                window.window.window_handle().map(|handle| handle.as_raw()),
                                Ok(RawWindowHandle::Wayland(_))
                            ) && window.window.drag_window().is_ok()
                        })
                    }
                    #[cfg(any(target_os = "macos", target_os = "windows"))]
                    {
                        false
                    }
                };
                if !wayland_handoff {
                    host.clear_drag(event_loop, Some(id));
                }
            }
        } else {
            host.clear_drag(event_loop, Some(id));
        }
    }
    // Check the candidate against the client bounds and UI drop policy.
    fn drag_destination(
        &mut self,
        id: HostWindowId,
        cursor: PhysicalPosition<f64>,
    ) -> Option<[f32; 2]> {
        let host = &self.session;
        let window = host.windows.get(&id)?;
        let point = window.point(cursor)?;
        if window.lock != LockOwner::None || window.occluded || window.popup.is_some() {
            return None;
        }
        let clearance = if let Some(surface) = window.active {
            let (ui, _) = host.surfaces.get(&surface)?;
            if has_active_overlay(ui) {
                return None;
            }
            self.app.pointer_clearance(surface, ui, point)
        } else {
            PointerClearance::Unobstructed
        };
        let destination = match host.drag.active {
            Some((source, Drag::Floating(_)))
                if host.dock.pointer_passthrough(source) == Some(PointerPassthrough::Enabled) =>
            {
                host.dock.destination_window_through(source, id, clearance)
            }
            _ => host.dock.destination_window(id, clearance),
        };
        (destination == Some(id)).then_some(point)
    }

    pub(super) fn mouse(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId, event: Mouse) {
        if matches!(event, Mouse::Down(PointerButton::Primary)) {
            self.cancel_drag(event_loop);
        }
        let released = matches!(event, Mouse::Up(PointerButton::Primary));
        let moving = released || matches!(event, Mouse::Move(_));
        if moving
            && let Some((owner, Drag::Attached { .. })) = self.session.drag.active
            && owner != id
        {
            self.detach_drag(event_loop, owner);
        }
        let Some(window) = self.session.windows.get(&id) else {
            return;
        };
        if let Some((source, Drag::Floating(surface))) = self.session.drag.active {
            if released {
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                if source == id {
                    self.session.drag.note_release();
                    return;
                }
                let hit = if source == id {
                    native_drop_target(&self.session, source)
                } else {
                    window.cursor.map(|cursor| (id, cursor))
                };
                self.drop_floating(event_loop, source, surface, hit);
            }
            return;
        }
        if moving && matches!(self.session.drag.active, Some((_, Drag::Transfer(_)))) {
            let hit = window.cursor.map(|cursor| (id, cursor));
            self.route_transfer(
                event_loop,
                event,
                native_drop_target(&self.session, id).or(hit),
            );
        } else if let Some(cursor) = window.cursor {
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
        let hit =
            hit.filter(|&(id, cursor)| source != id && self.drag_destination(id, cursor).is_some());
        self.cancel_drag(event_loop);
        if let Some((id, _)) = hit
            && let Err(error) = self.present_at(event_loop, surface, id, DockPlacement::Tab, None)
        {
            self.app.on_error(id, &error.to_string());
        }
    }

    pub(super) fn route_transfer(
        &mut self,
        event_loop: &ActiveEventLoop,
        event: Mouse,
        hit: Option<(HostWindowId, PhysicalPosition<f64>)>,
    ) {
        let Some((id, cursor)) = hit else { return };
        let Some(point) = self.drag_destination(id, cursor) else {
            return;
        };
        let host = &mut self.session;
        let Some((_, ui)) = host
            .windows
            .get(&id)
            .and_then(|window| window.active_surface(&mut host.surfaces))
        else {
            return;
        };
        let Some((source, Drag::Transfer(drag))) = host.drag.take(None) else {
            return;
        };
        match ui.tree.resume_drag_session(ui.root, drag, point) {
            Ok(()) => {
                self.session.drag.active = Some((id, Drag::Attached { transferable: true }));
                self.dispatch(event_loop, id, event.at(PointerId::Mouse, point));
            }
            Err(drag) => self.session.drag.active = Some((source, Drag::Transfer(drag))),
        }
    }

    pub(super) fn cancel_drag(&mut self, event_loop: &ActiveEventLoop) {
        if let Some((id, response)) = self.session.clear_drag(event_loop, None) {
            self.actions(event_loop, id, Some(&MOUSE_CANCEL), response);
        }
    }
}

pub(super) const MOUSE_CANCEL: InputEvent = InputEvent::PointerCancel {
    id: PointerId::Mouse,
};

impl HostSession {
    records! {
        pub(super) fn drag_has_window(&self) -> bool {
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            if let Some((id, Drag::Floating(_))) = self.drag.active
                && let Some(window) = self.windows.get(&id)
                && matches!(window.window.window_handle().map(|h| h.as_raw()), Ok(RawWindowHandle::Wayland(_)))
            {
                // A peer window can receive CursorEntered later in the current event batch.
                return self.windows.values().any(|w| !w.retiring && w.cursor_entered);
            }
            self.windows.values().any(|w| !w.retiring && w.window.has_focus())
        }

        pub(in crate::session) fn clear_drag(&mut self, event_loop: &ActiveEventLoop, window: Option<HostWindowId>) -> Option<(HostWindowId, InputResponse)> {
            let (id, drag) = self.drag.take(window)?;
            event_loop.listen_device_events(DeviceEvents::WhenFocused);
            if matches!(drag, Drag::Floating(_)) {
                self.passthrough(id, false);
            }
            let (window, _, ui) = self.active_mut(id)?;
            let response = ui.widgets.dispatch(&mut ui.tree, ui.root, MOUSE_CANCEL, Default::default());
            if response.pointer_lock == Some(false) { window.pointer_lock(false); }
            window.extracted = None;
            window.window.request_redraw();
            Some((id, response))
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
