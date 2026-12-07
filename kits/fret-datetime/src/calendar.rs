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
                Some(DateFilter::Interval(has_disabled)) => {
                    has_disabled(DateRange::new(date, date))
                }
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
            Some(DateFilter::Interval(has_disabled)) => !has_disabled(range),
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
    month: Date,
    focused: Date,
    selection: CalendarSelection,
    preview: Option<DateRange>,
    // Contiguous dates already checked for the current RejectCrossing anchor.
    clear_range: Option<DateRange>,
}

impl CalendarState {
    /// Starts on the supplied day when enabled. Otherwise searches the month forward, then backward.
    pub fn new(date: Date, options: CalendarOptions) -> Self {
        let mut state = Self {
            options,
            month: date.first_of_month(),
            focused: date,
            selection: CalendarSelection::Empty,
            preview: None,
            clear_range: None,
        };
        state.focused = state.enabled_in_month(date, 1);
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
        self.clear_range = self
            .crossing_anchor()
            .map(|anchor| DateRange::new(anchor, anchor));
        if let Some(date) = selection.anchor() {
            self.focused = date;
            self.month = date.first_of_month();
        }
    }

    pub fn grid(&self) -> MonthGrid {
        let month = self.month();
        let week_start = self.options.week_start;
        let first_column = week_start.column(month);
        let row_count = self.row_count();
        let mut cells = [None; MAX_CELLS];
        let visible = &mut cells[..row_count * COLUMNS];
        let crossing_anchor = self.crossing_anchor();
        for (index, cell) in visible.iter_mut().enumerate() {
            *cell = add_days(month, index as i32 - first_column).map(|date| {
                let disabled = crossing_anchor.is_none() && !self.options.constraint.allows(date);
                self.cell(date, disabled)
            });
        }
        if let Some(anchor) = crossing_anchor {
            // Each reachable endpoint shares the interval already checked closer to the anchor.
            let clear = self
                .clear_range
                .unwrap_or_else(|| DateRange::new(anchor, anchor));
            let split = grid_index(month, week_start, anchor).clamp(0, visible.len() as i64);
            let (before, after) = visible.split_at_mut(split as usize);
            self.project_range_endpoints(clear.start(), before.iter_mut().rev().flatten(), true);
            self.project_range_endpoints(clear.end(), after.iter_mut().flatten(), false);
        }
        MonthGrid {
            month,
            week_start,
            selection_mode: self.options.selection_mode,
            row_count,
            cells,
        }
    }

    fn cell(&self, date: Date, is_disabled: bool) -> CalendarCell {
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
            is_disabled,
            is_selected,
            is_range_start,
            is_range_end,
            is_in_range,
            is_in_preview_range: self.preview.is_some_and(|range| range.contains(date)),
            is_focused: self.focused == date,
        }
    }

    fn crossing_anchor(&self) -> Option<Date> {
        match self.selection {
            CalendarSelection::RangePending(anchor)
                if self.options.constraint.range_disabled_policy
                    == RangeDisabledPolicy::RejectCrossing =>
            {
                Some(anchor)
            }
            _ => None,
        }
    }

    fn project_range_endpoints<'a>(
        &self,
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
                    && self
                        .options
                        .constraint
                        .allows_range(DateRange::new(checked, cell.date));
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
                return edge == date || constraint.allows_range(DateRange::new(edge, date));
            }
            constraint.allows_range(DateRange::new(anchor, date))
        } else {
            constraint.allows(date)
        }
    }

    fn row_count(&self) -> usize {
        match self.options.grid_height {
            MonthGridHeight::SixWeeks => MAX_CELLS / COLUMNS,
            MonthGridHeight::Exact => {
                let column = self.options.week_start.column(self.month) as usize;
                (column + self.month.days_in_month() as usize).div_ceil(COLUMNS)
            }
        }
    }

    pub(crate) fn shows_date(&self, date: Date) -> bool {
        let index = grid_index(self.month, self.options.week_start, date);
        (0..(self.row_count() * COLUMNS) as i64).contains(&index)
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
        self.select_date(date, date.first_of_month())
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
        self.move_focus(date, date.first_of_month())
    }

    /// Moves the viewport by civil months. Use ±12 for the year buttons.
    pub fn navigate_months(&mut self, months: i32) -> CalendarKeyAction {
        if months == 0 {
            return CalendarKeyAction::Unchanged;
        }
        let Some(date) = add_months(self.month, self.focused.day(), months) else {
            return CalendarKeyAction::Unchanged;
        };
        self.move_focus(
            self.enabled_in_month(date, months.signum()),
            date.first_of_month(),
        )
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
        next.map_or(CalendarKeyAction::Unchanged, |date| {
            self.move_focus(date, date.first_of_month())
        })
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
            .find(|&date| self.options.constraint.allows(date));
        next.map_or(CalendarKeyAction::Unchanged, |date| {
            self.move_focus(date, self.month)
        })
    }

    fn move_focus(&mut self, date: Date, month: Date) -> CalendarKeyAction {
        self.hover_date(Some(date));
        if self.focused == date && self.month == month {
            return CalendarKeyAction::Unchanged;
        }
        self.month = month;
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
    let month = (i32::from(date.year()) * 12 + i32::from(date.month()) - 1).checked_add(months)?;
    let year = i16::try_from(month.div_euclid(12)).ok()?;
    let month = month.rem_euclid(12) as i8 + 1;
    let first = Date::new(year, month, 1).ok()?;
    Date::new(year, month, day.min(first.days_in_month())).ok()
}
