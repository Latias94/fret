use serde::{Deserialize, Serialize};

use super::{KeyCode, KeyStroke, Modifiers};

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
    /// Command on Apple desktops, Control on Windows and Linux.
    pub const PRIMARY: Self = Self {
        shift: false,
        ctrl: !cfg!(target_os = "macos"),
        alt: false,
        meta: cfg!(target_os = "macos"),
    };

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

    /// Matches a conventional primary command, with a physical fallback for non-Latin layouts.
    pub fn primary_letter(&self, letter: u8) -> bool {
        if !self.modifiers.primary() || self.modifiers.shift {
            return false;
        }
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
