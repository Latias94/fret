//! Cross-window content drag sessions.

#[cfg(test)]
use fret_core::PointerButton;
use fret_core::input::{
    DragKindId, DragSession, InputDeviceId, PointerPhase as Mouse, TransferDragHandoff,
};
use fret_core::{InputEvent, InputResponse, PointerId, SurfaceMapping};
use winit::dpi::PhysicalPosition;
use winit::event::Modifiers as NativeModifiers;

#[cfg(test)]
use super::super::HostApp;
use super::super::input::{NativeInput, NativePress, PhysicalPress};
use super::super::key::input_modifiers;
use super::super::{HostedSurface, Surfaces};

mod multiview_driver;
use crate::{HostWindowId, SurfaceId, records};

fn native_mouse_event(
    event: Mouse,
    mapping: SurfaceMapping,
    cursor: Option<PhysicalPosition<f64>>,
    outside: bool,
    captured: bool,
) -> Option<InputEvent> {
    let point = cursor
        .map(|cursor| mapping.logical_point([cursor.x as f32, cursor.y as f32]))
        .filter(|point| point.iter().all(|axis| axis.is_finite()))
        .filter(|&point| {
            !outside
                || captured
                    && matches!(event, Mouse::Move(_) | Mouse::Up(_))
                    && !mapping.contains_logical_point(point)
        });
    let point = match point {
        Some(point) => point,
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

    pub(super) fn is_at_origin(&self, window: HostWindowId, surface: SurfaceId) -> bool {
        self.is_attached()
            && (self.window, self.surface) == (window, surface)
            && match &self.state {
                Drag::Native { origin, .. } => *origin == surface,
                #[cfg(test)]
                _ => true,
            }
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
            let session = ui
                .tree
                .take_transfer_drag(key)
                .map(|(_, session)| session)?;
            super::super::input::dispatch_surface_input(
                ui,
                &InputEvent::PointerLeave { id: key.pointer },
                fret_core::InputOrigin::Real,
                None,
                (Some(key.device), None),
                |_| None,
            );
            return Some(session);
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
        press: Option<PhysicalPress>,
    ) -> Option<InputEvent> {
        let cursor = self.native.cursor(window, device);
        native_mouse_event(
            event,
            mapping,
            cursor.position,
            cursor.outside,
            press.is_some(),
        )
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

pub(super) const MOUSE_CANCEL: InputEvent = InputEvent::PointerCancel {
    id: PointerId::Mouse,
};

#[cfg(test)]
#[path = "../../../tests/support/native_drag.rs"]
mod native_drag;

#[cfg(test)]
mod physical_release_tests {
    use fret_core::{NodeKind, NodeStyle, UiTree, input::DragPayload};
    use fret_render::Rect;

    use super::*;

    #[test]
    fn raw_release_follows_the_press_device_and_sequence() {
        let mut mouse = MouseDrag::default();
        let native_device = Some(7);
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
