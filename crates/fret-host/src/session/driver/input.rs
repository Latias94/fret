//! Native event translation, input dispatch, and interaction-side redraw requests.

use std::time::Instant;

use fret_core::input::{DragKindId, PointerPhase as Mouse, ScrollPhase};
use fret_core::{InputEvent, InputResponse, Modifiers, PointerId, UiTree};
use winit::event::{
    DeviceEvent, ElementState, Ime, Modifiers as NativeModifiers, MouseScrollDelta, TouchPhase,
    WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, DeviceEvents};
#[cfg(target_os = "linux")]
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::WindowId;

use super::super::input::{
    cancel_intercepted_key_chord, ime_input, mouse_button, refresh_input_layout, surface_input,
};
use super::super::key::input_modifiers;
use super::super::window::live_window;
use super::super::{HostApp, HostEnvironment, HostError, LockOwner, NativeKey};
use super::drag::{ActiveDrag, Drag, MOUSE_CANCEL};
use super::{Driver, drain_actions};
use crate::dock::HostWindowId;
use crate::session::SurfaceCoordinates;

const PRIMARY_DEVICE_BUTTON: u32 = if cfg!(target_os = "linux") { 1 } else { 0 };

fn wheel_phase(
    delta: MouseScrollDelta,
    phase: TouchPhase,
    coordinates: SurfaceCoordinates,
    modifiers: Modifiers,
) -> Mouse {
    match delta {
        MouseScrollDelta::LineDelta(x, y) => Mouse::Wheel([-x * 24.0, -y * 24.0], modifiers),
        MouseScrollDelta::PixelDelta(pos) => {
            let delta = coordinates.logical_delta([-pos.x, -pos.y]);
            let phase = match phase {
                TouchPhase::Started => ScrollPhase::Started,
                TouchPhase::Moved => ScrollPhase::Moved,
                TouchPhase::Ended => ScrollPhase::Ended,
                TouchPhase::Cancelled => ScrollPhase::Cancelled,
            };
            Mouse::TrackpadScroll(delta, modifiers, phase)
        }
    }
}

#[cfg(test)]
#[test]
fn precise_wheel_preserves_native_phases_and_logical_distance() {
    let coordinates = SurfaceCoordinates::new([800, 400], 2.0, 1.25);
    for (native, logical) in [
        (TouchPhase::Started, ScrollPhase::Started),
        (TouchPhase::Moved, ScrollPhase::Moved),
        (TouchPhase::Ended, ScrollPhase::Ended),
        (TouchPhase::Cancelled, ScrollPhase::Cancelled),
    ] {
        let delta = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(10.0, -5.0));
        assert!(matches!(
            wheel_phase(delta, native, coordinates, Modifiers::default()),
            Mouse::TrackpadScroll([-4.0, 2.0], _, phase) if phase == logical
        ));
    }
    assert!(matches!(
        wheel_phase(
            MouseScrollDelta::LineDelta(0.0, 1.0),
            TouchPhase::Moved,
            coordinates,
            Modifiers::default()
        ),
        Mouse::Wheel([0.0, -24.0], _)
    ));
}

fn locked_motion(
    owner: LockOwner,
    cursor: Option<winit::dpi::PhysicalPosition<f64>>,
    coordinates: SurfaceCoordinates,
    delta: [f64; 2],
) -> Option<InputEvent> {
    (owner != LockOwner::None).then(|| {
        let point = cursor.map_or_else(
            || {
                let [width, height] = coordinates.mapping().viewport().size;
                [width * 0.5, height * 0.5]
            },
            |cursor| coordinates.logical([cursor.x, cursor.y]),
        );
        Mouse::Move(coordinates.logical_delta(delta)).at(PointerId::Mouse, point)
    })
}

fn mouse_lock_hides_cursor(tree: &UiTree) -> bool {
    // An application can request a native lock directly from `HostApp::on_actions`.
    tree.pointer_capture(PointerId::Mouse)
        .is_none_or(|capture| !capture.pointer_lock)
        || tree.pointer_lock_hides_cursor(PointerId::Mouse)
}

#[cfg(test)]
#[test]
fn app_requested_mouse_lock_hides_cursor_without_a_locking_capture() {
    use crate::dock::SurfaceId;
    use crate::session::{ClipboardService, HostCommand, HostedSurface};
    use fret_core::input::{PointerCapture, PointerLockCursor};
    use fret_core::{NodeKind, PointerButton};

    struct App;
    impl HostApp for App {
        fn on_actions(
            &mut self,
            _: SurfaceId,
            _: &mut HostedSurface,
            _: Option<&InputEvent>,
            response: &mut InputResponse,
            _: &mut ClipboardService,
        ) -> Vec<HostCommand> {
            response.pointer_lock = Some(true);
            Vec::new()
        }
    }

    for (capture_locks, hide_cursor) in [(None, true), (Some(false), true), (Some(true), false)] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, Default::default());
        if let Some(pointer_lock) = capture_locks {
            assert!(tree.capture_controller_edit_pointer_with_cursor(
                PointerCapture {
                    id: PointerId::Mouse,
                    button: PointerButton::Primary,
                    target: root,
                    pointer_lock,
                    cancel_on_escape: true,
                },
                PointerLockCursor::Visible,
            ));
        }
        let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
        let mut response = InputResponse::default();
        drain_actions(
            &mut App,
            &mut ClipboardService::default(),
            SurfaceId::ROOT,
            &mut ui,
            None,
            &mut response,
        );
        assert_eq!(response.pointer_lock, Some(true));
        assert_eq!(mouse_lock_hides_cursor(&ui.tree), hide_cursor);
    }
}

#[cfg(test)]
#[test]
fn locked_motion_without_a_native_cursor_still_delivers_fps_delta() {
    let coordinates = SurfaceCoordinates::new([800, 400], 2.0, 1.25);
    assert!(locked_motion(LockOwner::None, None, coordinates, [10.0, -5.0]).is_none());
    assert!(matches!(
        locked_motion(LockOwner::EngineFpsLook, None, coordinates, [10.0, -5.0]),
        Some(InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: [160.0, 80.0],
            delta: [4.0, -2.0]
        })
    ));
}

pub(super) fn redraw_after_input(tree: &UiTree, changed: bool) -> bool {
    changed
        || tree.has_dirty_visuals()
        || tree.has_active_animations()
        || tree.has_anim_frame_request()
}

impl<A: HostApp> Driver<A> {
    pub(super) fn advance_window_shortcut_clock(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        now: Instant,
    ) {
        if self
            .session
            .active_mut(id)
            .is_some_and(|(_, _, ui)| ui.advance_shortcut_clock(now))
        {
            self.actions(event_loop, id, None, InputResponse::default());
        }
    }

    pub(super) fn actions(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        event: Option<&InputEvent>,
        mut response: InputResponse,
    ) -> InputResponse {
        let host = &mut self.session;
        let Some(window) = live_window(&mut host.windows, id) else {
            return InputResponse::default();
        };
        let Some((surface, ui)) = window.active_surface(&mut host.surfaces) else {
            return InputResponse::default();
        };
        let revision = ui.store.value_revision();
        if let Err(error) = ui.inspector_actions(surface, &mut self.app) {
            self.app.on_error(id, &error.to_string());
        }
        let mut commands = drain_actions(
            &mut self.app,
            &mut host.clipboard,
            surface,
            ui,
            event,
            &mut response,
        );
        if let Some(lock) = response.pointer_lock
            && !window.pointer_lock(lock, mouse_lock_hides_cursor(&ui.tree))
        {
            response = ui
                .widgets
                .dispatch(&mut ui.tree, ui.root, MOUSE_CANCEL, Default::default());
            commands.extend(drain_actions(
                &mut self.app,
                &mut host.clipboard,
                surface,
                ui,
                Some(&MOUSE_CANCEL),
                &mut response,
            ));
            if response.pointer_lock == Some(false) {
                window.pointer_lock(false, true);
            }
        }
        if ui.store.value_revision() != revision
            && let Err(error) = ui.flush_mounts_with_app(surface, &mut self.app)
        {
            self.app.on_error(id, &error.to_string());
        }
        let cursor_changed = window.set_ui_cursor(ui.cursor_with_app(surface, &self.app));
        if redraw_after_input(&ui.tree, cursor_changed) {
            window.window.request_redraw();
        }
        response.accepts_text &= response.target == ui.tree.focused();
        self.commands(event_loop, commands);
        response
    }

    pub(super) fn dispatch(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        event: InputEvent,
    ) -> InputResponse {
        let now = Instant::now();
        self.advance_window_shortcut_clock(event_loop, id, now);
        let host = &mut self.session;
        let Some(window) = live_window(&mut host.windows, id) else {
            return InputResponse::default();
        };
        let Some((surface, ui)) = window.active_surface(&mut host.surfaces) else {
            return InputResponse::default();
        };
        let caret_changed = !window.occluded
            && window.window.is_minimized() != Some(true)
            && window.caret_clock.tick(ui, now);
        let input = window.frame_input(ui, 0.0);
        let layout = if matches!(
            event,
            InputEvent::TrackpadScroll {
                phase: ScrollPhase::Started | ScrollPhase::Moved | ScrollPhase::Ended,
                delta,
                ..
            } if delta != [0.0; 2]
        ) {
            ui.flush_mounts_with_app(surface, &mut self.app)
                .map(|()| ui.layout_with_app(surface, input, &mut self.app))
        } else {
            refresh_input_layout(ui, &event, surface, input, &mut self.app)
        };
        if let Err(error) = layout {
            if caret_changed {
                window.window.request_redraw();
            }
            self.app.on_error(id, &error.to_string());
            return InputResponse::default();
        }
        if self.app.intercept_input(surface, ui, &event)
            || ui
                .inspector_input(
                    surface,
                    &mut self.app,
                    window.options.visual_inspector,
                    &event,
                )
                .unwrap_or_else(|error| {
                    self.app.on_error(id, &error.to_string());
                    true
                })
        {
            cancel_intercepted_key_chord(ui, &event);
            let cursor_changed = window.set_ui_cursor(ui.cursor_with_app(surface, &self.app));
            if redraw_after_input(&ui.tree, caret_changed || cursor_changed) {
                window.window.request_redraw();
            }
            return InputResponse {
                consumed: true,
                ..Default::default()
            };
        }
        let response = surface_input(ui, &event, |write| match write {
            Some(text) => host.clipboard.set_text(text).ok().map(|()| String::new()),
            None => host.clipboard.get_text().ok(),
        });
        if let Some(drag) = ui
            .tree
            .drag_session()
            .filter(|drag| drag.pointer() == PointerId::Mouse)
        {
            let transferable = drag.payload().kind != DragKindId::DOCK;
            let floating = !transferable
                && id != HostWindowId::PRIMARY
                && drag.payload().handles.as_slice() == [surface.0];
            if self
                .session
                .drag
                .active
                .replace(ActiveDrag {
                    window: id,
                    surface,
                    state: Drag::Attached { transferable },
                })
                .is_none()
            {
                event_loop.listen_device_events(DeviceEvents::Always);
            }
            if floating {
                self.detach_drag(event_loop, id);
            }
        } else if self.session.drag.attached_to(id) {
            self.session.clear_drag(event_loop, Some(id));
        }
        self.actions(event_loop, id, Some(&event), response)
    }

    pub(super) fn sync_window_input(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
        let dragging = self.session.drag.attached_to(id);
        let Some((window, _, ui)) = self.session.active_mut(id) else {
            return;
        };
        let focused = window.window.has_focus();
        let modifiers = if focused {
            input_modifiers(window.modifiers)
        } else {
            Default::default()
        };
        if !dragging {
            ui.tree.set_input_modifiers(modifiers);
        }
        if focused != ui.tree.window_has_focus(ui.root) {
            self.focus_changed(event_loop, id, focused);
        } else {
            window.update_ime(ui);
        }
    }

    pub(super) fn focus_changed(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        focused: bool,
    ) {
        self.check_popup_lifetimes = true;
        if !focused {
            self.leave_drag_window(event_loop, id);
        }
        let dragging = self.session.drag.attached_to(id);
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        if focused {
            window.focused_at = Some(Instant::now());
        }
        if !focused {
            window.set_modifiers(NativeModifiers::default(), &mut self.session.surfaces);
            window.touches.clear();
            window.files.leave();
            window.set_lock(LockOwner::None);
            window.disable_ime();
            if let Some((surface, ui)) = window.active_surface(&mut self.session.surfaces)
                && self.session.dock.transferring_from(id, surface)
            {
                // Showing a staged destination can take focus away before its frame is accepted.
                window.transfer_blur = true;
                ui.pause_for_window_transfer();
                self.actions(event_loop, id, None, InputResponse::default());
                return;
            }
        } else {
            window.transfer_blur = false;
            if !dragging && let Some((_, ui)) = window.active_surface(&mut self.session.surfaces) {
                ui.tree
                    .set_input_modifiers(input_modifiers(window.modifiers));
            }
        }
        self.dispatch(event_loop, id, InputEvent::WindowFocus(focused));
        if focused && let Some((window, _, ui)) = self.session.active_mut(id) {
            window.update_ime(ui);
        }
    }

    fn modifiers_changed(&mut self, id: HostWindowId, modifiers: NativeModifiers) {
        let host = &mut self.session;
        let Some(window) = live_window(&mut host.windows, id) else {
            return;
        };
        let focused = window.window.has_focus();
        if host.drag.attached_to(id) {
            window.modifiers = modifiers;
        } else {
            window.set_modifiers(modifiers, &mut host.surfaces);
        }
        if let Some(owner) = host
            .drag
            .set_modifiers(&mut host.surfaces, modifiers, focused)
            && let Some(window) = live_window(&mut host.windows, owner)
        {
            window.window.request_redraw();
        }
    }

    pub(super) fn dispatch_file_batch(&mut self, event_loop: &ActiveEventLoop) -> bool {
        let windows: Vec<_> = self
            .session
            .windows
            .iter()
            .filter(|(_, window)| {
                !window.retiring && window.active.is_some() && window.files.pending()
            })
            .map(|(&id, _)| id)
            .collect();
        for id in windows {
            let Some(window) = live_window(&mut self.session.windows, id) else {
                continue;
            };
            let point = window
                .files
                .is_hovering()
                .then(|| self.session.file_pointer(id))
                .flatten();
            if let Some(window) = live_window(&mut self.session.windows, id)
                && let Some(event) = window.files.drain(point)
            {
                self.dispatch(event_loop, id, event);
            }
        }
        self.session
            .windows
            .values()
            .any(|window| !window.retiring && window.active.is_some() && window.files.is_hovering())
    }

    pub(super) fn route_window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        native: WindowId,
        event: WindowEvent,
    ) {
        let Some(&id) = self.session.native.get(&native) else {
            return;
        };
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        window.accesskit.process_event(&window.window, &event);
        if matches!(&event, WindowEvent::Resized(_) | WindowEvent::Occluded(_)) {
            self.check_popup_lifetimes = true;
        }
        match event {
            WindowEvent::RedrawRequested => {
                if let Err(error) = self.redraw(event_loop, id)
                    && self.session.lost_gpu().is_none()
                {
                    let popup_flush_failed = matches!(&error, HostError::Blueprint(_))
                        && self
                            .session
                            .windows
                            .get(&id)
                            .is_some_and(|window| window.popup.is_some());
                    if !popup_flush_failed && !self.close_popup_at(event_loop, id) {
                        self.drop_frame(event_loop, id);
                    }
                    self.app.on_error(id, &error.to_string());
                }
            }
            WindowEvent::Moved(_) => self.sync_popups(event_loop, id),
            WindowEvent::Resized(size) => {
                window.resize(self.session.gpu.as_ref(), size);
                if size.width == 0 || size.height == 0 {
                    self.cancel_presentation(event_loop, id);
                } else {
                    self.sync_environment(id, None);
                }
            }
            WindowEvent::ScaleFactorChanged {
                scale_factor,
                inner_size_writer,
            } => {
                let limit = self
                    .session
                    .gpu
                    .as_ref()
                    .filter(|gpu| !gpu.errors.is_lost())
                    .map(|gpu| gpu.device.limits().max_texture_dimension_2d);
                window.scale_factor_changed(scale_factor, inner_size_writer, limit);
                self.sync_environment(id, None);
                self.sync_popups(event_loop, id);
            }
            WindowEvent::ThemeChanged(theme) => self.sync_environment(id, Some(theme)),
            WindowEvent::Occluded(occluded) => {
                window.occluded = occluded && window.revealed;
                if window.occluded {
                    self.cancel_presentation(event_loop, id);
                } else if !occluded {
                    window.window.request_redraw();
                }
            }
            WindowEvent::CloseRequested if window.popup.is_some() => {
                self.close_popup_at(event_loop, id);
            }
            WindowEvent::CloseRequested => self.request_close(event_loop, id),
            WindowEvent::Focused(focused) => {
                if focused {
                    self.sync_environment(id, None);
                }
                self.focus_changed(event_loop, id, focused);
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            WindowEvent::CursorEntered { .. } => {
                window.cursor_entered = true;
                #[cfg(target_os = "linux")]
                window.files.cursor_entered();
                self.session.cursor_window = Some(id);
            }
            WindowEvent::CursorMoved { position, .. } => {
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                {
                    self.session.cursor_window = Some(id);
                }
                let prior = window.cursor.replace(position).unwrap_or(position);
                let delta = window
                    .coordinates
                    .logical_delta([position.x - prior.x, position.y - prior.y]);
                if window.lock == LockOwner::None {
                    self.mouse(event_loop, id, Mouse::Move(delta));
                }
            }
            WindowEvent::CursorLeft { .. } => {
                if window.lock != LockOwner::None {
                    return;
                }
                let dragging = self.session.drag.attached_to(id);
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                let preserve_cursor = matches!(self.session.drag.active, Some(ActiveDrag { window: owner, state: Drag::Floating(_), .. }) if owner == id);
                #[cfg(any(target_os = "macos", target_os = "windows"))]
                let preserve_cursor = false;
                #[cfg(target_os = "linux")]
                if matches!(
                    window.window.window_handle().map(|handle| handle.as_raw()),
                    Ok(RawWindowHandle::Wayland(_))
                ) {
                    let point = window.cursor.and_then(|cursor| window.point(cursor));
                    window.files.cursor_left(point);
                }
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                {
                    window.cursor_entered = false;
                    if !preserve_cursor && self.session.cursor_window == Some(id) {
                        self.session.cursor_window = None;
                    }
                }
                if !preserve_cursor
                    && (dragging
                        || window
                            .active
                            .and_then(|surface| self.session.surfaces.get(&surface))
                            .is_none_or(|(ui, _)| {
                                ui.tree.pointer_capture(PointerId::Mouse).is_none()
                            }))
                {
                    window.cursor = None;
                }
                self.dispatch(
                    event_loop,
                    id,
                    InputEvent::PointerLeave {
                        id: PointerId::Mouse,
                    },
                );
                self.leave_drag_window(event_loop, id);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.mouse(event_loop, id, mouse_button(button, state))
            }
            WindowEvent::MouseWheel { delta, phase, .. } => {
                let cursor = window.cursor;
                let modifiers = input_modifiers(window.modifiers);
                let coordinates = window.coordinates;
                let phase = wheel_phase(delta, phase, coordinates, modifiers);
                let point = match cursor {
                    Some(cursor) => window.point(cursor),
                    None => self.session.file_pointer(id).or_else(|| {
                        let [width, height] = coordinates.mapping().viewport().size;
                        Some([width * 0.5, height * 0.5])
                    }),
                };
                if let Some(point) = point {
                    self.dispatch(event_loop, id, phase.at(PointerId::Mouse, point));
                } else if let Mouse::TrackpadScroll(
                    _,
                    modifiers,
                    phase @ (ScrollPhase::Ended | ScrollPhase::Cancelled),
                ) = phase
                {
                    self.dispatch(
                        event_loop,
                        id,
                        Mouse::TrackpadScroll([0.0; 2], modifiers, phase)
                            .at(PointerId::Mouse, [-1.0; 2]),
                    );
                }
            }
            WindowEvent::HoveredFile(path) => window.files.hover(path),
            WindowEvent::HoveredFileCancelled => window.files.leave(),
            WindowEvent::DroppedFile(path) => {
                let point = window
                    .files
                    .needs_drop_point()
                    .then(|| self.session.file_pointer(id))
                    .flatten();
                if let Some(window) = live_window(&mut self.session.windows, id) {
                    window.files.drop_file(path, point);
                }
            }
            WindowEvent::Touch(touch) => {
                if let Some(event) = window.touches.route(window.coordinates, touch) {
                    self.dispatch(event_loop, id, event);
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers_changed(id, modifiers);
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                let key = NativeKey::from_winit(&event, window.modifiers, is_synthetic);
                if key.cancels_drag()
                    && window
                        .active_surface(&mut self.session.surfaces)
                        .is_none_or(|(_, ui)| {
                            ui.tree
                                .focused()
                                .and_then(|id| ui.tree.marked_range_utf16(id))
                                .is_none()
                        })
                {
                    self.cancel_drag(event_loop);
                }
                key.dispatch(|event| self.dispatch(event_loop, id, event));
            }
            WindowEvent::Ime(ime) => {
                let accepts = window.accepts_ime_event(&ime);
                let transferring = window
                    .active
                    .is_some_and(|surface| self.session.dock.transferring_from(id, surface));
                if transferring {
                    return;
                }
                if matches!(ime, Ime::Enabled) {
                    // Wayland can activate text input after the first cursor area was sent.
                    if let Some((_, ui)) = window.active_surface(&mut self.session.surfaces) {
                        window.update_ime(ui);
                    }
                } else if accepts && let Some(event) = ime_input(ime) {
                    self.dispatch(event_loop, id, event);
                }
            }
            _ => {}
        }
    }

    pub(super) fn route_device_event(&mut self, event_loop: &ActiveEventLoop, event: DeviceEvent) {
        if let DeviceEvent::Button {
            button: PRIMARY_DEVICE_BUTTON,
            state: ElementState::Released,
        } = event
        {
            // A native window can receive the same release later in this event batch.
            self.session.drag.note_release();
        }
        let DeviceEvent::MouseMotion { delta: (x, y) } = event else {
            return;
        };
        let Some((&id, window)) = self
            .session
            .windows
            .iter()
            .find(|(_, w)| w.lock != LockOwner::None)
        else {
            return;
        };
        let Some(movement) = locked_motion(window.lock, window.cursor, window.coordinates, [x, y])
        else {
            return;
        };
        if window.lock == LockOwner::FretWidget {
            self.dispatch(event_loop, id, movement);
        } else {
            self.actions(event_loop, id, Some(&movement), InputResponse::default());
        }
    }

    pub(super) fn sync_environment(
        &mut self,
        id: HostWindowId,
        theme: Option<winit::window::Theme>,
    ) {
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        let environment = HostEnvironment::native(&window.window);
        if window
            .environment
            .refresh(environment, window.options.theme.or(theme))
        {
            window.extracted = None;
            window.window.request_redraw();
        }
        if let Some((surface, ui)) = window.active_surface(&mut self.session.surfaces) {
            let mut input = window.frame_input(ui, 0.0);
            window.safe_area =
                window
                    .environment
                    .sync(surface, ui, &mut self.app, &mut input, window.coordinates);
        }
    }
}
