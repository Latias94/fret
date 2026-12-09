//! Segmented Gregorian date entry with a placeholder and a typed draft.

use fret_base::WriteOutcome;
use fret_core::{
    EditSession, Modifiers, TransactionId,
    input::{KeyCode, NavDirection},
};
use smol_str::{SmolStr, format_smolstr};

use crate::{
    Date, DateConstraint, DateFormatSpec, DateOrder, DateTimeParseError, DateValidationError,
    PickerEditKey, PickerUpdate,
    edit::{PickerSession, key_digit},
    format::format_year,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateSegment {
    Year,
    Month,
    Day,
}

impl DateSegment {
    pub fn key(self) -> &'static str {
        match self {
            Self::Year => "year",
            Self::Month => "month",
            Self::Day => "day",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DateFieldOptions {
    pub format: DateFormatSpec,
    pub constraint: DateConstraint,
    /// Wrap within a segment's civil domain when stepping past its end.
    pub wrap: bool,
    /// Accessible segment names in year, month, day order.
    pub labels: [SmolStr; 3],
    /// Empty segment text in year, month, day order.
    pub placeholders: [SmolStr; 3],
}

impl Default for DateFieldOptions {
    fn default() -> Self {
        Self {
            format: DateFormatSpec::ISO,
            constraint: DateConstraint::default(),
            wrap: false,
            labels: ["Year", "Month", "Day"].map(SmolStr::new_static),
            placeholders: ["yyyy", "mm", "dd"].map(SmolStr::new_static),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateSegmentValue {
    pub value: Option<i16>,
    pub min: i16,
    pub max: i16,
    pub text: SmolStr,
}

#[derive(Debug, Clone, Copy)]
struct Digits {
    magnitude: i16,
    count: u8,
    negative: bool,
    original_day: Option<i16>,
}

#[derive(Debug)]
pub struct DateFieldState {
    options: DateFieldOptions,
    placeholder: Date,
    fields: [Option<i16>; 3],
    active: DateSegment,
    digits: Option<Digits>,
    validation: Option<DateValidationError>,
    edit: PickerSession<Option<Date>>,
}

impl DateFieldState {
    /// The host supplies a civil placeholder used when stepping an empty segment.
    pub fn new(
        value: Option<Date>,
        placeholder: Date,
        options: DateFieldOptions,
    ) -> Result<Self, DateValidationError> {
        if let Some(value) = value {
            options.constraint.validate_date(value)?;
        }
        let active = segments(options.format)[0];
        Ok(Self {
            options,
            placeholder,
            fields: date_fields(value),
            active,
            digits: None,
            validation: None,
            edit: PickerSession::new(value),
        })
    }

    pub(crate) fn embed(&mut self) {
        self.edit.embed();
    }

    pub(crate) fn draft_segments(&self) -> [Option<i16>; 3] {
        self.fields
    }

    pub fn options(&self) -> &DateFieldOptions {
        &self.options
    }

    pub fn value(&self) -> Option<Date> {
        self.edit.accepted()
    }

    /// Returns a complete civil draft, even when it violates an application constraint.
    pub fn displayed(&self) -> Option<Date> {
        let [Some(year), Some(month), Some(day)] = self.fields else {
            return None;
        };
        Date::new(year, month as i8, day as i8).ok()
    }

    pub fn validation(&self) -> Option<DateValidationError> {
        self.validation
    }

    pub fn segments(&self) -> &'static [DateSegment; 3] {
        segments(self.options.format)
    }

    pub fn active_segment(&self) -> DateSegment {
        self.active
    }

    pub fn set_active_segment(&mut self, segment: DateSegment) {
        if self.active != segment {
            self.reset_digits();
            self.active = segment;
        }
    }

    pub fn segment_value(&self, segment: DateSegment) -> DateSegmentValue {
        let value = self.fields[segment as usize];
        let (min, max) = self.limits(segment);
        let text = match value {
            Some(year) if segment == DateSegment::Year => format_year(year),
            Some(value) => format_smolstr!("{value:02}"),
            None => self.options.placeholders[segment as usize].clone(),
        };
        DateSegmentValue {
            value,
            min,
            max,
            text,
        }
    }

    pub fn handle_key(
        &mut self,
        key: &KeyCode,
        modifiers: Modifiers,
        rtl: bool,
    ) -> PickerUpdate<Option<Date>> {
        use KeyCode::{Arrow, Backspace, Character, End, Enter, Escape, Home, NumpadEnter};
        use NavDirection::{Down, Left, Right, Up};
        if modifiers.alt || modifiers.ctrl || modifiers.meta {
            return PickerUpdate::ignored();
        }
        match key {
            Arrow(Left | Right) => {
                self.move_segment((*key == Arrow(Right)) != rtl);
                PickerUpdate::handled()
            }
            Arrow(Up | Down) => self.step_segment(self.active, *key == Arrow(Up), false),
            Home | End => {
                let (min, max) = self.limits(self.active);
                self.set_segment_value(self.active, if *key == Home { min } else { max })
            }
            Backspace => self.clear_segment(),
            Enter | NumpadEnter => self.commit(),
            Escape => self.revert(),
            Character(text) if self.active == DateSegment::Year && text == "-" => {
                self.digits = Some(Digits {
                    magnitude: 0,
                    count: 0,
                    negative: true,
                    original_day: self.fields[DateSegment::Day as usize],
                });
                PickerUpdate::handled()
            }
            _ => key_digit(key).map_or_else(PickerUpdate::ignored, |digit| self.input_digit(digit)),
        }
    }

    /// A host may end digit entry after an injected idle timeout.
    pub fn reset_digits(&mut self) {
        self.digits = None;
    }

    pub fn input_digit(&mut self, digit: u8) -> PickerUpdate<Option<Date>> {
        if digit > 9 {
            return PickerUpdate::ignored();
        }
        let segment = self.active;
        let (min, max) = self.limits(segment);
        let mut digits = self.digits.take().unwrap_or(Digits {
            magnitude: 0,
            count: 0,
            negative: false,
            original_day: self.fields[DateSegment::Day as usize],
        });
        let typed = digits.magnitude * 10 + i16::from(digit);
        if typed > max {
            digits.count = 0;
            digits.magnitude = i16::from(digit);
        } else {
            digits.magnitude = typed;
        }
        digits.count += 1;
        let value = if digits.negative {
            -digits.magnitude
        } else {
            digits.magnitude
        };
        let valid = (min..=max).contains(&value);
        let update = if valid {
            self.apply_segment(segment, Some(value), digits.original_day, false)
        } else {
            PickerUpdate::handled()
        };
        let width = if segment == DateSegment::Year { 4 } else { 2 };
        if valid && (digits.count == width || digits.magnitude > max / 10) {
            self.move_segment(true);
        } else if digits.count < width {
            self.digits = Some(digits);
        }
        update
    }

    pub fn set_segment_value(
        &mut self,
        segment: DateSegment,
        value: i16,
    ) -> PickerUpdate<Option<Date>> {
        self.edit_segment_value(segment, value, false)
    }

    pub(crate) fn edit_segment_value(
        &mut self,
        segment: DateSegment,
        value: i16,
        commit: bool,
    ) -> PickerUpdate<Option<Date>> {
        let (min, max) = self.limits(segment);
        if !(min..=max).contains(&value) {
            return PickerUpdate::ignored();
        }
        self.set_active_segment(segment);
        self.reset_digits();
        self.apply_segment(
            segment,
            Some(value),
            self.fields[DateSegment::Day as usize],
            commit,
        )
    }

    pub(crate) fn step_segment(
        &mut self,
        segment: DateSegment,
        forward: bool,
        commit: bool,
    ) -> PickerUpdate<Option<Date>> {
        let (min, max) = self.limits(segment);
        let value = self.fields[segment as usize].map_or_else(
            || self.placeholder_value(segment),
            |value| {
                let next = value + if forward { 1 } else { -1 };
                if self.options.wrap && !(min..=max).contains(&next) {
                    if forward { min } else { max }
                } else {
                    next.clamp(min, max)
                }
            },
        );
        self.edit_segment_value(segment, value, commit)
    }

    pub fn clear_segment(&mut self) -> PickerUpdate<Option<Date>> {
        self.reset_digits();
        self.apply_segment(self.active, None, None, false)
    }

    pub fn commit(&mut self) -> PickerUpdate<Option<Date>> {
        self.reset_digits();
        let mut update = PickerUpdate::handled();
        self.finish(&mut update);
        update
    }

    pub fn blur(&mut self) -> PickerUpdate<Option<Date>> {
        self.commit()
    }

    pub fn revert(&mut self) -> PickerUpdate<Option<Date>> {
        let mut update = PickerUpdate::ignored();
        update.handled = self.edit.cancel(&mut update) || self.digits.is_some();
        self.restore();
        update
    }

    pub fn edit_session(&self) -> &EditSession<Option<Date>, Option<Date>> {
        self.edit.session()
    }

    pub fn sync_external(
        &mut self,
        date: Option<Date>,
    ) -> Result<PickerUpdate<Option<Date>>, DateValidationError> {
        self.validate(date)?;
        Ok(self.replace(date))
    }

    pub(crate) fn replace(&mut self, date: Option<Date>) -> PickerUpdate<Option<Date>> {
        let mut update = PickerUpdate::handled();
        self.edit.replace(date, &mut update);
        self.restore();
        update
    }

    pub(crate) fn bind_edits(&mut self, binding: TransactionId) -> PickerUpdate<Option<Date>> {
        let mut update = PickerUpdate::handled();
        if self.edit.bind(binding, &mut update) {
            self.restore();
        }
        update
    }

    pub(crate) fn edit_binding(&self) -> Option<TransactionId> {
        self.edit.binding()
    }

    pub(crate) fn observe_external(
        &mut self,
        date: Option<Date>,
        revision: u64,
    ) -> Result<bool, DateValidationError> {
        if revision < self.edit.revision() {
            return Ok(false);
        }
        self.validate(date)?;
        let observed = self.edit.observe(date, revision);
        if observed && !self.edit.session().is_active() {
            self.restore();
        }
        Ok(observed)
    }

    pub(crate) fn settle_edit(
        &mut self,
        key: PickerEditKey,
        outcome: WriteOutcome<Option<Date>>,
    ) -> Result<bool, DateValidationError> {
        if !self.edit.awaits_receipt(key) {
            return Ok(false);
        }
        if let WriteOutcome::Accepted {
            canonical,
            revision,
        }
        | WriteOutcome::Conflict {
            current: canonical,
            revision,
        } = &outcome
            && *revision >= self.edit.revision()
        {
            self.validate(*canonical)?;
        }
        let settled = self.edit.settle(key, outcome);
        if settled && !self.edit.session().is_active() {
            self.restore();
        }
        Ok(settled)
    }

    fn restore(&mut self) {
        self.fields = date_fields(self.edit.displayed());
        self.validation = None;
        self.reset_digits();
    }

    pub(crate) fn placeholder_value(&self, segment: DateSegment) -> i16 {
        let (min, max) = self.limits(segment);
        let value = match segment {
            DateSegment::Year => self.placeholder.year(),
            DateSegment::Month => i16::from(self.placeholder.month()),
            DateSegment::Day => i16::from(self.placeholder.day()),
        };
        value.clamp(min, max)
    }

    fn limits(&self, segment: DateSegment) -> (i16, i16) {
        match segment {
            DateSegment::Year => (Date::MIN.year(), Date::MAX.year()),
            DateSegment::Month => (1, 12),
            DateSegment::Day => {
                let [year, month, _] = self.fields;
                let max = month
                    .and_then(|month| Date::new(year.unwrap_or(2000), month as i8, 1).ok())
                    .map_or(31, |date| i16::from(date.days_in_month()));
                (1, max)
            }
        }
    }

    fn move_segment(&mut self, forward: bool) {
        self.reset_digits();
        let [first, middle, last] = *self.segments();
        self.active = match (self.active, forward) {
            (active, true) if active == first => middle,
            (active, true) if active == middle => last,
            (active, false) if active == last => middle,
            (active, false) if active == middle => first,
            _ => self.active,
        };
    }

    fn apply_segment(
        &mut self,
        segment: DateSegment,
        value: Option<i16>,
        original_day: Option<i16>,
        commit: bool,
    ) -> PickerUpdate<Option<Date>> {
        let previous = self.fields;
        self.fields[segment as usize] = value;
        if segment != DateSegment::Day
            && let Some(day) = original_day
        {
            self.fields[DateSegment::Day as usize] = Some(day.min(self.limits(DateSegment::Day).1));
        }
        let mut update = PickerUpdate::handled();
        if self.fields != previous {
            self.edit.begin(&mut update);
        }
        if commit {
            self.finish(&mut update);
        } else {
            let value = self.displayed();
            if value.is_some() || self.fields == [None; 3] {
                self.validation = self.validate(value).err();
                if self.validation.is_none() {
                    self.edit.live(value, &mut update);
                }
            } else if self.validation.is_some() {
                self.validation = Some(incomplete_date());
            }
        }
        update
    }

    fn finish(&mut self, update: &mut PickerUpdate<Option<Date>>) {
        let value = self.displayed();
        self.validation = if value.is_none() && self.fields != [None; 3] {
            Some(incomplete_date())
        } else {
            self.validate(value).err()
        };
        if self.validation.is_none() {
            self.edit.commit(value, update);
        }
    }

    fn validate(&self, date: Option<Date>) -> Result<(), DateValidationError> {
        date.map_or(Ok(()), |date| self.options.constraint.validate_date(date))
    }
}

fn segments(format: DateFormatSpec) -> &'static [DateSegment; 3] {
    use DateSegment::{Day, Month, Year};
    match format.order() {
        DateOrder::YearMonthDay => &[Year, Month, Day],
        DateOrder::MonthDayYear => &[Month, Day, Year],
        DateOrder::DayMonthYear => &[Day, Month, Year],
    }
}

fn date_fields(date: Option<Date>) -> [Option<i16>; 3] {
    date.map_or([None; 3], |date| {
        [
            Some(date.year()),
            Some(i16::from(date.month())),
            Some(i16::from(date.day())),
        ]
    })
}

fn incomplete_date() -> DateValidationError {
    DateValidationError::InvalidFormat(DateTimeParseError::InvalidDate)
}
