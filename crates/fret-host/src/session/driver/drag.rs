//! Cross-window content drag sessions.

use dockspace::host::PointerClearance;
use fret_core::input::{DragSession, PointerPhase as Mouse};
use fret_core::{InputEvent, InputResponse, PointerButton, PointerId, SurfaceMapping};
use winit::dpi::PhysicalPosition;
use winit::event::Modifiers as NativeModifiers;
use winit::event_loop::{ActiveEventLoop, DeviceEvents};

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

#[cfg(test)]
use super::super::HostCommand;
#[cfg(test)]
use super::{drain_actions, redraw::finish_presentation};

records! {
    pub(super) enum Drag { Attached { transferable: bool }, Transfer(DragSession) }
    pub(super) struct ActiveDrag {
        pub(super) window: HostWindowId, pub(super) surface: SurfaceId, pub(super) state: Drag,
    }
    #[derive(Default)]
    pub(in crate::session) struct MouseDrag {
        pub(super) active: Option<ActiveDrag>, pub(super) released: bool,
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
            Drag::Transfer(session) => Some(session),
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
            Drag::Transfer(session) => {
                session.set_modifiers(modifiers);
                None
            }
        }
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
        host.drag.active = Some(ActiveDrag {
            window: id,
            surface,
            state: Drag::Transfer(drag),
        });
    }
    // Check the candidate against the client bounds and UI drop policy.
    fn drag_clearance(&mut self, id: HostWindowId, point: [f32; 2]) -> PointerClearance {
        let host = &self.session;
        let window = &host.windows[&id];
        if window.lock != LockOwner::None || window.occluded || window.popup.is_some() {
            return PointerClearance::Blocked;
        }
        if let Some(surface) = window.active {
            let Some((ui, _)) = host.surfaces.get(&surface) else {
                return PointerClearance::Unknown;
            };
            if has_active_overlay(ui) {
                return PointerClearance::Blocked;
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
        (clearance == PointerClearance::Unobstructed).then_some(point)
    }

    pub(super) fn mouse(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId, event: Mouse) {
        if matches!(event, Mouse::Down(PointerButton::Primary)) {
            self.cancel_drag(event_loop);
        }
        let released = matches!(event, Mouse::Up(PointerButton::Primary));
        let moving = released || matches!(event, Mouse::Move(_));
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
            && let Some(input) = native_mouse_event(
                event,
                window.input_mapping(),
                window.cursor,
                window.cursor_outside,
            )
        {
            self.dispatch(event_loop, id, input);
        }
        if released {
            self.cancel_drag(event_loop);
        }
    }

    pub(super) fn route_transfer(
        &mut self,
        event_loop: &ActiveEventLoop,
        event: Mouse,
        hit: Option<(HostWindowId, PhysicalPosition<f64>)>,
    ) {
        // The press window can still receive events while another native window is under the cursor.
        let hit = hit
            .filter(|(id, _)| !self.session.modal_blocks_target(*id, None))
            .and_then(|(id, cursor)| {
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
                    Some(
                        window
                            .input_mapping()
                            .logical_point([cursor.x as f32, cursor.y as f32]),
                    )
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
        if self.session.modal_blocks_target(id, None) {
            return;
        }
        let host = &mut self.session;
        let Some(window) = host.windows.get_mut(&id) else {
            return;
        };
        let Some((surface, ui)) = window.active_surface(&mut host.surfaces) else {
            return;
        };
        if host.drag.attached_to(id) || host.drag.attach_transfer(id, surface, ui, point) {
            window.cursor = Some(cursor);
            window.cursor_outside = false;
            self.dispatch(event_loop, id, event.at(PointerId::Mouse, point));
        }
    }

    pub(super) fn cancel_drag(&mut self, event_loop: &ActiveEventLoop) {
        if let Some((id, response)) = self.session.clear_drag(event_loop, None) {
            self.actions(event_loop, id, Some(&MOUSE_CANCEL), response);
        }
    }

    pub(super) fn settle_surface_drag(&mut self, event_loop: &ActiveEventLoop, surface: SurfaceId) {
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
            self.windows.values().any(|window| !window.retiring && window.window.has_focus())
        }

        pub(in crate::session) fn clear_drag(&mut self, event_loop: &ActiveEventLoop, window: Option<HostWindowId>) -> Option<(HostWindowId, InputResponse)> {
            let drag = self.drag.take(window)?;
            self.cancel_active_drag(event_loop, drag)
        }

        fn cancel_active_drag(&mut self, event_loop: &ActiveEventLoop, drag: ActiveDrag) -> Option<(HostWindowId, InputResponse)> {
            let id = drag.window;
            let surface = drag.surface;
            let attached = matches!(drag.state, Drag::Attached { .. });
            event_loop.listen_device_events(DeviceEvents::WhenFocused);
            let response = drag.cancel(&mut self.surfaces);
            if let Some(window) = self.windows.get_mut(&id) {
                if attached && window.active == Some(surface) {
                    window.set_modifiers(window.modifiers, &mut self.surfaces);
                }
                if response.as_ref().is_some_and(|response| response.pointer_lock == Some(false)) {
                    window.pointer_lock(false, true, PointerCaptureFallback::Cancel);
                }
                window.extracted = None;
                window.window.request_redraw();
            }
            response.map(|response| (id, response))
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/support/native_drag.rs"]
mod native_drag;
