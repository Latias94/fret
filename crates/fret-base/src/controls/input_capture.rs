use std::time::Duration;

use fret_core::{PseudoState, UiTree, semantics::SemanticsRole};
use fret_data::DataStore;

use crate::{
    BaseRuntime, ControlId, ControlKind, ControlPartSpec, ControlProjector, ControlSpec,
    ControlState, PartCardinality,
    projector::Projection,
    registry::{project, schema_parts},
    runtime::RoutedInput,
};

const PARTS: [ControlPartSpec; 1] = [ControlPartSpec::new("trigger", PartCardinality::ZeroOrOne)];

pub(crate) const SPEC: ControlSpec = ControlSpec {
    parts: &PARTS,
    schema_parts: &schema_parts(PARTS),
    projections: &[project(
        None,
        SemanticsRole::Group,
        PseudoState::empty(),
        &[],
    )],
    ..ControlSpec::leaf("input_capture", ControlKind::InputCapture)
};

#[derive(Debug, Default)]
pub(crate) struct InputCapture;

impl InputCapture {
    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        projector.project(tree, &SPEC, control.root, None, Projection::default());
    }

    pub(in crate::runtime) fn route(
        _runtime: &mut BaseRuntime,
        _id: ControlId,
        _input: &mut RoutedInput<'_>,
    ) -> bool {
        false
    }

    pub(crate) fn advance(
        _runtime: &mut BaseRuntime,
        _tree: &mut UiTree,
        _store: &mut DataStore,
        _id: ControlId,
        _elapsed: Duration,
    ) {
    }
}
