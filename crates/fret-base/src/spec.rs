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

/// Identifies the built-in behavior attached for a [`ControlSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ControlKind {
    /// Dispatches an action on activation of the root or its trigger.
    Button,
    /// Dispatches an action after a deliberate hold on its trigger.
    HoldButton,
    /// Flips a pressed value on activation.
    Toggle,
    /// Coordinates selection across a group of toggle items.
    ToggleGroup,
    /// Controls a checked value and can represent an indeterminate state.
    Checkbox,
    /// Coordinates multiple checked items by key.
    CheckboxGroup,
    /// Controls an on/off setting.
    Switch,
    /// Chooses one option in a named set.
    RadioGroup,
    /// Connects an editor to labels, hints, and validation feedback.
    Field,
    /// Groups related fields under a shared legend.
    Fieldset,
    /// Coordinates submission, reset, and field validation.
    Form,
    /// Selects an authored panel by its tab's key.
    Tabs,
    /// Edits a number through scrubbing, stepping, or text input.
    DragNumber,
    /// Changes numeric values by moving one or more thumbs along a track.
    Slider,
    /// Adjusts the division between panes using an interactive separator.
    SplitPane,
    /// Edits a scroll position using a track and thumb.
    ScrollBar,
    /// Couples a scrollable viewport to authored scrollbar parts.
    ScrollArea,
    /// Exposes an inline collection of selectable options.
    Listbox,
    /// Opens an option list from a selection trigger.
    Select,
    /// Edits a query and selects a value from a popup list.
    Combobox,
    /// Suggests completions while the user edits text.
    Autocomplete,
    /// Filters and invokes commands in the captured command context.
    CommandPalette,
    /// Reveals or hides a content part from a trigger.
    Collapsible,
    /// Coordinates disclosure across keyed trigger and content pairs.
    Accordion,
    /// Presents a list of actions in a dismissible layer.
    Menu,
    /// Coordinates focus and opening across a row of menus.
    MenuBar,
    /// Opens a menu for the routed context at the invocation point.
    ContextMenu,
    /// Invokes a selection action within a menu.
    MenuItem,
    /// Toggles a checked value from a menu item.
    MenuItemCheckbox,
    /// Selects a value in a menu's mutually exclusive group.
    MenuItemRadio,
    /// Provides roving focus among related controls.
    Toolbar,
    /// Selects a menu item by direction around an origin.
    RadialMenu,
    /// Presents modal content with managed focus and dismissal.
    Dialog,
    /// Presents a modal decision with an authored safe action.
    AlertDialog,
    /// Presents a dialog layer at the edge of its viewport.
    Sheet,
    /// Presents an edge layer with swipe dismissal support.
    Drawer,
    /// Presents dismissible content anchored to a trigger.
    Popover,
    /// Presents a description when the trigger receives focus or after a hover delay.
    Tooltip,
    /// Presents anchored content with hover entry and leave delays.
    HoverCard,
    /// Presents queued notifications within an authored capacity.
    ToastViewport,
    /// Projects a scalar reading within a declared range.
    Meter,
    /// Navigates and selects rows in a hierarchical collection.
    TreeView,
    /// Coordinates a segmented text entry and reports completion.
    PinInput,
    /// Navigates a collection of slides by selection or scrolling.
    Carousel,
    /// Reveals text incrementally using the caller's clock.
    Typewriter,
    /// Emits transfer requests between keyed slots.
    SlotTransfer,
    /// Captures an input binding after an explicit activation.
    InputCapture,
}

/// Number of authored nodes allowed for a part within one control instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartCardinality {
    /// An optional singleton.
    ZeroOrOne,
    /// A required singleton.
    One,
    /// A repeatable part with no minimum.
    ZeroOrMore,
    /// A repeatable part with at least one occurrence.
    OneOrMore,
}

/// The authored placement and interaction contract for one named control part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlPartSpec {
    /// Name used in the authored part declaration and by [`Self::id`].
    pub name: &'static str,
    /// Bounds on how many nodes may fill this part.
    pub cardinality: PartCardinality,
    /// Allowed location relative to the root or another part.
    pub placement: PartPlacement,
    /// Property that enables the minimum cardinality requirement, if conditional.
    pub required_when: Option<&'static str>,
    /// How the part participates in interaction ownership.
    pub role: PartRole,
    /// Secondary interaction routes a part may claim.
    pub routes: &'static [&'static str],
}

impl ControlPartSpec {
    /// Declares a descendant part with a primary role and no secondary routes.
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

    /// Sets the part's interaction attachment role.
    pub const fn with_role(mut self, role: PartRole) -> Self {
        self.role = role;
        self
    }

    /// Declares the names of the part's secondary interaction routes.
    pub const fn with_routes(mut self, routes: &'static [&'static str]) -> Self {
        self.routes = routes;
        self
    }

    /// Returns the identifier used to look up this part in a mounted control.
    pub const fn id(self) -> PartId {
        PartId(self.name)
    }

    pub(crate) const fn to_part_spec(self) -> PartSpec {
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
    /// Conversions for properties whose compiler type accepts both numbers and lengths.
    /// TagSpec's authored coercions admit only one value kind at bundle mount time.
    pub scalar_coercions: &'static [PropertyCoercionSpec],
    pub port_domains: &'static [PortDomainSpec],
    pub template_ref_props: &'static [&'static str],
    pub reset: Option<ResetSpec>,
}

impl TagMetadata {
    pub const EMPTY: Self = Self {
        coercions: &[],
        scalar_coercions: &[],
        port_domains: &[],
        template_ref_props: &[],
        reset: None,
    };
    pub const RESETTABLE: Self = Self {
        reset: Some(VIRTUAL_ROW_RESET),
        ..Self::EMPTY
    };
}

/// Static contract for a built-in controller and its authored tag.
///
/// The built-in catalog is available through [`crate::CONTROL_SPECS`]. Custom
/// controllers register a [`CustomTagSpec`] with their own parts and ports.
#[derive(Debug, Clone, Copy)]
pub struct ControlSpec {
    /// Name of the authored tag that attaches this controller.
    pub tag: &'static str,
    /// Runtime behavior selected for this tag.
    pub kind: ControlKind,
    /// Sandbox capability required to admit the tag.
    pub sandbox_tag: SandboxTags,
    /// Authored roles and placement requirements for the controller's parts.
    pub parts: &'static [ControlPartSpec],
    /// Interfaces for authored values, visibility, and action requests.
    pub ports: &'static [ControlPortSpec],
    /// Semantic and visual outputs owned by the root or named parts.
    pub projections: &'static [ProjectionSpec],
    /// Primary focus target, with `None` indicating the root.
    pub focus_owner: Option<PartId>,
    /// Part whose current instance can be exposed as the active descendant.
    pub active_descendant_target: Option<PartId>,
    /// Parts addressed by logical key across changes in mounted nodes.
    pub keyed_parts: &'static [PartId],
    /// Control-wide or shared state attributes that skins may consume.
    pub visual_outputs: &'static [&'static str],
    /// Whether a resident editor is retained while its surrounding UI is parked.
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

    /// Returns the focus, identity, and visual declarations for authoring tools.
    pub const fn control_metadata(&self) -> ControlMetadata {
        ControlMetadata {
            focus_owner: self.focus_owner,
            active_descendant_target: self.active_descendant_target,
            keyed_parts: self.keyed_parts,
            visual_outputs: self.visual_outputs,
            parked_input_keepalive: self.parked_input_keepalive,
        }
    }

    /// Builds the descriptor used by the compiler and mount validator.
    pub const fn to_custom_tag_spec(&self) -> CustomTagSpec {
        let tag = CustomTagSpec::new(self.tag, &[])
            .with_sandbox_tag(self.sandbox_tag)
            .with_parts(self.schema_parts)
            .with_properties(self.properties)
            .with_control_metadata(self.ports, self.projections)
            .with_control_behavior(self.control_metadata())
            .with_projected_contract("fret-base", 1)
            .with_property_coercions(self.metadata.coercions)
            .with_scalar_coercions(self.metadata.scalar_coercions)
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
                ("preview", "Object"),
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
