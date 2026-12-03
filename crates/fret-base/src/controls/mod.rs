pub(crate) mod drag_number;
pub(crate) mod tabs;
pub(crate) mod toggle;

use fret_core::{NodeId, UiTree};
use fret_data::UiValue;

use crate::{
    ControlKind, ControlProjector, ControlState,
    runtime::{
        choices::Choices, collection::Collection, disclosure::Disclosure, form::FormBehavior,
        layers::Layers, menus::Menus, range::Range, toasts::Feedback, tree_view::TreeView,
    },
};

#[derive(Debug)]
pub(crate) enum Behavior {
    Toggle,
    Tabs(Box<tabs::Tabs>),
    DragNumber(drag_number::DragNumber),
    Choices(Box<Choices>),
    Form(Box<FormBehavior>),
    Range(Box<Range>),
    Collection(Box<Collection>),
    Disclosure(Box<Disclosure>),
    Menus(Box<Menus>),
    Layers(Box<Layers>),
    Feedback(Box<Feedback>),
    TreeView(Box<TreeView>),
}

impl Behavior {
    pub fn new(kind: ControlKind) -> Self {
        match kind {
            ControlKind::Toggle => Self::Toggle,
            ControlKind::Tabs => Self::Tabs(Box::default()),
            ControlKind::DragNumber => Self::DragNumber(drag_number::DragNumber::default()),
            ControlKind::Button
            | ControlKind::HoldButton
            | ControlKind::Switch
            | ControlKind::Checkbox
            | ControlKind::CheckboxGroup
            | ControlKind::RadioGroup
            | ControlKind::ToggleGroup
            | ControlKind::Toolbar => Self::Choices(Box::new(Choices::new(kind))),
            ControlKind::Field | ControlKind::Fieldset | ControlKind::Form => {
                Self::Form(Box::new(FormBehavior::new(kind)))
            }
            ControlKind::Slider
            | ControlKind::SplitPane
            | ControlKind::ScrollBar
            | ControlKind::ScrollArea => Self::Range(Box::new(Range::new(kind))),
            ControlKind::Listbox
            | ControlKind::Select
            | ControlKind::Combobox
            | ControlKind::Autocomplete
            | ControlKind::CommandPalette => Self::Collection(Box::new(Collection::new(kind))),
            ControlKind::Collapsible | ControlKind::Accordion => {
                Self::Disclosure(Box::new(Disclosure::new(kind)))
            }
            ControlKind::Menu
            | ControlKind::MenuBar
            | ControlKind::ContextMenu
            | ControlKind::MenuItem
            | ControlKind::MenuItemCheckbox
            | ControlKind::MenuItemRadio
            | ControlKind::RadialMenu => Self::Menus(Box::new(Menus::new(kind))),
            ControlKind::Dialog
            | ControlKind::AlertDialog
            | ControlKind::Sheet
            | ControlKind::Drawer
            | ControlKind::Popover
            | ControlKind::Tooltip
            | ControlKind::HoverCard => Self::Layers(Box::new(Layers::new(kind))),
            ControlKind::ToastViewport | ControlKind::Meter => {
                Self::Feedback(Box::new(Feedback::new(kind)))
            }
            ControlKind::TreeView => Self::TreeView(Box::new(TreeView::new(kind))),
        }
    }

    pub fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        match self {
            Self::Toggle => {}
            Self::Tabs(tabs) => tabs.configure(prop),
            Self::DragNumber(number) => *number = drag_number::DragNumber::from_props(prop),
            Self::Choices(choices) => choices.configure(prop),
            Self::Form(form) => form.configure(prop),
            Self::Range(range) => range.configure(prop),
            Self::Collection(collection) => collection.configure(prop),
            Self::Disclosure(disclosure) => disclosure.configure(prop),
            Self::Menus(menus) => menus.configure(prop),
            Self::Layers(layers) => layers.configure(prop),
            Self::Feedback(feedback) => feedback.configure(prop),
            Self::TreeView(tree) => tree.configure(prop),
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
            Self::Choices(choices) => choices.default_value(),
            Self::Form(form) => form.default_value(),
            Self::Range(range) => range.default_value(),
            Self::Collection(collection) => collection.default_value(),
            Self::Disclosure(disclosure) => disclosure.default_value(),
            Self::Menus(menus) => menus.default_value(),
            Self::Layers(layers) => layers.default_value(),
            Self::Feedback(feedback) => feedback.default_value(),
            Self::TreeView(tree) => tree.default_value(),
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
            _ => None,
        }
    }

    pub fn accepts(&self, value: &UiValue) -> bool {
        match self {
            Self::Toggle => matches!(value, UiValue::Bool(_) | UiValue::Null),
            Self::Tabs(_) => matches!(value, UiValue::Str(_) | UiValue::Null),
            Self::DragNumber(_) => *value == UiValue::Null || drag_number::scalar(value).is_some(),
            Self::Choices(choices) => choices.accepts(value),
            Self::Form(form) => form.accepts(value),
            Self::Range(range) => range.accepts(value),
            Self::Collection(collection) => collection.accepts(value),
            Self::Disclosure(disclosure) => disclosure.accepts(value),
            Self::Menus(menus) => menus.accepts(value),
            Self::Layers(layers) => layers.accepts(value),
            Self::Feedback(feedback) => feedback.accepts(value),
            Self::TreeView(tree) => tree.accepts(value),
        }
    }

    pub fn project(&self, projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
        match self {
            Self::Toggle => toggle::project(projector, tree, control),
            Self::Tabs(tabs) => tabs.project(projector, tree, control),
            Self::DragNumber(number) => number.project(projector, tree, control),
            Self::Choices(choices) => choices.project(projector, tree, control),
            Self::Form(form) => form.project(projector, tree, control),
            Self::Range(range) => range.project(projector, tree, control),
            Self::Collection(collection) => collection.project(projector, tree, control),
            Self::Disclosure(disclosure) => disclosure.project(projector, tree, control),
            Self::Menus(menus) => menus.project(projector, tree, control),
            Self::Layers(layers) => layers.project(projector, tree, control),
            Self::Feedback(feedback) => feedback.project(projector, tree, control),
            Self::TreeView(view) => view.project(projector, tree, control),
        }
    }
}
