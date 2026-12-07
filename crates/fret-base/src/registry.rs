use fret_core::NodeId;
use fret_data::patch::CustomTagSpec;
use slotmap::new_key_type;

pub(crate) use crate::spec::{action_port, project, schema_parts, value_ports};
use crate::{ControlSpec, PartId};

new_key_type! { pub struct ControlId; }

pub(crate) const TRIGGER: PartId = PartId("trigger");
pub(crate) const STRIP: PartId = PartId("strip");
pub(crate) const CLOSE: PartId = PartId("close");
pub(crate) const DECREASE: PartId = PartId("decrease");
pub(crate) const INCREASE: PartId = PartId("increase");
pub(crate) const TAB: PartId = PartId("tab");
pub(crate) const PANEL: PartId = PartId("panel");
pub(crate) const INPUT: PartId = PartId("input");
pub(crate) const NUMBER_FILL: PartId = PartId("fill");
pub(crate) const NUMBER_FEEDBACK: PartId = PartId("feedback");
pub(crate) const HANDLE: PartId = PartId("handle");
pub(crate) const ITEM: PartId = PartId("item");
pub(crate) const CONTENT: PartId = PartId("content");
pub(crate) const INDICATOR: PartId = PartId("indicator");

macro_rules! catalog {
    ($($spec:path),+ $(,)?) => {
        pub const CONTROL_SPECS: &[ControlSpec] = &[$($spec),+];
        pub const CONTROL_TAGS: &[CustomTagSpec] = &[$($spec.to_custom_tag_spec()),+];
    };
}

use crate::{
    controls::{carousel, drag_number, input_capture, slot_transfer, tabs, toggle, typewriter},
    runtime::{choices, collection, disclosure, form, layers, menus, range, toasts, tree_view},
};

catalog![
    choices::BUTTON,
    choices::HOLD_BUTTON,
    toggle::SPEC,
    choices::TOGGLE_GROUP,
    choices::CHECKBOX,
    choices::CHECKBOX_GROUP,
    choices::SWITCH,
    choices::RADIO_GROUP,
    choices::TOOLBAR,
    form::FIELD,
    form::FIELDSET,
    form::FORM,
    form::PIN_INPUT,
    drag_number::SPEC,
    range::SLIDER,
    range::SPLIT_PANE,
    range::SCROLL_BAR,
    range::SCROLL_AREA,
    collection::LISTBOX,
    collection::SELECT,
    collection::COMBOBOX,
    collection::AUTOCOMPLETE,
    collection::COMMAND_PALETTE,
    disclosure::COLLAPSIBLE,
    disclosure::ACCORDION,
    tabs::SPEC,
    menus::MENU,
    menus::MENU_BAR,
    menus::CONTEXT_MENU,
    menus::MENU_ITEM,
    menus::MENU_ITEM_CHECKBOX,
    menus::MENU_ITEM_RADIO,
    menus::RADIAL_MENU,
    layers::DIALOG,
    layers::ALERT_DIALOG,
    layers::SHEET,
    layers::DRAWER,
    layers::POPOVER,
    layers::TOOLTIP,
    layers::HOVER_CARD,
    toasts::TOAST_VIEWPORT,
    toasts::METER,
    tree_view::TREE_VIEW,
    carousel::SPEC,
    typewriter::SPEC,
    slot_transfer::SPEC,
    input_capture::SPEC,
];

const _: () = assert!(CONTROL_TAGS.len() == 47);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartOwner {
    pub control: ControlId,
    pub part: PartId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartBinding {
    pub owner: PartOwner,
    pub node: NodeId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartDelta {
    Added(PartBinding),
    Removed(PartBinding),
    /// A node changed roles, or a singleton role moved to a different node.
    Retargeted {
        previous: PartBinding,
        current: PartBinding,
    },
}

/// All built-in controls in the data-only authoring registry.
pub fn builtin_descriptor_catalog()
-> Result<fret_data::schema::DescriptorCatalog, fret_data::schema::DescriptorError> {
    let mut catalog = fret_data::schema::DescriptorCatalog::default();
    for tag in CONTROL_TAGS {
        catalog.register(
            tag.authoring_descriptor()
                .expect("built-in control descriptor"),
        )?;
    }
    Ok(catalog)
}

#[cfg(test)]
mod descriptor_tests {
    #[test]
    fn builtin_catalog_is_valid() {
        let catalog = super::builtin_descriptor_catalog().unwrap();
        assert_eq!(catalog.iter().count(), super::CONTROL_TAGS.len());
        for tag in super::CONTROL_TAGS {
            catalog.validate_runtime(tag, "fret-base").unwrap();
        }
        use fret_data::schema::{BindingMode, PayloadDescriptor, Placement};
        let palette = catalog.get("fret-base", "command_palette").unwrap();
        assert!(
            palette
                .properties
                .iter()
                .find(|prop| prop.key == "open")
                .unwrap()
                .modes
                .contains(&BindingMode::Write)
        );
        for key in ["placement-inset", "backdrop-blur"] {
            assert_eq!(
                palette
                    .properties
                    .iter()
                    .find(|prop| prop.key == key)
                    .unwrap()
                    .kind,
                "Length"
            );
        }
        let tree = catalog.get("fret-base", "tree_view").unwrap();
        assert!(
            matches!(&tree.events.iter().find(|event| event.key == "rename").unwrap().payload, PayloadDescriptor::Value { kind, nullable: false, .. } if kind == "Object")
        );
        let dialog = catalog.get("fret-base", "alert_dialog").unwrap();
        let safe = dialog
            .parts
            .iter()
            .find(|part| part.id == "safe-action")
            .unwrap();
        assert_eq!(safe.placement, Placement::DescendantOf);
        assert_eq!(safe.parent.as_deref(), Some("content"));
    }
}
