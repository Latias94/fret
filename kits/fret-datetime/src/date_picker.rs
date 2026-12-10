//! Date entry and calendar popup coordination.

use fret_base::WriteOutcome;
use fret_core::{
    EditSession, Modifiers, TransactionId,
    input::{KeyCode, NavDirection},
};
use smol_str::SmolStr;

use crate::{
    CalendarKeyAction, CalendarSelection, CalendarSelectionMode, CalendarState, Date,
    DateFormatSpec, DateValidationError, PickerEditKey, PickerUpdate, edit::PickerSession,
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum DatePickerValidation {
    #[default]
    Valid,
    Invalid(DateValidationError),
}

/// A single-use request to change the host-controlled popup's open state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatePickerOpenRequest {
    id: TransactionId,
    open: bool,
    revert: bool,
}

impl DatePickerOpenRequest {
    pub fn open(self) -> bool {
        self.open
    }
}

#[derive(Debug)]
pub struct DatePickerState {
    calendar: CalendarState,
    format: DateFormatSpec,
    draft: SmolStr,
    draft_is_text: bool,
    focused: bool,
    open: bool,
    open_binding: Option<TransactionId>,
    open_request: Option<DatePickerOpenRequest>,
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
            draft: format_selection(format, value),
            draft_is_text: false,
            focused: false,
            open: false,
            open_binding: None,
            open_request: None,
            preedit: None,
            validation: DatePickerValidation::Valid,
            edit: PickerSession::new(value),
        }
    }

    pub fn calendar(&self) -> &CalendarState {
        &self.calendar
    }

    pub fn set_today(&mut self, today: Option<Date>) {
        self.calendar.set_today(today);
    }

    pub fn value(&self) -> CalendarSelection {
        self.edit.accepted()
    }

    pub fn draft(&self) -> &str {
        &self.draft
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn open_request(&self) -> Option<DatePickerOpenRequest> {
        self.open_request
    }

    pub(crate) fn bind_open(&mut self, binding: TransactionId) {
        if self.open_binding != Some(binding) {
            self.open_binding = Some(binding);
            self.open_request = None;
        }
    }

    pub(crate) fn open_binding(&self) -> Option<TransactionId> {
        self.open_binding
    }

    pub(crate) fn sync_open(&mut self, open: bool) {
        self.open = open;
        self.open_request = None;
        if !open {
            self.calendar.hover_date(None);
        }
    }

    fn request_open(&mut self, open: bool, revert: bool) {
        if self.open != open
            && self
                .open_request
                .is_none_or(|request| request.revert != revert)
        {
            self.open_request = Some(DatePickerOpenRequest {
                id: TransactionId::allocate(),
                open,
                revert,
            });
        }
    }

    pub(crate) fn settle_open(
        &mut self,
        request: DatePickerOpenRequest,
        accept: bool,
    ) -> Option<PickerUpdate<CalendarSelection>> {
        if self.open_request != Some(request) {
            return None;
        }
        self.open_request = None;
        if accept {
            if request.open {
                self.apply_open();
            } else if request.revert {
                return Some(self.accept_dismissal());
            } else {
                self.apply_closed();
            }
        }
        Some(PickerUpdate::handled())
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
        if self.open && self.open_binding.is_some() {
            return PickerUpdate::handled();
        }
        self.cancel_composition();
        if !self.open
            && !self.edit.session().is_active()
            && self.draft_is_text
            && matches!(self.validation, DatePickerValidation::Invalid(_))
        {
            return PickerUpdate::handled();
        }
        if self.is_browsing() {
            self.close_calendar();
            return PickerUpdate::handled();
        }
        match self.candidate() {
            Ok(selection) => self.finish(selection),
            Err(error) => self.reject_draft(error),
        }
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
        let update = PickerUpdate::handled();
        if self.open_binding.is_some() {
            self.request_open(true, false);
        } else {
            self.apply_open();
        }
        update
    }

    fn apply_open(&mut self) {
        self.open = true;
    }

    fn close_calendar(&mut self) {
        if self.open && self.open_binding.is_some() {
            self.request_open(false, false);
        } else {
            self.apply_closed();
        }
    }

    fn apply_closed(&mut self) {
        self.open = false;
        self.open_request = None;
        self.calendar.hover_date(None);
    }

    fn is_browsing(&self) -> bool {
        self.open && !self.draft_is_text && !self.edit.session().is_active()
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
            KeyCode::Escape if !modifiers.alt => {
                if self.open && self.open_binding.is_some() {
                    // Core routes Escape to the topmost eligible layer and issues the receipt.
                    PickerUpdate::handled()
                } else {
                    self.revert()
                }
            }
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
        self.apply_calendar(|calendar| calendar.handle_key(key, modifiers, rtl))
    }

    pub fn click_date(&mut self, date: Date) -> PickerUpdate<CalendarSelection> {
        self.apply_calendar(|calendar| calendar.click_date(date))
    }

    pub fn hover_date(&mut self, date: Option<Date>) {
        if self.open && !self.is_composing() {
            self.calendar.hover_date(date);
        }
    }

    pub(crate) fn apply_calendar(
        &mut self,
        activate: impl FnOnce(&mut CalendarState) -> CalendarKeyAction,
    ) -> PickerUpdate<CalendarSelection> {
        if !self.open || self.is_composing() {
            return PickerUpdate::ignored();
        }
        let action = activate(&mut self.calendar);
        self.handle_calendar_action(action)
    }

    pub fn commit(&mut self) -> PickerUpdate<CalendarSelection> {
        if self.is_composing() {
            return PickerUpdate::ignored();
        }
        if self.is_browsing() {
            self.close_calendar();
            return PickerUpdate::handled();
        }
        match self.candidate() {
            Ok(selection) => self.finish(selection),
            Err(error) => {
                self.validation = DatePickerValidation::Invalid(error);
                PickerUpdate::handled()
            }
        }
    }

    pub fn revert(&mut self) -> PickerUpdate<CalendarSelection> {
        if self.open && self.open_binding.is_some() {
            self.request_open(false, true);
            return PickerUpdate::handled();
        }
        if !self.open
            && !self.draft_is_text
            && !self.is_composing()
            && !self.edit.session().is_active()
        {
            self.open_request = None;
            return PickerUpdate::ignored();
        }
        self.accept_dismissal()
    }

    pub(crate) fn accept_dismissal(&mut self) -> PickerUpdate<CalendarSelection> {
        let mut update = PickerUpdate::handled();
        self.edit.cancel(&mut update);
        self.calendar.restore_selection(self.edit.displayed());
        self.reset_draft();
        self.apply_closed();
        update
    }

    /// Replaces the baseline and retires active edits and pending commits. Focused raw text and
    /// composition survive so the next local edit can use the new baseline.
    pub fn sync_external(
        &mut self,
        value: CalendarSelection,
    ) -> Result<PickerUpdate<CalendarSelection>, DateValidationError> {
        self.validate(value)?;
        let mut update = PickerUpdate::handled();
        self.edit.replace(value, &mut update);
        self.calendar.restore_selection(value);
        if !(self.is_composing()
            || self.draft_is_text
                && (self.focused || matches!(self.validation, DatePickerValidation::Invalid(_))))
        {
            self.reset_draft();
        }
        Ok(update)
    }

    /// Observes a revision of the current binding while preserving newer local edits.
    pub(crate) fn observe_external(
        &mut self,
        value: CalendarSelection,
        revision: u64,
    ) -> Result<bool, DateValidationError> {
        if revision < self.edit.revision() {
            return Ok(false);
        }
        self.validate(value)?;
        let previous = self.edit.displayed();
        self.edit.observe(value, revision);
        self.refresh_display(previous);
        Ok(true)
    }

    pub(crate) fn bind_edits(&mut self, binding: TransactionId) -> PickerUpdate<CalendarSelection> {
        let mut update = PickerUpdate::handled();
        if self.edit.bind(binding, &mut update) {
            self.restore_display_selection();
            self.reset_draft();
            self.apply_closed();
        }
        update
    }

    pub(crate) fn edit_binding(&self) -> Option<TransactionId> {
        self.edit.binding()
    }

    pub(crate) fn settle_edit(
        &mut self,
        key: PickerEditKey,
        outcome: WriteOutcome<CalendarSelection>,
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
        let previous = self.edit.displayed();
        let settled = self.edit.settle(key, outcome);
        self.refresh_display(previous);
        Ok(settled)
    }

    pub(crate) fn commit_semantic_text(&mut self, text: &str) -> PickerUpdate<CalendarSelection> {
        if self.is_composing() {
            return PickerUpdate::ignored();
        }
        self.draft_is_text = true;
        match self.parse_draft(text, self.format) {
            Ok(selection) => self.finish(selection),
            Err(error) => {
                self.draft = SmolStr::new(text);
                if self.open {
                    let mut update = PickerUpdate::handled();
                    self.edit.begin(&mut update);
                    self.validation = DatePickerValidation::Invalid(error);
                    update
                } else {
                    self.reject_draft(error)
                }
            }
        }
    }

    fn reject_draft(&mut self, error: DateValidationError) -> PickerUpdate<CalendarSelection> {
        let mut update = PickerUpdate::handled();
        self.edit.cancel(&mut update);
        self.restore_display_selection();
        self.close_calendar();
        self.draft_is_text = true;
        self.validation = DatePickerValidation::Invalid(error);
        update
    }

    fn stage_text(&mut self, text: SmolStr) -> PickerUpdate<CalendarSelection> {
        let mut update = PickerUpdate::handled();
        self.edit.begin(&mut update);
        self.focused = true;
        self.draft_is_text = true;
        self.draft = text;
        update
    }

    fn observe_input(
        &mut self,
        candidate: Result<CalendarSelection, DateValidationError>,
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
            CalendarKeyAction::Unchanged
            | CalendarKeyAction::FocusMoved(_)
            | CalendarKeyAction::ViewChanged(_) => PickerUpdate::handled(),
            CalendarKeyAction::SelectionChanged(CalendarSelection::RangePending(date)) => {
                let mut update = PickerUpdate::handled();
                self.edit.begin(&mut update);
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

    fn candidate(&self) -> Result<CalendarSelection, DateValidationError> {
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
    ) -> Result<CalendarSelection, DateValidationError> {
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

    fn validate(&self, selection: CalendarSelection) -> Result<(), DateValidationError> {
        let options = self.calendar.options();
        match (options.selection_mode, selection) {
            (_, CalendarSelection::Empty) => Ok(()),
            (CalendarSelectionMode::Single, CalendarSelection::Single(date)) => {
                options.constraint.validate_date(date)
            }
            (CalendarSelectionMode::Range, CalendarSelection::Range(range)) => {
                options.constraint.validate_date_range(range)
            }
            (CalendarSelectionMode::Range, CalendarSelection::RangePending(_)) => {
                Err(DateValidationError::IncompleteRange)
            }
            _ => Err(DateValidationError::SelectionMode),
        }
    }

    fn finish(&mut self, selection: CalendarSelection) -> PickerUpdate<CalendarSelection> {
        let mut update = PickerUpdate::handled();
        if self.draft_is_text || self.open || self.edit.displayed() != selection {
            self.edit.begin(&mut update);
        }
        self.edit.commit(selection, &mut update);
        self.restore_display_selection();
        self.reset_draft();
        self.close_calendar();
        update
    }

    fn refresh_display(&mut self, previous: CalendarSelection) {
        if previous == self.edit.displayed()
            || self.draft_is_text
            || self.edit.session().is_active()
        {
            return;
        }
        if self.open {
            self.calendar.replace_selection(self.edit.displayed());
        } else {
            self.restore_display_selection();
        }
        if !self.is_composing() {
            self.reset_draft();
        }
    }

    fn restore_display_selection(&mut self) {
        let selection = self.edit.displayed();
        if self.calendar.selection() != selection {
            self.calendar.restore_selection(selection);
        }
    }

    fn reset_draft(&mut self) {
        self.draft = format_selection(self.format, self.edit.displayed());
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
