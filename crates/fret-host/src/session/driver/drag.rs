//! Cross-window content drag sessions.

use dockspace::host::PointerClearance;
#[cfg(test)]
use fret_core::PointerButton;
use fret_core::input::{
    DragKindId, DragSession, InputDeviceId, PointerPhase as Mouse, TransferDragHandoff,
};
use fret_core::{InputEvent, InputResponse, PointerId, SurfaceMapping};
use winit::dpi::PhysicalPosition;
use winit::event::Modifiers as NativeModifiers;
use winit::event_loop::{ActiveEventLoop, DeviceEvents};

use super::super::input::{NativeInput, NativePress, PhysicalPress};
use super::super::{HostApp, HostSession, HostedSurface, LockOwner, Surfaces};
use super::super::{
    key::input_modifiers,
    window::{PointerCaptureFallback, native_drop_target},
};
use super::Driver;
use crate::{HostWindowId, SurfaceId, records};

fn native_mouse_event(
    event: Mouse,
    mapping: SurfaceMapping,
    cursor: Option<PhysicalPosition<f64>>,
    outside: bool,
) -> Option<InputEvent> {
    let point = match cursor.filter(|_| !outside) {
        Some(cursor) => mapping.logical_point([cursor.x as f32, cursor.y as f32]),
        None if matches!(event, Mouse::Up(_)) => [f32::NAN; 2],
        None => return None,
    };
    Some(event.at(PointerId::Mouse, point))
}

pub(super) fn dispatch_transfer(
    ui: &mut HostedSurface,
    press: PhysicalPress,
    event: &InputEvent,
) -> InputResponse {
    let (phase, point) = match *event {
        InputEvent::PointerCancel { id } if id == press.pointer => {
            return InputResponse {
                consumed: !ui.tree.cancel_pointer_sequence(press).is_empty(),
                verdict: fret_core::InputRoutingVerdict::CleanupOnly,
                ..Default::default()
            };
        }
        InputEvent::PointerMove { id, point, delta } if id == press.pointer => {
            (Mouse::Move(delta), point)
        }
        InputEvent::PointerUp { id, point, button }
            if id == press.pointer && button == press.button =>
        {
            (Mouse::Up(button), point)
        }
        _ => return InputResponse::default(),
    };
    ui.tree
        .dispatch_transfer_drag(ui.root, press, phase, point, Default::default())
}

#[derive(Clone, Copy)]
pub(super) enum MouseRoute {
    Pointer(Option<PhysicalPress>),
    Transfer(PhysicalPress),
    Cancel(NativePress),
}

#[cfg(test)]
use super::super::HostCommand;
#[cfg(test)]
use super::{drain_actions, redraw::finish_presentation};

records! {
    pub(super) enum Drag {
        Native { handoff: TransferDragHandoff, origin: SurfaceId, detached: Option<DragSession> },
        #[cfg(test)]
        Attached { transferable: bool },
        #[cfg(test)]
        Transfer(DragSession),
    }
    pub(super) struct ActiveDrag {
        pub(super) window: HostWindowId, pub(super) surface: SurfaceId, pub(super) state: Drag,
    }
    #[derive(Default)]
    pub(in crate::session) struct MouseDrag {
        // Inline storage for the usual single active drag.
        pub(super) active: Option<ActiveDrag>,
        additional: Vec<ActiveDrag>,
        pub(in crate::session) native: NativeInput,
        // The headless fixtures construct transport without a native press.
        #[cfg(test)]
        released: bool,
    }
}

impl ActiveDrag {
    pub(super) fn native(
        window: HostWindowId,
        surface: SurfaceId,
        press: PhysicalPress,
        drag: &DragSession,
    ) -> Option<Self> {
        let handoff = drag.handoff();
        (handoff.key() == press).then_some(Self {
            window,
            surface,
            state: Drag::Native {
                handoff,
                origin: surface,
                detached: None,
            },
        })
    }

    pub(super) fn press(&self) -> Option<PhysicalPress> {
        match self.state {
            Drag::Native { handoff, .. } => Some(handoff.key()),
            #[cfg(test)]
            _ => None,
        }
    }

    #[cfg(test)]
    fn pointer(&self) -> PointerId {
        self.press().map_or(PointerId::Mouse, |press| press.pointer)
    }

    fn detached(&self) -> Option<&DragSession> {
        match &self.state {
            Drag::Native { detached, .. } => detached.as_ref(),
            #[cfg(test)]
            Drag::Transfer(session) => Some(session),
            #[cfg(test)]
            Drag::Attached { .. } => None,
        }
    }

    pub(super) fn is_attached(&self) -> bool {
        self.detached().is_none()
    }

    pub(super) fn is_transferable(&self) -> bool {
        match self.state {
            Drag::Native { handoff, .. } => handoff.kind != DragKindId::DOCK,
            #[cfg(test)]
            Drag::Attached { transferable } => transferable,
            #[cfg(test)]
            Drag::Transfer(_) => true,
        }
    }

    fn detach(&self, surfaces: &mut Surfaces) -> Option<DragSession> {
        let (ui, _) = surfaces.get_mut(&self.surface)?;
        if let Some(key) = self.press() {
            ui.tree.leave_transfer_drag(ui.root, key);
            return ui.tree.take_transfer_drag(key).map(|(_, session)| session);
        }
        #[cfg(test)]
        {
            let session = ui.tree.take_drag_session()?;
            super::super::input::surface_input(
                ui,
                &InputEvent::PointerLeave { id: self.pointer() },
                |_| None,
            );
            Some(session)
        }
        #[cfg(not(test))]
        None
    }

    fn attach(
        &mut self,
        window: HostWindowId,
        surface: SurfaceId,
        ui: &mut HostedSurface,
        point: [f32; 2],
    ) -> bool {
        let session = match &mut self.state {
            Drag::Native { detached, .. } => detached.take(),
            #[cfg(test)]
            Drag::Attached { .. } => None,
            #[cfg(test)]
            Drag::Transfer(_) => {
                let Drag::Transfer(session) =
                    std::mem::replace(&mut self.state, Drag::Attached { transferable: true })
                else {
                    unreachable!("matched detached drag")
                };
                Some(session)
            }
        };
        let Some(session) = session else {
            return false;
        };
        let result = match self.state {
            Drag::Native { handoff, .. } => ui
                .tree
                .resume_transfer_drag(ui.root, handoff, session, point),
            #[cfg(test)]
            _ => ui.tree.resume_drag_session(ui.root, session, point),
        };
        match result {
            Ok(()) => {
                self.window = window;
                self.surface = surface;
                true
            }
            Err(session) => {
                self.set_detached(session);
                false
            }
        }
    }

    fn set_detached(&mut self, session: DragSession) {
        match &mut self.state {
            Drag::Native {
                handoff, detached, ..
            } => {
                handoff.effect = session.payload().effect;
                *detached = Some(session);
            }
            #[cfg(test)]
            _ => self.state = Drag::Transfer(session),
        }
    }

    fn cancel(
        self,
        surfaces: &mut Surfaces,
        window_input: Option<(SurfaceId, NativeModifiers)>,
    ) -> Option<InputResponse> {
        let attached = self.is_attached() && self.session(surfaces).is_some();
        let press = self.press();
        #[cfg(test)]
        let pointer = self.pointer();
        drop(self.state);
        let response = if attached {
            surfaces.get_mut(&self.surface).map(|(ui, _)| {
                if let Some(press) = press {
                    let changed = !ui.tree.cancel_pointer_sequence(press).is_empty();
                    return InputResponse {
                        consumed: changed,
                        ..Default::default()
                    };
                }
                #[cfg(test)]
                return ui.controls.dispatch(
                    &mut ui.tree,
                    &mut ui.store,
                    ui.root,
                    InputEvent::PointerCancel { id: pointer },
                    Default::default(),
                );
                #[cfg(not(test))]
                InputResponse::default()
            })
        } else {
            surfaces
                .get(&self.surface)
                .map(|_| InputResponse::default())
        };
        if let Some((surface, modifiers)) = window_input
            && let Some((ui, _)) = surfaces.get_mut(&surface)
        {
            ui.tree.set_input_modifiers(input_modifiers(modifiers));
        }
        response
    }

    fn session<'a>(&'a self, surfaces: &'a Surfaces) -> Option<&'a DragSession> {
        self.detached().or_else(|| {
            let tree = &surfaces.get(&self.surface)?.0.tree;
            match self.press() {
                Some(press) => tree.transfer_drag(press),
                #[cfg(test)]
                None => tree.drag_session(),
                #[cfg(not(test))]
                None => None,
            }
        })
    }

    fn source_is_live(&self, surfaces: &Surfaces) -> bool {
        match self.state {
            Drag::Native {
                handoff, origin, ..
            } => surfaces
                .get(&origin)
                .is_some_and(|(ui, _)| ui.tree.popup_opener_is_authorized(ui.root, handoff.source)),
            #[cfg(test)]
            _ => true,
        }
    }
}

impl MouseDrag {
    pub(super) fn track_transfer(
        &mut self,
        window: HostWindowId,
        surface: SurfaceId,
        press: PhysicalPress,
        ui: &HostedSurface,
    ) -> Option<&ActiveDrag> {
        if self.for_press(press).is_some() {
            return None;
        }
        let session = ui.tree.transfer_drag(press)?;
        self.insert(ActiveDrag::native(window, surface, press, session)?);
        self.for_press(press)
    }

    pub(super) fn route(
        &mut self,
        window: HostWindowId,
        device: InputDeviceId,
        event: Mouse,
    ) -> Option<MouseRoute> {
        let pointer = PointerId::Mouse;
        match event {
            Mouse::Down(button) => Some(MouseRoute::Pointer(Some(
                self.native.begin_press(device, pointer, button, window).id,
            ))),
            Mouse::Up(button) => {
                let press = self.native.end_press(device, pointer, button)?;
                if self.for_press(press.id).is_some() {
                    Some(MouseRoute::Transfer(press.id))
                } else if press.window == window {
                    Some(MouseRoute::Pointer(Some(press.id)))
                } else {
                    Some(MouseRoute::Cancel(press))
                }
            }
            Mouse::Move(_) => {
                let Some(press) = self.native.primary_press(device) else {
                    return Some(MouseRoute::Pointer(None));
                };
                if self
                    .for_press(press.id)
                    .is_some_and(ActiveDrag::is_transferable)
                {
                    Some(MouseRoute::Transfer(press.id))
                } else if press.window == window {
                    Some(MouseRoute::Pointer(Some(press.id)))
                } else {
                    Some(MouseRoute::Pointer(None))
                }
            }
            _ => None,
        }
    }

    pub(super) fn input_event(
        &self,
        window: HostWindowId,
        device: InputDeviceId,
        event: Mouse,
        mapping: SurfaceMapping,
    ) -> Option<InputEvent> {
        let cursor = self.native.cursor(window, device);
        native_mouse_event(event, mapping, cursor.position, cursor.outside)
    }

    pub(super) fn attach_at(
        &mut self,
        surfaces: &mut Surfaces,
        press: PhysicalPress,
        window: HostWindowId,
        surface: SurfaceId,
        point: [f32; 2],
    ) -> bool {
        let Some((ui, _)) = surfaces.get_mut(&surface) else {
            return false;
        };
        self.for_press_mut(press).is_some_and(|drag| {
            if drag.is_attached() {
                (drag.window, drag.surface) == (window, surface)
            } else {
                drag.attach(window, surface, ui, point)
            }
        })
    }

    pub(super) fn detach_from(
        &mut self,
        surfaces: &mut Surfaces,
        press: PhysicalPress,
    ) -> Option<HostWindowId> {
        let active = self.for_press_mut(press)?;
        let session = active
            .is_transferable()
            .then(|| active.detach(surfaces))
            .flatten()?;
        active.set_detached(session);
        Some(active.window)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &ActiveDrag> {
        self.active.iter().chain(&self.additional)
    }

    fn iter_mut(&mut self) -> impl Iterator<Item = &mut ActiveDrag> {
        self.active.iter_mut().chain(&mut self.additional)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.active.is_none() && self.additional.is_empty()
    }

    pub(super) fn for_press(&self, press: PhysicalPress) -> Option<&ActiveDrag> {
        self.iter().find(|drag| drag.press() == Some(press))
    }

    fn for_press_mut(&mut self, press: PhysicalPress) -> Option<&mut ActiveDrag> {
        self.iter_mut().find(|drag| drag.press() == Some(press))
    }

    pub(super) fn insert(&mut self, drag: ActiveDrag) {
        if self.active.is_none() {
            self.active = Some(drag);
        } else {
            self.additional.push(drag);
        }
    }

    pub(super) fn attached_to(&self, window: HostWindowId) -> bool {
        self.iter()
            .any(|drag| drag.is_attached() && drag.window == window)
    }

    #[cfg(all(test, feature = "backend-cpu"))]
    pub(super) fn attached_at(&self, window: HostWindowId, surface: SurfaceId) -> bool {
        self.iter()
            .any(|drag| drag.is_attached() && drag.window == window && drag.surface == surface)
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
        let mut redraw = None;
        for active in self.iter_mut() {
            match &mut active.state {
                Drag::Native {
                    handoff,
                    detached: Some(session),
                    ..
                } => {
                    session.set_modifiers(modifiers);
                    handoff.effect = session.payload().effect;
                }
                #[cfg(test)]
                Drag::Transfer(session) => session.set_modifiers(modifiers),
                _ => {
                    if let Some((ui, _)) = surfaces.get_mut(&active.surface) {
                        ui.tree.set_input_modifiers(modifiers);
                        redraw = Some(active.window);
                    }
                }
            }
        }
        redraw
    }

    #[cfg(test)]
    fn note_release(&mut self) {
        self.released = self.active.is_some();
    }

    fn take_matching(
        &mut self,
        mut matches: impl FnMut(&ActiveDrag) -> bool,
    ) -> Option<ActiveDrag> {
        if let Some(drag) = self.active.take_if(|drag| matches(drag)) {
            self.active = self.additional.pop();
            #[cfg(test)]
            {
                self.released = false;
            }
            return Some(drag);
        }
        let index = self.additional.iter().position(matches)?;
        Some(self.additional.swap_remove(index))
    }

    fn take(&mut self, window: Option<HostWindowId>) -> Option<ActiveDrag> {
        if let Some(window) = window {
            let press = self.iter().find_map(|drag| {
                let press = drag.press()?;
                (self
                    .native
                    .primary_press(press.device)
                    .is_some_and(|origin| origin.id == press && origin.window == window))
                .then_some(press)
            });
            self.take_matching(|active| {
                window == active.window || press.is_some_and(|press| active.press() == Some(press))
            })
        } else {
            self.take_matching(|_| true)
        }
    }

    pub(super) fn forget_uncaptured_presses(&mut self, window: HostWindowId) {
        let active = &self.active;
        let additional = &self.additional;
        self.native.forget_uncaptured_presses(window, |press| {
            active
                .iter()
                .chain(additional)
                .any(|drag| drag.press() == Some(press))
        });
    }

    pub(super) fn take_press(&mut self, press: PhysicalPress) -> Option<ActiveDrag> {
        self.take_matching(|active| active.press() == Some(press))
    }

    #[cfg(test)]
    fn attach_transfer(
        &mut self,
        window: HostWindowId,
        surface: SurfaceId,
        ui: &mut HostedSurface,
        point: [f32; 2],
    ) -> bool {
        self.active
            .as_mut()
            .is_some_and(|drag| drag.attach(window, surface, ui, point))
    }

    fn take_for_surface(&mut self, surfaces: &Surfaces, surface: SurfaceId) -> Option<ActiveDrag> {
        let origin_tree = surfaces.get(&surface).map(|(ui, _)| ui.tree.id());
        self.take_matching(|active| {
            active.surface == surface
                || matches!(active.state, Drag::Native { origin, .. } if origin == surface)
                || active
                    .session(surfaces)
                    .is_some_and(|session| Some(session.origin().tree) == origin_tree)
        })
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

    pub(super) fn leave_drag_device(
        &mut self,
        event_loop: &ActiveEventLoop,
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

    fn detach_drag(&mut self, event_loop: &ActiveEventLoop, press: PhysicalPress) {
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
                window.window.request_redraw();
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
            drag.is_attached()
                && (drag.window, drag.surface) == (id, surface)
                && ui.tree.transfer_drag(press).is_some()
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

    pub(super) fn mouse(
        &mut self,
        event_loop: &ActiveEventLoop,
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
                    && let Some(input) =
                        self.session
                            .drag
                            .input_event(id, device, event, window.input_mapping())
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
            Some(MouseRoute::Cancel(press)) => self.cancel_native_press(event_loop, press),
            None => {}
        }
    }

    pub(super) fn release_drag(
        &mut self,
        event_loop: &ActiveEventLoop,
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
            && let Some(event) =
                self.session
                    .drag
                    .input_event(id, press.device, up, window.input_mapping())
        {
            self.dispatch_transferred_pointer(event_loop, id, drag.surface, event, press);
        }
        self.cancel_drag_press(event_loop, press);
        true
    }

    #[cfg(all(test, feature = "backend-cpu"))]
    pub(super) fn route_transfer(
        &mut self,
        event_loop: &ActiveEventLoop,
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
            self.route_transfer_for(event_loop, press, event, hit);
        }
    }

    fn route_transfer_for(
        &mut self,
        event_loop: &ActiveEventLoop,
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

    pub(super) fn cancel_window_drags(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
        while let Some(drag) = self.session.drag.take(Some(id)) {
            self.cancel_drag_with_actions(event_loop, drag);
        }
    }

    pub(super) fn cancel_drag_press(&mut self, event_loop: &ActiveEventLoop, press: PhysicalPress) {
        if let Some(drag) = self.session.drag.take_press(press) {
            self.cancel_drag_with_actions(event_loop, drag);
        }
    }

    fn cancel_drag_with_actions(&mut self, event_loop: &ActiveEventLoop, drag: ActiveDrag) {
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

    pub(super) fn settle_surface_drag(&mut self, event_loop: &ActiveEventLoop, surface: SurfaceId) {
        while let Some(drag) = self
            .session
            .drag
            .take_for_surface(&self.session.surfaces, surface)
        {
            self.session.cancel_active_drag(event_loop, drag);
        }
    }

    pub(super) fn settle_native_drags(&mut self, event_loop: &ActiveEventLoop) {
        while let Some(drag) = self.session.take_revoked_drag() {
            self.cancel_drag_with_actions(event_loop, drag);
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
                let commands = super::drain_actions(
                    &mut self.app,
                    &mut self.session.clipboard,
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

pub(super) const MOUSE_CANCEL: InputEvent = InputEvent::PointerCancel {
    id: PointerId::Mouse,
};

impl HostSession {
    pub(super) fn observed_transfer_hit(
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

    pub(super) fn transfer_hit(
        &self,
        id: HostWindowId,
        device: InputDeviceId,
    ) -> Option<(HostWindowId, PhysicalPosition<f64>)> {
        let observed = self.drag.native.cursor_window(device)?;
        if self
            .windows
            .iter()
            .all(|(&other, window)| other == id || window.retiring)
        {
            return self.observed_transfer_hit(observed, device);
        }
        if self.drag.native.has_cursor_from(observed, device) {
            return native_drop_target(self, id)
                .or_else(|| self.observed_transfer_hit(observed, device));
        }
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
        pub(super) fn drag_has_window(&self) -> bool {
            self.windows.values().any(|window| !window.retiring && window.window.has_focus())
        }

        pub(in crate::session) fn clear_drag(&mut self, event_loop: &ActiveEventLoop, window: Option<HostWindowId>) {
            while let Some(drag) = self.drag.take(window) {
                self.cancel_active_drag(event_loop, drag);
            }
        }

        pub(super) fn cancel_active_drag(&mut self, event_loop: &ActiveEventLoop, drag: ActiveDrag) -> Option<(HostWindowId, SurfaceId, InputResponse)> {
            let id = drag.window;
            let surface = drag.surface;
            if self.drag.is_empty() && self.dock.as_ref().is_none_or(|dock| dock.active_manipulations().next().is_none()) {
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
                window.window.request_redraw();
            }
            response.map(|response| (id, surface, response))
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/support/native_drag.rs"]
mod native_drag;

#[cfg(test)]
mod physical_release_tests {
    use fret_core::{NodeKind, NodeStyle, UiTree, input::DragPayload};
    use fret_render::Rect;
    use winit::event::DeviceId;

    use super::*;

    #[test]
    fn raw_release_follows_the_press_device_and_sequence() {
        let mut mouse = MouseDrag::default();
        let native_device = DeviceId::dummy();
        let device_a = mouse.native.device(native_device);
        let device_b = InputDeviceId(device_a.0 + 1);
        let pointer = PointerId::Mouse;
        let button = PointerButton::Primary;
        let window = HostWindowId::PRIMARY;
        let surface = SurfaceId::ROOT;
        let a = mouse.native.begin_press(device_a, pointer, button, window);

        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.node_mut(root)
            .unwrap()
            .set_bounds(Rect::new(0.0, 0.0, 80.0, 40.0))
            .unwrap();
        tree.set_drag_source(root, Some(DragPayload::new(DragKindId(7), 42)));
        let gesture = tree
            .begin_pointer_sequence(root, fret_core::SeatId::PRIMARY, a.id, [5.0; 2], 1)
            .unwrap();
        tree.register_transfer_drag_candidate(gesture, root, 1, 6.0, false)
            .unwrap();
        let _ = tree.seal_pointer_sequence(gesture);
        let _ = tree.advance_pointer_sequence(a.id, [25.0, 5.0], 2);
        let ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
        assert!(mouse.track_transfer(window, surface, a.id, &ui).is_some());

        // A raw release can arrive without a corresponding window press.
        mouse.native.note_primary_release(device_b);
        assert!(mouse.native.take_releases().is_empty());
        assert!(mouse.for_press(a.id).is_some());

        let b = mouse
            .native
            .begin_press(device_b, pointer, button, HostWindowId(2));
        mouse.native.note_primary_release(device_b);
        let releases = mouse.native.take_releases();
        assert_eq!(releases.len(), 1);
        let released = mouse.native.reconcile_release(releases[0]).unwrap();
        assert_eq!(released.id, b.id);
        assert!(mouse.take_press(released.id).is_none());
        assert_eq!(mouse.native.primary_press(device_a).unwrap().id, a.id);
        assert!(mouse.for_press(a.id).unwrap().is_attached());

        assert_eq!(mouse.native.device(native_device), device_a);
        mouse.native.note_primary_release(device_a);
        let releases = mouse.native.take_releases();
        assert_eq!(releases.len(), 1);
        let released = mouse.native.reconcile_release(releases[0]).unwrap();
        assert_eq!(released.id, a.id);
        assert_eq!(mouse.take_press(released.id).unwrap().press(), Some(a.id));

        let next = mouse.native.begin_press(device_a, pointer, button, window);
        assert!(next.id.sequence.0 > b.id.sequence.0);
        assert!(mouse.native.reconcile_release(released).is_none());
        assert_eq!(mouse.native.primary_press(device_a).unwrap().id, next.id);
        assert!(mouse.is_empty());
    }
}
