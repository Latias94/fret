use std::collections::BTreeMap;

use smallvec::SmallVec;

use crate::{ActiveInputDevice, NavDirection, NodeId, SeatId, UiTree};

use super::InputResponse;

/// Normalized stick axes (positive Y points down) and analog triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum GamepadAxis {
    LeftStickX,
    LeftStickY,
    RightStickX,
    RightStickY,
    L2,
    R2,
}

impl GamepadAxis {
    /// Clamps stick values to `[-1, 1]` and triggers to `[0, 1]`.
    pub fn sanitize(self, value: f32) -> f32 {
        let minimum = if matches!(self, Self::L2 | Self::R2) {
            0.0
        } else {
            -1.0
        };
        if value.is_finite() {
            value.clamp(minimum, 1.0)
        } else {
            0.0
        }
    }

    fn navigates(self) -> bool {
        matches!(self, Self::LeftStickX | Self::LeftStickY)
    }
}

#[derive(Debug, Default)]
pub(super) struct Gamepads(BTreeMap<SeatId, AxisState>);

#[derive(Debug, Default)]
struct AxisState {
    surface: NodeId,
    values: [f32; 6],
    direction: Option<NavDirection>,
    pending: bool,
}

fn stick_direction(stick: [f32; 2], previous: Option<NavDirection>) -> Option<NavDirection> {
    use NavDirection::*;
    const OCTANTS: [NavDirection; 8] =
        [Right, DownRight, Down, DownLeft, Left, UpLeft, Up, UpRight];
    let [horizontal, vertical] = stick;
    let length = horizontal.hypot(vertical);
    if length < 0.35 {
        return None;
    }
    if length < 0.55 {
        return previous;
    }
    let angle = vertical.atan2(horizontal) / std::f32::consts::FRAC_PI_4;
    if let Some(index) = OCTANTS
        .iter()
        .position(|&direction| Some(direction) == previous)
    {
        let distance = (angle - index as f32).abs().rem_euclid(8.0);
        if distance.min(8.0 - distance) < 0.67 {
            return previous;
        }
    }
    Some(OCTANTS[(angle.round() as i32).rem_euclid(8) as usize])
}

impl UiTree {
    /// Returns the last sanitized value of an axis for this seat, or zero at rest.
    pub fn gamepad_axis(&self, seat: SeatId, axis: GamepadAxis) -> f32 {
        self.input
            .gamepads
            .0
            .get(&seat)
            .map_or(0.0, |state| state.values[axis as usize])
    }

    pub(super) fn route_gamepad_axis(
        &mut self,
        root: NodeId,
        seat: SeatId,
        axis: GamepadAxis,
        value: f32,
    ) -> InputResponse {
        if !self.is_available(root) || !self.window_has_focus(root) {
            return InputResponse::default();
        }
        let policy = self.focused_input_route_policy(root, seat);
        if !policy.allows_ui() {
            if let Some(state) = self
                .input
                .gamepads
                .0
                .get_mut(&seat)
                .filter(|state| state.surface == root)
            {
                *state = AxisState {
                    surface: root,
                    ..Default::default()
                };
            }
            return InputResponse::default();
        }
        let response = InputResponse::default().with_route_policy(policy);
        let value = axis.sanitize(value);
        if value == 0.0 && !self.input.gamepads.0.contains_key(&seat) {
            return response;
        }
        let state = self.input.gamepads.0.entry(seat).or_default();
        if state.surface != root {
            *state = AxisState {
                surface: root,
                ..Default::default()
            };
        }
        if state.values[axis as usize] != value {
            state.values[axis as usize] = value;
            state.pending |= axis.navigates();
        }
        response
    }

    pub(crate) fn has_gamepad_work(&self) -> bool {
        self.input.gamepads.0.values().any(|state| state.pending)
    }

    pub(super) fn has_gamepad_work_on(&self, root: NodeId) -> bool {
        self.input
            .gamepads
            .0
            .values()
            .any(|state| state.surface == root && state.pending)
    }

    pub(super) fn has_gamepad_axis_state(&self) -> bool {
        !self.input.gamepads.0.is_empty()
    }

    pub(crate) fn tick_gamepad_navigation(&mut self) -> bool {
        self.retire_engine_only_gamepad_axes();
        let directions: SmallVec<[_; 2]> = self
            .input
            .gamepads
            .0
            .iter_mut()
            .filter_map(|(&seat, state)| {
                if !std::mem::take(&mut state.pending) {
                    return None;
                }
                let stick = [state.values[0], state.values[1]];
                let next = stick_direction(stick, state.direction);
                let previous = std::mem::replace(&mut state.direction, next);
                let next = next?;
                (previous != Some(next)).then_some((state.surface, seat, next))
            })
            .collect();
        let mut changed = false;
        for (root, seat, direction) in directions {
            if self.is_available(root)
                && self.window_has_focus(root)
                && self.focused_input_route_policy(root, seat).allows_ui()
            {
                changed |= self.with_input_origin(root, seat, |tree| {
                    let switched =
                        tree.active_input_device_for_seat(seat) != ActiveInputDevice::Gamepad;
                    tree.switch_device(seat, ActiveInputDevice::Gamepad);
                    let editing = seat == SeatId::PRIMARY
                        && tree.focused().is_some_and(|id| tree.is_text_editing(id));
                    tree.navigate_input(root, seat, direction, editing) || switched
                });
            }
        }
        changed
    }

    pub(crate) fn retire_engine_only_gamepad_axes(&mut self) {
        let mut gamepads = std::mem::take(&mut self.input.gamepads);
        for (&seat, state) in &mut gamepads.0 {
            if (state.pending || state.values != [0.0; 6] || state.direction.is_some())
                && !self
                    .focused_input_route_policy(state.surface, seat)
                    .allows_ui()
            {
                *state = AxisState {
                    surface: state.surface,
                    ..Default::default()
                };
            }
        }
        self.input.gamepads = gamepads;
    }

    pub(crate) fn clear_gamepad_axes(&mut self, root: NodeId) {
        self.input
            .gamepads
            .0
            .retain(|_, state| state.surface != root);
    }

    pub(crate) fn forget_gamepad_axes(&mut self, seat: SeatId) {
        self.input.gamepads.0.remove(&seat);
    }
}
