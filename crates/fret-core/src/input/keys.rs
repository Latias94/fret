use serde::{Deserialize, Serialize};

use super::{KeyCode, KeyStroke, Modifiers};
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
        if self.input.keyboard_platform != platform {
            self.input.keyboard_platform = platform;
            self.reset_key_chord();
        }
    }

    pub fn shortcut_platform(&self) -> ShortcutPlatform {
        self.input.keyboard_platform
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
        if self.modifiers != event.modifiers {
            return false;
        }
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
