use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use fret_core::{
    Modifiers,
    input::{KeyCode, NavDirection},
};
use fret_datetime::{
    CalendarKeyAction, CalendarLocaleLabels, CalendarOptions, CalendarSelection,
    CalendarSelectionMode, CalendarState, Date, DateConstraint, DateFilter, DateFormatSpec,
    DateOrder, DateRange, DateTimeParseError, HourCycle, Time, TimeFormatSpec, WeekStart, Weekday,
};

fn date(year: i16, month: i8, day: i8) -> Date {
    Date::new(year, month, day).unwrap()
}

#[test]
fn gregorian_grid_and_paging_clamp_at_february_in_century_and_leap_years() {
    for (year, last_day) in [(1900, 28), (2000, 29), (2024, 29), (2025, 28)] {
        let mut calendar = CalendarState::new(date(year, 1, 31), CalendarOptions::default());
        let target = date(year, 2, last_day);
        assert_eq!(
            calendar.handle_key(&KeyCode::PageDown, Modifiers::default(), false),
            CalendarKeyAction::FocusMoved(target)
        );
        let grid = calendar.month_grids().next().unwrap();
        assert_eq!(grid.cells().len(), 42);
        let february: Vec<_> = grid
            .cells()
            .iter()
            .flatten()
            .filter(|cell| cell.in_current_month)
            .map(|cell| cell.date)
            .collect();
        assert_eq!(february.len(), last_day as usize);
        assert_eq!(february.last(), Some(&target));
    }

    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    let mut calendar = CalendarState::new(date(2024, 2, 29), CalendarOptions::default());
    assert_eq!(
        calendar.handle_key(&KeyCode::PageDown, shift, false),
        CalendarKeyAction::FocusMoved(date(2025, 2, 28))
    );
    calendar.focus_date(date(2024, 2, 29));
    calendar.handle_key(&KeyCode::PageUp, shift, false);
    assert_eq!(calendar.focused_date(), date(2023, 2, 28));
    calendar.focus_date(date(2024, 12, 31));
    calendar.navigate_months(1);
    assert_eq!(calendar.focused_date(), date(2025, 1, 31));
    calendar.navigate_months(-12);
    assert_eq!(calendar.focused_date(), date(2024, 1, 31));
}

#[test]
fn exact_rows_respect_week_start_and_injected_today() {
    let february = date(2021, 2, 1);
    for (weekday, first, rows) in [
        (Weekday::Monday, february, 4),
        (Weekday::Sunday, date(2021, 1, 31), 5),
        (Weekday::Wednesday, date(2021, 1, 27), 5),
    ] {
        let mut calendar = CalendarState::new(
            february,
            CalendarOptions {
                week_start: WeekStart(weekday),
                fixed_weeks: false,
                ..Default::default()
            },
        );
        let grid = calendar.month_grids().next().unwrap();
        assert_eq!(grid.rows().len(), rows);
        assert_eq!(grid.cells()[0].unwrap().date, first);
        assert!(grid.cells().iter().flatten().all(|cell| !cell.is_today));
        calendar.set_today(Some(first));
        assert_eq!(
            calendar
                .month_grids()
                .next()
                .unwrap()
                .cells()
                .iter()
                .flatten()
                .filter(|cell| cell.is_today)
                .map(|cell| cell.date)
                .collect::<Vec<_>>(),
            [first]
        );
        calendar.set_today(Some(date(2020, 1, 1)));
        assert!(
            calendar
                .month_grids()
                .next()
                .unwrap()
                .cells()
                .iter()
                .flatten()
                .all(|cell| !cell.is_today)
        );
    }
}

#[test]
fn civil_limits_keep_real_dates_in_their_columns() {
    for (edge, key) in [(Date::MIN, KeyCode::PageUp), (Date::MAX, KeyCode::PageDown)] {
        let mut calendar = CalendarState::new(
            edge,
            CalendarOptions {
                week_start: WeekStart(Weekday::Thursday),
                ..Default::default()
            },
        );
        assert_eq!(
            calendar.handle_key(&key, Modifiers::default(), false),
            CalendarKeyAction::Unchanged
        );
        assert_eq!(calendar.focused_date(), edge);
        let grid = calendar.month_grids().next().unwrap();
        assert_eq!(grid.cells().len(), 42);
        assert!(grid.cells().iter().any(Option::is_none));
        let weekdays: Vec<_> = grid.week_start().weekdays().collect();
        for (col, cell) in grid.rows().flat_map(|row| row.iter().enumerate()) {
            if let Some(cell) = cell {
                assert_eq!(cell.date.weekday(), weekdays[col]);
            }
        }
        let days: Vec<_> = grid
            .cells()
            .iter()
            .flatten()
            .map(|cell| cell.date)
            .collect();
        assert!(
            days.windows(2)
                .all(|pair| pair[0].tomorrow().ok() == Some(pair[1]))
        );
    }
}

#[test]
fn keyboard_navigation_moves_in_two_dimensions_and_skips_disabled_dates() {
    use KeyCode::{Arrow, End, Enter, Home, Space};
    use NavDirection::{Down, Left, Right, Up};

    let mut calendar = CalendarState::new(
        date(2024, 4, 10),
        CalendarOptions {
            constraint: DateConstraint {
                filter: Some(DateFilter::Set(
                    [date(2024, 4, 8), date(2024, 4, 11), date(2024, 4, 19)].into(),
                )),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    for (key, rtl, expected) in [
        (Arrow(Right), false, date(2024, 4, 12)),
        (Arrow(Right), true, date(2024, 4, 10)),
        (Arrow(Left), true, date(2024, 4, 12)),
        (Arrow(Down), false, date(2024, 4, 26)),
        (Arrow(Up), false, date(2024, 4, 12)),
        (Home, true, date(2024, 4, 9)),
        (End, true, date(2024, 4, 14)),
    ] {
        assert_eq!(
            calendar.handle_key(&key, Modifiers::default(), rtl),
            CalendarKeyAction::FocusMoved(expected)
        );
    }
    assert_eq!(
        calendar.handle_key(&Space, Modifiers::default(), false),
        CalendarKeyAction::SelectionChanged(CalendarSelection::Single(date(2024, 4, 14)))
    );
    assert_eq!(
        calendar.click_date(date(2024, 4, 8)),
        CalendarKeyAction::Unchanged
    );

    let checks = Arc::new(AtomicUsize::new(0));
    let counter = checks.clone();
    let mut blocked = CalendarState::new(
        date(2024, 4, 10),
        CalendarOptions {
            constraint: DateConstraint {
                filter: Some(DateFilter::Predicate(Arc::new(move |_| {
                    counter.fetch_add(1, Ordering::Relaxed);
                    true
                }))),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    checks.store(0, Ordering::Relaxed);
    assert_eq!(
        blocked.handle_key(&Enter, Modifiers::default(), false),
        CalendarKeyAction::Unchanged
    );
    assert!(checks.load(Ordering::Relaxed) <= 42);
}

#[test]
fn confirm_uses_the_projected_active_day_and_keeps_the_displayed_month() {
    let january = date(2024, 1, 15);
    let march = date(2024, 3, 1);
    let mut calendar = CalendarState::new(
        january,
        CalendarOptions {
            constraint: DateConstraint {
                min_date: Some(march),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    for key in [KeyCode::Enter, KeyCode::NumpadEnter, KeyCode::Space] {
        assert_eq!(
            calendar.handle_key(&key, Modifiers::default(), false),
            CalendarKeyAction::Unchanged
        );
        assert_eq!(calendar.month(), january.first_of_month());
        assert_eq!(calendar.focused_date(), january);
        assert_eq!(calendar.selection(), CalendarSelection::Empty);
    }
    calendar.navigate_months(1);
    assert_eq!(calendar.month(), date(2024, 2, 1));
    assert_eq!(calendar.month_grids().next().unwrap().active_date(), None);
    calendar.navigate_months(1);
    let visible = calendar
        .month_grids()
        .next()
        .unwrap()
        .active_date()
        .unwrap();
    assert_eq!(visible, date(2024, 3, 15));
    assert_eq!(
        calendar.handle_key(&KeyCode::Enter, Modifiers::default(), false),
        CalendarKeyAction::SelectionChanged(CalendarSelection::Single(visible))
    );

    let april = date(2024, 4, 30);
    let may = date(2024, 5, 5);
    let mut calendar = CalendarState::new(april, CalendarOptions::default());
    assert_eq!(
        calendar.handle_key(&KeyCode::End, Modifiers::default(), false),
        CalendarKeyAction::FocusMoved(may)
    );
    assert_eq!(
        calendar.month_grids().next().unwrap().active_date(),
        Some(may)
    );
    assert_eq!(
        calendar.handle_key(&KeyCode::Enter, Modifiers::default(), false),
        CalendarKeyAction::SelectionChanged(CalendarSelection::Single(may))
    );
    assert_eq!(calendar.month(), april.first_of_month());
}

#[test]
fn range_preview_and_commit_share_disabled_and_endpoint_rules() {
    let (start, blocked, end) = (date(2024, 2, 27), date(2024, 2, 29), date(2024, 3, 1));
    let range = DateRange::new(end, start);
    assert_eq!((range.start(), range.end()), (start, end));
    for filter in [
        DateFilter::Set([blocked].into()),
        DateFilter::Predicate(Arc::new(move |date| date == blocked)),
    ] {
        for exclude_disabled in [false, true] {
            let mut calendar = CalendarState::new(
                end,
                CalendarOptions {
                    selection_mode: CalendarSelectionMode::Range,
                    constraint: DateConstraint {
                        min_date: Some(start),
                        max_date: Some(end),
                        filter: Some(filter.clone()),
                        exclude_disabled,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            );
            assert_eq!(
                calendar.click_date(end),
                CalendarKeyAction::SelectionChanged(CalendarSelection::RangePending(end))
            );
            assert_eq!(calendar.click_date(blocked), CalendarKeyAction::Unchanged);
            calendar.hover_date(Some(start));
            let grid = calendar.month_grids().next().unwrap();
            let cell = grid
                .cells()
                .iter()
                .flatten()
                .find(|cell| cell.date == blocked)
                .unwrap();
            assert!(cell.is_disabled);
            let across = !exclude_disabled;
            assert_eq!(cell.is_in_preview_range, across);
            let endpoint = grid
                .cells()
                .iter()
                .flatten()
                .find(|cell| cell.date == start)
                .unwrap();
            assert_eq!(
                (endpoint.is_disabled, endpoint.is_in_preview_range),
                (!across, across)
            );
            calendar.focus_date(start);
            assert_eq!(
                calendar.month_grids().next().unwrap().active_date(),
                across.then_some(start)
            );
            if !across {
                assert_eq!(
                    calendar.handle_key(&KeyCode::Enter, Modifiers::default(), false),
                    CalendarKeyAction::Unchanged
                );
                assert_eq!(calendar.selection(), CalendarSelection::RangePending(end));
            }
            assert_eq!(
                calendar.click_date(start),
                if across {
                    CalendarKeyAction::SelectionChanged(CalendarSelection::Range(range))
                } else {
                    CalendarKeyAction::Unchanged
                }
            );
            if across {
                let grid = calendar.month_grids().next().unwrap();
                for cell in grid
                    .cells()
                    .iter()
                    .flatten()
                    .filter(|cell| range.contains(cell.date))
                {
                    assert!(cell.is_in_range && cell.is_selected && !cell.is_in_preview_range);
                    assert_eq!(cell.is_range_start, cell.date == start);
                    assert_eq!(cell.is_range_end, cell.date == end);
                }
            } else {
                assert_eq!(calendar.selection(), CalendarSelection::RangePending(end));
            }
        }
    }
}

#[test]
fn range_arrows_skip_invalid_endpoints_across_months() {
    let anchor = date(2024, 2, 28);
    let short = date(2024, 2, 29);
    let blocked = date(2024, 3, 1);
    let endpoint = date(2024, 3, 2);
    let mut calendar = CalendarState::new(
        anchor,
        CalendarOptions {
            selection_mode: CalendarSelectionMode::Range,
            constraint: DateConstraint {
                min_span: Some(2),
                max_span: Some(3),
                filter: Some(DateFilter::Set([blocked].into())),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let pending = CalendarSelection::RangePending(anchor);
    assert_eq!(
        calendar.click_date(anchor),
        CalendarKeyAction::SelectionChanged(pending)
    );
    let grid = calendar.month_grids().next().unwrap();
    for excluded in [short, blocked] {
        assert!(
            grid.cells()
                .iter()
                .flatten()
                .any(|cell| cell.date == excluded && cell.is_disabled)
        );
    }

    let right = KeyCode::Arrow(NavDirection::Right);
    for (key, action) in [
        (right.clone(), CalendarKeyAction::FocusMoved(endpoint)),
        (right, CalendarKeyAction::Unchanged),
        (KeyCode::End, CalendarKeyAction::Unchanged),
    ] {
        assert_eq!(
            calendar.handle_key(&key, Modifiers::default(), false),
            action
        );
        assert_eq!(calendar.month(), blocked);
        assert_eq!(
            calendar.month_grids().next().unwrap().active_date(),
            Some(endpoint)
        );
        assert_eq!(calendar.selection(), pending);
    }
    assert_eq!(
        calendar.handle_key(&KeyCode::Enter, Modifiers::default(), false),
        CalendarKeyAction::SelectionChanged(CalendarSelection::Range(DateRange::new(
            anchor, endpoint
        )))
    );
}

#[test]
fn range_arrows_cross_long_minimum_spans_without_losing_the_weekday_stride() {
    let anchor = date(2024, 2, 28);
    let mut calendar = CalendarState::new(
        anchor,
        CalendarOptions {
            selection_mode: CalendarSelectionMode::Range,
            constraint: DateConstraint {
                min_span: Some(400),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    assert!(calendar.set_selection(CalendarSelection::RangePending(anchor)));

    let before = date(2023, 1, 18);
    let after = date(2025, 4, 9);
    for (direction, target) in [(NavDirection::Down, after), (NavDirection::Up, before)] {
        assert_eq!(
            calendar.handle_key(&KeyCode::Arrow(direction), Modifiers::default(), false),
            CalendarKeyAction::FocusMoved(target)
        );
        assert_eq!(target.weekday(), anchor.weekday());
        assert_eq!(
            calendar.month_grids().next().unwrap().active_date(),
            Some(target)
        );
    }
    assert_eq!(
        calendar.handle_key(&KeyCode::Enter, Modifiers::default(), false),
        CalendarKeyAction::SelectionChanged(CalendarSelection::Range(DateRange::new(
            anchor, before
        )))
    );
}

#[test]
fn range_arrows_keep_the_active_endpoint_when_extension_crosses_a_disabled_day() {
    let anchor = date(2024, 4, 10);
    let endpoint = date(2024, 4, 24);
    let across = date(2024, 5, 1);
    let mut calendar = CalendarState::new(
        anchor,
        CalendarOptions {
            selection_mode: CalendarSelectionMode::Range,
            constraint: DateConstraint {
                min_span: Some(8),
                max_span: Some(21),
                filter: Some(DateFilter::Set([date(2024, 4, 25)].into())),
                exclude_disabled: true,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    assert!(calendar.set_selection(CalendarSelection::RangePending(anchor)));
    assert!(calendar.options().constraint.allows(across));
    let down = KeyCode::Arrow(NavDirection::Down);
    assert_eq!(
        calendar.handle_key(&down, Modifiers::default(), false),
        CalendarKeyAction::FocusMoved(endpoint)
    );
    assert_eq!(
        calendar.handle_key(&down, Modifiers::default(), false),
        CalendarKeyAction::Unchanged
    );
    let grid = calendar.month_grids().next().unwrap();
    assert!(
        grid.cells()
            .iter()
            .flatten()
            .any(|cell| cell.date == across && cell.is_disabled)
    );
    assert_eq!(grid.active_date(), Some(endpoint));
    assert_eq!(
        calendar.selection(),
        CalendarSelection::RangePending(anchor)
    );
}

#[test]
fn range_projection_can_use_an_interval_query_across_the_civil_domain() {
    let barrier = date(0, 1, 1);
    let calls = Arc::new(AtomicUsize::new(0));
    let queries = calls.clone();
    let mut calendar = CalendarState::new(
        Date::MIN,
        CalendarOptions {
            selection_mode: CalendarSelectionMode::Range,
            constraint: DateConstraint {
                filter: Some(DateFilter::Interval(Arc::new(move |range| {
                    queries.fetch_add(1, Ordering::Relaxed);
                    range.contains(barrier)
                }))),
                exclude_disabled: true,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    calendar.click_date(Date::MIN);
    calls.store(0, Ordering::Relaxed);
    calendar.focus_date(Date::MAX);
    let grid = calendar.month_grids().next().unwrap();
    assert!(grid.cells().iter().flatten().all(|cell| cell.is_disabled));
    assert_eq!(grid.active_date(), None);
    assert!(calls.load(Ordering::Relaxed) <= 45);
}

#[test]
fn civil_formats_round_trip_and_reject_malformed_input() {
    let leap = date(2024, 2, 29);
    let custom = DateFormatSpec::new(DateOrder::DayMonthYear, '年').unwrap();
    for (spec, formatted) in [
        (DateFormatSpec::ISO, "2024-02-29"),
        (DateFormatSpec::MDY, "02/29/2024"),
        (DateFormatSpec::DMY, "29/02/2024"),
        (custom, "29年02年2024"),
    ] {
        assert_eq!(spec.format(leap), formatted);
        assert_eq!(spec.parse(formatted), Ok(leap));
        for date in [Date::MIN, Date::MAX, Date::ZERO] {
            assert_eq!(spec.parse(&spec.format(date)), Ok(date));
        }
        let range = DateRange::new(Date::MIN, leap);
        assert_eq!(spec.parse_range(&spec.format_range(range)), Ok(range));
    }
    assert_eq!(
        DateFormatSpec::ISO.parse("2025-02-29"),
        Err(DateTimeParseError::InvalidDate)
    );
    assert_eq!(
        DateFormatSpec::ISO.parse(" "),
        Err(DateTimeParseError::Empty)
    );
    for malformed in ["2024-🙂-29", "２０２４-02-29", "2024-02-�", "2024-2-29-01"] {
        assert_eq!(
            DateFormatSpec::ISO.parse(malformed),
            Err(DateTimeParseError::DateSyntax)
        );
    }
    for (input, expected) in [
        ("-002024-03-10", date(-2024, 3, 10)),
        ("+002024-03-10", date(2024, 3, 10)),
        ("-009999-01-01", Date::MIN),
    ] {
        assert_eq!(DateFormatSpec::ISO.parse(input), Ok(expected));
    }
    for input in ["-02024-03-10", "+2024-03-10", "002024-03-10"] {
        assert_eq!(
            DateFormatSpec::ISO.parse(input),
            Err(DateTimeParseError::DateSyntax)
        );
    }
    assert_eq!(
        DateFormatSpec::ISO.parse("-010000-03-10"),
        Err(DateTimeParseError::InvalidDate)
    );
    assert_eq!(
        DateFormatSpec::ISO.parse("-000000-03-10"),
        Err(DateTimeParseError::InvalidDate)
    );
    assert_eq!(
        DateFormatSpec::new(DateOrder::YearMonthDay, '9'),
        Err(DateTimeParseError::InvalidDateSeparator)
    );
}

#[test]
fn time_formats_resolve_noon_midnight_and_custom_meridiems() {
    let labels = CalendarLocaleLabels {
        am: "上午".into(),
        pm: "下午".into(),
        ..Default::default()
    };
    let format = TimeFormatSpec {
        hour_cycle: HourCycle::Hour12,
        show_seconds: true,
    };
    for (input, hour) in [
        ("12:07:06 上午", 0),
        ("12:07:06 下午", 12),
        ("01:07:06 下午", 13),
    ] {
        let time = Time::new(hour, 7, 6, 0).unwrap();
        assert_eq!(format.parse(input, &labels), Ok(time));
        assert_eq!(format.format(time, &labels), input);
    }
    assert_eq!(
        format.parse("00:00:00 上午", &labels),
        Err(DateTimeParseError::InvalidTime)
    );
    assert_eq!(
        format.parse("12:00:00 �", &labels),
        Err(DateTimeParseError::InvalidMeridiem)
    );
    let format = TimeFormatSpec::default();
    assert_eq!(
        format.parse("23:59", &labels),
        Time::new(23, 59, 0, 0).map_err(|_| DateTimeParseError::InvalidTime)
    );
    assert_eq!(
        format.parse("24:00", &labels),
        Err(DateTimeParseError::InvalidTime)
    );
    assert_eq!(
        format.parse("12:00:00", &labels),
        Err(DateTimeParseError::TimeSyntax)
    );
}

#[test]
fn compact_calendar_labels_resolve_locale_and_week_start() {
    let english = CalendarLocaleLabels::for_locale("en-US");
    assert_eq!(english, CalendarLocaleLabels::default());
    assert_eq!(english.weekday_full(Weekday::Monday), "Monday");
    assert_eq!(english.first_day_of_week, Weekday::Sunday);
    assert_eq!(english.era(1), "AD");
    assert_eq!(english.era(0), "BC");
    assert_eq!(CalendarLocaleLabels::for_locale("unknown"), english);

    let cases = [
        ("en-US", "Mon", "January", "AD", Weekday::Sunday),
        #[cfg(feature = "locale-zh-cn")]
        ("zh_CN", "周一", "一月", "公元", Weekday::Monday),
        #[cfg(feature = "locale-ja-jp")]
        ("ja-JP", "月", "1月", "西暦", Weekday::Sunday),
        #[cfg(feature = "locale-de-de")]
        ("de", "Mo.", "Januar", "n. Chr.", Weekday::Monday),
        #[cfg(feature = "locale-fr-fr")]
        ("fr-FR", "lun.", "janvier", "ap. J.-C.", Weekday::Monday),
        #[cfg(feature = "locale-es-es")]
        ("es-ES", "lun", "enero", "d. C.", Weekday::Monday),
        #[cfg(feature = "locale-ar-eg")]
        ("ar-EG", "الاثنين", "يناير", "م", Weekday::Saturday),
    ];
    for (locale, monday, january, era, first_day) in cases {
        let labels = CalendarLocaleLabels::for_locale(locale);
        let new_year = date(2024, 1, 1);
        assert_eq!(labels.weekday_short(Weekday::Monday), monday);
        assert_eq!(labels.month_name(new_year), january);
        assert_eq!(labels.era(2024), era);
        assert_eq!(labels.first_day_of_week, first_day);
        let options = CalendarOptions::for_locale(locale);
        assert_eq!(options.week_start, WeekStart(first_day));
        let calendar = CalendarState::new(new_year, options);
        assert_eq!(
            calendar.month_grids().next().unwrap().cells()[0]
                .unwrap()
                .date
                .weekday(),
            first_day
        );
    }
    #[cfg(not(feature = "locale-zh-cn"))]
    assert_eq!(CalendarLocaleLabels::for_locale("zh-CN"), english);
}

#[test]
fn two_month_pages_keep_one_focus_and_fit_at_civil_edges() {
    use KeyCode::{Arrow, PageDown, PageUp};
    let mut calendar = CalendarState::new(
        date(2024, 1, 31),
        CalendarOptions {
            number_of_months: 2,
            paged_navigation: true,
            ..Default::default()
        },
    );
    let months = |calendar: &CalendarState| {
        calendar
            .month_grids()
            .map(|grid| grid.month())
            .collect::<Vec<_>>()
    };
    assert_eq!(months(&calendar), [date(2024, 1, 1), date(2024, 2, 1)]);
    for (key, focus, first) in [
        (
            Arrow(NavDirection::Right),
            date(2024, 2, 1),
            date(2024, 1, 1),
        ),
        (PageDown, date(2024, 4, 1), date(2024, 3, 1)),
        (
            Arrow(NavDirection::Left),
            date(2024, 3, 31),
            date(2024, 3, 1),
        ),
        (PageUp, date(2024, 1, 31), date(2024, 1, 1)),
    ] {
        assert_eq!(
            calendar.handle_key(&key, Modifiers::default(), false),
            CalendarKeyAction::FocusMoved(focus)
        );
        assert_eq!(calendar.month(), first);
        let active: Vec<_> = calendar
            .month_grids()
            .filter_map(|grid| {
                assert_eq!(grid.rows().len(), 6);
                grid.active_date()
            })
            .collect();
        assert_eq!(active, [focus]);
    }
    calendar.focus_date(Date::MAX);
    assert_eq!(calendar.last_month(), Date::MAX.first_of_month());
    assert_eq!(calendar.month_grids().len(), 2);
    assert!(!calendar.can_navigate_page(true, false));
    calendar.focus_date(Date::MIN);
    assert_eq!(calendar.month(), Date::MIN);
    assert!(!calendar.can_navigate_page(false, false));
    assert_eq!(
        CalendarState::new(
            Date::MIN,
            CalendarOptions {
                number_of_months: 0,
                ..Default::default()
            }
        )
        .month_grids()
        .len(),
        1
    );

    let mut sliding = CalendarState::new(
        date(2024, 1, 31),
        CalendarOptions {
            number_of_months: 2,
            ..Default::default()
        },
    );
    sliding.navigate_page(true, false);
    assert_eq!(months(&sliding), [date(2024, 2, 1), date(2024, 3, 1)]);
    assert_eq!(sliding.focused_date(), date(2024, 2, 29));
}

#[test]
fn dual_month_range_paging_keeps_a_valid_visible_endpoint() {
    use KeyCode::{PageDown, PageUp};
    for (key, start, endpoint, new_page, min_date, max_date) in [
        (
            PageDown,
            date(2024, 1, 15),
            date(2024, 2, 29),
            date(2024, 3, 1),
            None,
            Some(date(2024, 3, 5)),
        ),
        (
            PageUp,
            date(2024, 3, 15),
            date(2024, 3, 1),
            date(2024, 1, 1),
            Some(date(2024, 2, 1)),
            None,
        ),
    ] {
        let mut calendar = CalendarState::new(
            start,
            CalendarOptions {
                selection_mode: CalendarSelectionMode::Range,
                number_of_months: 2,
                paged_navigation: true,
                constraint: DateConstraint {
                    min_date,
                    max_date,
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        assert_eq!(
            calendar.click_date(endpoint),
            CalendarKeyAction::SelectionChanged(CalendarSelection::RangePending(endpoint))
        );
        assert_eq!(
            calendar.handle_key(&key, Modifiers::default(), false),
            CalendarKeyAction::FocusMoved(endpoint)
        );
        assert_eq!(calendar.month(), new_page);
        assert_eq!(
            calendar
                .month_grids()
                .filter_map(|grid| grid.active_date())
                .collect::<Vec<_>>(),
            [endpoint]
        );
    }
}

#[test]
fn drilldown_grid_pages_decades_and_preserves_the_day_where_possible() {
    use KeyCode::{Arrow, End, Enter, Home, PageDown};
    use fret_datetime::CalendarView;
    let mut calendar = CalendarState::new(date(2024, 2, 29), CalendarOptions::default());
    assert_eq!(
        calendar.drill_up(),
        CalendarKeyAction::ViewChanged(CalendarView::Month)
    );
    assert_eq!(calendar.periods().count(), 12);
    assert_eq!(
        calendar.drill_up(),
        CalendarKeyAction::ViewChanged(CalendarView::Year)
    );
    calendar.handle_key(&PageDown, Modifiers::default(), false);
    assert_eq!(calendar.decade(), 2030);
    assert_eq!(calendar.focused_date(), date(2034, 2, 28));
    calendar.handle_key(&Arrow(NavDirection::Down), Modifiers::default(), false);
    assert_eq!(calendar.focused_date(), date(2038, 2, 28));
    calendar.handle_key(&Home, Modifiers::default(), false);
    assert_eq!(calendar.focused_date().year(), 2037);
    calendar.handle_key(&End, Modifiers::default(), false);
    assert_eq!(calendar.focused_date().year(), 2040);
    assert_eq!(
        calendar.handle_key(&Enter, Modifiers::default(), false),
        CalendarKeyAction::ViewChanged(CalendarView::Month)
    );
    calendar.handle_key(&Arrow(NavDirection::Left), Modifiers::default(), true);
    assert_eq!(calendar.focused_date(), date(2040, 3, 28));
    assert_eq!(
        calendar.handle_key(&Enter, Modifiers::default(), false),
        CalendarKeyAction::ViewChanged(CalendarView::Day)
    );
    assert_eq!(calendar.month(), date(2040, 3, 1));
    assert_eq!(calendar.selection(), CalendarSelection::Empty);
    assert_eq!(
        calendar.handle_key(&Enter, Modifiers::default(), false),
        CalendarKeyAction::SelectionChanged(CalendarSelection::Single(date(2040, 3, 28)))
    );

    let mut edge = CalendarState::new(Date::MIN, CalendarOptions::default());
    edge.set_view(CalendarView::Year);
    assert!(!edge.can_navigate_page(false, false));
    assert!(edge.periods().all(|period| period.date >= Date::MIN));
    edge.handle_key(&End, Modifiers::default(), false);
    edge.handle_key(&Home, Modifiers::default(), false);
    assert_eq!(edge.focused_date(), Date::MIN);
}

#[test]
fn span_limits_apply_to_hover_click_and_validated_ranges_across_months() {
    use fret_datetime::DateValidationError;
    let (anchor, valid, short, blocked, far) = (
        date(2024, 2, 28),
        date(2024, 3, 2),
        date(2024, 2, 29),
        date(2024, 3, 3),
        date(2024, 3, 5),
    );
    let mut calendar = CalendarState::new(
        anchor,
        CalendarOptions {
            number_of_months: 2,
            selection_mode: CalendarSelectionMode::Range,
            constraint: DateConstraint {
                min_span: Some(2),
                max_span: Some(5),
                exclude_disabled: true,
                filter: Some(DateFilter::Set([blocked].into())),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    calendar.click_date(anchor);
    for (date, error) in [
        (short, DateValidationError::InvalidRangeSpan),
        (far, DateValidationError::InvalidRangeSpan),
        (blocked, DateValidationError::DisabledDate),
        (
            blocked.tomorrow().unwrap(),
            DateValidationError::DisabledDate,
        ),
    ] {
        assert_eq!(
            calendar
                .options()
                .constraint
                .validate_date_range(DateRange::new(anchor, date)),
            Err(error)
        );
        calendar.hover_date(Some(date));
        assert!(
            calendar
                .month_grids()
                .flat_map(|grid| grid.cells().to_vec())
                .flatten()
                .filter(|cell| cell.date == date)
                .all(|cell| cell.is_disabled && !cell.is_in_preview_range)
        );
        assert_eq!(calendar.click_date(date), CalendarKeyAction::Unchanged);
        assert_eq!(
            calendar.selection(),
            CalendarSelection::RangePending(anchor)
        );
    }
    calendar.hover_date(Some(valid));
    assert!(
        calendar
            .month_grids()
            .flat_map(|grid| grid.cells().to_vec())
            .flatten()
            .any(|cell| cell.date == valid && cell.is_in_preview_range && !cell.is_disabled)
    );
    let range = DateRange::new(valid, anchor);
    assert_eq!(range.span(), 3);
    assert_eq!(
        calendar.click_date(valid),
        CalendarKeyAction::SelectionChanged(CalendarSelection::Range(range))
    );
    assert_eq!(calendar.month(), anchor.first_of_month());
}
