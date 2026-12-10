pub(crate) use crate::runtime::carousel;
pub(crate) use crate::runtime::input_capture;
pub(crate) use crate::runtime::slot_transfer;
pub(crate) use crate::runtime::typewriter;
pub(crate) mod drag_number;
pub(crate) mod pointer_lease;
pub(crate) mod tabs;
pub(crate) mod toggle;

use fret_core::{NodeId, UiTree};
use fret_data::{DataStore, UiValue, WriterAuthority};

pub use fret_core::{CollectionTopology, NavDelegate, SelectionCore};

use crate::{
    ControlKind, ControlProjector, ControlReadView, ControlState, EditProposal,
    runtime::{
        choices::Choices, collection::Collection, disclosure::Disclosure, form::FormBehavior,
        layers::Layers, menus::Menus, range::Range, toasts::Feedback, tree_view::TreeView,
    },
};

impl ControlState {
    pub(crate) fn writer_authority(&self, store: &DataStore) -> WriterAuthority {
        if !self.writable() {
            return WriterAuthority::ReadOnly;
        }
        self.port().writer_authority(store)
    }
}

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
    Carousel(Box<carousel::Carousel>),
    Typewriter(Box<typewriter::Typewriter>),
    SlotTransfer(Box<slot_transfer::SlotTransfer>),
    InputCapture(Box<input_capture::InputCapture>),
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
            ControlKind::Field
            | ControlKind::Fieldset
            | ControlKind::Form
            | ControlKind::PinInput => Self::Form(Box::new(FormBehavior::new(kind))),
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
            ControlKind::Carousel => Self::Carousel(Box::default()),
            ControlKind::Typewriter => Self::Typewriter(Box::default()),
            ControlKind::SlotTransfer => Self::SlotTransfer(Box::default()),
            ControlKind::InputCapture => Self::InputCapture(Box::default()),
        }
    }

    pub fn configure(&mut self, prop: impl Fn(&str) -> UiValue, now: std::time::Duration) {
        match self {
            Self::Toggle => {}
            Self::Typewriter(tw) => tw.configure(prop, now),
            Self::SlotTransfer(st) => st.configure(prop),
            Self::InputCapture(cap) => cap.configure(prop),
            Self::Tabs(tabs) => tabs.configure(prop),
            Self::DragNumber(number) => number.configure(prop),
            Self::Choices(choices) => choices.configure(prop),
            Self::Form(form) => form.configure(prop),
            Self::Range(range) => range.configure(prop),
            Self::Collection(collection) => collection.configure(prop),
            Self::Disclosure(disclosure) => disclosure.configure(prop),
            Self::Menus(menus) => menus.configure(prop),
            Self::Layers(layers) => layers.configure(prop),
            Self::Feedback(feedback) => feedback.configure(prop),
            Self::TreeView(tree) => tree.configure(prop),
            Self::Carousel(carousel) => carousel.configure(prop),
        }
    }

    pub fn default_value(&self) -> UiValue {
        match self {
            Self::Toggle => UiValue::Bool(false),
            Self::Carousel(carousel) => carousel.default_value(),
            Self::Typewriter(tw) => tw.default_value(),
            Self::SlotTransfer(st) => st.default_value(),
            Self::InputCapture(cap) => cap.default_value(),
            Self::Tabs(tabs) => tabs
                .tabs
                .first()
                .map_or(UiValue::Null, |tab| tab.row_key.to_value()),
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

    pub fn activation(&self, target: NodeId, view: ControlReadView<'_>) -> Option<EditProposal> {
        match self {
            Self::Toggle => toggle::step((), toggle::Event::Activate, view).proposal,
            Self::Tabs(tabs) => tabs::step(tabs, tabs::Event::Activate(target), view).proposal,
            _ => None,
        }
    }

    pub fn accepts(&self, value: &UiValue) -> bool {
        match self {
            Self::Toggle => matches!(value, UiValue::Bool(_) | UiValue::Null),
            Self::Carousel(carousel) => carousel.accepts(value),
            Self::Typewriter(tw) => tw.accepts(value),
            Self::SlotTransfer(st) => st.accepts(value),
            Self::InputCapture(cap) => cap.accepts(value),
            Self::Tabs(_) => matches!(
                value,
                UiValue::Null | UiValue::Str(_) | UiValue::I64(_) | UiValue::U64(_)
            ),
            Self::DragNumber(number) => number.accepts(value),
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
            Self::Carousel(behavior) => behavior.project(projector, tree, control),
            Self::Typewriter(behavior) => behavior.project(projector, tree, control),
            Self::SlotTransfer(behavior) => behavior.project(projector, tree, control),
            Self::InputCapture(behavior) => behavior.project(projector, tree, control),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use fret_data::{PathOrigin, PathPrivacy, parse_blueprint, patch::MountOptions};

    use super::*;
    use crate::{BaseRuntime, CONTROL_TAGS};

    #[test]
    fn writer_authority_follows_the_winning_port_and_live_occupant() {
        let module = parse_blueprint(
            r#"
            @fret(1)
            struct Row { id: Int; checked: Bool }
            extern remote: Bool = "model.enabled"
            extern seed: List<Row> = "model.rows"
            export component Main() {
                state enabled: Bool = false
                state rows: List<Row> = seed
                toggle &local_slot { frame as export part trigger }
                toggle &local(value <=> enabled) { frame as export part trigger }
                toggle &host(value <=> remote) { frame as export part trigger }
                toggle &read(value: remote) { frame as export part trigger }
                row &rows_source(value <=> rows)
                for item, index in rows key item.id {
                    toggle(key: "projected", value <=> rows[index].checked) { frame as export part trigger }
                }
            }
        "#,
        )
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let host = store.path("model.enabled");
        assert!(store.set(host, UiValue::Bool(true)));
        let seed = store.path("model.rows");
        let row = UiValue::Object(Arc::new(
            [
                ("id".into(), UiValue::I64(1)),
                ("checked".into(), UiValue::Bool(false)),
            ]
            .into_iter()
            .collect(),
        ));
        assert!(store.set(seed, UiValue::List([row].into())));
        let mount = module
            .mount(
                &mut tree,
                &mut store,
                "Main",
                MountOptions {
                    track_changes: true,
                    ..MountOptions::default()
                },
            )
            .unwrap();
        let path = |handle| {
            mount
                .write_binding(mount.named_node(handle).unwrap(), "value")
                .unwrap()
                .path
        };
        let local = path("local");
        let rows = path("rows_source");
        let mut runtime = BaseRuntime::default();
        runtime.set_transactional_row_source(rows);
        runtime.attach(&mut tree, &mut store, &mount).unwrap();

        let [slot, local_toggle, host_toggle, read, projected] =
            ["local_slot", "local", "host", "read", "projected"].map(|handle| {
                let node = mount
                    .named_node(handle)
                    .or_else(|| {
                        mount.live_nodes().find(|&node| {
                            mount
                                .active_prop(&store, node, "key")
                                .as_ref()
                                .and_then(UiValue::as_str)
                                == Some(handle)
                        })
                    })
                    .unwrap();
                tree.occupant_id(node).unwrap()
            });
        let projection = mount.write_binding(projected.node, "value").unwrap().path;
        assert_eq!(store.origin(projection), Some(PathOrigin::Local));
        for (occupant, expected) in [
            (slot, WriterAuthority::LocalSlot),
            (local_toggle, WriterAuthority::MountedLocalPath(local)),
            (host_toggle, WriterAuthority::HostPath(host)),
            (read, WriterAuthority::ReadOnly),
            (
                projected,
                WriterAuthority::ProjectedHostPath {
                    local: projection,
                    host: rows,
                },
            ),
        ] {
            assert_eq!(
                runtime.resolve_writer_authority(&tree, &store, occupant),
                expected
            );
        }

        tree.retire_occupant(slot.node).unwrap();
        assert_eq!(
            runtime.resolve_writer_authority(&tree, &store, slot),
            WriterAuthority::ReadOnly
        );
        assert_eq!(
            runtime.resolve_writer_authority(&tree, &DataStore::new(), host_toggle),
            WriterAuthority::ReadOnly
        );
        assert!(store.set_privacy(host, PathPrivacy::Secret));
        assert_eq!(
            runtime.resolve_writer_authority(&tree, &store, host_toggle),
            WriterAuthority::ReadOnly
        );
    }
}
