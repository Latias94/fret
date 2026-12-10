use fret_core::NodeId;
use fret_data::patch::CustomTagSpec;
use slotmap::new_key_type;

pub(crate) use crate::spec::{action_port, project, schema_parts, value_ports};
use crate::{ControlSpec, PartId};

new_key_type! {
    /// Generational handle for a live controller. Look it up in the runtime that issued it.
    pub struct ControlId;
}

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
        /// Runtime specifications for every built-in control tag.
        pub const CONTROL_SPECS: &[ControlSpec] = &[$($spec),+];
        /// Built-in tag descriptors for compiling and mounting authored controls.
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

/// Identifies a named part on a retained controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartOwner {
    /// Controller the part is attached to.
    pub control: ControlId,
    /// Authored role of the attachment within that controller.
    pub part: PartId,
}

/// A live attachment of an authored part to a tree node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartBinding {
    /// Controller and part name that own the binding.
    pub owner: PartOwner,
    /// Node currently filling the role.
    pub node: NodeId,
}

/// Changes to the controller part index during mount reconciliation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartDelta {
    /// A part acquired a new binding.
    Added(PartBinding),
    /// A part's binding was retired.
    Removed(PartBinding),
    /// A node changed roles, or a singleton role moved to a different node.
    Retargeted {
        /// Binding before reconciliation.
        previous: PartBinding,
        /// Binding after reconciliation.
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
            for part in tag.parts() {
                assert!(
                    part.name.split('_').all(|word| {
                        !word.is_empty()
                            && word
                                .bytes()
                                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
                    }) && part
                        .name
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_lowercase),
                    "{} has a part outside the v1 identifier grammar: {}",
                    tag.tag,
                    part.name
                );
            }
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
            .find(|part| part.id == "safe_action")
            .unwrap();
        assert_eq!(safe.placement, Placement::DescendantOf);
        assert_eq!(safe.parent.as_deref(), Some("content"));
    }
}
