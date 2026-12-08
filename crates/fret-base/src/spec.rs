use fret_core::{PseudoState, semantics::SemanticsRole};
use fret_data::{
    SandboxTags,
    patch::CustomTagSpec,
    schema::{PartRole, PartSpec, PortDomainSpec, PropSpec, PropertyCoercionSpec, ResetSpec},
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
    Carousel,
    Typewriter,
    SlotTransfer,
    InputCapture,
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
    pub role: PartRole,
    pub routes: &'static [&'static str],
}

impl ControlPartSpec {
    pub const fn new(name: &'static str, cardinality: PartCardinality) -> Self {
        Self {
            name,
            cardinality,
            placement: PartPlacement::Descendant,
            required_when: None,
            role: PartRole::Primary,
            routes: &[],
        }
    }

    pub const fn with_role(mut self, role: PartRole) -> Self {
        self.role = role;
        self
    }

    pub const fn with_routes(mut self, routes: &'static [&'static str]) -> Self {
        self.routes = routes;
        self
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
        .with_placement(self.placement)
        .with_role(self.role)
        .with_routes(self.routes);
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

/// Row adapters may use this reset protocol for controls that opt into it.
pub const VIRTUAL_ROW_RESET: ResetSpec = ResetSpec {
    id: "fret-base.row-reset",
    revoke: &["edits", "input", "timers"],
    restore: &["authored-value", "controller-state"],
};

#[derive(Debug, Clone, Copy)]
pub(crate) struct TagMetadata {
    pub coercions: &'static [PropertyCoercionSpec],
    pub port_domains: &'static [PortDomainSpec],
    pub template_ref_props: &'static [&'static str],
    pub reset: Option<ResetSpec>,
}

impl TagMetadata {
    pub const EMPTY: Self = Self {
        coercions: &[],
        port_domains: &[],
        template_ref_props: &[],
        reset: None,
    };
    pub const RESETTABLE: Self = Self {
        reset: Some(VIRTUAL_ROW_RESET),
        ..Self::EMPTY
    };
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
    pub(crate) metadata: TagMetadata,
}

impl ControlSpec {
    pub(crate) const fn leaf(tag: &'static str, kind: ControlKind) -> Self {
        Self {
            tag,
            kind,
            sandbox_tag: SandboxTags::BOX,
            parts: &[],
            ports: &[],
            projections: &[],
            focus_owner: None,
            active_descendant_target: None,
            keyed_parts: &[],
            visual_outputs: &[],
            parked_input_keepalive: false,
            schema_parts: &[],
            properties: &[],
            metadata: TagMetadata::EMPTY,
        }
    }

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
            .with_projected_contract("fret-base", 1)
            .with_property_coercions(self.metadata.coercions)
            .with_port_domains(self.metadata.port_domains)
            .with_template_ref_props(self.metadata.template_ref_props);
        let tag = if let Some(reset) = self.metadata.reset {
            tag.with_reset_contract(reset)
        } else {
            tag
        };
        match self.kind {
            ControlKind::Listbox => tag.with_adapters(listbox_adapters),
            ControlKind::Select => tag.with_adapters(select_adapters),
            ControlKind::Combobox => tag
                .with_adapters(combobox_adapters)
                .with_value_events(&[("create", "String")]),
            ControlKind::Autocomplete => tag.with_adapters(autocomplete_adapters),
            ControlKind::CommandPalette => tag.with_adapters(command_palette_adapters),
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
            ControlKind::SlotTransfer => tag.with_value_events(&[
                ("transfer", "Object"),
                ("pickup", "RowKey"),
                ("cancel", "RowKey"),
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

/// Virtual adapter identifier registered on `listbox` for virtualized option lists.
pub const LISTBOX_OPTIONS_ADAPTER: &str = "listbox.options";
/// Virtual adapter identifier registered on `select` for virtualized option lists.
pub const SELECT_OPTIONS_ADAPTER: &str = "select.options";
/// Virtual adapter identifier registered on `combobox` for virtualized option lists.
pub const COMBOBOX_OPTIONS_ADAPTER: &str = "combobox.options";
/// Virtual adapter identifier registered on `autocomplete` for virtualized option lists.
pub const AUTOCOMPLETE_OPTIONS_ADAPTER: &str = "autocomplete.options";
/// Virtual adapter identifier registered on `command_palette` for virtualized command lists.
pub const COMMAND_PALETTE_OPTIONS_ADAPTER: &str = "command-palette.options";

fn collection_option_adapter(id: &str, lease: &str) -> Vec<fret_data::schema::AdapterDescriptor> {
    vec![fret_data::schema::AdapterDescriptor {
        id: id.into(),
        viewport: "root".into(),
        topology: fret_data::schema::AdapterTopology::Bounded,
        capacity: 128,
        dimensions: 1,
        row_type: Some("Any".into()),
        cell_type: None,
        writable_fields: Default::default(),
        reset: VIRTUAL_ROW_RESET.id.into(),
        lease: lease.into(),
    }]
}

fn listbox_adapters() -> Vec<fret_data::schema::AdapterDescriptor> {
    collection_option_adapter(LISTBOX_OPTIONS_ADAPTER, "fret-base.listbox.options")
}

fn select_adapters() -> Vec<fret_data::schema::AdapterDescriptor> {
    collection_option_adapter(SELECT_OPTIONS_ADAPTER, "fret-base.select.options")
}

fn combobox_adapters() -> Vec<fret_data::schema::AdapterDescriptor> {
    collection_option_adapter(COMBOBOX_OPTIONS_ADAPTER, "fret-base.combobox.options")
}

fn autocomplete_adapters() -> Vec<fret_data::schema::AdapterDescriptor> {
    collection_option_adapter(
        AUTOCOMPLETE_OPTIONS_ADAPTER,
        "fret-base.autocomplete.options",
    )
}

fn command_palette_adapters() -> Vec<fret_data::schema::AdapterDescriptor> {
    collection_option_adapter(
        COMMAND_PALETTE_OPTIONS_ADAPTER,
        "fret-base.command_palette.options",
    )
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
