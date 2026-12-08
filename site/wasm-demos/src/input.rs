use fret_core::{
    InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, PhysicalKey, PointerButton, PointerId,
};

pub(crate) fn pointer_id(kind: &str, id: u32) -> PointerId {
    match kind {
        "touch" => PointerId::Touch(id.into()),
        "pen" => PointerId::Pen(id.into()),
        _ => PointerId::Mouse,
    }
}

pub(crate) fn pointer_button(button: i16) -> PointerButton {
    match button {
        0 => PointerButton::Primary,
        1 => PointerButton::Middle,
        2 => PointerButton::Secondary,
        _ => PointerButton::Other(button.max(0) as u16),
    }
}

pub(crate) fn modifiers(bits: u8) -> Modifiers {
    Modifiers {
        shift: bits & 1 != 0,
        ctrl: bits & 2 != 0,
        alt: bits & 4 != 0,
        meta: bits & 8 != 0,
        caps_lock: bits & 16 != 0,
        num_lock: bits & 32 != 0,
    }
}

pub(crate) fn keyboard(key: &str, code: &str, bits: u8, down: bool, repeat: bool) -> InputEvent {
    use KeyCode::*;
    let key = match key {
        "ArrowUp" => Arrow(NavDirection::Up),
        "ArrowDown" => Arrow(NavDirection::Down),
        "ArrowLeft" => Arrow(NavDirection::Left),
        "ArrowRight" => Arrow(NavDirection::Right),
        "Enter" if code == "NumpadEnter" => NumpadEnter,
        "Enter" => Enter,
        "Escape" => Escape,
        "Tab" => Tab,
        " " => Space,
        "Backspace" => Backspace,
        "Delete" => Delete,
        "Home" => Home,
        "End" => End,
        "PageUp" => PageUp,
        "PageDown" => PageDown,
        "ContextMenu" => ContextMenu,
        "Alt" | "AltGraph" | "Control" | "Meta" | "Shift" | "CapsLock" | "NumLock" => Modifier,
        "Dead" => Dead(None),
        _ if key.chars().count() == 1 => Character(key.into()),
        _ => key
            .strip_prefix('F')
            .and_then(|n| n.parse().ok())
            .filter(|n| (1..=24).contains(n))
            .map_or(Unidentified, Function),
    };
    let physical_key = match code.as_bytes() {
        [b'K', b'e', b'y', ch @ b'A'..=b'Z'] | [b'D', b'i', b'g', b'i', b't', ch @ b'0'..=b'9'] => {
            PhysicalKey::from_ascii(*ch)
        }
        _ => None,
    };
    let stroke = KeyStroke {
        key,
        physical_key,
        modifiers: modifiers(bits),
    };
    if down {
        InputEvent::KeyDown { stroke, repeat }
    } else {
        InputEvent::KeyUp { stroke }
    }
}
