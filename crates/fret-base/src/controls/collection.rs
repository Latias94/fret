use std::{hash::Hash, iter::successors, ops::Range, sync::Arc};

use fret_core::{
    ActionId, ChangeReason, ChangeSource, CollectionTopology, CommandAvailability,
    CoreEditProposal, EditPhase, EventKind, FocusMode, InputEvent, ItemEligibility,
    NodeEligibility, NodeId, NodeKind, OccupantId, PointerId, PseudoState as P, SeatId,
    SeatSelectionCursor, SelectionCore, SelectionDelta, TransactionId, UiTree,
    behaviors::{
        Interaction, Layer, LayerKind, LogicalFocusRow, Placement, PlacementSize, PlacementTarget,
        SelectionMode, SelectionOp, selection::LinearNavDelegate,
    },
    input::{
        ControlKeys, CueTrigger, FocusOnPointer, KeyCode, Modifiers, NavDirection, PointerButton,
        PointerCapture,
    },
    semantics::{HasPopup, Orientation, SemanticsFlags as F, SemanticsRole as Role},
};
use fret_data::{
    DataStore, SandboxTags, UiValue, VirtualRowPool, VirtualRowPoolError, WriterAuthority,
    frame::SettlementOutcome,
    patch::{EventRoute, MountedBlueprint},
    schema::{PropSpec, PropType},
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{
    BaseRuntime, RoutedInput,
    layers::{delegate_dismiss, interactive_modal_close},
    within,
};
use crate::{
    ControlId, ControlKind, ControlPartSpec, ControlPortSpec, ControlProjector, ControlSpec,
    ControlState, DismissAttempt, EditKey, EditOrigin, EditProposal, OverlayOpenState,
    PartCardinality as Count, PartId, PartOwner, PortKind, RowKey, Typeahead,
    controls::Behavior,
    fuzzy::{FuzzyMatch, fuzzy_is_match, fuzzy_match_aliases},
    port::{ValuePort, WriteRoute},
    projector::{Projection, activatable, activation},
    registry::{CONTENT, INPUT, TRIGGER, action_port, project, schema_parts, value_ports},
    runtime::PointerContact,
    virtual_axis::{VirtualFocus, VirtualFocusOutcome, VirtualFocusRequest, VirtualRange},
};

pub(crate) const OPTION: PartId = PartId("option");
pub(crate) const GROUP: PartId = PartId("group");
const OPTION_LABEL: PartId = PartId("option-label");
const VALUE_LABEL: PartId = PartId("value-label");
const RESULTS: PartId = PartId("results");
const SHORTCUT: PartId = PartId("shortcut");
const DISABLED_REASON: PartId = PartId("disabled-reason");
const EMPTY: PartId = PartId("empty");
const CLOSE: PartId = PartId("close");
const CHIP: PartId = PartId("chip");
const CHIP_REMOVE: PartId = PartId("chip-remove");
const CREATE: &str = "create";

const STATUS: &[&str] = &[
    "data-state",
    "data-disabled",
    "data-invalid",
    "data-value",
    "data-query",
    "data-count",
    "data-empty",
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
    request_action: Some("open-change"),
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
const COMBOBOX_PARTS: [ControlPartSpec; 10] = {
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
    ],
    focus_owner: Some(TRIGGER),
    active_descendant_target: Some(OPTION),
    keyed_parts: &[OPTION],
    visual_outputs: STATUS,
    parked_input_keepalive: false,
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
        PropSpec::new("close-on-select", PropType::Bool),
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
    projections: &EDITOR_PROJECTIONS,
};

pub(crate) const COMMAND_PALETTE: ControlSpec = ControlSpec {
    tag: "command_palette",
    kind: ControlKind::CommandPalette,
    sandbox_tag: SandboxTags::BOX,
    parts: &PALETTE_PARTS,
    ports: &[VISIBILITY],
    schema_parts: &schema_parts(PALETTE_PARTS),
    properties: PALETTE_PROPERTIES,
    focus_owner: Some(INPUT),
    active_descendant_target: Some(OPTION),
    keyed_parts: &[OPTION],
    visual_outputs: STATUS,
    parked_input_keepalive: false,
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
    pub key: Key,
    pub label: SmolStr,
    pub disabled: bool,
}

impl CollectionItem {
    pub fn new(key: impl Into<SmolStr>, label: impl Into<SmolStr>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            disabled: false,
        }
    }

    pub fn new_typed(key: impl Into<RowKey>, label: impl Into<SmolStr>) -> CollectionItem<RowKey> {
        CollectionItem {
            key: key.into(),
            label: label.into(),
            disabled: false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct OptionItem {
    key: RowKey,
    value: UiValue,
    label: SmolStr,
    disabled: bool,
}

/// A command result as evaluated against the palette's opening context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandMatch {
    pub action: ActionId,
    pub label: SmolStr,
    pub availability: CommandAvailability,
    pub shortcut: Option<SmolStr>,
    pub matched: FuzzyMatch,
}

#[derive(Debug, Default, Clone, Copy)]
struct Row {
    node: NodeId,
    occupant: Option<OccupantId>,
    index: usize,
    label: Option<NodeId>,
    shortcut: Option<NodeId>,
    reason: Option<NodeId>,
}

enum QueryUpdate {
    Preedit,
    Edited,
    Committed,
}

#[derive(Debug, Default)]
struct CollectionParts {
    input: Option<NodeId>,
    trigger: Option<NodeId>,
    content: Option<NodeId>,
    results: Option<NodeId>,
    empty: Option<NodeId>,
    value_label: Option<NodeId>,
    close: Option<NodeId>,
}

#[derive(Debug)]
struct SelectPress {
    contact: PointerContact,
    origin: [f32; 2],
    dragged: bool,
}

#[derive(Debug)]
enum SelectOpenIntent {
    Typeahead(Typeahead),
    Navigate(KeyCode),
}

#[derive(Debug)]
struct CollectionOpenRequest {
    tx: TransactionId,
    open: bool,
    frame: u64,
    root: OccupantId,
    trigger: OccupantId,
    surface: OccupantId,
    seat: SeatId,
    intent: Option<SelectOpenIntent>,
    focus_revision: u64,
    applied: bool,
}

impl CollectionOpenRequest {
    fn is_live(&self, tree: &UiTree, trigger: NodeId) -> bool {
        self.root.is_live_in(tree)
            && self.trigger.node == trigger
            && self.trigger.is_live_in(tree)
            && self.surface.is_live_in(tree)
            && tree.interaction_root(trigger) == self.surface.node
    }
}

enum OptionChoice {
    Toggle,
    Extend { fallback_anchor: Option<RowKey> },
}

/// Retained interaction and presentation state for a selection or command control.
#[derive(Debug)]
pub struct Collection {
    kind: ControlKind,
    pub(super) field_feedback: Option<super::form::FieldFeedback>,
    parts: CollectionParts,
    multiple: bool,
    close_on_select: bool,
    chip_removals: FxHashMap<NodeId, RowKey>,
    external: bool,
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
    palette_dismiss: bool,
    palette_close: bool,
    wheel_remainder: f32,
    scrim_color: Option<fret_render::Color>,
    backdrop_blur: f32,
    querying: bool,
    explicit_highlight: bool,
    inline_input_value: SmolStr,
    filter_query: SmolStr,
    results: Vec<CommandMatch>,
    command_indices: FxHashMap<ActionId, usize>,
    command_aliases: FxHashMap<ActionId, Vec<SmolStr>>,
    result_offset: usize,
    result_slots: FxHashMap<NodeId, ActionId>,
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
            close_on_select: false,
            chip_removals: FxHashMap::default(),
            external: false,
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
            palette_dismiss: false,
            palette_close: false,
            wheel_remainder: 0.0,
            scrim_color: None,
            backdrop_blur: 0.0,
            querying: false,
            explicit_highlight: false,
            inline_input_value: SmolStr::default(),
            filter_query: SmolStr::default(),
            results: Vec::new(),
            command_indices: FxHashMap::default(),
            command_aliases: FxHashMap::default(),
            result_offset: 0,
            result_slots: FxHashMap::default(),
        }
    }

    pub(crate) fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        self.multiple = matches!(
            self.kind,
            ControlKind::Listbox | ControlKind::Select | ControlKind::Combobox
        ) && prop("multiple") == UiValue::Bool(true);
        self.close_on_select =
            self.multi_combobox() && prop("close-on-select") == UiValue::Bool(true);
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
        self.placement_gap = prop("placement-gap")
            .as_f64()
            .map_or(4.0, |gap| gap.max(0.0) as f32);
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

    pub(crate) fn is_controlled_open(&self) -> bool {
        self.authored_open.is_some()
    }

    fn has_palette_exit(&self) -> bool {
        !self.palette()
            || self.embedded
            || !self.is_controlled_open()
            || self.open_route().is_some()
            || self.palette_dismiss
            || self.palette_close
    }

    fn open_route(&self) -> Option<WriteRoute> {
        self.open_port
            .as_ref()?
            .route_for(self.open_writer)
            .filter(|route| !matches!(route, WriteRoute::Local))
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

    /// The active logical index, including when its row is outside the retained window.
    pub fn active_index(&self) -> Option<usize> {
        self.active
    }

    /// Logical item index to reveal in a caller-owned virtual window.
    /// The request is consumed when the window binds that item to a live row.
    pub fn pending_focus_index(&self, tree: &UiTree) -> Option<usize> {
        self.next_reveal(tree).map(|(_, index)| index)
    }

    /// Stable logical key the window owner should realize before keyboard activation.
    pub fn pending_reveal_key(&self, tree: &UiTree) -> Option<&str> {
        self.pending_reveal_row_key(tree)?.as_str()
    }

    /// Typed logical key the window owner should realize next.
    pub fn pending_reveal_row_key(&self, tree: &UiTree) -> Option<&RowKey> {
        let (seat, _) = self.next_reveal(tree)?;
        self.pending_reveal_row_key_for_seat(tree, seat)
    }

    /// Logical index awaiting realization for this seat.
    pub fn pending_focus_index_for_seat(&self, tree: &UiTree, seat: SeatId) -> Option<usize> {
        self.reveal_index(tree, self.focus.get(seat)?)
    }

    fn reveal_index(&self, tree: &UiTree, request: &VirtualFocusRequest<RowKey>) -> Option<usize> {
        if !request.is_current(tree, request.owner())
            || self.popup()
                && self.content.and_then(|node| tree.layer_surface(node)) != Some(request.surface)
        {
            return None;
        }
        self.focus_index(tree, &request.key)
    }

    /// Stable logical key awaiting realization for this seat.
    pub fn pending_reveal_key_for_seat(&self, tree: &UiTree, seat: SeatId) -> Option<&str> {
        self.pending_reveal_row_key_for_seat(tree, seat)?.as_str()
    }

    /// Typed logical key awaiting realization for this seat.
    pub fn pending_reveal_row_key_for_seat(&self, tree: &UiTree, seat: SeatId) -> Option<&RowKey> {
        self.pending_focus_index_for_seat(tree, seat)?;
        Some(&self.focus.get(seat)?.key)
    }

    fn next_reveal(&self, tree: &UiTree) -> Option<(SeatId, usize)> {
        self.focus
            .iter()
            .filter_map(|request| Some((request.seat, self.reveal_index(tree, request)?)))
            .min_by_key(|&(seat, _)| seat)
    }

    /// The stable option key at the highlight. Palette entries use [`Self::command_results`].
    pub fn highlighted_key(&self) -> Option<&str> {
        self.highlighted_row_key()?.as_str()
    }

    /// The stable typed key at the displayed highlight.
    pub fn highlighted_row_key(&self) -> Option<&RowKey> {
        Some(&self.items.get(self.active?)?.key)
    }

    /// The typed option key at the highlight.
    pub fn highlighted_value(&self) -> Option<&UiValue> {
        Some(&self.items.get(self.active?)?.value)
    }

    /// The temporary editor contents, including any current IME preedit.
    pub fn inline_input_value(&self) -> &str {
        &self.inline_input_value
    }

    /// The committed search query used to filter options or commands.
    pub fn filter_query(&self) -> &str {
        &self.filter_query
    }

    /// The full result list, ordered by descending score and then by action ID.
    pub fn command_results(&self) -> &[CommandMatch] {
        &self.results
    }

    /// Returns the requested state and whether its layer still presents in `tree`.
    pub fn open_state(&self, tree: &UiTree) -> OverlayOpenState {
        let mut open = self.open;
        open.set_presented(self.content.is_some_and(|content| {
            (self.embedded || tree.layer_surface(content).is_some())
                && !tree.pseudo_state(content).contains(P::EXITING)
        }));
        open
    }

    fn palette(&self) -> bool {
        self.kind == ControlKind::CommandPalette
    }

    fn registered_palette(&self) -> bool {
        self.palette() && !self.authored_palette
    }

    fn layer_live(&self, tree: &UiTree) -> bool {
        self.content.is_some_and(|node| {
            tree.layer_surface(node).is_some() && !tree.pseudo_state(node).contains(P::EXITING)
        })
    }

    fn contains_focus(&self, tree: &UiTree, control_root: NodeId, focus: NodeId) -> bool {
        if within(tree, focus, control_root) {
            return true;
        }
        let Some(content) = self.content else {
            return false;
        };
        let Some(mut layer_root) = tree
            .layers()
            .paint_order()
            .rev()
            .find(|layer| within(tree, focus, layer.root))
            .map(|layer| layer.root)
        else {
            return false;
        };
        while let Some(layer) = tree
            .layers()
            .paint_order()
            .find(|layer| layer.root == layer_root)
        {
            if layer.root == content {
                return true;
            }
            let Some(parent) = layer.parent_layer else {
                break;
            };
            layer_root = parent;
        }
        false
    }

    fn editable(&self) -> bool {
        matches!(
            self.kind,
            ControlKind::Combobox | ControlKind::Autocomplete | ControlKind::CommandPalette
        )
    }

    pub(super) fn multi_combobox(&self) -> bool {
        self.kind == ControlKind::Combobox && self.multiple
    }

    fn composing(&self, tree: &UiTree) -> bool {
        self.parts
            .input
            .is_some_and(|input| tree.marked_range_utf16(input).is_some())
    }

    fn range_selection(&self) -> bool {
        self.multiple && !self.multi_combobox()
    }

    fn popup(&self) -> bool {
        self.kind != ControlKind::Listbox
    }

    fn editor_owner(&self, control: &ControlState) -> Option<NodeId> {
        match self.kind {
            ControlKind::Listbox => Some(control.root),
            ControlKind::Select => self.parts.trigger,
            _ => self.parts.input,
        }
    }

    fn replace_items(&mut self, items: Vec<OptionItem>) -> Vec<OptionItem> {
        let previous = std::mem::replace(&mut self.items, items);
        self.indices.clear();
        self.indices.extend(
            self.items
                .iter()
                .enumerate()
                .map(|(index, item)| (item.key.clone(), index)),
        );
        self.active = self
            .active
            .and_then(|index| self.indices.get(&previous.get(index)?.key).copied());
        self.focus
            .retain_cursors(|key| self.indices.contains_key(key));
        self.filter_options();
        self.reveal_after_layout = true;
        previous
    }

    fn items_replaced(&mut self, tree: &UiTree, previous: &[OptionItem]) {
        let mut focus = std::mem::take(&mut self.focus);
        focus.retain(|request| self.reveal_index(tree, request).is_some());
        self.focus = focus;
        self.explicit_highlight &= self
            .active
            .is_some_and(|index| self.enabled_live(tree, index));
        if !self.multiple {
            return;
        }
        let order: Vec<_> = previous.iter().map(|item| item.key.clone()).collect();
        let mut selection = std::mem::take(&mut self.selection);
        let mut cursor = self.pending_cursor.take();
        let mut delta = std::mem::take(&mut self.selection_delta);
        let topology = OptionsTopology::new(self, tree);
        repair_selection_endpoints(
            &mut selection,
            &mut cursor,
            &mut delta,
            &KeyOrder::new(&order),
            &topology,
        );
        self.selection = selection;
        self.selection_delta = delta;
        self.pending_cursor = cursor;
        self.selection_stamp = None;
    }

    fn replace_external_items(
        &mut self,
        tree: &mut UiTree,
        items: Vec<OptionItem>,
        focus_owner: Option<NodeId>,
        owners: &mut FxHashMap<NodeId, PartOwner>,
    ) {
        let previous_rows: SmallVec<[_; 32]> = self.rows.drain(..).collect();
        let previous = self.replace_items(items);
        let mut reset = SmallVec::<[NodeId; 4]>::new();
        let mut retired = SmallVec::<[NodeId; 32]>::new();
        for mut row in previous_rows {
            if !self.live_row(tree, row) {
                owners.remove(&row.node);
                continue;
            }
            let key = previous.get(row.index).map(|item| &item.key);
            let index = key
                .and_then(|key| self.indices.get(key).copied())
                .filter(|&index| self.position(index).is_some());
            if let Some(index) = index {
                row.index = index;
                self.rows.push(row);
                if self.items[index].disabled {
                    reset.push(row.node);
                }
                if let (Some(owner), Some(key)) = (focus_owner, key) {
                    tree.set_logical_focus_item(row.node, owner, key.focus_key(), index);
                }
            } else {
                reset.push(row.node);
                retired.push(row.node);
            }
        }
        tree.reset_interactive_subtrees(reset);
        for node in retired {
            owners.remove(&node);
            tree.clear_logical_focus_item(node);
            tree.set_control_pointer_focus(node, None);
            tree.set_control_hidden(node, true);
        }
        self.index_rows();
        self.items_replaced(tree, &previous);
    }

    fn filter_options(&mut self) {
        self.positions.clear();
        self.visible = (!self.filter_query.is_empty()).then(|| {
            self.items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| {
                    fuzzy_is_match(&item.label, self.filter_query.trim()).then_some(index)
                })
                .collect()
        });
        if let Some(visible) = &self.visible {
            self.positions.extend(
                visible
                    .iter()
                    .copied()
                    .enumerate()
                    .map(|(position, index)| (index, position)),
            );
        }
    }

    fn len(&self) -> usize {
        if self.registered_palette() {
            self.results.len()
        } else {
            self.visible.as_ref().map_or(self.items.len(), Vec::len)
        }
    }

    fn visible_index(&self, position: usize) -> Option<usize> {
        if let Some(visible) = &self.visible {
            visible.get(position).copied()
        } else {
            (position < self.len()).then_some(position)
        }
    }

    fn position(&self, index: usize) -> Option<usize> {
        if self.visible.is_some() {
            self.positions.get(&index).copied()
        } else {
            (index < self.len()).then_some(index)
        }
    }

    fn row_index(&self, row: Row) -> usize {
        if self.registered_palette() {
            self.result_offset + row.index
        } else {
            row.index
        }
    }

    fn live_row(&self, tree: &UiTree, row: Row) -> bool {
        row.occupant
            .is_some_and(|occupant| occupant.is_live_in(tree))
            && (!self.external || tree.parent(row.node) == self.content)
    }

    fn active_node(&self, tree: &UiTree) -> Option<NodeId> {
        self.active
            .and_then(|index| self.eligible_bound_node(tree, index))
    }

    fn eligible_bound_node(&self, tree: &UiTree, index: usize) -> Option<NodeId> {
        self.enabled_live(tree, index).then_some(())?;
        let node = self.bound_node(tree, index)?;
        (!tree.semantic_flags(node).contains(F::HIDDEN)).then_some(node)
    }

    fn sync_row_visibility(&self, tree: &mut UiTree) {
        if self.registered_palette() {
            return;
        }
        for &row in &self.rows {
            if self.live_row(tree, row) {
                let visible = self.position(self.row_index(row)).is_some();
                tree.set_control_hidden(row.node, !visible);
            }
        }
    }

    fn bound_node(&self, tree: &UiTree, index: usize) -> Option<NodeId> {
        let row = *self.mounted.get(&index)?;
        self.live_row(tree, row).then_some(row.node)
    }

    fn index_rows(&mut self) {
        self.mounted.clear();
        self.row_nodes.clear();
        for offset in 0..self.rows.len() {
            let row = self.rows[offset];
            let index = self.row_index(row);
            self.mounted.insert(index, row);
            self.row_nodes.insert(row.node, index);
        }
    }

    fn focus_index(&self, tree: &UiTree, key: &RowKey) -> Option<usize> {
        let index = *self.indices.get(key)?;
        self.enabled_live(tree, index).then_some(index)
    }

    fn item_focus_outcome(
        &self,
        tree: &UiTree,
        request: &VirtualFocusRequest<RowKey>,
    ) -> VirtualFocusOutcome<usize> {
        let Some(index) = self.reveal_index(tree, request) else {
            return VirtualFocusOutcome::Rejected;
        };
        let candidate = match self.mounted.get(&index) {
            Some(&row) if self.live_row(tree, row) => row.occupant,
            Some(_) => return VirtualFocusOutcome::Rejected,
            None => None,
        };
        match request.resolve_candidate(tree, candidate) {
            VirtualFocusOutcome::Pending => VirtualFocusOutcome::Pending,
            VirtualFocusOutcome::Ready(_) => VirtualFocusOutcome::Ready(index),
            VirtualFocusOutcome::Rejected => VirtualFocusOutcome::Rejected,
        }
    }

    fn selected_index(&self, tree: &UiTree, value: &UiValue) -> Option<usize> {
        if self.kind == ControlKind::Autocomplete
            && let Some(text) = self.free_text.as_deref()
            && value.as_str() == Some(text)
        {
            return None;
        }
        row_keys(value).find_map(|key| self.focus_index(tree, &key))
    }

    fn initial_active(&self, tree: &UiTree) -> Option<usize> {
        self.navigate(tree, None, &KeyCode::Home)
    }

    fn current_index(&self, tree: &UiTree, accepted: &UiValue, seat: SeatId) -> Option<usize> {
        if self.registered_palette() {
            return self.active;
        }
        self.pending_focus_index_for_seat(tree, seat)
            .or_else(|| self.cursor_index(tree, accepted, seat))
    }

    fn cursor_index(&self, tree: &UiTree, accepted: &UiValue, seat: SeatId) -> Option<usize> {
        // Keep the keyed navigation origin across eligibility changes.
        // Activation separately requires the cursor row to be eligible.
        self.focus
            .cursor(seat)
            .and_then(|key| self.indices.get(key).copied())
            .or_else(|| self.selected_index(tree, accepted))
            .or_else(|| self.initial_active(tree))
    }

    fn move_active(
        &self,
        tree: &UiTree,
        accepted: &UiValue,
        key: &KeyCode,
        seat: SeatId,
    ) -> Option<usize> {
        self.navigate(tree, self.current_index(tree, accepted, seat), key)
    }

    fn navigate(&self, tree: &UiTree, current: Option<usize>, key: &KeyCode) -> Option<usize> {
        let page_size = self.page_size(tree);
        let mut options = OptionsTopology::new(self, tree);
        if let Some(position) = current.and_then(|index| self.position(index)) {
            match key {
                KeyCode::Arrow(NavDirection::Down) | KeyCode::PageDown => {
                    options.order.start = position
                }
                KeyCode::Arrow(NavDirection::Up) | KeyCode::PageUp => {
                    options.order.end = position + 1
                }
                _ => {}
            }
        }
        if self.registered_palette() {
            let from = current
                .and_then(|index| self.results.get(index))
                .map(|result| &result.action);
            let action = LinearNavDelegate::new(Orientation::Vertical, false, page_size)
                .navigate_key(&options, from, key)?;
            self.command_indices.get(action).copied()
        } else {
            let from = current
                .and_then(|index| self.items.get(index))
                .map(|item| &item.key);
            let key = LinearNavDelegate::new(Orientation::Vertical, false, page_size)
                .navigate_key(&options, from, key)?;
            self.indices.get(key).copied()
        }
    }

    fn page_size(&self, tree: &UiTree) -> usize {
        if self.registered_palette() {
            return self.rows.len().max(1);
        }
        let page = self
            .active
            .and_then(|index| self.bound_node(tree, index))
            .and_then(|row| {
                let height = tree.bounds(row)?.height;
                let viewport = successors(tree.parent(row), |&node| tree.parent(node))
                    .find(|&node| tree.scroll_limit(node)[1] != 0.0)?;
                (height > 0.0).then(|| {
                    (tree
                        .scroll_viewport_rect(viewport)
                        .map_or(0.0, |rect| rect.height)
                        / height)
                        .floor() as usize
                })
            });
        page.unwrap_or(5).max(1)
    }

    fn enabled_live(&self, tree: &UiTree, index: usize) -> bool {
        self.eligibility(tree, index).is_focusable()
    }

    fn can_choose_option(
        &self,
        tree: &UiTree,
        surface: NodeId,
        seat: SeatId,
        index: usize,
    ) -> bool {
        if self.popup() && !self.open.presented || !self.eligibility(tree, index).is_selectable() {
            return false;
        }
        if self.multi_combobox() {
            return self.bound_node(tree, index).is_some_and(|node| {
                tree.can_interact_for_seat(surface, seat, node, Interaction::Edit)
            });
        }
        !self.external || self.bound_node(tree, index).is_some()
    }

    fn eligibility(&self, tree: &UiTree, index: usize) -> ItemEligibility {
        let (disabled, action) = if self.registered_palette() {
            let Some(result) = self.results.get(index) else {
                return ItemEligibility::empty();
            };
            (
                result.availability != CommandAvailability::Enabled,
                Some(result.action),
            )
        } else {
            let Some(item) = self.items.get(index) else {
                return ItemEligibility::empty();
            };
            (item.disabled, None)
        };
        // A command can enter the result set before its reusable slot is rebound.
        let node = self.bound_node(tree, index).filter(|node| {
            action.is_none_or(|action| self.result_slots.get(node) == Some(&action))
        });
        let visible = self.position(index).is_some()
            && node.is_none_or(|node| {
                if self.popup() && !self.open.presented {
                    let content = self.content.or(self.parts.content);
                    successors(Some(node), |&node| tree.parent(node))
                        .take_while(|&node| Some(node) != content)
                        .all(|node| tree.eligibility(node).is_a11y_projected())
                } else {
                    NodeEligibility::projects_semantics(tree.semantic_flags(node))
                }
            });
        let enabled = visible
            && !disabled
            && node.is_none_or(|node| !tree.pseudo_state(node).contains(P::DISABLED));
        let mut eligibility = ItemEligibility::EXISTS;
        eligibility.set(ItemEligibility::VISIBLE, visible);
        eligibility.set(
            ItemEligibility::FOCUSABLE | ItemEligibility::SELECTABLE,
            enabled,
        );
        eligibility
    }

    fn typeahead_match(&self, tree: &UiTree, current: Option<usize>) -> Option<usize> {
        let topology = OptionsTopology::new(self, tree);
        let from = current
            .and_then(|index| self.items.get(index))
            .map(|item| &item.key);
        let key = self.typeahead.find_key(tree, &topology, from, |key| {
            self.indices
                .get(key)
                .map(|&index| self.items[index].label.as_str())
        })?;
        self.indices.get(key).copied()
    }

    fn proposed_value(
        &mut self,
        tree: &UiTree,
        accepted: &UiValue,
        index: usize,
        seat: SeatId,
        choice: OptionChoice,
    ) -> Option<(UiValue, SeatSelectionCursor<RowKey>)> {
        let item = self.items.get(index)?;
        let key = &item.key;
        let mut selection = std::mem::take(&mut self.selection);
        let mut delta = std::mem::take(&mut self.selection_delta);
        let topology = OptionsTopology::new(self, tree);
        let cursor = selection.cursor(seat).cloned().unwrap_or_default();
        let op = match choice {
            OptionChoice::Toggle => SelectionOp::Toggle,
            OptionChoice::Extend { fallback_anchor } => {
                prepare_range_cursor(&mut selection, seat, &topology, fallback_anchor);
                SelectionOp::Extend
            }
        };
        selection.select(seat, key, op, &topology, &mut delta);
        let proposal = selection.cursor(seat).cloned().unwrap_or_default();
        let value = if self.multi_combobox() {
            // A search can hide selected keys, including keys with no option row at all.
            let keys = accepted.as_list().unwrap_or_default();
            if selection.contains(key) {
                UiValue::List(keys.iter().cloned().chain([item.value.clone()]).collect())
            } else {
                without_key(keys, &item.value)
            }
        } else if self.multiple {
            ordered_selection(&selection, |key| {
                topology
                    .eligibility(key)
                    .is_selectable()
                    .then(|| self.indices[key])
            })
        } else {
            key.to_value()
        };
        selection.set_cursor(seat, cursor);
        self.selection = selection;
        self.selection_delta = delta;
        self.sync_selection(accepted);
        Some((value, proposal))
    }

    fn reset_search(&mut self) {
        self.focus.clear();
        self.focus.clear_cursors();
        self.querying = false;
        self.explicit_highlight = false;
        self.inline_input_value = SmolStr::default();
        self.filter_query = SmolStr::default();
        self.visible = None;
        self.positions.clear();
        self.active = None;
        self.result_offset = 0;
        self.results.clear();
        self.command_indices.clear();
    }

    fn apply_query(&mut self, tree: &UiTree, query: SmolStr) {
        self.querying = true;
        self.reveal_after_layout = true;
        self.explicit_highlight = false;
        self.result_offset = 0;
        self.wheel_remainder = 0.0;
        self.filter_query = query;
        self.active = None;
        self.focus.clear();
        self.focus.clear_cursors();
        if self.registered_palette() {
            self.refresh_commands(tree);
        } else {
            self.filter_options();
        }
    }

    fn sync_bound_query(&mut self, tree: &UiTree) {
        if std::mem::take(&mut self.query_read_pending)
            && let Some(query) = self.bound_query.clone()
        {
            self.inline_input_value = query.clone();
            if self.filter_query != query {
                self.apply_query(tree, query);
            }
        }
    }

    fn refresh_commands(&mut self, tree: &UiTree) {
        let previous = self
            .active
            .and_then(|index| self.results.get(index))
            .map(|item| item.action);
        self.results.clear();
        self.command_indices.clear();
        let context = self.content.and_then(|content| {
            let context = self
                .embedded_context
                .as_ref()
                .or_else(|| tree.layer_command_context(content, self.opening_seat))?;
            Some((content, context))
        });
        let Some((content, context)) = context else {
            self.active = None;
            self.fit_command_window(false);
            return;
        };
        self.results
            .extend(tree.commands().iter().filter_map(|command| {
                let aliases = self
                    .command_aliases
                    .get(&command.action)
                    .map_or(&[][..], Vec::as_slice);
                let matched =
                    fuzzy_match_aliases(&command.label, self.filter_query.trim(), aliases)?;
                let availability = if self.embedded {
                    tree.evaluate_command(command.action, context, None)
                } else {
                    tree.evaluate_overlay_command(content, command.action, context, None)
                };
                if availability == CommandAvailability::Hidden {
                    return None;
                }
                let shortcut = tree
                    .effective_command_shortcut(command.action, context)
                    .map(|chord| chord.label(tree.shortcut_platform()).into());
                Some(CommandMatch {
                    action: command.action,
                    label: command.label.clone(),
                    availability,
                    shortcut,
                    matched,
                })
            }));
        self.results.sort_unstable_by(|left, right| {
            right
                .matched
                .score
                .cmp(&left.matched.score)
                .then_with(|| left.action.0.cmp(&right.action.0))
        });
        self.command_indices.extend(
            self.results
                .iter()
                .enumerate()
                .map(|(index, result)| (result.action, index)),
        );
        self.reveal_after_layout = true;
        self.active = previous
            .and_then(|action| self.command_indices.get(&action).copied())
            .filter(|&index| self.enabled_live(tree, index))
            .or_else(|| self.initial_active(tree));
        self.fit_command_window(true);
    }
}

struct OptionsTopology<'a> {
    collection: &'a Collection,
    tree: &'a UiTree,
    order: Range<usize>,
}

impl<'a> OptionsTopology<'a> {
    fn new(collection: &'a Collection, tree: &'a UiTree) -> Self {
        Self {
            collection,
            tree,
            order: 0..collection.len(),
        }
    }

    fn option_keys(&self, order: Range<usize>) -> impl DoubleEndedIterator<Item = &RowKey> {
        order.filter_map(|position| {
            let index = self.collection.visible_index(position)?;
            Some(&self.collection.items.get(index)?.key)
        })
    }

    fn in_order(&self, index: usize) -> Option<usize> {
        self.order
            .contains(&index)
            .then(|| index - self.order.start)
    }
}

impl CollectionTopology<RowKey> for OptionsTopology<'_> {
    fn eligibility(&self, key: &RowKey) -> ItemEligibility {
        self.collection
            .indices
            .get(key)
            .map_or_else(ItemEligibility::empty, |&index| {
                self.collection.eligibility(self.tree, index)
            })
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a RowKey>
    where
        RowKey: 'a,
    {
        self.option_keys(self.order.clone())
    }

    fn presentation_index(&self, key: &RowKey) -> Option<usize> {
        self.in_order(
            self.collection
                .position(*self.collection.indices.get(key)?)?,
        )
    }

    fn range<'a>(&'a self, anchor: &RowKey, head: &RowKey) -> impl Iterator<Item = &'a RowKey>
    where
        RowKey: 'a,
    {
        let order = self
            .presentation_index(anchor)
            .zip(self.presentation_index(head))
            .map_or(0..0, |(start, end)| {
                self.order.start + start.min(end)..self.order.start + start.max(end) + 1
            });
        self.option_keys(order)
    }
}

impl CollectionTopology<ActionId> for OptionsTopology<'_> {
    fn eligibility(&self, key: &ActionId) -> ItemEligibility {
        self.collection
            .command_indices
            .get(key)
            .map_or_else(ItemEligibility::empty, |&index| {
                self.collection.eligibility(self.tree, index)
            })
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a ActionId>
    where
        ActionId: 'a,
    {
        self.collection.results[self.order.clone()]
            .iter()
            .map(|result| &result.action)
    }

    fn presentation_index(&self, key: &ActionId) -> Option<usize> {
        self.in_order(*self.collection.command_indices.get(key)?)
    }
}

/// The selection core retains existing endpoints. Range cursors require selectable endpoints.
struct SelectableEndpoints<'a, T>(&'a T);

impl<T: CollectionTopology<RowKey>> CollectionTopology<RowKey> for SelectableEndpoints<'_, T> {
    fn eligibility(&self, key: &RowKey) -> ItemEligibility {
        let eligibility = self.0.eligibility(key);
        if eligibility.is_selectable() {
            eligibility
        } else {
            ItemEligibility::empty()
        }
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a RowKey>
    where
        RowKey: 'a,
    {
        self.0.presentation_order()
    }

    fn presentation_index(&self, key: &RowKey) -> Option<usize> {
        self.0.presentation_index(key)
    }
}

pub(super) struct KeyOrder<'a> {
    keys: &'a [RowKey],
    indices: FxHashMap<&'a RowKey, usize>,
}

impl<'a> KeyOrder<'a> {
    pub(super) fn new(keys: &'a [RowKey]) -> Self {
        Self {
            keys,
            indices: FxHashMap::default(),
        }
    }
}

impl CollectionTopology<RowKey> for KeyOrder<'_> {
    fn eligibility(&self, key: &RowKey) -> ItemEligibility {
        if self.presentation_index(key).is_some() {
            ItemEligibility::all()
        } else {
            ItemEligibility::empty()
        }
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a RowKey>
    where
        RowKey: 'a,
    {
        self.keys.iter().enumerate().filter_map(|(index, key)| {
            (self.indices.is_empty() || self.indices[key] == index).then_some(key)
        })
    }

    fn presentation_index(&self, key: &RowKey) -> Option<usize> {
        if self.indices.is_empty() {
            self.keys.iter().position(|candidate| candidate == key)
        } else {
            self.indices.get(key).copied()
        }
    }
}

pub(super) fn repair_selection_endpoints(
    selection: &mut SelectionCore<RowKey>,
    pending: &mut Option<(EditKey, SeatSelectionCursor<RowKey>)>,
    delta: &mut SelectionDelta<RowKey>,
    previous: &impl CollectionTopology<RowKey>,
    current: &impl CollectionTopology<RowKey>,
) {
    let current = SelectableEndpoints(current);
    if let Some((edit, cursor)) = pending {
        let accepted = selection.cursor(edit.seat).cloned().unwrap_or_default();
        selection.set_cursor(edit.seat, cursor.clone());
        if let Some(repaired) = selection.reanchor_with_topology(edit.seat, previous, &current) {
            *cursor = repaired;
        }
        selection.set_cursor(edit.seat, accepted);
    }
    selection.retain_with_topology(previous, &current, delta, |_, _| true);
}

pub(super) fn prepare_range_cursor(
    selection: &mut SelectionCore<RowKey>,
    seat: SeatId,
    topology: &impl CollectionTopology<RowKey>,
    fallback: Option<RowKey>,
) {
    let live = SelectableEndpoints(topology);
    if let Some(cursor) = selection.reanchor_with_topology(seat, topology, &live) {
        selection.set_cursor(seat, cursor);
    }
    if selection
        .cursor(seat)
        .and_then(|cursor| cursor.anchor.as_ref())
        .is_none()
        && let Some(anchor) = fallback.filter(|key| live.eligibility(key).is_selectable())
    {
        selection.set_cursor(
            seat,
            SeatSelectionCursor {
                anchor: Some(anchor),
                range_head: None,
            },
        );
    }
}

pub(super) fn sync_selection_readback(
    selection: &mut SelectionCore<RowKey>,
    delta: &mut SelectionDelta<RowKey>,
    keys: impl Iterator<Item = RowKey>,
) {
    let mut keys: SmallVec<[RowKey; 8]> = keys.collect();
    if !keys.spilled() {
        let mut unique = SmallVec::<[RowKey; 8]>::new();
        for key in keys.drain(..) {
            if !unique.contains(&key) {
                unique.push(key);
            }
        }
        selection.select_all(&KeyOrder::new(&unique), delta);
        return;
    }
    let mut topology = KeyOrder::new(&keys);
    for (index, key) in keys.iter().enumerate() {
        topology.indices.entry(key).or_insert(index);
    }
    selection.select_all(&topology, delta);
}

pub(super) fn ordered_selection(
    selection: &SelectionCore<RowKey>,
    rank: impl Fn(&RowKey) -> Option<usize>,
) -> UiValue {
    let mut entries: SmallVec<[_; 8]> = selection
        .iter()
        .filter_map(|key| Some((rank(key)?, key)))
        .collect();
    entries.sort_unstable_by_key(|&(index, _)| index);
    UiValue::List(entries.into_iter().map(|(_, key)| key.to_value()).collect())
}

fn is_row_key(value: &UiValue) -> bool {
    matches!(value, UiValue::Str(_) | UiValue::I64(_) | UiValue::U64(_))
}

fn without_key(keys: &[UiValue], key: &UiValue) -> UiValue {
    UiValue::List(keys.iter().filter(|value| *value != key).cloned().collect())
}

fn key_text(value: &UiValue) -> SmolStr {
    match value {
        UiValue::I64(value) => value.to_string().into(),
        UiValue::U64(value) => value.to_string().into(),
        _ => value.as_str().unwrap_or_default().into(),
    }
}

pub(super) fn row_keys(value: &UiValue) -> impl Iterator<Item = RowKey> + '_ {
    let keys = match value {
        UiValue::List(keys) => keys,
        _ => std::slice::from_ref(value),
    };
    keys.iter().filter_map(RowKey::from_value)
}

impl Collection {
    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        let owner = self.editor_owner(control);
        if !self.exiting {
            for &row in &self.rows {
                if !self.external || self.live_row(tree, row) {
                    self.project_row(projector, tree, control, owner, row);
                }
            }
        }
        self.project_owner(projector, tree, control);
        if self.exiting {
            return;
        }
        if self.editable() {
            if let Some(content) = self.content {
                tree.set_focus_on_pointer(content, FocusOnPointer::KeepPrior);
            }
            for node in [self.parts.input, self.parts.close].into_iter().flatten() {
                tree.set_focus_on_pointer(node, FocusOnPointer::Local);
            }
        }
        if let Some(empty) = self.parts.empty {
            tree.set_control_hidden(empty, self.len() != 0);
        }
        for part in control
            .parts
            .iter()
            .filter(|part| matches!(part.owner.part, GROUP | CONTENT | RESULTS | CHIP_REMOVE))
        {
            let mut projection = Projection::default();
            match part.owner.part {
                GROUP | CONTENT | RESULTS => {
                    projection.semantics.multiselectable =
                        part.owner.part == CONTENT && self.multiple;
                    self.project_status(&mut projection);
                }
                CHIP_REMOVE => {
                    let enabled = self.multi_combobox()
                        && self.selection_writable(tree, control)
                        && self
                            .chip_removals
                            .get(&part.node)
                            .is_some_and(|key| self.selection.contains(key))
                        && !tree
                            .pseudo_state(part.node)
                            .intersects(P::DISABLED | P::READ_ONLY);
                    activation(
                        tree,
                        part.node,
                        if enabled {
                            FocusMode::All
                        } else {
                            FocusMode::None
                        },
                        ControlKeys::empty(),
                    );
                    tree.set_focus_on_pointer(part.node, FocusOnPointer::KeepPrior);
                    projection.semantics.actions = activatable(enabled);
                }
                _ => continue,
            }
            projector.project(
                tree,
                control.spec,
                part.node,
                Some(part.owner.part),
                projection,
            );
        }
        if let Some(label) = self.parts.value_label {
            let resolved = self.value_label(&control.accepted);
            let fallback = resolved
                .is_empty()
                .then(|| {
                    tree.authored_semantics(label)
                        .and_then(|semantics| semantics.placeholder.as_deref())
                        .or_else(|| {
                            self.parts
                                .trigger
                                .and_then(|trigger| tree.authored_semantics(trigger))
                                .and_then(|semantics| semantics.placeholder.as_deref())
                        })
                        .map(SmolStr::new)
                })
                .flatten();
            let placeholder = fallback.is_some();
            set_text(tree, label, fallback.as_deref().unwrap_or(&resolved));
            let mut projection = Projection::default();
            if placeholder {
                projection.attr("data-placeholder", "true");
            }
            projector.project(tree, control.spec, label, Some(VALUE_LABEL), projection);
        }
        if let Some(close) = self.parts.close {
            activation(tree, close, FocusMode::All, ControlKeys::empty());
        }
    }

    fn project_status(&self, projection: &mut Projection) {
        projection.pseudo.set(P::OPEN, self.open.presented);
        projection.state = Some(if self.open.presented {
            "open"
        } else if self.popup() {
            "closed"
        } else {
            "idle"
        });
        projection.attr(
            "data-open",
            if self.open.presented { "true" } else { "false" },
        );
        projection.attr("data-empty", if self.len() == 0 { "true" } else { "false" });
        projection.attr("data-count", self.len().to_string());
        projection.attr("data-query", self.filter_query.clone());
    }

    pub(super) fn project_owner(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        let open = self.open.presented;
        let mut root = Projection {
            pseudo: control.projected_state(),
            ..Default::default()
        };
        self.project_status(&mut root);
        root.pseudo
            .set(P::READ_ONLY, !self.editable() && !control.writable());
        if let Some(value) = control.accepted.as_str() {
            root.attr("data-value", value);
        }
        let active = if self.popup() && !open {
            None
        } else if self
            .focus
            .cursors()
            .any(|(seat, _)| seat != SeatId::PRIMARY)
        {
            self.cursor_index(tree, &control.accepted, SeatId::PRIMARY)
                .and_then(|index| self.eligible_bound_node(tree, index))
        } else {
            self.active_node(tree)
        };
        if self.external
            && let Some(owner) = self.editor_owner(control)
        {
            let row = |index: usize| LogicalFocusRow {
                key: self.items[index].key.focus_key(),
                index,
                parent: None,
            };
            let default = self
                .selected_index(tree, &control.accepted)
                .or_else(|| self.initial_active(tree))
                .map(row);
            let cursors: SmallVec<[_; 4]> = self
                .focus
                .cursors()
                .filter_map(|(seat, key)| Some((seat, row(self.focus_index(tree, key)?))))
                .collect();
            tree.set_logical_focus_cursors(owner, default, cursors);
        }
        if !self.popup() {
            activation(tree, control.root, FocusMode::All, self.keys());
            root.semantics.active_descendant = active;
            root.semantics.multiselectable = self.multiple;
            root.semantics.actions = activatable(control.writable() && active.is_some());
        }
        projector.project(tree, control.spec, control.root, None, root);

        let frozen_input = self.parts.input.filter(|&input| {
            self.exiting
                && self
                    .content
                    .is_some_and(|content| within(tree, input, content))
        });
        if let Some(input) = frozen_input {
            set_text(tree, input, &self.inline_input_value);
            self.project_opener(projector, tree, control, input, INPUT, None);
        }
        if let Some(input) = self
            .parts
            .input
            .filter(|&input| Some(input) != frozen_input)
        {
            if !matches!(tree.kind(input), Some(NodeKind::Text(_))) {
                set_text(tree, input, "");
            }
            let config = tree
                .text_edit(input)
                .and_then(|edit| edit.config())
                .unwrap_or_default();
            tree.set_text_input(
                input,
                Some(config.with(|config| {
                    config.multiline = false;
                    config.clear_on_escape = false;
                })),
            );
            if !self.palette() {
                tree.set_write_bindings(input, &[]);
            }
            activation(tree, input, FocusMode::All, self.keys());
            if tree.marked_range_utf16(input).is_none() {
                set_text(tree, input, self.inline_input_value.as_str());
            }
            self.project_opener(projector, tree, control, input, INPUT, active);
            if tree.focused() == Some(input) && !tree.is_text_editing(input) {
                tree.set_text_editing(input, true);
            }
        }
        if let Some(trigger) = self.parts.trigger {
            activation(tree, trigger, FocusMode::All, self.navigation_keys());
            self.project_opener(
                projector,
                tree,
                control,
                trigger,
                TRIGGER,
                (!self.editable()).then_some(active).flatten(),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn project_opener(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
        node: NodeId,
        part: PartId,
        active: Option<NodeId>,
    ) {
        let mut projection = Projection {
            pseudo: control.projected_state(),
            ..Default::default()
        };
        self.project_status(&mut projection);
        projection.pseudo.set(
            P::READ_ONLY,
            part != INPUT && !self.palette() && !control.writable(),
        );
        let results = (self.palette() && part == INPUT)
            .then_some(self.parts.results)
            .flatten();
        projection.semantics.has_popup = Some(if self.palette() && part != INPUT {
            HasPopup::Dialog
        } else {
            HasPopup::ListBox
        });
        projection
            .semantics
            .controls
            .extend(results.or(self.content));
        if !self.palette() || part == INPUT {
            projection.semantics.active_descendant = active;
        }
        let mut actions = activatable(part == TRIGGER);
        if self.popup() && (part == TRIGGER || self.parts.trigger.is_none() && !self.palette()) {
            actions.set(
                fret_core::semantics::SemanticsActions::EXPAND,
                !self.open.presented,
            );
            actions.set(
                fret_core::semantics::SemanticsActions::COLLAPSE,
                self.open.presented,
            );
        }
        projection.semantics.actions = actions;
        if self.kind == ControlKind::Select && part == TRIGGER {
            projection.semantics.properties_mut().valuetext =
                Some(self.value_label(&control.accepted));
        }
        if let Some(value) = control.accepted.as_str() {
            projection.attr("data-value", value);
        }
        if let Some(feedback) = &self.field_feedback {
            feedback.apply(node, &mut projection);
        }
        projector.project(tree, control.spec, node, Some(part), projection);
    }

    fn project_row(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
        owner: Option<NodeId>,
        row: Row,
    ) {
        let index = self.row_index(row);
        let command = self
            .registered_palette()
            .then(|| self.results.get(index))
            .flatten();
        let option = (!self.registered_palette())
            .then(|| self.items.get(index))
            .flatten();
        let position = self.position(index);
        let visible = position.is_some() && (command.is_some() || option.is_some());
        tree.set_control_hidden(row.node, !visible);
        activation(tree, row.node, FocusMode::None, ControlKeys::empty());
        tree.set_control_pointer_focus(row.node, owner);
        let highlighted = (!self.popup() || self.open.presented) && self.active == Some(index);
        let eligibility = self.eligibility(tree, index);
        let enabled = eligibility.is_selectable();
        let selected = if self.palette() {
            enabled && highlighted
        } else {
            (enabled || self.multi_combobox())
                && option.is_some_and(|item| self.selection.contains(&item.key))
        };
        let mut projection = Projection {
            active: highlighted,
            state: Some(if selected { "selected" } else { "idle" }),
            ..Default::default()
        };
        projection.pseudo.set(P::SELECTED, selected);
        projection.attr("data-selected", if selected { "true" } else { "false" });
        if let Some(position) = position {
            let edge = match (position == 0, position + 1 == self.len()) {
                (true, true) => "only",
                (true, false) => "first",
                (false, true) => "last",
                _ => "middle",
            };
            projection.attr("data-member-edge", edge);
        }
        projection.semantics.actions = activatable(
            visible
                && enabled
                && (self.palette() || self.selection_writable(tree, control))
                && !(self.multi_combobox() && tree.pseudo_state(row.node).contains(P::READ_ONLY)),
        );
        projection.semantics.position_in_set = position.map(|index| index + 1);
        projection.semantics.size_of_set = visible.then(|| self.len());
        projection.semantics.aria_disabled = visible && !enabled;
        if visible && !enabled {
            projection.attr("data-disabled", "true");
        }
        if let Some(item) = option {
            projection.semantics.label = Some(item.label.clone());
            projection.attr("data-key", key_text(&item.value));
            projection.attr("data-label", item.label.clone());
        }
        if let Some(result) = command {
            Self::project_command_row(tree, row, result, &mut projection);
        }
        if self.registered_palette() {
            for (part, node) in [(OPTION_LABEL, row.label), (SHORTCUT, row.shortcut)] {
                let Some(node) = node else { continue };
                let mut ink = Projection::default();
                if visible && !enabled {
                    ink.attr("data-disabled", "true");
                }
                projector.project(tree, control.spec, node, Some(part), ink);
            }
        }
        projector.project(tree, control.spec, row.node, Some(OPTION), projection);
    }

    fn project_command_row(
        tree: &mut UiTree,
        row: Row,
        result: &CommandMatch,
        projection: &mut Projection,
    ) {
        projection.semantics.label = Some(result.label.clone());
        projection.attr("data-label", result.label.clone());
        projection.attr("data-key", result.action.0.to_string());
        if let Some(shortcut) = &result.shortcut {
            projection.attr("data-shortcut", shortcut.clone());
        }
        if let Some(node) = row
            .label
            .or_else(|| matches!(tree.kind(row.node), Some(NodeKind::Text(_))).then_some(row.node))
        {
            set_text(tree, node, &result.label);
        }
        if let Some(node) = row.shortcut {
            set_text(tree, node, result.shortcut.as_deref().unwrap_or_default());
        }
        let reason = match &result.availability {
            CommandAvailability::Disabled { reason } => reason.as_ref(),
            _ => None,
        };
        if let Some(reason) = reason {
            projection.semantics.description = Some(reason.clone());
            projection.attr("data-disabled-reason", reason.clone());
        }
        if let Some(node) = row.reason {
            set_text(tree, node, reason.map_or("", SmolStr::as_str));
        }
        if !result.matched.grapheme_ranges.is_empty() {
            projection.attr(
                "data-match-graphemes",
                match_ranges(&result.matched.grapheme_ranges),
            );
        }
    }

    fn keys(&self) -> ControlKeys {
        if self.editable() {
            return ControlKeys::VERTICAL
                | ControlKeys::PAGE
                | ControlKeys::ENTER
                | ControlKeys::EDITING
                | ControlKeys::PRESERVE_SHIFT;
        }
        self.navigation_keys()
    }

    fn navigation_keys(&self) -> ControlKeys {
        let mut keys =
            ControlKeys::VERTICAL | ControlKeys::EDGES | ControlKeys::PAGE | Typeahead::KEYS;
        if self.range_selection() {
            keys |= ControlKeys::SELECT_ALL;
        }
        keys
    }

    fn value_label(&self, value: &UiValue) -> SmolStr {
        if let Some(text) = &self.free_text
            && value.as_str() == Some(text.as_str())
        {
            return text.clone();
        }
        let mut labels = row_keys(value)
            .filter_map(|key| self.indices.get(&key))
            .map(|&index| &self.items[index].label);
        if self.multiple {
            labels
                .map(SmolStr::as_str)
                .collect::<Vec<_>>()
                .join(", ")
                .into()
        } else {
            labels.next().cloned().unwrap_or_default()
        }
    }

    fn sync_selection(&mut self, accepted: &UiValue) {
        if self.free_text.as_deref() != accepted.as_str() {
            self.free_text = None;
        }
        sync_selection_readback(
            &mut self.selection,
            &mut self.selection_delta,
            row_keys(accepted).filter(|_| self.free_text.is_none()),
        );
        self.selection_stamp = Some(accepted.clone());
    }

    fn selection_writable(&self, tree: &UiTree, control: &ControlState) -> bool {
        control.writable()
            && !(self.multi_combobox()
                && tree
                    .pseudo_state(control.root)
                    .intersects(P::DISABLED | P::READ_ONLY))
    }
}

fn match_ranges(ranges: &[Range<usize>]) -> String {
    use std::fmt::Write;
    let mut text = String::new();
    for range in ranges {
        if !text.is_empty() {
            text.push(',');
        }
        let _ = write!(text, "{}:{}", range.start, range.end);
    }
    text
}

fn set_text(tree: &mut UiTree, node: NodeId, text: &str) {
    if !matches!(tree.kind(node), Some(NodeKind::Text(current)) if current == text) {
        let _ = tree.node_mut(node).and_then(|mut node| node.set_text(text));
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

    pub(super) fn configure_collection_parts(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        id: ControlId,
    ) {
        if let Some(request) = self
            .collection(id)
            .and_then(|collection| collection.open_request.as_ref())
            && let Some(receipt) = store.edit_settlement_for(request.root, request.tx)
        {
            self.settle_collection_open_request(
                tree,
                receipt.occupant,
                receipt.tx,
                receipt.outcome,
            );
        }
        let open_port = self
            .collection(id)
            .filter(|collection| collection.popup())
            .map(|_| {
                let root = self.controls[id].root;
                let port = ValuePort::resolve_live(tree, store, mount, root, id, VISIBILITY);
                let writer = port.writer_authority(store);
                (port, writer)
            });
        let control = &mut self.controls[id];
        let Behavior::Collection(collection) = &mut control.behavior else {
            return;
        };
        let mut parts = CollectionParts::default();
        for binding in &control.parts {
            let slot = match binding.owner.part {
                INPUT => &mut parts.input,
                TRIGGER => &mut parts.trigger,
                CONTENT => &mut parts.content,
                RESULTS => &mut parts.results,
                EMPTY => &mut parts.empty,
                VALUE_LABEL => &mut parts.value_label,
                CLOSE => &mut parts.close,
                _ => continue,
            };
            slot.get_or_insert(binding.node);
        }
        collection.parts = parts;
        if collection.kind == ControlKind::Combobox {
            let owner = PartOwner {
                control: id,
                part: CHIP_REMOVE,
            };
            collection
                .chip_removals
                .retain(|node, _| self.owners.get(node) == Some(&owner));
            for binding in control.parts.iter().filter(|part| part.owner == owner) {
                let node = binding.node;
                let key = mount
                    .active_prop(store, node, "item-key")
                    .or_else(|| {
                        let chip = successors(tree.parent(node), |&node| tree.parent(node))
                            .take_while(|&node| node != control.root)
                            .find(|ancestor| {
                                self.owners
                                    .get(ancestor)
                                    .is_some_and(|part| part.control == id && part.part == CHIP)
                            })?;
                        mount.active_prop(store, chip, "item-key")
                    })
                    .as_ref()
                    .and_then(RowKey::from_value);
                if collection.chip_removals.get(&node) == key.as_ref() {
                    continue;
                }
                if collection.chip_removals.remove(&node).is_some() {
                    tree.reset_interactive_state(node);
                    let _ = tree.retire_occupant(node);
                }
                if let Some(key) = key {
                    collection.chip_removals.insert(node, key);
                }
            }
        }
        if let Some((port, writer)) = open_port {
            // Optional two-way bindings can have a destination before their first value.
            if matches!(port, ValuePort::TwoWay { .. }) && collection.authored_open.is_none() {
                collection.authored_open = Some(false);
            }
            if collection.open_port.as_ref() != Some(&port) || collection.open_writer != writer {
                collection.open_request = None;
            }
            collection.open_port = Some(port);
            collection.open_writer = writer;
        }
        if collection.palette() {
            collection.palette_dismiss = collection.parts.content.is_some_and(|content| {
                mount
                    .request_route(tree, store, content, &EventKind::Dismiss)
                    .is_some()
            });
            collection.palette_close = collection
                .parts
                .content
                .zip(collection.parts.close)
                .is_some_and(|(content, close)| {
                    mount
                        .request_route(tree, store, close, &EventKind::Click)
                        .is_some()
                        && interactive_modal_close(tree, close, content)
                });
        }
        if collection.external {
            return;
        }
        if collection.palette() {
            collection.authored_palette =
                control.parts.iter().any(|part| {
                    part.owner.part == OPTION
                        && mount.active_prop(store, part.node, "item-key").is_some()
                }) || mount.active_prop(store, control.root, "authored-results")
                    == Some(UiValue::Bool(true));
        }
        let boundary = collection
            .parts
            .content
            .filter(|_| collection.popup())
            .unwrap_or(control.root);
        let mut items = Vec::new();
        let mut rows = Vec::new();
        let mut keys = FxHashSet::default();
        let mut authored_keys = FxHashMap::default();
        for binding in control
            .parts
            .iter()
            .filter(|part| part.owner.part == OPTION)
        {
            let node = binding.node;
            if !within(tree, node, boundary) {
                tree.set_control_hidden(node, true);
                continue;
            }
            let index = rows.len();
            let row = Row {
                node,
                occupant: tree.occupant_id(node),
                index,
                ..Default::default()
            };
            if !collection.registered_palette() {
                let value = mount
                    .active_prop(store, node, "item-key")
                    .filter(is_row_key)
                    .or_else(|| tree.key(node).map(UiValue::from));
                let Some((key, value)) = value
                    .and_then(|value| Some((RowKey::from_value(&value)?, value)))
                    .filter(|(key, _)| key.as_str() != Some("") && keys.insert(key.clone()))
                else {
                    tree.set_control_hidden(node, true);
                    continue;
                };
                let label = tree
                    .authored_semantics(node)
                    .and_then(|semantics| semantics.label.clone())
                    .or_else(|| text_label(tree, node))
                    .unwrap_or_else(|| key_text(&value));
                authored_keys.insert(node, key.clone());
                items.push(OptionItem {
                    key,
                    value,
                    label,
                    disabled: false,
                });
            }
            rows.push(row);
        }
        let replaced: SmallVec<[NodeId; 4]> = collection
            .authored_keys
            .iter()
            .filter_map(|(&node, previous)| {
                (mount.is_live_node(node)
                    && self
                        .owners
                        .get(&node)
                        .is_some_and(|owner| owner.control == id)
                    && authored_keys.get(&node) != Some(previous))
                .then_some(node)
            })
            .collect();
        tree.reset_interactive_subtrees(replaced.iter().copied());
        for node in replaced {
            let _ = tree.retire_occupant(node);
            if let Some(row) = rows.iter_mut().find(|row| row.node == node) {
                row.occupant = tree.occupant_id(node);
            }
        }
        collection.authored_keys = authored_keys;
        let row_index: FxHashMap<_, _> = rows
            .iter()
            .enumerate()
            .map(|(index, row)| (row.node, index))
            .collect();
        for row in &collection.rows {
            if !row_index.contains_key(&row.node)
                && self
                    .owners
                    .get(&row.node)
                    .is_none_or(|owner| owner.control == id)
            {
                tree.set_control_pointer_focus(row.node, None);
            }
        }
        for part in control.parts.iter().filter(|binding| {
            matches!(
                binding.owner.part,
                OPTION_LABEL | SHORTCUT | DISABLED_REASON
            )
        }) {
            let Some(index) = successors(tree.parent(part.node), |&node| tree.parent(node))
                .take_while(|&node| node != control.root)
                .find_map(|node| row_index.get(&node).copied())
            else {
                continue;
            };
            let row = &mut rows[index];
            match part.owner.part {
                OPTION_LABEL => {
                    row.label = Some(part.node);
                    if let Some(item) = items.get_mut(index)
                        && tree
                            .authored_semantics(row.node)
                            .is_none_or(|semantics| semantics.label.is_none())
                        && let Some(label) = text_label(tree, part.node)
                    {
                        item.label = label;
                    }
                }
                SHORTCUT => row.shortcut = Some(part.node),
                DISABLED_REASON => row.reason = Some(part.node),
                _ => {}
            }
        }
        collection
            .result_slots
            .retain(|node, _| row_index.contains_key(node));
        collection.rows = rows;
        let mut previous = None;
        if !collection.registered_palette() {
            if collection.exiting {
                collection.deferred_items = (collection.items != items).then_some(items);
            } else if collection.items != items {
                previous = Some(collection.replace_items(items));
            }
        }
        collection.index_rows();
        if let Some(previous) = previous {
            collection.items_replaced(tree, &previous);
        }
    }

    pub(super) fn begin_controlled_collection_exit(&mut self, tree: &mut UiTree, id: ControlId) {
        let control = &mut self.controls[id];
        let Behavior::Collection(collection) = &mut control.behavior else {
            return;
        };
        collection.authored_open = Some(false);
        collection.observed_open = Some(false);
        collection.close(tree, &mut self.owners);
        self.anchored_overlays.remove(&id);
    }

    pub(super) fn detached_collection(&self, tree: &UiTree, id: ControlId) -> bool {
        self.collection(id)
            .is_some_and(|collection| collection.open.presented && !collection.layer_live(tree))
    }

    pub(super) fn sync_collection(&mut self, tree: &mut UiTree, id: ControlId) {
        if self.collection(id).is_some_and(|collection| {
            collection.open.presented
                && (!collection.has_palette_exit()
                    || !collection.embedded && !collection.layer_live(tree))
        }) {
            self.retire_collection_presentation(tree, id);
        }
        let control = &mut self.controls[id];
        let focus_owner = match &control.behavior {
            Behavior::Collection(collection) => collection.editor_owner(control),
            _ => None,
        };
        let Behavior::Collection(collection) = &mut control.behavior else {
            return;
        };
        let content = collection.parts.content;
        if collection.content != content {
            collection.clear_select_press(tree);
            collection.open_request = None;
            self.anchored_overlays.remove(&id);
            if collection.popup() {
                if let Some(previous) = collection.content {
                    tree.unregister_layer(previous);
                }
                collection.open.retire();
                collection.end_exit(tree, &mut self.owners);
                if !collection.embedded
                    && let Some(content) = content
                {
                    let _ = tree.park_layer(content);
                }
            }
            collection.content = content;
            collection.focus.clear();
            collection.focus.clear_cursors();
        }
        let trigger = collection
            .parts
            .trigger
            .or(collection.parts.input)
            .unwrap_or(control.root);
        if collection
            .open_request
            .as_ref()
            .is_some_and(|request| !request.is_live(tree, trigger))
        {
            collection.open_request = None;
        }
        if collection.exiting
            && !content.is_some_and(|node| tree.pseudo_state(node).contains(P::EXITING))
        {
            collection.end_exit(tree, &mut self.owners);
        }
        let open_changed = collection.observed_open != collection.authored_open;
        if open_changed {
            collection.observed_open = collection.authored_open;
            if collection.authored_open == Some(false) {
                collection.close(tree, &mut self.owners);
                self.anchored_overlays.remove(&id);
            }
        }
        if collection.embedded
            && let Some(content) = content
        {
            tree.set_control_hidden(content, !collection.open.presented);
        }
        if open_changed {
            collection.execution_frame = None;
        }
        let open_requested = collection.authored_open == Some(true) && !collection.open.presented;
        if collection.exiting && !open_requested {
            return;
        }
        collection.sync_bound_query(tree);
        let mut focus = std::mem::take(&mut collection.focus);
        focus.retain(|request| {
            Some(request.owner()) == focus_owner && collection.reveal_index(tree, request).is_some()
        });
        collection.focus = focus;
        if collection
            .selection_stamp
            .as_ref()
            .is_none_or(|old| !same_selection(old, &control.value_state.accepted))
        {
            collection.sync_selection(&control.value_state.accepted);
        }
        if !collection.palette()
            && !collection.querying
            && !(collection.multi_combobox() && collection.composing(tree))
        {
            collection.inline_input_value = if collection.editable()
                && collection.parts.trigger.is_none()
                && !collection.multi_combobox()
            {
                collection.value_label(&control.value_state.accepted)
            } else {
                SmolStr::default()
            };
        }
        if !collection.popup()
            && let Some(owner) = focus_owner
        {
            let seat = collection.focus_seat.unwrap_or(SeatId::PRIMARY);
            if tree.focused_for_seat(seat) == Some(owner) {
                collection.focus_seat = Some(seat);
            } else if collection.focus_seat.is_some()
                && !tree
                    .focused_for_seat(seat)
                    .is_some_and(|focus| within(tree, focus, owner))
            {
                collection.leave_focus(tree, owner, seat);
            }
        }
        collection.sync_row_visibility(tree);
        if !collection.registered_palette()
            && (collection.focus_seat.is_some() || collection.open.presented)
            && collection.pending_focus_index(tree).is_none()
            && collection
                .active
                .is_none_or(|index| !collection.enabled_live(tree, index))
        {
            collection.active = collection
                .selected_index(tree, &control.value_state.accepted)
                .or_else(|| collection.initial_active(tree));
        }
        if collection.registered_palette() {
            collection.fit_command_window(collection.reveal_after_layout);
            collection.sync_command_slots(tree);
            collection.index_rows();
        }
        if collection.open.presented
            && !collection.embedded
            && let Some(content) = collection.content
            && let Some(surface) = tree.layer_surface(content)
        {
            let layer = tree
                .surface_layers(surface)
                .find(|layer| layer.root == content);
            if let Some(mut layer) = layer {
                if collection.palette() {
                    layer.scrim_color = collection
                        .scrim_color
                        .unwrap_or(fret_render::Color::TRANSPARENT);
                    layer.backdrop_blur = collection.backdrop_blur;
                    layer.placement_target =
                        Some(PlacementTarget::ViewportTop(collection.placement_inset));
                } else if let Some(placement) = &mut layer.placement {
                    placement.gap = collection.placement_gap;
                }
                let _ = tree.update_open_layer(surface, layer);
            }
        }
        if open_requested {
            let request = collection.open_request.as_ref().filter(|request| {
                request.open
                    && (request.intent.is_none()
                        || tree.focus_revision_for_seat(request.seat) == request.focus_revision)
            });
            let (surface, seat) = request.map_or_else(
                || (tree.interaction_root(control.root), SeatId::PRIMARY),
                |request| (request.surface.node, request.seat),
            );
            let transaction = request.map(|request| request.tx);
            if self.present_collection(tree, surface, id, seat, transaction.is_some()) {
                let intent = self
                    .collection_mut(id)
                    .and_then(|collection| collection.open_request.take())
                    .filter(|request| request.applied && Some(request.tx) == transaction)
                    .and_then(|request| request.intent);
                if let Some(intent) = intent {
                    self.apply_select_open_intent(tree, surface, id, seat, intent);
                }
            }
        }
    }

    pub(super) fn retire_collection(&mut self, tree: &mut UiTree, id: ControlId) {
        self.anchored_overlays.remove(&id);
        let Some(collection) = self.collection(id) else {
            return;
        };
        let rows: SmallVec<[NodeId; 32]> = collection.rows.iter().map(|row| row.node).collect();
        let external = collection.external;
        if collection.popup()
            && let Some(content) = collection.content
        {
            tree.unregister_layer(content);
        }
        for node in rows {
            tree.clear_logical_focus_item(node);
            tree.set_control_pointer_focus(node, None);
            if external {
                self.owners.remove(&node);
                if let Some(projector) = &self.projector {
                    projector.clear(tree, node);
                }
            }
        }
    }
}

impl Collection {
    fn fit_command_window(&mut self, reveal_active: bool) -> bool {
        let previous = self.result_offset;
        let slots = self.rows.len();
        self.result_offset = self
            .result_offset
            .min(self.results.len().saturating_sub(slots));
        if reveal_active && let Some(active) = self.active {
            if active < self.result_offset {
                self.result_offset = active;
            } else if slots > 0 && active >= self.result_offset + slots {
                self.result_offset = active + 1 - slots;
            }
        }
        previous != self.result_offset
    }

    fn sync_command_slots(&mut self, tree: &mut UiTree) {
        for row in &mut self.rows {
            let next = self
                .open
                .presented
                .then(|| self.results.get(self.result_offset + row.index))
                .flatten()
                .map(|result| result.action);
            let previous = self.result_slots.remove(&row.node);
            if previous.is_some() && previous != next {
                tree.reset_interactive_state(row.node);
                let _ = tree.retire_occupant(row.node);
                row.occupant = tree.occupant_id(row.node);
            }
            if let Some(action) = next {
                self.result_slots.insert(row.node, action);
            }
        }
    }
}

fn text_label(tree: &UiTree, node: NodeId) -> Option<SmolStr> {
    match tree.kind(node)? {
        NodeKind::Text(text) if !text.is_empty() => Some(text.clone()),
        NodeKind::RichText(rich) if !rich.text.is_empty() => Some(rich.text.clone()),
        _ => None,
    }
}

pub(super) fn same_selection(previous: &UiValue, next: &UiValue) -> bool {
    match (previous, next) {
        (UiValue::List(previous), UiValue::List(next)) => Arc::ptr_eq(previous, next),
        _ => previous == next,
    }
}

impl BaseRuntime {
    pub(super) fn restore_collection_item(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        request: fret_core::behaviors::LogicalFocusRestore,
    ) {
        let Some(collection) = self.collection(id) else {
            return;
        };
        if collection
            .pending_focus_index_for_seat(tree, request.seat)
            .is_some()
        {
            return;
        }
        let index = RowKey::from_focus_key(request.key.as_str())
            .and_then(|key| collection.focus_index(tree, &key))
            .or_else(|| {
                let start = request.previous_index.min(collection.items.len());
                (start..collection.items.len())
                    .chain((0..start).rev())
                    .find(|&index| collection.enabled_live(tree, index))
            });
        if let Some(key) = index
            .and_then(|index| collection.items.get(index))
            .map(|item| item.key.clone())
        {
            self.focus_collection_item_by_key(tree, request.surface, id, &key, request.seat);
        }
    }

    /// Opens a popup on the given surface, capturing the focused command context for a palette.
    pub fn open_collection(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        seat: SeatId,
    ) -> bool {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return false;
        }
        self.sync_collection_if_live(tree, id);
        if self
            .collection(id)
            .is_some_and(|collection| collection.open.presented)
        {
            return self.collection(id).is_some_and(|collection| {
                collection.embedded
                    || collection
                        .content
                        .and_then(|content| tree.layer_surface(content))
                        == Some(surface)
            });
        }
        if self
            .collection(id)
            .is_some_and(|collection| collection.authored_open == Some(false))
        {
            return self.request_collection_open(
                tree,
                surface,
                id,
                seat,
                ChangeSource::Programmatic,
            );
        }
        if !self.collection(id).is_some_and(Collection::multi_combobox) {
            self.cancel(tree, id, false);
        }
        if !self.present_collection(tree, surface, id, seat, true) {
            return false;
        }
        self.project(tree, id);
        if let Some(index) = self.collection(id).and_then(Collection::active_index)
            && self.collection(id).is_some_and(|collection| {
                collection.external && collection.bound_node(tree, index).is_none()
            })
        {
            self.highlight(tree, surface, id, index, seat, true);
            if let Some(collection) = self.collection_mut(id) {
                collection.explicit_highlight = false;
            }
        }
        true
    }

    fn request_collection_open(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        seat: SeatId,
        source: ChangeSource,
    ) -> bool {
        self.request_collection_open_with_intent(tree, surface, id, seat, source, None)
    }

    fn request_collection_open_with_intent(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        seat: SeatId,
        source: ChangeSource,
        intent: Option<SelectOpenIntent>,
    ) -> bool {
        if self
            .collection(id)
            .is_some_and(|collection| collection.authored_open == Some(false))
        {
            self.propose_collection_open(tree, id, (surface, seat, source), true, intent)
        } else {
            self.open_collection(tree, surface, id, seat)
        }
    }

    fn present_collection(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        seat: SeatId,
        capture_context: bool,
    ) -> bool {
        let Some(control) = self.state(id) else {
            return false;
        };
        let Some(collection) = self.collection(id) else {
            return false;
        };
        let Some(content) = collection.content.filter(|_| collection.popup()) else {
            return false;
        };
        if collection.open.presented {
            return collection.embedded || tree.layer_surface(content) == Some(surface);
        }
        if !collection.has_palette_exit() {
            return false;
        }
        let palette = collection.palette();
        if !(tree.can_interact_for_seat(surface, seat, control.root, Interaction::Restore)
            || palette
                && !collection.embedded
                && tree.interaction_root(control.root) == surface
                && tree.is_available(control.root))
        {
            return false;
        }
        let embedded = collection.embedded;
        let owner = collection.editor_owner(control);
        let anchor = collection
            .parts
            .trigger
            .or(owner)
            .filter(|&node| !within(tree, node, content));
        let input = collection.parts.input;
        let embedded_context = embedded
            .then(|| {
                tree.capture_command_context(surface, seat, None)
                    .map(Arc::new)
            })
            .flatten();
        let layer = if palette {
            let Some(input) = input.filter(|&node| within(tree, node, content)) else {
                return false;
            };
            if capture_context
                && !embedded
                && let Some(context) = tree.capture_command_context(surface, seat, None)
            {
                tree.set_next_layer_command_context(content, Arc::new(context));
            }
            Layer::new(content, LayerKind::Modal).with(|layer| {
                layer.placement_target =
                    Some(PlacementTarget::ViewportTop(collection.placement_inset));
                layer.initial_focus = Some(input);
                layer.placement_size = PlacementSize::FIT_AVAILABLE_MAIN;
                layer.block_shortcuts = true;
                if let Some(color) = collection.scrim_color {
                    layer.scrim_color = color;
                }
                layer.backdrop_blur = collection.backdrop_blur;
            })
        } else {
            let Some(anchor) = anchor.filter(|&node| {
                tree.can_interact_for_seat(surface, seat, node, Interaction::Restore)
            }) else {
                return false;
            };
            Layer::new(content, LayerKind::Popover).with(|layer| {
                if collection.multi_combobox() {
                    // The chips belong to the opener even when they sit beside the input.
                    layer.anchor = Some(control.root);
                    layer.placement_target = Some(PlacementTarget::Anchor(anchor));
                } else {
                    layer.anchor = Some(anchor);
                }
                layer.placement = Some(Placement {
                    gap: collection.placement_gap,
                    ..Placement::default()
                });
                layer.placement_size =
                    PlacementSize::MATCH_ANCHOR_WIDTH | PlacementSize::FIT_AVAILABLE_MAIN;
                layer.hide_when_detached = true;
                layer.initial_focus = input.filter(|&node| within(tree, node, content));
            })
        }
        .with(|layer| {
            layer.dismiss_on_escape = true;
            layer.dismiss_on_backdrop = true;
        });
        let control = &mut self.controls[id];
        let Behavior::Collection(collection) = &mut control.behavior else {
            return false;
        };
        if collection.exiting {
            collection.end_exit(tree, &mut self.owners);
        }
        collection.open.set_requested_open(true);
        collection.reveal_after_layout = true;
        collection.execution_frame = None;
        if embedded {
            tree.set_control_hidden(content, false);
            collection.open.set_presented(true);
        } else if collection.open.present(tree, surface, layer).is_err() {
            collection.open.set_requested_open(false);
            return false;
        } else {
            tree.set_control_hidden(content, false);
            if !palette {
                self.anchored_overlays.insert(id);
            }
        }
        collection.embedded_context = embedded_context;
        collection.opening_seat = if palette && !embedded && !capture_context {
            tree.focused_seats()
                .find(|(seat, focus)| {
                    *seat != SeatId::PRIMARY
                        && Some(*focus) == owner
                        && tree.layer_command_context(content, *seat).is_some()
                })
                .map_or(seat, |(seat, _)| seat)
        } else {
            seat
        };
        collection.sync_bound_query(tree);
        collection.sync_row_visibility(tree);
        collection.active = collection
            .selected_index(tree, &control.value_state.accepted)
            .or_else(|| collection.initial_active(tree));
        if collection.registered_palette() {
            collection.refresh_commands(tree);
            collection.fit_command_window(true);
            collection.sync_command_slots(tree);
            collection.index_rows();
        }
        if let Some(owner) = owner.filter(|&node| tree.focused_for_seat(seat) != Some(node)) {
            let _ = tree.set_focus_for_seat(surface, seat, owner);
        }
        true
    }

    fn sync_collection_if_live(&mut self, tree: &mut UiTree, id: ControlId) {
        if self.collection(id).is_some() {
            self.sync_collection(tree, id);
        }
    }

    /// Resolves an outside press or Escape delivered through [`UiTree::drain_dismiss_attempts`].
    pub fn resolve_collection_dismissal(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        attempt: DismissAttempt,
        accept: bool,
    ) -> bool {
        if !self.owns(tree, store) {
            return false;
        }
        let Some(owner) = self
            .part_owner(attempt.root)
            .filter(|owner| owner.part == CONTENT)
        else {
            return false;
        };
        let Some(collection) = self
            .collection(owner.control)
            .filter(|collection| collection.content == Some(attempt.root))
        else {
            return false;
        };
        if !accept || !tree.is_current_dismiss_attempt(attempt) {
            return tree.resolve_dismiss_attempt(attempt, false);
        }
        if collection.is_controlled_open() {
            let can_delegate = !collection.palette()
                || store.has_deliverable_event(tree, attempt.root, &EventKind::Dismiss);
            let delegated = if can_delegate {
                delegate_dismiss(
                    tree,
                    attempt.root,
                    attempt.seat,
                    attempt.source,
                    Some(attempt),
                )
            } else {
                let _ = tree.resolve_dismiss_attempt(attempt, false);
                false
            };
            let requested = self.propose_collection_open(
                tree,
                owner.control,
                (attempt.surface, attempt.seat, attempt.source),
                false,
                None,
            );
            return delegated || requested;
        }
        let collection = self
            .collection_mut(owner.control)
            .expect("attached collection");
        if collection.open.resolve_dismissal(tree, attempt, true) {
            self.close_collection(tree, owner.control, attempt.source);
        } else {
            return false;
        }
        true
    }

    /// Re-evaluates visible commands after a caller changes registry bindings or availability.
    pub fn set_command_palette_aliases(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        action: ActionId,
        aliases: Vec<SmolStr>,
    ) -> bool {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return false;
        }
        let Some(collection) = self
            .collection_mut(id)
            .filter(|collection| collection.registered_palette())
        else {
            return false;
        };
        if aliases.is_empty() {
            collection.command_aliases.remove(&action);
        } else {
            collection.command_aliases.insert(action, aliases);
        }
        self.refresh_command_palette(tree, id);
        true
    }

    /// Re-evaluates visible commands after a caller changes registry bindings or availability.
    pub fn refresh_command_palette(&mut self, tree: &mut UiTree, id: ControlId) -> bool {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return false;
        }
        let Some(collection) = self
            .collection_mut(id)
            .filter(|collection| collection.registered_palette() && collection.open.presented)
        else {
            return false;
        };
        collection.refresh_commands(tree);
        self.project(tree, id);
        true
    }

    pub(super) fn collection_accepted(&mut self, tree: &mut UiTree, key: EditKey) {
        let Some(control) = self.controls.get_mut(key.control) else {
            return;
        };
        let collection = match &mut control.behavior {
            Behavior::Collection(collection) => collection,
            Behavior::TreeView(view) => {
                view.selection_accepted(key);
                return;
            }
            _ => return,
        };
        let cursor = collection
            .pending_cursor
            .take_if(|(pending, _)| *pending == key);
        // An older selection receipt must leave an in-progress search composition usable.
        let close = collection.popup()
            && (!collection.multiple
                || collection.close_on_select && cursor.is_some() && !collection.composing(tree));
        if let Some((_, cursor)) = cursor {
            collection.selection.set_cursor(key.seat, cursor);
        }
        if let Some((_, free_text)) = collection
            .pending_text
            .take_if(|(pending, _)| *pending == key)
        {
            collection.querying = false;
            collection.free_text = free_text
                .filter(|text| control.value_state.accepted.as_str() == Some(text.as_str()));
        }
        collection.sync_selection(&control.value_state.accepted);
        if close {
            self.close_collection(
                tree,
                key.control,
                tree.active_input_device_for_seat(key.seat).source(),
            );
        }
    }

    fn close_collection(&mut self, tree: &mut UiTree, id: ControlId, source: ChangeSource) {
        if let Some(collection) = self.collection(id).filter(|collection| {
            collection.open.presented
                && (collection.embedded || collection.layer_live(tree))
                && collection.authored_open.is_some()
        }) {
            let seat = collection.opening_seat;
            let surface = tree.interaction_root(self.controls[id].root);
            let dismiss = collection.content.filter(|_| collection.palette_dismiss);
            if !self.propose_collection_open(tree, id, (surface, seat, source), false, None)
                && let Some(content) = dismiss
            {
                let _ = delegate_dismiss(tree, content, seat, source, None);
            }
            return;
        }
        self.retire_collection_presentation(tree, id);
        self.project(tree, id);
    }

    fn retire_collection_presentation(&mut self, tree: &mut UiTree, id: ControlId) {
        let Some(control) = self.controls.get_mut(id) else {
            return;
        };
        let Behavior::Collection(collection) = &mut control.behavior else {
            return;
        };
        collection.close(tree, &mut self.owners);
        self.anchored_overlays.remove(&id);
        self.cancel(tree, id, false);
    }

    /// Settles collection popups after the host changes focus programmatically.
    pub fn settle_collection_focus(&mut self, tree: &mut UiTree, surface: NodeId, seat: SeatId) {
        if self.owner.is_some_and(|owner| owner.0 == tree.id()) {
            self.settle_collection_popups(tree, surface, seat, ChangeSource::Programmatic);
        }
    }

    fn settle_collection_popups(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) {
        let focused = tree.focused_for_seat(seat);
        let closing: SmallVec<[ControlId; 2]> = tree
            .surface_layers(surface)
            .filter_map(|layer| {
                let owner = self.part_owner(layer.root)?;
                let collection = self.collection(owner.control)?;
                (collection.open.presented
                    && collection.opening_seat == seat
                    && (!collection.layer_live(tree)
                        || !collection.palette()
                            && focused.is_none_or(|focus| {
                                !collection.contains_focus(
                                    tree,
                                    self.controls[owner.control].root,
                                    focus,
                                )
                            })))
                .then_some(owner.control)
            })
            .collect();
        for id in closing {
            self.close_collection(tree, id, source);
        }
    }

    fn propose_collection_open(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        (surface, seat, source): (NodeId, SeatId, ChangeSource),
        open: bool,
        intent: Option<SelectOpenIntent>,
    ) -> bool {
        let frame = self.frame;
        let root = self.controls[id].root;
        let Some(collection) = self.collection_mut(id) else {
            return false;
        };
        if collection.authored_open == Some(open) {
            return true;
        }
        let trigger = collection
            .parts
            .trigger
            .or(collection.parts.input)
            .unwrap_or(root);
        if collection.open_request.as_ref().is_some_and(|request| {
            request.frame == frame
                && request.open == open
                && request.seat == seat
                && request.surface.node == surface
                && request.is_live(tree, trigger)
        }) {
            return true;
        }
        collection.open_request = None;
        let (Some(route), Some(root), Some(trigger), Some(surface)) = (
            collection.open_route(),
            tree.occupant_id(root),
            tree.occupant_id(trigger),
            tree.occupant_id(surface),
        ) else {
            return false;
        };
        let tx = TransactionId::allocate();
        let value = UiValue::Bool(open);
        let origin = tree.surface_origin(surface.node);
        let mut proposal = CoreEditProposal::absolute(
            tx,
            EditPhase::Commit,
            value.clone(),
            ChangeReason::TriggerToggle,
            seat,
            origin,
        )
        .with_occupant(trigger);
        proposal.writer = Some(collection.open_writer);
        let request = fret_core::input::AuthoredEventInput {
            source_kind: source,
            seat,
            surface: origin,
            tx,
            point: None,
            command_context: None,
            payload: Some(value),
        };
        let queued = match route {
            WriteRoute::LocalPath(path) => {
                let mut begin = proposal.clone();
                begin.phase = EditPhase::Begin;
                tree.queue_path_proposal(root, path, None, source, begin, false)
                    && tree.queue_path_proposal(root, path, None, source, proposal, true)
            }
            WriteRoute::HostPath(path) => {
                tree.queue_path_proposal(root, path, None, source, proposal, false)
            }
            WriteRoute::AuthoredRequest { event, generation } => EventRoute::Authored(generation)
                .dispatch_proposal(
                    tree,
                    root.node,
                    trigger.node,
                    &EventKind::named(event),
                    request,
                    proposal.with_occupant(root),
                ),
            _ => route.dispatch_request(tree, root.node, request),
        };
        if queued {
            collection.open_request = Some(CollectionOpenRequest {
                tx,
                open,
                frame,
                root,
                trigger,
                surface,
                seat,
                intent,
                focus_revision: tree.focus_revision_for_seat(seat),
                applied: false,
            });
        }
        queued
    }

    /// Delivers a terminal receipt for a controlled popup's `open` request.
    /// Apply receipts before projecting the corresponding authoritative `open` value.
    pub fn settle_collection_open_request(
        &mut self,
        tree: &UiTree,
        occupant: OccupantId,
        tx: TransactionId,
        outcome: SettlementOutcome,
    ) -> bool {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return false;
        }
        let Some(id) = self.control(occupant.node) else {
            return false;
        };
        let Some(collection) = self.collection_mut(id) else {
            return false;
        };
        let Some(request) = collection
            .open_request
            .as_mut()
            .filter(|request| request.tx == tx && request.root == occupant)
        else {
            return false;
        };
        if request.open
            && request.is_live(tree, request.trigger.node)
            && matches!(outcome, SettlementOutcome::Applied { .. })
        {
            request.applied = true;
        } else {
            collection.open_request = None;
        }
        true
    }

    pub(super) fn is_authored_palette_option(&self, tree: &UiTree, target: NodeId) -> bool {
        self.target(tree, target)
            .and_then(|(id, row)| {
                let collection = self.collection(id)?;
                let &index = collection.row_nodes.get(&row)?;
                Some(
                    collection.authored_palette
                        && row == target
                        && collection.bound_node(tree, index) == Some(row),
                )
            })
            .unwrap_or(false)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn activate_collection(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
        semantic: bool,
    ) -> crate::SemanticDispatch {
        let mut consumed_activate = false;
        let edit_key = self.activate_collection_inner(
            tree,
            store,
            surface,
            id,
            target,
            seat,
            source,
            semantic,
            &mut consumed_activate,
        );
        crate::SemanticDispatch {
            handled: consumed_activate || edit_key.is_some(),
            edit_key,
            consumed_activate,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn activate_collection_inner(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
        semantic: bool,
        consumed_activate: &mut bool,
    ) -> Option<EditKey> {
        let control = self.state(id)?;
        let collection = self.collection(id)?;
        if self
            .part_owner(target)
            .is_some_and(|part| part.part == CHIP_REMOVE)
        {
            let key = collection.chip_removals.get(&target)?.to_value();
            return self.remove_combobox_key(
                tree,
                store,
                id,
                EditOrigin {
                    target,
                    surface,
                    seat,
                    source,
                },
                &key,
            );
        }
        let click = |tree: &mut UiTree| {
            tree.with_input_origin(surface, seat, |tree| {
                tree.trigger_for_seat(target, &fret_core::input::EventKind::Click, source, seat)
            })
        };
        if collection.parts.close == Some(target) && collection.open.presented {
            *consumed_activate = click(tree);
            self.close_collection(tree, id, source);
            return self.collection_event_key(id, seat);
        }
        let trigger = collection.parts.trigger == Some(target);
        let opener = trigger || collection.parts.input == Some(target);
        let dismiss = (trigger
            || opener && !collection.palette() && source == ChangeSource::Programmatic)
            && collection.open.presented
            && (collection.editable()
                || !matches!(source, ChangeSource::Keyboard | ChangeSource::Gamepad));
        if dismiss || opener && !collection.open.presented {
            if dismiss {
                if semantic && trigger {
                    *consumed_activate = click(tree);
                }
                self.close_collection(tree, id, source);
            } else {
                let opened = self.request_collection_open(tree, surface, id, seat, source);
                if trigger {
                    *consumed_activate = click(tree);
                }
                if !opened && !*consumed_activate {
                    return None;
                }
            }
            return self.collection_event_key(id, seat);
        }
        if collection.popup() && !collection.open.presented {
            return None;
        }
        let submit_editor = Some(target) == collection.editor_owner(control)
            && (!collection.editable()
                || matches!(source, ChangeSource::Keyboard | ChangeSource::Gamepad));
        if submit_editor
            && collection.kind == ControlKind::Autocomplete
            && !collection.explicit_highlight
        {
            return self.submit_autocomplete_text(tree, store, surface, id, target, seat, source);
        }
        let index = match collection.row_nodes.get(&target).copied() {
            Some(index) if collection.bound_node(tree, index) == Some(target) => index,
            None if submit_editor
                && collection
                    .pending_focus_index_for_seat(tree, seat)
                    .is_none() =>
            {
                let index = collection.current_index(tree, &control.accepted, seat)?;
                if collection.external && collection.bound_node(tree, index).is_none() {
                    return None;
                }
                index
            }
            _ => return None,
        };
        let choice = if (!semantic || source != ChangeSource::Programmatic)
            && tree.input_modifiers().shift
            && collection.range_selection()
        {
            OptionChoice::Extend {
                fallback_anchor: None,
            }
        } else {
            OptionChoice::Toggle
        };
        let palette = collection.palette();
        let direct_option = collection.bound_node(tree, index) == Some(target);
        if semantic && !palette && direct_option && collection.enabled_live(tree, index) {
            *consumed_activate = click(tree);
        }
        let edit =
            self.choose_collection_item(tree, store, surface, seat, source, id, index, choice);
        if palette && direct_option && edit.is_some() {
            *consumed_activate = true;
        }
        edit
    }

    fn collection_event_key(&self, id: ControlId, seat: SeatId) -> Option<EditKey> {
        Some(EditKey {
            control: id,
            generation: self.state(id)?.generation,
            seat,
            tx: TransactionId::allocate().0,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn choose_collection_item(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        seat: SeatId,
        source: ChangeSource,
        id: ControlId,
        index: usize,
        choice: OptionChoice,
    ) -> Option<EditKey> {
        let control = self.controls.get_mut(id)?;
        let Behavior::Collection(collection) = &mut control.behavior else {
            return None;
        };
        let input = collection.parts.input;
        let trigger = collection.parts.trigger;
        if !collection.can_choose_option(tree, surface, seat, index) || collection.composing(tree) {
            return None;
        }
        if collection.palette() {
            let frame = self.frame;
            if collection.execution_frame == Some(frame) {
                return None;
            }
            if collection.authored_palette {
                if tree.trigger_for_seat(
                    collection.bound_node(tree, index)?,
                    &fret_core::input::EventKind::Click,
                    source,
                    seat,
                ) {
                    collection.execution_frame = Some(frame);
                    return self.collection_event_key(id, seat);
                }
                return None;
            }
            let content = collection.content?;
            let action = collection.results.get(index)?.action;
            let context = collection
                .embedded_context
                .as_ref()
                .or_else(|| tree.layer_command_context(content, seat))?
                .clone();
            let executed = if collection.embedded {
                tree.execute_command(action, &context, None, source)
            } else if collection.authored_open.is_some() {
                tree.queue_overlay_command(content, action, &context, source)
            } else {
                tree.execute_overlay_command(content, action, &context, None, source)
            };
            if executed {
                collection.execution_frame = Some(frame);
                self.close_collection(tree, id, source);
                return self.collection_event_key(id, seat);
            }
            self.refresh_command_palette(tree, id);
            return None;
        }
        let target = input.or(trigger).unwrap_or(control.root);
        let (value, cursor) =
            collection.proposed_value(tree, &control.value_state.accepted, index, seat, choice)?;
        if collection.kind == ControlKind::Select
            && !collection.multiple
            && value == control.value_state.accepted
        {
            self.close_collection(tree, id, source);
            return self.collection_event_key(id, seat);
        }
        self.highlight(tree, surface, id, index, seat, false);
        self.submit_collection_value(
            tree,
            store,
            id,
            EditOrigin {
                target,
                surface,
                seat,
                source,
            },
            value,
            Some(cursor),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_autocomplete_text(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        let value = UiValue::from(self.collection(id)?.inline_input_value.as_str());
        self.submit_collection_value(
            tree,
            store,
            id,
            EditOrigin {
                target,
                surface,
                seat,
                source,
            },
            value,
            None,
        )
    }

    fn remove_combobox_key(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        origin: EditOrigin,
        key: &UiValue,
    ) -> Option<EditKey> {
        let collection = self.collection(id)?;
        if !collection.multi_combobox() || collection.composing(tree) {
            return None;
        }
        let keys = self.state(id)?.accepted_value().as_list()?;
        if !keys.contains(key) {
            return None;
        }
        let value = without_key(keys, key);
        self.submit_collection_value(tree, store, id, origin, value, None)
    }

    fn submit_collection_value(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        origin: EditOrigin,
        value: UiValue,
        cursor: Option<SeatSelectionCursor<RowKey>>,
    ) -> Option<EditKey> {
        let EditOrigin {
            target,
            surface,
            seat,
            source,
        } = origin;
        let control = self.state(id)?;
        if !control.writable()
            || control.port.is_secret(store)
            || !tree.can_interact_for_seat(surface, seat, target, Interaction::Edit)
            || self.collection(id).is_some_and(Collection::multi_combobox)
                && (!tree.can_interact_for_seat(surface, seat, control.root, Interaction::Edit)
                    || control.writer_authority(store) == WriterAuthority::ReadOnly)
        {
            return None;
        }
        let reason = match source {
            ChangeSource::Keyboard | ChangeSource::Gamepad => fret_core::ChangeReason::StepKey,
            _ => fret_core::ChangeReason::TriggerToggle,
        };
        let key = self.begin_edit(tree, id, origin, reason)?;
        if let Some(collection) = self.collection_mut(id) {
            if collection.multiple {
                collection.pending_cursor = cursor.map(|cursor| (key, cursor));
            } else if collection.kind == ControlKind::Autocomplete {
                let free_text = value.as_str().filter(|_| cursor.is_none());
                collection.pending_text = Some((key, free_text.map(SmolStr::new)));
            }
        }
        self.preview_edit(
            tree,
            id,
            EditProposal::absolute(value, EditPhase::Commit, reason),
        )?;
        self.submit(tree, store, id)
    }

    fn begin_select_press(
        &mut self,
        input: &mut RoutedInput<'_>,
        pointer: PointerId,
        origin: [f32; 2],
    ) -> bool {
        let device = input.pointer_device;
        if !input.physical_pointer
            || input.composing
            || !origin.into_iter().all(f32::is_finite)
            || !input.tree.pointer_hover_eligible(pointer)
        {
            return false;
        }
        let Some((id, trigger)) = input
            .target
            .and_then(|target| self.target(input.tree, target))
        else {
            return false;
        };
        let Some(content) = self
            .collection(id)
            .filter(|collection| {
                collection.kind == ControlKind::Select
                    && collection.parts.trigger == Some(trigger)
                    && !collection.open.presented
            })
            .and_then(|collection| collection.content)
        else {
            return false;
        };
        let seat = input.event.seat();
        let source = input.source();
        if !input
            .tree
            .can_interact_for_seat(input.surface, seat, trigger, Interaction::Activate)
            || !input.tree.capture_pointer_for_device(
                device,
                PointerCapture {
                    id: pointer,
                    target: trigger,
                    button: PointerButton::Primary,
                    pointer_lock: false,
                    cancel_on_escape: true,
                },
            )
        {
            return false;
        }
        self.resume_collection_hover(id);
        let result = self.activate_collection(
            input.tree,
            input.store,
            input.surface,
            id,
            trigger,
            seat,
            source,
            false,
        );
        if result.handled
            && input
                .tree
                .transfer_pointer_capture_for_device(device, pointer, content)
        {
            self.collection_mut(id).expect("select exists").select_press = Some(SelectPress {
                contact: (device, pointer),
                origin,
                dragged: false,
            });
        } else {
            let _ = input
                .tree
                .release_pointer_capture_for_device(device, pointer, trigger);
        }
        true
    }

    fn route_select_press(&mut self, input: &mut RoutedInput<'_>) -> bool {
        if let InputEvent::PointerDown {
            id,
            point,
            button: PointerButton::Primary,
        } = *input.event
        {
            return self.begin_select_press(input, id, point);
        }
        let Some(capture) = input.capture_before else {
            return false;
        };
        let Some(owner) = self.part_owner(capture.target) else {
            return false;
        };
        let id = owner.control;
        let Some(collection) = self.collection_mut(id) else {
            return false;
        };
        if collection.content != Some(capture.target)
            || !collection
                .select_press
                .as_ref()
                .is_some_and(|press| Some(press.contact) == input.pointer_contact())
        {
            return false;
        }
        let (point, release) = match *input.event {
            InputEvent::PointerMove { point, .. }
                if input.physical_pointer && input.target == Some(capture.target) =>
            {
                if let Some(press) = &mut collection.select_press {
                    press.dragged |=
                        (point[0] - press.origin[0]).hypot(point[1] - press.origin[1]) >= 5.0;
                }
                (point, false)
            }
            InputEvent::PointerUp {
                point,
                button: PointerButton::Primary,
                ..
            } => {
                let press = collection.select_press.take().expect("active select press");
                let moved = press.dragged
                    || (point[0] - press.origin[0]).hypot(point[1] - press.origin[1]) >= 5.0;
                if input.target != Some(capture.target) || !moved {
                    return true;
                }
                (point, true)
            }
            InputEvent::PointerCancel { .. } => {
                collection.clear_select_press(input.tree);
                return true;
            }
            _ => return false,
        };
        let seat = input.event.seat();
        let Some((option, index)) = self.select_drag_option(input, id, point) else {
            return true;
        };
        if release {
            let source = input.source();
            let _ = input
                .tree
                .emit_cue(option, CueTrigger::Click, source, seat, point);
            self.activate_collection(
                input.tree,
                input.store,
                input.surface,
                id,
                option,
                seat,
                source,
                true,
            );
        } else {
            self.highlight(input.tree, input.surface, id, index, seat, false);
        }
        true
    }

    fn select_drag_option(
        &self,
        input: &RoutedInput<'_>,
        id: ControlId,
        point: [f32; 2],
    ) -> Option<(NodeId, usize)> {
        let hit = input
            .tree
            .hit_test_with(input.surface, point, input.hit_filter)?;
        let (owner, option) = self.target(input.tree, hit)?;
        let collection = self.collection(id)?;
        let index = *collection.row_nodes.get(&option)?;
        (owner == id
            && collection.position(index).is_some()
            && collection.bound_node(input.tree, index) == Some(option)
            && collection.enabled_live(input.tree, index)
            && input.tree.can_interact_for_seat(
                input.surface,
                input.event.seat(),
                option,
                Interaction::Activate,
            )
            && input.hit_filter.is_none_or(|filter| {
                input
                    .tree
                    .layout_point(option, point)
                    .zip(input.tree.bounds(option))
                    .is_some_and(|(point, bounds)| {
                        filter(option, [point[0] - bounds.x, point[1] - bounds.y])
                    })
            }))
        .then_some((option, index))
    }

    pub(super) fn collection_enter_precedes_form(&self, input: &RoutedInput<'_>) -> bool {
        !input.composing
            && matches!(input.event, InputEvent::KeyDown { stroke, repeat: false }
            if matches!(stroke.key, KeyCode::Enter | KeyCode::NumpadEnter) && !stroke.modifiers.shortcut())
            && input
                .before
                .and_then(|node| self.target(input.tree, node))
                .is_some_and(|(id, target)| {
                    self.collection(id).is_some_and(|collection| {
                        collection.editor_owner(&self.controls[id]) == Some(target)
                            && (collection.open.presented
                                && collection.active.is_some()
                                && (collection.kind == ControlKind::Autocomplete
                                    && collection.explicit_highlight
                                    || collection.kind == ControlKind::Combobox)
                                || collection.multi_combobox()
                                    && !collection.filter_query.is_empty()
                                    && self.control_action_route(id, target, CREATE).is_some())
                    })
                })
    }

    pub(super) fn route_collection(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let seat = input.event.seat();
        for focus in [input.before, input.tree.focused_for_seat(seat)]
            .into_iter()
            .flatten()
        {
            let Some((id, _)) = self.target(input.tree, focus) else {
                continue;
            };
            if matches!(input.event, InputEvent::WindowFocus(false))
                && input.tree.interaction_root(focus) == input.surface
                && let Some(collection) = self.collection_mut(id)
            {
                collection.clear_select_press(input.tree);
            }
            let Some(collection) = self.collection(id) else {
                continue;
            };
            let control = &self.controls[id];
            let focused = input.tree.focused_for_seat(seat);
            if !collection.popup() {
                let entered = focused.is_some_and(|node| within(input.tree, node, control.root));
                if entered && collection.focus_seat.is_none() {
                    let collection = self.collection_mut(id).expect("collection exists");
                    collection.focus_seat = Some(seat);
                    self.project(input.tree, id);
                } else if !entered && input.before == Some(focus) {
                    let owner = control.root;
                    let collection = self.collection_mut(id).expect("collection exists");
                    collection.leave_focus(input.tree, owner, seat);
                    self.project(input.tree, id);
                }
            } else if !input.cleanup_only
                && collection.open.presented
                && collection.opening_seat == seat
                && !collection.palette()
                && focused
                    .is_none_or(|node| !collection.contains_focus(input.tree, control.root, node))
            {
                self.close_collection(input.tree, id, input.source());
            }
        }
        let source = input.source();
        if !input.cleanup_only {
            self.settle_collection_popups(input.tree, input.surface, seat, source);
        }
        if self.route_select_press(input) {
            return true;
        }
        if let Some((id, _)) = input
            .before
            .and_then(|target| self.target(input.tree, target))
            && let Some(collection) = self.collection_mut(id)
            && collection.focus.get(seat).is_some()
            && collection
                .pending_focus_index_for_seat(input.tree, seat)
                .is_none()
        {
            collection.focus.cancel(seat);
        }
        if input.cleanup_only {
            return false;
        }
        if let Some(scroll) = input.event.scroll_delta()
            && !matches!(input.event, InputEvent::Wheel { modifiers, .. }
                | InputEvent::TrackpadScroll { modifiers, .. } if modifiers.ctrl)
            && let Some((id, _)) = input
                .target
                .and_then(|target| self.target(input.tree, target))
            && let Some(collection) = self
                .collection_mut(id)
                .filter(|collection| collection.registered_palette() && collection.open.presented)
            && let Some(content) = collection.content
            && input.target.is_some_and(|target| {
                within(
                    input.tree,
                    target,
                    collection.parts.results.unwrap_or(content),
                )
            })
        {
            return self.scroll_command_results(input.tree, id, scroll[1]);
        }
        let pointer = matches!(
            input.event,
            InputEvent::PointerDown { .. } | InputEvent::PointerMove { .. }
        );
        let target = if pointer { input.target } else { input.before };
        let Some((id, target)) = target.and_then(|target| self.target(input.tree, target)) else {
            return false;
        };
        if self.collection(id).is_none() || input.tree.kind(target).is_none() {
            return false;
        }
        if let InputEvent::PointerMove {
            id: pointer,
            point,
            delta,
        } = *input.event
        {
            if !input.physical_pointer
                || input.composing
                || matches!(pointer, fret_core::PointerId::Touch(_))
            {
                return false;
            }
            let resumed_hover = if let Some(motion) = self
                .collection_mut(id)
                .and_then(|collection| collection.keyboard_hover.as_mut())
            {
                if delta.iter().all(|component| component.is_finite()) {
                    motion[0] += delta[0];
                    motion[1] += delta[1];
                }
                if motion[0].hypot(motion[1]) <= 1.0 {
                    return false;
                }
                if input.tree.pointer_hover_eligible(pointer) {
                    self.resume_collection_hover(id);
                }
                true
            } else {
                false
            };
            let Some(collection) = self.collection(id) else {
                return false;
            };
            if (input
                .tree
                .pointer_hovers_for_device(input.pointer_device, pointer, target)
                || resumed_hover
                    && input
                        .tree
                        .hit_test_with(input.surface, point, input.hit_filter)
                        .and_then(|hit| self.target(input.tree, hit))
                        == Some((id, target)))
                && (!collection.popup() || collection.open.presented)
                && let Some(index) =
                    successors(Some(target), |&node| input.tree.parent(node))
                        .take_while(|node| *node != self.controls[id].root)
                        .find_map(|node| {
                            collection.row_nodes.get(&node).copied().filter(|&index| {
                                collection.bound_node(input.tree, index) == Some(node)
                            })
                        })
                && collection.active != Some(index)
                && collection.position(index).is_some()
                && collection.enabled_live(input.tree, index)
            {
                self.highlight(input.tree, input.surface, id, index, seat, false);
            }
            return false;
        }
        if matches!(input.event, InputEvent::PointerDown { .. }) {
            self.resume_collection_hover(id);
        }
        let Some(collection) = self.collection(id) else {
            return false;
        };
        let editor = Some(target) == collection.editor_owner(&self.controls[id]);
        let trigger = collection.parts.trigger == Some(target);
        if !editor && !trigger {
            return false;
        }
        let editable = editor && collection.editable();
        let palette = collection.palette();
        if palette
            && collection.embedded
            && collection.open.presented
            && matches!(input.key(), Some(KeyCode::Escape))
            && !input.composing
        {
            self.close_collection(input.tree, id, input.source());
            return true;
        }
        if editable && input.tree.semantic_flags(target).contains(F::SECRET) {
            return false;
        }
        if input.composing || input.tree.marked_range_utf16(target).is_some() {
            if editable
                && matches!(input.event, InputEvent::TextCommit(_))
                && input.tree.marked_range_utf16(target).is_none()
            {
                return self.update_collection_query(input, id, target);
            }
            if editable {
                if matches!(input.key(), Some(KeyCode::Escape))
                    && input.tree.marked_range_utf16(target).is_none()
                {
                    self.sync_collection_editor_text(input.tree, id, target);
                } else {
                    self.read_collection_editor(input.tree, id, target, QueryUpdate::Preedit);
                }
            }
            return false;
        }
        if input.target != Some(target) && input.tree.input_control_key() != Some(target) {
            return false;
        }
        if !input
            .tree
            .can_interact_for_seat(input.surface, seat, target, Interaction::Focus)
        {
            return false;
        }
        if editable
            && collection.multi_combobox()
            && collection.inline_input_value.is_empty()
            && matches!(input.event, InputEvent::KeyDown { stroke, repeat: false }
                if stroke.key == KeyCode::Backspace && stroke.modifiers.without_locks() == Modifiers::default())
            && matches!(input.tree.kind(target), Some(NodeKind::Text(text)) if text.is_empty())
            && let Some(key) = self.controls[id]
                .accepted_value()
                .as_list()
                .and_then(|keys| keys.last())
                .cloned()
        {
            return self
                .remove_combobox_key(
                    input.tree,
                    input.store,
                    id,
                    EditOrigin {
                        target,
                        surface: input.surface,
                        seat,
                        source,
                    },
                    &key,
                )
                .is_some();
        }
        if editable
            && matches!(
                input.event,
                InputEvent::TextCommit(_) | InputEvent::KeyDown { .. }
            )
        {
            self.update_collection_query(input, id, target);
        }
        if matches!(
            input.event,
            InputEvent::PointerDown {
                button: PointerButton::Primary,
                ..
            }
        ) && editable
            && !palette
        {
            if !self
                .collection(id)
                .is_some_and(|collection| collection.open.presented)
            {
                self.request_collection_open(input.tree, input.surface, id, seat, input.source());
            }
            return false;
        }
        if !editable
            && Typeahead::input_owner(
                input.tree,
                input.surface,
                input.event,
                input.before,
                input.target,
            ) == Some(target)
            && let Some(text) = Typeahead::input_text(input.event, input.composing)
        {
            return self.route_collection_typeahead(input, id, target, text);
        }
        let (key, modifiers, repeat) = match input.event {
            InputEvent::KeyDown { stroke, repeat } => (&stroke.key, stroke.modifiers, *repeat),
            InputEvent::Navigate {
                direction: NavDirection::Up,
                ..
            } => (
                &KeyCode::Arrow(NavDirection::Up),
                Modifiers::default(),
                false,
            ),
            InputEvent::Navigate {
                direction: NavDirection::Down,
                ..
            } => (
                &KeyCode::Arrow(NavDirection::Down),
                Modifiers::default(),
                false,
            ),
            _ => return false,
        };
        let source = input.source();
        let open = self
            .collection(id)
            .is_some_and(|collection| collection.open.presented);
        if editable
            && !modifiers.shortcut()
            && !(palette && modifiers.shift)
            && !repeat
            && matches!(key, KeyCode::Enter | KeyCode::NumpadEnter)
        {
            let Some(collection) = self.collection(id) else {
                return false;
            };
            let index =
                collection.current_index(input.tree, self.controls[id].accepted_value(), seat);
            if collection.multi_combobox()
                && !collection.filter_query.is_empty()
                && !index.is_some_and(|index| {
                    collection.can_choose_option(input.tree, input.surface, seat, index)
                })
                && self.control_action_route(id, target, CREATE).is_some()
                && input
                    .tree
                    .can_interact_for_seat(input.surface, seat, target, Interaction::Edit)
            {
                return self
                    .emit_control_action(
                        input.tree,
                        id,
                        EditOrigin {
                            target,
                            surface: input.surface,
                            seat,
                            source,
                        },
                        CREATE,
                        Some(UiValue::from(collection.filter_query.as_str())),
                    )
                    .is_some();
            }
            if !open && collection.kind == ControlKind::Combobox {
                return self.request_collection_open(input.tree, input.surface, id, seat, source);
            }
            if collection.kind == ControlKind::Autocomplete && !collection.explicit_highlight {
                return self
                    .submit_autocomplete_text(
                        input.tree,
                        input.store,
                        input.surface,
                        id,
                        target,
                        seat,
                        source,
                    )
                    .is_some();
            }
            if let Some(index) = index {
                return self
                    .choose_collection_item(
                        input.tree,
                        input.store,
                        input.surface,
                        seat,
                        source,
                        id,
                        index,
                        OptionChoice::Toggle,
                    )
                    .is_some()
                    || palette;
            }
            if palette {
                let _ = input.tree.trigger_for_seat(
                    target,
                    &fret_core::input::EventKind::Submit,
                    source,
                    seat,
                );
            }
            return palette;
        }
        if input.tree.input_control_key() != Some(target) || (editable && modifiers.shift) {
            return false;
        }
        let popup = self.collection(id).is_some_and(Collection::popup);
        match key {
            KeyCode::Arrow(NavDirection::Down | NavDirection::Up)
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageUp
            | KeyCode::PageDown => {
                let was_closed = popup && !open;
                if was_closed
                    && self.collection(id).is_some_and(|collection| {
                        collection.kind == ControlKind::Select
                            && collection.authored_open == Some(false)
                    })
                {
                    return self.request_collection_open_with_intent(
                        input.tree,
                        input.surface,
                        id,
                        seat,
                        source,
                        Some(SelectOpenIntent::Navigate(key.clone())),
                    );
                }
                if was_closed
                    && !self.request_collection_open(
                        input.tree,
                        input.surface,
                        id,
                        seat,
                        input.source(),
                    )
                {
                    return false;
                }
                let Some(collection) = self.collection(id) else {
                    return false;
                };
                if popup && !collection.open.presented {
                    return true;
                }
                let accepted = self.controls[id].accepted_value();
                let next = if was_closed && matches!(key, KeyCode::Arrow(_)) {
                    if matches!(key, KeyCode::Arrow(NavDirection::Up))
                        && collection.selected_index(input.tree, accepted).is_none()
                    {
                        collection.move_active(input.tree, accepted, &KeyCode::End, seat)
                    } else {
                        collection.active
                    }
                } else {
                    collection
                        .move_active(input.tree, accepted, key, seat)
                        .or_else(|| {
                            (collection.kind == ControlKind::Autocomplete
                                && matches!(key, KeyCode::Arrow(_)))
                            .then_some(collection.active)
                            .flatten()
                            .filter(|&index| collection.enabled_live(input.tree, index))
                        })
                };
                if let Some(index) = next {
                    let range =
                        (modifiers.shift && collection.range_selection()).then(|| VirtualRange {
                            fallback_anchor: collection.focus.range_anchor(
                                input.tree,
                                seat,
                                || {
                                    collection
                                        .current_index(input.tree, accepted, seat)
                                        .and_then(|index| collection.items.get(index))
                                        .map(|item| item.key.clone())
                                },
                            ),
                            source,
                        });
                    self.suspend_collection_hover(id);
                    self.highlight(input.tree, input.surface, id, index, seat, true);
                    if let Some(range) = range {
                        if self.collection_mut(id).is_some_and(|collection| {
                            collection.focus.set_range(seat, range.clone())
                        }) {
                            return true;
                        }
                        self.choose_collection_item(
                            input.tree,
                            input.store,
                            input.surface,
                            seat,
                            source,
                            id,
                            index,
                            OptionChoice::Extend {
                                fallback_anchor: range.fallback_anchor,
                            },
                        );
                    }
                }
            }
            KeyCode::Character(_)
                if modifiers.shortcut()
                    && self.collection(id).is_some_and(Collection::range_selection) =>
            {
                let control = &mut self.controls[id];
                let Behavior::Collection(collection) = &mut control.behavior else {
                    return false;
                };
                let mut selection = std::mem::take(&mut collection.selection);
                let mut delta = std::mem::take(&mut collection.selection_delta);
                let topology = OptionsTopology::new(collection, input.tree);
                selection.select_all(&topology, &mut delta);
                let value =
                    ordered_selection(&selection, |key| collection.indices.get(key).copied());
                collection.selection = selection;
                collection.selection_delta = delta;
                collection.sync_selection(&control.value_state.accepted);
                self.submit_collection_value(
                    input.tree,
                    input.store,
                    id,
                    EditOrigin {
                        target,
                        surface: input.surface,
                        seat,
                        source,
                    },
                    value,
                    None,
                );
            }
            _ => return false,
        }
        true
    }

    fn route_collection_typeahead(
        &mut self,
        input: &mut RoutedInput<'_>,
        id: ControlId,
        owner: NodeId,
        text: &str,
    ) -> bool {
        let seat = input.event.seat();
        let now = Typeahead::input_time(input.tree);
        let control = &mut self.controls[id];
        let Behavior::Collection(collection) = &mut control.behavior else {
            return false;
        };
        let Some(owner) = input.tree.occupant_id(owner) else {
            return false;
        };
        let closed = collection.popup() && !collection.open.presented;
        if closed
            && collection.kind == ControlKind::Select
            && collection.authored_open == Some(false)
        {
            let mut typeahead = Typeahead::default();
            return typeahead.push_for(input.tree, owner, now, text)
                && self.request_collection_open_with_intent(
                    input.tree,
                    input.surface,
                    id,
                    seat,
                    input.source(),
                    Some(SelectOpenIntent::Typeahead(typeahead)),
                );
        }
        if !collection.typeahead.push_for(input.tree, owner, now, text) {
            return false;
        }
        let current = if closed {
            collection.selected_index(input.tree, &control.value_state.accepted)
        } else {
            collection.current_index(input.tree, &control.value_state.accepted, seat)
        };
        if closed
            && !self.request_collection_open(input.tree, input.surface, id, seat, input.source())
        {
            return false;
        }
        if let Some(index) = self
            .collection(id)
            .filter(|collection| !collection.popup() || collection.open.presented)
            .and_then(|collection| collection.typeahead_match(input.tree, current))
        {
            self.suspend_collection_hover(id);
            self.highlight(input.tree, input.surface, id, index, seat, true);
        }
        true
    }

    fn apply_select_open_intent(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        seat: SeatId,
        intent: SelectOpenIntent,
    ) {
        let control = &mut self.controls[id];
        let Behavior::Collection(collection) = &mut control.behavior else {
            return;
        };
        let accepted = &control.value_state.accepted;
        let selected = collection.selected_index(tree, accepted);
        let index = match intent {
            SelectOpenIntent::Typeahead(typeahead) => {
                collection.typeahead = typeahead;
                collection.typeahead_match(tree, selected)
            }
            SelectOpenIntent::Navigate(KeyCode::Arrow(NavDirection::Up)) if selected.is_none() => {
                collection.navigate(tree, None, &KeyCode::End)
            }
            SelectOpenIntent::Navigate(KeyCode::Arrow(_)) => collection.active,
            SelectOpenIntent::Navigate(key) => collection.move_active(tree, accepted, &key, seat),
        };
        if let Some(index) = index {
            self.suspend_collection_hover(id);
            self.highlight(tree, surface, id, index, seat, true);
        }
    }

    fn suspend_collection_hover(&mut self, id: ControlId) {
        if let Some(collection) = self.collection_mut(id) {
            collection.keyboard_hover = Some([0.0; 2]);
        }
    }

    fn resume_collection_hover(&mut self, id: ControlId) {
        if let Some(collection) = self.collection_mut(id) {
            collection.keyboard_hover = None;
        }
    }

    pub(super) fn sync_collection_editor_text(
        &mut self,
        tree: &UiTree,
        id: ControlId,
        node: NodeId,
    ) {
        if let Some(collection) = self
            .collection_mut(id)
            .filter(|collection| collection.parts.input == Some(node))
            && let Some(edit) = tree.text_edit(node)
        {
            collection.inline_input_value = edit.draft().into();
        }
    }

    pub(super) fn schedule_collection_reveal(&mut self, tree: &mut UiTree, id: ControlId) {
        let Some(collection) = self.collection_mut(id) else {
            return;
        };
        if std::mem::take(&mut collection.reveal_after_layout)
            && collection.open.presented
            && let Some(content) = collection.content
            && let Some(node) = collection.active_node(tree)
        {
            tree.reveal_after_layout(content, node);
        }
    }

    fn scroll_command_results(&mut self, tree: &mut UiTree, id: ControlId, delta: f32) -> bool {
        let Some(collection) = self.collection_mut(id) else {
            return false;
        };
        let max_offset = collection
            .results
            .len()
            .saturating_sub(collection.rows.len());
        if max_offset == 0 || delta == 0.0 {
            return false;
        }
        let stride = collection
            .rows
            .first()
            .and_then(|row| tree.bounds(row.node))
            .map_or(24.0, |bounds| bounds.height.max(1.0));
        collection.wheel_remainder += delta;
        let steps = (collection.wheel_remainder / stride).trunc();
        collection.wheel_remainder %= stride;
        let offset = collection
            .result_offset
            .saturating_add_signed(steps as isize)
            .min(max_offset);
        if offset != collection.result_offset {
            collection.result_offset = offset;
            if collection
                .active
                .is_none_or(|index| index < offset || index >= offset + collection.rows.len())
            {
                collection.active = (offset..offset + collection.rows.len())
                    .find(|&index| collection.enabled_live(tree, index));
            }
            self.project(tree, id);
        }
        true
    }

    fn read_collection_editor(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        input: NodeId,
        update: QueryUpdate,
    ) -> bool {
        let Some(text) = text_label(tree, input)
            .or_else(|| tree.text_edit(input).map(|edit| edit.draft().into()))
        else {
            return false;
        };
        let Some(control) = self.controls.get_mut(id) else {
            return false;
        };
        let Behavior::Collection(collection) = &mut control.behavior else {
            return false;
        };
        let changed = collection.inline_input_value != text;
        if collection.exiting {
            if matches!(update, QueryUpdate::Preedit)
                || !changed && !matches!(update, QueryUpdate::Committed)
            {
                return false;
            }
            collection.end_exit(tree, &mut self.owners);
        }
        collection.inline_input_value = text.clone();
        if matches!(update, QueryUpdate::Preedit)
            || collection.querying && collection.filter_query == text
            || !(changed || collection.querying || matches!(update, QueryUpdate::Committed))
        {
            return false;
        }
        collection.apply_query(tree, text);
        true
    }

    fn update_collection_query(
        &mut self,
        input: &mut RoutedInput<'_>,
        id: ControlId,
        target: NodeId,
    ) -> bool {
        let update = if matches!(input.event, InputEvent::TextCommit(_)) {
            QueryUpdate::Committed
        } else {
            QueryUpdate::Edited
        };
        self.apply_collection_editor(
            input.tree,
            input.surface,
            input.event.seat(),
            id,
            target,
            update,
        )
    }

    pub(super) fn semantic_collection_edit(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: SeatId,
        id: ControlId,
        target: NodeId,
    ) -> bool {
        if !self.collection(id).is_some_and(|collection| {
            collection.editable() && collection.parts.input == Some(target)
        }) || tree.marked_range_utf16(target).is_some()
        {
            return false;
        }
        self.apply_collection_editor(tree, surface, seat, id, target, QueryUpdate::Committed);
        true
    }

    fn apply_collection_editor(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: SeatId,
        id: ControlId,
        target: NodeId,
        update: QueryUpdate,
    ) -> bool {
        if !self.read_collection_editor(tree, id, target, update) {
            return false;
        }
        self.request_collection_open(
            tree,
            surface,
            id,
            seat,
            tree.active_input_device_for_seat(seat).source(),
        );
        self.project(tree, id);
        true
    }

    fn highlight(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        index: usize,
        seat: SeatId,
        reveal: bool,
    ) {
        let Some(collection) = self.collection_mut(id) else {
            return;
        };
        if reveal && collection.external && collection.bound_node(tree, index).is_none() {
            if let Some(key) = collection.items.get(index).map(|item| item.key.clone()) {
                self.focus_collection_item_by_key(tree, surface, id, &key, seat);
            }
            return;
        }
        let mut cursor_changed = false;
        if let Some(item) = collection.items.get(index)
            && collection.focus.cursor(seat) != Some(&item.key)
        {
            collection.focus.set_cursor(seat, item.key.clone());
            cursor_changed = true;
        }
        let previous = collection.active;
        collection.focus.cancel(seat);
        collection.active = Some(index);
        collection.explicit_highlight =
            reveal || collection.explicit_highlight && previous == Some(index);
        if collection.registered_palette() && collection.fit_command_window(true) {
            self.project(tree, id);
        } else if (previous != Some(index) || cursor_changed)
            && let (Some(projector), Some(control), Some(collection)) =
                (&self.projector, self.controls.get(id), self.collection(id))
        {
            if previous != Some(index) {
                let owner = collection.editor_owner(control);
                for index in previous.into_iter().chain([index]) {
                    if let Some(&row) = collection.mounted.get(&index)
                        && collection.live_row(tree, row)
                    {
                        collection.project_row(projector, tree, control, owner, row);
                    }
                }
            }
            collection.project_owner(projector, tree, control);
        }
        if reveal
            && let Some(collection) = self.collection(id)
            && let Some(node) = collection.active_node(tree)
        {
            if let Some(content) = collection.content
                && (collection.reveal_after_layout || tree.has_pending_layer_reveal(content))
            {
                tree.reveal_after_layout(content, node);
            } else {
                let _ = tree.scroll_into_view(surface, node);
            }
        }
    }
}

impl Collection {
    fn leave_focus(&mut self, tree: &UiTree, owner: NodeId, seat: SeatId) {
        self.focus.cancel(seat);
        self.focus.remove_cursor(seat);
        if self.focus_seat == Some(seat) {
            self.focus_seat = tree.focused_seats().find_map(|(other, focus)| {
                (other != seat && within(tree, focus, owner)).then_some(other)
            });
            if self.focus_seat.is_none() {
                self.clear_focus();
            }
        }
    }

    fn clear_focus(&mut self) {
        self.active = None;
        self.keyboard_hover = None;
        self.focus.clear();
        self.focus.clear_cursors();
        self.focus_seat = None;
        self.explicit_highlight = false;
        self.typeahead.clear();
    }

    fn end_exit(&mut self, tree: &mut UiTree, owners: &mut FxHashMap<NodeId, PartOwner>) {
        self.exiting = false;
        if self.kind == ControlKind::Autocomplete && self.querying {
            self.filter_query = SmolStr::default();
            self.visible = None;
            self.positions.clear();
        } else {
            self.reset_search();
        }
        self.query_read_pending = self.bound_query.is_some();
        if let Some(items) = self.deferred_items.take() {
            if self.external {
                self.replace_external_items(tree, items, self.parts.trigger, owners);
            } else {
                let previous = self.replace_items(items);
                self.items_replaced(tree, &previous);
            }
        }
    }

    fn close(&mut self, tree: &mut UiTree, owners: &mut FxHashMap<NodeId, PartOwner>) {
        self.clear_select_press(tree);
        if let Some(content) = self.content {
            if self.embedded {
                tree.set_control_hidden(content, true);
            } else {
                let _ = tree.retire_layer(content);
            }
            self.exiting = tree.pseudo_state(content).contains(P::EXITING);
        }
        self.open.set_requested_open(false);
        self.reveal_after_layout = false;
        self.execution_frame = None;
        self.open_request = None;
        self.clear_focus();
        self.pending_cursor = None;
        self.pending_text = None;
        self.embedded_context = None;
        if !self.exiting {
            self.end_exit(tree, owners);
        }
    }

    fn clear_select_press(&mut self, tree: &mut UiTree) {
        if let (Some(press), Some(content)) = (self.select_press.take(), self.content) {
            let (device, pointer) = press.contact;
            let _ = tree.release_pointer_capture_for_device(device, pointer, content);
        }
    }
}

impl BaseRuntime {
    /// Focuses the keyboard owner of a virtual Listbox or an open virtual Select.
    /// For an offscreen item, use [`Collection::pending_focus_index`] to scroll the model
    /// before submitting the next window to [`Self::reconcile_collection_window`].
    pub fn focus_collection_item(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        key: &str,
        seat: SeatId,
    ) -> bool {
        self.focus_collection_item_by_key(tree, surface, id, &RowKey::from(key), seat)
    }

    /// Requests a typed logical key for a seat and publishes its highlight when bound.
    pub fn focus_collection_item_by_key(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        key: &RowKey,
        seat: SeatId,
    ) -> bool {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return false;
        }
        let Some(collection) = self.collection(id).filter(|collection| collection.external) else {
            return false;
        };
        let Some(index) = collection.focus_index(tree, key) else {
            return false;
        };
        if collection.popup()
            && collection.content.and_then(|node| tree.layer_surface(node)) != Some(surface)
        {
            return false;
        }
        let Some(owner) = collection.editor_owner(&self.controls[id]) else {
            return false;
        };
        let collection = self.collection_mut(id).expect("attached collection");
        if !collection
            .focus
            .request(tree, surface, owner, seat, key.clone())
        {
            return false;
        }
        collection.focus_seat.get_or_insert(seat);
        let request = collection.focus.get(seat).expect("requested focus");
        match collection.item_focus_outcome(tree, request) {
            VirtualFocusOutcome::Ready(_) => self.highlight(tree, surface, id, index, seat, true),
            VirtualFocusOutcome::Pending => tree.request_anim_frame(surface),
            VirtualFocusOutcome::Rejected => {
                collection.focus.cancel(seat);
                return false;
            }
        }
        true
    }

    /// Supplies the full ordered model for a virtual Listbox or Select.
    /// The control must declare a `content` part for the pool and leave its options to the caller.
    /// Returns false for duplicate keys, an incompatible control, or a different tree.
    pub fn set_collection_items(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        items: Vec<CollectionItem>,
    ) -> bool {
        self.replace_collection_items(tree, id, items)
    }

    /// Supplies the ordered model for a virtual Listbox or Select with typed keys.
    pub fn set_collection_items_by_key(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        items: Vec<CollectionItem<RowKey>>,
    ) -> bool {
        self.replace_collection_items(tree, id, items)
    }

    fn replace_collection_items<Key: Into<RowKey>>(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        items: Vec<CollectionItem<Key>>,
    ) -> bool {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return false;
        }
        let Some(control) = self.controls.get_mut(id) else {
            return false;
        };
        if !matches!(
            control.spec.kind,
            ControlKind::Listbox | ControlKind::Select
        ) || control.part(CONTENT).is_none()
            || control.part(OPTION).is_some()
        {
            return false;
        }
        let focus_owner = match &control.behavior {
            Behavior::Collection(collection) => collection.editor_owner(control),
            _ => None,
        };
        let Behavior::Collection(collection) = &mut control.behavior else {
            return false;
        };
        let items: Vec<_> = items
            .into_iter()
            .map(|item| {
                let key: RowKey = item.key.into();
                OptionItem {
                    value: key.to_value(),
                    key,
                    label: item.label,
                    disabled: item.disabled,
                }
            })
            .collect();
        let mut unique = FxHashSet::default();
        if !items
            .iter()
            .all(|item| item.key.as_str() != Some("") && unique.insert(&item.key))
        {
            return false;
        }
        if collection.external && collection.items == items {
            collection.deferred_items = None;
            return true;
        }
        if collection.exiting {
            collection.deferred_items = Some(items);
            return true;
        }
        let first_window = !collection.external;
        collection.external = true;
        collection.replace_external_items(tree, items, focus_owner, &mut self.owners);
        if first_window && !collection.popup() {
            collection.active = collection
                .selected_index(tree, &control.value_state.accepted)
                .or_else(|| collection.initial_active(tree));
        }
        self.project(tree, id);
        true
    }

    /// Realizes logical indices in display order using a caller-owned fixed-topology pool.
    /// Each slice supplies the template's fields, in the pool's field order. The pool and
    /// control must share the same tree, store and `content` container across calls.
    /// Reserve capacity for rows with eligible edits or pointer captures outside the window.
    /// Returns false if the model or a requested logical index is missing.
    pub fn reconcile_collection_window<'values>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        pool: &mut VirtualRowPool<SmolStr>,
        rows: impl IntoIterator<Item = (usize, &'values [UiValue])>,
    ) -> Result<bool, VirtualRowPoolError> {
        self.realize_collection_window(tree, store, id, pool, rows, |key| {
            key.as_str().map(SmolStr::new)
        })
    }

    /// Realizes a window using a pool keyed by the same typed keys as the collection.
    pub fn reconcile_collection_window_by_key<'values>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        pool: &mut VirtualRowPool<RowKey>,
        rows: impl IntoIterator<Item = (usize, &'values [UiValue])>,
    ) -> Result<bool, VirtualRowPoolError> {
        self.realize_collection_window(tree, store, id, pool, rows, |key| Some(key.clone()))
    }

    fn realize_collection_window<'values, Key: Clone + Eq + Hash>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        pool: &mut VirtualRowPool<Key>,
        rows: impl IntoIterator<Item = (usize, &'values [UiValue])>,
        pool_key: impl Fn(&RowKey) -> Option<Key>,
    ) -> Result<bool, VirtualRowPoolError> {
        if !self.owns(tree, store) {
            return Err(VirtualRowPoolError::ForeignOwner);
        }
        let Some(collection) = self.collection(id).filter(|collection| collection.external) else {
            return Ok(false);
        };
        let Some(content) = collection.content else {
            return Ok(false);
        };
        if collection.exiting && tree.pseudo_state(content).contains(P::EXITING) {
            return Ok(true);
        }
        if collection.exiting {
            self.sync_collection(tree, id);
        }
        let collection = self.collection(id).expect("attached collection");
        let mut pinned = SmallVec::<[_; 4]>::new();
        let mut window = SmallVec::<[_; 32]>::new();
        for (index, values) in rows {
            let Some(item) = collection.items.get(index) else {
                return Ok(false);
            };
            let Some(key) = pool_key(&item.key) else {
                return Ok(false);
            };
            window.push((key, index, values));
        }
        let editor = tree.focused().filter(|&node| {
            (tree.is_text_editing(node) || tree.marked_range_utf16(node).is_some())
                && tree
                    .focus_surface(SeatId::PRIMARY)
                    .is_some_and(|surface| tree.can_interact_in(surface, node, Interaction::Edit))
        });
        let edits = self.active_edits.iter().filter_map(|&id| {
            let control = self.controls.get(id)?;
            let draft = control.draft.as_ref()?;
            (draft.matches_nodes(tree, control.root)
                && tree.can_interact_for_seat(
                    draft.surface.root,
                    draft.key.seat,
                    draft.target,
                    Interaction::Edit,
                ))
            .then_some(draft.target)
        });
        let captures = tree
            .eligible_pointer_captures()
            .map(|capture| capture.target);
        let targets: SmallVec<[_; 4]> = editor
            .into_iter()
            .chain(edits)
            .chain(captures)
            .filter(|&node| within(tree, node, content))
            .collect();
        if !targets.is_empty() {
            for &row in &collection.rows {
                let Some(item) = collection.items.get(row.index) else {
                    continue;
                };
                let Some(key) = pool_key(&item.key) else {
                    continue;
                };
                if targets.iter().any(|&node| within(tree, node, row.node))
                    && collection.focus_index(tree, &item.key) == Some(row.index)
                    && collection.live_row(tree, row)
                    && pool
                        .row_mount(&key)
                        .is_some_and(|mount| mount.root() == row.node)
                    && !window.iter().any(|(existing, _, _)| existing == &key)
                {
                    let paths = pool
                        .row_field_paths(&key)
                        .ok_or(VirtualRowPoolError::Detached)?;
                    let values: SmallVec<[UiValue; 4]> = paths
                        .iter()
                        .map(|&path| store.get(path).cloned().unwrap_or_default())
                        .collect();
                    pinned.push((key, row.index, values));
                }
            }
        }
        window.extend(
            pinned
                .iter()
                .map(|(key, index, values)| (key.clone(), *index, values.as_slice())),
        );
        pool.reconcile_authoritative(
            tree,
            store,
            content,
            window.iter().map(|(key, _, values)| (key.clone(), *values)),
        )?;
        let focus_owner = self
            .collection(id)
            .and_then(|collection| collection.editor_owner(&self.controls[id]));
        let collection = self.collection_mut(id).expect("attached collection");
        let previous = std::mem::take(&mut collection.rows);
        collection.rows.reserve(window.len());
        for (key, index, _) in window {
            if let Some(mount) = pool.row_mount(&key) {
                let node = mount.root();
                if let Some(owner) = focus_owner {
                    tree.set_logical_focus_item(
                        node,
                        owner,
                        collection.items[index].key.focus_key(),
                        index,
                    );
                }
                collection.rows.push(Row {
                    node,
                    occupant: tree.occupant_id(node),
                    index,
                    ..Default::default()
                });
            }
        }
        let owner = PartOwner {
            control: id,
            part: OPTION,
        };
        let active: SmallVec<[NodeId; 32]> = collection.rows.iter().map(|row| row.node).collect();
        let live: rustc_hash::FxHashSet<_> = active.iter().copied().collect();
        collection.index_rows();
        let mut seats: SmallVec<[_; 2]> = collection
            .focus
            .iter()
            .map(|request| request.seat)
            .collect();
        seats.sort_unstable();
        for row in previous.into_iter().filter(|row| !live.contains(&row.node)) {
            tree.clear_logical_focus_item(row.node);
            self.owners.remove(&row.node);
            tree.set_control_pointer_focus(row.node, None);
            if let Some(projector) = &self.projector {
                projector.clear(tree, row.node);
            }
        }
        self.owners
            .extend(active.into_iter().map(|node| (node, owner)));
        self.project(tree, id);
        for seat in seats {
            let collection = self.collection_mut(id).expect("attached collection");
            let Some(request) = collection.focus.get(seat) else {
                continue;
            };
            let index = match collection.item_focus_outcome(tree, request) {
                VirtualFocusOutcome::Pending => continue,
                VirtualFocusOutcome::Ready(index) => index,
                VirtualFocusOutcome::Rejected => {
                    collection.focus.cancel(seat);
                    continue;
                }
            };
            let request = collection.focus.take(seat).expect("ready focus");
            let surface = request.surface;
            self.highlight(tree, surface, id, index, seat, true);
            if let Some(range) = request.range {
                self.choose_collection_item(
                    tree,
                    store,
                    surface,
                    seat,
                    range.source,
                    id,
                    index,
                    OptionChoice::Extend {
                        fallback_anchor: range.fallback_anchor,
                    },
                );
            }
        }
        self.settle_logical_focus(tree);
        Ok(true)
    }
}
