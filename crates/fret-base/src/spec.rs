use fret_core::{PseudoState, semantics::SemanticsRole};
use fret_data::{
    SandboxTags,
    patch::CustomTagSpec,
    schema::{PartSpec, PropSpec},
};

pub use fret_data::schema::{
    ControlMetadata, ControlPortSpec, PartId, PartPlacement, PortKind, PortPhase, ProjectionSpec,
};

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

pub(crate) const fn project(
    part: Option<PartId>,
    role: SemanticsRole,
    pseudo_states: PseudoState,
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
        phase: fret_data::schema::PortPhase::Value,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ControlKind {
    Button,
    HoldButton,
    Toggle,
    ToggleGroup,
    Checkbox,
    CheckboxGroup,
    Switch,
    RadioGroup,
    Field,
    Fieldset,
    Form,
    Tabs,
    DragNumber,
    Slider,
    SplitPane,
    ScrollBar,
    ScrollArea,
    Listbox,
    Select,
    Combobox,
    Autocomplete,
    CommandPalette,
    Collapsible,
    Accordion,
    Menu,
    MenuBar,
    ContextMenu,
    MenuItem,
    MenuItemCheckbox,
    MenuItemRadio,
    Toolbar,
    RadialMenu,
    Dialog,
    AlertDialog,
    Sheet,
    Drawer,
    Popover,
    Tooltip,
    HoverCard,
    ToastViewport,
    Meter,
    TreeView,
    PinInput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartCardinality {
    ZeroOrOne,
    One,
    ZeroOrMore,
    OneOrMore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlPartSpec {
    pub name: &'static str,
    pub cardinality: PartCardinality,
    pub placement: PartPlacement,
    pub required_when: Option<&'static str>,
}

impl ControlPartSpec {
    pub const fn new(name: &'static str, cardinality: PartCardinality) -> Self {
        Self {
            name,
            cardinality,
            placement: PartPlacement::Descendant,
            required_when: None,
        }
    }

    pub const fn id(self) -> PartId {
        PartId(self.name)
    }

    pub const fn to_part_spec(self) -> PartSpec {
        let mut part = PartSpec::at_least(
            self.name,
            match self.cardinality {
                PartCardinality::ZeroOrOne | PartCardinality::ZeroOrMore => 0,
                PartCardinality::One | PartCardinality::OneOrMore => 1,
            },
        )
        .with_placement(self.placement);
        part.required_when = self.required_when;
        if matches!(
            self.cardinality,
            PartCardinality::ZeroOrOne | PartCardinality::One
        ) {
            part = part.with_max_count(1);
        }
        part
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ControlSpec {
    pub tag: &'static str,
    pub kind: ControlKind,
    pub sandbox_tag: SandboxTags,
    pub parts: &'static [ControlPartSpec],
    pub ports: &'static [ControlPortSpec],
    pub projections: &'static [ProjectionSpec],
    pub focus_owner: Option<PartId>,
    pub active_descendant_target: Option<PartId>,
    pub keyed_parts: &'static [PartId],
    pub visual_outputs: &'static [&'static str],
    pub parked_input_keepalive: bool,
    pub(crate) schema_parts: &'static [PartSpec],
    pub(crate) properties: &'static [PropSpec],
}

impl ControlSpec {
    pub const fn control_metadata(&self) -> ControlMetadata {
        ControlMetadata {
            focus_owner: self.focus_owner,
            active_descendant_target: self.active_descendant_target,
            keyed_parts: self.keyed_parts,
            visual_outputs: self.visual_outputs,
            parked_input_keepalive: self.parked_input_keepalive,
        }
    }

    pub const fn to_custom_tag_spec(&self) -> CustomTagSpec {
        let tag = CustomTagSpec::new(self.tag, &[])
            .with_sandbox_tag(self.sandbox_tag)
            .with_parts(self.schema_parts)
            .with_properties(self.properties)
            .with_control_metadata(self.ports, self.projections)
            .with_control_behavior(self.control_metadata())
            .with_projected_contract("fret-base", 1);
        match self.kind {
            ControlKind::Combobox => tag.with_value_events(&[("create", "String")]),
            ControlKind::PinInput => tag.with_value_events(&[("complete", "String")]),
            ControlKind::Tabs => tag
                .with_value_events(&[("close", "TabCloseRequest")])
                .with_record_types(tab_event_types),
            ControlKind::Menu
            | ControlKind::MenuBar
            | ControlKind::ContextMenu
            | ControlKind::MenuItem => tag.with_value_events(&[("select", "RowKey?")]),
            ControlKind::TreeView => tag.with_value_events(&[
                ("rename", "Object"),
                ("select", "Value"),
                ("activate", "RowKey"),
                ("expand", "Object"),
                ("toggle", "Object"),
                ("delete", "List<RowKey>"),
                ("drop", "Object"),
            ]),
            _ => tag,
        }
    }

    pub(crate) fn value_port(&self) -> Option<ControlPortSpec> {
        self.ports
            .iter()
            .find(|port| {
                port.kind != PortKind::Action
                    && (port.phase == PortPhase::Value || port.default_prop.is_some())
            })
            .copied()
    }
}

fn tab_event_types() -> Vec<fret_data::schema::TypeDescriptor> {
    vec![fret_data::schema::TypeDescriptor {
        id: "TabCloseRequest".into(),
        codec: "record".into(),
        fields: vec![fret_data::schema::FieldDescriptor {
            key: "key".into(),
            kind: "RowKey".into(),
            nullable: false,
            required: true,
            writable: false,
        }],
    }]
}
