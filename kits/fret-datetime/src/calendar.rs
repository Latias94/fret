//! Gregorian month projection and selection over injected civil dates.

use std::{collections::BTreeSet, fmt, iter::successors, sync::Arc, time::Duration};

use fret_core::{
    Modifiers, TransactionId,
    input::{KeyCode, NavDirection},
};

use crate::{CalendarLocaleLabels, Date, DateTimeParseError, Weekday};
use thiserror::Error;

const COLUMNS: usize = 7;
pub(crate) const MAX_WEEKS_PER_MONTH: usize = 6;
const MAX_CELLS: usize = COLUMNS * MAX_WEEKS_PER_MONTH;

/// A day view can display up to one year of consecutive months.
pub const MAX_VISIBLE_MONTHS: usize = 12;
const MAX_FOCUS_STEPS: usize = 366;
const SECONDS_PER_DAY: u64 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeekStart(pub Weekday);

impl Default for WeekStart {
    fn default() -> Self {
        Self(Weekday::Monday)
    }
}

impl WeekStart {
    pub fn weekdays(self) -> impl ExactSizeIterator<Item = Weekday> {
        (0..7).map(move |offset| self.0.wrapping_add(offset))
    }

    fn column(self, date: Date) -> i32 {
        i32::from(date.weekday().since(self.0))
    }
}

/// A normalized, inclusive range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateRange {
    start: Date,
    end: Date,
}

impl DateRange {
    pub fn new(a: Date, b: Date) -> Self {
        Self {
            start: a.min(b),
            end: a.max(b),
        }
    }

    pub fn start(self) -> Date {
        self.start
    }

    pub fn end(self) -> Date {
        self.end
    }

    /// Number of nights between the endpoints. A same-day range has a span of zero.
    pub fn span(self) -> u32 {
        (self.end.duration_since(self.start).as_secs() / SECONDS_PER_DAY as i64) as u32
    }

    pub fn contains(self, date: Date) -> bool {
        (self.start..=self.end).contains(&date)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum CalendarSelectionMode {
    #[default]
    Single,
    Range,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum CalendarSelection {
    #[default]
    Empty,
    Single(Date),
    RangePending(Date),
    Range(DateRange),
}

impl CalendarSelection {
    fn anchor(self) -> Option<Date> {
        match self {
            Self::Empty => None,
            Self::Single(date) | Self::RangePending(date) => Some(date),
            Self::Range(range) => Some(range.start()),
        }
    }
}

/// Disabled dates. Callbacks should be deterministic for the life of the filter.
#[derive(Clone)]
pub enum DateFilter {
    Set(BTreeSet<Date>),
    /// Returns true when the date is disabled. Range checks may scan individual dates.
    Predicate(Arc<dyn Fn(Date) -> bool + Send + Sync>),
    /// Returns true when any date in the inclusive interval is disabled.
    /// Single-date checks pass a one-day interval. A host can use an index for long ranges.
    Interval(Arc<dyn Fn(DateRange) -> bool + Send + Sync>),
}

impl fmt::Debug for DateFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Set(dates) => f.debug_tuple("Set").field(dates).finish(),
            Self::Predicate(_) => f.debug_struct("Predicate").finish_non_exhaustive(),
            Self::Interval(_) => f.debug_struct("Interval").finish_non_exhaustive(),
        }
    }
}

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum DateValidationError {
    #[error("{0}")]
    InvalidFormat(#[from] DateTimeParseError),
    #[error("The date is outside the allowed bounds.")]
    OutOfRange,
    #[error("The selection includes an unavailable date.")]
    DisabledDate,
    #[error("The range length is outside the allowed span.")]
    InvalidRangeSpan,
    #[error("Choose an end date.")]
    IncompleteRange,
    #[error("The date selection does not match the picker mode.")]
    SelectionMode,
}

#[derive(Debug, Default, Clone)]
pub struct DateConstraint {
    pub min_date: Option<Date>,
    pub max_date: Option<Date>,
    pub filter: Option<DateFilter>,
    /// Minimum number of nights between range endpoints.
    pub min_span: Option<u32>,
    /// Maximum number of nights between range endpoints.
    pub max_span: Option<u32>,
    /// Require every day in the inclusive range to be enabled.
    pub exclude_disabled: bool,
}

impl DateConstraint {
    pub fn validate_date(&self, date: Date) -> Result<(), DateValidationError> {
        self.validate_range(DateRange::new(date, date), false)
    }

    pub fn allows(&self, date: Date) -> bool {
        self.validate_date(date).is_ok()
    }

    pub fn validate_date_range(&self, range: DateRange) -> Result<(), DateValidationError> {
        self.validate_range(range, true)
    }

    fn validate_range(
        &self,
        range: DateRange,
        apply_range_rules: bool,
    ) -> Result<(), DateValidationError> {
        if !self.in_bounds(range.start) || !self.in_bounds(range.end) {
            return Err(DateValidationError::OutOfRange);
        }
        if apply_range_rules && !self.allows_span(range) {
            return Err(DateValidationError::InvalidRangeSpan);
        }
        let disabled = if apply_range_rules && self.exclude_disabled {
            self.has_disabled(range)
        } else {
            self.has_disabled(DateRange::new(range.start, range.start))
                || (range.start != range.end
                    && self.has_disabled(DateRange::new(range.end, range.end)))
        };
        if disabled {
            return Err(DateValidationError::DisabledDate);
        }
        Ok(())
    }

    fn allows_span(&self, range: DateRange) -> bool {
        let span = range.span();
        self.min_span.is_none_or(|min| span >= min) && self.max_span.is_none_or(|max| span <= max)
    }

    fn has_disabled(&self, range: DateRange) -> bool {
        match &self.filter {
            Some(DateFilter::Set(dates)) => dates.range(range.start..=range.end).next().is_some(),
            Some(DateFilter::Interval(has_disabled)) => has_disabled(range),
            Some(DateFilter::Predicate(disabled)) => successors(Some(range.start), |&date| {
                (date < range.end).then(|| date.tomorrow().ok()).flatten()
            })
            .any(|date| disabled(date)),
            None => false,
        }
    }

    fn in_bounds(&self, date: Date) -> bool {
        self.min_date.is_none_or(|min| date >= min) && self.max_date.is_none_or(|max| date <= max)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum CalendarView {
    #[default]
    Day,
    Month,
    Year,
}

impl CalendarView {
    pub fn key(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Month => "month",
            Self::Year => "year",
        }
    }

    pub fn columns(self) -> usize {
        match self {
            Self::Day => COLUMNS,
            Self::Month | Self::Year => 4,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CalendarOptions {
    pub week_start: WeekStart,
    /// Visible consecutive months, clamped to `1..=MAX_VISIBLE_MONTHS`.
    pub number_of_months: usize,
    /// Move by a visible page instead of a single month on Previous/Next and PageUp/PageDown.
    pub paged_navigation: bool,
    pub fixed_weeks: bool,
    pub selection_mode: CalendarSelectionMode,
    pub constraint: DateConstraint,
    pub today: Option<Date>,
}

impl CalendarOptions {
    /// Uses the locale's CLDR week start with the standard calendar options.
    pub fn for_locale(locale: &str) -> Self {
        Self {
            week_start: WeekStart(CalendarLocaleLabels::for_locale(locale).first_day_of_week),
            ..Self::default()
        }
    }
}

impl Default for CalendarOptions {
    fn default() -> Self {
        Self {
            week_start: WeekStart::default(),
            number_of_months: 1,
            paged_navigation: false,
            fixed_weeks: true,
            selection_mode: CalendarSelectionMode::Single,
            constraint: DateConstraint::default(),
            today: None,
        }
    }
}

/// One month or year in a drilldown grid. Dates identify the first day of the period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CalendarPeriod {
    pub date: Date,
    pub row: usize,
    pub column: usize,
    pub is_focused: bool,
    pub is_disabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CalendarCell {
    pub date: Date,
    pub in_current_month: bool,
    pub is_today: bool,
    pub is_disabled: bool,
    pub is_selected: bool,
    pub is_range_start: bool,
    pub is_range_end: bool,
    pub is_in_range: bool,
    pub is_in_preview_range: bool,
    pub is_focused: bool,
}

/// Rows are in week-start order. Empty slots pad weeks at the limits of the civil date type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonthGrid {
    month: Date,
    week_start: WeekStart,
    row_count: usize,
    cells: [Option<CalendarCell>; MAX_CELLS],
}

impl MonthGrid {
    pub fn month(&self) -> Date {
        self.month
    }

    pub fn week_start(&self) -> WeekStart {
        self.week_start
    }

    pub fn cells(&self) -> &[Option<CalendarCell>] {
        &self.cells[..self.row_count * COLUMNS]
    }

    pub fn rows(&self) -> impl ExactSizeIterator<Item = &[Option<CalendarCell>; COLUMNS]> {
        self.cells().as_chunks::<COLUMNS>().0.iter()
    }

    /// The focused date if its cell is in this grid and can be activated.
    pub fn active_date(&self) -> Option<Date> {
        self.cells()
            .iter()
            .flatten()
            .find(|cell| cell.is_focused && !cell.is_disabled)
            .map(|cell| cell.date)
    }

    pub(crate) fn cell_at_date(&self, date: Date) -> Option<(usize, &CalendarCell)> {
        let index = usize::try_from(grid_index(self.month, self.week_start, date)).ok()?;
        Some((index, self.cells().get(index)?.as_ref()?))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalendarKeyAction {
    Ignored,
    Unchanged,
    FocusMoved(Date),
    SelectionChanged(CalendarSelection),
    ViewChanged(CalendarView),
}

#[derive(Debug)]
pub struct CalendarState {
    options: CalendarOptions,
    month: Date,
    focused: Date,
    view: CalendarView,
    selection: CalendarSelection,
    preview: Option<DateRange>,
    keyboard_reveal: Option<TransactionId>,
    // Contiguous dates already checked for the current range anchor.
    clear_range: Option<DateRange>,
}

impl CalendarState {
    /// Starts on the supplied day when enabled. Otherwise searches the month forward, then backward.
    pub fn new(date: Date, mut options: CalendarOptions) -> Self {
        options.number_of_months = options.number_of_months.clamp(1, MAX_VISIBLE_MONTHS);
        let mut state = Self {
            options,
            month: date.first_of_month(),
            focused: date,
            view: CalendarView::Day,
            selection: CalendarSelection::Empty,
            preview: None,
            keyboard_reveal: None,
            clear_range: None,
        };
        state.month = state.clamp_viewport(state.month);
        state.focused = state.enabled_in_month(date, 1).unwrap_or(date);
        state
    }

    pub fn options(&self) -> &CalendarOptions {
        &self.options
    }

    pub fn month(&self) -> Date {
        self.month
    }

    pub fn focused_date(&self) -> Date {
        self.focused
    }

    pub fn selection(&self) -> CalendarSelection {
        self.selection
    }

    pub fn set_today(&mut self, today: Option<Date>) {
        self.options.today = today;
    }

    pub fn set_selection(&mut self, selection: CalendarSelection) -> bool {
        use CalendarSelection::{Empty, Range, RangePending, Single};
        let constraint = &self.options.constraint;
        let allowed = match (self.options.selection_mode, selection) {
            (_, Empty) => true,
            (CalendarSelectionMode::Single, Single(date))
            | (CalendarSelectionMode::Range, RangePending(date)) => constraint.allows(date),
            (CalendarSelectionMode::Range, Range(range)) => {
                constraint.validate_date_range(range).is_ok()
            }
            _ => false,
        };
        if allowed {
            self.restore_selection(selection);
        }
        allowed
    }

    pub(crate) fn restore_selection(&mut self, selection: CalendarSelection) {
        self.replace_selection(selection);
        if let Some(date) = selection.anchor() {
            self.keyboard_reveal = None;
            self.focused = date;
            self.month = self.viewport_for(date);
        }
    }

    pub(crate) fn replace_selection(&mut self, selection: CalendarSelection) {
        self.selection = selection;
        self.preview = None;
        self.clear_range = self
            .crossing_anchor()
            .map(|anchor| DateRange::new(anchor, anchor));
    }

    pub(crate) fn keyboard_reveal(&self) -> Option<TransactionId> {
        self.keyboard_reveal
    }

    pub fn month_grids(&self) -> impl ExactSizeIterator<Item = MonthGrid> + '_ {
        (0..self.options.number_of_months).map(|index| {
            let month =
                add_months(self.month, 1, index as i32).unwrap_or(Date::MAX.first_of_month());
            self.month_grid(month)
        })
    }

    fn month_grid(&self, month: Date) -> MonthGrid {
        let week_start = self.options.week_start;
        let first_column = week_start.column(month);
        let row_count = self.row_count(month);
        let mut cells = [None; MAX_CELLS];
        let visible = &mut cells[..row_count * COLUMNS];
        let crossing_anchor = self.crossing_anchor();
        for (index, cell) in visible.iter_mut().enumerate() {
            *cell = add_days(month, index as i32 - first_column).map(|date| {
                let disabled = crossing_anchor.is_none() && !self.options.constraint.allows(date);
                self.cell(month, date, disabled)
            });
        }
        if let Some(anchor) = crossing_anchor {
            // Each reachable endpoint shares the interval already checked closer to the anchor.
            let clear = self
                .clear_range
                .unwrap_or_else(|| DateRange::new(anchor, anchor));
            let split = grid_index(month, week_start, anchor).clamp(0, visible.len() as i64);
            let (before, after) = visible.split_at_mut(split as usize);
            self.project_range_endpoints(
                anchor,
                clear.start(),
                before.iter_mut().rev().flatten(),
                true,
            );
            self.project_range_endpoints(anchor, clear.end(), after.iter_mut().flatten(), false);
        }
        if let CalendarSelection::RangePending(anchor) = self.selection {
            for cell in visible.iter_mut().flatten() {
                cell.is_disabled |= !self
                    .options
                    .constraint
                    .allows_span(DateRange::new(anchor, cell.date));
            }
        }
        MonthGrid {
            month,
            week_start,
            row_count,
            cells,
        }
    }

    fn cell(&self, month: Date, date: Date, is_disabled: bool) -> CalendarCell {
        let (is_selected, is_range_start, is_range_end, is_in_range) = match self.selection {
            CalendarSelection::Empty => (false, false, false, false),
            CalendarSelection::Single(selected) => (date == selected, false, false, false),
            CalendarSelection::RangePending(start) => (date == start, date == start, false, false),
            CalendarSelection::Range(range) => {
                let contains = range.contains(date);
                (contains, date == range.start, date == range.end, contains)
            }
        };
        CalendarCell {
            date,
            in_current_month: date.first_of_month() == month,
            is_today: self.options.today == Some(date),
            is_disabled,
            is_selected,
            is_range_start,
            is_range_end,
            is_in_range,
            is_in_preview_range: self.preview.is_some_and(|range| range.contains(date)),
            is_focused: self.focused == date && self.focus_month() == month,
        }
    }

    fn crossing_anchor(&self) -> Option<Date> {
        match self.selection {
            CalendarSelection::RangePending(anchor) if self.options.constraint.exclude_disabled => {
                Some(anchor)
            }
            _ => None,
        }
    }

    fn project_range_endpoints<'a>(
        &self,
        anchor: Date,
        mut checked: Date,
        cells: impl Iterator<Item = &'a mut CalendarCell>,
        backwards: bool,
    ) {
        let mut reachable = true;
        for cell in cells {
            let extends_checked = if backwards {
                cell.date < checked
            } else {
                cell.date > checked
            };
            if extends_checked {
                reachable = reachable
                    && self.options.constraint.in_bounds(cell.date)
                    && self
                        .options
                        .constraint
                        .max_span
                        .is_none_or(|max| DateRange::new(anchor, cell.date).span() <= max)
                    && !self
                        .options
                        .constraint
                        .has_disabled(DateRange::new(checked, cell.date));
                checked = cell.date;
            }
            cell.is_disabled = !reachable;
        }
    }

    fn allows_endpoint(&self, date: Date) -> bool {
        let constraint = &self.options.constraint;
        if let CalendarSelection::RangePending(anchor) = self.selection {
            if let Some(clear) = self.clear_range {
                let edge = date.clamp(clear.start(), clear.end());
                return constraint.in_bounds(date)
                    && constraint.allows_span(DateRange::new(anchor, date))
                    && (edge == date || !constraint.has_disabled(DateRange::new(edge, date)));
            }
            constraint
                .validate_date_range(DateRange::new(anchor, date))
                .is_ok()
        } else {
            constraint.allows(date)
        }
    }

    fn row_count(&self, month: Date) -> usize {
        if self.options.fixed_weeks {
            MAX_WEEKS_PER_MONTH
        } else {
            let column = self.options.week_start.column(month) as usize;
            (column + month.days_in_month() as usize).div_ceil(COLUMNS)
        }
    }

    fn clamp_viewport(&self, month: Date) -> Date {
        let last_start =
            add_months(Date::MAX, 1, 1 - self.options.number_of_months as i32).unwrap_or(Date::MIN);
        month.min(last_start)
    }

    pub fn last_month(&self) -> Date {
        self.last_month_from(self.month)
    }

    fn last_month_from(&self, month: Date) -> Date {
        add_months(month, 1, self.options.number_of_months as i32 - 1)
            .unwrap_or(Date::MAX.first_of_month())
    }

    pub(crate) fn owner_month(&self, date: Date) -> Date {
        date.first_of_month().clamp(self.month, self.last_month())
    }

    fn focus_month(&self) -> Date {
        self.owner_month(self.focused)
    }

    fn viewport_for(&self, date: Date) -> Date {
        let month = date.first_of_month();
        if month < self.month {
            let step = if self.options.paged_navigation {
                self.options.number_of_months as i32
            } else {
                1
            };
            let distance = month_number(self.month) - month_number(month);
            add_months(self.month, 1, -((distance - 1) / step + 1) * step).unwrap_or(Date::MIN)
        } else if month > self.last_month() {
            let step = if self.options.paged_navigation {
                self.options.number_of_months as i32
            } else {
                1
            };
            let distance = month_number(month) - month_number(self.last_month());
            self.clamp_viewport(
                add_months(self.month, 1, ((distance - 1) / step + 1) * step).unwrap_or(month),
            )
        } else {
            self.month
        }
    }

    pub(crate) fn shows_date(&self, date: Date) -> bool {
        self.view == CalendarView::Day && self.date_on_page(date, self.month)
    }

    fn date_on_page(&self, date: Date, first: Date) -> bool {
        let owner = date
            .first_of_month()
            .clamp(first, self.last_month_from(first));
        let index = grid_index(owner, self.options.week_start, date);
        (0..(self.row_count(owner) * COLUMNS) as i64).contains(&index)
    }

    pub fn hover_date(&mut self, date: Option<Date>) {
        self.preview = match (self.selection, date) {
            (CalendarSelection::RangePending(start), Some(end)) if self.allows_endpoint(end) => {
                if let Some(clear) = &mut self.clear_range {
                    *clear = DateRange::new(clear.start().min(end), clear.end().max(end));
                }
                Some(DateRange::new(start, end))
            }
            _ => None,
        };
    }

    pub fn click_date(&mut self, date: Date) -> CalendarKeyAction {
        if self.view != CalendarView::Day {
            return CalendarKeyAction::Unchanged;
        }
        self.select_date(date, self.viewport_for(date))
    }

    fn select_date(&mut self, date: Date, month: Date) -> CalendarKeyAction {
        if !self.allows_endpoint(date) {
            return CalendarKeyAction::Unchanged;
        }
        let selection = match (self.options.selection_mode, self.selection) {
            (CalendarSelectionMode::Single, _) => CalendarSelection::Single(date),
            (CalendarSelectionMode::Range, CalendarSelection::RangePending(start)) => {
                CalendarSelection::Range(DateRange::new(start, date))
            }
            (CalendarSelectionMode::Range, _) => CalendarSelection::RangePending(date),
        };
        self.month = month;
        self.focused = date;
        self.keyboard_reveal = None;
        self.selection = selection;
        self.preview = None;
        self.clear_range = self
            .crossing_anchor()
            .map(|anchor| DateRange::new(anchor, anchor));
        CalendarKeyAction::SelectionChanged(selection)
    }

    pub fn focus_date(&mut self, date: Date) -> CalendarKeyAction {
        if !self.options.constraint.allows(date) {
            return CalendarKeyAction::Unchanged;
        }
        self.move_focus(date, self.viewport_for(date))
    }

    /// Moves the day viewport by an exact number of civil months.
    pub fn navigate_months(&mut self, months: i32) -> CalendarKeyAction {
        if self.view != CalendarView::Day || months == 0 {
            return CalendarKeyAction::Unchanged;
        }
        let Some(month) = self.shifted_viewport(months) else {
            return CalendarKeyAction::Unchanged;
        };
        let offset = month_number(self.focus_month()) - month_number(self.month);
        let date = add_months(month, self.focused.day(), offset).unwrap_or(month);
        let direction = months.signum();
        let target = self.enabled_in_month(date, direction).or_else(|| {
            if self.options.number_of_months == 1
                || !matches!(self.selection, CalendarSelection::RangePending(_))
            {
                return None;
            }
            if self.date_on_page(self.focused, month) && self.allows_endpoint(self.focused) {
                return Some(self.focused);
            }
            self.enabled_on_day_page(month, direction)
        });
        self.move_focus(target.unwrap_or(date), month)
    }

    fn enabled_on_day_page(&self, month: Date, direction: i32) -> Option<Date> {
        let last = self.last_month_from(month);
        let first_offset = -self.options.week_start.column(month);
        let last_offset =
            self.row_count(last) as i32 * COLUMNS as i32 - self.options.week_start.column(last) - 1;
        let first = add_days(month, first_offset).unwrap_or(Date::MIN);
        let last = add_days(last, last_offset).unwrap_or(Date::MAX);
        let length = DateRange::new(first, last).span() as usize + 1;
        self.find_enabled(if direction > 0 { first } else { last }, direction, length)
    }

    fn shifted_viewport(&self, months: i32) -> Option<Date> {
        let edge = if months < 0 {
            Date::MIN
        } else {
            Date::MAX.first_of_month()
        };
        let month = self.clamp_viewport(add_months(self.month, 1, months).unwrap_or(edge));
        (month != self.month).then_some(month)
    }

    pub fn view(&self) -> CalendarView {
        self.view
    }

    pub fn set_view(&mut self, view: CalendarView) -> CalendarKeyAction {
        if self.view == view {
            return CalendarKeyAction::Unchanged;
        }
        self.view = view;
        self.keyboard_reveal = None;
        self.preview = None;
        if view == CalendarView::Day {
            self.month = self.viewport_for(self.focused);
        }
        CalendarKeyAction::ViewChanged(view)
    }

    /// Opens the next broader grid. Enter or a period click drills back down.
    pub fn drill_up(&mut self) -> CalendarKeyAction {
        match self.view {
            CalendarView::Day => self.set_view(CalendarView::Month),
            CalendarView::Month => self.set_view(CalendarView::Year),
            CalendarView::Year => CalendarKeyAction::Unchanged,
        }
    }

    pub fn decade(&self) -> i16 {
        self.focused.year().div_euclid(10) * 10
    }

    pub fn periods(&self) -> impl Iterator<Item = CalendarPeriod> + '_ {
        let view = self.view;
        let columns = view.columns();
        let year = self.focused.year();
        (0..12).filter_map(move |index| {
            let date = match view {
                CalendarView::Day => return None,
                CalendarView::Month => Date::new(year, index as i8 + 1, 1),
                CalendarView::Year => Date::new(self.decade() - 1 + index as i16, 1, 1),
            }
            .ok()?;
            Some(CalendarPeriod {
                date,
                row: index / columns,
                column: index % columns,
                is_focused: date == self.period_start(self.focused),
                is_disabled: self.enabled_in_period(date).is_none(),
            })
        })
    }

    fn period_start(&self, date: Date) -> Date {
        match self.view {
            CalendarView::Year => date.first_of_year(),
            CalendarView::Month => date.first_of_month(),
            CalendarView::Day => date,
        }
    }

    fn enabled_in_period(&self, start: Date) -> Option<Date> {
        let end = match self.view {
            CalendarView::Year => start.last_of_year(),
            CalendarView::Month => start.last_of_month(),
            CalendarView::Day => start,
        }
        .min(self.options.constraint.max_date.unwrap_or(Date::MAX));
        let start = start.max(self.options.constraint.min_date.unwrap_or(Date::MIN));
        let preferred = if self.view == CalendarView::Year {
            add_months(
                start.first_of_year(),
                self.focused.day(),
                i32::from(self.focused.month()) - 1,
            )
        } else {
            add_months(start.first_of_month(), self.focused.day(), 0)
        };
        if start > end {
            return None;
        }
        if let Some(preferred) = preferred
            .filter(|date| (start..=end).contains(date) && self.options.constraint.allows(*date))
        {
            return Some(preferred);
        }
        successors(Some(start), |date| date.tomorrow().ok())
            .take_while(|date| *date <= end)
            .find(|date| self.options.constraint.allows(*date))
    }

    pub fn click_period(&mut self, date: Date) -> CalendarKeyAction {
        let next = match self.view {
            CalendarView::Month if date.year() == self.focused.year() => CalendarView::Day,
            CalendarView::Year
                if (self.decade() - 1..=self.decade() + 10).contains(&date.year()) =>
            {
                CalendarView::Month
            }
            _ => return CalendarKeyAction::Unchanged,
        };
        let Some(focus) = self.enabled_in_period(self.period_start(date)) else {
            return CalendarKeyAction::Unchanged;
        };
        self.focused = focus;
        self.set_view(next)
    }

    /// Previous/Next navigation for the active grid. A larger step advances one year in day view.
    pub fn navigate_page(&mut self, forward: bool, larger: bool) -> CalendarKeyAction {
        let step = self.page_step(larger) * if forward { 1 } else { -1 };
        if self.view == CalendarView::Day {
            return self.navigate_months(step);
        }
        let Some(target) = self.period_page_target(step) else {
            return CalendarKeyAction::Unchanged;
        };
        self.move_focus(
            self.enabled_on_period_page(target).unwrap_or(target),
            self.month,
        )
    }

    pub fn can_navigate_page(&self, forward: bool, larger: bool) -> bool {
        let step = self.page_step(larger) * if forward { 1 } else { -1 };
        if self.view == CalendarView::Day {
            self.shifted_viewport(step).is_some()
        } else {
            self.period_page_target(step).is_some()
        }
    }

    fn period_page_target(&self, step: i32) -> Option<Date> {
        let edge = if step > 0 { Date::MAX } else { Date::MIN };
        let target = add_months(self.focused, self.focused.day(), step).unwrap_or(edge);
        let page = |date: Date| {
            if self.view == CalendarView::Year {
                date.year().div_euclid(10)
            } else {
                date.year()
            }
        };
        (page(target) != page(self.focused)).then_some(target)
    }

    fn enabled_on_period_page(&self, target: Date) -> Option<Date> {
        self.enabled_in_period(self.period_start(target))
            .or_else(|| {
                let (first, unit, count) = if self.view == CalendarView::Month {
                    (target.first_of_year(), 1, 12)
                } else {
                    let year = (target.year().div_euclid(10) * 10).max(Date::MIN.year());
                    (Date::new(year, 1, 1).ok()?, 12, 10)
                };
                let target_decade = target.year().div_euclid(10);
                (0..count)
                    .filter_map(|index| add_months(first, 1, index * unit))
                    .take_while(|date| {
                        self.view == CalendarView::Month
                            || date.year().div_euclid(10) == target_decade
                    })
                    .find_map(|date| self.enabled_in_period(date))
            })
    }

    fn page_step(&self, larger: bool) -> i32 {
        match self.view {
            CalendarView::Day if larger => 12,
            CalendarView::Day if self.options.paged_navigation => {
                self.options.number_of_months as i32
            }
            CalendarView::Day => 1,
            CalendarView::Month => 12,
            CalendarView::Year => 120,
        }
    }

    fn move_periods(&mut self, offset: i32, step: i32, limit: usize) -> CalendarKeyAction {
        let period = add_months(self.focused, 1, offset).map(|date| self.period_start(date));
        let next = successors(period, |&date| add_months(date, 1, step))
            .take(limit)
            .find_map(|date| self.enabled_in_period(date));
        next.map_or(CalendarKeyAction::Unchanged, |date| {
            self.move_focus(date, self.month)
        })
    }

    fn handle_period_key(&mut self, key: &KeyCode, horizontal: i32) -> CalendarKeyAction {
        use KeyCode::{Arrow, End, Enter, Home, NumpadEnter, Space};
        use NavDirection::{Down, Left, Right, Up};
        let unit = if self.view == CalendarView::Month {
            1
        } else {
            12
        };
        let columns = self.view.columns() as i32;
        let step = match key {
            Arrow(Left) => -horizontal,
            Arrow(Right) => horizontal,
            Arrow(Up) => -columns,
            Arrow(Down) => columns,
            Home | End => {
                let index = if self.view == CalendarView::Month {
                    i32::from(self.focused.month()) - 1
                } else {
                    i32::from(self.focused.year() - self.decade()) + 1
                };
                let column = index % columns;
                let start = *key == Home;
                let offset = if start { -column } else { columns - 1 - column };
                let current = month_number(self.period_start(self.focused));
                let edge = (current + offset * unit)
                    .clamp(month_number(Date::MIN), month_number(Date::MAX));
                let edge = if self.view == CalendarView::Year {
                    edge.div_euclid(12) * 12
                } else {
                    edge
                };
                let remaining = (edge - current).unsigned_abs() as usize / unit as usize;
                let row_length = if start {
                    remaining + (columns - column) as usize
                } else {
                    remaining + column as usize + 1
                };
                return self.move_periods(
                    edge - current,
                    if start { unit } else { -unit },
                    row_length,
                );
            }
            Enter | NumpadEnter | Space => return self.click_period(self.focused),
            _ => return CalendarKeyAction::Ignored,
        };
        self.move_periods(step * unit, step * unit, MAX_FOCUS_STEPS)
    }

    pub fn handle_key(
        &mut self,
        key: &KeyCode,
        modifiers: Modifiers,
        rtl: bool,
    ) -> CalendarKeyAction {
        if modifiers.ctrl || modifiers.meta || modifiers.alt {
            return CalendarKeyAction::Ignored;
        }
        let action = self.step_key(key, modifiers.shift, rtl);
        if matches!(
            action,
            CalendarKeyAction::FocusMoved(_) | CalendarKeyAction::ViewChanged(_)
        ) {
            self.keyboard_reveal = Some(TransactionId::allocate());
        }
        action
    }

    fn step_key(&mut self, key: &KeyCode, shift: bool, rtl: bool) -> CalendarKeyAction {
        use KeyCode::{Arrow, End, Enter, Home, NumpadEnter, PageDown, PageUp, Space};
        use NavDirection::{Down, Left, Right, Up};

        let horizontal = if rtl { -1 } else { 1 };
        if matches!(key, PageUp | PageDown) {
            return self.navigate_page(*key == PageDown, shift);
        }
        if self.view != CalendarView::Day {
            return self.handle_period_key(key, horizontal);
        }
        let day_step = match key {
            Arrow(Left) => -horizontal,
            Arrow(Right) => horizontal,
            Arrow(Up) => -7,
            Arrow(Down) => 7,
            Home | End => return self.focus_row_edge(*key == Home),
            Enter | NumpadEnter | Space => return self.activate_focused(),
            _ => return CalendarKeyAction::Ignored,
        };
        let next = successors(self.next_arrow_date(self.focused, day_step), |&date| {
            self.next_arrow_date(date, day_step)
        })
        .take(MAX_FOCUS_STEPS)
        .find(|&date| self.allows_endpoint(date));
        next.map_or(CalendarKeyAction::Unchanged, |date| {
            self.move_focus(date, self.viewport_for(date))
        })
    }

    fn next_arrow_date(&self, date: Date, step: i32) -> Option<Date> {
        let next = add_days(date, step)?;
        let (CalendarSelection::RangePending(anchor), Some(min_span)) =
            (self.selection, self.options.constraint.min_span)
        else {
            return Some(next);
        };
        let nights = next.duration_since(anchor).as_secs() / SECONDS_PER_DAY as i64;
        let minimum = i64::from(min_span);
        if nights.abs() >= minimum {
            return Some(next);
        }
        // Skip the entire invalid span while preserving the weekly stride of Up and Down.
        let direction = step.signum();
        let remaining = minimum - nights * i64::from(direction);
        let skip = remaining
            .unsigned_abs()
            .next_multiple_of(u64::from(step.unsigned_abs()));
        add_days(next, i32::try_from(skip).ok()? * direction)
    }

    fn activate_focused(&mut self) -> CalendarKeyAction {
        if self.shows_date(self.focused) {
            self.select_date(self.focused, self.month)
        } else {
            CalendarKeyAction::Unchanged
        }
    }

    fn focus_row_edge(&mut self, start: bool) -> CalendarKeyAction {
        let column = self.options.week_start.column(self.focused);
        let offsets: [i32; COLUMNS] = if start {
            std::array::from_fn(|index| index as i32 - column)
        } else {
            std::array::from_fn(|index| 6 - index as i32 - column)
        };
        let next = offsets
            .into_iter()
            .filter_map(|offset| add_days(self.focused, offset))
            .find(|&date| self.allows_endpoint(date));
        next.map_or(CalendarKeyAction::Unchanged, |date| {
            self.move_focus(date, self.month)
        })
    }

    fn move_focus(&mut self, date: Date, month: Date) -> CalendarKeyAction {
        if self.view == CalendarView::Day {
            self.hover_date(Some(date));
        }
        if self.focused == date && self.month == month {
            return CalendarKeyAction::Unchanged;
        }
        self.month = month;
        self.focused = date;
        self.keyboard_reveal = None;
        CalendarKeyAction::FocusMoved(date)
    }

    fn enabled_in_month(&self, date: Date, direction: i32) -> Option<Date> {
        let forward = i32::from(date.days_in_month() - date.day()) + 1;
        let backward = i32::from(date.day());
        let search = |step, limit| self.find_enabled(date, step, limit as usize);
        if direction < 0 {
            search(-1, backward).or_else(|| search(1, forward))
        } else {
            search(1, forward).or_else(|| search(-1, backward))
        }
    }

    fn find_enabled(&self, start: Date, step: i32, limit: usize) -> Option<Date> {
        successors(Some(start), |&date| add_days(date, step))
            .take(limit)
            .find(|&date| self.allows_endpoint(date))
    }
}

fn grid_index(month: Date, week_start: WeekStart, date: Date) -> i64 {
    let days = date.duration_since(month).as_secs() / SECONDS_PER_DAY as i64;
    days + i64::from(week_start.column(month))
}

fn add_days(date: Date, days: i32) -> Option<Date> {
    let duration = Duration::from_secs(u64::from(days.unsigned_abs()) * SECONDS_PER_DAY);
    if days < 0 {
        date.checked_sub(duration).ok()
    } else {
        date.checked_add(duration).ok()
    }
}

fn add_months(date: Date, day: i8, months: i32) -> Option<Date> {
    let month = month_number(date).checked_add(months)?;
    let year = i16::try_from(month.div_euclid(12)).ok()?;
    let month = month.rem_euclid(12) as i8 + 1;
    let first = Date::new(year, month, 1).ok()?;
    Date::new(year, month, day.min(first.days_in_month())).ok()
}

fn month_number(date: Date) -> i32 {
    i32::from(date.year()) * 12 + i32::from(date.month()) - 1
}
