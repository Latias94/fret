//! Segmented civil-time editing and a bounded projection of available slots.

use std::{num::NonZeroU16, time::Duration};

use fret_base::WriteOutcome;
use fret_core::{
    EditSession, Modifiers, TransactionId,
    input::{KeyCode, NavDirection},
};
use smol_str::{SmolStr, format_smolstr};
use thiserror::Error;

use crate::{
    CalendarLocaleLabels, HourCycle, PickerEditKey, PickerUpdate, Time, TimeFormatSpec,
    edit::{PickerSession, key_digit},
    format::to_24_hour,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeSegment {
    Hour,
    Minute,
    Second,
    Meridiem,
}

impl TimeSegment {
    pub fn key(self) -> &'static str {
        match self {
            Self::Hour => "hour",
            Self::Minute => "minute",
            Self::Second => "second",
            Self::Meridiem => "meridiem",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Hour => "Hour",
            Self::Minute => "Minute",
            Self::Second => "Second",
            Self::Meridiem => "AM or PM",
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum TimeStepPolicy {
    Wrap,
    #[default]
    Clamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimePickerOptions {
    pub format: TimeFormatSpec,
    pub labels: CalendarLocaleLabels,
    /// Step size for the minute segment. Zero is treated as one.
    pub step_minutes: u16,
    /// Step size for the second segment. Zero is treated as one.
    pub step_seconds: u16,
    pub step_policy: TimeStepPolicy,
    pub min_time: Option<Time>,
    pub max_time: Option<Time>,
    /// Spacing of suggestions on a grid anchored at midnight.
    pub slot_interval_minutes: Option<NonZeroU16>,
}

impl Default for TimePickerOptions {
    fn default() -> Self {
        Self {
            format: TimeFormatSpec::default(),
            labels: CalendarLocaleLabels::default(),
            step_minutes: 1,
            step_seconds: 1,
            step_policy: TimeStepPolicy::Clamp,
            min_time: None,
            max_time: None,
            slot_interval_minutes: None,
        }
    }
}

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum TimePickerError {
    #[error("The minimum time must be at or before the maximum time.")]
    InvertedBounds,
}

/// Numeric domain and displayed text of one spinbutton.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentValue {
    pub segment: TimeSegment,
    pub value: i8,
    pub min: i8,
    pub max: i8,
    pub step: u16,
    pub text: SmolStr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeSlot {
    pub time: Time,
    pub label: SmolStr,
}

#[derive(Debug)]
pub struct TimePickerState {
    options: TimePickerOptions,
    active: TimeSegment,
    first_digit: Option<(u8, Time)>,
    edit: PickerSession<Time>,
}

impl TimePickerState {
    pub fn new(value: Time, mut options: TimePickerOptions) -> Result<Self, TimePickerError> {
        let min = options.min_time.unwrap_or(Time::MIN);
        let max = options.max_time.unwrap_or(Time::MAX);
        if min > max {
            return Err(TimePickerError::InvertedBounds);
        }
        options.step_minutes = options.step_minutes.max(1);
        options.step_seconds = options.step_seconds.max(1);
        Ok(Self {
            options,
            active: TimeSegment::Hour,
            first_digit: None,
            edit: PickerSession::new(value.clamp(min, max)),
        })
    }

    pub(crate) fn embed(&mut self) {
        self.edit.embed();
    }

    pub fn options(&self) -> &TimePickerOptions {
        &self.options
    }

    pub fn value(&self) -> Time {
        self.edit.accepted()
    }

    pub fn displayed(&self) -> Time {
        self.edit.displayed()
    }

    pub fn edit_session(&self) -> &EditSession<Time, Time> {
        self.edit.session()
    }

    pub fn active_segment(&self) -> TimeSegment {
        self.active
    }

    pub fn segments(&self) -> &'static [TimeSegment] {
        use TimeSegment::{Hour, Meridiem, Minute, Second};
        match (
            self.options.format.hour_cycle,
            self.options.format.show_seconds,
        ) {
            (HourCycle::Hour24, false) => &[Hour, Minute],
            (HourCycle::Hour24, true) => &[Hour, Minute, Second],
            (HourCycle::Hour12, false) => &[Hour, Minute, Meridiem],
            (HourCycle::Hour12, true) => &[Hour, Minute, Second, Meridiem],
        }
    }

    pub fn set_active_segment(&mut self, segment: TimeSegment) -> bool {
        if !self.segments().contains(&segment) {
            return false;
        }
        if self.active != segment {
            self.reset_digits();
            self.active = segment;
        }
        true
    }

    pub fn segment_value(&self, segment: TimeSegment) -> Option<SegmentValue> {
        if !self.segments().contains(&segment) {
            return None;
        }
        let time = self.displayed();
        let (min, max) = self.segment_limits(segment);
        let value = self.segment_number(time, segment);
        let step = match segment {
            TimeSegment::Hour | TimeSegment::Meridiem => 1,
            TimeSegment::Minute => self.options.step_minutes,
            TimeSegment::Second => self.options.step_seconds,
        };
        let text = if segment == TimeSegment::Meridiem {
            SmolStr::new(self.options.labels.meridiem(value == 1))
        } else {
            format_smolstr!("{value:02}")
        };
        Some(SegmentValue {
            segment,
            value,
            min,
            max,
            step,
            text,
        })
    }

    pub fn handle_key(
        &mut self,
        key: &KeyCode,
        modifiers: Modifiers,
        rtl: bool,
    ) -> PickerUpdate<Time> {
        use KeyCode::{Arrow, Character, End, Enter, Escape, Home, NumpadEnter};
        use NavDirection::{Down, Left, Right, Up};
        if modifiers.alt || modifiers.ctrl || modifiers.meta {
            return PickerUpdate::ignored();
        }
        match key {
            Arrow(Left | Right) => {
                self.move_segment(*key == Arrow(Right), rtl);
                PickerUpdate::handled()
            }
            Arrow(Up | Down) => self.step(*key == Arrow(Up)),
            Home | End => self.jump_to_segment_edge(*key == End),
            Enter | NumpadEnter => self.commit(),
            Escape => self.cancel(),
            Character(text) if text.eq_ignore_ascii_case("a") => {
                self.set_segment_value(TimeSegment::Meridiem, 0)
            }
            Character(text) if text.eq_ignore_ascii_case("p") => {
                self.set_segment_value(TimeSegment::Meridiem, 1)
            }
            _ => key_digit(key).map_or_else(PickerUpdate::ignored, |digit| self.input_digit(digit)),
        }
    }

    /// Drops the incomplete digit pair. A host can also call this after an injected idle timeout.
    pub fn reset_digits(&mut self) {
        self.first_digit = None;
    }

    pub fn input_digit(&mut self, digit: u8) -> PickerUpdate<Time> {
        if digit > 9 || self.active == TimeSegment::Meridiem {
            return PickerUpdate::ignored();
        }
        let (min, max) = self.segment_limits(self.active);
        let range = min..=max;
        let mut baseline = self.displayed();
        if let Some((first, original)) = self.first_digit.take() {
            baseline = original;
            let pair = (first * 10 + digit) as i8;
            if range.contains(&pair) {
                return self.apply_segment(baseline, self.active, pair, false);
            }
        }
        if digit * 10 <= max as u8 {
            self.first_digit = Some((digit, baseline));
        }
        if range.contains(&(digit as i8)) {
            self.apply_segment(baseline, self.active, digit as i8, false)
        } else {
            PickerUpdate::handled()
        }
    }

    /// Applies an absolute segment edit, including edits from assistive technology.
    pub fn set_segment_value(&mut self, segment: TimeSegment, value: i8) -> PickerUpdate<Time> {
        self.edit_segment_value(segment, value, false)
    }

    pub(crate) fn edit_segment_value(
        &mut self,
        segment: TimeSegment,
        value: i8,
        commit: bool,
    ) -> PickerUpdate<Time> {
        let (min, max) = self.segment_limits(segment);
        if !self.segments().contains(&segment) || !(min..=max).contains(&value) {
            return PickerUpdate::ignored();
        }
        self.reset_digits();
        self.apply_segment(self.displayed(), segment, value, commit)
    }

    /// Steps the active segment. Minute and second steps carry across clock fields.
    /// A bounded wrap goes to the opposite inclusive bound when the step crosses a limit.
    pub fn step(&mut self, forward: bool) -> PickerUpdate<Time> {
        self.step_segment(self.active, forward, false)
    }

    pub(crate) fn step_segment(
        &mut self,
        segment: TimeSegment,
        forward: bool,
        commit: bool,
    ) -> PickerUpdate<Time> {
        if !self.set_active_segment(segment) {
            return PickerUpdate::ignored();
        }
        self.reset_digits();
        let time = self.displayed();
        let seconds = match segment {
            TimeSegment::Hour => 3_600,
            TimeSegment::Minute => 60 * u64::from(self.options.step_minutes),
            TimeSegment::Second => u64::from(self.options.step_seconds),
            TimeSegment::Meridiem => {
                let pm = time.hour() >= 12;
                let next = if self.options.step_policy == TimeStepPolicy::Wrap {
                    !pm
                } else {
                    forward
                };
                return self.apply_segment(time, segment, i8::from(next), commit);
            }
        };
        let duration = Duration::from_secs(seconds);
        let wrap = self.options.step_policy == TimeStepPolicy::Wrap;
        if wrap && self.options.min_time.is_none() && self.options.max_time.is_none() {
            let next = if forward {
                time.wrapping_add(duration)
            } else {
                time.wrapping_sub(duration)
            };
            return self.stage(next, commit);
        }
        let (min, max) = self.bounds();
        let next = if forward {
            time.checked_add(duration)
        } else {
            time.checked_sub(duration)
        };
        let next = next
            .ok()
            .filter(|value| (min..=max).contains(value))
            .unwrap_or(if forward == wrap { min } else { max });
        self.stage(next, commit)
    }

    pub fn slots(&self) -> impl Iterator<Item = TimeSlot> + '_ {
        self.options
            .slot_interval_minutes
            .into_iter()
            .flat_map(|interval| {
                (0..1_440u16)
                    .step_by(usize::from(interval.get()))
                    .filter_map(|minute| {
                        let time =
                            Time::new((minute / 60) as i8, (minute % 60) as i8, 0, 0).ok()?;
                        self.slot_allowed(time).then(|| TimeSlot {
                            time,
                            label: self.options.format.format(time, &self.options.labels),
                        })
                    })
            })
    }

    pub fn select_slot(&mut self, time: Time) -> PickerUpdate<Time> {
        let minutes = u16::from(time.hour() as u8) * 60 + u16::from(time.minute() as u8);
        if self
            .options
            .slot_interval_minutes
            .is_none_or(|interval| !minutes.is_multiple_of(interval.get()))
            || time.second() != 0
            || time.subsec_nanosecond() != 0
            || !self.slot_allowed(time)
        {
            return PickerUpdate::ignored();
        }
        self.reset_digits();
        let mut update = PickerUpdate::handled();
        self.edit.begin(&mut update);
        self.edit.commit(time, &mut update);
        update
    }

    pub fn commit(&mut self) -> PickerUpdate<Time> {
        let mut update = PickerUpdate::handled();
        self.edit.commit(self.displayed(), &mut update);
        self.reset_digits();
        update
    }

    pub fn blur(&mut self) -> PickerUpdate<Time> {
        self.commit()
    }

    pub fn cancel(&mut self) -> PickerUpdate<Time> {
        let mut update = PickerUpdate::ignored();
        let editing = self.edit.cancel(&mut update);
        update.handled = editing || self.first_digit.is_some();
        self.reset_digits();
        update
    }

    /// Replaces the baseline and retires active edits and pending commits.
    pub fn sync_external(&mut self, time: Time) -> PickerUpdate<Time> {
        let mut update = PickerUpdate::handled();
        self.reset_digits();
        let (min, max) = self.bounds();
        self.edit.replace(time.clamp(min, max), &mut update);
        update
    }

    /// Observes a revision of the current binding while preserving newer local edits.
    pub(crate) fn observe_external(&mut self, time: Time, revision: u64) -> bool {
        let (min, max) = self.bounds();
        self.edit.observe(time.clamp(min, max), revision)
    }

    pub(crate) fn bind_edits(&mut self, binding: TransactionId) -> PickerUpdate<Time> {
        let mut update = PickerUpdate::handled();
        if self.edit.bind(binding, &mut update) {
            self.reset_digits();
        }
        update
    }

    pub(crate) fn edit_binding(&self) -> Option<TransactionId> {
        self.edit.binding()
    }

    pub(crate) fn settle_edit(
        &mut self,
        key: PickerEditKey,
        mut outcome: WriteOutcome<Time>,
    ) -> bool {
        let (min, max) = self.bounds();
        match &mut outcome {
            WriteOutcome::Accepted { canonical, .. }
            | WriteOutcome::Conflict {
                current: canonical, ..
            } => {
                *canonical = (*canonical).clamp(min, max);
            }
            WriteOutcome::Rejected(_) => {}
        }
        self.edit.settle(key, outcome)
    }

    fn segment_limits(&self, segment: TimeSegment) -> (i8, i8) {
        match segment {
            TimeSegment::Hour if self.options.format.hour_cycle == HourCycle::Hour12 => (1, 12),
            TimeSegment::Hour => (0, 23),
            TimeSegment::Minute | TimeSegment::Second => (0, 59),
            TimeSegment::Meridiem => (0, 1),
        }
    }

    fn segment_number(&self, time: Time, segment: TimeSegment) -> i8 {
        match segment {
            TimeSegment::Hour => self.options.format.display_hour(time),
            TimeSegment::Minute => time.minute(),
            TimeSegment::Second => time.second(),
            TimeSegment::Meridiem => i8::from(time.hour() >= 12),
        }
    }

    fn jump_to_segment_edge(&mut self, end: bool) -> PickerUpdate<Time> {
        self.reset_digits();
        let segment = self.active;
        let time = self.displayed();
        let (min, max) = self.bounds();
        let (first, last) = self.segment_limits(segment);
        // Search the segment in display order. At a time bound, smaller units
        // may need to move while the chosen value and larger units stay fixed.
        let next = (first..=last)
            .map(|value| if end { first + last - value } else { value })
            .find_map(|value| {
                let candidate = self.with_segment(time, segment, value)?;
                let bounded = candidate.clamp(min, max);
                let same_larger_units = match segment {
                    TimeSegment::Hour if self.options.format.hour_cycle == HourCycle::Hour12 => {
                        bounded.hour() / 12 == candidate.hour() / 12
                    }
                    TimeSegment::Minute => bounded.hour() == candidate.hour(),
                    TimeSegment::Second => {
                        bounded.hour() == candidate.hour() && bounded.minute() == candidate.minute()
                    }
                    _ => true,
                };
                (same_larger_units && self.segment_number(bounded, segment) == value)
                    .then_some(bounded)
            })
            .unwrap_or_else(|| time.clamp(min, max));
        self.stage(next, false)
    }

    fn bounds(&self) -> (Time, Time) {
        (
            self.options.min_time.unwrap_or(Time::MIN),
            self.options.max_time.unwrap_or(Time::MAX),
        )
    }

    pub(crate) fn slot_allowed(&self, time: Time) -> bool {
        let (min, max) = self.bounds();
        (min..=max).contains(&time)
    }

    fn move_segment(&mut self, move_right: bool, rtl: bool) {
        self.reset_digits();
        let source = self.segments();
        let mut ordered = [TimeSegment::Hour; 4];
        let segments = &mut ordered[..source.len()];
        segments.copy_from_slice(source);
        // Numeric clock digits (HH:MM[:SS]) stay left-to-right even in RTL locales; only the
        // meridiem flips to the leading edge (AM 09:30), so arrows follow that visual order.
        if rtl && segments.last() == Some(&TimeSegment::Meridiem) {
            segments.rotate_right(1);
        }
        if let Some(index) = segments.iter().position(|&segment| segment == self.active)
            && let Some(next) = index.checked_add_signed(if move_right { 1 } else { -1 })
            && let Some(&segment) = segments.get(next)
        {
            self.active = segment;
        }
    }

    fn apply_segment(
        &mut self,
        time: Time,
        segment: TimeSegment,
        value: i8,
        commit: bool,
    ) -> PickerUpdate<Time> {
        let Some(time) = self.with_segment(time, segment, value) else {
            return PickerUpdate::ignored();
        };
        let (min, max) = self.bounds();
        // The composite owns validation and can present an out-of-range draft
        // on its time segments before accepting a new civil date and time.
        let draft = if self.edit.is_embedded() {
            time
        } else {
            time.clamp(min, max)
        };
        self.stage(draft, commit)
    }

    fn with_segment(&self, time: Time, segment: TimeSegment, value: i8) -> Option<Time> {
        let edit = time.with();
        let edit = match segment {
            TimeSegment::Hour if self.options.format.hour_cycle == HourCycle::Hour12 => {
                edit.hour(to_24_hour(value, time.hour() >= 12))
            }
            TimeSegment::Hour => edit.hour(value),
            TimeSegment::Minute => edit.minute(value),
            TimeSegment::Second => edit.second(value),
            TimeSegment::Meridiem => edit.hour(to_24_hour(time.hour(), value == 1)),
        };
        edit.build().ok()
    }

    fn stage(&mut self, time: Time, commit: bool) -> PickerUpdate<Time> {
        let mut update = PickerUpdate::handled();
        if time != self.displayed() {
            self.edit.begin(&mut update);
        }
        if commit {
            self.edit.commit(time, &mut update);
        } else {
            self.edit.live(time, &mut update);
        }
        update
    }
}
