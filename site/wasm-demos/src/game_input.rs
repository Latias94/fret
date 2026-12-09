use fret_core::{InputEvent, input::PointerPhase};

#[path = "input.rs"]
mod input;

pub(crate) use input::keyboard;

pub(crate) fn pointer(
    phase: &str,
    kind: &str,
    id: u32,
    button: i16,
    xy: &[f32],
    delta: &[f32],
) -> Option<InputEvent> {
    let id = input::pointer_id(kind, id);
    let button = input::pointer_button(button);
    Some(match (phase, xy, delta) {
        ("pointercancel", _, _) => InputEvent::PointerCancel { id },
        ("pointerleave", _, _) => InputEvent::PointerLeave { id },
        ("pointerdown", &[x, y], _) => PointerPhase::Down(button).at(id, [x, y]),
        ("pointerup", &[x, y], _) => PointerPhase::Up(button).at(id, [x, y]),
        ("pointermove", &[x, y], &[dx, dy]) => PointerPhase::Move([dx, dy]).at(id, [x, y]),
        _ => return None,
    })
}
