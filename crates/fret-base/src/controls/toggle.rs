use fret_core::{FocusMode, PseudoState, UiTree, input::ControlKeys};
use fret_data::UiValue;

use crate::{
    ControlProjector, ControlState,
    projector::{Projection, activatable, activation},
    registry::TRIGGER,
};

pub(crate) fn activate(displayed: &UiValue) -> UiValue {
    UiValue::Bool(displayed != &UiValue::Bool(true))
}

pub(crate) fn project(projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
    for (node, part) in std::iter::once((control.root, None))
        .chain(control.part(TRIGGER).map(|node| (node, Some(TRIGGER))))
    {
        let mut projection = Projection {
            pseudo: control.projected_state(),
            state: Some(match control.displayed_value() {
                UiValue::Bool(true) => "checked",
                UiValue::Bool(false) => "unchecked",
                _ => "unset",
            }),
            ..Default::default()
        };
        projection.pseudo.set(
            PseudoState::CHECKED,
            control.accepted == UiValue::Bool(true),
        );
        if part.is_some() {
            activation(tree, node, FocusMode::All, ControlKeys::empty());
            projection.semantics.actions = activatable(control.port.writable());
        }
        projector.project(tree, control.spec, node, part, projection);
    }
}
