//! Retained part descriptors and read-only data projections for `@fret(1)` skins.

use std::sync::{Mutex, PoisonError};

use fret_base::{
    ControlMetadata, ControlProjector, MountedParts, PartId, PartPlacement, Projection,
    ProjectionSpec, WriteOutcome,
};
use fret_core::{
    FocusMode, NodeId, NodeKind, OccupantId, PseudoState, TransactionId, UiTree,
    input::ControlKeys,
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
    CalendarCell, CalendarKeyAction, CalendarLocaleLabels, CalendarSelection, CalendarState, Date,
    DateFormatSpec, DatePickerError, DatePickerState, DatePickerValidation, MonthGrid,
    PickerEditKey, PickerUpdate, Time, TimePickerState, TimeSegment, date_picker::format_selection,
    semantics,
};

const GRID: PartId = PartId("grid");
const WEEK: PartId = PartId("week");
const DAY: PartId = PartId("day");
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
const NAVIGATION: [(PartId, i32, &str); 4] = [
    (PREVIOUS_MONTH, -1, "Previous month"),
    (NEXT_MONTH, 1, "Next month"),
    (PREVIOUS_YEAR, -12, "Previous year"),
    (NEXT_YEAR, 12, "Next year"),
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
    .union(ControlKeys::ENTER)
    .union(ControlKeys::TYPEAHEAD);

const CALENDAR_RULES: &[ProjectionSpec] = &[
    rule(Some(GRID), SemanticsRole::Grid, PseudoState::empty(), &[]),
    rule(Some(WEEK), SemanticsRole::Row, PseudoState::empty(), &[]),
    rule(
        Some(DAY),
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

pub const CALENDAR_TAG: CustomTagSpec = CustomTagSpec::new("calendar", &[])
    .with_parts(&[
        required_part(GRID),
        PartSpec::optional(WEEK.0).with_placement(PartPlacement::DescendantOf(GRID.0)),
        PartSpec::optional(DAY.0).with_placement(PartPlacement::DescendantOf(WEEK.0)),
        optional_part(PREVIOUS_MONTH),
        optional_part(NEXT_MONTH),
        optional_part(PREVIOUS_YEAR),
        optional_part(NEXT_YEAR),
    ])
    .with_control_metadata(&[], CALENDAR_RULES)
    .with_control_behavior(ControlMetadata {
        focus_owner: Some(GRID),
        active_descendant_target: Some(DAY),
        keyed_parts: &[WEEK, DAY],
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
    .with_parts(&[
        required_part(HOUR),
        required_part(MINUTE),
        optional_part(SECOND),
        optional_part(MERIDIEM),
    ])
    .with_control_metadata(&[], TIME_RULES)
    .with_control_behavior(ControlMetadata {
        focus_owner: Some(HOUR),
        ..ControlMetadata::EMPTY
    })
    .with_projected_contract("fret-datetime", 1);

/// Add to the host's registered control tags before compiling and attaching through BaseRuntime.
pub const DATETIME_TAGS: &[CustomTagSpec] = &[CALENDAR_TAG, DATE_PICKER_TAG, TIME_PICKER_TAG];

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
        PseudoState::empty(),
        &["data-active"],
    )
}

const fn required_part(part: PartId) -> PartSpec {
    PartSpec::required(part.0).with_max_count(1)
}

const fn optional_part(part: PartId) -> PartSpec {
    PartSpec::optional(part.0).with_max_count(1)
}

/// Publishes the month, weekday labels, and keyed visual rows at a caller-owned path.
pub fn publish_calendar(
    store: &mut DataStore,
    path: PathId,
    grid: &MonthGrid,
    labels: &CalendarLocaleLabels,
) -> bool {
    let rows = list(grid.rows().enumerate().map(|(row, cells)| {
        let cells = list(
            cells
                .iter()
                .enumerate()
                .filter_map(|(column, cell)| cell.map(|cell| day_value(cell, column, labels))),
        );
        object([("key", row.to_string().into()), ("cells", cells)])
    }));
    let weekdays = list(grid.week_start().weekdays().map(|day| {
        object([
            ("short", labels.weekday_short(day).into()),
            ("full", labels.weekday_full(day).into()),
        ])
    }));
    store.set(
        path,
        object([
            ("month", DateFormatSpec::ISO.format(grid.month()).into()),
            ("label", labels.month_label(grid.month()).into()),
            ("weekdays", weekdays),
            ("rows", rows),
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
    store.set(
        path,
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
        ]),
    )
}

fn day_value(cell: CalendarCell, column: usize, labels: &CalendarLocaleLabels) -> UiValue {
    object([
        ("date", DateFormatSpec::ISO.format(cell.date).into()),
        ("column", UiValue::I64(column as i64)),
        ("day", cell.date.day().to_string().into()),
        ("label", labels.date_label(cell.date).into()),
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
    NavigateMonths(i32),
}

impl CalendarTarget {
    pub fn activate(self, calendar: &mut CalendarState) -> CalendarKeyAction {
        match self {
            Self::Day(date) if calendar.shows_date(date) => calendar.click_date(date),
            Self::Day(_) => CalendarKeyAction::Unchanged,
            Self::NavigateMonths(months) => calendar.navigate_months(months),
        }
    }

    pub fn activate_picker(self, picker: &mut DatePickerState) -> PickerUpdate<CalendarSelection> {
        match self {
            Self::Day(date) if picker.calendar().shows_date(date) => picker.click_date(date),
            Self::Day(_) => PickerUpdate::ignored(),
            Self::NavigateMonths(months) => match picker.navigate_months(months) {
                CalendarKeyAction::Ignored => PickerUpdate::ignored(),
                _ => PickerUpdate::handled(),
            },
        }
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
    hidden_dialog: Mutex<Option<OccupantId>>,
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
            parts,
            projector: ControlProjector::with_channel(tree, "fret.datetime"),
            edit_binding: TransactionId::allocate(),
            hidden_dialog: Mutex::new(None),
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
        self.edit_binding = TransactionId::allocate();
        let dialog = self.date_dialog(tree);
        let hidden = self
            .hidden_dialog
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        if *hidden != dialog {
            Self::set_dialog_hidden(tree, hidden, None);
        }
        true
    }

    pub fn detach(&mut self, tree: &mut UiTree) {
        let hidden = self
            .hidden_dialog
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        Self::set_dialog_hidden(tree, hidden, None);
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

    /// Projects authoritative readback for the current date binding while keeping any draft.
    pub fn observe_date_picker(
        &self,
        tree: &UiTree,
        state: &mut DatePickerState,
        value: CalendarSelection,
        revision: u64,
    ) -> Result<bool, DatePickerError> {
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
    ) -> Result<bool, DatePickerError> {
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

    /// Applies semantics and visual state to the authored rows and keyed days.
    pub fn project_calendar(
        &self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        grid: &MonthGrid,
        labels: &CalendarLocaleLabels,
    ) -> bool {
        let Some(grid_node) = self.parts.part(GRID) else {
            return false;
        };
        if !self.owns_calendar_part(tree, mount, grid_node) {
            return false;
        }
        let mut active_descendant = None;
        for node in self.parts.nodes(WEEK) {
            let index =
                part_key(store, mount, node).and_then(|key| key.as_str()?.parse::<usize>().ok());
            let index = index.filter(|&index| index < grid.rows().len());
            tree.set_control_hidden(node, index.is_none());
            if let Some(index) = index {
                self.project(tree, node, Some(WEEK), semantics::calendar_row(index));
            }
        }
        for node in self.parts.nodes(DAY) {
            let Some((column, cell)) =
                date_key(store, mount, node).and_then(|date| grid.cell_at_date(date))
            else {
                tree.set_control_hidden(node, true);
                continue;
            };
            tree.set_control_hidden(node, false);
            let mut projection = projection(semantics::calendar_cell(cell, column, labels));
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
            self.projector.project_part(
                tree,
                &self.parts,
                self.spec.projections(),
                node,
                Some(DAY),
                projection,
            );
            if cell.is_focused && !cell.is_disabled {
                active_descendant = Some(node);
            }
        }
        for (part, months, label) in NAVIGATION {
            if let Some(node) = self.parts.part(part) {
                let month =
                    i32::from(grid.month().year()) * 12 + i32::from(grid.month().month()) - 1;
                let edge = |date: Date| i32::from(date.year()) * 12 + i32::from(date.month()) - 1;
                let disabled = !(edge(Date::MIN)..=edge(Date::MAX)).contains(&(month + months));
                self.button(tree, node, part, label, disabled, None);
            }
        }
        self.projector.configure_activation(
            tree,
            &self.parts,
            grid_node,
            FocusMode::All,
            CALENDAR_KEYS,
        );
        self.project(
            tree,
            grid_node,
            Some(GRID),
            semantics::calendar_grid(grid, labels, active_descendant),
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
        if self.parts.nodes(DAY).any(|day| day == node) {
            date_key(store, mount, node).map(CalendarTarget::Day)
        } else {
            NAVIGATION.into_iter().find_map(|(part, months, _)| {
                (self.parts.part(part) == Some(node))
                    .then_some(CalendarTarget::NavigateMonths(months))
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
            self.button(tree, trigger, TRIGGER, "Choose date", false, Some(open));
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

    pub fn project_time_picker(&self, tree: &mut UiTree, state: &TimePickerState) -> bool {
        let root = self.parts.root();
        if self.spec.tag != TIME_PICKER_TAG.tag || !self.parts.owns(tree, root) {
            return false;
        }
        self.project(tree, root, None, ControlSemantics::default());
        for (segment, part) in TIME_PARTS {
            let Some(node) = self.parts.part(part) else {
                continue;
            };
            let Some(value) = state.segment_value(segment) else {
                tree.set_control_hidden(node, true);
                continue;
            };
            tree.set_control_hidden(node, false);
            self.projector
                .configure_activation(tree, &self.parts, node, FocusMode::All, TIME_KEYS);
            let mut semantics = semantics::time_segment(&value);
            semantics.label = fallback_label(tree, node, segment.label());
            self.projector.project_part(
                tree,
                &self.parts,
                self.spec.projections(),
                node,
                Some(part),
                Projection {
                    active: state.active_segment() == segment,
                    ..projection(semantics)
                },
            );
        }
        true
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
                state.cancel()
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
            A::COLLAPSE => state.cancel(),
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
        use SemanticsActions as A;
        if !self.valid_picker_action(tree, request, state.edit_binding()) {
            return PickerUpdate::ignored();
        }
        let Some(segment) = self.time_segment(tree, request.target) else {
            return PickerUpdate::ignored();
        };
        let standalone = tree.focused() != Some(request.target);
        match request.action {
            A::INCREMENT | A::DECREMENT => {
                state.step_segment(segment, request.action == A::INCREMENT, standalone)
            }
            A::SET_VALUE => request
                .numeric
                .filter(|value| value.fract() == 0.0 && (0.0..=59.0).contains(value))
                .map_or_else(PickerUpdate::ignored, |value| {
                    state.edit_segment_value(segment, value as i8, standalone)
                }),
            _ => PickerUpdate::ignored(),
        }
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
        self.spec.tag == CALENDAR_TAG.tag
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
        Self::set_dialog_hidden(tree, &mut hidden, next);
    }

    fn set_dialog_hidden(
        tree: &mut UiTree,
        hidden: &mut Option<OccupantId>,
        next: Option<OccupantId>,
    ) {
        if *hidden == next || hidden.is_some_and(|previous| previous.tree != tree.id()) {
            return;
        }
        if let Some(dialog) = std::mem::replace(hidden, next)
            && dialog.is_live_in(tree)
        {
            tree.set_control_hidden(dialog.node, false);
        }
        if let Some(dialog) = next {
            tree.set_control_hidden(dialog.node, true);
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
        label: &'static str,
        disabled: bool,
        open: Option<bool>,
    ) {
        let mut state = PseudoState::empty();
        state.set(PseudoState::DISABLED, disabled);
        state.set(PseudoState::OPEN, open == Some(true));
        let semantics = ControlSemantics {
            label: fallback_label(tree, node, label),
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

fn part_key(store: &DataStore, mount: &MountedBlueprint, node: NodeId) -> Option<UiValue> {
    mount.active_prop(store, node, "item-key")
}

fn date_key(store: &DataStore, mount: &MountedBlueprint, node: NodeId) -> Option<Date> {
    DateFormatSpec::ISO
        .parse(part_key(store, mount, node)?.as_str()?)
        .ok()
}

fn projection(semantics: ControlSemantics) -> Projection {
    Projection {
        pseudo: semantics.state,
        semantics,
        ..Default::default()
    }
}

fn fallback_label(tree: &UiTree, node: NodeId, label: &'static str) -> Option<SmolStr> {
    let has_label = tree
        .authored_semantics(node)
        .is_some_and(|semantics| semantics.label.is_some() || semantics.labelled_by.is_some());
    (!has_label).then(|| SmolStr::new_static(label))
}
