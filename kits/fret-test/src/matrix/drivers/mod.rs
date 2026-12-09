//! Device-aware control interactions through the public input entry points.

mod collection;
pub(super) mod form;
mod game;
mod menu;
mod overlay;
pub(super) mod range;
mod studio;

pub use collection::{CarouselDriver, CollectionDriver, TabsDriver};
pub use form::FormDriver;
pub(super) use game::RadialDriver;
pub use game::{InputCaptureDriver, MultiSeatDriver, SlotTransferDriver, TypewriterDriver};
pub use menu::MenuDriver;
pub use overlay::OverlayDriver;
pub use studio::{ScrubberDriver, TreeViewDriver};

use std::collections::HashSet;

use fret_a11y::accesskit::Action;
use fret_core::{
    ActiveInputDevice, InputEvent, KeyCode, KeyStroke, NavDirection, PointerButton, PointerId,
    SeatId, input::PointerPhase,
};

use super::{MatrixSession, Modality, StepError, harness::require};

pub(in crate::matrix) fn pointer(modality: Modality) -> Option<PointerId> {
    match modality {
        Modality::Mouse => Some(PointerId::Mouse),
        Modality::Touch => Some(PointerId::Touch(1)),
        _ => None,
    }
}

pub(in crate::matrix) fn press(
    session: &mut MatrixSession<'_>,
    endpoint: &str,
    pointer: PointerId,
) -> Result<[f32; 2], StepError> {
    let target = session.node(endpoint)?;
    let point = session
        .tester()
        .gesture_point_for_node(target, pointer, true)?;
    if pointer == PointerId::Mouse {
        session.dispatch(
            &format!("hover {endpoint}"),
            PointerPhase::Move([0.0; 2]).at(pointer, point),
        )?;
    }
    session.dispatch(
        &format!("press {endpoint}"),
        PointerPhase::Down(PointerButton::Primary).at(pointer, point),
    )?;
    Ok(point)
}

pub(in crate::matrix) fn release(
    session: &mut MatrixSession<'_>,
    endpoint: &str,
    pointer: PointerId,
    point: [f32; 2],
) -> Result<(), StepError> {
    session.dispatch(
        &format!("release {endpoint}"),
        PointerPhase::Up(PointerButton::Primary).at(pointer, point),
    )?;
    Ok(())
}

pub(in crate::matrix) fn key(
    session: &mut MatrixSession<'_>,
    key: KeyCode,
) -> Result<(), StepError> {
    session.step_and_audit(&format!("key {key:?}"), |ui| {
        let stroke = KeyStroke::logical(key, Default::default());
        ui.dispatch(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        ui.dispatch(InputEvent::KeyUp { stroke });
        Ok(())
    })
}

pub(in crate::matrix) fn navigate(
    session: &mut MatrixSession<'_>,
    seat: SeatId,
    direction: NavDirection,
) -> Result<(), StepError> {
    session.dispatch(
        &format!("navigate {seat:?} {direction:?}"),
        InputEvent::Navigate {
            direction,
            device: ActiveInputDevice::Gamepad,
            seat,
        },
    )?;
    Ok(())
}

pub(in crate::matrix) fn confirm(
    session: &mut MatrixSession<'_>,
    seat: SeatId,
) -> Result<(), StepError> {
    session.dispatch(
        &format!("confirm {seat:?}"),
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat,
        },
    )?;
    Ok(())
}

pub(in crate::matrix) fn focus(
    session: &mut MatrixSession<'_>,
    endpoint: &str,
) -> Result<(), StepError> {
    let target = session.node(endpoint)?;
    let modality = session.modality();
    let seat = modality.seat();
    let mut seen = HashSet::new();
    loop {
        let ui = session.tester();
        let current = ui.tree.focused_for_seat(seat);
        if current == Some(target) {
            return Ok(());
        }
        require(seen.insert(current), || {
            format!("{modality:?} focus could not reach {endpoint:?} ({target:?})")
        })?;
        match modality {
            Modality::Keyboard => key(session, KeyCode::Tab)?,
            Modality::AccessKit => session.accesskit_action(
                &format!("focus {endpoint}"),
                target,
                Action::Focus,
                None,
            )?,
            Modality::Gamepad(_) | Modality::MultiSeat { .. } => {
                let direction = current
                    .and_then(|node| {
                        Some((ui.tree.visual_bounds(node)?, ui.tree.visual_bounds(target)?))
                    })
                    .map_or(NavDirection::Down, |(from, to)| {
                        let x = to.x + to.width * 0.5 - from.x - from.width * 0.5;
                        let y = to.y + to.height * 0.5 - from.y - from.height * 0.5;
                        match (x.abs() >= y.abs(), x > 0.0, y > 0.0) {
                            (true, true, _) => NavDirection::Right,
                            (true, false, _) => NavDirection::Left,
                            (false, _, true) => NavDirection::Down,
                            (false, _, false) => NavDirection::Up,
                        }
                    });
                navigate(session, seat, direction)?;
            }
            _ => {
                return Err(StepError::contract(format!(
                    "{modality:?} has no independent focus gesture for {endpoint:?}"
                )));
            }
        }
    }
}

pub(in crate::matrix) fn activate(
    session: &mut MatrixSession<'_>,
    endpoint: &str,
) -> Result<(), StepError> {
    let modality = session.modality();
    if let Some(pointer) = pointer(modality) {
        let point = press(session, endpoint, pointer)?;
        return release(session, endpoint, pointer, point);
    }
    focus(session, endpoint)?;
    activate_focused(session, endpoint)
}

fn activate_focused(session: &mut MatrixSession<'_>, endpoint: &str) -> Result<(), StepError> {
    match session.modality() {
        Modality::Keyboard => key(session, KeyCode::Enter),
        Modality::AccessKit => session.accesskit_action(
            &format!("activate {endpoint}"),
            session.node(endpoint)?,
            Action::Click,
            None,
        ),
        modality => confirm(session, modality.seat()),
    }
}

// Menus use roving focus. Listboxes and selects can keep focus on their composite owner.
pub(in crate::matrix) fn choose_item(
    session: &mut MatrixSession<'_>,
    endpoint: &str,
) -> Result<(), StepError> {
    let modality = session.modality();
    if matches!(modality, Modality::Mouse | Modality::Touch) {
        return activate(session, endpoint);
    }
    let target = session.node(endpoint)?;
    if modality == Modality::AccessKit {
        return session.accesskit_action(
            &format!("select {endpoint}"),
            target,
            Action::Click,
            None,
        );
    }
    let mut seen = HashSet::new();
    let seat = modality.seat();
    // Some collections stop at the ends, and a reopened select can start on any option.
    for direction in [NavDirection::Down, NavDirection::Up] {
        seen.clear();
        loop {
            let tree = &session.tester().tree;
            let focus = tree.focused_for_seat(seat);
            let active = focus.and_then(|node| tree.semantic_node(node)?.active_descendant);
            if [focus, active].contains(&Some(target)) {
                return activate_focused(session, endpoint);
            }
            if !seen.insert((focus, active)) {
                break;
            }
            if modality == Modality::Keyboard {
                key(session, KeyCode::Arrow(direction))?;
            } else {
                navigate(session, seat, direction)?;
            }
        }
    }
    Err(StepError::contract(format!(
        "{modality:?} navigation could not reach {endpoint:?} ({target:?})"
    )))
}
