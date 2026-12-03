use fret_core::{NodeId, PseudoState as P, UiTree, semantics::SemanticsRole as Role};
use fret_data::{
    SandboxTags, ValueKind,
    patch::{CustomTagSpec, MountedBlueprint},
    schema::{PartSpec, PropSpec, PropType},
};
use slotmap::new_key_type;

use crate::{
    ControlKind, ControlPartSpec, ControlPortSpec, ControlSpec, PartCardinality as Count, PartId,
    PortKind, ProjectionSpec,
};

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

pub(crate) const fn schema_parts<const COUNT: usize>(
    parts: [ControlPartSpec; COUNT],
) -> [PartSpec; COUNT] {
    let mut result = [PartSpec::optional(""); COUNT];
    let mut index = 0;
    while index < COUNT {
        result[index] = parts[index].to_part_spec();
        index += 1;
    }
    result
}

const STATUS: &[&str] = &["data-state", "data-invalid", "data-disabled"];
const ORIENTED: &[&str] = &["data-orientation", "data-invalid", "data-disabled"];
const SELECTION: &[&str] = &["data-state", "data-active", "data-invalid", "data-disabled"];
const NUMBER: &[&str] = &[
    "data-state",
    "data-invalid",
    "data-disabled",
    "data-scrubbing",
];
pub(crate) const fn project(
    part: Option<PartId>,
    role: Role,
    pseudo_states: P,
    state_attrs: &'static [&'static str],
) -> ProjectionSpec {
    ProjectionSpec {
        part,
        role,
        pseudo_states,
        state_attrs,
    }
}

pub(crate) const fn action_port(name: &'static str) -> ControlPortSpec {
    ControlPortSpec {
        name,
        kind: PortKind::Action,
        default_prop: None,
        request_action: None,
    }
}

pub(crate) const fn value_ports(value: ControlPortSpec) -> [ControlPortSpec; 2] {
    let Some(name) = value.request_action else {
        panic!("missing request action")
    };
    [value, action_port(name)]
}

const TOGGLE_VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Bool);
const TOGGLE_PARTS: [ControlPartSpec; 1] = [ControlPartSpec::new(TRIGGER.0, Count::One)];
const TOGGLE: ControlSpec = ControlSpec {
    tag: "toggle",
    kind: ControlKind::Toggle,
    sandbox_tag: SandboxTags::BOX,
    parts: &TOGGLE_PARTS,
    ports: &value_ports(TOGGLE_VALUE),
    schema_parts: &schema_parts(TOGGLE_PARTS),
    properties: &TOGGLE_VALUE.value_properties(),
    projections: &[
        project(None, Role::Box, P::CHECKED.union(P::INVALID), STATUS),
        project(
            Some(TRIGGER),
            Role::Switch,
            P::CHECKED.union(P::INVALID),
            STATUS,
        ),
    ],
};

const TABS_VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::String);
const TABS_PARTS: [ControlPartSpec; 5] = [
    ControlPartSpec::new(STRIP.0, Count::ZeroOrOne),
    ControlPartSpec::new(TAB.0, Count::OneOrMore),
    ControlPartSpec::new(PANEL.0, Count::ZeroOrMore),
    ControlPartSpec::new(CLOSE.0, Count::ZeroOrMore),
    ControlPartSpec::new(INDICATOR.0, Count::ZeroOrOne),
];
const TABS: ControlSpec = ControlSpec {
    tag: "tabs",
    kind: ControlKind::Tabs,
    sandbox_tag: SandboxTags::BOX,
    parts: &TABS_PARTS,
    ports: &[
        value_ports(TABS_VALUE)[0],
        value_ports(TABS_VALUE)[1],
        action_port("close"),
    ],
    schema_parts: &schema_parts(TABS_PARTS),
    properties: &[
        TABS_VALUE.value_properties()[0],
        TABS_VALUE.value_properties()[1],
        PropSpec::new("orientation", PropType::Enum(&["horizontal", "vertical"])),
        PropSpec::new("activation", PropType::Enum(&["automatic", "manual"])),
        PropSpec::new(
            "keep-lifecycle",
            PropType::Enum(&["keep", "release", "destroy"]),
        ),
        PropSpec::new(
            "indicator-space",
            PropType::Enum(&["layout", "transformed"]),
        ),
        PropSpec::new("indicator-duration", PropType::Scalar),
    ],
    projections: &[
        project(None, Role::Tabs, P::INVALID, ORIENTED),
        project(Some(STRIP), Role::Tabs, P::INVALID, ORIENTED),
        project(
            Some(TAB),
            Role::Tab,
            P::SELECTED.union(P::INVALID),
            SELECTION,
        ),
        project(Some(PANEL), Role::TabPanel, P::INVALID, SELECTION),
        project(Some(CLOSE), Role::Button, P::empty(), STATUS),
        project(Some(INDICATOR), Role::Box, P::empty(), &[]),
    ],
};

const NUMBER_VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Number);
const NUMBER_PARTS: [ControlPartSpec; 6] = [
    ControlPartSpec::new(INPUT.0, Count::One),
    ControlPartSpec::new(HANDLE.0, Count::ZeroOrOne),
    ControlPartSpec::new(DECREASE.0, Count::ZeroOrOne),
    ControlPartSpec::new(INCREASE.0, Count::ZeroOrOne),
    ControlPartSpec::new(NUMBER_FILL.0, Count::ZeroOrOne),
    ControlPartSpec::new(NUMBER_FEEDBACK.0, Count::ZeroOrOne),
];
const DRAG_NUMBER: ControlSpec = ControlSpec {
    tag: "drag_number",
    kind: ControlKind::DragNumber,
    sandbox_tag: SandboxTags::BOX,
    parts: &NUMBER_PARTS,
    ports: &value_ports(NUMBER_VALUE),
    schema_parts: &schema_parts(NUMBER_PARTS),
    properties: &[
        NUMBER_VALUE.value_properties()[0],
        NUMBER_VALUE.value_properties()[1],
        PropSpec::new("min", PropType::Scalar),
        PropSpec::new("max", PropType::Scalar),
        PropSpec::new("step", PropType::Scalar),
        PropSpec::new("drag-speed", PropType::Scalar),
        PropSpec::new("integer", PropType::Bool),
        PropSpec::new("soft-min", PropType::Scalar),
        PropSpec::new("soft-max", PropType::Scalar),
        PropSpec::new("snap-step", PropType::Scalar),
        PropSpec::new("log-scale", PropType::Bool),
        PropSpec::new("relative", PropType::Bool),
        PropSpec::new("hide-scrub-cursor", PropType::Bool),
        PropSpec::new("precision", PropType::Value(ValueKind::I64)),
        PropSpec::new("unit", PropType::Text),
    ],
    projections: &[
        project(None, Role::Box, P::INVALID, NUMBER),
        project(Some(INPUT), Role::SpinButton, P::INVALID, NUMBER),
        project(Some(HANDLE), Role::Box, P::INVALID, NUMBER),
        project(Some(DECREASE), Role::Button, P::INVALID, NUMBER),
        project(Some(INCREASE), Role::Button, P::INVALID, NUMBER),
    ],
};

macro_rules! catalog {
    ($($spec:path $(=> $alias:literal)?),+ $(,)?) => {
        pub const CONTROL_SPECS: &[ControlSpec] = &[$($spec),+];
        pub const CONTROL_TAGS: &[CustomTagSpec] = &[
            $($spec.to_custom_tag_spec(), $(aliased_tag(&$spec, $alias),)?)+
        ];

        fn control_spec(tag: &str) -> Option<&'static ControlSpec> {
            match tag {
                $($($alias => Some(&$spec),)?)+
                _ => CONTROL_SPECS.iter().find(|spec| spec.tag == tag),
            }
        }
    };
}

const fn aliased_tag(spec: &ControlSpec, alias: &'static str) -> CustomTagSpec {
    let mut tag = spec.to_custom_tag_spec();
    tag.tag = alias;
    tag
}

use crate::runtime::{
    choices, collection, disclosure, form, layers, menus, range, toasts, tree_view,
};

catalog![
    choices::BUTTON,
    choices::HOLD_BUTTON,
    TOGGLE => "base_toggle",
    choices::TOGGLE_GROUP,
    choices::CHECKBOX,
    choices::CHECKBOX_GROUP,
    choices::SWITCH,
    choices::RADIO_GROUP,
    choices::TOOLBAR,
    form::FIELD,
    form::FIELDSET,
    form::FORM,
    DRAG_NUMBER => "base_drag_number",
    range::SLIDER => "base_slider",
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
    TABS => "base_tabs",
    menus::MENU => "base_menu",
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
];

pub(crate) fn mounted_spec(mount: &MountedBlueprint, node: NodeId) -> Option<&'static ControlSpec> {
    let tag = mount
        .is_live_node(node)
        .then(|| mount.tag(node))
        .flatten()?;
    let spec = control_spec(tag)?;
    mount
        .module()
        .custom_tags()
        .iter()
        .any(|descriptor| descriptor.tag == tag && descriptor.parts() == spec.schema_parts)
        .then_some(spec)
}

/// Adds the Base descriptors that are not already provided by the caller.
/// The `base_*` names disambiguate descriptors with the same tag in a shared document.
pub fn control_tags_with(other: &[CustomTagSpec]) -> impl Iterator<Item = CustomTagSpec> + '_ {
    other.iter().copied().chain(
        CONTROL_TAGS
            .iter()
            .copied()
            .filter(|base| !other.iter().any(|tag| tag.tag == base.tag)),
    )
}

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

pub(crate) fn boundary(tree: &UiTree, mount: &MountedBlueprint, node: NodeId) -> Option<NodeId> {
    std::iter::successors(tree.parent(node), |&parent| tree.parent(parent))
        .take_while(|&parent| mount.is_live_node(parent))
        .find(|&parent| {
            mount.tag(parent).is_some_and(|name| {
                mount
                    .module()
                    .custom_tags()
                    .iter()
                    .any(|tag| tag.tag == name && tag.is_part_boundary())
            })
        })
}
