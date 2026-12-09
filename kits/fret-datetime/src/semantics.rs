//! Controller-owned semantics shared by mounted skins and directly constructed trees.

use smol_str::SmolStr;

use fret_core::{
    NodeId, PseudoState,
    semantics::{
        AriaCurrent, ControlSemantics, HasPopup, SemanticsActions, SemanticsNumeric, SemanticsRole,
    },
};

use crate::{
    CalendarCell, CalendarLocaleLabels, CalendarPeriod, DatePickerState, DatePickerValidation,
    DateSegmentValue, SegmentValue,
};

pub(crate) const CELL_STATES: PseudoState = PseudoState::SELECTED.union(PseudoState::DISABLED);
pub(crate) const DATE_INPUT_STATES: PseudoState = PseudoState::OPEN.union(PseudoState::INVALID);

pub fn calendar_grid(
    label: SmolStr,
    rows: usize,
    columns: usize,
    focused: Option<NodeId>,
    multiselectable: bool,
) -> ControlSemantics {
    let mut semantics = ControlSemantics {
        role: SemanticsRole::Grid,
        label: Some(label),
        size_of_set: Some(rows),
        active_descendant: focused,
        multiselectable,
        ..Default::default()
    };
    semantics.properties_mut().column_count = Some(columns);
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

pub fn calendar_period(period: &CalendarPeriod, label: SmolStr) -> ControlSemantics {
    let mut state = PseudoState::empty();
    state.set(PseudoState::DISABLED, period.is_disabled);
    ControlSemantics {
        role: SemanticsRole::GridCell,
        label: Some(label),
        position_in_set: period.column.checked_add(1),
        owned: CELL_STATES,
        state,
        actions: if period.is_disabled {
            SemanticsActions::empty()
        } else {
            SemanticsActions::ACTIVATE
        },
        ..Default::default()
    }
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
    spin_button(
        f64::from(value.value),
        f64::from(value.min),
        f64::from(value.max),
        f64::from(value.step),
        value.text.clone(),
    )
}

pub fn date_segment(value: &DateSegmentValue, placeholder_value: i16) -> ControlSemantics {
    // Core exposes numeric limits and value as one record. Empty segments expose the
    // stepping seed numerically and announce their placeholder through value text.
    spin_button(
        f64::from(value.value.unwrap_or(placeholder_value)),
        f64::from(value.min),
        f64::from(value.max),
        1.0,
        value.text.clone(),
    )
}

pub(crate) fn set_segment_error(semantics: &mut ControlSemantics, error: Option<NodeId>) {
    semantics.state.insert(PseudoState::INVALID);
    semantics.properties_mut().error_message = error;
}

fn spin_button(value: f64, min: f64, max: f64, step: f64, text: SmolStr) -> ControlSemantics {
    let mut semantics = ControlSemantics {
        role: SemanticsRole::SpinButton,
        actions: SemanticsActions::SET_VALUE
            | SemanticsActions::INCREMENT
            | SemanticsActions::DECREMENT,
        numeric: Some(SemanticsNumeric {
            value,
            min,
            max,
            step,
        }),
        ..Default::default()
    };
    semantics.properties_mut().valuetext = Some(text);
    semantics
}
