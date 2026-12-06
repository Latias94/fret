//! Controller-owned semantics shared by mounted skins and directly constructed trees.

use fret_core::{
    NodeId, PseudoState,
    semantics::{
        AriaCurrent, ControlSemantics, HasPopup, SemanticsActions, SemanticsNumeric, SemanticsRole,
    },
};

use crate::{
    CalendarCell, CalendarLocaleLabels, CalendarSelectionMode, DatePickerState,
    DatePickerValidation, MonthGrid, SegmentValue,
};

pub(crate) const CELL_STATES: PseudoState = PseudoState::SELECTED.union(PseudoState::DISABLED);
pub(crate) const DATE_INPUT_STATES: PseudoState = PseudoState::OPEN.union(PseudoState::INVALID);

pub fn calendar_grid(
    grid: &MonthGrid,
    labels: &CalendarLocaleLabels,
    focused: Option<NodeId>,
) -> ControlSemantics {
    let mut semantics = ControlSemantics {
        role: SemanticsRole::Grid,
        label: Some(labels.month_label(grid.month())),
        size_of_set: Some(grid.rows().len()),
        active_descendant: focused,
        multiselectable: grid.selection_mode() == CalendarSelectionMode::Range,
        ..Default::default()
    };
    semantics.properties_mut().column_count = Some(7);
    semantics
}

/// `row` is the zero-based visual row.
pub fn calendar_row(row: usize) -> ControlSemantics {
    ControlSemantics {
        role: SemanticsRole::Row,
        position_in_set: row.checked_add(1),
        ..Default::default()
    }
}

/// `column` is the zero-based column in week-start order.
pub fn calendar_cell(
    cell: &CalendarCell,
    column: usize,
    labels: &CalendarLocaleLabels,
) -> ControlSemantics {
    let mut state = PseudoState::empty();
    state.set(PseudoState::SELECTED, cell.is_selected);
    state.set(PseudoState::DISABLED, cell.is_disabled);
    let mut semantics = ControlSemantics {
        role: SemanticsRole::GridCell,
        label: Some(labels.date_label(cell.date)),
        position_in_set: column.checked_add(1),
        owned: CELL_STATES,
        state,
        actions: if cell.is_disabled {
            SemanticsActions::empty()
        } else {
            SemanticsActions::ACTIVATE
        },
        ..Default::default()
    };
    if cell.is_today {
        semantics.properties_mut().current = Some(AriaCurrent::Date);
    }
    semantics
}

pub fn date_picker_input(state: &DatePickerState, dialog: Option<NodeId>) -> ControlSemantics {
    let open = state.is_open();
    let mut pseudo = PseudoState::empty();
    pseudo.set(PseudoState::OPEN, open);
    pseudo.set(
        PseudoState::INVALID,
        matches!(state.validation(), DatePickerValidation::Invalid(_)),
    );
    let popup_action = if open {
        SemanticsActions::COLLAPSE
    } else {
        SemanticsActions::EXPAND
    };
    ControlSemantics {
        role: SemanticsRole::ComboBox,
        owned: DATE_INPUT_STATES,
        state: pseudo,
        actions: SemanticsActions::EDIT_TEXT | SemanticsActions::SET_VALUE | popup_action,
        has_popup: Some(HasPopup::Dialog),
        controls: dialog.into_iter().collect(),
        ..Default::default()
    }
}

pub fn date_picker_dialog() -> ControlSemantics {
    ControlSemantics {
        role: SemanticsRole::Dialog,
        ..Default::default()
    }
}

pub fn time_segment(value: &SegmentValue) -> ControlSemantics {
    let mut semantics = ControlSemantics {
        role: SemanticsRole::SpinButton,
        actions: SemanticsActions::SET_VALUE
            | SemanticsActions::INCREMENT
            | SemanticsActions::DECREMENT,
        numeric: Some(SemanticsNumeric {
            value: f64::from(value.value),
            min: f64::from(value.min),
            max: f64::from(value.max),
            step: f64::from(value.step),
        }),
        ..Default::default()
    };
    semantics.properties_mut().valuetext = Some(value.text.clone());
    semantics
}
