use fret_core::{NodeId, PseudoState as P, UiTree, semantics::SemanticsRole as Role};
use fret_data::{
    SandboxTags,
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
pub(crate) const TAB: PartId = PartId("tab");
pub(crate) const PANEL: PartId = PartId("panel");
pub(crate) const INPUT: PartId = PartId("input");
pub(crate) const HANDLE: PartId = PartId("handle");

const fn schema_parts<const COUNT: usize>(parts: [ControlPartSpec; COUNT]) -> [PartSpec; COUNT] {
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
const fn project(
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

const fn value_ports(value: ControlPortSpec) -> [ControlPortSpec; 2] {
    let Some(name) = value.request_action else {
        panic!("missing request action")
    };
    [
        value,
        ControlPortSpec {
            name,
            kind: PortKind::Action,
            default_prop: None,
            request_action: None,
        },
    ]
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
const TABS_PARTS: [ControlPartSpec; 3] = [
    ControlPartSpec::new(STRIP.0, Count::ZeroOrOne),
    ControlPartSpec::new(TAB.0, Count::OneOrMore),
    ControlPartSpec::new(PANEL.0, Count::OneOrMore),
];
const TABS: ControlSpec = ControlSpec {
    tag: "tabs",
    kind: ControlKind::Tabs,
    sandbox_tag: SandboxTags::BOX,
    parts: &TABS_PARTS,
    ports: &value_ports(TABS_VALUE),
    schema_parts: &schema_parts(TABS_PARTS),
    properties: &[
        TABS_VALUE.value_properties()[0],
        TABS_VALUE.value_properties()[1],
        PropSpec::new("orientation", PropType::Enum(&["horizontal", "vertical"])),
        PropSpec::new("activation", PropType::Enum(&["automatic", "manual"])),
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
    ],
};

const NUMBER_VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Number);
const NUMBER_PARTS: [ControlPartSpec; 2] = [
    ControlPartSpec::new(INPUT.0, Count::One),
    ControlPartSpec::new(HANDLE.0, Count::ZeroOrOne),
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
    ],
    projections: &[
        project(None, Role::Box, P::INVALID, NUMBER),
        project(Some(INPUT), Role::SpinButton, P::INVALID, NUMBER),
        project(Some(HANDLE), Role::Box, P::INVALID, NUMBER),
    ],
};

pub const CONTROL_SPECS: &[ControlSpec] = &[TOGGLE, TABS, DRAG_NUMBER];
pub const CONTROL_TAGS: &[CustomTagSpec] = &[
    TOGGLE.to_custom_tag_spec(),
    TABS.to_custom_tag_spec(),
    DRAG_NUMBER.to_custom_tag_spec(),
];

pub(crate) fn mounted_spec(mount: &MountedBlueprint, node: NodeId) -> Option<&'static ControlSpec> {
    let tag = mount
        .is_live_node(node)
        .then(|| mount.tag(node))
        .flatten()?;
    let spec = CONTROL_SPECS.iter().find(|spec| spec.tag == tag)?;
    mount
        .module()
        .custom_tags()
        .iter()
        .any(|tag| tag.tag == spec.tag && tag.parts() == spec.schema_parts)
        .then_some(spec)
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
