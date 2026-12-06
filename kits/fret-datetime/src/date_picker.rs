//! Date entry and calendar popup coordination.

use fret_core::{
    EditSession, Modifiers,
    input::{KeyCode, NavDirection},
};
use smol_str::SmolStr;
use thiserror::Error;

use crate::{
    CalendarKeyAction, CalendarSelection, CalendarSelectionMode, CalendarState, Date,
    DateFormatSpec, DateTimeParseError, PickerUpdate, edit::PickerSession,
};

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum DatePickerError {
    #[error(transparent)]
    Parse(#[from] DateTimeParseError),
    #[error("This date is unavailable.")]
    DateUnavailable,
    #[error("This date range is unavailable.")]
    RangeUnavailable,
    #[error("Choose an end date.")]
    IncompleteRange,
    #[error("The date selection does not match the picker mode.")]
    SelectionMode,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum DatePickerValidation {
    #[default]
    Valid,
    Invalid(DatePickerError),
}

#[derive(Debug)]
pub struct DatePickerState {
    calendar: CalendarState,
    format: DateFormatSpec,
    value: CalendarSelection,
    draft: SmolStr,
    draft_is_text: bool,
    focused: bool,
    open: bool,
    preedit: Option<(SmolStr, bool)>,
    validation: DatePickerValidation,
    edit: PickerSession<CalendarSelection>,
}

impl DatePickerState {
    pub fn new(mut calendar: CalendarState, format: DateFormatSpec) -> Self {
        let mut value = calendar.selection();
        if matches!(value, CalendarSelection::RangePending(_)) {
            value = CalendarSelection::Empty;
            calendar.restore_selection(value);
        }
        Self {
            calendar,
            format,
            value,
            draft: format_selection(format, value),
            draft_is_text: false,
            focused: false,
            open: false,
            preedit: None,
            validation: DatePickerValidation::Valid,
            edit: PickerSession::new(),
        }
    }

    pub fn calendar(&self) -> &CalendarState {
        &self.calendar
    }

    pub fn set_today(&mut self, today: Option<Date>) {
        self.calendar.set_today(today);
    }

    pub fn value(&self) -> CalendarSelection {
        self.value
    }

    pub fn draft(&self) -> &str {
        &self.draft
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn is_composing(&self) -> bool {
        self.preedit.is_some()
    }

    pub fn validation(&self) -> DatePickerValidation {
        self.validation
    }

    pub fn edit_session(&self) -> &EditSession<CalendarSelection, CalendarSelection> {
        self.edit.session()
    }

    pub fn focus(&mut self) {
        self.focused = true;
    }

    /// Reports loss of focus from the entire picker, including its popup.
    pub fn blur(&mut self) -> PickerUpdate<CalendarSelection> {
        self.focused = false;
        if !self.is_composing()
            && let Ok(selection) = self.candidate()
        {
            return self.finish(selection);
        }
        self.cancel()
    }

    /// Receives the whole editor draft as supplied by the text editor.
    pub fn input(&mut self, text: &str) -> PickerUpdate<CalendarSelection> {
        if self.is_composing() {
            self.draft = SmolStr::new(text);
            return PickerUpdate::handled();
        }
        let update = self.stage_text(SmolStr::new(text));
        let candidate = self.parse_draft(text, self.format);
        self.observe_input(candidate, update)
    }

    /// Receives the editor's resulting text after paste. ISO is also accepted for pasted dates.
    pub fn paste(&mut self, text: &str) -> PickerUpdate<CalendarSelection> {
        if self.is_composing() {
            return self.input(text);
        }
        let candidate = self.parse_draft(text, self.format).or_else(|error| {
            self.parse_draft(text, DateFormatSpec::ISO)
                .map_err(|_| error)
        });
        let text = candidate.map_or_else(
            |_| SmolStr::new(text),
            |value| format_selection(self.format, value),
        );
        let update = self.stage_text(text);
        self.observe_input(candidate, update)
    }

    pub fn begin_composition(&mut self) {
        self.focus();
        if self.preedit.is_none() {
            self.preedit = Some((self.draft.clone(), self.draft_is_text));
        }
    }

    /// Receives the whole editor text after a matching composition commit.
    pub fn commit_composition(&mut self, text: &str) -> PickerUpdate<CalendarSelection> {
        if self.preedit.take().is_none() {
            return PickerUpdate::ignored();
        }
        self.input(text)
    }

    pub fn cancel_composition(&mut self) {
        if let Some((draft, was_text)) = self.preedit.take() {
            self.draft_is_text = was_text;
            self.draft = if was_text {
                draft
            } else {
                format_selection(self.format, self.calendar.selection())
            };
        }
    }

    pub fn open_calendar(&mut self) -> PickerUpdate<CalendarSelection> {
        if self.is_composing() {
            return PickerUpdate::ignored();
        }
        let mut update = PickerUpdate::handled();
        self.open = true;
        self.edit.begin(self.value, &mut update);
        update
    }

    fn close_calendar(&mut self) {
        self.open = false;
        self.calendar.hover_date(None);
    }

    /// Keyboard handling while the text input or popup trigger owns focus.
    pub fn handle_key(
        &mut self,
        key: &KeyCode,
        modifiers: Modifiers,
    ) -> PickerUpdate<CalendarSelection> {
        if modifiers.ctrl || modifiers.meta {
            return PickerUpdate::ignored();
        }
        match key {
            KeyCode::Arrow(NavDirection::Down) if modifiers.alt && !modifiers.shift => {
                self.open_calendar()
            }
            KeyCode::Escape if !modifiers.alt => self.cancel(),
            KeyCode::Enter | KeyCode::NumpadEnter if !modifiers.alt && !modifiers.shift => {
                self.commit()
            }
            _ => PickerUpdate::ignored(),
        }
    }

    /// Keyboard handling while the popup grid owns focus.
    pub fn handle_calendar_key(
        &mut self,
        key: &KeyCode,
        modifiers: Modifiers,
        rtl: bool,
    ) -> PickerUpdate<CalendarSelection> {
        if !self.open || self.is_composing() {
            return PickerUpdate::ignored();
        }
        if *key == KeyCode::Escape {
            return self.handle_key(key, modifiers);
        }
        let action = self.calendar.handle_key(key, modifiers, rtl);
        self.handle_calendar_action(action)
    }

    pub fn click_date(&mut self, date: Date) -> PickerUpdate<CalendarSelection> {
        if !self.open || self.is_composing() {
            return PickerUpdate::ignored();
        }
        let action = self.calendar.click_date(date);
        self.handle_calendar_action(action)
    }

    pub fn hover_date(&mut self, date: Option<Date>) {
        if self.open && !self.is_composing() {
            self.calendar.hover_date(date);
        }
    }

    pub fn navigate_months(&mut self, months: i32) -> CalendarKeyAction {
        if !self.open || self.is_composing() {
            return CalendarKeyAction::Ignored;
        }
        self.calendar.navigate_months(months)
    }

    pub fn commit(&mut self) -> PickerUpdate<CalendarSelection> {
        if self.is_composing() {
            return PickerUpdate::ignored();
        }
        match self.candidate() {
            Ok(selection) => self.finish(selection),
            Err(error) => {
                self.validation = DatePickerValidation::Invalid(error);
                PickerUpdate::handled()
            }
        }
    }

    pub fn cancel(&mut self) -> PickerUpdate<CalendarSelection> {
        if !self.open
            && !self.draft_is_text
            && !self.is_composing()
            && !self.edit.session().is_active()
        {
            return PickerUpdate::ignored();
        }
        let mut update = PickerUpdate::handled();
        if let Some(baseline) = self.edit.cancel(&mut update) {
            self.value = baseline;
        }
        self.calendar.restore_selection(self.value);
        self.reset_draft();
        self.close_calendar();
        update
    }

    /// Retires any active edit and observes the host's new baseline. Focused raw text and
    /// composition survive so the next local edit can use the new baseline.
    pub fn sync_external(
        &mut self,
        value: CalendarSelection,
    ) -> Result<PickerUpdate<CalendarSelection>, DatePickerError> {
        self.validate(value)?;
        let mut update = PickerUpdate::handled();
        self.edit.cancel(&mut update);
        self.value = value;
        self.calendar.restore_selection(value);
        if !(self.is_composing() || self.focused && self.draft_is_text) {
            self.reset_draft();
        }
        Ok(update)
    }

    fn stage_text(&mut self, text: SmolStr) -> PickerUpdate<CalendarSelection> {
        let mut update = PickerUpdate::handled();
        self.edit.begin(self.value, &mut update);
        self.focused = true;
        self.draft_is_text = true;
        self.draft = text;
        update
    }

    fn observe_input(
        &mut self,
        candidate: Result<CalendarSelection, DatePickerError>,
        mut update: PickerUpdate<CalendarSelection>,
    ) -> PickerUpdate<CalendarSelection> {
        match candidate {
            Ok(selection) => {
                self.validation = DatePickerValidation::Valid;
                if self.calendar.selection() != selection {
                    self.calendar.restore_selection(selection);
                }
                self.edit.live(selection, &mut update);
            }
            Err(error) if matches!(self.validation, DatePickerValidation::Invalid(_)) => {
                self.validation = DatePickerValidation::Invalid(error);
            }
            Err(_) => {}
        }
        update
    }

    fn handle_calendar_action(
        &mut self,
        action: CalendarKeyAction,
    ) -> PickerUpdate<CalendarSelection> {
        match action {
            CalendarKeyAction::Ignored => PickerUpdate::ignored(),
            CalendarKeyAction::Unchanged | CalendarKeyAction::FocusMoved(_) => {
                PickerUpdate::handled()
            }
            CalendarKeyAction::SelectionChanged(CalendarSelection::RangePending(date)) => {
                let mut update = PickerUpdate::handled();
                self.edit.begin(self.value, &mut update);
                self.edit
                    .live(CalendarSelection::RangePending(date), &mut update);
                self.draft_is_text = false;
                self.draft = self.format.format(date);
                self.validation = DatePickerValidation::Valid;
                update
            }
            CalendarKeyAction::SelectionChanged(selection) => self.finish(selection),
        }
    }

    fn candidate(&self) -> Result<CalendarSelection, DatePickerError> {
        if self.draft_is_text {
            return self.parse_draft(&self.draft, self.format);
        }
        let selection = self.calendar.selection();
        self.validate(selection)?;
        Ok(selection)
    }

    fn parse_draft(
        &self,
        text: &str,
        format: DateFormatSpec,
    ) -> Result<CalendarSelection, DatePickerError> {
        if text.trim().is_empty() {
            return Ok(CalendarSelection::Empty);
        }
        let selection = match self.calendar.options().selection_mode {
            CalendarSelectionMode::Single => CalendarSelection::Single(format.parse(text)?),
            CalendarSelectionMode::Range => CalendarSelection::Range(format.parse_range(text)?),
        };
        self.validate(selection)?;
        Ok(selection)
    }

    fn validate(&self, selection: CalendarSelection) -> Result<(), DatePickerError> {
        let options = self.calendar.options();
        match (options.selection_mode, selection) {
            (_, CalendarSelection::Empty) => Ok(()),
            (CalendarSelectionMode::Single, CalendarSelection::Single(date)) => options
                .constraint
                .allows(date)
                .then_some(())
                .ok_or(DatePickerError::DateUnavailable),
            (CalendarSelectionMode::Range, CalendarSelection::Range(range)) => options
                .constraint
                .allows_range(range)
                .then_some(())
                .ok_or(DatePickerError::RangeUnavailable),
            (CalendarSelectionMode::Range, CalendarSelection::RangePending(_)) => {
                Err(DatePickerError::IncompleteRange)
            }
            _ => Err(DatePickerError::SelectionMode),
        }
    }

    fn finish(&mut self, selection: CalendarSelection) -> PickerUpdate<CalendarSelection> {
        let mut update = PickerUpdate::handled();
        if self.draft_is_text || self.open || self.value != selection {
            self.edit.begin(self.value, &mut update);
        }
        if let Some(accepted) = self.edit.commit(selection, &mut update) {
            self.value = accepted;
        }
        if self.calendar.selection() != self.value {
            self.calendar.restore_selection(self.value);
        }
        self.reset_draft();
        self.close_calendar();
        update
    }

    fn reset_draft(&mut self) {
        self.draft = format_selection(self.format, self.value);
        self.draft_is_text = false;
        self.preedit = None;
        self.validation = DatePickerValidation::Valid;
    }
}

pub(crate) fn format_selection(format: DateFormatSpec, selection: CalendarSelection) -> SmolStr {
    match selection {
        CalendarSelection::Empty => SmolStr::default(),
        CalendarSelection::Single(date) | CalendarSelection::RangePending(date) => {
            format.format(date)
        }
        CalendarSelection::Range(range) => format.format_range(range),
    }
}
