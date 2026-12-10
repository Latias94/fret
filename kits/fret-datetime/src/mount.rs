//! Retained part descriptors and read-only data projections for `@fret(1)` skins.

use std::sync::{Mutex, PoisonError};

use fret_base::{
    ControlMetadata, ControlProjector, MountedParts, PartId, PartPlacement, Projection,
    ProjectionSpec, WriteOutcome,
};
use fret_core::{
    FocusMode, KeyStroke, NodeId, NodeKind, OccupantId, PseudoState, SeatId, TransactionId, UiTree,
    behaviors::{DismissAttempt, DismissReason, Interaction},
    input::{ControlKeys, KeyCode, NavDirection},
    semantics::{
        ControlSemantics, SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole,
    },
};
use fret_data::{
    DataStore, PathId, UiValue,
    patch::{CustomTagSpec, InstanceId, MountDelta, MountedBlueprint},
    schema::PartSpec,
};
use fret_render::Rect;
use smol_str::SmolStr;

use crate::{
    CalendarCell, CalendarKeyAction, CalendarLocaleLabels, CalendarPeriod, CalendarSelection,
    CalendarSelectionMode, CalendarState, CalendarView, Date, DateFieldState, DateFormatSpec,
    DatePickerState, DatePickerValidation, DateSegment, DateTime, DateTimePickerError,
    DateTimePickerState, DateValidationError, MonthGrid, PickerEditKey, PickerUpdate, Time,
    TimePickerState, TimeSegment, calendar::MAX_WEEKS_PER_MONTH, date_picker::format_selection,
    format::format_year, semantics,
};

const GRID: PartId = PartId("grid");
const ROW: PartId = PartId("week");
const CELL: PartId = PartId("day");
const DRILL_UP: PartId = PartId("drill-up");
const YEAR: PartId = PartId("year");
const MONTH: PartId = PartId("month");
const DATE_DAY: PartId = PartId("date-day");
const ERROR: PartId = PartId("error");
const DATE_ERROR: PartId = PartId("date-error");
const TIME_ERROR: PartId = PartId("time-error");
const INPUT: PartId = PartId("input");
const DIALOG: PartId = PartId("dialog");
const TRIGGER: PartId = PartId("trigger");
const HOUR: PartId = PartId("hour");
const MINUTE: PartId = PartId("minute");
const SECOND: PartId = PartId("second");
const MERIDIEM: PartId = PartId("meridiem");
const PREVIOUS_MONTH: PartId = PartId("previous-month");
const NEXT_MONTH: PartId = PartId("next-month");
const PREVIOUS_YEAR: PartId = PartId("previous-year");
const NEXT_YEAR: PartId = PartId("next-year");
const NAVIGATION: [(PartId, bool, bool, &str); 4] = [
    (PREVIOUS_MONTH, false, false, "Previous month"),
    (NEXT_MONTH, true, false, "Next month"),
    (PREVIOUS_YEAR, false, true, "Previous year"),
    (NEXT_YEAR, true, true, "Next year"),
];
const DATE_PARTS: [(DateSegment, PartId); 3] = [
    (DateSegment::Year, YEAR),
    (DateSegment::Month, MONTH),
    (DateSegment::Day, DATE_DAY),
];
const TIME_PARTS: [(TimeSegment, PartId); 4] = [
    (TimeSegment::Hour, HOUR),
    (TimeSegment::Minute, MINUTE),
    (TimeSegment::Second, SECOND),
    (TimeSegment::Meridiem, MERIDIEM),
];
const CALENDAR_KEYS: ControlKeys = ControlKeys::HORIZONTAL
    .union(ControlKeys::VERTICAL)
    .union(ControlKeys::EDGES)
    .union(ControlKeys::PAGE)
    .union(ControlKeys::ENTER)
    .union(ControlKeys::SPACE);
const TEXT_KEYS: ControlKeys = ControlKeys::ALT_DOWN
    .union(ControlKeys::ENTER)
    .union(ControlKeys::EDITING)
    .union(ControlKeys::PRESERVE_SHIFT);
const TIME_KEYS: ControlKeys = ControlKeys::HORIZONTAL
    .union(ControlKeys::VERTICAL)
    .union(ControlKeys::EDGES)
    .union(ControlKeys::ENTER)
    .union(ControlKeys::TYPEAHEAD);

const DATE_KEYS: ControlKeys = TIME_KEYS.union(ControlKeys::EDITING);
const CALENDAR_RULES: [ProjectionSpec; 8] = [
    rule(Some(GRID), SemanticsRole::Grid, PseudoState::empty(), &[]),
    rule(Some(ROW), SemanticsRole::Row, PseudoState::empty(), &[]),
    rule(
        Some(CELL),
        SemanticsRole::GridCell,
        semantics::CELL_STATES,
        &[
            "data-disabled",
            "data-today",
            "data-outside",
            "data-range-start",
            "data-range-end",
            "data-in-range",
            "data-preview",
            "data-focused",
        ],
    ),
    nav_rule(PREVIOUS_MONTH),
    nav_rule(NEXT_MONTH),
    nav_rule(PREVIOUS_YEAR),
    nav_rule(NEXT_YEAR),
    nav_rule(DRILL_UP),
];
const DATE_RULES: &[ProjectionSpec] = &[
    rule(
        Some(INPUT),
        SemanticsRole::ComboBox,
        semantics::DATE_INPUT_STATES,
        &["data-state", "data-invalid"],
    ),
    rule(
        Some(DIALOG),
        SemanticsRole::Dialog,
        PseudoState::empty(),
        &["data-state"],
    ),
    rule(
        Some(TRIGGER),
        SemanticsRole::Button,
        PseudoState::OPEN,
        &["data-state"],
    ),
];
const TIME_RULES: &[ProjectionSpec] = &[
    rule(None, SemanticsRole::Group, PseudoState::empty(), &[]),
    segment_rule(HOUR),
    segment_rule(MINUTE),
    segment_rule(SECOND),
    segment_rule(MERIDIEM),
];

const CALENDAR_PARTS: [PartSpec; 8] = [
    required_part(GRID),
    PartSpec::optional(ROW.0).with_placement(PartPlacement::DescendantOf(GRID.0)),
    PartSpec::optional(CELL.0).with_placement(PartPlacement::DescendantOf(ROW.0)),
    optional_part(PREVIOUS_MONTH),
    optional_part(NEXT_MONTH),
    optional_part(PREVIOUS_YEAR),
    optional_part(NEXT_YEAR),
    optional_part(DRILL_UP),
];
const GROUP_RULE: ProjectionSpec = rule(None, SemanticsRole::Group, PseudoState::INVALID, &[]);
const DATE_FIELD_PARTS: [PartSpec; 4] = [
    required_part(YEAR),
    required_part(MONTH),
    required_part(DATE_DAY),
    optional_part(ERROR),
];
const DATE_FIELD_RULES: [ProjectionSpec; 3] = [
    segment_rule(YEAR),
    segment_rule(MONTH),
    segment_rule(DATE_DAY),
];
const TIME_PICKER_PARTS: [PartSpec; 4] = [
    required_part(HOUR),
    required_part(MINUTE),
    optional_part(SECOND),
    optional_part(MERIDIEM),
];

pub const CALENDAR_TAG: CustomTagSpec = CustomTagSpec::new("calendar", &[])
    .with_parts(&CALENDAR_PARTS)
    .with_control_metadata(&[], &CALENDAR_RULES)
    .with_control_behavior(ControlMetadata {
        focus_owner: Some(GRID),
        active_descendant_target: Some(CELL),
        keyed_parts: &[ROW, CELL],
        ..ControlMetadata::EMPTY
    })
    .with_projected_contract("fret-datetime", 1);

pub const DATE_PICKER_TAG: CustomTagSpec = CustomTagSpec::new("date_picker", &[])
    .with_parts(&[
        required_part(INPUT),
        optional_part(DIALOG),
        optional_part(TRIGGER),
    ])
    .with_control_metadata(&[], DATE_RULES)
    .with_control_behavior(ControlMetadata {
        focus_owner: Some(INPUT),
        ..ControlMetadata::EMPTY
    })
    .with_projected_contract("fret-datetime", 1);

pub const TIME_PICKER_TAG: CustomTagSpec = CustomTagSpec::new("time_picker", &[])
    .with_parts(&TIME_PICKER_PARTS)
    .with_control_metadata(&[], TIME_RULES)
    .with_control_behavior(ControlMetadata {
        focus_owner: Some(HOUR),
        ..ControlMetadata::EMPTY
    })
    .with_projected_contract("fret-datetime", 1);

pub const DATE_FIELD_TAG: CustomTagSpec = CustomTagSpec::new("date_field", &[])
    .with_parts(&DATE_FIELD_PARTS)
    .with_control_metadata(
        &[],
        &[
            GROUP_RULE,
            DATE_FIELD_RULES[0],
            DATE_FIELD_RULES[1],
            DATE_FIELD_RULES[2],
        ],
    )
    .with_control_behavior(ControlMetadata {
        focus_owner: Some(YEAR),
        ..ControlMetadata::EMPTY
    })
    .with_projected_contract("fret-datetime", 1);

const DATE_TIME_PICKER_RULES: [ProjectionSpec; 16] = [
    GROUP_RULE,
    DATE_FIELD_RULES[0],
    DATE_FIELD_RULES[1],
    DATE_FIELD_RULES[2],
    TIME_RULES[1],
    TIME_RULES[2],
    TIME_RULES[3],
    TIME_RULES[4],
    CALENDAR_RULES[0],
    CALENDAR_RULES[1],
    CALENDAR_RULES[2],
    CALENDAR_RULES[3],
    CALENDAR_RULES[4],
    CALENDAR_RULES[5],
    CALENDAR_RULES[6],
    CALENDAR_RULES[7],
];

pub const DATE_TIME_PICKER_TAG: CustomTagSpec = CustomTagSpec::new("date_time_picker", &[])
    .with_parts(&[
        DATE_FIELD_PARTS[0],
        DATE_FIELD_PARTS[1],
        DATE_FIELD_PARTS[2],
        TIME_PICKER_PARTS[0],
        TIME_PICKER_PARTS[1],
        TIME_PICKER_PARTS[2],
        TIME_PICKER_PARTS[3],
        CALENDAR_PARTS[0],
        CALENDAR_PARTS[1],
        CALENDAR_PARTS[2],
        CALENDAR_PARTS[3],
        CALENDAR_PARTS[4],
        CALENDAR_PARTS[5],
        CALENDAR_PARTS[6],
        CALENDAR_PARTS[7],
        optional_part(DATE_ERROR),
        optional_part(TIME_ERROR),
    ])
    .with_control_metadata(&[], &DATE_TIME_PICKER_RULES)
    .with_control_behavior(ControlMetadata {
        focus_owner: Some(YEAR),
        active_descendant_target: Some(CELL),
        keyed_parts: &[ROW, CELL],
        ..ControlMetadata::EMPTY
    })
    .with_projected_contract("fret-datetime", 1);

/// Add to the host's registered control tags before compiling and attaching through BaseRuntime.
pub const DATETIME_TAGS: &[CustomTagSpec] = &[
    CALENDAR_TAG,
    DATE_PICKER_TAG,
    TIME_PICKER_TAG,
    DATE_FIELD_TAG,
    DATE_TIME_PICKER_TAG,
];

const fn rule(
    part: Option<PartId>,
    role: SemanticsRole,
    pseudo_states: PseudoState,
    state_attrs: &'static [&'static str],
) -> ProjectionSpec {
    ProjectionSpec {
        part,
        role,
        pseudo_states,
        state_attrs,
    }
}

const fn nav_rule(part: PartId) -> ProjectionSpec {
    rule(
        Some(part),
        SemanticsRole::Button,
        PseudoState::DISABLED,
        &["data-disabled"],
    )
}

const fn segment_rule(part: PartId) -> ProjectionSpec {
    rule(
        Some(part),
        SemanticsRole::SpinButton,
        PseudoState::INVALID,
        &["data-active", "data-invalid"],
    )
}

const fn required_part(part: PartId) -> PartSpec {
    PartSpec::required(part.0).with_max_count(1)
}

const fn optional_part(part: PartId) -> PartSpec {
    PartSpec::optional(part.0).with_max_count(1)
}

/// Publishes the active grid, in page order. Week keys identify their month and row;
/// the day key only needs to be unique within its owning week.
pub fn publish_calendar(
    store: &mut DataStore,
    path: PathId,
    state: &CalendarState,
    labels: &CalendarLocaleLabels,
) -> bool {
    store.set(path, calendar_value(state, labels))
}

fn calendar_value(state: &CalendarState, labels: &CalendarLocaleLabels) -> UiValue {
    let view = state.view();
    let (rows, weekdays) = if view == CalendarView::Day {
        let grids = state.month_grids();
        let mut rows = Vec::with_capacity(grids.len() * MAX_WEEKS_PER_MONTH);
        for grid in grids {
            let prefix = DateFormatSpec::ISO.format(grid.month());
            rows.extend(grid.rows().enumerate().map(|(row, cells)| {
                let cells = list(cells.iter().enumerate().filter_map(|(column, cell)| {
                    cell.filter(|cell| state.owner_month(cell.date) == grid.month())
                        .map(|cell| day_value(cell, column, labels))
                }));
                calendar_row_value(&prefix, row, cells)
            }));
        }
        let weekdays = list(state.options().week_start.weekdays().map(|day| {
            object([
                ("short", labels.weekday_short(day).into()),
                ("full", labels.weekday_full(day).into()),
            ])
        }));
        (rows.into(), weekdays)
    } else {
        let periods: Vec<_> = state.periods().collect();
        let rows = list((0..3).map(|row| {
            let cells = list(
                periods
                    .iter()
                    .filter(|period| period.row == row)
                    .map(|period| period_value(*period, view, labels)),
            );
            calendar_row_value(view.key(), row, cells)
        }));
        (rows, list([]))
    };
    object([
        ("month", DateFormatSpec::ISO.format(state.month()).into()),
        ("label", calendar_label(state, labels).into()),
        ("weekdays", weekdays),
        ("rows", rows),
    ])
}

fn calendar_row_value(prefix: &str, row: usize, cells: UiValue) -> UiValue {
    object([
        ("key", smol_str::format_smolstr!("{prefix}|{row}").into()),
        ("cells", cells),
    ])
}

fn calendar_label(state: &CalendarState, labels: &CalendarLocaleLabels) -> SmolStr {
    match state.view() {
        CalendarView::Day => {
            let first = labels.month_label(state.month());
            if state.month() == state.last_month() {
                first
            } else {
                smol_str::format_smolstr!("{first} – {}", labels.month_label(state.last_month()))
            }
        }
        CalendarView::Month => format_year(state.focused_date().year()),
        CalendarView::Year => smol_str::format_smolstr!(
            "{} – {}",
            format_year(state.decade().max(Date::MIN.year())),
            format_year((state.decade() + 9).min(Date::MAX.year()))
        ),
    }
}

pub fn publish_date_field(store: &mut DataStore, path: PathId, state: &DateFieldState) -> bool {
    store.set(path, date_field_value(state, state.validation()))
}

fn date_field_value(state: &DateFieldState, error: Option<DateValidationError>) -> UiValue {
    let segments = list(state.segments().iter().map(|&segment| {
        let value = state.segment_value(segment);
        object([
            ("key", segment.key().into()),
            ("text", value.text.into()),
            (
                "value",
                value
                    .value
                    .map_or(UiValue::Null, |value| UiValue::I64(i64::from(value))),
            ),
            ("min", UiValue::I64(i64::from(value.min))),
            ("max", UiValue::I64(i64::from(value.max))),
            ("step", UiValue::I64(1)),
            ("active", UiValue::Bool(state.active_segment() == segment)),
        ])
    }));
    object([
        (
            "value",
            state.value().map_or(UiValue::Null, |date| {
                DateFormatSpec::ISO.format(date).into()
            }),
        ),
        (
            "separator",
            state.options().format.separator().to_string().into(),
        ),
        ("segments", segments),
        ("invalid", UiValue::Bool(error.is_some())),
        (
            "error",
            error.map_or(UiValue::Null, |error| error.to_string().into()),
        ),
    ])
}

pub fn publish_date_time_picker(
    store: &mut DataStore,
    path: PathId,
    state: &DateTimePickerState,
    labels: &CalendarLocaleLabels,
) -> bool {
    let validation = state.validation();
    store.set(
        path,
        object([
            ("value", state.value().to_string().into()),
            (
                "draft",
                state
                    .displayed()
                    .map_or(UiValue::Null, |value| value.to_string().into()),
            ),
            (
                "date",
                date_field_value(
                    state.date_field(),
                    validation.and_then(|error| match error {
                        DateTimePickerError::Date(error) => Some(error),
                        _ => None,
                    }),
                ),
            ),
            ("time", time_picker_value(state.time_picker())),
            ("calendar", calendar_value(state.calendar(), labels)),
            ("invalid", UiValue::Bool(validation.is_some())),
            (
                "error",
                validation.map_or(UiValue::Null, |error| error.to_string().into()),
            ),
        ]),
    )
}

pub fn publish_date_picker(store: &mut DataStore, path: PathId, state: &DatePickerState) -> bool {
    let error = match state.validation() {
        DatePickerValidation::Valid => UiValue::Null,
        DatePickerValidation::Invalid(error) => error.to_string().into(),
    };
    let value = match state.value() {
        CalendarSelection::Empty => UiValue::Null,
        value => format_selection(DateFormatSpec::ISO, value).into(),
    };
    store.set(
        path,
        object([
            ("open", UiValue::Bool(state.is_open())),
            ("draft", state.draft().into()),
            ("invalid", UiValue::Bool(error != UiValue::Null)),
            ("error", error),
            ("value", value),
        ]),
    )
}

pub fn publish_time_picker(store: &mut DataStore, path: PathId, state: &TimePickerState) -> bool {
    store.set(path, time_picker_value(state))
}

fn time_picker_value(state: &TimePickerState) -> UiValue {
    let segments = list(state.segments().iter().filter_map(|&segment| {
        let value = state.segment_value(segment)?;
        Some(object([
            ("key", segment.key().into()),
            ("text", value.text.into()),
            ("value", UiValue::I64(i64::from(value.value))),
            ("min", UiValue::I64(i64::from(value.min))),
            ("max", UiValue::I64(i64::from(value.max))),
            ("step", UiValue::I64(i64::from(value.step))),
            ("active", UiValue::Bool(state.active_segment() == segment)),
        ]))
    }));
    let slots = list(state.slots().map(|slot| {
        object([
            ("time", slot.time.to_string().into()),
            ("label", slot.label.into()),
        ])
    }));
    object([
        ("value", state.value().to_string().into()),
        (
            "text",
            state
                .options()
                .format
                .format(state.displayed(), &state.options().labels)
                .into(),
        ),
        ("segments", segments),
        ("slots", slots),
    ])
}

fn day_value(cell: CalendarCell, column: usize, labels: &CalendarLocaleLabels) -> UiValue {
    calendar_cell_value(
        cell,
        cell.date.day().to_string().into(),
        labels.date_label(cell.date),
        column,
    )
}

fn period_value(
    period: CalendarPeriod,
    view: CalendarView,
    labels: &CalendarLocaleLabels,
) -> UiValue {
    let label = period_label(period.date, view, labels);
    let cell = CalendarCell {
        date: period.date,
        in_current_month: true,
        is_today: false,
        is_disabled: period.is_disabled,
        is_selected: false,
        is_range_start: false,
        is_range_end: false,
        is_in_range: false,
        is_in_preview_range: false,
        is_focused: period.is_focused,
    };
    calendar_cell_value(cell, label.clone(), label, period.column)
}

fn period_label(date: Date, view: CalendarView, labels: &CalendarLocaleLabels) -> SmolStr {
    if view == CalendarView::Year {
        format_year(date.year())
    } else {
        SmolStr::new(labels.month_name(date))
    }
}

fn calendar_cell_value(
    cell: CalendarCell,
    text: SmolStr,
    label: SmolStr,
    column: usize,
) -> UiValue {
    object([
        ("date", DateFormatSpec::ISO.format(cell.date).into()),
        ("column", UiValue::I64(column as i64)),
        ("day", text.into()),
        ("label", label.into()),
        ("in_current_month", UiValue::Bool(cell.in_current_month)),
        ("is_today", UiValue::Bool(cell.is_today)),
        ("is_disabled", UiValue::Bool(cell.is_disabled)),
        ("is_selected", UiValue::Bool(cell.is_selected)),
        ("is_range_start", UiValue::Bool(cell.is_range_start)),
        ("is_range_end", UiValue::Bool(cell.is_range_end)),
        ("is_in_range", UiValue::Bool(cell.is_in_range)),
        (
            "is_in_preview_range",
            UiValue::Bool(cell.is_in_preview_range),
        ),
        ("is_focused", UiValue::Bool(cell.is_focused)),
    ])
}

fn list(values: impl IntoIterator<Item = UiValue>) -> UiValue {
    values.into_iter().collect::<Vec<_>>().into()
}

fn object<const N: usize>(values: [(&'static str, UiValue); N]) -> UiValue {
    UiValue::Object(std::sync::Arc::new(
        values
            .into_iter()
            .map(|(key, value)| (SmolStr::new_static(key), value))
            .collect(),
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalendarTarget {
    Day(Date),
    Period(Date),
    Page { forward: bool, larger: bool },
    DrillUp,
}

impl CalendarTarget {
    pub fn activate(self, calendar: &mut CalendarState) -> CalendarKeyAction {
        match self {
            Self::Day(date) if calendar.shows_date(date) => calendar.click_date(date),
            Self::Day(_) => CalendarKeyAction::Unchanged,
            Self::Period(date) => calendar.click_period(date),
            Self::Page { forward, larger } => calendar.navigate_page(forward, larger),
            Self::DrillUp => calendar.drill_up(),
        }
    }

    pub fn activate_picker(self, picker: &mut DatePickerState) -> PickerUpdate<CalendarSelection> {
        picker.apply_calendar(|calendar| self.activate(calendar))
    }

    pub fn activate_date_time(self, picker: &mut DateTimePickerState) -> PickerUpdate<DateTime> {
        picker.apply_calendar(|calendar| self.activate(calendar), false)
    }
}

/// A skin's retained parts. The host owns the controller and routes input to it after Core dispatch.
#[derive(Debug)]
pub struct DateTimeMount {
    spec: &'static CustomTagSpec,
    instance: InstanceId,
    parts: MountedParts,
    projector: ControlProjector,
    edit_binding: TransactionId,
    edit_parts: EditParts,
    hidden_dialog: Mutex<Option<OccupantId>>,
    hidden_time_parts: Mutex<[Option<OccupantId>; TIME_PARTS.len()]>,
    calendar_reveal: Mutex<Option<TransactionId>>,
}

impl DateTimeMount {
    /// Binds a live instance with the kit's registered tag descriptor.
    pub fn bind(tree: &mut UiTree, mount: &MountedBlueprint, root: NodeId) -> Option<Self> {
        let tag = mount.tag(root)?;
        let descriptor = mount
            .module()
            .custom_tags()
            .iter()
            .find(|spec| spec.tag == tag)?;
        let spec = DATETIME_TAGS
            .iter()
            .find(|spec| descriptor.is_compatible_with(spec))?;
        let parts = MountedParts::new(tree, mount, root, spec);
        parts.owns(tree, root).then(|| Self {
            spec,
            instance: mount.root_instance(),
            projector: ControlProjector::with_channel(tree, "fret.datetime"),
            edit_binding: TransactionId::allocate(),
            edit_parts: edit_parts(tree, &parts),
            hidden_dialog: Mutex::new(None),
            hidden_time_parts: Mutex::new([None; TIME_PARTS.len()]),
            calendar_reveal: Mutex::new(None),
            parts,
        })
    }

    pub fn parts(&self) -> &MountedParts {
        &self.parts
    }

    /// Apply every delta from `BaseRuntime::flush_with_mount_deltas`. A changed binding
    /// invalidates interactions tied to the retired parts.
    pub fn sync(
        &mut self,
        tree: &mut UiTree,
        mount: &MountedBlueprint,
        delta: &MountDelta,
    ) -> bool {
        if self.instance != mount.root_instance() {
            return false;
        }
        if !self.parts.sync(tree, mount, delta, &self.projector) {
            return false;
        }
        let next = edit_parts(tree, &self.parts);
        // A calendar page replaces keyed presentation cells while the composite's value
        // endpoints survive. A reset of one of those endpoints retires the transaction.
        let reset_endpoint = next
            .iter()
            .flatten()
            .any(|part| delta.sessions_reset.contains(&part.node));
        let tracks_endpoints = matches!(self.spec.tag, "date_field" | "date_time_picker");
        if !tracks_endpoints || self.edit_parts != next || reset_endpoint {
            self.edit_parts = next;
            self.edit_binding = TransactionId::allocate();
        }
        let dialog = self.date_dialog(tree);
        let hidden = self
            .hidden_dialog
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        if *hidden != dialog {
            Self::set_part_hidden(tree, hidden, None);
        }
        let hidden = self
            .hidden_time_parts
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        for ((_, part), hidden) in TIME_PARTS.into_iter().zip(hidden) {
            let current = self
                .parts
                .part(part)
                .and_then(|node| tree.occupant_id(node));
            if *hidden != current {
                Self::set_part_hidden(tree, hidden, None);
            }
        }
        true
    }

    pub fn detach(&mut self, tree: &mut UiTree) {
        let hidden = self
            .hidden_dialog
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        Self::set_part_hidden(tree, hidden, None);
        for hidden in self
            .hidden_time_parts
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
        {
            Self::set_part_hidden(tree, hidden, None);
        }
        self.parts.clear(tree, &self.projector);
    }

    /// Enables host settlement for a date picker. Refresh after a changed mount binding.
    pub fn bind_date_picker_edits(
        &self,
        tree: &UiTree,
        state: &mut DatePickerState,
    ) -> Option<PickerUpdate<CalendarSelection>> {
        self.date_input(tree)?;
        Some(state.bind_edits(self.edit_binding))
    }

    /// Enables host settlement for a time picker. Refresh after a changed mount binding.
    pub fn bind_time_picker_edits(
        &self,
        tree: &UiTree,
        state: &mut TimePickerState,
    ) -> Option<PickerUpdate<Time>> {
        self.live_time_binding(tree)
            .then(|| state.bind_edits(self.edit_binding))
    }

    pub fn bind_date_field_edits(
        &self,
        tree: &UiTree,
        state: &mut DateFieldState,
    ) -> Option<PickerUpdate<Option<Date>>> {
        self.live_binding(tree, DATE_FIELD_TAG)
            .then(|| state.bind_edits(self.edit_binding))
    }

    pub fn bind_date_time_picker_edits(
        &self,
        tree: &UiTree,
        state: &mut DateTimePickerState,
    ) -> Option<PickerUpdate<DateTime>> {
        self.live_binding(tree, DATE_TIME_PICKER_TAG)
            .then(|| state.bind_edits(self.edit_binding))
    }

    pub fn observe_date_field(
        &self,
        tree: &UiTree,
        state: &mut DateFieldState,
        value: Option<Date>,
        revision: u64,
    ) -> Result<bool, DateValidationError> {
        if !self.live_binding(tree, DATE_FIELD_TAG)
            || state.edit_binding() != Some(self.edit_binding)
        {
            return Ok(false);
        }
        state.observe_external(value, revision)
    }

    pub fn observe_date_time_picker(
        &self,
        tree: &UiTree,
        state: &mut DateTimePickerState,
        value: DateTime,
        revision: u64,
    ) -> Result<bool, DateTimePickerError> {
        if !self.live_binding(tree, DATE_TIME_PICKER_TAG)
            || state.edit_binding() != Some(self.edit_binding)
        {
            return Ok(false);
        }
        state.observe_external(value, revision)
    }

    pub fn settle_date_field(
        &self,
        tree: &UiTree,
        state: &mut DateFieldState,
        key: PickerEditKey,
        outcome: WriteOutcome<Option<Date>>,
    ) -> Result<bool, DateValidationError> {
        if key.binding != self.edit_binding || !self.live_binding(tree, DATE_FIELD_TAG) {
            return Ok(false);
        }
        state.settle_edit(key, outcome)
    }

    pub fn settle_date_time_picker(
        &self,
        tree: &UiTree,
        state: &mut DateTimePickerState,
        key: PickerEditKey,
        outcome: WriteOutcome<DateTime>,
    ) -> Result<bool, DateTimePickerError> {
        if key.binding != self.edit_binding || !self.live_binding(tree, DATE_TIME_PICKER_TAG) {
            return Ok(false);
        }
        state.settle_edit(key, outcome)
    }

    /// Projects authoritative readback for the current date binding while keeping any draft.
    pub fn observe_date_picker(
        &self,
        tree: &UiTree,
        state: &mut DatePickerState,
        value: CalendarSelection,
        revision: u64,
    ) -> Result<bool, DateValidationError> {
        if self.date_input(tree).is_none() || state.edit_binding() != Some(self.edit_binding) {
            return Ok(false);
        }
        state.observe_external(value, revision)
    }

    /// Projects authoritative readback for the current time binding while keeping any draft.
    pub fn observe_time_picker(
        &self,
        tree: &UiTree,
        state: &mut TimePickerState,
        value: Time,
        revision: u64,
    ) -> bool {
        self.live_time_binding(tree)
            && state.edit_binding() == Some(self.edit_binding)
            && state.observe_external(value, revision)
    }

    /// Applies a receipt to a date edit issued by this live mount binding.
    pub fn settle_date_picker(
        &self,
        tree: &UiTree,
        state: &mut DatePickerState,
        key: PickerEditKey,
        outcome: WriteOutcome<CalendarSelection>,
    ) -> Result<bool, DateValidationError> {
        if key.binding != self.edit_binding || self.date_input(tree).is_none() {
            return Ok(false);
        }
        state.settle_edit(key, outcome)
    }

    /// Applies a receipt to a time edit issued by this live mount binding.
    pub fn settle_time_picker(
        &self,
        tree: &UiTree,
        state: &mut TimePickerState,
        key: PickerEditKey,
        outcome: WriteOutcome<Time>,
    ) -> bool {
        key.binding == self.edit_binding
            && self.live_time_binding(tree)
            && state.settle_edit(key, outcome)
    }

    /// The transformed bounds of a live, visible part in logical surface coordinates.
    pub fn bounds(&self, tree: &UiTree, part: NodeId) -> Option<Rect> {
        if !self.parts.owns(tree, part)
            || tree.semantic_flags(part).contains(SemanticsFlags::HIDDEN)
        {
            return None;
        }
        tree.visual_bounds(part)
    }

    /// Resolves a hit through Fret's clipping, transforms and overlay stack.
    pub fn part_at(&self, tree: &UiTree, surface: NodeId, point: [f32; 2]) -> Option<NodeId> {
        self.part_for_hit(tree, tree.hit_test(surface, point)?)
    }

    pub fn part_for_hit(&self, tree: &UiTree, hit: NodeId) -> Option<NodeId> {
        std::iter::successors(Some(hit), |&node| tree.parent(node))
            .find(|&node| self.parts.owns(tree, node))
    }

    /// Applies semantics to all currently authored rows and cells in the active calendar view.
    pub fn project_calendar(
        &self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        state: &CalendarState,
        labels: &CalendarLocaleLabels,
    ) -> bool {
        let Some(grid_node) = self.parts.part(GRID) else {
            return false;
        };
        if !self.owns_calendar_part(tree, mount, grid_node) {
            return false;
        }
        let grids: Vec<_> = if state.view() == CalendarView::Day {
            state.month_grids().collect()
        } else {
            Vec::new()
        };
        let periods: Vec<_> = state.periods().collect();
        let mut row_count = 0;
        let offsets: Vec<_> = grids
            .iter()
            .map(|grid| {
                let offset = row_count;
                row_count += grid.rows().len();
                offset
            })
            .collect();
        let mut active = None;
        for node in self.parts.nodes(ROW) {
            let index = part_key(store, mount, node).and_then(|key| {
                let (prefix, row) = key.as_str()?.split_once('|')?;
                let row = row.parse::<usize>().ok()?;
                if state.view() == CalendarView::Day {
                    let (index, grid) = lookup_month(&grids, prefix)?;
                    (row < grid.rows().len()).then_some(offsets[index] + row)
                } else {
                    (prefix == state.view().key() && row < 3).then_some(row)
                }
            });
            tree.set_control_hidden(node, index.is_none());
            if let Some(index) = index {
                self.project(tree, node, Some(ROW), semantics::calendar_row(index));
            }
        }
        for node in self.parts.nodes(CELL) {
            let cell =
                calendar_cell_keys(tree, store, mount, node).and_then(|(prefix, date, row)| {
                    if state.view() == CalendarView::Day {
                        let (_, grid) = lookup_month(&grids, &prefix)?;
                        if state.owner_month(date) != grid.month() {
                            return None;
                        }
                        let (index, cell) = grid.cell_at_date(date)?;
                        (row == index / 7).then(|| {
                            (
                                day_projection(*cell, index % 7, labels),
                                cell.is_focused && !cell.is_disabled,
                            )
                        })
                    } else if prefix == state.view().key() {
                        let period = periods
                            .iter()
                            .find(|period| period.date == date && period.row == row)?;
                        let semantics = semantics::calendar_period(
                            period,
                            period_label(date, state.view(), labels),
                        );
                        let mut projection = projection(semantics);
                        if period.is_focused {
                            projection.attr("data-focused", "true");
                        }
                        Some((projection, period.is_focused && !period.is_disabled))
                    } else {
                        None
                    }
                });
            tree.set_control_hidden(node, cell.is_none());
            if let Some((projection, focused)) = cell {
                self.projector.project_part(
                    tree,
                    &self.parts,
                    self.spec.projections(),
                    node,
                    Some(CELL),
                    projection,
                );
                if focused {
                    active = Some(node);
                }
            }
        }
        for (part, forward, larger, label) in NAVIGATION {
            if let Some(node) = self.parts.part(part) {
                tree.set_control_hidden(node, larger && state.view() != CalendarView::Day);
                let default_label = match (state.view(), forward) {
                    (CalendarView::Month, false) => "Previous year",
                    (CalendarView::Month, true) => "Next year",
                    (CalendarView::Year, false) => "Previous decade",
                    (CalendarView::Year, true) => "Next decade",
                    _ => label,
                };
                self.button(
                    tree,
                    node,
                    part,
                    fallback_label(tree, node, default_label),
                    !state.can_navigate_page(forward, larger),
                    None,
                );
            }
        }
        if let Some(node) = self.parts.part(DRILL_UP) {
            self.button(
                tree,
                node,
                DRILL_UP,
                fallback_label(tree, node, "Change calendar view"),
                state.view() == CalendarView::Year,
                None,
            );
        }
        if let (Some(request), Some(active)) = (state.keyboard_reveal(), active) {
            let mut last = self
                .calendar_reveal
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if *last != Some(request) {
                let layer = std::iter::successors(Some(active), |&node| tree.parent(node))
                    .find(|&node| tree.layer_open_generation(node).is_some());
                if let Some(layer) = layer {
                    tree.reveal_after_layout(layer, active);
                    *last = Some(request);
                } else {
                    let surface = tree.interaction_root(active);
                    if tree.has_settled_surface_layout(surface) {
                        let _ = tree.scroll_into_view(surface, active);
                        *last = Some(request);
                    } else {
                        tree.request_anim_frame(surface);
                    }
                }
            }
        }
        self.projector.configure_activation(
            tree,
            &self.parts,
            grid_node,
            FocusMode::All,
            CALENDAR_KEYS,
        );
        let days = state.view() == CalendarView::Day;
        self.project(
            tree,
            grid_node,
            Some(GRID),
            semantics::calendar_grid(
                calendar_label(state, labels),
                if days { row_count } else { 3 },
                state.view().columns(),
                active,
                days && state.options().selection_mode == CalendarSelectionMode::Range,
            ),
        )
    }

    pub fn calendar_target(
        &self,
        tree: &UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        node: NodeId,
    ) -> Option<CalendarTarget> {
        if !self.owns_calendar_part(tree, mount, node)
            || tree
                .semantic_flags(node)
                .intersects(SemanticsFlags::HIDDEN | SemanticsFlags::DISABLED)
        {
            return None;
        }
        if self.parts.nodes(CELL).any(|cell| cell == node) {
            let (prefix, date, _) = calendar_cell_keys(tree, store, mount, node)?;
            Some(
                if prefix == CalendarView::Month.key() || prefix == CalendarView::Year.key() {
                    CalendarTarget::Period(date)
                } else {
                    CalendarTarget::Day(date)
                },
            )
        } else if self.parts.part(DRILL_UP) == Some(node) {
            Some(CalendarTarget::DrillUp)
        } else {
            NAVIGATION
                .into_iter()
                .find_map(|(part, forward, larger, _)| {
                    (self.parts.part(part) == Some(node))
                        .then_some(CalendarTarget::Page { forward, larger })
                })
        }
    }

    /// Resolves an activation from the current accessibility snapshot.
    pub fn calendar_action(
        &self,
        tree: &UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        request: SemanticActionRequest,
    ) -> Option<CalendarTarget> {
        if request.action != SemanticsActions::ACTIVATE || !self.valid_action(tree, request) {
            return None;
        }
        self.calendar_target(tree, store, mount, request.target)
    }

    /// The editor text after Core has applied a text, IME commit, or paste event.
    pub fn editor_text<'a>(&self, tree: &'a UiTree) -> Option<&'a str> {
        let input = self.date_input(tree)?;
        match tree.kind(input) {
            Some(NodeKind::Text(text)) => Some(text),
            _ => None,
        }
    }

    pub fn project_date_picker(&self, tree: &mut UiTree, state: &DatePickerState) -> bool {
        let Some(input) = self.date_input(tree) else {
            return false;
        };
        let dialog = self.date_dialog(tree);
        let open = state.is_open();
        let status = if open { "open" } else { "closed" };
        self.project_dialog_visibility(tree, dialog, open);
        let open_layer = if open && state.open_binding().is_some() {
            dialog.and_then(|dialog| {
                let surface = tree.layer_surface(dialog.node)?;
                let layer = tree
                    .layers()
                    .paint_order()
                    .find(|layer| layer.root == dialog.node)?;
                Some((surface, layer))
            })
        } else {
            None
        };
        if let Some((surface, mut layer)) = open_layer {
            layer.managed_dismissal = true;
            layer.dismiss_open_target = Some(layer.root);
            let _ = tree.update_open_layer(surface, layer);
        }
        let dialog = dialog.map(|dialog| dialog.node);
        if let Some(dialog) = dialog {
            let mut semantics = semantics::date_picker_dialog();
            semantics.label = fallback_label(tree, dialog, "Choose a date");
            self.projector.project_part(
                tree,
                &self.parts,
                self.spec.projections(),
                dialog,
                Some(DIALOG),
                Projection {
                    state: Some(status),
                    semantics,
                    ..Default::default()
                },
            );
        }
        if let Some(trigger) = self.parts.part(TRIGGER) {
            self.button(
                tree,
                trigger,
                TRIGGER,
                fallback_label(tree, trigger, "Choose date"),
                false,
                Some(open),
            );
        }
        if !state.is_composing()
            && tree.marked_range_utf16(input).is_none()
            && self
                .editor_text(tree)
                .is_some_and(|text| text != state.draft())
        {
            let _ = tree.set_text_authoritative(input, state.draft());
        }
        self.projector
            .configure_activation(tree, &self.parts, input, FocusMode::All, TEXT_KEYS);
        let mut semantics = semantics::date_picker_input(state, dialog.filter(|_| open));
        semantics.label = fallback_label(tree, input, "Date");
        self.projector.project_part(
            tree,
            &self.parts,
            self.spec.projections(),
            input,
            Some(INPUT),
            Projection {
                state: Some(status),
                ..projection(semantics)
            },
        )
    }

    /// Binds the host-controlled open port used by an authored DatePicker layer.
    pub fn bind_date_picker_open(&self, tree: &UiTree, state: &mut DatePickerState) -> bool {
        if self.spec.tag != DATE_PICKER_TAG.tag || self.date_input(tree).is_none() {
            return false;
        }
        state.bind_open(self.edit_binding);
        true
    }

    /// Resolves the host's decision for an Escape, outside-press, or blur attempt.
    pub fn settle_date_picker_dismissal(
        &self,
        tree: &mut UiTree,
        state: &mut DatePickerState,
        attempt: DismissAttempt,
        accept: bool,
    ) -> Option<PickerUpdate<CalendarSelection>> {
        let dialog = self.date_dialog(tree)?;
        if self.spec.tag != DATE_PICKER_TAG.tag
            || state.open_binding() != Some(self.edit_binding)
            || !state.is_open()
            || attempt.root != dialog.node
            || !matches!(
                attempt.reason,
                DismissReason::Escape
                    | DismissReason::PointerDownOutside
                    | DismissReason::Backdrop
                    | DismissReason::Blur
            )
            || !tree.resolve_dismiss_attempt(attempt, accept)
        {
            return None;
        }
        Some(if accept {
            state.accept_dismissal()
        } else {
            PickerUpdate::handled()
        })
    }

    /// Applies the host's accepted or rejected open-state decision.
    pub fn settle_date_picker_open(
        &self,
        tree: &UiTree,
        state: &mut DatePickerState,
        request: crate::DatePickerOpenRequest,
        accept: bool,
    ) -> Option<PickerUpdate<CalendarSelection>> {
        if self.spec.tag != DATE_PICKER_TAG.tag
            || self.date_input(tree).is_none()
            || state.open_binding() != Some(self.edit_binding)
        {
            return None;
        }
        state.settle_open(request, accept)
    }

    /// Synchronizes the accepted open value after the host publishes its binding.
    pub fn observe_date_picker_open(
        &self,
        tree: &UiTree,
        state: &mut DatePickerState,
        open: bool,
    ) -> bool {
        if self.spec.tag != DATE_PICKER_TAG.tag
            || self.date_input(tree).is_none()
            || state.open_binding() != Some(self.edit_binding)
        {
            return false;
        }
        state.sync_open(open);
        true
    }

    pub fn project_date_field(&self, tree: &mut UiTree, state: &DateFieldState) -> bool {
        if !self.live_binding(tree, DATE_FIELD_TAG) {
            return false;
        }
        let invalid = state.validation().is_some();
        let error = self.error_target(tree, ERROR);
        self.project_group(tree, "Date", invalid);
        self.project_date_segments(tree, state, invalid, error);
        true
    }

    pub fn project_date_time_picker(
        &self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        state: &DateTimePickerState,
        labels: &CalendarLocaleLabels,
    ) -> bool {
        if !self.live_binding(tree, DATE_TIME_PICKER_TAG)
            || !self.project_calendar(tree, store, mount, state.calendar(), labels)
        {
            return false;
        }
        let validation = state.validation();
        let date_invalid = matches!(validation, Some(DateTimePickerError::Date(_)));
        let date_error = self.error_target(tree, DATE_ERROR);
        let time_error = self.error_target(tree, TIME_ERROR);
        self.project_group(tree, "Date and time", validation.is_some());
        self.project_date_segments(tree, state.date_field(), date_invalid, date_error);
        self.project_time_segments(
            tree,
            state.time_picker(),
            validation.is_some() && !date_invalid,
            time_error,
        );
        true
    }

    fn error_target(&self, tree: &UiTree, part: PartId) -> Option<NodeId> {
        self.parts
            .part(part)
            .filter(|&node| self.parts.owns(tree, node))
            .or_else(|| {
                tree.authored_semantics(self.parts.root())?
                    .properties
                    .as_ref()?
                    .error_message
            })
    }

    fn project_group(&self, tree: &mut UiTree, label: &'static str, invalid: bool) {
        let root = self.parts.root();
        let mut state = PseudoState::empty();
        state.set(PseudoState::INVALID, invalid);
        self.project(
            tree,
            root,
            None,
            ControlSemantics {
                label: fallback_label(tree, root, label),
                state,
                owned: PseudoState::INVALID,
                ..Default::default()
            },
        );
    }

    fn project_date_segments(
        &self,
        tree: &mut UiTree,
        state: &DateFieldState,
        invalid: bool,
        error: Option<NodeId>,
    ) {
        for (segment, part) in DATE_PARTS {
            let Some(node) = self.parts.part(part) else {
                continue;
            };
            let mut semantics = semantics::date_segment(
                &state.segment_value(segment),
                state.placeholder_value(segment),
            );
            semantics.label = fallback_label(tree, node, &state.options().labels[segment as usize]);
            if invalid && tree.focused() == Some(node) {
                semantics::set_segment_error(&mut semantics, error);
            }
            self.project_segment(
                tree,
                node,
                part,
                semantics,
                DATE_KEYS,
                state.active_segment() == segment,
            );
        }
    }

    pub fn project_time_picker(&self, tree: &mut UiTree, state: &TimePickerState) -> bool {
        if !self.live_binding(tree, TIME_PICKER_TAG) {
            return false;
        }
        self.project(tree, self.parts.root(), None, ControlSemantics::default());
        self.project_time_segments(tree, state, false, None);
        true
    }

    fn project_time_segments(
        &self,
        tree: &mut UiTree,
        state: &TimePickerState,
        invalid: bool,
        error: Option<NodeId>,
    ) {
        let mut hidden = self
            .hidden_time_parts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for ((segment, part), hidden) in TIME_PARTS.into_iter().zip(hidden.iter_mut()) {
            let occupant = self
                .parts
                .part(part)
                .filter(|&node| self.parts.owns(tree, node))
                .and_then(|node| tree.occupant_id(node));
            let value = state.segment_value(segment);
            Self::set_part_hidden(tree, hidden, occupant.filter(|_| value.is_none()));
            let (Some(occupant), Some(value)) = (occupant, value) else {
                continue;
            };
            let node = occupant.node;
            let mut semantics = semantics::time_segment(&value);
            semantics.label = fallback_label(tree, node, segment.label());
            if invalid && tree.focused() == Some(node) {
                semantics::set_segment_error(&mut semantics, error);
            }
            self.project_segment(
                tree,
                node,
                part,
                semantics,
                TIME_KEYS,
                state.active_segment() == segment,
            );
        }
    }

    fn project_segment(
        &self,
        tree: &mut UiTree,
        node: NodeId,
        part: PartId,
        semantics: ControlSemantics,
        keys: ControlKeys,
        active: bool,
    ) {
        self.projector
            .configure_activation(tree, &self.parts, node, FocusMode::All, keys);
        self.projector.project_part(
            tree,
            &self.parts,
            self.spec.projections(),
            node,
            Some(part),
            Projection {
                active,
                ..projection(semantics)
            },
        );
    }

    pub fn date_segment(&self, tree: &UiTree, node: NodeId) -> Option<DateSegment> {
        if !self.parts.owns(tree, node) {
            return None;
        }
        DATE_PARTS
            .into_iter()
            .find_map(|(segment, part)| (self.parts.part(part) == Some(node)).then_some(segment))
    }

    pub fn date_segment_node(&self, segment: DateSegment) -> Option<NodeId> {
        self.parts.part(DATE_PARTS[segment as usize].1)
    }

    pub fn time_segment(&self, tree: &UiTree, node: NodeId) -> Option<TimeSegment> {
        if !self.parts.owns(tree, node) {
            return None;
        }
        TIME_PARTS
            .into_iter()
            .find_map(|(segment, part)| (self.parts.part(part) == Some(node)).then_some(segment))
    }

    pub fn time_segment_node(&self, segment: TimeSegment) -> Option<NodeId> {
        TIME_PARTS.into_iter().find_map(|(candidate, part)| {
            (candidate == segment)
                .then(|| self.parts.part(part))
                .flatten()
        })
    }

    /// Routes a key stroke to the focused date segment of this live field.
    pub fn date_field_key(
        &self,
        tree: &UiTree,
        state: &mut DateFieldState,
        node: NodeId,
        stroke: &KeyStroke,
        rtl: bool,
    ) -> PickerUpdate<Option<Date>> {
        self.date_field_key_for_seat(tree, state, node, stroke, rtl, SeatId::PRIMARY)
    }

    /// Routes a key stroke to the date segment focused by the dispatching seat.
    pub fn date_field_key_for_seat(
        &self,
        tree: &UiTree,
        state: &mut DateFieldState,
        node: NodeId,
        stroke: &KeyStroke,
        rtl: bool,
        seat: SeatId,
    ) -> PickerUpdate<Option<Date>> {
        if self.spec.tag == DATE_FIELD_TAG.tag
            && self.segment_key_allowed(tree, node, state.edit_binding(), stroke, seat)
            && let Some(segment) = self.date_segment(tree, node)
        {
            state.set_active_segment(segment);
            return state.handle_key(&stroke.key, stroke.modifiers, rtl);
        }
        PickerUpdate::ignored()
    }

    /// Routes a key stroke to the focused time segment of this live picker.
    pub fn time_picker_key(
        &self,
        tree: &UiTree,
        state: &mut TimePickerState,
        node: NodeId,
        stroke: &KeyStroke,
        rtl: bool,
    ) -> PickerUpdate<Time> {
        self.time_picker_key_for_seat(tree, state, node, stroke, rtl, SeatId::PRIMARY)
    }

    /// Routes a key stroke to the time segment focused by the dispatching seat.
    pub fn time_picker_key_for_seat(
        &self,
        tree: &UiTree,
        state: &mut TimePickerState,
        node: NodeId,
        stroke: &KeyStroke,
        rtl: bool,
        seat: SeatId,
    ) -> PickerUpdate<Time> {
        if self.spec.tag == TIME_PICKER_TAG.tag
            && self.segment_key_allowed(tree, node, state.edit_binding(), stroke, seat)
            && let Some(segment) = self.time_segment(tree, node)
            && state.set_active_segment(segment)
        {
            return state.handle_key(&stroke.key, stroke.modifiers, rtl);
        }
        PickerUpdate::ignored()
    }

    /// Routes a segment key stroke through the composite's single edit session.
    pub fn date_time_picker_key(
        &self,
        tree: &UiTree,
        state: &mut DateTimePickerState,
        node: NodeId,
        stroke: &KeyStroke,
        rtl: bool,
    ) -> PickerUpdate<DateTime> {
        self.date_time_picker_key_for_seat(tree, state, node, stroke, rtl, SeatId::PRIMARY)
    }

    /// Routes a key stroke through the composite edit session of the dispatching seat.
    pub fn date_time_picker_key_for_seat(
        &self,
        tree: &UiTree,
        state: &mut DateTimePickerState,
        node: NodeId,
        stroke: &KeyStroke,
        rtl: bool,
        seat: SeatId,
    ) -> PickerUpdate<DateTime> {
        if self.spec.tag != DATE_TIME_PICKER_TAG.tag
            || !self.segment_key_allowed(tree, node, state.edit_binding(), stroke, seat)
        {
            return PickerUpdate::ignored();
        }
        if let Some(segment) = self.date_segment(tree, node) {
            state.set_active_date_segment(segment);
            return state.handle_date_key(&stroke.key, stroke.modifiers, rtl);
        }
        if let Some(segment) = self.time_segment(tree, node)
            && state.set_active_time_segment(segment)
        {
            return state.handle_time_key(&stroke.key, stroke.modifiers, rtl);
        }
        PickerUpdate::ignored()
    }

    fn segment_key_allowed(
        &self,
        tree: &UiTree,
        node: NodeId,
        binding: Option<TransactionId>,
        stroke: &KeyStroke,
        seat: SeatId,
    ) -> bool {
        let intent = match stroke.key {
            KeyCode::Arrow(NavDirection::Left | NavDirection::Right) | KeyCode::Escape => {
                Interaction::Focus
            }
            _ => Interaction::Edit,
        };
        tree.focused_for_seat(seat) == Some(node)
            && binding.is_none_or(|current| current == self.edit_binding)
            && tree.can_interact_for_seat(tree.interaction_root(node), seat, node, intent)
    }

    /// Applies a live AccessKit or other semantic request to a DatePicker input or trigger.
    pub fn date_picker_action(
        &self,
        tree: &UiTree,
        state: &mut DatePickerState,
        request: SemanticActionRequest,
    ) -> PickerUpdate<CalendarSelection> {
        use SemanticsActions as A;
        if !self.valid_picker_action(tree, request, state.edit_binding()) {
            return PickerUpdate::ignored();
        }
        if self.parts.part(TRIGGER) == Some(request.target) && request.action == A::ACTIVATE {
            return if state.is_open() {
                state.revert()
            } else {
                state.open_calendar()
            };
        }
        if self.parts.part(INPUT) != Some(request.target) {
            return PickerUpdate::ignored();
        }
        match request.action {
            A::EDIT_TEXT => self
                .editor_text(tree)
                .map_or_else(PickerUpdate::ignored, |text| {
                    if tree.focused() == Some(request.target) {
                        state.input(text)
                    } else {
                        state.commit_semantic_text(text)
                    }
                }),
            A::EXPAND => state.open_calendar(),
            A::COLLAPSE => state.revert(),
            _ => PickerUpdate::ignored(),
        }
    }

    /// Uses the same stepping and value validation as keyboard input.
    pub fn time_picker_action(
        &self,
        tree: &UiTree,
        state: &mut TimePickerState,
        request: SemanticActionRequest,
    ) -> PickerUpdate<Time> {
        if !self.live_binding(tree, TIME_PICKER_TAG)
            || !self.valid_picker_action(tree, request, state.edit_binding())
        {
            return PickerUpdate::ignored();
        }
        let Some(segment) = self.time_segment(tree, request.target) else {
            return PickerUpdate::ignored();
        };
        edit_time_segment(
            state,
            segment,
            request,
            tree.focused() != Some(request.target),
        )
    }

    pub fn date_field_action(
        &self,
        tree: &UiTree,
        state: &mut DateFieldState,
        request: SemanticActionRequest,
    ) -> PickerUpdate<Option<Date>> {
        if !self.live_binding(tree, DATE_FIELD_TAG)
            || !self.valid_picker_action(tree, request, state.edit_binding())
        {
            return PickerUpdate::ignored();
        }
        let Some(segment) = self.date_segment(tree, request.target) else {
            return PickerUpdate::ignored();
        };
        edit_date_segment(
            state,
            segment,
            request,
            tree.focused() != Some(request.target),
        )
    }

    /// Routes live segment and calendar actions through the composite's single edit session.
    pub fn date_time_picker_action(
        &self,
        tree: &UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        state: &mut DateTimePickerState,
        request: SemanticActionRequest,
    ) -> PickerUpdate<DateTime> {
        if !self.live_binding(tree, DATE_TIME_PICKER_TAG)
            || !self.valid_picker_action(tree, request, state.edit_binding())
        {
            return PickerUpdate::ignored();
        }
        let standalone = tree
            .focused()
            .is_none_or(|node| !self.parts.owns(tree, node));
        if let Some(segment) = self.date_segment(tree, request.target) {
            return state.apply_date_segment(
                |date| edit_date_segment(date, segment, request, false),
                standalone,
            );
        }
        if let Some(segment) = self.time_segment(tree, request.target) {
            return state.apply_time_segment(
                |time| edit_time_segment(time, segment, request, false),
                standalone,
            );
        }
        self.calendar_action(tree, store, mount, request)
            .map_or_else(PickerUpdate::ignored, |target| {
                state.apply_calendar(|calendar| target.activate(calendar), standalone)
            })
    }

    fn live_binding(&self, tree: &UiTree, spec: CustomTagSpec) -> bool {
        self.spec.tag == spec.tag && self.parts.owns(tree, self.parts.root())
    }

    fn valid_action(&self, tree: &UiTree, request: SemanticActionRequest) -> bool {
        self.parts.owns(tree, request.target)
            && tree.semantics_id(request.target) == request.semantics_id
            && tree.semantic_action_allowed(
                tree.interaction_root(request.target),
                request.target,
                request.action,
            )
    }

    fn valid_picker_action(
        &self,
        tree: &UiTree,
        request: SemanticActionRequest,
        binding: Option<TransactionId>,
    ) -> bool {
        binding.is_none_or(|current| current == self.edit_binding)
            && self.valid_action(tree, request)
    }

    fn owns_calendar_part(&self, tree: &UiTree, mount: &MountedBlueprint, node: NodeId) -> bool {
        (self.spec.tag == CALENDAR_TAG.tag || self.spec.tag == DATE_TIME_PICKER_TAG.tag)
            && self.instance == mount.root_instance()
            && mount.tree_id() == tree.id()
            && self.parts.owns(tree, node)
    }

    fn date_input(&self, tree: &UiTree) -> Option<NodeId> {
        self.parts.part(INPUT).filter(|&node| {
            self.parts.owns(tree, node)
                && tree
                    .text_edit(node)
                    .and_then(|edit| edit.config())
                    .is_some()
        })
    }

    fn date_dialog(&self, tree: &UiTree) -> Option<OccupantId> {
        let dialog = self.parts.part(DIALOG)?;
        if !self.parts.owns(tree, dialog) {
            return None;
        }
        tree.occupant_id(dialog)
    }

    fn project_dialog_visibility(&self, tree: &mut UiTree, dialog: Option<OccupantId>, open: bool) {
        // Authored layers retain their paint while Presence retires input and semantics.
        let next = dialog.filter(|dialog| !open && !tree.layers().is_layer_root(dialog.node));
        let mut hidden = self
            .hidden_dialog
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Self::set_part_hidden(tree, &mut hidden, next);
    }

    fn set_part_hidden(
        tree: &mut UiTree,
        hidden: &mut Option<OccupantId>,
        next: Option<OccupantId>,
    ) {
        if *hidden == next || hidden.is_some_and(|previous| previous.tree != tree.id()) {
            return;
        }
        if let Some(previous) = std::mem::replace(hidden, next)
            && previous.is_live_in(tree)
        {
            tree.set_control_hidden(previous.node, false);
        }
        if let Some(part) = next {
            tree.set_control_hidden(part.node, true);
        }
    }

    fn live_time_binding(&self, tree: &UiTree) -> bool {
        [HOUR, MINUTE].into_iter().all(|part| {
            self.parts
                .part(part)
                .is_some_and(|node| self.parts.owns(tree, node))
        })
    }

    fn project(
        &self,
        tree: &mut UiTree,
        node: NodeId,
        part: Option<PartId>,
        semantics: ControlSemantics,
    ) -> bool {
        self.projector.project_part(
            tree,
            &self.parts,
            self.spec.projections(),
            node,
            part,
            projection(semantics),
        )
    }

    fn button(
        &self,
        tree: &mut UiTree,
        node: NodeId,
        part: PartId,
        label: Option<SmolStr>,
        disabled: bool,
        open: Option<bool>,
    ) {
        let mut state = PseudoState::empty();
        state.set(PseudoState::DISABLED, disabled);
        state.set(PseudoState::OPEN, open == Some(true));
        let semantics = ControlSemantics {
            label,
            actions: SemanticsActions::ACTIVATE,
            ..Default::default()
        };
        self.projector.configure_activation(
            tree,
            &self.parts,
            node,
            FocusMode::All,
            ControlKeys::empty(),
        );
        self.projector.project_part(
            tree,
            &self.parts,
            self.spec.projections(),
            node,
            Some(part),
            Projection {
                pseudo: state,
                state: open.map(|open| if open { "open" } else { "closed" }),
                semantics,
                ..Default::default()
            },
        );
    }
}

type EditParts = [Option<OccupantId>; 12];

fn edit_parts(tree: &UiTree, parts: &MountedParts) -> EditParts {
    [
        None,
        Some(INPUT),
        Some(TRIGGER),
        Some(DIALOG),
        Some(GRID),
        Some(YEAR),
        Some(MONTH),
        Some(DATE_DAY),
        Some(HOUR),
        Some(MINUTE),
        Some(SECOND),
        Some(MERIDIEM),
    ]
    .map(|part| {
        part.map_or(Some(parts.root()), |part| parts.part(part))
            .and_then(|node| tree.occupant_id(node))
    })
}

fn edit_date_segment(
    state: &mut DateFieldState,
    segment: DateSegment,
    request: SemanticActionRequest,
    commit: bool,
) -> PickerUpdate<Option<Date>> {
    use SemanticsActions as A;
    match request.action {
        A::INCREMENT | A::DECREMENT => {
            state.step_segment(segment, request.action == A::INCREMENT, commit)
        }
        A::SET_VALUE => request
            .numeric
            .filter(|value| {
                value.fract() == 0.0
                    && (f64::from(Date::MIN.year())..=f64::from(Date::MAX.year())).contains(value)
            })
            .map_or_else(PickerUpdate::ignored, |value| {
                state.edit_segment_value(segment, value as i16, commit)
            }),
        _ => PickerUpdate::ignored(),
    }
}

fn edit_time_segment(
    state: &mut TimePickerState,
    segment: TimeSegment,
    request: SemanticActionRequest,
    commit: bool,
) -> PickerUpdate<Time> {
    use SemanticsActions as A;
    match request.action {
        A::INCREMENT | A::DECREMENT => {
            state.step_segment(segment, request.action == A::INCREMENT, commit)
        }
        A::SET_VALUE => request
            .numeric
            .filter(|value| value.fract() == 0.0 && (0.0..=59.0).contains(value))
            .map_or_else(PickerUpdate::ignored, |value| {
                state.edit_segment_value(segment, value as i8, commit)
            }),
        _ => PickerUpdate::ignored(),
    }
}

fn part_key(store: &DataStore, mount: &MountedBlueprint, node: NodeId) -> Option<UiValue> {
    mount.active_prop(store, node, "item-key")
}

fn calendar_cell_keys(
    tree: &UiTree,
    store: &DataStore,
    mount: &MountedBlueprint,
    node: NodeId,
) -> Option<(SmolStr, Date, usize)> {
    let date = DateFormatSpec::ISO
        .parse(part_key(store, mount, node)?.as_str()?)
        .ok()?;
    let row = std::iter::successors(tree.parent(node), |&node| tree.parent(node))
        .find(|&node| mount.part(node) == Some(ROW.0))?;
    let key = part_key(store, mount, row)?;
    let (prefix, row) = key.as_str()?.split_once('|')?;
    Some((SmolStr::new(prefix), date, row.parse().ok()?))
}

fn lookup_month<'a>(grids: &'a [MonthGrid], key: &str) -> Option<(usize, &'a MonthGrid)> {
    let date = DateFormatSpec::ISO.parse(key).ok()?;
    let index = grids.binary_search_by_key(&date, MonthGrid::month).ok()?;
    Some((index, &grids[index]))
}

fn day_projection(cell: CalendarCell, column: usize, labels: &CalendarLocaleLabels) -> Projection {
    let mut projection = projection(semantics::calendar_cell(&cell, column, labels));
    for (attr, present) in [
        ("data-today", cell.is_today),
        ("data-outside", !cell.in_current_month),
        ("data-range-start", cell.is_range_start),
        ("data-range-end", cell.is_range_end),
        ("data-in-range", cell.is_in_range),
        ("data-preview", cell.is_in_preview_range),
        ("data-focused", cell.is_focused),
    ] {
        if present {
            projection.attr(attr, "true");
        }
    }
    projection
}

fn projection(semantics: ControlSemantics) -> Projection {
    Projection {
        pseudo: semantics.state,
        semantics,
        ..Default::default()
    }
}

fn fallback_label(tree: &UiTree, node: NodeId, label: &str) -> Option<SmolStr> {
    let has_label = tree
        .authored_semantics(node)
        .is_some_and(|semantics| semantics.label.is_some() || semantics.labelled_by.is_some());
    (!has_label).then(|| SmolStr::new(label))
}
