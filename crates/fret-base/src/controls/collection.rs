use std::{iter::successors, ops::Range, sync::Arc};

use fret_core::{
    ActionId, ChangeSource, CommandAvailability, EditMode, FocusMode, InputEvent, NodeId, NodeKind,
    PseudoState as P, SeatId, TransactionId, UiTree,
    behaviors::{
        Interaction, Layer, LayerKind, Placement, PlacementSize, PlacementTarget, SelectionMode,
        SelectionModel, SelectionOp,
    },
    input::{ControlKeys, KeyCode, Modifiers, NavDirection, PointerButton},
    semantics::{HasPopup, SemanticsFlags as F, SemanticsRole as Role},
};
use fret_data::{
    DataStore, SandboxTags, UiValue, VirtualRowPool, VirtualRowPoolError,
    patch::MountedBlueprint,
    schema::{PropSpec, PropType},
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{BaseRuntime, RoutedInput, presenting_root, within};
use crate::{
    ControlId, ControlKind, ControlPartSpec, ControlPortSpec, ControlProjector, ControlSpec,
    ControlState, DismissAttempt, EditKey, OverlayOpenState, PartCardinality as Count, PartId,
    PartOwner, PortKind, Typeahead,
    controls::Behavior,
    fuzzy::{FuzzyMatch, fuzzy_match},
    projector::{Projection, activatable, activation},
    registry::{CONTENT, INPUT, TRIGGER, project, schema_parts, value_ports},
};

pub(crate) const OPTION: PartId = PartId("option");
pub(crate) const GROUP: PartId = PartId("group");
const OPTION_LABEL: PartId = PartId("option-label");
const VALUE_LABEL: PartId = PartId("value-label");
const RESULTS: PartId = PartId("results");
const SHORTCUT: PartId = PartId("shortcut");
const DISABLED_REASON: PartId = PartId("disabled-reason");

const STATUS: &[&str] = &[
    "data-state",
    "data-disabled",
    "data-invalid",
    "data-value",
    "data-query",
    "data-count",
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
];
const OPEN: P = P::OPEN.union(P::INVALID).union(P::READ_ONLY);
const VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Value);
const TEXT_VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::String);
const OPTION_PART: ControlPartSpec = ControlPartSpec::new(OPTION.0, Count::ZeroOrMore);
const GROUP_PART: ControlPartSpec = ControlPartSpec::new(GROUP.0, Count::ZeroOrMore);
const LABEL_PART: ControlPartSpec = ControlPartSpec::new(OPTION_LABEL.0, Count::ZeroOrMore);
const POPUP_PART: ControlPartSpec = ControlPartSpec::new(CONTENT.0, Count::One);
const EDITOR_PART: ControlPartSpec = ControlPartSpec::new(INPUT.0, Count::One);
const OPTION_PROJECTION: crate::ProjectionSpec =
    project(Some(OPTION), Role::Option, P::SELECTED, ROW_STATUS);
const GROUP_PROJECTION: crate::ProjectionSpec = project(Some(GROUP), Role::Group, P::empty(), &[]);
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
const SELECT_PARTS: [ControlPartSpec; 6] = [
    ControlPartSpec::new(TRIGGER.0, Count::One),
    POPUP_PART,
    OPTION_PART,
    GROUP_PART,
    LABEL_PART,
    ControlPartSpec::new(VALUE_LABEL.0, Count::ZeroOrOne),
];
const EDITOR_PARTS: [ControlPartSpec; 5] =
    [EDITOR_PART, POPUP_PART, OPTION_PART, GROUP_PART, LABEL_PART];
const PALETTE_PARTS: [ControlPartSpec; 8] = [
    ControlPartSpec::new(TRIGGER.0, Count::ZeroOrOne),
    POPUP_PART,
    EDITOR_PART,
    OPTION_PART,
    LABEL_PART,
    ControlPartSpec::new(RESULTS.0, Count::ZeroOrOne),
    ControlPartSpec::new(SHORTCUT.0, Count::ZeroOrMore),
    ControlPartSpec::new(DISABLED_REASON.0, Count::ZeroOrMore),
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
    ports: &value_ports(VALUE),
    schema_parts: &schema_parts(SELECT_PARTS),
    properties: SELECTION_PROPERTIES,
    focus_owner: Some(TRIGGER),
    active_descendant_target: Some(OPTION),
    keyed_parts: &[OPTION],
    visual_outputs: STATUS,
    parked_input_keepalive: false,
    projections: &[
        project(None, Role::Box, OPEN, STATUS),
        project(Some(TRIGGER), Role::ComboBox, OPEN, STATUS),
        project(Some(CONTENT), Role::ListBox, P::empty(), &["data-state"]),
        OPTION_PROJECTION,
        GROUP_PROJECTION,
    ],
};

pub(crate) const COMBOBOX: ControlSpec = ControlSpec {
    tag: "combobox",
    kind: ControlKind::Combobox,
    sandbox_tag: SandboxTags::BOX,
    parts: &EDITOR_PARTS,
    ports: &value_ports(TEXT_VALUE),
    schema_parts: &schema_parts(EDITOR_PARTS),
    properties: &TEXT_VALUE.value_properties(),
    focus_owner: Some(INPUT),
    active_descendant_target: Some(OPTION),
    keyed_parts: &[OPTION],
    visual_outputs: STATUS,
    parked_input_keepalive: true,
    projections: &[
        project(None, Role::Box, OPEN, STATUS),
        project(Some(INPUT), Role::ComboBox, OPEN, STATUS),
        project(Some(CONTENT), Role::ListBox, P::empty(), &[]),
        OPTION_PROJECTION,
        GROUP_PROJECTION,
    ],
};

pub(crate) const AUTOCOMPLETE: ControlSpec = ControlSpec {
    tag: "autocomplete",
    kind: ControlKind::Autocomplete,
    ..COMBOBOX
};

pub(crate) const COMMAND_PALETTE: ControlSpec = ControlSpec {
    tag: "command_palette",
    kind: ControlKind::CommandPalette,
    sandbox_tag: SandboxTags::BOX,
    parts: &PALETTE_PARTS,
    ports: &[],
    schema_parts: &schema_parts(PALETTE_PARTS),
    properties: &[],
    focus_owner: Some(INPUT),
    active_descendant_target: Some(OPTION),
    keyed_parts: &[OPTION],
    visual_outputs: STATUS,
    parked_input_keepalive: false,
    projections: &[
        project(None, Role::Box, OPEN, STATUS),
        project(Some(TRIGGER), Role::Button, OPEN, STATUS),
        project(Some(CONTENT), Role::Dialog, P::empty(), &[]),
        project(Some(INPUT), Role::ComboBox, OPEN, STATUS),
        project(Some(RESULTS), Role::ListBox, P::empty(), &[]),
        OPTION_PROJECTION,
    ],
};

/// An option in a caller-supplied collection, addressed by a unique stable key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionItem {
    pub key: SmolStr,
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
    identity: u64,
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

#[derive(Debug)]
pub(super) struct ItemFocusRequest {
    pub(super) key: SmolStr,
    pub(super) surface: NodeId,
    pub(super) seat: SeatId,
    owner: NodeId,
    owner_identity: u64,
    presenting: NodeId,
}

impl ItemFocusRequest {
    pub(super) fn begin(
        tree: &mut UiTree,
        surface: NodeId,
        owner: NodeId,
        seat: SeatId,
        key: SmolStr,
    ) -> Option<Self> {
        if !tree.window_has_focus(surface)
            || !tree.can_interact_for_seat(surface, seat, owner, Interaction::Activate)
        {
            return None;
        }
        if tree.focused_for_seat(seat) != Some(owner) || tree.focus_surface(seat) != Some(surface) {
            let _ = tree.set_focus_for_seat(surface, seat, owner);
        }
        (tree.focused_for_seat(seat) == Some(owner) && tree.focus_surface(seat) == Some(surface))
            .then(|| Self {
                key,
                surface,
                seat,
                owner,
                owner_identity: tree.semantics_id(owner),
                presenting: presenting_root(tree, owner),
            })
    }

    pub(super) fn is_current(&self, tree: &UiTree, owner: NodeId) -> bool {
        self.owner == owner
            && tree.focused_for_seat(self.seat) == Some(owner)
            && tree.focus_surface(self.seat) == Some(self.surface)
            && self.owner_identity == tree.semantics_id(owner)
            && self.presenting == presenting_root(tree, owner)
            && tree.window_has_focus(self.surface)
            && tree.can_interact_for_seat(self.surface, self.seat, owner, Interaction::Activate)
    }
}

/// Retained interaction and presentation state for a selection or command control.
#[derive(Debug)]
pub struct Collection {
    kind: ControlKind,
    multiple: bool,
    external: bool,
    items: Vec<CollectionItem>,
    indices: FxHashMap<SmolStr, usize>,
    rows: Vec<Row>,
    selected: FxHashSet<SmolStr>,
    selection_stamp: Option<UiValue>,
    anchor: Option<usize>,
    active: Option<usize>,
    focus_request: Option<ItemFocusRequest>,
    visible: Option<Vec<usize>>,
    typeahead: Typeahead,
    open: OverlayOpenState,
    content: Option<NodeId>,
    opening_seat: SeatId,
    querying: bool,
    explicit_highlight: bool,
    inline_input_value: SmolStr,
    filter_query: SmolStr,
    results: Vec<CommandMatch>,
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
            multiple: false,
            external: false,
            items: Vec::new(),
            indices: FxHashMap::default(),
            rows: Vec::new(),
            selected: FxHashSet::default(),
            selection_stamp: None,
            anchor: None,
            active: None,
            focus_request: None,
            visible: None,
            typeahead: Typeahead::default(),
            open: OverlayOpenState::default(),
            content: None,
            opening_seat: SeatId::PRIMARY,
            querying: false,
            explicit_highlight: false,
            inline_input_value: SmolStr::default(),
            filter_query: SmolStr::default(),
            results: Vec::new(),
            result_offset: 0,
            result_slots: FxHashMap::default(),
        }
    }

    pub(crate) fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        self.multiple = matches!(self.kind, ControlKind::Listbox | ControlKind::Select)
            && prop("multiple") == UiValue::Bool(true);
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
            UiValue::Str(key) if !self.multiple => match self.kind {
                ControlKind::CommandPalette => false,
                ControlKind::Combobox => self.indices.contains_key(key.as_ref()),
                _ => true,
            },
            UiValue::List(values) if self.multiple => {
                values.iter().all(|value| value.as_str().is_some())
            }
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
        let request = self.focus_request.as_ref()?;
        if !request.is_current(tree, request.owner)
            || self.popup()
                && self.content.and_then(|node| tree.layer_surface(node)) != Some(request.surface)
        {
            return None;
        }
        self.focus_index(&request.key)
    }

    /// The stable option key at the highlight. Palette entries use [`Self::command_results`].
    pub fn highlighted_key(&self) -> Option<&str> {
        Some(self.items.get(self.active?)?.key.as_str())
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
            tree.layer_surface(content).is_some()
                && !tree.pseudo_state(content).contains(P::EXITING)
        }));
        open
    }

    fn palette(&self) -> bool {
        self.kind == ControlKind::CommandPalette
    }

    fn editable(&self) -> bool {
        matches!(
            self.kind,
            ControlKind::Combobox | ControlKind::Autocomplete | ControlKind::CommandPalette
        )
    }

    fn popup(&self) -> bool {
        self.kind != ControlKind::Listbox
    }

    fn editor_owner(&self, control: &ControlState) -> Option<NodeId> {
        match self.kind {
            ControlKind::Listbox => Some(control.root),
            ControlKind::Select => control.part(TRIGGER),
            _ => control.part(INPUT),
        }
    }

    fn replace_items(&mut self, items: Vec<CollectionItem>) {
        let active = self.active.and_then(|index| self.items.get(index));
        let anchor = self.anchor.and_then(|index| self.items.get(index));
        self.indices.clear();
        self.indices.extend(
            items
                .iter()
                .enumerate()
                .map(|(index, item)| (item.key.clone(), index)),
        );
        self.active = active.and_then(|item| self.indices.get(&item.key).copied());
        self.anchor = anchor.and_then(|item| self.indices.get(&item.key).copied());
        self.items = items;
        self.filter_options();
    }

    fn filter_options(&mut self) {
        self.visible = (!self.filter_query.is_empty()).then(|| {
            self.items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| {
                    fuzzy_match(&item.label, &self.filter_query).map(|_| index)
                })
                .collect()
        });
    }

    fn len(&self) -> usize {
        if self.palette() {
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
        if let Some(visible) = &self.visible {
            visible.binary_search(&index).ok()
        } else {
            (index < self.len()).then_some(index)
        }
    }

    fn row_index(&self, row: Row) -> usize {
        if self.palette() {
            self.result_offset + row.index
        } else {
            row.index
        }
    }

    fn live_row(&self, tree: &UiTree, row: Row) -> bool {
        tree.kind(row.node).is_some()
            && tree.semantics_id(row.node) == row.identity
            && (!self.external || tree.parent(row.node) == self.content)
    }

    fn active_node(&self, tree: &UiTree) -> Option<NodeId> {
        let node = self.bound_node(tree, self.active?)?;
        (!tree.semantic_flags(node).contains(F::HIDDEN)).then_some(node)
    }

    fn bound_node(&self, tree: &UiTree, index: usize) -> Option<NodeId> {
        let row = self
            .rows
            .iter()
            .find(|&&row| self.row_index(row) == index && self.live_row(tree, row))?;
        Some(row.node)
    }

    fn focus_index(&self, key: &str) -> Option<usize> {
        let index = *self.indices.get(key)?;
        (self.enabled(index) && self.position(index).is_some()).then_some(index)
    }

    fn resolve_item_focus(&mut self, tree: &UiTree) -> Option<(NodeId, NodeId)> {
        let index = self.pending_focus_index(tree)?;
        let node = self.bound_node(tree, index)?;
        let request = self.focus_request.take()?;
        self.active = Some(index);
        self.explicit_highlight = true;
        Some((request.surface, node))
    }

    fn enabled(&self, index: usize) -> bool {
        if self.palette() {
            self.results
                .get(index)
                .is_some_and(|result| result.availability == CommandAvailability::Enabled)
        } else {
            self.items.get(index).is_some_and(|item| !item.disabled)
        }
    }

    fn selected_index(&self, value: &UiValue) -> Option<usize> {
        selected_keys(value).find_map(|key| {
            self.indices
                .get(key)
                .copied()
                .filter(|&index| self.enabled(index))
        })
    }

    fn initial_active(&self) -> Option<usize> {
        let mut indices = (0..self.len()).filter_map(|position| self.visible_index(position));
        indices
            .find(|&index| self.enabled(index))
            .or_else(|| self.palette().then(|| self.visible_index(0)).flatten())
    }

    fn move_active(&self, tree: &UiTree, key: &KeyCode) -> Option<usize> {
        let len = self.len();
        let current = self
            .pending_focus_index(tree)
            .or(self.active)
            .and_then(|index| self.position(index));
        let (start, reverse) = match key {
            KeyCode::Home => (0, false),
            KeyCode::End => (len.checked_sub(1)?, true),
            KeyCode::Arrow(NavDirection::Down) => (current.map_or(0, |pos| pos + 1), false),
            KeyCode::Arrow(NavDirection::Up) => (current.unwrap_or(len).checked_sub(1)?, true),
            _ => return None,
        };
        (0..len)
            .map_while(|offset| {
                if reverse {
                    start.checked_sub(offset)
                } else {
                    Some(start + offset)
                }
            })
            .map_while(|position| self.visible_index(position))
            .find(|&index| self.palette() || self.enabled(index))
    }

    fn enabled_live(&self, tree: &UiTree, index: usize) -> bool {
        self.enabled(index)
            && self
                .bound_node(tree, index)
                .is_none_or(|node| !tree.pseudo_state(node).contains(P::DISABLED))
    }

    fn typeahead_match(&self, tree: &UiTree, seat: SeatId) -> Option<usize> {
        let current = self
            .focus_request
            .as_ref()
            .filter(|request| request.seat == seat)
            .and_then(|_| self.pending_focus_index(tree))
            .or(self.active)
            .and_then(|index| self.position(index));
        self.typeahead
            .find(self.len(), current, |position| {
                let index = self.visible_index(position)?;
                let item = self.items.get(index)?;
                self.enabled_live(tree, index)
                    .then_some(item.label.as_str())
            })
            .and_then(|position| self.visible_index(position))
    }

    fn proposed_value(
        &mut self,
        accepted: &UiValue,
        index: usize,
        extend: bool,
    ) -> Option<UiValue> {
        let item = self.items.get(index)?;
        if !self.multiple {
            return Some(UiValue::from(item.key.as_str()));
        }
        let mut model = SelectionModel::new(SelectionMode::Multiple);
        if let Some(anchor) = self.anchor.filter(|_| extend) {
            model.select(self.items[anchor].key.clone(), &[], SelectionOp::Replace);
            let range = self.items[anchor.min(index)..=anchor.max(index)]
                .iter()
                .filter(|item| !item.disabled)
                .map(|item| item.key.clone());
            model.extend_to(item.key.clone(), range);
        } else {
            self.anchor = Some(index);
            for key in selected_keys(accepted) {
                if !model.contains(key) {
                    model.select(key.into(), &[], SelectionOp::Toggle);
                }
            }
            model.select(item.key.clone(), &[], SelectionOp::Toggle);
        }
        let mut keys: Vec<_> = model.iter().collect();
        keys.sort_unstable_by(|left, right| {
            self.indices
                .get(*left)
                .copied()
                .unwrap_or(usize::MAX)
                .cmp(&self.indices.get(*right).copied().unwrap_or(usize::MAX))
                .then_with(|| left.cmp(right))
        });
        Some(UiValue::List(
            keys.into_iter()
                .map(|key| UiValue::from(key.as_str()))
                .collect(),
        ))
    }

    fn reset_search(&mut self) {
        self.focus_request = None;
        self.querying = false;
        self.explicit_highlight = false;
        self.inline_input_value = SmolStr::default();
        self.filter_query = SmolStr::default();
        self.visible = None;
        self.typeahead.clear();
        self.active = None;
        self.result_offset = 0;
        self.results.clear();
    }

    fn reset_closed_search(&mut self, tree: &mut UiTree, input: Option<NodeId>) {
        if self.palette()
            && self
                .content
                .is_some_and(|content| tree.pseudo_state(content).contains(P::EXITING))
            && let Some(input) = input
        {
            set_text(tree, input, self.inline_input_value.as_str());
        }
        self.reset_search();
    }

    fn refresh_commands(&mut self, tree: &UiTree) {
        let previous = self
            .active
            .and_then(|index| self.results.get(index))
            .map(|item| item.action);
        self.results.clear();
        let Some(content) = self.content else {
            return;
        };
        let Some(context) = tree.layer_command_context(content, self.opening_seat) else {
            return;
        };
        self.results
            .extend(tree.commands().iter().filter_map(|command| {
                let matched = fuzzy_match(&command.label, &self.filter_query)?;
                let availability =
                    tree.evaluate_overlay_command(content, command.action, context, None);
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
        self.active = previous
            .and_then(|action| self.results.iter().position(|entry| entry.action == action))
            .or_else(|| self.initial_active());
    }
}

pub(super) fn selected_keys(value: &UiValue) -> impl Iterator<Item = &str> {
    let keys = match value {
        UiValue::List(keys) => keys,
        _ => std::slice::from_ref(value),
    };
    keys.iter().filter_map(UiValue::as_str)
}

impl Collection {
    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        let open = self.open.presented;
        let exiting_palette = self.palette()
            && self
                .content
                .is_some_and(|content| tree.pseudo_state(content).contains(P::EXITING));
        let owner = self.editor_owner(control);
        if !exiting_palette {
            for &row in &self.rows {
                if !self.external || self.live_row(tree, row) {
                    self.project_row(projector, tree, control, owner, row);
                }
            }
        }
        let mut root = Projection {
            pseudo: control.projected_state(),
            state: Some(if open {
                "open"
            } else if self.popup() {
                "closed"
            } else {
                "idle"
            }),
            ..Default::default()
        };
        root.pseudo.set(P::OPEN, open);
        root.pseudo
            .set(P::READ_ONLY, !self.editable() && !control.writable());
        root.attr("data-count", self.len().to_string());
        root.attr("data-query", self.filter_query.clone());
        if let Some(value) = control.accepted.as_str() {
            root.attr("data-value", value);
        }
        let active = (!self.popup() || open)
            .then(|| self.active_node(tree))
            .flatten();
        if !self.popup() {
            activation(tree, control.root, FocusMode::All, self.keys());
            root.semantics.active_descendant = active;
            root.semantics.multiselectable = self.multiple;
            root.semantics.actions = activatable(control.writable() && active.is_some());
        }
        projector.project(tree, control.spec, control.root, None, root);

        if let Some(input) = control.part(INPUT).filter(|_| !exiting_palette) {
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
            tree.set_write_bindings(input, &[]);
            activation(tree, input, FocusMode::All, self.keys());
            if tree.marked_range_utf16(input).is_none() {
                set_text(tree, input, self.inline_input_value.as_str());
            }
            self.project_opener(projector, tree, control, input, INPUT, active);
            if tree.focused() == Some(input) && !tree.is_text_editing(input) {
                tree.set_text_editing(input, true);
            }
        }
        if let Some(trigger) = control.part(TRIGGER) {
            activation(tree, trigger, FocusMode::All, self.keys());
            self.project_opener(projector, tree, control, trigger, TRIGGER, active);
        }
        for part in control
            .parts
            .iter()
            .filter(|part| !exiting_palette && matches!(part.owner.part, GROUP | CONTENT | RESULTS))
        {
            let mut projection = Projection::default();
            projection.semantics.multiselectable = part.owner.part == CONTENT && self.multiple;
            projection.state = Some(if open { "open" } else { "closed" });
            projector.project(
                tree,
                control.spec,
                part.node,
                Some(part.owner.part),
                projection,
            );
        }
        if let Some(label) = control.part(VALUE_LABEL) {
            set_text(tree, label, &self.value_label(&control.accepted));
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
        let open = self.open.presented;
        let mut projection = Projection {
            pseudo: control.projected_state(),
            state: Some(if open { "open" } else { "closed" }),
            ..Default::default()
        };
        projection.pseudo.set(P::OPEN, open);
        projection.pseudo.set(
            P::READ_ONLY,
            part != INPUT && !self.palette() && !control.writable(),
        );
        let results = (self.palette() && part == INPUT)
            .then(|| control.part(RESULTS))
            .flatten();
        projection.semantics.has_popup = Some(if self.palette() && results.is_none() {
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
        if part == TRIGGER && self.popup() {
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
        projection.attr("data-query", self.filter_query.clone());
        projection.attr("data-count", self.len().to_string());
        if let Some(value) = control.accepted.as_str() {
            projection.attr("data-value", value);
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
        let command = self.palette().then(|| self.results.get(index)).flatten();
        let option = (!self.palette()).then(|| self.items.get(index)).flatten();
        let position = self.position(index);
        let visible = position.is_some() && (command.is_some() || option.is_some());
        tree.set_control_hidden(row.node, !visible);
        activation(tree, row.node, FocusMode::None, ControlKeys::empty());
        tree.set_control_pointer_focus(row.node, owner);
        let selected = option.is_some_and(|item| self.selected.contains(&item.key));
        let highlighted = (!self.popup() || self.open.presented) && self.active == Some(index);
        let enabled = self.enabled(index);
        let mut projection = Projection {
            active: highlighted,
            state: Some(if selected { "selected" } else { "idle" }),
            ..Default::default()
        };
        projection.pseudo.set(P::SELECTED, selected);
        projection.semantics.actions =
            activatable(visible && enabled && (self.palette() || control.writable()));
        projection.semantics.position_in_set = position.map(|index| index + 1);
        projection.semantics.size_of_set = visible.then(|| self.len());
        projection.semantics.aria_disabled = !enabled;
        if !enabled {
            projection.attr("data-disabled", "true");
        }
        if let Some(item) = option {
            projection.semantics.label = Some(item.label.clone());
            projection.attr("data-key", item.key.clone());
            projection.attr("data-label", item.label.clone());
        }
        if let Some(result) = command {
            Self::project_command_row(tree, row, result, &mut projection);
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
            return ControlKeys::VERTICAL | ControlKeys::ENTER | ControlKeys::EDITING;
        }
        let mut keys = ControlKeys::VERTICAL | ControlKeys::EDGES | Typeahead::KEYS;
        if self.multiple {
            keys |= ControlKeys::SELECT_ALL;
        }
        keys
    }

    fn value_label(&self, value: &UiValue) -> SmolStr {
        let label = |key: &str| {
            self.indices
                .get(key)
                .map_or_else(|| key.into(), |&index| self.items[index].label.clone())
        };
        if self.multiple {
            selected_keys(value)
                .map(|key| label(key).to_string())
                .collect::<Vec<_>>()
                .join(", ")
                .into()
        } else {
            value.as_str().map_or_else(SmolStr::default, label)
        }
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
        let control = &mut self.controls[id];
        let content = control.part(CONTENT);
        let Behavior::Collection(collection) = &mut control.behavior else {
            return;
        };
        if collection.external {
            return;
        }
        let boundary = content
            .filter(|_| collection.popup())
            .unwrap_or(control.root);
        let mut items = Vec::new();
        let mut rows = Vec::new();
        let mut keys = FxHashSet::default();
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
                identity: tree.semantics_id(node),
                index,
                ..Default::default()
            };
            if !collection.palette() {
                let key = mount
                    .active_prop(store, node, "item-key")
                    .as_ref()
                    .and_then(UiValue::as_str)
                    .map(SmolStr::new)
                    .or_else(|| tree.key(node).map(SmolStr::new));
                let Some(key) = key.filter(|key| keys.insert(key.clone())) else {
                    tree.set_control_hidden(node, true);
                    continue;
                };
                let disabled = successors(Some(node), |&node| tree.parent(node))
                    .take_while(|&node| node != control.root)
                    .any(|node| tree.pseudo_state(node).contains(P::DISABLED));
                let label = tree
                    .authored_semantics(node)
                    .and_then(|semantics| semantics.label.clone())
                    .or_else(|| text_label(tree, node))
                    .unwrap_or_else(|| key.clone());
                items.push(CollectionItem {
                    key,
                    label,
                    disabled,
                });
            }
            rows.push(row);
        }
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
        collection.rows = rows;
        if !collection.palette() && collection.items != items {
            collection.replace_items(items);
        }
    }

    pub(super) fn sync_collection(&mut self, tree: &mut UiTree, id: ControlId) {
        let control = &mut self.controls[id];
        let content = control.part(CONTENT);
        let focus_owner = match &control.behavior {
            Behavior::Collection(collection) => collection.editor_owner(control),
            _ => None,
        };
        let Behavior::Collection(collection) = &mut control.behavior else {
            return;
        };
        if collection.content != content {
            if collection.popup() {
                if let Some(previous) = collection.content {
                    tree.unregister_layer(previous);
                }
                collection.open.retire();
                if let Some(content) = content {
                    let _ = tree.park_layer(content);
                }
            }
            collection.content = content;
            collection.focus_request = None;
        }
        if collection.open.presented
            && !content.is_some_and(|node| {
                tree.layer_surface(node).is_some() && !tree.pseudo_state(node).contains(P::EXITING)
            })
        {
            collection.open.retire();
            collection.reset_closed_search(tree, focus_owner);
        }
        if collection.focus_request.as_ref().is_some_and(|request| {
            Some(request.owner) != focus_owner || collection.pending_focus_index(tree).is_none()
        }) {
            collection.focus_request = None;
        }
        if collection
            .selection_stamp
            .as_ref()
            .is_none_or(|old| !same_selection(old, &control.value_state.accepted))
        {
            collection.selected.clear();
            collection
                .selected
                .extend(selected_keys(&control.value_state.accepted).map(SmolStr::new));
            collection.selection_stamp = Some(control.value_state.accepted.clone());
        }
        if !collection.palette() && !collection.querying {
            collection.inline_input_value = if collection.editable() {
                collection.value_label(&control.value_state.accepted)
            } else {
                SmolStr::default()
            };
        }
        if collection.palette() && collection.open.presented {
            let slots = collection.rows.len();
            if let Some(active) = collection.active {
                if active < collection.result_offset {
                    collection.result_offset = active;
                } else if slots > 0 && active >= collection.result_offset + slots {
                    collection.result_offset = active + 1 - slots;
                }
            }
        } else if !collection.palette()
            && (!collection.popup() || collection.open.presented)
            && collection.active.is_none_or(|index| {
                collection.position(index).is_none() || !collection.enabled(index)
            })
        {
            collection.active = collection
                .selected_index(&control.value_state.accepted)
                .filter(|&index| collection.position(index).is_some())
                .or_else(|| collection.initial_active());
        }
        if collection.palette() {
            collection.sync_command_slots(tree);
        }
    }

    pub(super) fn retire_collection(&mut self, tree: &mut UiTree, id: ControlId) {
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
                tree.rotate_semantic_ids(row.node);
                row.identity = tree.semantics_id(row.node);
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

fn same_selection(previous: &UiValue, next: &UiValue) -> bool {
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
        let index = collection.focus_index(&request.key).or_else(|| {
            let start = request.previous_index.min(collection.items.len());
            (start..collection.items.len())
                .chain((0..start).rev())
                .find(|&index| collection.enabled(index) && collection.position(index).is_some())
        });
        if let Some(key) = index
            .and_then(|index| collection.items.get(index))
            .map(|item| item.key.clone())
        {
            self.focus_collection_item(tree, request.surface, id, &key, request.seat);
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
            return tree.layer_surface(content) == Some(surface);
        }
        if !tree.can_interact_for_seat(surface, seat, control.root, Interaction::Restore) {
            return false;
        }
        let palette = collection.palette();
        let owner = collection.editor_owner(control);
        let anchor = owner.filter(|&node| !within(tree, node, content));
        let input = control.part(INPUT);
        let initial = collection
            .selected_index(&control.accepted)
            .or_else(|| collection.initial_active());
        let layer = if palette {
            let Some(input) = input.filter(|&node| within(tree, node, content)) else {
                return false;
            };
            let Some(context) = tree.capture_command_context(surface, seat, None) else {
                return false;
            };
            if !tree.set_next_layer_command_context(content, Arc::new(context)) {
                return false;
            }
            Layer::new(content, LayerKind::Modal).with(|layer| {
                layer.placement_target = Some(PlacementTarget::ViewportTop(0.0));
                layer.initial_focus = Some(input);
                layer.block_shortcuts = true;
            })
        } else {
            let Some(anchor) = anchor.filter(|&node| {
                tree.can_interact_for_seat(surface, seat, node, Interaction::Restore)
            }) else {
                return false;
            };
            Layer::new(content, LayerKind::Popover).with(|layer| {
                layer.anchor = Some(anchor);
                layer.placement = Some(Placement::default());
                layer.placement_size =
                    PlacementSize::MIN_ANCHOR_WIDTH | PlacementSize::FIT_AVAILABLE_MAIN;
                layer.hide_when_detached = true;
            })
        }
        .with(|layer| {
            layer.dismiss_on_escape = true;
            layer.dismiss_on_backdrop = true;
        });
        let Some(collection) = self.collection_mut(id) else {
            return false;
        };
        collection.open.set_requested_open(true);
        if collection.open.present(tree, surface, layer).is_err() {
            collection.open.set_requested_open(false);
            return false;
        }
        collection.opening_seat = seat;
        collection.active = initial;
        if palette {
            collection.refresh_commands(tree);
        }
        self.project(tree, id);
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
        let input = self
            .state(owner.control)
            .and_then(|control| control.part(INPUT));
        let Some(collection) = self
            .collection_mut(owner.control)
            .filter(|collection| collection.content == Some(attempt.root))
        else {
            return false;
        };
        if !collection.open.resolve_dismissal(tree, attempt, accept) {
            return false;
        }
        if accept && !collection.open.requested_open {
            collection.reset_closed_search(tree, input);
            self.cancel(tree, owner.control, false);
            self.project(tree, owner.control);
        }
        true
    }

    /// Re-evaluates visible commands after a caller changes registry bindings or availability.
    pub fn refresh_command_palette(&mut self, tree: &mut UiTree, id: ControlId) -> bool {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return false;
        }
        let Some(collection) = self
            .collection_mut(id)
            .filter(|collection| collection.palette() && collection.open.presented)
        else {
            return false;
        };
        collection.refresh_commands(tree);
        self.project(tree, id);
        true
    }

    pub(super) fn collection_accepted(&mut self, tree: &mut UiTree, key: EditKey) {
        let Some(collection) = self.collection_mut(key.control) else {
            return;
        };
        if collection.popup() && !collection.multiple {
            collection.close(tree);
        }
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
    ) -> Option<EditKey> {
        let control = self.state(id)?;
        let collection = self.collection(id)?;
        let trigger = control.part(TRIGGER) == Some(target);
        let opener = trigger || control.part(INPUT) == Some(target);
        let dismiss = trigger
            && collection.open.presented
            && (collection.palette()
                || !matches!(source, ChangeSource::Keyboard | ChangeSource::Gamepad));
        if dismiss || opener && !collection.open.presented {
            if dismiss {
                self.cancel(tree, id, false);
                self.collection_mut(id)?.close(tree);
                self.project(tree, id);
            } else if !self.open_collection(tree, surface, id, seat) {
                return None;
            }
            return self.collection_event_key(id, seat);
        }
        if collection.popup() && !collection.open.presented {
            return None;
        }
        let row = collection
            .rows
            .iter()
            .find(|&&row| row.node == target && collection.live_row(tree, row));
        let index = match row {
            Some(&row) => collection.row_index(row),
            None if Some(target) == collection.editor_owner(control)
                && collection.pending_focus_index(tree).is_none() =>
            {
                collection.active?
            }
            None => return None,
        };
        let extend = tree.input_modifiers().shift;
        self.choose_collection_item(tree, store, surface, seat, source, id, index, extend)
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
        extend: bool,
    ) -> Option<EditKey> {
        let control = self.controls.get_mut(id)?;
        let input = control.part(INPUT);
        let trigger = control.part(TRIGGER);
        let Behavior::Collection(collection) = &mut control.behavior else {
            return None;
        };
        if collection.position(index).is_none()
            || collection.popup() && !collection.open.presented
            || !collection.palette() && !collection.enabled_live(tree, index)
            || input.is_some_and(|node| tree.marked_range_utf16(node).is_some())
        {
            return None;
        }
        if collection.pending_focus_index(tree) != Some(index) {
            collection.focus_request = None;
            collection.active = Some(index);
        }
        collection.explicit_highlight = true;
        if collection.palette() {
            let action = collection.results.get(index)?.action;
            let content = collection.content?;
            let context = tree.layer_command_context(content, seat)?.clone();
            if seat == collection.opening_seat
                && tree.execute_overlay_command(content, action, &context, None, source)
            {
                collection.open.set_requested_open(false);
                collection.reset_closed_search(tree, input);
                self.project(tree, id);
                return self.collection_event_key(id, seat);
            }
            collection.refresh_commands(tree);
            self.project(tree, id);
            return None;
        }
        let target = input.or(trigger).unwrap_or(control.root);
        let value = collection.proposed_value(&control.value_state.accepted, index, extend)?;
        self.submit_collection_value(tree, store, surface, id, target, seat, source, value)
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_collection_value(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
        value: UiValue,
    ) -> Option<EditKey> {
        let control = self.state(id)?;
        if !control.writable()
            || control.port.is_secret(store)
            || !tree.can_interact_for_seat(surface, seat, target, Interaction::Edit)
        {
            return None;
        }
        let reason = match source {
            ChangeSource::Keyboard | ChangeSource::Gamepad => fret_core::ChangeReason::StepKey,
            _ => fret_core::ChangeReason::TriggerToggle,
        };
        self.begin_edit(
            tree,
            id,
            crate::EditOrigin {
                target,
                surface,
                seat,
                source,
            },
            reason,
        )?;
        let draft = self.controls[id].draft.as_mut()?;
        draft.reason = reason;
        draft.mode = EditMode::Absolute(value.clone());
        draft.value = value;
        self.submit(tree, store, id)
    }

    pub(super) fn route_collection(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let seat = input.event.seat();
        if let Some((id, _)) = input
            .before
            .and_then(|target| self.target(input.tree, target))
            && let Some(collection) = self.collection_mut(id)
            && collection.focus_request.as_ref().is_some_and(|request| {
                request.seat == seat && collection.pending_focus_index(input.tree).is_none()
            })
        {
            collection.focus_request = None;
        }
        let pointer = matches!(
            input.event,
            InputEvent::PointerDown { .. } | InputEvent::PointerMove { .. }
        );
        let target = if pointer { input.target } else { input.before };
        let Some((id, target)) = target.and_then(|target| self.target(input.tree, target)) else {
            return false;
        };
        let Some(collection) = self.collection(id) else {
            return false;
        };
        if input.tree.kind(target).is_none() {
            return false;
        }
        if let InputEvent::PointerMove { id: pointer, .. } = *input.event {
            if !input.composing
                && input.tree.pointer_hovers(pointer, target)
                && (!collection.popup() || collection.open.presented)
                && let Some(&row) = successors(Some(target), |&node| input.tree.parent(node))
                    .take_while(|node| *node != self.controls[id].root)
                    .find(|&node| {
                        self.part_owner(node)
                            == Some(PartOwner {
                                control: id,
                                part: OPTION,
                            })
                    })
                    .and_then(|node| {
                        collection
                            .rows
                            .iter()
                            .find(|&&row| row.node == node && collection.live_row(input.tree, row))
                    })
            {
                let index = collection.row_index(row);
                if collection.active != Some(index)
                    && collection.position(index).is_some()
                    && (collection.palette() || collection.enabled(index))
                {
                    self.highlight(input.tree, input.surface, id, index, seat, false);
                }
            }
            return false;
        }
        if Some(target) != collection.editor_owner(&self.controls[id]) {
            return false;
        }
        let editable = collection.editable();
        let palette = collection.palette();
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
                self.read_collection_editor(input.tree, id, target, QueryUpdate::Preedit);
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
                self.open_collection(input.tree, input.surface, id, seat);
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
            return self.route_collection_typeahead(input, id, text);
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
            && !repeat
            && matches!(key, KeyCode::Enter | KeyCode::NumpadEnter)
        {
            if !open && !palette && self.controls[id].spec.kind == ControlKind::Combobox {
                return self.open_collection(input.tree, input.surface, id, seat);
            }
            let Some(collection) = self.collection(id) else {
                return false;
            };
            if collection.kind == ControlKind::Autocomplete && !collection.explicit_highlight {
                let value = UiValue::from(collection.inline_input_value.as_str());
                self.submit_collection_value(
                    input.tree,
                    input.store,
                    input.surface,
                    id,
                    target,
                    seat,
                    source,
                    value,
                );
            } else if let Some(index) = collection.active {
                self.choose_collection_item(
                    input.tree,
                    input.store,
                    input.surface,
                    seat,
                    source,
                    id,
                    index,
                    false,
                );
            }
            return true;
        }
        if input.tree.input_control_key() != Some(target) {
            return false;
        }
        let popup = self.collection(id).is_some_and(Collection::popup);
        match key {
            KeyCode::Arrow(NavDirection::Down | NavDirection::Up)
            | KeyCode::Home
            | KeyCode::End => {
                let was_closed = popup && !open;
                if was_closed && !self.open_collection(input.tree, input.surface, id, seat) {
                    return false;
                }
                let Some(collection) = self.collection(id) else {
                    return false;
                };
                let next = if was_closed && matches!(key, KeyCode::Arrow(_)) {
                    if matches!(key, KeyCode::Arrow(NavDirection::Up))
                        && collection
                            .selected_index(self.controls[id].accepted_value())
                            .is_none()
                    {
                        collection.move_active(input.tree, &KeyCode::End)
                    } else {
                        collection.active
                    }
                } else {
                    collection.move_active(input.tree, key)
                };
                if let Some(index) = next {
                    self.highlight(input.tree, input.surface, id, index, seat, true);
                    if modifiers.shift && collection_is_multiple(self, id) {
                        self.choose_collection_item(
                            input.tree,
                            input.store,
                            input.surface,
                            seat,
                            source,
                            id,
                            index,
                            true,
                        );
                    }
                }
            }
            KeyCode::Character(_) if modifiers.shortcut() && collection_is_multiple(self, id) => {
                let Some(collection) = self.collection(id) else {
                    return false;
                };
                let value = UiValue::List(
                    collection
                        .items
                        .iter()
                        .filter(|item| !item.disabled)
                        .map(|item| UiValue::from(item.key.as_str()))
                        .collect(),
                );
                self.submit_collection_value(
                    input.tree,
                    input.store,
                    input.surface,
                    id,
                    target,
                    seat,
                    source,
                    value,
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
        text: &str,
    ) -> bool {
        let seat = input.event.seat();
        let now = Typeahead::input_time(input.tree);
        let Some(collection) = self.collection_mut(id) else {
            return false;
        };
        if !collection.typeahead.push(now, text) {
            return false;
        }
        if collection.popup()
            && !collection.open.presented
            && !self.open_collection(input.tree, input.surface, id, seat)
        {
            return false;
        }
        if let Some(index) = self
            .collection(id)
            .and_then(|collection| collection.typeahead_match(input.tree, seat))
        {
            self.highlight(input.tree, input.surface, id, index, seat, true);
        }
        true
    }

    fn read_collection_editor(
        &mut self,
        tree: &UiTree,
        id: ControlId,
        input: NodeId,
        update: QueryUpdate,
    ) -> bool {
        let Some(text) = text_label(tree, input)
            .or_else(|| tree.text_edit(input).map(|edit| edit.draft().into()))
        else {
            return false;
        };
        let Some(collection) = self.collection_mut(id) else {
            return false;
        };
        let changed = collection.inline_input_value != text;
        collection.inline_input_value = text.clone();
        if matches!(update, QueryUpdate::Preedit)
            || collection.querying && collection.filter_query == text
            || !(changed || collection.querying || matches!(update, QueryUpdate::Committed))
        {
            return false;
        }
        collection.querying = true;
        collection.explicit_highlight = false;
        collection.filter_query = text;
        collection.active = None;
        if collection.palette() {
            collection.refresh_commands(tree);
        } else {
            collection.filter_options();
        }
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
        if !self.read_collection_editor(input.tree, id, target, update) {
            return false;
        }
        self.open_collection(input.tree, input.surface, id, input.event.seat());
        self.project(input.tree, id);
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
        if reveal && collection.external {
            if let Some(key) = collection.items.get(index).map(|item| item.key.clone()) {
                self.focus_collection_item(tree, surface, id, &key, seat);
            }
            return;
        }
        collection.focus_request = None;
        collection.active = Some(index);
        collection.explicit_highlight |= reveal;
        self.project(tree, id);
        if reveal
            && let Some(node) = self
                .collection(id)
                .and_then(|collection| collection.active_node(tree))
        {
            let _ = tree.scroll_into_view(surface, node);
        }
    }
}

impl Collection {
    fn close(&mut self, tree: &mut UiTree) {
        if let Some(content) = self.content {
            let _ = tree.retire_layer(content);
        }
        self.open.set_requested_open(false);
        self.open.retire();
        self.reset_search();
    }
}

fn collection_is_multiple(runtime: &BaseRuntime, id: ControlId) -> bool {
    runtime
        .collection(id)
        .is_some_and(|collection| collection.multiple)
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
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return false;
        }
        let Some(collection) = self.collection(id).filter(|collection| collection.external) else {
            return false;
        };
        if collection.focus_index(key).is_none()
            || collection.popup()
                && collection.content.and_then(|node| tree.layer_surface(node)) != Some(surface)
        {
            return false;
        }
        let Some(owner) = collection.editor_owner(&self.controls[id]) else {
            return false;
        };
        let Some(request) = ItemFocusRequest::begin(tree, surface, owner, seat, key.into()) else {
            return false;
        };
        let Some(collection) = self.collection_mut(id) else {
            return false;
        };
        collection.focus_request = Some(request);
        if let Some((surface, node)) = collection.resolve_item_focus(tree) {
            self.project(tree, id);
            let _ = tree.scroll_into_view(surface, node);
        } else {
            tree.request_anim_frame(surface);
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
        let Behavior::Collection(collection) = &mut control.behavior else {
            return false;
        };
        let mut unique = FxHashSet::default();
        if !items.iter().all(|item| unique.insert(&item.key)) {
            return false;
        }
        if collection.external && collection.items == items {
            return true;
        }
        let previous: SmallVec<[_; 32]> = collection
            .rows
            .drain(..)
            .map(|row| {
                (
                    row,
                    collection.items.get(row.index).map(|item| item.key.clone()),
                )
            })
            .collect();
        collection.external = true;
        collection.replace_items(items);
        let mut reset = SmallVec::<[NodeId; 4]>::new();
        let mut retired = SmallVec::<[NodeId; 32]>::new();
        for (mut row, key) in previous {
            if !collection.live_row(tree, row) {
                self.owners.remove(&row.node);
                continue;
            }
            let index = key
                .and_then(|key| collection.indices.get(&key).copied())
                .filter(|&index| collection.position(index).is_some());
            match index {
                Some(index) => {
                    row.index = index;
                    collection.rows.push(row);
                    if !collection.enabled(index) {
                        reset.push(row.node);
                    }
                }
                None => {
                    reset.push(row.node);
                    retired.push(row.node);
                }
            }
        }
        tree.reset_interactive_subtrees(reset);
        for node in retired {
            self.owners.remove(&node);
            tree.set_control_pointer_focus(node, None);
            tree.set_control_hidden(node, true);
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
        if !self.owns(tree, store) {
            return Err(VirtualRowPoolError::ForeignOwner);
        }
        let Some(collection) = self.collection(id).filter(|collection| collection.external) else {
            return Ok(false);
        };
        let Some(content) = collection.content else {
            return Ok(false);
        };
        let mut pinned = SmallVec::<[_; 4]>::new();
        let mut window = SmallVec::<[_; 32]>::new();
        for (index, values) in rows {
            let Some(item) = collection.items.get(index) else {
                return Ok(false);
            };
            window.push((item.key.clone(), index, values));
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
                if targets.iter().any(|&node| within(tree, node, row.node))
                    && collection.focus_index(&item.key) == Some(row.index)
                    && collection.live_row(tree, row)
                    && pool
                        .row_mount(&item.key)
                        .is_some_and(|mount| mount.root() == row.node)
                    && !window.iter().any(|(key, _, _)| *key == item.key)
                {
                    let paths = pool
                        .row_field_paths(&item.key)
                        .ok_or(VirtualRowPoolError::Detached)?;
                    let values: SmallVec<[UiValue; 4]> = paths
                        .iter()
                        .map(|&path| store.get(path).cloned().unwrap_or_default())
                        .collect();
                    pinned.push((item.key.clone(), row.index, values));
                }
            }
        }
        window.extend(
            pinned
                .iter()
                .map(|(key, index, values)| (key.clone(), *index, values.as_slice())),
        );
        pool.reconcile(
            tree,
            store,
            content,
            window.iter().map(|(key, _, values)| (key.clone(), *values)),
        )?;
        let focus_owner = self
            .collection(id)
            .and_then(|collection| collection.editor_owner(&self.controls[id]));
        let collection = self.collection_mut(id).expect("attached collection");
        let mut previous = std::mem::take(&mut collection.rows);
        collection.rows.reserve(window.len());
        for (key, index, _) in window {
            if let Some(mount) = pool.row_mount(&key) {
                let node = mount.root();
                if let Some(owner) = focus_owner {
                    tree.set_logical_focus_item(node, owner, key, index);
                }
                collection.rows.push(Row {
                    node,
                    identity: tree.semantics_id(node),
                    index,
                    ..Default::default()
                });
                previous.retain(|row| row.node != node);
            }
        }
        let owner = PartOwner {
            control: id,
            part: OPTION,
        };
        let active: SmallVec<[NodeId; 32]> = collection.rows.iter().map(|row| row.node).collect();
        collection.resolve_item_focus(tree);
        for row in previous {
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
        self.settle_logical_focus(tree);
        Ok(true)
    }
}
