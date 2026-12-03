pub(crate) mod drag_number;
pub(crate) mod tabs;
pub(crate) mod toggle;

use fret_core::{NodeId, UiTree};
use fret_data::UiValue;

use crate::{ControlKind, ControlProjector, ControlState};

#[derive(Debug)]
pub(crate) enum Behavior {
    Toggle,
    Tabs(tabs::Tabs),
    DragNumber(drag_number::DragNumber),
}

impl Behavior {
    pub fn new(kind: ControlKind) -> Self {
        match kind {
            ControlKind::Toggle => Self::Toggle,
            ControlKind::Tabs => Self::Tabs(tabs::Tabs::default()),
            ControlKind::DragNumber => Self::DragNumber(drag_number::DragNumber::default()),
        }
    }

    pub fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        match self {
            Self::Toggle => {}
            Self::Tabs(tabs) => tabs.configure(prop),
            Self::DragNumber(number) => *number = drag_number::DragNumber::from_props(prop),
        }
    }

    pub fn default_value(&self) -> UiValue {
        match self {
            Self::Toggle => UiValue::Bool(false),
            Self::Tabs(tabs) => tabs
                .tabs
                .first()
                .map_or(UiValue::Null, |tab| UiValue::from(tab.key.as_str())),
            Self::DragNumber(number) => number.value(0.0),
        }
    }

    pub fn activation(&self, target: NodeId, displayed: &UiValue) -> Option<UiValue> {
        match self {
            Self::Toggle => Some(toggle::activate(displayed)),
            Self::Tabs(tabs) => tabs
                .tabs
                .iter()
                .find(|entry| entry.header == target)
                .map(|entry| UiValue::from(entry.key.as_str())),
            Self::DragNumber(_) => None,
        }
    }

    pub fn accepts(&self, value: &UiValue) -> bool {
        match self {
            Self::Toggle => matches!(value, UiValue::Bool(_) | UiValue::Null),
            Self::Tabs(_) => matches!(value, UiValue::Str(_) | UiValue::Null),
            Self::DragNumber(_) => *value == UiValue::Null || drag_number::scalar(value).is_some(),
        }
    }

    pub fn project(&self, projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
        match self {
            Self::Toggle => toggle::project(projector, tree, control),
            Self::Tabs(tabs) => tabs.project(projector, tree, control),
            Self::DragNumber(number) => number.project(projector, tree, control),
        }
    }
}
