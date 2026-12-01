use std::collections::HashMap;

use fret_core::behaviors::Interaction;
use fret_core::input::PointerPhase as Mouse;
use fret_core::{CursorIcon, InputEvent, InputResponse, PointerButton, PointerId};
use fret_data::frame::SurfaceFrameInput;
use winit::dpi::PhysicalPosition;
use winit::event::{ElementState, Ime, MouseButton, Touch, TouchPhase};
use winit::window::CursorIcon as WinitCursor;

use super::{HostApp, HostError, HostedSurface, SurfaceCoordinates};
use crate::dock::{SurfaceId, accessors, records};

accessors! {
    pub(super) fn cursor_icon(icon: CursorIcon) -> WinitCursor = match icon {
        CursorIcon::Default => WinitCursor::Default, CursorIcon::Pointer => WinitCursor::Pointer,
        CursorIcon::Text => WinitCursor::Text, CursorIcon::Crosshair => WinitCursor::Crosshair,
        CursorIcon::Grab => WinitCursor::Grab, CursorIcon::Grabbing => WinitCursor::Grabbing,
        CursorIcon::EwResize => WinitCursor::EwResize, CursorIcon::NsResize => WinitCursor::NsResize,
        CursorIcon::NeswResize => WinitCursor::NeswResize, CursorIcon::NwseResize => WinitCursor::NwseResize,
        CursorIcon::ColResize => WinitCursor::ColResize, CursorIcon::RowResize => WinitCursor::RowResize,
        CursorIcon::Move => WinitCursor::Move, CursorIcon::NotAllowed => WinitCursor::NotAllowed,
        CursorIcon::Wait => WinitCursor::Wait, CursorIcon::Progress => WinitCursor::Progress,
        CursorIcon::Help => WinitCursor::Help, CursorIcon::Copy => WinitCursor::Copy,
        CursorIcon::ZoomIn => WinitCursor::ZoomIn, CursorIcon::ZoomOut => WinitCursor::ZoomOut,
    };
    pub(super) fn mouse_button(button: MouseButton, state: ElementState) -> Mouse = {
        let button = match button {
            MouseButton::Left => PointerButton::Primary, MouseButton::Right => PointerButton::Secondary,
            MouseButton::Middle => PointerButton::Middle, MouseButton::Back => PointerButton::Other(4),
            MouseButton::Forward => PointerButton::Other(5), MouseButton::Other(key) => PointerButton::Other(key),
        };
        if state == ElementState::Pressed { Mouse::Down(button) } else { Mouse::Up(button) }
    };
    pub(super) fn ime_input(ime: Ime) -> Option<InputEvent> = Some(match ime {
        Ime::Preedit(text, range) => {
            let units = |byte| text.get(..byte).map(|text| text.encode_utf16().count());
            let selection_utf16 = range.and_then(|(a, b)| Some(fret_core::Utf16Range::new(units(a)?, units(b)?)));
            InputEvent::ImePreedit { text: text.into(), selection_utf16 }
        }
        Ime::Commit(text) => InputEvent::TextCommit(text.into()),
        Ime::Disabled => InputEvent::ImePreedit { text: Default::default(), selection_utf16: None },
        Ime::Enabled => return None,
    });
}

#[derive(Debug, Default)]
pub(super) struct TouchPositions(HashMap<u64, PhysicalPosition<f64>>);

impl TouchPositions {
    pub(super) fn route(
        &mut self,
        coordinates: SurfaceCoordinates,
        touch: Touch,
    ) -> Option<InputEvent> {
        let pointer = PointerId::Touch(touch.id);
        let point = coordinates.logical([touch.location.x, touch.location.y]);
        let button = PointerButton::Primary;
        Some(match touch.phase {
            TouchPhase::Started => {
                self.0.insert(touch.id, touch.location);
                Mouse::Down(button).at(pointer, point)
            }
            TouchPhase::Moved => {
                let previous = self.0.get_mut(&touch.id)?;
                let delta = coordinates
                    .logical_delta([touch.location.x - previous.x, touch.location.y - previous.y]);
                *previous = touch.location;
                Mouse::Move(delta).at(pointer, point)
            }
            TouchPhase::Ended => {
                self.0.remove(&touch.id)?;
                Mouse::Up(button).at(pointer, point)
            }
            TouchPhase::Cancelled => {
                self.0.remove(&touch.id)?;
                InputEvent::PointerCancel { id: pointer }
            }
        })
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

records! {
    pub(super) fn refresh_input_layout(ui: &mut HostedSurface, event: &InputEvent,
        surface: SurfaceId, input: SurfaceFrameInput, app: &mut impl HostApp) -> Result<(), HostError> {
        use InputEvent::*;
        if matches!(event, PointerDown { .. } | PointerUp { .. } | PointerMove { .. } | Wheel { .. }
            | ExternalFileHover { .. } | ExternalFileDrop { .. }
            | KeyDown { .. } | Navigate { .. }) {
            ui.flush_mounts(app.frame_mounts(surface))?;
            ui.layout_with_app(surface, input, app);
        }
        Ok(())
    }
    pub(super) fn surface_input(ui: &mut HostedSurface, event: &InputEvent, clipboard: impl FnOnce(Option<&str>) -> Option<String>) -> InputResponse {
        if clipboard_key(ui, event, clipboard) { InputResponse { consumed: true, ..Default::default() } }
        else { ui.widgets.dispatch(&mut ui.tree, ui.root, event.clone(), Default::default()) }
    }
    fn clipboard_key(ui: &mut HostedSurface, event: &InputEvent, clipboard: impl FnOnce(Option<&str>) -> Option<String>) -> bool {
        use fret_core::ChangeSource::Keyboard;
        let InputEvent::KeyDown { stroke, repeat: false } = event else { return false; };
        if !ui.tree.window_has_focus(ui.root) { return false; }
        let cut = stroke.primary_letter(b'x');
        let paste = stroke.primary_letter(b'v');
        if !cut && !paste && !stroke.primary_letter(b'c') { return false; }
        let Some(id) = ui.tree.focused().filter(|&id| ui.tree.is_text_editing(id)
            || ui.tree.is_text_selectable(id)
            || ui.tree.text_edit(id).is_some() && ui.tree.semantic_flags(id).contains(fret_core::semantics::SemanticsFlags::READ_ONLY))
        else { return false; };
        let intent = if paste || cut { Interaction::Edit } else { Interaction::Read };
        if !ui.tree.can_interact_in(ui.root, id, intent) { return false; }
        if ui.tree.marked_range_utf16(id).is_some() { return true; }
        let changed = if paste {
            clipboard(None).is_some_and(|text| {
                let before = ui.tree.kind(id).cloned();
                ui.tree.paste_text(ui.root, &text, Keyboard) && ui.tree.kind(id) != before.as_ref()
            })
        } else if let Some(text) = ui.tree.copy_selection(ui.root)
            && clipboard(Some(text)).is_some() && cut {
            ui.tree.cut_selection(ui.root, Keyboard).is_some()
        } else {
            false
        };
        if changed {
            ui.widgets.sync_number_draft(&mut ui.tree, id, Keyboard);
        }
        true
    }
}

#[cfg(test)]
use super::NativeKey;

#[cfg(test)]
#[path = "../../tests/support/native_clipboard.rs"]
mod native_clipboard;

#[cfg(test)]
#[path = "../../tests/support/native_pointer.rs"]
mod native_pointer;
