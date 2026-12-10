use fret_dockspace::PointerClearance;
use winit::event_loop::{ActiveEventLoop, DeviceEvents};

use super::super::Driver;
use super::*;
use crate::session::{
    HostApp, HostSession, LockOwner,
    window::{PointerCaptureFallback, native_drop_target, supports_desktop_hit},
};

impl<A: HostApp> Driver<A> {
    pub(in crate::session::driver) fn leave_drag_window(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
    ) {
        let presses: Vec<_> = self
            .session
            .drag
            .iter()
            .filter(|drag| drag.window == id && drag.is_attached())
            .filter_map(ActiveDrag::press)
            .collect();
        for press in presses {
            self.detach_drag(event_loop, press);
        }
    }

    pub(in crate::session::driver) fn leave_drag_device(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        device: InputDeviceId,
    ) {
        if let Some(press) = self.session.drag.native.primary_press(device)
            && self
                .session
                .drag
                .for_press(press.id)
                .is_some_and(|drag| drag.window == id && drag.is_attached())
        {
            self.detach_drag(event_loop, press.id);
        }
    }

    fn detach_drag(&mut self, event_loop: &dyn ActiveEventLoop, press: PhysicalPress) {
        let host = &mut self.session;
        if !host
            .drag
            .for_press(press)
            .is_some_and(ActiveDrag::is_attached)
        {
            return;
        }
        if let Some(id) = host.drag.detach_from(&mut host.surfaces, press) {
            if let Some(window) = host.windows.get_mut(&id) {
                window.extracted = None;
                window.request_redraw();
            }
        } else {
            self.cancel_drag_press(event_loop, press);
        }
    }

    fn drag_destination(
        &mut self,
        id: HostWindowId,
        cursor: PhysicalPosition<f64>,
        press: PhysicalPress,
    ) -> Option<(SurfaceId, [f32; 2])> {
        let host = &self.session;
        let window = host.windows.get(&id).filter(|window| !window.retiring)?;
        let mapping = window.input_mapping();
        let point = mapping.logical_point([cursor.x as f32, cursor.y as f32]);
        let (surface, local) = if id == HostWindowId::PRIMARY
            && let Some(dock) = &host.dock
        {
            dock.mouse_pane_hit(point)?
        } else {
            (window.active?, point)
        };
        if self.session.modal_blocks_target(id, Some(surface)) {
            return None;
        }

        let host = &self.session;
        let (ui, _) = host.surfaces.get(&surface)?;
        // A drag can move inside the overlay where it started.
        if host.drag.for_press(press).is_some_and(|drag| {
            drag.is_at_origin(id, surface) && ui.tree.transfer_drag(press).is_some()
        }) {
            return Some((surface, local));
        }
        let window = &host.windows[&id];
        if window.lock != LockOwner::None
            || window.occluded
            || window.popup.is_some()
            || !mapping.contains_logical_point(point)
            || has_active_overlay(ui)
        {
            return None;
        }
        (self.app.pointer_clearance(surface, ui, local) == PointerClearance::Unobstructed)
            .then_some((surface, local))
    }

    pub(in crate::session::driver) fn mouse(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        device: InputDeviceId,
        event: Mouse,
    ) {
        if let Mouse::Down(button) = event
            && let Some(previous) =
                self.session
                    .drag
                    .native
                    .end_press(device, PointerId::Mouse, button)
        {
            self.cancel_native_press(event_loop, previous);
        }
        match self.session.drag.route(id, device, event) {
            Some(MouseRoute::Pointer(press)) => {
                if let Some(window) = self.session.windows.get(&id)
                    && let Some(input) = self.session.drag.input_event(
                        id,
                        device,
                        event,
                        window.input_mapping(),
                        press,
                    )
                {
                    self.dispatch_native_pointer(event_loop, id, input, device, press);
                }
            }
            Some(MouseRoute::Transfer(press)) => {
                let hit = self.session.transfer_hit(id, device);
                if matches!(event, Mouse::Up(_)) {
                    self.release_drag(event_loop, press, id, hit);
                } else {
                    self.route_transfer_for(event_loop, press, event, hit);
                }
            }
            Some(MouseRoute::Cancel(press))
                if !self.finish_native_dock_release(event_loop, press) =>
            {
                self.cancel_native_press(event_loop, press);
            }
            Some(MouseRoute::Cancel(_)) | None => {}
        }
    }

    pub(in crate::session::driver) fn release_drag(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        press: PhysicalPress,
        id: HostWindowId,
        hit: Option<(HostWindowId, PhysicalPosition<f64>)>,
    ) -> bool {
        let Some(drag) = self.session.drag.for_press(press) else {
            return false;
        };
        let up = Mouse::Up(press.button);
        if drag.is_transferable() {
            self.route_transfer_for(event_loop, press, up, hit);
        } else if drag.is_attached()
            && drag.window == id
            && let Some(window) = self.session.windows.get(&id)
            && let Some(event) = self.session.drag.input_event(
                id,
                press.device,
                up,
                window.input_mapping(),
                Some(press),
            )
        {
            self.dispatch_transferred_pointer(event_loop, id, drag.surface, event, press);
        }
        self.cancel_drag_press(event_loop, press);
        true
    }

    #[cfg(all(test, feature = "backend-cpu"))]
    pub(in crate::session::driver) fn route_transfer(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        event: Mouse,
        hit: Option<(HostWindowId, PhysicalPosition<f64>)>,
    ) {
        if let Some(press) = self
            .session
            .drag
            .active
            .as_ref()
            .and_then(ActiveDrag::press)
        {
            if matches!(event, Mouse::Up(_)) {
                let id = hit.map_or(HostWindowId::PRIMARY, |(id, _)| id);
                self.release_drag(event_loop, press, id, hit);
            } else {
                self.route_transfer_for(event_loop, press, event, hit);
            }
        }
    }

    fn route_transfer_for(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        press: PhysicalPress,
        event: Mouse,
        hit: Option<(HostWindowId, PhysicalPosition<f64>)>,
    ) {
        if !self
            .session
            .drag
            .for_press(press)
            .is_some_and(|drag| drag.source_is_live(&self.session.surfaces))
        {
            self.cancel_drag_press(event_loop, press);
            return;
        }
        // The press window can still receive events while another native window is under the cursor.
        let hit = hit.and_then(|(id, cursor)| {
            let (surface, point) = self.drag_destination(id, cursor, press)?;
            Some((id, surface, cursor, point))
        });
        if self.session.drag.for_press(press).is_some_and(|drag| {
            drag.is_attached()
                && hit
                    .is_none_or(|(id, surface, _, _)| (id, surface) != (drag.window, drag.surface))
        }) {
            self.detach_drag(event_loop, press);
        }
        let Some((id, surface, cursor, point)) = hit else {
            return;
        };
        let host = &mut self.session;
        let Some(window) = host.windows.get_mut(&id) else {
            return;
        };
        if host
            .drag
            .attach_at(&mut host.surfaces, press, id, surface, point)
        {
            let observed = host.drag.native.cursor_mut(id, press.device);
            observed.position = Some(cursor);
            observed.outside = false;
            window.cursor = Some(cursor);
            window.cursor_outside = false;
            self.dispatch_transferred_pointer(
                event_loop,
                id,
                surface,
                event.at(press.pointer, point),
                press,
            );
        }
    }

    pub(in crate::session::driver) fn cancel_window_drags(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
    ) {
        while let Some(drag) = self.session.drag.take(Some(id)) {
            self.cancel_drag_with_actions(event_loop, drag);
        }
    }

    pub(in crate::session::driver) fn cancel_drag_press(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        press: PhysicalPress,
    ) {
        if let Some(drag) = self.session.drag.take_press(press) {
            self.cancel_drag_with_actions(event_loop, drag);
        }
    }

    fn cancel_drag_with_actions(&mut self, event_loop: &dyn ActiveEventLoop, drag: ActiveDrag) {
        // A detached drag can share its former surface with a new physical press.
        // Its completion is queued by DragSession; there is no pointer to cancel there.
        let event = drag
            .press()
            .filter(|_| drag.is_attached() && drag.session(&self.session.surfaces).is_some())
            .map(|press| InputEvent::PointerCancel { id: press.pointer });
        if let Some((id, surface, response)) = self.session.cancel_active_drag(event_loop, drag) {
            self.actions_for_surface(event_loop, id, surface, event.as_ref(), response);
        }
    }

    pub(in crate::session::driver) fn settle_surface_drag(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        surface: SurfaceId,
    ) {
        while let Some(drag) = self
            .session
            .drag
            .take_for_surface(&self.session.surfaces, surface)
        {
            self.session.cancel_active_drag(event_loop, drag);
        }
    }

    pub(in crate::session::driver) fn settle_native_drags(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
    ) {
        while let Some(drag) = self.session.take_revoked_drag() {
            self.cancel_drag_with_actions(event_loop, drag);
        }
    }

    pub(in crate::session::driver) fn drain_transferred_drag_events(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
    ) {
        let origins: Vec<_> = self
            .session
            .surfaces
            .iter()
            .filter_map(|(&id, (ui, _))| ui.tree.has_pending_drag_events().then_some(id))
            .collect();
        for origin in origins {
            let owner = self.session.window_for_surface(origin);
            let active = owner.filter(|id| {
                self.session
                    .windows
                    .get(id)
                    .is_some_and(|window| !window.retiring && window.active == Some(origin))
            });
            if let Some(id) = active {
                self.actions(event_loop, id, None, InputResponse::default());
            } else if let Some((ui, _)) = self.session.surfaces.get_mut(&origin) {
                let commands = crate::session::driver::drain_actions(
                    &mut self.app,
                    (
                        &mut self.session.clipboard,
                        &mut self.session.on_action,
                        &mut self.session.rendering.uploads,
                    ),
                    (owner.unwrap_or(HostWindowId::PRIMARY), origin),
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

impl HostSession {
    pub(in crate::session::driver) fn observed_transfer_hit(
        &self,
        id: HostWindowId,
        device: InputDeviceId,
    ) -> Option<(HostWindowId, PhysicalPosition<f64>)> {
        let window = self.windows.get(&id).filter(|window| !window.retiring)?;
        let cursor = self.drag.native.cursor(id, device);
        let position = cursor.position.filter(|_| !cursor.outside)?;
        window.point(position)?;
        Some((id, position))
    }

    pub(in crate::session::driver) fn transfer_hit(
        &self,
        id: HostWindowId,
        device: InputDeviceId,
    ) -> Option<(HostWindowId, PhysicalPosition<f64>)> {
        let observed = self.drag.native.cursor_window(device)?;
        if supports_desktop_hit(self.windows.get(&id)?.window.as_ref()) {
            // Only the device owning the latest desktop pointer can use its z-order proof.
            if !self.drag.native.has_cursor_from(observed, device) {
                return None;
            }
            return native_drop_target(self, id);
        }
        // Surface-local compositors deliver the target window and client coordinates.
        self.observed_transfer_hit(observed, device)
    }

    fn take_revoked_drag(&mut self) -> Option<ActiveDrag> {
        let focused = self.drag_has_window();
        let modal = self.modal_input_lock();
        let press = self
            .drag
            .iter()
            .find(|drag| {
                !focused
                    || !drag.source_is_live(&self.surfaces)
                    || drag
                        .session(&self.surfaces)
                        .is_none_or(|session| !session.is_live())
                    || !self.popup_route_is_live(drag.window)
                    || modal.is_some_and(|lock| {
                        lock.blocks_target(self, drag.window, Some(drag.surface))
                    })
            })?
            .press()?;
        self.drag.take_press(press)
    }

    records! {
        pub(in crate::session::driver) fn drag_has_window(&self) -> bool {
            self.windows.values().any(|window| !window.retiring && window.has_focus())
        }

        pub(in crate::session) fn clear_drag(&mut self, event_loop: &dyn ActiveEventLoop, window: Option<HostWindowId>) {
            while let Some(drag) = self.drag.take(window) {
                self.cancel_active_drag(event_loop, drag);
            }
        }

        pub(in crate::session::driver) fn cancel_active_drag(&mut self, event_loop: &dyn ActiveEventLoop, drag: ActiveDrag) -> Option<(HostWindowId, SurfaceId, InputResponse)> {
            let id = drag.window;
            let surface = drag.surface;
            if self.drag.is_empty() && self.dock.as_ref().is_none_or(|dock| !dock.has_active_manipulation()) {
                event_loop.listen_device_events(DeviceEvents::WhenFocused);
            }
            let window_input = self.windows.get(&id).and_then(|window| {
                Some((window.active?, window.modifiers))
            });
            let response = drag.cancel(&mut self.surfaces, window_input);
            if let Some(window) = self.windows.get_mut(&id) {
                if response.as_ref().is_some_and(|response| response.pointer_lock == Some(false)) {
                    window.pointer_lock(false, true, PointerCaptureFallback::Cancel);
                }
                window.extracted = None;
                window.request_redraw();
            }
            response.map(|response| (id, surface, response))
        }
    }
}
