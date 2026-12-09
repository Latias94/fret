use std::{collections::BTreeMap, time::Duration};

use smallvec::SmallVec;

use crate::{
    ActiveInputDevice, NavDirection, NodeId, SeatId, UiTree,
    behaviors::wake::{InputClock, OneShotDeadline},
};

use super::{InputEvent, InputResponse};

/// Normalized stick axes (positive Y points down) and analog triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum GamepadAxis {
    /// Left stick horizontal component. Positive values point right.
    LeftStickX,
    /// Left stick vertical component. Positive values point down.
    LeftStickY,
    /// Right stick horizontal component. Positive values point right.
    RightStickX,
    /// Right stick vertical component. Positive values point down.
    RightStickY,
    /// Left analog trigger in `[0, 1]`.
    L2,
    /// Right analog trigger in `[0, 1]`.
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

/// Radial stick response and hysteresis thresholds, expressed in `[0, 1]`.
/// Engage and release are measured after rescaling the deadzone-to-livezone range.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AxisSettings {
    /// Radial input magnitude at or below which the stick responds as zero.
    pub deadzone: f32,
    /// Radial input magnitude at or above which the response saturates at one.
    pub livezone: f32,
    /// Rescaled magnitude at which directional navigation engages.
    pub engage_threshold: f32,
    /// Rescaled magnitude below which directional navigation disengages.
    pub release_threshold: f32,
}

impl Default for AxisSettings {
    fn default() -> Self {
        Self {
            deadzone: 0.15,
            livezone: 0.95,
            engage_threshold: 0.5,
            release_threshold: 0.25,
        }
    }
}

impl AxisSettings {
    fn is_valid(self) -> bool {
        0.0 <= self.deadzone
            && self.deadzone < self.livezone
            && self.livezone <= 1.0
            && 0.0 <= self.release_threshold
            && self.release_threshold < self.engage_threshold
            && self.engage_threshold <= 1.0
    }

    fn magnitude(self, stick: [f32; 2]) -> f32 {
        ((stick[0].hypot(stick[1]) - self.deadzone) / (self.livezone - self.deadzone))
            .clamp(0.0, 1.0)
    }
}

/// Repeat timing for an active stick or digital navigation hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GamepadRepeatSettings {
    /// Time from the first navigation step to the start of repeat.
    pub initial_delay: Duration,
    /// Repeat cadence before analog acceleration.
    pub repeat_interval: Duration,
    /// Fastest repeat cadence permitted at full analog deflection.
    pub min_interval: Duration,
}

impl Default for GamepadRepeatSettings {
    fn default() -> Self {
        Self {
            initial_delay: Duration::from_millis(350),
            repeat_interval: Duration::from_millis(120),
            min_interval: Duration::from_millis(55),
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Gamepads {
    states: BTreeMap<SeatId, AxisState>,
    axes: BTreeMap<SeatId, AxisSettings>,
    repeat: BTreeMap<SeatId, GamepadRepeatSettings>,
    routed_before_motion: bool,
}

#[derive(Debug, Default)]
struct AxisState {
    surface: NodeId,
    values: [f32; 6],
    stick: Option<NavDirection>,
    stick_pending: bool,
    digital: Option<NavDirection>,
    digital_pending: bool,
    hold: Option<DirectionHold>,
    high_deflection: bool,
    snap_back: Option<(NavDirection, NavigationDeadline)>,
}

#[derive(Debug)]
struct DirectionHold {
    direction: NavDirection,
    deadline: NavigationDeadline,
    interval: Duration,
}

#[derive(Debug, Clone, Copy)]
struct NavigationDeadline {
    deadline: OneShotDeadline,
    elapsed_only: bool,
}

#[derive(Clone, Copy)]
struct NavigationClock {
    sample: InputClock,
    frame_delta: Duration,
    has_host_time: bool,
}

impl NavigationClock {
    fn after(self, delay: Duration) -> NavigationDeadline {
        let delay = if self.has_host_time {
            delay
        } else {
            delay.saturating_add(self.frame_delta)
        };
        NavigationDeadline {
            deadline: OneShotDeadline::after(self.sample, delay),
            elapsed_only: !self.has_host_time,
        }
    }

    fn is_due(self, deadline: NavigationDeadline) -> bool {
        let remaining = deadline.deadline.remaining(self.sample);
        remaining == 0
            || deadline.elapsed_only && u128::from(remaining) <= self.frame_delta.as_nanos()
    }
}

const SNAP_BACK_WINDOW: Duration = Duration::from_millis(80);
const SNAP_BACK_DEFLECTION: f32 = 0.85;
const OCTANTS: [NavDirection; 8] = {
    use NavDirection::*;
    [Right, DownRight, Down, DownLeft, Left, UpLeft, Up, UpRight]
};

impl AxisState {
    fn pending(&self) -> bool {
        self.stick_pending || self.digital_pending
    }

    fn reset(&mut self) {
        *self = Self {
            surface: self.surface,
            ..Default::default()
        };
    }

    fn update_stick(&mut self, settings: AxisSettings, clock: NavigationClock) {
        let [x, y] = [self.values[0], self.values[1]];
        let magnitude = settings.magnitude([x, y]);
        if magnitude <= settings.release_threshold {
            if let Some(previous) = self.stick.take()
                && std::mem::take(&mut self.high_deflection)
                && let Some(index) = OCTANTS.iter().position(|&direction| direction == previous)
            {
                let opposite = OCTANTS[(index + 4) % OCTANTS.len()];
                self.snap_back = Some((opposite, clock.after(SNAP_BACK_WINDOW)));
            }
            return;
        }
        if magnitude < settings.engage_threshold {
            return;
        }
        let angle = y.atan2(x) / std::f32::consts::FRAC_PI_4;
        if let Some(index) = OCTANTS
            .iter()
            .position(|&direction| Some(direction) == self.stick)
        {
            let distance = (angle - index as f32).abs().rem_euclid(8.0);
            if distance.min(8.0 - distance) < 0.67 {
                self.high_deflection |= x.hypot(y) >= SNAP_BACK_DEFLECTION;
                return;
            }
        }
        let next = OCTANTS[(angle.round() as i32).rem_euclid(8) as usize];
        if let Some((opposite, deadline)) = self.snap_back {
            if opposite == next && !clock.is_due(deadline) {
                return;
            }
            self.snap_back = None;
        }
        self.stick = Some(next);
        self.high_deflection = x.hypot(y) >= SNAP_BACK_DEFLECTION;
    }

    fn tick(
        &mut self,
        settings: AxisSettings,
        repeat: GamepadRepeatSettings,
        clock: NavigationClock,
    ) -> Option<NavDirection> {
        if std::mem::take(&mut self.stick_pending) {
            self.update_stick(settings, clock);
        }
        self.digital_pending = false;
        let Some(direction) = self.digital.or(self.stick) else {
            self.hold = None;
            return None;
        };
        if let Some(hold) = &mut self.hold
            && hold.direction == direction
        {
            if !clock.is_due(hold.deadline) {
                return None;
            }
            // Deliver at most one step after a delayed frame. Accelerate from that sample.
            hold.deadline = clock.after(hold.interval);
            hold.interval = hold.interval.mul_f64(0.8).max(repeat.min_interval);
        } else {
            self.hold = Some(DirectionHold {
                direction,
                deadline: clock.after(repeat.initial_delay),
                interval: repeat.repeat_interval,
            });
        }
        Some(direction)
    }
}

impl UiTree {
    /// Configures normalized left-stick navigation for this seat. Returns false for invalid ranges.
    pub fn set_gamepad_axis_settings(&mut self, seat: SeatId, settings: AxisSettings) -> bool {
        if !settings.is_valid() {
            return false;
        }
        self.input.gamepads.axes.insert(seat, settings);
        self.cancel_gamepad_hold(seat);
        true
    }

    /// Returns the seat's axis tuning, or the default tuning for an unconfigured seat.
    pub fn gamepad_axis_settings(&self, seat: SeatId) -> AxisSettings {
        self.input
            .gamepads
            .axes
            .get(&seat)
            .copied()
            .unwrap_or_default()
    }

    /// Configures repeat timing. Both repeat intervals must be positive and ordered.
    pub fn set_gamepad_repeat_settings(
        &mut self,
        seat: SeatId,
        settings: GamepadRepeatSettings,
    ) -> bool {
        if settings.min_interval.is_zero() || settings.repeat_interval < settings.min_interval {
            return false;
        }
        self.input.gamepads.repeat.insert(seat, settings);
        self.cancel_gamepad_hold(seat);
        true
    }

    /// Returns the last sanitized value of an axis for this seat, or zero at rest.
    pub fn gamepad_axis(&self, seat: SeatId, axis: GamepadAxis) -> f32 {
        self.input
            .gamepads
            .states
            .get(&seat)
            .map_or(0.0, |state| state.values[axis as usize])
    }

    fn gamepad_sample_policy(
        &mut self,
        root: NodeId,
        seat: SeatId,
    ) -> Option<crate::InputRoutePolicy> {
        let policy = self.focused_input_route_policy(root, seat);
        if self.is_available(root) && self.window_has_focus(root) && policy.allows_ui() {
            return Some(policy);
        }
        if let Some(state) = self
            .input
            .gamepads
            .states
            .get_mut(&seat)
            .filter(|state| state.surface == root)
        {
            state.reset();
        }
        None
    }

    fn gamepad_state_on(&mut self, root: NodeId, seat: SeatId) -> &mut AxisState {
        let state = self.input.gamepads.states.entry(seat).or_default();
        if state.surface != root {
            state.surface = root;
            state.reset();
        }
        state
    }

    pub(super) fn route_gamepad_axis(
        &mut self,
        root: NodeId,
        seat: SeatId,
        axis: GamepadAxis,
        value: f32,
    ) -> InputResponse {
        let Some(policy) = self.gamepad_sample_policy(root, seat) else {
            return InputResponse::default();
        };
        let value = axis.sanitize(value);
        // A fresh identical sample can be intentional after snap-back suppression.
        if value != 0.0 || self.input.gamepads.states.contains_key(&seat) {
            let state = self.gamepad_state_on(root, seat);
            state.stick_pending |= axis.navigates()
                && (state.values[axis as usize] != value || state.snap_back.is_some());
            state.values[axis as usize] = value;
        }
        InputResponse::default().with_route_policy(policy)
    }

    pub(super) fn route_gamepad_hold(
        &mut self,
        root: NodeId,
        seat: SeatId,
        direction: Option<NavDirection>,
    ) -> InputResponse {
        let Some(policy) = self.gamepad_sample_policy(root, seat) else {
            return InputResponse::default();
        };
        if direction.is_some()
            || self
                .input
                .gamepads
                .states
                .get(&seat)
                .is_some_and(|state| state.surface == root)
        {
            let state = self.gamepad_state_on(root, seat);
            if state.digital != direction {
                state.digital = direction;
                state.hold = None;
                state.digital_pending = direction.is_some() || state.stick.is_some();
            }
        }
        InputResponse::default().with_route_policy(policy)
    }

    pub(crate) fn has_gamepad_work(&self) -> bool {
        self.input.gamepads.states.values().any(AxisState::pending)
    }

    pub(super) fn has_gamepad_work_on(&self, root: NodeId) -> bool {
        self.input
            .gamepads
            .states
            .values()
            .any(|state| state.surface == root && state.pending())
    }

    pub(super) fn has_gamepad_axis_state(&self) -> bool {
        !self.input.gamepads.states.is_empty()
    }

    pub(crate) fn gamepad_repeat_wake(&self, root: NodeId, now: u64) -> Option<u64> {
        let clock = self.input_clock();
        self.input
            .gamepads
            .states
            .iter()
            .filter_map(|(&seat, state)| {
                let hold = state.hold.as_ref()?;
                (state.surface == root
                    && !state.pending()
                    && self.window_has_focus(root)
                    && self.focused_input_route_policy(root, seat).allows_ui())
                .then(|| hold.deadline.deadline.deadline_ns(clock, now))
            })
            .min()
    }

    /// Routes gamepad navigation through the frame's controller dispatcher before publication.
    /// Pass the real delta for the following motion tick, which skips its usual Core dispatch.
    pub fn route_gamepad_navigation_before_motion(
        &mut self,
        frame_delta: Duration,
        dispatch: impl FnMut(&mut Self, NodeId, InputEvent) -> InputResponse,
    ) {
        self.input.gamepads.routed_before_motion = true;
        let _ = self.dispatch_gamepad_navigation(frame_delta, dispatch);
    }

    pub(crate) fn tick_gamepad_navigation(&mut self) -> bool {
        if std::mem::take(&mut self.input.gamepads.routed_before_motion) {
            return false;
        }
        self.dispatch_gamepad_navigation(Duration::ZERO, |tree, root, event| {
            tree.dispatch(root, event, Default::default())
        })
    }

    fn dispatch_gamepad_navigation(
        &mut self,
        frame_delta: Duration,
        mut dispatch: impl FnMut(&mut Self, NodeId, InputEvent) -> InputResponse,
    ) -> bool {
        self.retire_engine_only_gamepad_axes();
        let clock = NavigationClock {
            sample: self.input_clock(),
            frame_delta,
            has_host_time: self.frame_monotonic_ns.is_some(),
        };
        let Gamepads {
            states,
            axes,
            repeat,
            ..
        } = &mut self.input.gamepads;
        let directions: SmallVec<[_; 2]> = states
            .iter_mut()
            .filter_map(|(&seat, state)| {
                let direction = state.tick(
                    axes.get(&seat).copied().unwrap_or_default(),
                    repeat.get(&seat).copied().unwrap_or_default(),
                    clock,
                )?;
                Some((state.surface, seat, direction))
            })
            .collect();
        let mut changed = false;
        for (root, seat, direction) in directions {
            if self.is_available(root)
                && self.window_has_focus(root)
                && self.focused_input_route_policy(root, seat).allows_ui()
            {
                let switched =
                    self.active_input_device_for_seat(seat) != ActiveInputDevice::Gamepad;
                let response = dispatch(
                    self,
                    root,
                    InputEvent::Navigate {
                        direction,
                        device: ActiveInputDevice::Gamepad,
                        seat,
                    },
                );
                changed |= response.consumed || switched;
            }
        }
        changed
    }

    pub(crate) fn retire_engine_only_gamepad_axes(&mut self) {
        let mut states = std::mem::take(&mut self.input.gamepads.states);
        for (&seat, state) in &mut states {
            if (state.pending() || state.values != [0.0; 6] || state.hold.is_some())
                && !self
                    .focused_input_route_policy(state.surface, seat)
                    .allows_ui()
            {
                state.reset();
            }
        }
        self.input.gamepads.states = states;
    }

    pub(super) fn cancel_gamepad_hold(&mut self, seat: SeatId) {
        if let Some(state) = self.input.gamepads.states.get_mut(&seat) {
            state.reset();
        }
    }

    pub(crate) fn clear_gamepad_axes(&mut self, root: NodeId) {
        self.input
            .gamepads
            .states
            .retain(|_, state| state.surface != root);
    }

    pub(crate) fn forget_gamepad_axes(&mut self, seat: SeatId) {
        self.input.gamepads.states.remove(&seat);
    }
}
