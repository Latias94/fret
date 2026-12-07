//! Coordinates calendar, date segments, and time segments as one civil DateTime edit.

use fret_base::{EditProposal, WriteOutcome};
use fret_core::{ChangeReason, EditSession, Modifiers, TransactionId, input::KeyCode};
use thiserror::Error;

use crate::{
    CalendarKeyAction, CalendarOptions, CalendarSelection, CalendarSelectionMode, CalendarState,
    CalendarView, Date, DateFieldOptions, DateFieldState, DateSegment, DateTime,
    DateTimeParseError, DateValidationError, PickerEdit, PickerEditKey, PickerUpdate, Time,
    TimePickerError, TimePickerOptions, TimePickerState, TimeSegment, edit::PickerSession,
};

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum DateTimePickerError {
    #[error(transparent)]
    Date(#[from] DateValidationError),
    #[error(transparent)]
    Time(#[from] TimePickerError),
    #[error("The time is outside the allowed bounds.")]
    TimeOutOfRange,
}

impl PickerEdit<DateTime> {
    /// Encodes the entire civil value as one absolute host proposal using ISO date-time text.
    /// The typed edit carries the transaction and receipt identifiers for the same proposal.
    pub fn proposal(self, reason: ChangeReason) -> EditProposal {
        EditProposal::absolute(self.value.to_string().into(), self.phase, reason)
    }
}

#[derive(Debug)]
pub struct DateTimePickerState {
    date: DateFieldState,
    calendar: CalendarState,
    time: TimePickerState,
    validation: Option<DateTimePickerError>,
    edit: PickerSession<DateTime>,
}

impl DateTimePickerState {
    /// The calendar uses the date field's constraints and single-date selection mode.
    pub fn new(
        value: DateTime,
        date_options: DateFieldOptions,
        mut calendar_options: CalendarOptions,
        time_options: TimePickerOptions,
    ) -> Result<Self, DateTimePickerError> {
        calendar_options.selection_mode = CalendarSelectionMode::Single;
        calendar_options.constraint = date_options.constraint.clone();
        let mut date = DateFieldState::new(Some(value.date()), value.date(), date_options)?;
        let mut calendar = CalendarState::new(value.date(), calendar_options);
        calendar.restore_selection(CalendarSelection::Single(value.date()));
        let mut time = TimePickerState::new(value.time(), time_options)?;
        date.embed();
        time.embed();
        let state = Self {
            date,
            calendar,
            time,
            validation: None,
            edit: PickerSession::new(value),
        };
        state.validate(value)?;
        Ok(state)
    }

    pub fn value(&self) -> DateTime {
        self.edit.accepted()
    }

    pub fn displayed(&self) -> Option<DateTime> {
        Some(self.date.displayed()?.to_datetime(self.time.displayed()))
    }

    pub fn validation(&self) -> Option<DateTimePickerError> {
        self.validation
    }

    pub fn edit_session(&self) -> &EditSession<DateTime, DateTime> {
        self.edit.session()
    }

    pub fn date_field(&self) -> &DateFieldState {
        &self.date
    }

    pub fn calendar(&self) -> &CalendarState {
        &self.calendar
    }

    pub fn time_picker(&self) -> &TimePickerState {
        &self.time
    }

    pub fn set_today(&mut self, today: Option<Date>) {
        self.calendar.set_today(today);
    }

    pub fn set_active_date_segment(&mut self, segment: DateSegment) {
        self.date.set_active_segment(segment);
    }

    pub fn set_active_time_segment(&mut self, segment: TimeSegment) -> bool {
        self.time.set_active_segment(segment)
    }

    pub fn handle_date_key(
        &mut self,
        key: &KeyCode,
        modifiers: Modifiers,
        rtl: bool,
    ) -> PickerUpdate<DateTime> {
        if let Some(update) = self.terminal_key(key, modifiers) {
            return update;
        }
        self.apply_date_segment(|date| date.handle_key(key, modifiers, rtl), false)
    }

    pub fn handle_time_key(
        &mut self,
        key: &KeyCode,
        modifiers: Modifiers,
        rtl: bool,
    ) -> PickerUpdate<DateTime> {
        if let Some(update) = self.terminal_key(key, modifiers) {
            return update;
        }
        self.apply_time_segment(|time| time.handle_key(key, modifiers, rtl), false)
    }

    pub fn handle_calendar_key(
        &mut self,
        key: &KeyCode,
        modifiers: Modifiers,
        rtl: bool,
    ) -> PickerUpdate<DateTime> {
        if *key == KeyCode::Escape && plain(modifiers) {
            return self.revert();
        }
        self.apply_calendar(|calendar| calendar.handle_key(key, modifiers, rtl), false)
    }

    pub fn click_date(&mut self, date: Date) -> PickerUpdate<DateTime> {
        self.apply_calendar(|calendar| calendar.click_date(date), false)
    }

    pub fn set_calendar_view(&mut self, view: CalendarView) -> CalendarKeyAction {
        self.calendar.set_view(view)
    }

    pub fn select_time_slot(&mut self, time: Time) -> PickerUpdate<DateTime> {
        self.apply_time_segment(|picker| picker.select_slot(time), false)
    }

    pub fn commit(&mut self) -> PickerUpdate<DateTime> {
        let mut update = PickerUpdate::handled();
        self.finish(&mut update);
        update
    }

    /// Reports focus leaving the entire composite.
    pub fn blur(&mut self) -> PickerUpdate<DateTime> {
        self.commit()
    }

    pub fn revert(&mut self) -> PickerUpdate<DateTime> {
        let mut update = PickerUpdate::ignored();
        update.handled = self.edit.cancel(&mut update);
        self.restore();
        update
    }

    pub fn sync_external(
        &mut self,
        value: DateTime,
    ) -> Result<PickerUpdate<DateTime>, DateTimePickerError> {
        self.validate(value)?;
        let mut update = PickerUpdate::handled();
        self.edit.replace(value, &mut update);
        self.restore();
        Ok(update)
    }

    pub(crate) fn apply_calendar(
        &mut self,
        activate: impl FnOnce(&mut CalendarState) -> CalendarKeyAction,
        commit: bool,
    ) -> PickerUpdate<DateTime> {
        match activate(&mut self.calendar) {
            CalendarKeyAction::SelectionChanged(CalendarSelection::Single(date)) => {
                let changed = self.date.displayed() != Some(date);
                self.date.replace(Some(date));
                self.stage(changed, commit)
            }
            CalendarKeyAction::Ignored => PickerUpdate::ignored(),
            _ => PickerUpdate::handled(),
        }
    }

    pub(crate) fn apply_date_segment(
        &mut self,
        edit: impl FnOnce(&mut DateFieldState) -> PickerUpdate<Option<Date>>,
        commit: bool,
    ) -> PickerUpdate<DateTime> {
        let previous = self.date.draft_segments();
        if !edit(&mut self.date).handled {
            return PickerUpdate::ignored();
        }
        let selection = self
            .date
            .displayed()
            .filter(|&date| self.date.options().constraint.allows(date))
            .map_or(CalendarSelection::Empty, CalendarSelection::Single);
        if self.calendar.selection() != selection {
            self.calendar.restore_selection(selection);
        }
        self.stage(previous != self.date.draft_segments(), commit)
    }

    pub(crate) fn apply_time_segment(
        &mut self,
        edit: impl FnOnce(&mut TimePickerState) -> PickerUpdate<Time>,
        commit: bool,
    ) -> PickerUpdate<DateTime> {
        let previous = self.time.displayed();
        if !edit(&mut self.time).handled {
            return PickerUpdate::ignored();
        }
        self.stage(previous != self.time.displayed(), commit)
    }

    pub(crate) fn bind_edits(&mut self, binding: TransactionId) -> PickerUpdate<DateTime> {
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
        value: DateTime,
        revision: u64,
    ) -> Result<bool, DateTimePickerError> {
        if revision < self.edit.revision() {
            return Ok(false);
        }
        self.validate(value)?;
        let observed = self.edit.observe(value, revision);
        if observed && !self.edit.session().is_active() {
            self.restore();
        }
        Ok(observed)
    }

    pub(crate) fn settle_edit(
        &mut self,
        key: PickerEditKey,
        outcome: WriteOutcome<DateTime>,
    ) -> Result<bool, DateTimePickerError> {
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

    fn terminal_key(
        &mut self,
        key: &KeyCode,
        modifiers: Modifiers,
    ) -> Option<PickerUpdate<DateTime>> {
        if !plain(modifiers) {
            return None;
        }
        match key {
            KeyCode::Enter | KeyCode::NumpadEnter => Some(self.commit()),
            KeyCode::Escape => Some(self.revert()),
            _ => None,
        }
    }

    fn stage(&mut self, changed: bool, commit: bool) -> PickerUpdate<DateTime> {
        let mut update = PickerUpdate::handled();
        if changed {
            self.edit.begin(&mut update);
        }
        if commit {
            self.finish(&mut update);
        } else {
            if let Some(value) = self.displayed() {
                self.validation = self.validate(value).err();
                if self.validation.is_none() {
                    self.edit.live(value, &mut update);
                }
            }
        }
        update
    }

    fn finish(&mut self, update: &mut PickerUpdate<DateTime>) {
        self.date.reset_digits();
        self.time.reset_digits();
        let candidate = self
            .displayed()
            .ok_or(DateValidationError::InvalidFormat(DateTimeParseError::Empty).into())
            .and_then(|value| self.validate(value).map(|()| value));
        match candidate {
            Ok(value) => {
                self.edit.commit(value, update);
                self.restore();
            }
            Err(error) => self.validation = Some(error),
        }
    }

    fn validate(&self, value: DateTime) -> Result<(), DateTimePickerError> {
        self.date.options().constraint.validate_date(value.date())?;
        if !self.time.slot_allowed(value.time()) {
            return Err(DateTimePickerError::TimeOutOfRange);
        }
        Ok(())
    }

    fn restore(&mut self) {
        let value = self.edit.displayed();
        self.date.replace(Some(value.date()));
        self.time.sync_external(value.time());
        let selection = CalendarSelection::Single(value.date());
        if self.calendar.selection() != selection {
            self.calendar.restore_selection(selection);
        }
        self.validation = None;
    }
}

fn plain(modifiers: Modifiers) -> bool {
    !(modifiers.alt || modifiers.ctrl || modifiers.meta)
}
