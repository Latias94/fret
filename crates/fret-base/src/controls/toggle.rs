use fret_core::{
    ChangeReason, EditPhase, FocusMode, PseudoState, UiTree, input::ControlKeys,
    semantics::SemanticsRole,
};
use fret_data::{SandboxTags, UiValue};

use crate::{
    ControlKind, ControlPartSpec, ControlPortSpec, ControlProjector, ControlReadView, ControlSpec,
    ControlState, EditProposal, PartCardinality, PortKind, StepOutput,
    projector::{Projection, activatable, activation},
    registry::{TRIGGER, project as projection_spec, schema_parts, value_ports},
};

const VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Bool);
const PARTS: [ControlPartSpec; 1] = [ControlPartSpec::new(TRIGGER.0, PartCardinality::One)];
const STATUS: &[&str] = &["data-state", "data-invalid", "data-disabled"];
const STATE: PseudoState = PseudoState::CHECKED.union(PseudoState::INVALID);

pub(crate) const SPEC: ControlSpec = ControlSpec {
    tag: "toggle",
    kind: ControlKind::Toggle,
    sandbox_tag: SandboxTags::BOX,
    parts: &PARTS,
    ports: &value_ports(VALUE),
    schema_parts: &schema_parts(PARTS),
    properties: &VALUE.value_properties(),
    projections: &[
        projection_spec(None, SemanticsRole::Box, STATE, STATUS),
        projection_spec(Some(TRIGGER), SemanticsRole::Switch, STATE, STATUS),
    ],
    focus_owner: Some(TRIGGER),
    active_descendant_target: None,
    keyed_parts: &[],
    visual_outputs: STATUS,
    parked_input_keepalive: false,
};

pub(crate) enum Event {
    Activate,
}

pub(crate) fn step(_state: (), event: Event, view: ControlReadView<'_>) -> StepOutput {
    if !view.writable {
        return StepOutput::default();
    }
    match event {
        Event::Activate => StepOutput {
            proposal: Some(EditProposal::absolute(
                UiValue::Bool(*view.displayed != UiValue::Bool(true)),
                EditPhase::Commit,
                ChangeReason::TriggerToggle,
            )),
            ..Default::default()
        },
    }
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
