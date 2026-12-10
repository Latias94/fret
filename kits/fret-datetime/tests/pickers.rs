use std::num::NonZeroU16;

use fret_core::{
    EditPhase, Modifiers,
    input::{KeyCode, NavDirection},
};
use fret_datetime::{
    CalendarOptions, CalendarSelection, CalendarSelectionMode, CalendarState, Date, DateConstraint,
    DateFilter, DateFormatSpec, DatePickerState, DatePickerValidation, DateRange,
    DateTimeParseError, DateValidationError, HourCycle, PickerUpdate, Time, TimeFormatSpec,
    TimePickerError, TimePickerOptions, TimePickerState, TimeSegment, TimeStepPolicy,
};

fn date(day: i8) -> Date {
    Date::new(2024, 2, day).unwrap()
}

fn time(hour: i8, minute: i8, second: i8) -> Time {
    Time::new(hour, minute, second, 0).unwrap()
}

fn date_picker() -> DatePickerState {
    let mut calendar = CalendarState::new(date(20), CalendarOptions::default());
    assert!(calendar.set_selection(CalendarSelection::Single(date(20))));
    DatePickerState::new(calendar, DateFormatSpec::MDY)
}

fn phases<T: Copy>(update: PickerUpdate<T>) -> Vec<EditPhase> {
    update.edits().map(|edit| edit.phase).collect()
}

#[test]
fn date_picker_preserves_raw_draft_during_late_punish_and_early_forgive() {
    let mut picker = date_picker();
    picker.focus();
    let first = picker.input("02/");
    assert_eq!(phases(first), [EditPhase::Begin]);
    let tx = first.edits().next().unwrap().tx;
    assert_eq!(picker.validation(), DatePickerValidation::Valid);
    assert_eq!(picker.draft(), "02/");
    assert!(phases(picker.handle_key(&KeyCode::Enter, Modifiers::default())).is_empty());
    assert!(matches!(
        picker.validation(),
        DatePickerValidation::Invalid(_)
    ));

    picker.input("02/29/2025");
    assert_eq!(
        picker.validation(),
        DatePickerValidation::Invalid(DateValidationError::InvalidFormat(
            DateTimeParseError::InvalidDate
        ))
    );
    let next = picker.input(" 2/29/2024 ");
    assert_eq!(picker.draft(), " 2/29/2024 ");
    assert_eq!(picker.validation(), DatePickerValidation::Valid);
    assert_eq!(
        next.edits().next().unwrap().value,
        CalendarSelection::Single(date(29))
    );
    assert_eq!(
        picker.calendar().selection(),
        CalendarSelection::Single(date(29))
    );

    let commit = picker.handle_key(&KeyCode::Enter, Modifiers::default());
    let terminal = commit.edits().next().unwrap();
    assert_eq!(
        (terminal.tx, terminal.phase, terminal.baseline),
        (tx, EditPhase::Commit, CalendarSelection::Single(date(20)))
    );
    assert_eq!(picker.draft(), "02/29/2024");
    assert_eq!(picker.value(), CalendarSelection::Single(date(29)));
    assert!(!picker.edit_session().is_active());
}

#[test]
fn alt_down_opens_escape_reverts_and_blur_preserves_invalid_text() {
    let mut picker = date_picker();
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    let opened = picker.handle_key(&KeyCode::Arrow(NavDirection::Down), alt);
    assert!(opened.handled);
    assert_eq!(opened.edits().count(), 0);
    assert!(picker.is_open());
    let [begin, live]: [_; 2] = picker
        .input("02/22/2024")
        .edits()
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert_eq!(
        (begin.phase, live.tx, live.phase),
        (EditPhase::Begin, begin.tx, EditPhase::Live)
    );
    let cancel = picker.handle_key(&KeyCode::Escape, Modifiers::default());
    let cancel = cancel.edits().next().unwrap();
    assert_eq!(
        (cancel.tx, cancel.phase, cancel.value),
        (live.tx, EditPhase::Cancel, live.baseline)
    );
    assert_eq!(picker.value(), picker.calendar().selection());
    assert_eq!(picker.draft(), "02/20/2024");
    assert!(!picker.is_open());
    assert!(!picker.revert().handled);

    picker.input("bad");
    assert_eq!(phases(picker.blur()), [EditPhase::Cancel]);
    assert_eq!(picker.draft(), "bad");
    assert!(matches!(
        picker.validation(),
        DatePickerValidation::Invalid(_)
    ));
    picker.input("2/21/2024");
    assert_eq!(phases(picker.blur()), [EditPhase::Commit]);
    assert_eq!(picker.draft(), "02/21/2024");
    picker.open_calendar();
    picker.handle_calendar_key(
        &KeyCode::Arrow(NavDirection::Right),
        Modifiers::default(),
        false,
    );
    assert_eq!(
        phases(picker.handle_calendar_key(&KeyCode::Enter, Modifiers::default(), false)),
        [EditPhase::Begin, EditPhase::Commit]
    );
    assert_eq!(picker.value(), CalendarSelection::Single(date(22)));
    assert!(!picker.is_open());
}

#[test]
fn paste_composition_and_authoritative_sync_preserve_local_editor_ownership() {
    let mut picker = date_picker();
    picker.begin_composition();
    assert!(phases(picker.input("２０２４")).is_empty());
    picker.cancel_composition();
    assert_eq!(picker.draft(), "02/20/2024");
    assert!(!picker.edit_session().is_active());
    assert!(phases(picker.blur()).is_empty());

    assert_eq!(
        phases(picker.paste("\u{2003}2024-02-29\n")),
        [EditPhase::Begin, EditPhase::Live]
    );
    assert_eq!(picker.draft(), "02/29/2024");
    picker.begin_composition();
    let malformed = String::from_utf16_lossy(&[0xd800]);
    let interim = format!("02/{malformed}");
    assert!(phases(picker.input(&interim)).is_empty());
    assert_eq!(picker.draft(), interim);
    assert!(!picker.commit().handled);
    let external_value = CalendarSelection::Single(date(24));
    let replacement = picker.sync_external(external_value).unwrap();
    assert_eq!(phases(replacement), [EditPhase::Cancel]);
    assert_eq!(picker.value(), external_value);
    assert_eq!(picker.calendar().selection(), external_value);
    assert_eq!(picker.draft(), interim);
    assert!(picker.is_composing());

    let composition = picker.commit_composition("2/23/2024");
    assert_eq!(phases(composition), [EditPhase::Begin, EditPhase::Live]);
    let begin = composition.edits().next().unwrap();
    assert_eq!(begin.baseline, external_value);
    assert_eq!(picker.draft(), "2/23/2024");
    assert_eq!(phases(picker.revert()), [EditPhase::Cancel]);
    assert_eq!(picker.draft(), "02/24/2024");
    assert!(!picker.commit_composition("2/22/2024").handled);

    picker.input(" 2/");
    picker.begin_composition();
    picker.input(&malformed);
    picker.cancel_composition();
    assert_eq!(picker.draft(), " 2/");
    let newest = CalendarSelection::Single(date(25));
    assert_eq!(
        phases(picker.sync_external(newest).unwrap()),
        [EditPhase::Cancel]
    );
    assert_eq!(picker.draft(), " 2/");
    assert_eq!(picker.value(), newest);
    picker.paste(" 2/🙂 ");
    assert_eq!(picker.draft(), " 2/🙂 ");
    picker.blur();
    assert_eq!(picker.draft(), " 2/🙂 ");
}

#[test]
fn date_picker_range_is_one_transaction_and_rejects_blocked_interiors() {
    let (start, end) = (date(21), date(24));
    let calendar = CalendarState::new(
        start,
        CalendarOptions {
            selection_mode: CalendarSelectionMode::Range,
            constraint: DateConstraint {
                exclude_disabled: true,
                filter: Some(DateFilter::Set([date(25)].into())),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let mut picker = DatePickerState::new(calendar, DateFormatSpec::ISO);
    let opened = picker.open_calendar();
    assert!(opened.handled);
    assert_eq!(opened.edits().count(), 0);
    let [begin, live]: [_; 2] = picker
        .click_date(end)
        .edits()
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert_eq!(begin.phase, EditPhase::Begin);
    assert_eq!(
        (live.tx, live.phase, live.value),
        (
            begin.tx,
            EditPhase::Live,
            CalendarSelection::RangePending(end)
        )
    );
    assert!(phases(picker.commit()).is_empty());
    assert_eq!(
        picker.validation(),
        DatePickerValidation::Invalid(DateValidationError::IncompleteRange)
    );
    assert!(phases(picker.click_date(date(26))).is_empty());
    picker.hover_date(Some(start));
    assert!(
        picker
            .calendar()
            .month_grids()
            .next()
            .unwrap()
            .cells()
            .iter()
            .flatten()
            .any(|cell| cell.date == start && cell.is_in_preview_range)
    );
    let commit = picker.click_date(start).edits().next().unwrap();
    assert_eq!((commit.tx, commit.phase), (begin.tx, EditPhase::Commit));
    assert_eq!(
        picker.value(),
        CalendarSelection::Range(DateRange::new(start, end))
    );
    assert_eq!(picker.draft(), "2024-02-21 – 2024-02-24");
    assert!(!picker.is_open());

    picker.input("2024-02-24 .. 2024-02-26");
    picker.commit();
    assert_eq!(
        picker.validation(),
        DatePickerValidation::Invalid(DateValidationError::DisabledDate)
    );
    picker.input("2024-02-23 - 2024-02-22");
    assert_eq!(picker.validation(), DatePickerValidation::Valid);
    assert_eq!(phases(picker.commit()), [EditPhase::Commit]);
    assert_eq!(picker.draft(), "2024-02-22 – 2024-02-23");
}

#[test]
fn date_picker_pastes_expanded_iso_into_a_local_format() {
    let mut picker = date_picker();
    let day = Date::new(-2024, 3, 10).unwrap();
    assert_eq!(
        phases(picker.paste("-002024-03-10")),
        [EditPhase::Begin, EditPhase::Live]
    );
    assert_eq!(picker.draft(), "03/10/-2024");
    assert_eq!(phases(picker.commit()), [EditPhase::Commit]);
    assert_eq!(picker.value(), CalendarSelection::Single(day));
}

#[test]
fn time_picker_edits_24_hour_digits_in_one_transaction_and_cancels() {
    let mut picker = TimePickerState::new(time(9, 7, 0), TimePickerOptions::default()).unwrap();
    let start = picker.handle_key(&KeyCode::Character("1".into()), Modifiers::default(), false);
    assert_eq!(phases(start), [EditPhase::Begin, EditPhase::Live]);
    let tx = start.edits().next().unwrap().tx;
    let next = picker.handle_key(&KeyCode::Numpad4, Modifiers::default(), false);
    assert_eq!(next.edits().next().unwrap().tx, tx);
    assert_eq!(picker.displayed(), time(14, 7, 0));
    assert_eq!(picker.value(), time(9, 7, 0));
    // Clock digits stay left-to-right (`HH:MM`) in RTL, so ArrowRight moves from Hour to Minute.
    picker.handle_key(
        &KeyCode::Arrow(NavDirection::Right),
        Modifiers::default(),
        true,
    );
    assert_eq!(picker.active_segment(), TimeSegment::Minute);
    picker.input_digit(5);
    picker.input_digit(8);
    assert_eq!(picker.displayed(), time(14, 58, 0));
    let cancel = picker.handle_key(&KeyCode::Escape, Modifiers::default(), false);
    let cancel = cancel.edits().next().unwrap();
    assert_eq!(
        (cancel.tx, cancel.phase, cancel.value),
        (tx, EditPhase::Cancel, time(9, 7, 0))
    );
    assert_eq!(picker.displayed(), time(9, 7, 0));
    assert!(!picker.cancel().handled);
}

#[test]
fn time_picker_12_hour_digits_and_meridiem_handle_midnight_and_noon() {
    let mut picker = TimePickerState::new(
        time(9, 5, 27),
        TimePickerOptions {
            format: TimeFormatSpec {
                hour_cycle: HourCycle::Hour12,
                show_seconds: true,
            },
            ..Default::default()
        },
    )
    .unwrap();
    picker.input_digit(1);
    picker.input_digit(2);
    assert_eq!(picker.displayed(), time(0, 5, 27));
    picker.handle_key(&KeyCode::Character("p".into()), Modifiers::default(), false);
    assert_eq!(picker.displayed(), time(12, 5, 27));
    picker.set_active_segment(TimeSegment::Second);
    picker.input_digit(0);
    picker.input_digit(8);
    assert_eq!(picker.displayed(), time(12, 5, 8));
    assert_eq!(
        picker.segment_value(TimeSegment::Meridiem).unwrap().text,
        "PM"
    );
    assert_eq!(
        phases(picker.handle_key(&KeyCode::Enter, Modifiers::default(), false)),
        [EditPhase::Commit]
    );
    assert_eq!(picker.value(), time(12, 5, 8));
    picker.handle_key(&KeyCode::Character("A".into()), Modifiers::default(), false);
    assert_eq!(phases(picker.blur()), [EditPhase::Commit]);
    assert_eq!(picker.value(), time(0, 5, 8));
}

#[test]
fn bounded_hour_digit_pairs_preserve_the_other_fields_of_the_original_time() {
    for hour_cycle in [HourCycle::Hour24, HourCycle::Hour12] {
        let original = Time::new(13, 42, 37, 123).unwrap();
        let mut picker = TimePickerState::new(
            original,
            TimePickerOptions {
                format: TimeFormatSpec {
                    hour_cycle,
                    show_seconds: true,
                },
                min_time: Some(time(9, 15, 0)),
                max_time: Some(time(18, 59, 0)),
                ..Default::default()
            },
        )
        .unwrap();
        let first = if hour_cycle == HourCycle::Hour24 {
            1
        } else {
            0
        };
        picker.input_digit(first);
        picker.input_digit(if hour_cycle == HourCycle::Hour24 {
            4
        } else {
            2
        });
        assert_eq!(
            picker.displayed(),
            original.with().hour(14).build().unwrap()
        );
    }
}

#[test]
fn time_picker_steps_wrap_or_clamp_and_projects_bounded_slots() {
    let min = time(9, 12, 0);
    let max = time(10, 2, 0);
    for policy in [TimeStepPolicy::Wrap, TimeStepPolicy::Clamp] {
        let mut picker = TimePickerState::new(
            time(11, 15, 0),
            TimePickerOptions {
                min_time: Some(min),
                max_time: Some(max),
                step_minutes: 15,
                step_policy: policy,
                slot_interval_minutes: NonZeroU16::new(15),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(picker.value(), max);
        assert!(picker.set_active_segment(TimeSegment::Minute));
        picker.handle_key(
            &KeyCode::Arrow(NavDirection::Up),
            Modifiers::default(),
            false,
        );
        let wraps = policy == TimeStepPolicy::Wrap;
        assert_eq!(picker.displayed(), if wraps { min } else { max });
        picker.handle_key(
            &KeyCode::Arrow(NavDirection::Down),
            Modifiers::default(),
            false,
        );
        assert_eq!(picker.displayed(), if wraps { max } else { time(9, 47, 0) });
        assert_eq!(
            picker.slots().map(|slot| slot.time).collect::<Vec<_>>(),
            [
                time(9, 15, 0),
                time(9, 30, 0),
                time(9, 45, 0),
                time(10, 0, 0)
            ]
        );
        assert!(!picker.select_slot(time(9, 16, 0)).handled);
        assert_eq!(
            phases(picker.select_slot(time(9, 30, 0))),
            [EditPhase::Commit]
        );
        assert_eq!(picker.value(), time(9, 30, 0));
        picker.set_segment_value(TimeSegment::Hour, 5);
        assert_eq!(picker.displayed(), min);
        assert_eq!(
            phases(picker.sync_external(time(10, 59, 0))),
            [EditPhase::Cancel]
        );
        assert_eq!(picker.value(), max);
    }

    let mut midnight = TimePickerState::new(
        time(23, 59, 57),
        TimePickerOptions {
            format: TimeFormatSpec {
                show_seconds: true,
                ..Default::default()
            },
            step_seconds: 5,
            step_policy: TimeStepPolicy::Wrap,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(midnight.set_active_segment(TimeSegment::Second));
    midnight.step(true);
    assert_eq!(midnight.displayed(), time(0, 0, 2));
    midnight.step(false);
    assert_eq!(midnight.displayed(), time(23, 59, 57));

    assert!(matches!(
        TimePickerState::new(
            min,
            TimePickerOptions {
                min_time: Some(max),
                max_time: Some(min),
                ..Default::default()
            }
        ),
        Err(TimePickerError::InvertedBounds)
    ));
}

#[test]
fn blur_keeps_structured_range_errors_until_correction_or_explicit_revert() {
    let mut picker = DatePickerState::new(
        CalendarState::new(
            date(21),
            CalendarOptions {
                selection_mode: CalendarSelectionMode::Range,
                constraint: DateConstraint {
                    min_date: Some(date(20)),
                    min_span: Some(2),
                    max_span: Some(5),
                    exclude_disabled: true,
                    filter: Some(DateFilter::Set([date(25)].into())),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
        DateFormatSpec::ISO,
    );
    let accepted = CalendarSelection::Range(DateRange::new(date(21), date(23)));
    picker.sync_external(accepted).unwrap();
    for (text, error) in [
        ("2024-02-19 .. 2024-02-22", DateValidationError::OutOfRange),
        (
            "2024-02-21 .. 2024-02-22",
            DateValidationError::InvalidRangeSpan,
        ),
        (
            "2024-02-23 .. 2024-02-26",
            DateValidationError::DisabledDate,
        ),
    ] {
        picker.input(text);
        assert_eq!(phases(picker.blur()), [EditPhase::Cancel]);
        assert!(phases(picker.blur()).is_empty());
        assert_eq!(picker.draft(), text);
        assert_eq!(picker.validation(), DatePickerValidation::Invalid(error));
        assert_eq!(picker.value(), accepted);
        picker.sync_external(accepted).unwrap();
        assert_eq!(picker.draft(), text);
        assert!(picker.revert().handled);
        assert_eq!(picker.draft(), "2024-02-21 – 2024-02-23");
    }
}

#[test]
fn segmented_date_entry_validates_leap_days_and_preserves_empty_segments() {
    use fret_datetime::{
        DateFieldOptions, DateFieldState,
        DateSegment::{Day, Month, Year},
    };
    let options = DateFieldOptions {
        format: DateFormatSpec::DMY,
        wrap: true,
        ..Default::default()
    };
    let mut field = DateFieldState::new(None, date(29), options).unwrap();
    assert_eq!(field.segments(), &[Day, Month, Year]);
    assert_eq!(field.segment_value(Day).text, "dd");
    assert_eq!(phases(field.input_digit(2)), [EditPhase::Begin]);
    field.input_digit(9);
    assert_eq!(field.active_segment(), Month);
    field.input_digit(0);
    field.input_digit(2);
    assert_eq!(field.active_segment(), Year);
    for digit in [2, 0, 2, 4] {
        field.input_digit(digit);
    }
    assert_eq!(field.displayed(), Some(date(29)));
    assert_eq!(phases(field.commit()), [EditPhase::Commit]);
    assert_eq!(field.value(), Some(date(29)));
    let key = |key| (key, Modifiers::default(), false);
    let (backspace, modifiers, rtl) = key(KeyCode::Backspace);
    field.handle_key(&backspace, modifiers, rtl);
    assert_eq!(field.segment_value(Year).value, None);
    assert_eq!(field.segment_value(Year).text, "yyyy");
    assert!(phases(field.blur()).is_empty());
    assert!(field.validation().is_some());
    assert_eq!(field.value(), Some(date(29)));
    assert_eq!(phases(field.revert()), [EditPhase::Cancel]);
    field.handle_key(&KeyCode::Arrow(NavDirection::Up), modifiers, rtl);
    assert_eq!(field.displayed(), Some(Date::new(2025, 2, 28).unwrap()));
    field.set_active_segment(Day);
    field.handle_key(&KeyCode::Arrow(NavDirection::Up), modifiers, rtl);
    assert_eq!(field.segment_value(Day).value, Some(1));
    field.handle_key(&KeyCode::Arrow(NavDirection::Left), modifiers, true);
    assert_eq!(field.active_segment(), Month);
    field.sync_external(Some(Date::MIN)).unwrap();
    field.set_active_segment(Year);
    field.handle_key(&KeyCode::Arrow(NavDirection::Down), modifiers, rtl);
    assert_eq!(field.segment_value(Year).value, Some(Date::MAX.year()));
}

#[test]
fn composite_coordinates_three_editors_in_one_civil_transaction() {
    use fret_core::ChangeReason;
    use fret_datetime::{DateFieldOptions, DateSegment, DateTimePickerState};
    let baseline = date(20).to_datetime(time(12, 34, 56));
    let mut state = DateTimePickerState::new(
        baseline,
        DateFieldOptions::default(),
        CalendarOptions::default(),
        TimePickerOptions::default(),
    )
    .unwrap();
    let mods = Modifiers::default();
    state.set_active_date_segment(DateSegment::Day);
    let edit = state.handle_date_key(&KeyCode::Arrow(NavDirection::Up), mods, false);
    let [begin, day]: [_; 2] = edit.edits().collect::<Vec<_>>().try_into().unwrap();
    assert_eq!(
        (begin.phase, day.phase, day.value),
        (
            EditPhase::Begin,
            EditPhase::Live,
            date(21).to_datetime(baseline.time())
        )
    );
    assert_eq!(
        state.calendar().selection(),
        CalendarSelection::Single(date(21))
    );
    state.set_active_time_segment(TimeSegment::Minute);
    let edit = state.handle_time_key(&KeyCode::Arrow(NavDirection::Up), mods, false);
    assert!(
        edit.edits()
            .all(|edit| edit.tx == begin.tx && edit.phase == EditPhase::Live)
    );
    let selection = state.click_date(date(29)).edits().next().unwrap();
    assert_eq!(selection.tx, begin.tx);
    assert_eq!(state.date_field().displayed(), Some(date(29)));
    assert_eq!(state.value(), baseline);
    assert!(!state.date_field().edit_session().is_active());
    assert!(!state.time_picker().edit_session().is_active());
    let commit = state.blur().edits().next().unwrap();
    assert_eq!(
        (commit.tx, commit.phase, commit.baseline),
        (begin.tx, EditPhase::Commit, baseline)
    );
    let value = date(29).to_datetime(time(12, 35, 56));
    assert_eq!(
        commit.proposal(ChangeReason::Blur).value().as_str(),
        Some("2024-02-29T12:35:56")
    );
    assert_eq!(state.value(), value);
    state.handle_date_key(&KeyCode::Backspace, mods, false);
    assert_eq!(state.displayed(), None);
    assert!(phases(state.commit()).is_empty());
    assert!(state.validation().is_some());
    assert_eq!(
        phases(state.handle_time_key(&KeyCode::Escape, mods, false)),
        [EditPhase::Cancel]
    );
    assert_eq!(state.displayed(), Some(value));
    assert_eq!(state.validation(), None);
}

#[test]
fn typing_zero_zero_on_month_or_day_stays_on_segment_and_resets_digits() {
    use fret_datetime::{DateFieldOptions, DateFieldState, DateSegment};

    let mut field = DateFieldState::new(None, date(15), DateFieldOptions::default()).unwrap();
    field.set_active_segment(DateSegment::Month);

    // Typing `0` then `0` is out of `1..=12`, so the field must keep focus on Month and reset digits.
    assert!(field.input_digit(0).handled);
    assert_eq!(field.active_segment(), DateSegment::Month);
    assert!(field.input_digit(0).handled);
    assert_eq!(
        field.active_segment(),
        DateSegment::Month,
        "invalid `00` must not silently advance away from Month"
    );
    assert_eq!(field.segment_value(DateSegment::Month).value, None);

    // Subsequent valid entry (`0` then `9`) should immediately succeed and advance to Day.
    assert!(field.input_digit(0).handled);
    assert!(field.input_digit(9).handled);
    assert_eq!(field.segment_value(DateSegment::Month).value, Some(9));
    assert_eq!(field.active_segment(), DateSegment::Day);

    // Same guard on Day (`1..=30` for September): `00` stays on Day, then `28` commits and stays on last segment.
    assert!(field.input_digit(0).handled);
    assert!(field.input_digit(0).handled);
    assert_eq!(field.active_segment(), DateSegment::Day);
    assert_eq!(field.segment_value(DateSegment::Day).value, None);
    assert!(field.input_digit(2).handled);
    assert!(field.input_digit(8).handled);
    assert_eq!(field.segment_value(DateSegment::Day).value, Some(28));
}

#[test]
fn time_picker_rtl_arrows_follow_visual_ltr_digits_with_leading_meridiem() {
    let mods = Modifiers::default();
    let left = KeyCode::Arrow(NavDirection::Left);
    let right = KeyCode::Arrow(NavDirection::Right);

    // 12-hour RTL renders visually as `AM 09:30`: [Meridiem, Hour, Minute].
    let mut clock12 = TimePickerState::new(
        time(9, 30, 0),
        TimePickerOptions {
            format: TimeFormatSpec {
                hour_cycle: HourCycle::Hour12,
                show_seconds: false,
            },
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(clock12.active_segment(), TimeSegment::Hour);
    clock12.handle_key(&left, mods, true);
    assert_eq!(clock12.active_segment(), TimeSegment::Meridiem);
    clock12.handle_key(&left, mods, true);
    assert_eq!(clock12.active_segment(), TimeSegment::Meridiem);
    clock12.handle_key(&right, mods, true);
    assert_eq!(clock12.active_segment(), TimeSegment::Hour);
    clock12.handle_key(&right, mods, true);
    assert_eq!(clock12.active_segment(), TimeSegment::Minute);
    clock12.handle_key(&right, mods, true);
    assert_eq!(clock12.active_segment(), TimeSegment::Minute);

    // 24-hour RTL renders visually as `09:30:15`: [Hour, Minute, Second].
    let mut clock24 = TimePickerState::new(
        time(9, 30, 15),
        TimePickerOptions {
            format: TimeFormatSpec {
                hour_cycle: HourCycle::Hour24,
                show_seconds: true,
            },
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(clock24.active_segment(), TimeSegment::Hour);
    clock24.handle_key(&right, mods, true);
    assert_eq!(clock24.active_segment(), TimeSegment::Minute);
    clock24.handle_key(&right, mods, true);
    assert_eq!(clock24.active_segment(), TimeSegment::Second);
    clock24.handle_key(&left, mods, true);
    assert_eq!(clock24.active_segment(), TimeSegment::Minute);
}
