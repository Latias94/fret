use fret_core::{
    FocusMode, NodeId, NodeKind, UiTree,
    input::ControlKeys,
    semantics::{SemanticsActions, SemanticsNumeric},
};
use fret_data::UiValue;

use crate::{
    ControlProjector, ControlState, DraftPhase,
    projector::{Projection, activation},
    registry::{HANDLE, INPUT},
    write::Draft,
};

#[derive(Debug, Clone, Copy)]
pub(crate) struct DragNumber {
    min: f64,
    max: f64,
    step: f64,
    pub speed: f64,
    integer: bool,
}

impl Default for DragNumber {
    fn default() -> Self {
        Self {
            min: -f64::MAX,
            max: f64::MAX,
            step: 1.0,
            speed: 1.0,
            integer: false,
        }
    }
}

pub(crate) fn scalar(value: &UiValue) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_i64().map(|value| value as f64))
        .filter(|value| value.is_finite())
}

impl DragNumber {
    pub fn from_props(prop: impl Fn(&str) -> UiValue) -> Self {
        let min = scalar(&prop("min")).unwrap_or(-f64::MAX);
        let max = scalar(&prop("max")).unwrap_or(f64::MAX).max(min);
        let step = scalar(&prop("step"))
            .filter(|&value| value > 0.0)
            .unwrap_or(1.0);
        let speed = scalar(&prop("drag-speed"))
            .filter(|&value| value > 0.0)
            .unwrap_or(step);
        Self {
            min,
            max,
            step,
            speed,
            integer: prop("integer") == UiValue::Bool(true),
        }
    }

    pub fn value(self, value: f64) -> UiValue {
        let value = value.clamp(self.min, self.max);
        if self.integer {
            UiValue::I64(value.round() as i64)
        } else {
            UiValue::F64(value)
        }
    }

    pub fn parse(self, text: &str) -> Option<UiValue> {
        let value: f64 = text.trim().parse().ok()?;
        value.is_finite().then(|| self.value(value))
    }

    pub fn numeric(self, value: &UiValue) -> SemanticsNumeric {
        SemanticsNumeric {
            value: scalar(value).unwrap_or(0.0).clamp(self.min, self.max),
            min: self.min,
            max: self.max,
            step: self.step,
        }
    }

    pub fn project(self, projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
        let scrubbing = control
            .draft
            .as_ref()
            .is_some_and(|draft| draft.scrub.is_some());
        let state = if scrubbing {
            "scrubbing"
        } else if control.draft.is_some() {
            "editing"
        } else {
            "idle"
        };
        let projection = || Projection {
            pseudo: control.projected_state(),
            state: Some(state),
            scrubbing,
            ..Default::default()
        };
        projector.project(tree, control.spec, control.root, None, projection());
        if let Some(handle) = control.part(HANDLE) {
            projector.project(tree, control.spec, handle, Some(HANDLE), projection());
        }
        if let Some(input) = control.part(INPUT) {
            self.ensure_editor(tree, input);
            activation(tree, input, FocusMode::All, ControlKeys::VERTICAL);
            let mut projection = projection();
            projection.semantics.numeric = Some(self.numeric(&control.accepted));
            if control.writable() {
                projection.semantics.actions = SemanticsActions::SET_VALUE
                    | SemanticsActions::INCREMENT
                    | SemanticsActions::DECREMENT;
            }
            projector.project(tree, control.spec, input, Some(INPUT), projection);
            if tree.marked_range_utf16(input).is_none() {
                let text = control
                    .draft
                    .as_ref()
                    .filter(|draft| draft.phase != DraftPhase::AwaitingReceipt)
                    .and_then(|draft| draft.text.clone())
                    .unwrap_or_else(|| label(control.displayed_value()));
                if !matches!(tree.kind(input), Some(NodeKind::Text(current)) if *current == text) {
                    let _ = tree
                        .node_mut(input)
                        .and_then(|mut node| node.set_text(text));
                }
            }
        }
    }

    fn ensure_editor(self, tree: &mut UiTree, input: NodeId) {
        if !matches!(tree.kind(input), Some(NodeKind::Text(_))) {
            let _ = tree.node_mut(input).and_then(|mut node| node.set_text(""));
        }
        if tree
            .text_edit(input)
            .and_then(|edit| edit.config())
            .is_none()
        {
            tree.set_text_input(input, Some(Default::default()));
        }
    }
}

pub(crate) fn label(value: &UiValue) -> smol_str::SmolStr {
    match value {
        UiValue::I64(value) => value.to_string().into(),
        UiValue::F64(value) => value.to_string().into(),
        _ => Default::default(),
    }
}

pub(crate) fn committed_text(
    tree: &UiTree,
    node: NodeId,
    draft: Option<&Draft>,
) -> Option<smol_str::SmolStr> {
    tree.text_edit(node)
        .filter(|edit| edit.is_editing())
        .map(|edit| edit.draft().into())
        .or_else(|| draft.and_then(|draft| draft.text.clone()))
        .or_else(|| match tree.kind(node) {
            Some(NodeKind::Text(text)) => Some(text.clone()),
            _ => None,
        })
}
