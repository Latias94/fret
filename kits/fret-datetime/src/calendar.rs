//! Gregorian month projection and selection over injected civil dates.

use std::{collections::BTreeSet, fmt, iter::successors, sync::Arc, time::Duration};

use fret_core::{
    Modifiers,
    input::{KeyCode, NavDirection},
};

use crate::{Date, Weekday};

const COLUMNS: usize = 7;
const MAX_CELLS: usize = 42;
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

/// Returns true for disabled dates. Predicates should be deterministic for the life of the filter.
#[derive(Clone)]
pub enum DateFilter {
    Set(BTreeSet<Date>),
    Predicate(Arc<dyn Fn(Date) -> bool + Send + Sync>),
}

impl fmt::Debug for DateFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Set(dates) => f.debug_tuple("Set").field(dates).finish(),
            Self::Predicate(_) => f.debug_struct("Predicate").finish_non_exhaustive(),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum RangeDisabledPolicy {
    #[default]
    AllowAcross,
    RejectCrossing,
}

#[derive(Debug, Default, Clone)]
pub struct DateConstraint {
    pub min_date: Option<Date>,
    pub max_date: Option<Date>,
    pub filter: Option<DateFilter>,
    pub range_disabled_policy: RangeDisabledPolicy,
}

impl DateConstraint {
    pub fn allows(&self, date: Date) -> bool {
        self.in_bounds(date)
            && !match &self.filter {
                Some(DateFilter::Set(dates)) => dates.contains(&date),
                Some(DateFilter::Predicate(disabled)) => disabled(date),
                None => false,
            }
    }

    pub fn allows_range(&self, range: DateRange) -> bool {
        if self.range_disabled_policy == RangeDisabledPolicy::AllowAcross {
            return self.allows(range.start) && self.allows(range.end);
        }
        if !self.in_bounds(range.start) || !self.in_bounds(range.end) {
            return false;
        }
        match &self.filter {
            Some(DateFilter::Set(dates)) => dates.range(range.start..=range.end).next().is_none(),
            Some(DateFilter::Predicate(disabled)) => successors(Some(range.start), |&date| {
                if date < range.end {
                    date.tomorrow().ok()
                } else {
                    None
                }
            })
            .all(|date| !disabled(date)),
            None => true,
        }
    }

    fn in_bounds(&self, date: Date) -> bool {
        self.min_date.is_none_or(|min| date >= min) && self.max_date.is_none_or(|max| date <= max)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum MonthGridHeight {
    #[default]
    SixWeeks,
    Exact,
}

#[derive(Debug, Default, Clone)]
pub struct CalendarOptions {
    pub week_start: WeekStart,
    pub grid_height: MonthGridHeight,
    pub selection_mode: CalendarSelectionMode,
    pub constraint: DateConstraint,
    pub today: Option<Date>,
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
    selection_mode: CalendarSelectionMode,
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

    pub fn selection_mode(&self) -> CalendarSelectionMode {
        self.selection_mode
    }

    pub fn cells(&self) -> &[Option<CalendarCell>] {
        &self.cells[..self.row_count * COLUMNS]
    }

    pub fn rows(&self) -> impl ExactSizeIterator<Item = &[Option<CalendarCell>; COLUMNS]> {
        self.cells().as_chunks::<COLUMNS>().0.iter()
    }

    pub(crate) fn cell_at_date(&self, date: Date) -> Option<(usize, &CalendarCell)> {
        let days = date.duration_since(self.month).as_secs() / SECONDS_PER_DAY as i64;
        let index = usize::try_from(days + i64::from(self.week_start.column(self.month))).ok()?;
        Some((index % COLUMNS, self.cells().get(index)?.as_ref()?))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalendarKeyAction {
    Ignored,
    Unchanged,
    FocusMoved(Date),
    SelectionChanged(CalendarSelection),
}

#[derive(Debug)]
pub struct CalendarState {
    options: CalendarOptions,
    focused: Date,
    selection: CalendarSelection,
    preview: Option<DateRange>,
}

impl CalendarState {
    /// Starts on the supplied day when enabled. Otherwise searches the month forward, then backward.
    pub fn new(date: Date, options: CalendarOptions) -> Self {
        let mut state = Self {
            options,
            focused: date,
            selection: CalendarSelection::Empty,
            preview: None,
        };
        state.focused = state.enabled_in_month(date, 1);
        state
    }

    pub fn options(&self) -> &CalendarOptions {
        &self.options
    }

    pub fn month(&self) -> Date {
        self.focused.first_of_month()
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
            (CalendarSelectionMode::Range, Range(range)) => constraint.allows_range(range),
            _ => false,
        };
        if allowed {
            self.restore_selection(selection);
        }
        allowed
    }

    pub(crate) fn restore_selection(&mut self, selection: CalendarSelection) {
        self.selection = selection;
        self.preview = None;
        if let Some(date) = selection.anchor() {
            self.focused = date;
        }
    }

    pub fn grid(&self) -> MonthGrid {
        let month = self.month();
        let week_start = self.options.week_start;
        let first_column = week_start.column(month);
        let row_count = match self.options.grid_height {
            MonthGridHeight::SixWeeks => 6,
            MonthGridHeight::Exact => {
                (first_column as usize + month.days_in_month() as usize).div_ceil(COLUMNS)
            }
        };
        let mut cells = [None; MAX_CELLS];
        for (index, cell) in cells[..row_count * COLUMNS].iter_mut().enumerate() {
            *cell = add_days(month, index as i32 - first_column).map(|date| self.cell(date));
        }
        MonthGrid {
            month,
            week_start,
            selection_mode: self.options.selection_mode,
            row_count,
            cells,
        }
    }

    fn cell(&self, date: Date) -> CalendarCell {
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
            in_current_month: date.first_of_month() == self.month(),
            is_today: self.options.today == Some(date),
            is_disabled: !self.options.constraint.allows(date),
            is_selected,
            is_range_start,
            is_range_end,
            is_in_range,
            is_in_preview_range: self.preview.is_some_and(|range| range.contains(date)),
            is_focused: self.focused == date,
        }
    }

    pub fn hover_date(&mut self, date: Option<Date>) {
        self.preview = match (self.selection, date) {
            (CalendarSelection::RangePending(start), Some(end)) => {
                let range = DateRange::new(start, end);
                (self.preview == Some(range) || self.options.constraint.allows_range(range))
                    .then_some(range)
            }
            _ => None,
        };
    }

    pub fn click_date(&mut self, date: Date) -> CalendarKeyAction {
        if !self.options.constraint.allows(date) {
            return CalendarKeyAction::Unchanged;
        }
        let selection = match (self.options.selection_mode, self.selection) {
            (CalendarSelectionMode::Single, _) => CalendarSelection::Single(date),
            (CalendarSelectionMode::Range, CalendarSelection::RangePending(start)) => {
                let range = DateRange::new(start, date);
                if !self.options.constraint.allows_range(range) {
                    return CalendarKeyAction::Unchanged;
                }
                CalendarSelection::Range(range)
            }
            (CalendarSelectionMode::Range, _) => CalendarSelection::RangePending(date),
        };
        self.focused = date;
        self.selection = selection;
        self.preview = None;
        CalendarKeyAction::SelectionChanged(selection)
    }

    pub fn focus_date(&mut self, date: Date) -> CalendarKeyAction {
        if !self.options.constraint.allows(date) {
            return CalendarKeyAction::Unchanged;
        }
        self.move_focus(date)
    }

    /// Moves the viewport by civil months. Use ±12 for the year buttons.
    pub fn navigate_months(&mut self, months: i32) -> CalendarKeyAction {
        let Some(date) = add_months(self.focused, months) else {
            return CalendarKeyAction::Unchanged;
        };
        self.move_focus(self.enabled_in_month(date, months.signum()))
    }

    pub fn handle_key(
        &mut self,
        key: &KeyCode,
        modifiers: Modifiers,
        rtl: bool,
    ) -> CalendarKeyAction {
        use KeyCode::{Arrow, End, Enter, Home, NumpadEnter, PageDown, PageUp, Space};
        use NavDirection::{Down, Left, Right, Up};

        if modifiers.ctrl || modifiers.meta || modifiers.alt {
            return CalendarKeyAction::Ignored;
        }
        let horizontal = if rtl { -1 } else { 1 };
        let day_step = match key {
            Arrow(Left) => -horizontal,
            Arrow(Right) => horizontal,
            Arrow(Up) => -7,
            Arrow(Down) => 7,
            Home | End => return self.focus_row_edge(*key == Home),
            PageUp | PageDown => {
                let months = if modifiers.shift { 12 } else { 1 };
                return self.navigate_months(if *key == PageUp { -months } else { months });
            }
            Enter | NumpadEnter | Space => return self.activate_focused(),
            _ => return CalendarKeyAction::Ignored,
        };
        let next = add_days(self.focused, day_step)
            .and_then(|date| self.find_enabled(date, day_step, MAX_FOCUS_STEPS));
        next.map_or(CalendarKeyAction::Unchanged, |date| self.move_focus(date))
    }

    fn activate_focused(&mut self) -> CalendarKeyAction {
        let date = self
            .find_enabled(self.focused, 1, MAX_FOCUS_STEPS)
            .or_else(|| self.find_enabled(self.focused, -1, MAX_FOCUS_STEPS));
        date.map_or(CalendarKeyAction::Unchanged, |date| self.click_date(date))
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
            .find(|&date| self.options.constraint.allows(date));
        next.map_or(CalendarKeyAction::Unchanged, |date| self.move_focus(date))
    }

    fn move_focus(&mut self, date: Date) -> CalendarKeyAction {
        self.hover_date(Some(date));
        if self.focused == date {
            return CalendarKeyAction::Unchanged;
        }
        self.focused = date;
        CalendarKeyAction::FocusMoved(date)
    }

    fn enabled_in_month(&self, date: Date, direction: i32) -> Date {
        let forward = i32::from(date.days_in_month() - date.day()) + 1;
        let backward = i32::from(date.day());
        let search = |step, limit| self.find_enabled(date, step, limit as usize);
        match direction {
            -1 => search(-1, backward).or_else(|| search(1, forward)),
            1 => search(1, forward).or_else(|| search(-1, backward)),
            _ => return date,
        }
        .unwrap_or(date)
    }

    fn find_enabled(&self, start: Date, step: i32, limit: usize) -> Option<Date> {
        successors(Some(start), |&date| add_days(date, step))
            .take(limit)
            .find(|&date| self.options.constraint.allows(date))
    }
}

fn add_days(date: Date, days: i32) -> Option<Date> {
    let duration = Duration::from_secs(u64::from(days.unsigned_abs()) * SECONDS_PER_DAY);
    if days < 0 {
        date.checked_sub(duration).ok()
    } else {
        date.checked_add(duration).ok()
    }
}

fn add_months(date: Date, months: i32) -> Option<Date> {
    let month = (i32::from(date.year()) * 12 + i32::from(date.month()) - 1).checked_add(months)?;
    let year = i16::try_from(month.div_euclid(12)).ok()?;
    let month = month.rem_euclid(12) as i8 + 1;
    let first = Date::new(year, month, 1).ok()?;
    Date::new(year, month, date.day().min(first.days_in_month())).ok()
}
