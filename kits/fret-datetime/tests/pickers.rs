use std::num::NonZeroU16;

use fret_core::{
    EditPhase, Modifiers,
    input::{KeyCode, NavDirection},
};
use fret_datetime::{
    CalendarOptions, CalendarSelection, CalendarSelectionMode, CalendarState, Date, DateConstraint,
    DateFilter, DateFormatSpec, DatePickerError, DatePickerState, DatePickerValidation, DateRange,
    DateTimeParseError, HourCycle, PickerUpdate, RangeDisabledPolicy, Time, TimeFormatSpec,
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
        DatePickerValidation::Invalid(DatePickerError::Parse(DateTimeParseError::InvalidDate))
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
fn alt_down_opens_escape_rolls_back_and_blur_commits_or_reverts() {
    let mut picker = date_picker();
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    let begin = picker.handle_key(&KeyCode::Arrow(NavDirection::Down), alt);
    let begin = begin.edits().next().unwrap();
    assert_eq!(begin.phase, EditPhase::Begin);
    assert!(picker.is_open());
    let live = picker.input("02/22/2024").edits().next().unwrap();
    assert_eq!((live.tx, live.phase), (begin.tx, EditPhase::Live));
    let cancel = picker.handle_key(&KeyCode::Escape, Modifiers::default());
    let cancel = cancel.edits().next().unwrap();
    assert_eq!(
        (cancel.tx, cancel.phase, cancel.value),
        (begin.tx, EditPhase::Cancel, begin.baseline)
    );
    assert_eq!(picker.value(), picker.calendar().selection());
    assert_eq!(picker.draft(), "02/20/2024");
    assert!(!picker.is_open());
    assert!(!picker.cancel().handled);

    picker.input("bad");
    assert_eq!(phases(picker.blur()), [EditPhase::Cancel]);
    assert_eq!(picker.draft(), "02/20/2024");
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
        [EditPhase::Commit]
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
    assert_eq!(phases(picker.cancel()), [EditPhase::Cancel]);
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
    assert_eq!(picker.draft(), "02/25/2024");
}

#[test]
fn date_picker_range_is_one_transaction_and_rejects_blocked_interiors() {
    let (start, end) = (date(21), date(24));
    let calendar = CalendarState::new(
        start,
        CalendarOptions {
            selection_mode: CalendarSelectionMode::Range,
            constraint: DateConstraint {
                range_disabled_policy: RangeDisabledPolicy::RejectCrossing,
                filter: Some(DateFilter::Set([date(25)].into())),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let mut picker = DatePickerState::new(calendar, DateFormatSpec::ISO);
    let begin = picker.open_calendar().edits().next().unwrap();
    let live = picker.click_date(end).edits().next().unwrap();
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
        DatePickerValidation::Invalid(DatePickerError::IncompleteRange)
    );
    assert!(phases(picker.click_date(date(26))).is_empty());
    picker.hover_date(Some(start));
    assert!(
        picker
            .calendar()
            .grid()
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
        DatePickerValidation::Invalid(DatePickerError::RangeUnavailable)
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
    picker.handle_key(
        &KeyCode::Arrow(NavDirection::Left),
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
