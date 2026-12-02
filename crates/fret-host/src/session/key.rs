use fret_core::{InputEvent, InputResponse, KeyCode, KeyStroke, Modifiers, PhysicalKey};
use winit::event::{ElementState, KeyEvent, Modifiers as NativeModifiers};
use winit::keyboard::{Key, NamedKey};
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;

use crate::dock::records;

/// Winit's logical and physical key state, also usable by headless drivers.
#[derive(Debug)]
pub struct NativeKey<'a> {
    pub key: &'a Key,
    pub key_without_modifiers: Option<Key>,
    pub physical_key: Option<PhysicalKey>,
    pub state: ElementState,
    pub repeat: bool,
    pub text: Option<&'a str>,
    pub modifiers: Modifiers,
    pub right_alt: bool,
    pub is_synthetic: bool,
}

impl NativeKey<'_> {
    pub fn from_winit(
        event: &KeyEvent,
        modifiers: NativeModifiers,
        is_synthetic: bool,
    ) -> NativeKey<'_> {
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        observe_lock_key(event, is_synthetic);
        NativeKey {
            key: &event.logical_key,
            #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
            key_without_modifiers: Some(event.key_without_modifiers()),
            #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
            key_without_modifiers: None,
            physical_key: native_physical_key(event.physical_key),
            state: event.state,
            repeat: event.repeat,
            text: event.text.as_deref(),
            modifiers: input_modifiers(modifiers),
            right_alt: modifiers.ralt_state() == winit::keyboard::ModifiersKeyState::Pressed,
            is_synthetic,
        }
    }

    pub(super) fn cancels_drag(&self) -> bool {
        !self.is_synthetic
            && self.state == ElementState::Pressed
            && !self.repeat
            && !self.modifiers.shortcut()
            && matches!(self.key, Key::Named(NamedKey::Escape))
    }

    /// Routes the key command before offering printable text to the editor.
    pub fn dispatch(self, send: impl FnMut(InputEvent) -> InputResponse) {
        self.dispatch_on(std::env::consts::OS, send);
    }

    fn dispatch_on(self, os: &str, mut send: impl FnMut(InputEvent) -> InputResponse) {
        if self.is_synthetic {
            return;
        }
        let plain = self
            .key_without_modifiers
            .as_ref()
            .and_then(|key| match key {
                Key::Character(text) if !text.is_empty() => Some(text.as_str()),
                _ => None,
            });
        let printable = self
            .text
            .filter(|text| text.chars().any(|ch| !ch.is_control()));
        let mods = self.modifiers;
        // Winit can report AltGr with Ctrl and Alt cleared. When Alt is set,
        // Shift alone can explain a character change such as 1 becoming !.
        let alt_graph_modifiers = match os {
            "macos" => false,
            "windows" => mods.ctrl,
            _ => mods.ctrl || !mods.shift,
        };
        let alt_graph = alt_graph_modifiers
            && mods.alt
            && !mods.meta
            && self.right_alt
            && matches!(self.key, Key::Character(_))
            && plain.zip(printable).is_some_and(|(base, text)| {
                base.chars()
                    .flat_map(char::to_lowercase)
                    .ne(text.chars().flat_map(char::to_lowercase))
            });
        let modifiers = if alt_graph {
            Modifiers {
                ctrl: false,
                alt: false,
                ..mods
            }
        } else {
            mods
        };
        let key = match self.key {
            Key::Dead(mark) if mods.shortcut() => {
                let mark = plain
                    .and_then(|text| {
                        let mut chars = text.chars();
                        chars.next().filter(|_| chars.next().is_none())
                    })
                    .or(*mark);
                KeyCode::Dead(mark)
            }
            Key::Dead(_) => return,
            _ => {
                let logical = key(self.key);
                let numpad = self.physical_key.and_then(PhysicalKey::numpad_key);
                if let Some(numpad) = numpad.filter(|_| {
                    !matches!(
                        logical,
                        Some(
                            KeyCode::Arrow(_)
                                | KeyCode::Home
                                | KeyCode::End
                                | KeyCode::PageUp
                                | KeyCode::PageDown
                                | KeyCode::Insert
                                | KeyCode::Delete
                        )
                    )
                }) {
                    numpad
                } else if modifiers.shortcut()
                    && let Some(base) = plain
                {
                    KeyCode::Character(base.into())
                } else if let Some(logical) = logical {
                    logical
                } else if let Some(text) = printable {
                    KeyCode::Character(text.into())
                } else if self.physical_key.is_some() {
                    KeyCode::Unidentified
                } else {
                    return;
                }
            }
        };
        let stroke = KeyStroke {
            key,
            modifiers,
            physical_key: self.physical_key,
        };
        if self.state == ElementState::Released {
            send(InputEvent::KeyUp { stroke });
            return;
        }
        let response = send(InputEvent::KeyDown {
            stroke,
            repeat: self.repeat,
        });
        if response.accepts_text
            && !matches!(self.key, Key::Dead(_))
            && (alt_graph || !mods.ctrl && !mods.meta && (os == "macos" || !mods.alt))
            && let Some(text) = printable
        {
            let text = if text.chars().any(char::is_control) {
                text.chars()
                    .filter(|ch| !ch.is_control())
                    .collect::<String>()
                    .into()
            } else {
                text.into()
            };
            send(InputEvent::TextCommit(text));
        }
    }
}

pub(super) fn input_modifiers(modifiers: NativeModifiers) -> Modifiers {
    let state = modifiers.state();
    let [caps_lock, num_lock] = lock_keys();
    Modifiers {
        shift: state.shift_key(),
        ctrl: state.control_key(),
        alt: state.alt_key(),
        meta: state.super_key(),
        caps_lock,
        num_lock,
    }
}

#[cfg(target_os = "macos")]
fn lock_keys() -> [bool; 2] {
    use objc2_app_kit::{NSEvent, NSEventModifierFlags};
    [
        NSEvent::modifierFlags_class().contains(NSEventModifierFlags::CapsLock),
        false,
    ]
}

#[cfg(target_os = "windows")]
fn lock_keys() -> [bool; 2] {
    [
        winsafe::GetKeyState(winsafe::co::VK::CAPITAL).1,
        winsafe::GetKeyState(winsafe::co::VK::NUMLOCK).1,
    ]
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
thread_local! {
    static LOCK_KEYS: std::cell::Cell<[bool; 2]> = const { std::cell::Cell::new([false; 2]) };
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn lock_keys() -> [bool; 2] {
    LOCK_KEYS.get()
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn observe_lock_key(event: &KeyEvent, synthetic: bool) {
    if synthetic || event.repeat || !event.state.is_pressed() {
        return;
    }
    let index = match event.logical_key {
        Key::Named(NamedKey::CapsLock) => 0,
        Key::Named(NamedKey::NumLock) => 1,
        _ => return,
    };
    let mut state = lock_keys();
    state[index] = !state[index];
    LOCK_KEYS.set(state);
}

/// Maps a button index from the standard Gamepad layout to a keymap key.
/// Directional-pad input can be sent as `InputEvent::Navigate`.
pub fn gamepad_button_key(index: u8) -> Option<KeyCode> {
    use KeyCode::*;
    [
        GamepadSouth,
        GamepadEast,
        GamepadWest,
        GamepadNorth,
        GamepadL1,
        GamepadR1,
        GamepadL2,
        GamepadR2,
        GamepadSelect,
        GamepadStart,
        GamepadL3,
        GamepadR3,
    ]
    .get(usize::from(index))
    .cloned()
}

fn native_physical_key(key: winit::keyboard::PhysicalKey) -> Option<PhysicalKey> {
    use winit::keyboard::{KeyCode as K, PhysicalKey as W};
    let W::Code(code) = key else {
        return None;
    };
    let usage = match code {
        K::KeyA => 0x04,
        K::KeyB => 0x05,
        K::KeyC => 0x06,
        K::KeyD => 0x07,
        K::KeyE => 0x08,
        K::KeyF => 0x09,
        K::KeyG => 0x0a,
        K::KeyH => 0x0b,
        K::KeyI => 0x0c,
        K::KeyJ => 0x0d,
        K::KeyK => 0x0e,
        K::KeyL => 0x0f,
        K::KeyM => 0x10,
        K::KeyN => 0x11,
        K::KeyO => 0x12,
        K::KeyP => 0x13,
        K::KeyQ => 0x14,
        K::KeyR => 0x15,
        K::KeyS => 0x16,
        K::KeyT => 0x17,
        K::KeyU => 0x18,
        K::KeyV => 0x19,
        K::KeyW => 0x1a,
        K::KeyX => 0x1b,
        K::KeyY => 0x1c,
        K::KeyZ => 0x1d,
        K::Digit1 => 0x1e,
        K::Digit2 => 0x1f,
        K::Digit3 => 0x20,
        K::Digit4 => 0x21,
        K::Digit5 => 0x22,
        K::Digit6 => 0x23,
        K::Digit7 => 0x24,
        K::Digit8 => 0x25,
        K::Digit9 => 0x26,
        K::Digit0 => 0x27,
        K::Enter => 0x28,
        K::Escape => 0x29,
        K::Backspace => 0x2a,
        K::Tab => 0x2b,
        K::Space => 0x2c,
        K::Minus => 0x2d,
        K::Equal => 0x2e,
        K::BracketLeft => 0x2f,
        K::BracketRight => 0x30,
        K::Backslash => 0x31,
        K::Semicolon => 0x33,
        K::Quote => 0x34,
        K::Backquote => 0x35,
        K::Comma => 0x36,
        K::Period => 0x37,
        K::Slash => 0x38,
        K::CapsLock => 0x39,
        K::F1 => 0x3a,
        K::F2 => 0x3b,
        K::F3 => 0x3c,
        K::F4 => 0x3d,
        K::F5 => 0x3e,
        K::F6 => 0x3f,
        K::F7 => 0x40,
        K::F8 => 0x41,
        K::F9 => 0x42,
        K::F10 => 0x43,
        K::F11 => 0x44,
        K::F12 => 0x45,
        K::PrintScreen => 0x46,
        K::ScrollLock => 0x47,
        K::Pause => 0x48,
        K::Insert => 0x49,
        K::Home => 0x4a,
        K::PageUp => 0x4b,
        K::Delete => 0x4c,
        K::End => 0x4d,
        K::PageDown => 0x4e,
        K::ArrowRight => 0x4f,
        K::ArrowLeft => 0x50,
        K::ArrowDown => 0x51,
        K::ArrowUp => 0x52,
        K::NumLock => 0x53,
        K::NumpadDivide => 0x54,
        K::NumpadMultiply => 0x55,
        K::NumpadSubtract => 0x56,
        K::NumpadAdd => 0x57,
        K::NumpadEnter => 0x58,
        K::Numpad1 => 0x59,
        K::Numpad2 => 0x5a,
        K::Numpad3 => 0x5b,
        K::Numpad4 => 0x5c,
        K::Numpad5 => 0x5d,
        K::Numpad6 => 0x5e,
        K::Numpad7 => 0x5f,
        K::Numpad8 => 0x60,
        K::Numpad9 => 0x61,
        K::Numpad0 => 0x62,
        K::NumpadDecimal => 0x63,
        K::IntlBackslash => 0x64,
        K::ContextMenu => 0x65,
        K::NumpadEqual => 0x67,
        K::F13 => 0x68,
        K::F14 => 0x69,
        K::F15 => 0x6a,
        K::F16 => 0x6b,
        K::F17 => 0x6c,
        K::F18 => 0x6d,
        K::F19 => 0x6e,
        K::F20 => 0x6f,
        K::F21 => 0x70,
        K::F22 => 0x71,
        K::F23 => 0x72,
        K::F24 => 0x73,
        K::IntlRo => 0x87,
        K::KanaMode => 0x88,
        K::IntlYen => 0x89,
        K::Convert => 0x8a,
        K::NonConvert => 0x8b,
        K::ControlLeft => 0xe0,
        K::ShiftLeft => 0xe1,
        K::AltLeft => 0xe2,
        K::SuperLeft => 0xe3,
        K::ControlRight => 0xe4,
        K::ShiftRight => 0xe5,
        K::AltRight => 0xe6,
        K::SuperRight => 0xe7,
        _ => return None,
    };
    Some(PhysicalKey(usage))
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
            NamedKey::ContextMenu => K::ContextMenu,
            NamedKey::Space => K::Space, NamedKey::Backspace => K::Backspace, NamedKey::Delete => K::Delete,
            NamedKey::Home => K::Home, NamedKey::End => K::End,
            NamedKey::PageUp => K::PageUp, NamedKey::PageDown => K::PageDown,
            NamedKey::Insert => K::Insert, NamedKey::PrintScreen => K::PrintScreen,
            NamedKey::MediaPlayPause => K::MediaPlayPause, NamedKey::MediaStop => K::MediaStop,
            NamedKey::MediaTrackNext => K::MediaNext, NamedKey::MediaTrackPrevious => K::MediaPrev,
            NamedKey::AudioVolumeUp => K::VolumeUp, NamedKey::AudioVolumeDown => K::VolumeDown,
            NamedKey::AudioVolumeMute => K::VolumeMute,
            NamedKey::CapsLock => K::CapsLock, NamedKey::NumLock => K::NumLock,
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
mod tests {
    use super::*;
    use fret_core::input::{KeyBinding, KeyChord};
    use fret_core::{ActionId, NodeKind, NodeStyle, UiAction, UiTree};
    use winit::keyboard::{KeyCode as K, PhysicalKey as W};

    #[test]
    fn translates_extended_keys_and_preserves_reported_lock_state() {
        for (logical, physical, expected) in [
            (Key::Character("7".into()), K::Numpad7, KeyCode::Numpad7),
            (Key::Character("+".into()), K::NumpadAdd, KeyCode::NumpadAdd),
            (
                Key::Named(NamedKey::Enter),
                K::NumpadEnter,
                KeyCode::NumpadEnter,
            ),
            (
                Key::Named(NamedKey::CapsLock),
                K::CapsLock,
                KeyCode::CapsLock,
            ),
            (Key::Named(NamedKey::NumLock), K::NumLock, KeyCode::NumLock),
            (Key::Named(NamedKey::Insert), K::Insert, KeyCode::Insert),
            (
                Key::Named(NamedKey::PrintScreen),
                K::PrintScreen,
                KeyCode::PrintScreen,
            ),
            (
                Key::Named(NamedKey::MediaPlayPause),
                K::MediaPlayPause,
                KeyCode::MediaPlayPause,
            ),
            (
                Key::Named(NamedKey::MediaStop),
                K::MediaStop,
                KeyCode::MediaStop,
            ),
            (
                Key::Named(NamedKey::MediaTrackNext),
                K::MediaTrackNext,
                KeyCode::MediaNext,
            ),
            (
                Key::Named(NamedKey::MediaTrackPrevious),
                K::MediaTrackPrevious,
                KeyCode::MediaPrev,
            ),
            (
                Key::Named(NamedKey::AudioVolumeUp),
                K::AudioVolumeUp,
                KeyCode::VolumeUp,
            ),
            (
                Key::Named(NamedKey::AudioVolumeDown),
                K::AudioVolumeDown,
                KeyCode::VolumeDown,
            ),
            (
                Key::Named(NamedKey::AudioVolumeMute),
                K::AudioVolumeMute,
                KeyCode::VolumeMute,
            ),
        ] {
            let modifiers = Modifiers {
                caps_lock: true,
                num_lock: true,
                ..Default::default()
            };
            let physical_key = native_physical_key(W::Code(physical));
            let mut received = None;
            NativeKey {
                key: &logical,
                key_without_modifiers: None,
                physical_key,
                state: ElementState::Pressed,
                repeat: false,
                text: None,
                modifiers,
                right_alt: false,
                is_synthetic: false,
            }
            .dispatch(|event| {
                received = Some(event);
                InputResponse::default()
            });
            assert_eq!(
                received,
                Some(InputEvent::KeyDown {
                    stroke: KeyStroke {
                        key: expected,
                        modifiers,
                        physical_key
                    },
                    repeat: false
                })
            );
        }
        let keys = [
            KeyCode::GamepadSouth,
            KeyCode::GamepadEast,
            KeyCode::GamepadWest,
            KeyCode::GamepadNorth,
            KeyCode::GamepadL1,
            KeyCode::GamepadR1,
            KeyCode::GamepadL2,
            KeyCode::GamepadR2,
            KeyCode::GamepadSelect,
            KeyCode::GamepadStart,
            KeyCode::GamepadL3,
            KeyCode::GamepadR3,
        ];
        for (button, expected) in (0..12).zip(keys) {
            assert_eq!(gamepad_button_key(button), Some(expected));
        }
        assert_eq!(gamepad_button_key(12), None);
    }

    #[test]
    fn windows_and_linux_altgr_forms_insert_characters_into_the_editor() {
        let mut tree = UiTree::new();
        let node = tree.spawn(
            NodeKind::Text("".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        );
        tree.set_text_input(node, Some(Default::default()));
        tree.set_focus(Some(node));
        let plain = Modifiers::default();
        let alt = Modifiers { alt: true, ..plain };
        let ctrl_alt = Modifiers { ctrl: true, ..alt };
        for (os, text, base, modifiers, physical) in [
            ("windows", "@", "q", plain, K::KeyQ),
            ("linux", "€", "e", alt, K::KeyE),
            ("windows", "{", "7", ctrl_alt, K::Digit7),
            (
                "windows",
                "}[]\\|~",
                "0",
                Modifiers {
                    shift: true,
                    ..ctrl_alt
                },
                K::Digit0,
            ),
            (
                "linux",
                "|",
                "0",
                Modifiers {
                    shift: true,
                    ..plain
                },
                K::Digit0,
            ),
        ] {
            let physical_key = native_physical_key(W::Code(physical));
            assert_eq!(physical_key, PhysicalKey::from_ascii(base.as_bytes()[0]));
            NativeKey {
                key: &Key::Character(text.into()),
                key_without_modifiers: Some(Key::Character(base.into())),
                physical_key,
                state: ElementState::Pressed,
                repeat: false,
                text: Some(text),
                modifiers,
                right_alt: true,
                is_synthetic: false,
            }
            .dispatch_on(os, |event| tree.dispatch(node, event, Default::default()));
        }
        assert_eq!(tree.text_edit(node).unwrap().draft(), "@€{}[]\\|~|");
    }

    #[test]
    fn windows_and_linux_alt_shortcuts_keep_their_modifiers_in_an_editor() {
        let alt = Modifiers {
            alt: true,
            ..Default::default()
        };
        let alt_shift = Modifiers { shift: true, ..alt };
        let ctrl_alt = Modifiers { ctrl: true, ..alt };
        let shortcuts = [
            (None, " ", alt, false),
            (None, " ", alt, true),
            (Some("1"), "!", alt_shift, false),
            (Some("/"), "?", alt_shift, false),
            (Some("1"), "!", alt_shift, true),
            (Some("/"), "?", alt_shift, true),
            (Some("ß"), "?", alt_shift, true),
            (Some("é"), "é", alt, false),
            (Some("é"), "£", alt, false),
            (Some("é"), "É", alt, true),
            (Some("3"), "3", ctrl_alt, false),
            (Some("8"), "[", ctrl_alt, false),
        ];
        for os in ["windows", "linux"] {
            let windows_alt_only = (os == "windows").then_some((Some("q"), "@", alt, true));
            for (base, text, modifiers, right_alt) in shortcuts.into_iter().chain(windows_alt_only)
            {
                let (key, unmodified, command) = match base {
                    Some(base) => (
                        Key::Character(text.into()),
                        Key::Character(base.into()),
                        KeyCode::Character(base.into()),
                    ),
                    None => (
                        Key::Named(NamedKey::Space),
                        Key::Named(NamedKey::Space),
                        KeyCode::Space,
                    ),
                };
                let mut tree = UiTree::new();
                let node = tree.spawn(
                    NodeKind::Text("typed".into()),
                    NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
                );
                tree.set_text_input(node, Some(Default::default()));
                tree.set_focus(Some(node));
                tree.keymap_mut().bind(KeyBinding {
                    args: None,
                    chord: KeyChord::single(KeyStroke::logical(command, modifiers)),
                    context: None,
                    action: ActionId(1),
                    layer: 0,
                    allow_in_text_input: true,
                    repeat: false,
                    route: Default::default(),
                });
                NativeKey {
                    key: &key,
                    key_without_modifiers: Some(unmodified),
                    physical_key: None,
                    state: ElementState::Pressed,
                    repeat: false,
                    text: Some(text),
                    modifiers,
                    right_alt,
                    is_synthetic: false,
                }
                .dispatch_on(os, |event| tree.dispatch(node, event, Default::default()));

                assert_eq!(
                    tree.text_edit(node).unwrap().draft(),
                    "typed",
                    "{os} {key:?}"
                );
                assert!(
                    matches!(
                        tree.drain_actions().collect::<Vec<_>>().as_slice(),
                        [UiAction::Trigger {
                            action: ActionId(1),
                            ..
                        }]
                    ),
                    "{os} {key:?} with {modifiers:?}"
                );
            }
        }
    }

    #[test]
    fn native_drag_cancel_requires_an_initial_escape_without_shortcut_modifiers() {
        let plain = Modifiers::default();
        let mut key = NativeKey {
            key: &Key::Named(NamedKey::Escape),
            key_without_modifiers: None,
            physical_key: native_physical_key(W::Code(K::Escape)),
            state: ElementState::Pressed,
            repeat: false,
            text: None,
            modifiers: plain,
            right_alt: false,
            is_synthetic: false,
        };
        assert!(key.cancels_drag());
        key.modifiers = Modifiers {
            shift: true,
            ..plain
        };
        assert!(key.cancels_drag());
        for modifiers in [
            Modifiers {
                ctrl: true,
                ..plain
            },
            Modifiers { alt: true, ..plain },
            Modifiers {
                meta: true,
                ..plain
            },
        ] {
            key.modifiers = modifiers;
            assert!(!key.cancels_drag(), "{modifiers:?}");
        }
        key.modifiers = plain;
        key.repeat = true;
        assert!(!key.cancels_drag());
        key.repeat = false;
        key.state = ElementState::Released;
        assert!(!key.cancels_drag());
        key.state = ElementState::Pressed;
        key.is_synthetic = true;
        assert!(!key.cancels_drag());
        key.is_synthetic = false;
        key.key = &Key::Named(NamedKey::Enter);
        assert!(!key.cancels_drag());
    }

    #[test]
    fn macos_option_dead_keys_reach_the_editor_without_committing_the_accent() {
        let mut tree = UiTree::new();
        let node = tree.spawn(
            NodeKind::Text("typed".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        );
        tree.set_text_input(node, Some(Default::default()));
        tree.set_focus(Some(node));
        let option = Modifiers {
            alt: true,
            ..Default::default()
        };
        for (base, accent) in [('e', '´'), ('u', '¨'), ('i', 'ˆ'), ('n', '˜'), ('`', '`')] {
            let mut accepted = false;
            let mut text = [0; 4];
            NativeKey {
                key: &Key::Dead(Some(accent)),
                key_without_modifiers: Some(Key::Character(base.to_string().into())),
                physical_key: PhysicalKey::from_ascii(base as u8),
                state: ElementState::Pressed,
                repeat: false,
                text: Some(accent.encode_utf8(&mut text)),
                modifiers: option,
                right_alt: false,
                is_synthetic: false,
            }
            .dispatch_on("macos", |event| {
                let key_down = if let InputEvent::KeyDown { stroke, .. } = &event {
                    assert_eq!(stroke.key, KeyCode::Dead(Some(base)));
                    assert_eq!(stroke.modifiers, option);
                    true
                } else {
                    false
                };
                let response = tree.dispatch(node, event, Default::default());
                if key_down {
                    accepted = response.accepts_text;
                }
                response
            });
            assert!(
                accepted,
                "the focused editor offered to accept text for {base}"
            );
            assert_eq!(tree.text_edit(node).unwrap().draft(), "typed", "{base}");
        }

        for (text, modifiers) in [("é", Modifiers::default()), ("å", option)] {
            NativeKey {
                key: &Key::Character(text.into()),
                key_without_modifiers: Some(Key::Character("a".into())),
                physical_key: PhysicalKey::from_ascii(b'a'),
                state: ElementState::Pressed,
                repeat: false,
                text: Some(text),
                modifiers,
                right_alt: false,
                is_synthetic: false,
            }
            .dispatch_on("macos", |event| {
                tree.dispatch(node, event, Default::default())
            });
        }
        assert_eq!(tree.text_edit(node).unwrap().draft(), "typedéå");
    }
}
