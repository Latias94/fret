use std::fmt::Write;

use serde::{Deserialize, Serialize};

use super::{KeyCode, KeyStroke, Modifiers, NavDirection, ShortcutStroke};
use crate::UiTree;

/// The keyboard conventions supplied by the host for this UI tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutPlatform {
    MacOs,
    Control,
}

impl ShortcutPlatform {
    /// Resolves a desktop operating system name such as `std::env::consts::OS`.
    pub const fn from_os(os: &str) -> Self {
        match os.as_bytes() {
            b"macos" => Self::MacOs,
            _ => Self::Control,
        }
    }

    pub const fn primary_modifiers(self) -> Modifiers {
        Modifiers {
            shift: false,
            ctrl: matches!(self, Self::Control),
            alt: false,
            meta: matches!(self, Self::MacOs),
        }
    }

    pub fn is_primary(self, modifiers: Modifiers) -> bool {
        Modifiers {
            shift: false,
            ..modifiers
        } == self.primary_modifiers()
    }
}

impl Default for ShortcutPlatform {
    fn default() -> Self {
        Self::from_os(std::env::consts::OS)
    }
}

impl UiTree {
    /// Configures the primary modifier and text editing commands for the presenting host.
    pub fn set_shortcut_platform(&mut self, platform: ShortcutPlatform) {
        let changed = self.shortcut_platform() != platform;
        self.input.keyboard_platform = Some(platform);
        if changed {
            self.reset_key_chord();
        }
    }

    /// Initializes keyboard conventions for a host that has no explicit override.
    pub fn set_default_shortcut_platform(&mut self, platform: ShortcutPlatform) {
        if self.input.keyboard_platform.is_none() {
            self.set_shortcut_platform(platform);
        }
    }

    pub fn shortcut_platform(&self) -> ShortcutPlatform {
        self.input.keyboard_platform.unwrap_or_default()
    }
}

/// Physical key position identified by a USB HID keyboard usage (page 0x07).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PhysicalKey(pub u16);

impl PhysicalKey {
    pub const fn from_ascii(key: u8) -> Option<Self> {
        let usage = match key.to_ascii_lowercase() {
            b'a'..=b'z' => 0x04 + (key.to_ascii_lowercase() - b'a') as u16,
            b'1'..=b'9' => 0x1e + (key - b'1') as u16,
            b'0' => 0x27,
            b' ' => 0x2c,
            b'-' => 0x2d,
            b'=' => 0x2e,
            b'[' => 0x2f,
            b']' => 0x30,
            b'\\' => 0x31,
            b';' => 0x33,
            b'\'' => 0x34,
            b'`' => 0x35,
            b',' => 0x36,
            b'.' => 0x37,
            b'/' => 0x38,
            _ => return None,
        };
        Some(Self(usage))
    }
}

impl Modifiers {
    /// Primary modifier on the build target. Use `UiTree::shortcut_platform` for a host override.
    pub const PRIMARY: Self = ShortcutPlatform::from_os(std::env::consts::OS).primary_modifiers();

    pub fn shortcut(self) -> bool {
        self.ctrl || self.alt || self.meta
    }

    pub fn primary(self) -> bool {
        Self {
            shift: false,
            ..self
        } == Self::PRIMARY
    }
}

impl KeyStroke {
    pub fn logical(key: KeyCode, modifiers: Modifiers) -> Self {
        Self {
            key,
            modifiers,
            physical_key: None,
        }
    }

    pub fn physical(key: PhysicalKey, modifiers: Modifiers) -> Self {
        Self {
            key: KeyCode::Unidentified,
            modifiers,
            physical_key: Some(key),
        }
    }

    /// Matches an unshifted primary command using the presenting host's keyboard conventions.
    pub fn primary_letter_for(&self, platform: ShortcutPlatform, letter: u8) -> bool {
        platform.is_primary(self.modifiers) && !self.modifiers.shift && self.matches_letter(letter)
    }

    pub(crate) fn matches_letter(&self, letter: u8) -> bool {
        match &self.key {
            KeyCode::Character(text) if text.is_ascii() => {
                text.as_bytes().eq_ignore_ascii_case(&[letter])
            }
            KeyCode::Character(_) | KeyCode::Unidentified => {
                self.physical_key.is_some() && self.physical_key == PhysicalKey::from_ascii(letter)
            }
            _ => false,
        }
    }

    pub(super) fn opens_context_menu(&self) -> bool {
        !self.modifiers.shortcut()
            && matches!(
                (&self.key, self.modifiers.shift),
                (KeyCode::ContextMenu, false) | (KeyCode::Function(10), true)
            )
    }

    pub(super) fn matches(&self, event: &Self) -> bool {
        self.modifiers == event.modifiers && self.matches_key(event)
    }

    fn matches_key(&self, event: &Self) -> bool {
        if let Some(physical) = self.physical_key {
            return event.physical_key == Some(physical);
        }
        match (&self.key, &event.key) {
            (KeyCode::Character(a), KeyCode::Character(b)) => {
                a.eq_ignore_ascii_case(b) || folded(a.chars()).eq(folded(b.chars()))
            }
            (KeyCode::Character(text), KeyCode::Dead(Some(mark))) => {
                folded(text.chars()).eq(folded([*mark]))
            }
            (KeyCode::Dead(Some(a)), KeyCode::Dead(Some(b))) => folded([*a]).eq(folded([*b])),
            _ => self.key == event.key,
        }
    }
}

fn folded(chars: impl IntoIterator<Item = char>) -> impl Iterator<Item = char> {
    chars.into_iter().flat_map(char::to_lowercase)
}

impl ShortcutStroke {
    pub(super) fn resolved(&self, platform: ShortcutPlatform) -> KeyStroke {
        KeyStroke {
            modifiers: self.modifiers_for(platform),
            ..self.stroke.clone()
        }
    }

    pub(super) fn matches(&self, platform: ShortcutPlatform, event: &KeyStroke) -> bool {
        self.modifiers_for(platform) == event.modifiers && self.stroke.matches_key(event)
    }

    pub(super) fn modifiers_for(&self, platform: ShortcutPlatform) -> Modifiers {
        let mut modifiers = self.stroke.modifiers;
        let primary = platform.primary_modifiers();
        modifiers.ctrl |= self.primary && primary.ctrl;
        modifiers.meta |= self.primary && primary.meta;
        modifiers
    }
}

pub(super) fn shortcut_label(
    strokes: impl IntoIterator<Item = KeyStroke>,
    platform: ShortcutPlatform,
) -> String {
    let mut text = String::new();
    for stroke in strokes {
        if !text.is_empty() {
            text.push(' ');
        }
        let m = stroke.modifiers;
        for (active, mac, other) in [
            (m.ctrl, "⌃", "Ctrl+"),
            (m.alt, "⌥", "Alt+"),
            (m.shift, "⇧", "Shift+"),
            (m.meta, "⌘", "Meta+"),
        ] {
            if active {
                text.push_str(if platform == ShortcutPlatform::MacOs {
                    mac
                } else {
                    other
                });
            }
        }
        match &stroke.key {
            KeyCode::Character(key) => text.extend(key.chars().flat_map(char::to_uppercase)),
            KeyCode::Function(n) => {
                let _ = write!(text, "F{n}");
            }
            KeyCode::Dead(Some(key)) => text.push(*key),
            KeyCode::Unidentified if stroke.physical_key.is_some() => {
                let PhysicalKey(usage) = stroke.physical_key.unwrap_or(PhysicalKey(0));
                match usage {
                    0x04..=0x1d => text.push(char::from(b'A' + (usage - 0x04) as u8)),
                    0x1e..=0x26 => text.push(char::from(b'1' + (usage - 0x1e) as u8)),
                    0x27 => text.push('0'),
                    _ => {
                        let _ = write!(text, "HID {usage:#04x}");
                    }
                }
            }
            key => text.push_str(match key {
                KeyCode::Arrow(NavDirection::Up) => "↑",
                KeyCode::Arrow(NavDirection::Down) => "↓",
                KeyCode::Arrow(NavDirection::Left) => "←",
                KeyCode::Arrow(NavDirection::Right) => "→",
                KeyCode::Tab => "Tab",
                KeyCode::Enter => "Enter",
                KeyCode::Escape => "Esc",
                KeyCode::Space => "Space",
                KeyCode::Backspace => "Backspace",
                KeyCode::Delete => "Delete",
                KeyCode::Home => "Home",
                KeyCode::End => "End",
                KeyCode::PageUp => "PageUp",
                KeyCode::PageDown => "PageDown",
                KeyCode::ContextMenu => "Menu",
                KeyCode::Modifier => "Modifier",
                KeyCode::Dead(None) => "Dead key",
                _ => "Unknown key",
            }),
        }
    }
    text
}
