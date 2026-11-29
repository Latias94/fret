use fret_core::behaviors::Interaction;
use fret_core::input::PointerPhase as Mouse;
use fret_core::{
    CursorIcon, InputEvent, InputResponse, KeyCode, KeyStroke, Modifiers, PointerButton, PointerId,
};
use winit::event::{
    ElementState, Ime, KeyEvent, Modifiers as NativeModifiers, MouseButton, Touch, TouchPhase,
};
use winit::keyboard::{Key, NamedKey};
use winit::window::CursorIcon as WinitCursor;

use super::{HostedSurface, SurfaceCoordinates};
use crate::dock::{accessors, records};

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
    pub(super) fn touch_input(coordinates: SurfaceCoordinates, touch: Touch) -> InputEvent = {
        let pointer = PointerId::Touch(touch.id);
        let point = coordinates.logical([touch.location.x, touch.location.y]);
        let button = PointerButton::Primary;
        match touch.phase {
            TouchPhase::Started => Mouse::Down(button).at(pointer, point),
            TouchPhase::Moved => Mouse::Move([0.0; 2]).at(pointer, point),
            TouchPhase::Ended => Mouse::Up(button).at(pointer, point),
            TouchPhase::Cancelled => InputEvent::PointerCancel { id: pointer },
        }
    };
    pub(super) fn ime_input(ime: Ime) -> Option<InputEvent> = Some(match ime {
        Ime::Preedit(text, range) => {
            let units = |byte| text.get(..byte).map(|text| text.encode_utf16().count());
            let selection_utf16 = range.and_then(|(a, b)| Some(units(a)?..units(b)?));
            InputEvent::ImePreedit { text: text.into(), selection_utf16 }
        }
        Ime::Commit(text) => InputEvent::TextCommit(text.into()),
        Ime::Disabled => InputEvent::ImePreedit { text: Default::default(), selection_utf16: None },
        Ime::Enabled => return None,
    });
}

records! {
    pub(super) fn surface_input(ui: &mut HostedSurface, event: &InputEvent, clipboard: impl FnOnce(Option<&str>) -> Option<String>) -> InputResponse {
        if clipboard_key(ui, event, clipboard) { InputResponse { consumed: true, ..Default::default() } }
        else { ui.widgets.dispatch_input(&mut ui.tree, ui.root, event.clone()) }
    }
    fn clipboard_key(ui: &mut HostedSurface, event: &InputEvent, clipboard: impl FnOnce(Option<&str>) -> Option<String>) -> bool {
        use fret_core::ChangeSource::Keyboard;
        let InputEvent::KeyDown { stroke: KeyStroke { key: KeyCode::Character(key), modifiers }, repeat: false } = event
        else { return false; };
        if !(modifiers.ctrl || modifiers.meta) || modifiers.alt { return false; }
        let cut = key.eq_ignore_ascii_case("x");
        let paste = key.eq_ignore_ascii_case("v");
        if !cut && !paste && !key.eq_ignore_ascii_case("c") { return false; }
        let Some(id) = ui.tree.focused().filter(|&id| ui.tree.is_text_editing(id)
            || ui.tree.text_edit(id).is_some() && ui.tree.semantic_flags(id).contains(fret_core::semantics::SemanticsFlags::READ_ONLY))
        else { return false; };
        let intent = if paste || cut { Interaction::Edit } else { Interaction::Read };
        if !ui.tree.can_interact_in(ui.root, id, intent) { return false; }
        if ui.tree.marked_range_utf16(id).is_some() { return true; }
        if paste {
            if let Some(text) = clipboard(None) { ui.tree.paste_text(ui.root, &text, Keyboard); }
        } else if let Some(text) = ui.tree.copy_selection(ui.root)
            && clipboard(Some(text)).is_some() && cut {
            ui.tree.cut_selection(ui.root, Keyboard);
        }
        true
    }
}

records! {
    /// Winit's logical key and committed character data, also usable by headless drivers.
    #[derive(Debug)]
    pub struct NativeKey<'a> {
        pub key: &'a Key, pub state: ElementState, pub repeat: bool, pub text: Option<&'a str>,
        pub modifiers: Modifiers, pub is_synthetic: bool,
    }
}

impl NativeKey<'_> {
    accessors! {
        pub fn from_winit(event: &KeyEvent, modifiers: NativeModifiers, is_synthetic: bool) -> NativeKey<'_> = {
            let state = modifiers.state();
            NativeKey {
                key: &event.logical_key, state: event.state, repeat: event.repeat, text: event.text.as_deref(),
                modifiers: Modifiers { shift: state.shift_key(), ctrl: state.control_key(), alt: state.alt_key(), meta: state.super_key() },
                is_synthetic,
            }
        };
    }

    records! {
        /// Routes the key command before offering its printable text to a focused editor.
        pub fn dispatch(self, mut send: impl FnMut(InputEvent) -> InputResponse) {
            if self.is_synthetic || matches!(self.key, Key::Dead(_)) { return; }
            let Some(key) =
                key(self.key).or_else(|| self.text.filter(|text| !text.is_empty()).map(|text| KeyCode::Character(text.into())))
            else {
                return;
            };
            let stroke = KeyStroke { key, modifiers: self.modifiers, };
            if self.state == ElementState::Released {
                send(InputEvent::KeyUp { stroke });
                return;
            }
            let response = send(InputEvent::KeyDown { stroke, repeat: self.repeat, });
            if response.accepts_text
                && !(self.modifiers.ctrl || self.modifiers.meta || !cfg!(target_os = "macos") && self.modifiers.alt)
                && let Some(text) = self.text.filter(|text| !text.chars().all(char::is_control))
            {
                let text = if text.chars().any(char::is_control) {
                    text.chars()
                        .filter(|ch| !ch.is_control()).collect::<String>().into()
                } else {
                    text.into()
                };
                send(InputEvent::TextCommit(text));
            }
        }
    }
}

records! {
    fn key(key: &Key) -> Option<KeyCode> {
        use fret_core::NavDirection::*;
        use KeyCode as K;
        let key = match key {
            Key::Character(text) => return (!text.is_empty()).then(|| K::Character(text.as_str().into())),
            Key::Named(key) => key,
            _ => return None,
        };
        Some(match key {
            NamedKey::Enter => K::Enter, NamedKey::Escape => K::Escape, NamedKey::Tab => K::Tab,
            NamedKey::Space => K::Space, NamedKey::Backspace => K::Backspace, NamedKey::Delete => K::Delete,
            NamedKey::Home => K::Home, NamedKey::End => K::End,
            NamedKey::PageUp => K::PageUp, NamedKey::PageDown => K::PageDown,
            NamedKey::ArrowUp => K::Arrow(Up), NamedKey::ArrowDown => K::Arrow(Down),
            NamedKey::ArrowLeft => K::Arrow(Left), NamedKey::ArrowRight => K::Arrow(Right),
            NamedKey::F1 => K::Function(1), NamedKey::F2 => K::Function(2), NamedKey::F3 => K::Function(3),
            NamedKey::F4 => K::Function(4), NamedKey::F5 => K::Function(5), NamedKey::F6 => K::Function(6),
            NamedKey::F7 => K::Function(7), NamedKey::F8 => K::Function(8), NamedKey::F9 => K::Function(9),
            NamedKey::F10 => K::Function(10), NamedKey::F11 => K::Function(11), NamedKey::F12 => K::Function(12),
            NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Super | NamedKey::Meta => K::Modifier,
            _ => return None,
        })
    }
}

#[cfg(test)]
#[path = "../../tests/support/native_clipboard.rs"]
mod native_clipboard;
