mod command_palette;
mod editor;
mod input;
mod parts;
mod popup;
mod projection;
mod selection;
mod virtual_window;

use std::{iter::successors, ops::Range, sync::Arc};

use fret_core::{
    ActionId, ChangeSource, CommandAvailability, EditPhase, EventKind, InputEvent, NodeId,
    OccupantId, PseudoState as P, SeatId, SeatSelectionCursor, SelectionCore, SelectionDelta,
    TransactionId, UiTree,
    behaviors::{Interaction, PlacementTarget, SelectionMode},
    input::{ControlKeys, KeyCode, NavDirection},
    semantics::{SemanticsFlags as F, SemanticsRole as Role},
};
use fret_data::{
    DataStore, SandboxTags, UiValue, WriterAuthority,
    schema::{PropSpec, PropType},
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{BaseRuntime, RoutedInput, within};
use crate::{
    ControlId, ControlKind, ControlPartSpec, ControlPortSpec, ControlSpec, ControlState, EditKey,
    EditOrigin, OverlayOpenState, PartCardinality as Count, PartId, PartOwner, PortKind, RowKey,
    Typeahead,
    controls::Behavior,
    fuzzy::FuzzyMatch,
    port::ValuePort,
    registry::{CONTENT, INPUT, TRIGGER, action_port, project, schema_parts, value_ports},
    virtual_axis::VirtualFocus,
};

use editor::QueryUpdate;
use input::{CollectionOpenIntent, SelectPress};
use parts::{CollectionParts, text_label};
use popup::CollectionOpenRequest;
pub(super) use selection::{
    KeyOrder, ordered_selection, prepare_range_cursor, propose_select_all,
    repair_selection_endpoints, row_keys, same_selection, sync_selection_readback,
};
use selection::{OptionChoice, OptionItem, OptionsTopology, is_row_key, key_text, without_key};
use virtual_window::Row;

pub(crate) const OPTION: PartId = PartId("option");
pub(crate) const GROUP: PartId = PartId("group");
const GROUP_LABEL: PartId = PartId("group_label");
const LOADING: PartId = PartId("loading");
const OPTION_LABEL: PartId = PartId("option_label");
const VALUE_LABEL: PartId = PartId("value_label");
const RESULTS: PartId = PartId("results");
const SHORTCUT: PartId = PartId("shortcut");
const DISABLED_REASON: PartId = PartId("disabled_reason");
const EMPTY: PartId = PartId("empty");
const CLOSE: PartId = PartId("close");
const CHIP: PartId = PartId("chip");
const CHIP_REMOVE: PartId = PartId("chip_remove");
const CREATE: &str = "create";

const STATUS: &[&str] = &[
    "data-state",
    "data-disabled",
    "data-invalid",
    "data-value",
    "data-query",
    "data-count",
    "data-empty",
    "data-loading",
    "data-composing",
    "data-open",
];
const ROW_STATUS: &[&str] = &[
    "data-state",
    "data-active",
    "data-disabled",
    "data-label",
    "data-key",
    "data-shortcut",
    "data-disabled-reason",
    "data-match-graphemes",
    "data-member-edge",
    "data-selected",
];
const OPEN: P = P::OPEN.union(P::INVALID).union(P::READ_ONLY);
const VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Value);
const VISIBILITY: ControlPortSpec = ControlPortSpec {
    name: "open",
    kind: PortKind::Bool,
    phase: fret_data::schema::PortPhase::Presence,
    default_prop: None,
    request_action: Some("open_change"),
};
const OPTION_PART: ControlPartSpec = ControlPartSpec::new(OPTION.0, Count::ZeroOrMore);
const GROUP_PART: ControlPartSpec = ControlPartSpec::new(GROUP.0, Count::ZeroOrMore);
const LABEL_PART: ControlPartSpec = ControlPartSpec::new(OPTION_LABEL.0, Count::ZeroOrMore);
const POPUP_PART: ControlPartSpec = ControlPartSpec::new(CONTENT.0, Count::One);
const EDITOR_PART: ControlPartSpec = ControlPartSpec::new(INPUT.0, Count::One);
const OPTION_PROJECTION: crate::ProjectionSpec =
    project(Some(OPTION), Role::Option, P::SELECTED, ROW_STATUS);
const GROUP_PROJECTION: crate::ProjectionSpec = project(Some(GROUP), Role::Group, P::empty(), &[]);
const COMMAND_INK_STATE: &[&str] = &["data-disabled"];
const SELECTION_PROPERTIES: &[PropSpec] = &[
    VALUE.value_properties()[0],
    VALUE.value_properties()[1],
    PropSpec::new("multiple", PropType::Bool),
];
const CLOSE_ON_SELECT: PropSpec = PropSpec::new("close-on-select", PropType::Bool);
const LIST_PARTS: [ControlPartSpec; 4] = [
    ControlPartSpec::new(CONTENT.0, Count::ZeroOrOne),
    OPTION_PART,
    GROUP_PART,
    LABEL_PART,
];
const EMPTY_PART: ControlPartSpec = ControlPartSpec::new(EMPTY.0, Count::ZeroOrOne);
const TRIGGER_PART: ControlPartSpec = ControlPartSpec::new(TRIGGER.0, Count::ZeroOrOne);
const SELECT_PARTS: [ControlPartSpec; 7] = [
    ControlPartSpec::new(TRIGGER.0, Count::One),
    POPUP_PART,
    OPTION_PART,
    GROUP_PART,
    LABEL_PART,
    ControlPartSpec::new(VALUE_LABEL.0, Count::ZeroOrOne),
    EMPTY_PART,
];
const EDITOR_PARTS: [ControlPartSpec; 8] = [
    EDITOR_PART,
    POPUP_PART,
    OPTION_PART,
    GROUP_PART,
    LABEL_PART,
    TRIGGER_PART,
    ControlPartSpec::new(VALUE_LABEL.0, Count::ZeroOrOne),
    EMPTY_PART,
];
const COMBOBOX_PARTS: [ControlPartSpec; 12] = {
    let [
        input,
        content,
        option,
        group,
        label,
        trigger,
        value_label,
        empty,
    ] = EDITOR_PARTS;
    [
        input,
        content,
        option,
        group,
        label,
        trigger,
        value_label,
        empty,
        ControlPartSpec::new(CHIP.0, Count::ZeroOrMore),
        ControlPartSpec::new(CHIP_REMOVE.0, Count::ZeroOrMore),
        ControlPartSpec::new(GROUP_LABEL.0, Count::ZeroOrMore),
        ControlPartSpec::new(LOADING.0, Count::ZeroOrOne),
    ]
};
const EDITOR_PROPERTIES: [PropSpec; 4] = [
    VALUE.value_properties()[0],
    VALUE.value_properties()[1],
    PropSpec::new("open", PropType::Bool),
    PropSpec::new("placement-gap", PropType::Scalar),
];
const PALETTE_PARTS: [ControlPartSpec; 10] = [
    TRIGGER_PART,
    POPUP_PART,
    EDITOR_PART,
    OPTION_PART,
    LABEL_PART,
    ControlPartSpec::new(RESULTS.0, Count::ZeroOrOne),
    ControlPartSpec::new(SHORTCUT.0, Count::ZeroOrMore),
    ControlPartSpec::new(DISABLED_REASON.0, Count::ZeroOrMore),
    EMPTY_PART,
    ControlPartSpec::new(CLOSE.0, Count::ZeroOrOne),
];
const PALETTE_PROPERTIES: &[PropSpec] = &[
    PropSpec::new("open", PropType::Bool),
    PropSpec::new("query", PropType::Text),
    PropSpec::new("presentation", PropType::Text),
    PropSpec::new("placement-inset", PropType::Length),
    PropSpec::new("authored-results", PropType::Bool),
    PropSpec::new("scrim-color", PropType::Color),
    PropSpec::new("backdrop-blur", PropType::Length),
];

const VALUE_LABEL_PROJECTION: crate::ProjectionSpec = project(
    Some(VALUE_LABEL),
    Role::Text,
    P::empty(),
    &["data-placeholder"],
);
const EDITOR_PROJECTIONS: [crate::ProjectionSpec; 7] = [
    project(None, Role::Box, OPEN, STATUS),
    project(Some(TRIGGER), Role::ComboBox, OPEN, STATUS),
    project(Some(INPUT), Role::ComboBox, OPEN, STATUS),
    project(Some(CONTENT), Role::ListBox, OPEN, STATUS),
    VALUE_LABEL_PROJECTION,
    OPTION_PROJECTION,
    GROUP_PROJECTION,
];

pub(crate) const LISTBOX: ControlSpec = ControlSpec {
    tag: "listbox",
    kind: ControlKind::Listbox,
    sandbox_tag: SandboxTags::BOX,
    parts: &LIST_PARTS,
    ports: &value_ports(VALUE),
    schema_parts: &schema_parts(LIST_PARTS),
    properties: SELECTION_PROPERTIES,
    focus_owner: None,
    active_descendant_target: Some(OPTION),
    keyed_parts: &[OPTION],
    visual_outputs: STATUS,
    parked_input_keepalive: false,
    metadata: crate::spec::TagMetadata::EMPTY,
    projections: &[
        project(None, Role::ListBox, P::INVALID.union(P::READ_ONLY), STATUS),
        OPTION_PROJECTION,
        GROUP_PROJECTION,
    ],
};

pub(crate) const SELECT: ControlSpec = ControlSpec {
    tag: "select",
    kind: ControlKind::Select,
    sandbox_tag: SandboxTags::BOX,
    parts: &SELECT_PARTS,
    ports: &[value_ports(VALUE)[0], value_ports(VALUE)[1], VISIBILITY],
    schema_parts: &schema_parts(SELECT_PARTS),
    properties: &[
        SELECTION_PROPERTIES[0],
        SELECTION_PROPERTIES[1],
        SELECTION_PROPERTIES[2],
        PropSpec::new("open", PropType::Bool),
        PropSpec::new("placement-gap", PropType::Scalar),
        CLOSE_ON_SELECT,
    ],
    focus_owner: Some(TRIGGER),
    active_descendant_target: Some(OPTION),
    keyed_parts: &[OPTION],
    visual_outputs: STATUS,
    parked_input_keepalive: false,
    metadata: crate::spec::TagMetadata::EMPTY,
    projections: &[
        project(None, Role::Box, OPEN, STATUS),
        project(Some(TRIGGER), Role::ComboBox, OPEN, STATUS),
        project(Some(CONTENT), Role::ListBox, OPEN, STATUS),
        VALUE_LABEL_PROJECTION,
        OPTION_PROJECTION,
        GROUP_PROJECTION,
    ],
};

pub(crate) const COMBOBOX: ControlSpec = ControlSpec {
    tag: "combobox",
    kind: ControlKind::Combobox,
    parts: &COMBOBOX_PARTS,
    ports: &[
        value_ports(VALUE)[0],
        value_ports(VALUE)[1],
        VISIBILITY,
        action_port(CREATE),
    ],
    schema_parts: &schema_parts(COMBOBOX_PARTS),
    properties: &[
        EDITOR_PROPERTIES[0],
        EDITOR_PROPERTIES[1],
        EDITOR_PROPERTIES[2],
        EDITOR_PROPERTIES[3],
        SELECTION_PROPERTIES[2],
        CLOSE_ON_SELECT,
        PropSpec::new("loading", PropType::Bool),
        PropSpec::new("local-filter", PropType::Bool),
    ],
    keyed_parts: &[OPTION, CHIP, CHIP_REMOVE],
    projections: &{
        let [root, trigger, input, content, label, option, group] = EDITOR_PROJECTIONS;
        [
            root,
            trigger,
            input,
            content,
            label,
            option,
            group,
            project(Some(CHIP_REMOVE), Role::Button, P::empty(), &[]),
        ]
    },
    ..AUTOCOMPLETE
};

pub(crate) const AUTOCOMPLETE: ControlSpec = ControlSpec {
    tag: "autocomplete",
    kind: ControlKind::Autocomplete,
    sandbox_tag: SandboxTags::BOX,
    parts: &EDITOR_PARTS,
    ports: &[value_ports(VALUE)[0], value_ports(VALUE)[1], VISIBILITY],
    schema_parts: &schema_parts(EDITOR_PARTS),
    properties: &EDITOR_PROPERTIES,
    focus_owner: Some(INPUT),
    active_descendant_target: Some(OPTION),
    keyed_parts: &[OPTION],
    visual_outputs: STATUS,
    parked_input_keepalive: true,
    metadata: crate::spec::TagMetadata::EMPTY,
    projections: &EDITOR_PROJECTIONS,
};

pub(crate) const COMMAND_PALETTE: ControlSpec = ControlSpec {
    tag: "command_palette",
    kind: ControlKind::CommandPalette,
    sandbox_tag: SandboxTags::BOX,
    parts: &PALETTE_PARTS,
    ports: &[VISIBILITY, action_port("select"), action_port("dismiss")],
    schema_parts: &schema_parts(PALETTE_PARTS),
    properties: PALETTE_PROPERTIES,
    focus_owner: Some(INPUT),
    active_descendant_target: Some(OPTION),
    keyed_parts: &[OPTION],
    visual_outputs: STATUS,
    parked_input_keepalive: false,
    metadata: crate::spec::TagMetadata::EMPTY,
    projections: &[
        project(None, Role::Box, OPEN, STATUS),
        project(Some(TRIGGER), Role::Button, OPEN, STATUS),
        project(Some(CONTENT), Role::Auto, OPEN, STATUS),
        project(Some(INPUT), Role::ComboBox, OPEN, STATUS),
        project(Some(RESULTS), Role::ListBox, OPEN, STATUS),
        OPTION_PROJECTION,
        project(
            Some(OPTION_LABEL),
            Role::Auto,
            P::empty(),
            COMMAND_INK_STATE,
        ),
        project(Some(SHORTCUT), Role::Auto, P::empty(), COMMAND_INK_STATE),
    ],
};

/// An option in a caller-supplied collection, addressed by a unique stable key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionItem<Key = SmolStr> {
    /// Stable identity used for selection across changes in presentation order.
    pub key: Key,
    /// Text shown for the option and used for matching.
    pub label: SmolStr,
    /// Whether this option is unavailable for user selection.
    pub disabled: bool,
}

impl CollectionItem {
    /// Creates an enabled option with a text key.
    pub fn new(key: impl Into<SmolStr>, label: impl Into<SmolStr>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            disabled: false,
        }
    }

    /// Creates an enabled option in the typed key domain, including numeric identities.
    pub fn new_typed(key: impl Into<RowKey>, label: impl Into<SmolStr>) -> CollectionItem<RowKey> {
        CollectionItem {
            key: key.into(),
            label: label.into(),
            disabled: false,
        }
    }
}

/// A command result as evaluated against the palette's opening context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandMatch {
    /// Registered action to invoke for this result.
    pub action: ActionId,
    /// Display label from the command registration.
    pub label: SmolStr,
    /// Whether the command can execute in the palette's captured context.
    pub availability: CommandAvailability,
    /// Label of the effective shortcut for the context and platform, if bound.
    pub shortcut: Option<SmolStr>,
    /// Match score and display-label highlight ranges for the current query.
    pub matched: FuzzyMatch,
}

/// Retained interaction and presentation state for a selection or command control.
#[derive(Debug)]
pub struct Collection {
    kind: ControlKind,
    pub(super) field_feedback: Option<super::form::FieldFeedback>,
    parts: CollectionParts,
    multiple: bool,
    loading: bool,
    filter_locally: bool,
    close_on_select: bool,
    chip_removals: FxHashMap<NodeId, RowKey>,
    external: bool,
    authored_virtual: bool,
    items: Vec<OptionItem>,
    deferred_items: Option<Vec<OptionItem>>,
    indices: FxHashMap<RowKey, usize>,
    rows: Vec<Row>,
    authored_keys: FxHashMap<NodeId, RowKey>,
    mounted: FxHashMap<usize, Row>,
    row_nodes: FxHashMap<NodeId, usize>,
    positions: FxHashMap<usize, usize>,
    selection: SelectionCore<RowKey>,
    selection_delta: SelectionDelta<RowKey>,
    selection_stamp: Option<UiValue>,
    pending_cursor: Option<(EditKey, SeatSelectionCursor<RowKey>)>,
    free_text: Option<SmolStr>,
    pending_text: Option<(EditKey, Option<SmolStr>)>,
    active: Option<usize>,
    focus: VirtualFocus<RowKey>,
    keyboard_hover: Option<[f32; 2]>,
    visible: Option<Vec<usize>>,
    typeahead: Typeahead,
    open: OverlayOpenState,
    select_press: Option<SelectPress>,
    content: Option<NodeId>,
    opening_seat: SeatId,
    focus_seat: Option<SeatId>,
    exiting: bool,
    authored_palette: bool,
    embedded: bool,
    authored_open: Option<bool>,
    observed_open: Option<bool>,
    bound_query: Option<SmolStr>,
    query_read_pending: bool,
    embedded_context: Option<Arc<fret_core::CommandContext>>,
    placement_inset: f32,
    placement_gap: f32,
    reveal_after_layout: bool,
    execution_frame: Option<u64>,
    open_request: Option<CollectionOpenRequest>,
    open_port: Option<ValuePort>,
    open_writer: WriterAuthority,
    open_writer_generation: u32,
    delegated_dismissal: Option<crate::overlay::PendingDismiss>,
    palette_dismiss: bool,
    palette_close: bool,
    wheel_remainder: f32,
    scrim_color: Option<fret_render::Color>,
    backdrop_blur: f32,
    querying: bool,
    editor_edited: bool,
    query_revision: u64,
    submitted_query: Option<(EditKey, u64)>,
    explicit_highlight: bool,
    inline_input_value: SmolStr,
    filter_query: SmolStr,
    results: Vec<CommandMatch>,
    command_indices: FxHashMap<ActionId, usize>,
    command_aliases: FxHashMap<ActionId, Vec<SmolStr>>,
    result_offset: usize,
    result_slots: FxHashMap<NodeId, ActionId>,
    last_announced_filter: Option<(usize, bool)>,
}

impl Collection {
    pub(crate) fn typeahead_active(&self, now: std::time::Duration) -> bool {
        self.typeahead.is_active(now)
    }

    pub(crate) fn new(kind: ControlKind) -> Self {
        Self {
            kind,
            field_feedback: None,
            parts: CollectionParts::default(),
            multiple: false,
            loading: false,
            filter_locally: true,
            close_on_select: kind != ControlKind::Listbox,
            chip_removals: FxHashMap::default(),
            external: false,
            authored_virtual: false,
            items: Vec::new(),
            deferred_items: None,
            indices: FxHashMap::default(),
            rows: Vec::new(),
            authored_keys: FxHashMap::default(),
            mounted: FxHashMap::default(),
            row_nodes: FxHashMap::default(),
            positions: FxHashMap::default(),
            selection: SelectionCore::default(),
            selection_delta: SelectionDelta::default(),
            selection_stamp: None,
            pending_cursor: None,
            free_text: None,
            pending_text: None,
            active: None,
            focus: VirtualFocus::default(),
            keyboard_hover: None,
            visible: None,
            typeahead: Typeahead::default(),
            open: OverlayOpenState::default(),
            select_press: None,
            content: None,
            opening_seat: SeatId::PRIMARY,
            focus_seat: None,
            exiting: false,
            authored_palette: false,
            embedded: false,
            authored_open: None,
            observed_open: None,
            bound_query: None,
            query_read_pending: false,
            embedded_context: None,
            placement_inset: 0.0,
            placement_gap: 4.0,
            reveal_after_layout: false,
            execution_frame: None,
            open_request: None,
            open_port: None,
            open_writer: WriterAuthority::ReadOnly,
            open_writer_generation: 0,
            delegated_dismissal: None,
            palette_dismiss: false,
            palette_close: false,
            wheel_remainder: 0.0,
            scrim_color: None,
            backdrop_blur: 0.0,
            querying: false,
            editor_edited: false,
            query_revision: 0,
            submitted_query: None,
            explicit_highlight: false,
            inline_input_value: SmolStr::default(),
            filter_query: SmolStr::default(),
            results: Vec::new(),
            command_indices: FxHashMap::default(),
            command_aliases: FxHashMap::default(),
            result_offset: 0,
            result_slots: FxHashMap::default(),
            last_announced_filter: None,
        }
    }

    pub(crate) fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        let filter_locally = prop("local-filter").as_bool().unwrap_or(true);
        if self.filter_locally != filter_locally {
            self.filter_locally = filter_locally;
            self.filter_options();
        }
        self.loading = prop("loading").as_bool().unwrap_or(false);
        self.multiple = matches!(
            self.kind,
            ControlKind::Listbox | ControlKind::Select | ControlKind::Combobox
        ) && prop("multiple") == UiValue::Bool(true);
        self.close_on_select = if self.kind == ControlKind::Select || self.multi_combobox() {
            prop("close-on-select").as_bool().unwrap_or(!self.multiple)
        } else {
            self.popup() && !self.multiple
        };
        let mode = if self.multiple {
            SelectionMode::Multiple
        } else {
            SelectionMode::Single
        };
        if self.selection.mode() != mode {
            self.selection = SelectionCore::new(mode);
            self.selection_stamp = None;
            self.pending_cursor = None;
            self.focus.clear_cursors();
        }
        if self.popup() {
            self.authored_open = prop("open").as_bool();
        }
        self.placement_gap =
            crate::controls::drag_number::length_px_or_scalar(&prop("placement-gap"))
                .map(|gap| gap as f32)
                .filter(|gap| gap.is_finite())
                .map_or(4.0, |gap| gap.max(0.0));
        if self.palette() {
            let query = prop("query").as_str().map(SmolStr::new);
            if query != self.bound_query {
                self.query_read_pending = query.is_some();
                self.bound_query = query;
            }
            self.embedded = prop("presentation").as_str() == Some("embedded");
            self.placement_inset = pixels(prop("placement-inset"));
            self.scrim_color = match prop("scrim-color") {
                UiValue::Color(color) => Some(color),
                _ => None,
            };
            self.backdrop_blur = pixels(prop("backdrop-blur"));
        }
    }

    pub(crate) fn default_value(&self) -> UiValue {
        if self.multiple {
            UiValue::List(Arc::from([]))
        } else {
            UiValue::Null
        }
    }

    pub(crate) fn accepts(&self, value: &UiValue) -> bool {
        match value {
            UiValue::Null => true,
            UiValue::List(values) if self.multiple => values.iter().all(is_row_key),
            key if !self.multiple && is_row_key(key) => !self.palette(),
            _ => false,
        }
    }

    fn editor_owner(&self, control: &ControlState) -> Option<NodeId> {
        match self.kind {
            ControlKind::Listbox => Some(control.root),
            ControlKind::Select => self.parts.trigger,
            _ => self.parts.input,
        }
    }
}

fn pixels(value: UiValue) -> f32 {
    match value {
        UiValue::Length(fret_core::layout::Length::Px(value)) => value,
        value => value.as_f64().unwrap_or_default() as f32,
    }
}

impl BaseRuntime {
    /// Borrows collection state for search UI or logical-window selection.
    pub fn collection(&self, id: ControlId) -> Option<&Collection> {
        let Behavior::Collection(collection) = &self.controls.get(id)?.behavior else {
            return None;
        };
        Some(collection)
    }

    fn collection_mut(&mut self, id: ControlId) -> Option<&mut Collection> {
        let Behavior::Collection(collection) = &mut self.controls.get_mut(id)?.behavior else {
            return None;
        };
        Some(collection)
    }
}
