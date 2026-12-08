//! Civil input formats and calendar labels.

use smol_str::{SmolStr, format_smolstr};
use thiserror::Error;

use crate::{Date, DateRange, Time, Weekday, calendar_data::CalendarData};

const RANGE_SEPARATOR: &str = " – ";

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum DateTimeParseError {
    #[error("Enter a value.")]
    Empty,
    #[error("Use the expected date format.")]
    DateSyntax,
    #[error("Enter a valid Gregorian date.")]
    InvalidDate,
    #[error("Use a date separator other than a digit or whitespace.")]
    InvalidDateSeparator,
    #[error("Enter a start and end date separated by an en dash.")]
    RangeSyntax,
    #[error("Use the expected time format.")]
    TimeSyntax,
    #[error("Enter a valid time.")]
    InvalidTime,
    #[error("Enter a recognized morning or afternoon label.")]
    InvalidMeridiem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateOrder {
    YearMonthDay,
    MonthDayYear,
    DayMonthYear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateFormatSpec {
    order: DateOrder,
    separator: char,
}

impl Default for DateFormatSpec {
    fn default() -> Self {
        Self::ISO
    }
}

impl DateFormatSpec {
    pub const ISO: Self = Self {
        order: DateOrder::YearMonthDay,
        separator: '-',
    };
    pub const MDY: Self = Self {
        order: DateOrder::MonthDayYear,
        separator: '/',
    };
    pub const DMY: Self = Self {
        order: DateOrder::DayMonthYear,
        separator: '/',
    };

    pub fn new(order: DateOrder, separator: char) -> Result<Self, DateTimeParseError> {
        if separator.is_numeric() || separator.is_whitespace() || separator.is_control() {
            return Err(DateTimeParseError::InvalidDateSeparator);
        }
        Ok(Self { order, separator })
    }

    pub fn order(self) -> DateOrder {
        self.order
    }

    pub fn separator(self) -> char {
        self.separator
    }

    pub fn format(self, date: Date) -> SmolStr {
        let (year, month, day, sep) = (date.year(), date.month(), date.day(), self.separator);
        let year = format_year(year);
        match self.order {
            DateOrder::YearMonthDay => format_smolstr!("{year}{sep}{month:02}{sep}{day:02}"),
            DateOrder::MonthDayYear => format_smolstr!("{month:02}{sep}{day:02}{sep}{year}"),
            DateOrder::DayMonthYear => format_smolstr!("{day:02}{sep}{month:02}{sep}{year}"),
        }
    }

    /// Accepts one or two ASCII digits for month and day and a four-digit, optionally negative year.
    /// ISO also accepts signed, six-digit expanded years.
    pub fn parse(self, text: &str) -> Result<Date, DateTimeParseError> {
        use DateTimeParseError::{DateSyntax, Empty, InvalidDate};
        let text = text.trim();
        if text.is_empty() {
            return Err(Empty);
        }
        let sep = self.separator;
        let (year, month, day) = match self.order {
            DateOrder::YearMonthDay => {
                let (head, day) = text.rsplit_once(sep).ok_or(DateSyntax)?;
                let (year, month) = head.rsplit_once(sep).ok_or(DateSyntax)?;
                (year, month, day)
            }
            order => {
                let (first, rest) = text.split_once(sep).ok_or(DateSyntax)?;
                let (second, year) = rest.split_once(sep).ok_or(DateSyntax)?;
                if order == DateOrder::MonthDayYear {
                    (year, first, second)
                } else {
                    (year, second, first)
                }
            }
        };
        let digits = year.strip_prefix('-').unwrap_or(year);
        let expanded =
            self == Self::ISO && matches!(year.as_bytes(), [b'+' | b'-', ..]) && year.len() == 7;
        let digits = if expanded { &year[1..] } else { digits };
        if (!expanded && digits.len() != 4) || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(DateSyntax);
        }
        if expanded && year == "-000000" {
            return Err(InvalidDate);
        }
        let year = year.parse().map_err(|_| InvalidDate)?;
        let month = small_number(month).ok_or(DateSyntax)?;
        let day = small_number(day).ok_or(DateSyntax)?;
        Date::new(year, month, day).map_err(|_| InvalidDate)
    }

    pub fn format_range(self, range: DateRange) -> SmolStr {
        format_smolstr!(
            "{}{RANGE_SEPARATOR}{}",
            self.format(range.start()),
            self.format(range.end())
        )
    }

    pub fn parse_range(self, text: &str) -> Result<DateRange, DateTimeParseError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(DateTimeParseError::Empty);
        }
        let (start, end) = [RANGE_SEPARATOR, " - ", ".."]
            .into_iter()
            .find_map(|separator| text.split_once(separator))
            .ok_or(DateTimeParseError::RangeSyntax)?;
        Ok(DateRange::new(self.parse(start)?, self.parse(end)?))
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum HourCycle {
    #[default]
    Hour24,
    Hour12,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TimeFormatSpec {
    pub hour_cycle: HourCycle,
    pub show_seconds: bool,
}

impl TimeFormatSpec {
    pub fn format(self, time: Time, labels: &CalendarLocaleLabels) -> SmolStr {
        let hour = self.display_hour(time);
        let minute = time.minute();
        let clock = if self.show_seconds {
            format_smolstr!("{hour:02}:{minute:02}:{:02}", time.second())
        } else {
            format_smolstr!("{hour:02}:{minute:02}")
        };
        match self.hour_cycle {
            HourCycle::Hour24 => clock,
            HourCycle::Hour12 => format_smolstr!("{clock} {}", labels.meridiem(time.hour() >= 12)),
        }
    }

    pub fn parse(
        self,
        text: &str,
        labels: &CalendarLocaleLabels,
    ) -> Result<Time, DateTimeParseError> {
        use DateTimeParseError::{Empty, InvalidMeridiem, InvalidTime, TimeSyntax};
        let text = text.trim();
        if text.is_empty() {
            return Err(Empty);
        }
        let (clock, pm) = match self.hour_cycle {
            HourCycle::Hour24 => (text, None),
            HourCycle::Hour12 => {
                let (clock, meridiem) = text
                    .split_once(char::is_whitespace)
                    .ok_or(InvalidMeridiem)?;
                let meridiem = meridiem.trim();
                let pm = match (
                    meridiem.eq_ignore_ascii_case(labels.am.trim()),
                    meridiem.eq_ignore_ascii_case(labels.pm.trim()),
                ) {
                    (true, false) => false,
                    (false, true) => true,
                    _ => return Err(InvalidMeridiem),
                };
                (clock, Some(pm))
            }
        };
        let mut fields = clock.split(':');
        let mut hour = fields.next().and_then(small_number).ok_or(TimeSyntax)?;
        let minute = fields.next().and_then(small_number).ok_or(TimeSyntax)?;
        let second = if self.show_seconds {
            fields.next().and_then(small_number).ok_or(TimeSyntax)?
        } else {
            0
        };
        if fields.next().is_some() {
            return Err(TimeSyntax);
        }
        if let Some(pm) = pm {
            if !(1..=12).contains(&hour) {
                return Err(InvalidTime);
            }
            hour = to_24_hour(hour, pm);
        }
        Time::new(hour, minute, second, 0).map_err(|_| InvalidTime)
    }

    pub(crate) fn display_hour(self, time: Time) -> i8 {
        match self.hour_cycle {
            HourCycle::Hour24 => time.hour(),
            HourCycle::Hour12 => (time.hour() + 11) % 12 + 1,
        }
    }
}

/// Weekday labels are in Monday-first order and month labels are in January-first order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarLocaleLabels {
    pub weekdays_short: [SmolStr; 7],
    pub weekdays_full: [SmolStr; 7],
    pub months: [SmolStr; 12],
    pub am: SmolStr,
    pub pm: SmolStr,
    /// Gregorian era abbreviations in BCE, CE order.
    pub eras: [SmolStr; 2],
    pub first_day_of_week: Weekday,
}

impl Default for CalendarLocaleLabels {
    fn default() -> Self {
        Self::for_locale("en-US")
    }
}

impl CalendarLocaleLabels {
    /// Looks up Gregorian labels for the locale's primary language, with `en-US` fallback.
    pub fn for_locale(locale: &str) -> Self {
        let data = CalendarData::for_locale(locale);
        Self {
            weekdays_short: data.weekdays_short.map(SmolStr::new_static),
            weekdays_full: data.weekdays_full.map(SmolStr::new_static),
            months: data.months.map(SmolStr::new_static),
            am: SmolStr::new_static(data.am),
            pm: SmolStr::new_static(data.pm),
            eras: data.eras.map(SmolStr::new_static),
            first_day_of_week: Weekday::Monday.wrapping_add(i32::from(data.first_day_of_week)),
        }
    }

    pub fn weekday_short(&self, weekday: Weekday) -> &str {
        &self.weekdays_short[weekday.to_monday_zero_offset() as usize]
    }

    pub fn weekday_full(&self, weekday: Weekday) -> &str {
        &self.weekdays_full[weekday.to_monday_zero_offset() as usize]
    }

    pub fn month_name(&self, date: Date) -> &str {
        &self.months[(date.month() - 1) as usize]
    }

    pub fn meridiem(&self, pm: bool) -> &str {
        if pm { &self.pm } else { &self.am }
    }

    /// Era abbreviation for an astronomical year, where year zero is 1 BCE.
    pub fn era(&self, year: i16) -> &str {
        &self.eras[usize::from(year > 0)]
    }

    pub fn month_label(&self, date: Date) -> SmolStr {
        format_smolstr!("{} {}", self.month_name(date), format_year(date.year()))
    }

    pub fn date_label(&self, date: Date) -> SmolStr {
        format_smolstr!(
            "{}, {} {}, {}",
            self.weekday_full(date.weekday()),
            self.month_name(date),
            date.day(),
            format_year(date.year())
        )
    }
}

pub(crate) fn to_24_hour(hour: i8, pm: bool) -> i8 {
    hour % 12 + if pm { 12 } else { 0 }
}

pub(crate) fn format_year(year: i16) -> SmolStr {
    if year < 0 {
        format_smolstr!("-{:04}", year.unsigned_abs())
    } else {
        format_smolstr!("{year:04}")
    }
}

fn small_number(text: &str) -> Option<i8> {
    if (1..=2).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit()) {
        text.parse().ok()
    } else {
        None
    }
}
