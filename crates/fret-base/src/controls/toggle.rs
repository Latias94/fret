use fret_core::{
    ChangeReason, EditPhase, FocusMode, PseudoState, UiTree, input::ControlKeys,
    semantics::SemanticsRole,
};
use fret_data::{SandboxTags, UiValue, schema::PartId};

use crate::{
    ControlKind, ControlPartSpec, ControlPortSpec, ControlProjector, ControlReadView, ControlSpec,
    ControlState, EditProposal, PartCardinality, PortKind, StepOutput,
    projector::{Projection, activatable, activation},
    registry::{TRIGGER, project as projection_spec, schema_parts, value_ports},
};

const VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Bool);
const ICON: PartId = PartId("icon");
const PARTS: [ControlPartSpec; 2] = [
    ControlPartSpec::new(TRIGGER.0, PartCardinality::One),
    ControlPartSpec::new(ICON.0, PartCardinality::ZeroOrOne),
];
const STATUS: &[&str] = &["data-state", "data-invalid", "data-disabled"];
const PRESSED_STATUS: &[&str] = &[
    "data-state",
    "data-invalid",
    "data-disabled",
    "data-pressed",
];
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
        projection_spec(Some(TRIGGER), SemanticsRole::Button, STATE, PRESSED_STATUS),
        projection_spec(
            Some(ICON),
            SemanticsRole::Box,
            PseudoState::empty(),
            &["data-state"],
        ),
    ],
    focus_owner: Some(TRIGGER),
    active_descendant_target: None,
    keyed_parts: &[],
    visual_outputs: STATUS,
    parked_input_keepalive: false,
    metadata: crate::spec::TagMetadata::RESETTABLE,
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
                UiValue::Bool(*view.accepted != UiValue::Bool(true)),
                EditPhase::Commit,
                ChangeReason::TriggerToggle,
            )),
            ..Default::default()
        },
    }
}

pub(crate) fn project(projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
    let pressed = *control.controlled_value().accepted == UiValue::Bool(true);
    let state = if pressed { "checked" } else { "unchecked" };
    let trigger = control.part(TRIGGER);
    for (node, part) in (trigger != Some(control.root))
        .then_some((control.root, None))
        .into_iter()
        .chain(trigger.map(|node| (node, Some(TRIGGER))))
    {
        let mut projection = Projection {
            pseudo: control.projected_state(),
            state: Some(state),
            ..Default::default()
        };
        projection.pseudo.set(PseudoState::CHECKED, pressed);
        if part.is_some() {
            activation(tree, node, FocusMode::All, ControlKeys::SPACE);
            tree.set_strict_pointer_tap(node, true);
            projection.semantics.actions = activatable(control.writable());
            projection.semantics.pressed = Some(pressed);
            projection.attr("data-pressed", if pressed { "true" } else { "false" });
        }
        projector.project(tree, control.spec, node, part, projection);
    }
    if let Some(icon) = control.part(ICON) {
        projector.project(
            tree,
            control.spec,
            icon,
            Some(ICON),
            Projection {
                state: Some(state),
                ..Default::default()
            },
        );
    }
}
