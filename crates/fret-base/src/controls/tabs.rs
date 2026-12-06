use std::time::Duration;

use fret_core::{
    ChangeReason, CollectionTopology, EditPhase, FocusMode, ItemEligibility, NodeId, OccupantId,
    PointerFilter, PointerId, PseudoState, SelectionCore, SelectionDelta, UiTree,
    behaviors::{FocusScope, KeepLifecycle, LogicalFocusRow, SelectionMode},
    input::ControlKeys,
    layout::{Display, Length, Position},
    semantics::{Orientation, SemanticsFlags, SemanticsRole as Role},
};
use fret_data::{
    DataStore, PathId, SandboxTags, UiValue, WriterAuthority,
    expr::VectorChannel,
    patch::MountedBlueprint,
    schema::{PropSpec, PropType},
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    ControlKind, ControlPartSpec, ControlPortSpec, ControlProjector, ControlReadView, ControlSpec,
    ControlState, EditKey, EditOrigin, EditProposal, EffectOp, PartBinding,
    PartCardinality as Count, PortKind, RowKey, StepOutput, ValuePort,
    projector::{Projection, activatable, activation},
    registry::{
        CLOSE, INDICATOR, PANEL, STRIP, TAB, action_port, project, schema_parts, value_ports,
    },
};

const VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Value);
pub(crate) const DIRTY_INDICATOR: crate::PartId = crate::PartId("dirty-indicator");
const PARTS: [ControlPartSpec; 6] = [
    ControlPartSpec::new(STRIP.0, Count::ZeroOrOne),
    ControlPartSpec::new(TAB.0, Count::OneOrMore),
    ControlPartSpec::new(PANEL.0, Count::ZeroOrMore),
    ControlPartSpec::new(CLOSE.0, Count::ZeroOrMore),
    ControlPartSpec::new(DIRTY_INDICATOR.0, Count::ZeroOrMore),
    ControlPartSpec::new(INDICATOR.0, Count::ZeroOrOne),
];
const ORIENTED: &[&str] = &["data-orientation", "data-invalid", "data-disabled"];
const SELECTION: &[&str] = &[
    "data-state",
    "data-active",
    "data-invalid",
    "data-disabled",
    "data-orientation",
    "data-activation",
];
const CLOSE_STATE: &[&str] = &[
    "data-state",
    "data-invalid",
    "data-disabled",
    "data-closable",
    "data-dirty",
];
const PRESENTATION: [crate::ProjectionSpec; 7] = [
    project(None, Role::Tabs, PseudoState::INVALID, ORIENTED),
    project(Some(STRIP), Role::Tabs, PseudoState::INVALID, ORIENTED),
    project(
        Some(TAB),
        Role::Tab,
        PseudoState::SELECTED.union(PseudoState::INVALID),
        SELECTION,
    ),
    project(Some(PANEL), Role::TabPanel, PseudoState::INVALID, SELECTION),
    project(
        Some(DIRTY_INDICATOR),
        Role::Box,
        PseudoState::empty(),
        CLOSE_STATE,
    ),
    project(Some(CLOSE), Role::Button, PseudoState::empty(), CLOSE_STATE),
    project(Some(INDICATOR), Role::Box, PseudoState::empty(), ORIENTED),
];
const STRIP_SPEC: ControlSpec = ControlSpec {
    projections: &[
        project(None, Role::Group, PseudoState::INVALID, ORIENTED),
        PRESENTATION[1],
        PRESENTATION[2],
        PRESENTATION[3],
        PRESENTATION[4],
        PRESENTATION[5],
    ],
    ..SPEC
};

pub(crate) const SPEC: ControlSpec = ControlSpec {
    tag: "tabs",
    kind: ControlKind::Tabs,
    sandbox_tag: SandboxTags::BOX,
    parts: &PARTS,
    ports: &[
        value_ports(VALUE)[0],
        value_ports(VALUE)[1],
        action_port("close"),
    ],
    schema_parts: &schema_parts(PARTS),
    properties: &[
        VALUE.value_properties()[0],
        VALUE.value_properties()[1],
        PropSpec::new("orientation", PropType::Enum(&["horizontal", "vertical"])),
        PropSpec::new("activation", PropType::Enum(&["automatic", "manual"])),
        PropSpec::new(
            "selection-fallback",
            PropType::Enum(&["adjacent", "recent"]),
        ),
        PropSpec::new("dirty", PropType::Bool),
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
    projections: &PRESENTATION,
    focus_owner: Some(TAB),
    active_descendant_target: None,
    keyed_parts: &[TAB, PANEL, CLOSE, DIRTY_INDICATOR],
    visual_outputs: ORIENTED,
    parked_input_keepalive: true,
};

#[derive(Debug)]
pub(crate) struct Tabs {
    pub tabs: SmallVec<[Tab; 4]>,
    pub previous_order: SmallVec<[Tab; 4]>,
    pub recent_fallback: bool,
    pub fallback_request: Option<FallbackRequest>,
    pub queued_activations: SmallVec<[QueuedActivation; 2]>,
    pub keys: FxHashMap<NodeId, RowKey>,
    pub press_keys: FxHashMap<PointerId, (NodeId, NodeId, RowKey)>,
    duplicate_parts: SmallVec<[PartBinding; 2]>,
    pub orientation: Orientation,
    pub automatic: bool,
    pub roving: Option<NodeId>,
    pub group_disabled: bool,
    selection: SelectionCore<RowKey>,
    selection_delta: SelectionDelta<RowKey>,
    pub path_writer: Option<TabPathWriter>,
    pub recent: SmallVec<[RowKey; 4]>,
    pub lifecycle: KeepLifecycle,
    pub indicator: Indicator,
}

#[derive(Debug)]
pub(crate) struct FallbackRequest {
    pub stale: RowKey,
    pub order: SmallVec<[RowKey; 4]>,
    pub requested: Option<(UiValue, EditKey, OccupantId)>,
}

#[derive(Debug)]
pub(crate) struct QueuedActivation {
    pub after: EditKey,
    pub origin: EditOrigin,
    pub key: RowKey,
    pub header: OccupantId,
    pub surface: OccupantId,
    pub focus_revision: u64,
    pub seat_generation: u64,
}

/// A two-way route captured during mount reconciliation for storeless projection requests.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TabPathWriter {
    path: PathId,
    authority: WriterAuthority,
    pub vector: Option<(PathId, VectorChannel)>,
}

impl TabPathWriter {
    pub fn authority(self, port: &ValuePort) -> WriterAuthority {
        if !matches!(port, ValuePort::TwoWay { write, .. } if write.path == self.path) {
            return WriterAuthority::ReadOnly;
        }
        self.authority
    }
}

impl Default for Tabs {
    fn default() -> Self {
        Self {
            tabs: SmallVec::new(),
            previous_order: SmallVec::new(),
            recent_fallback: false,
            fallback_request: None,
            queued_activations: SmallVec::new(),
            keys: FxHashMap::default(),
            press_keys: FxHashMap::default(),
            duplicate_parts: SmallVec::new(),
            orientation: Orientation::Horizontal,
            automatic: true,
            roving: None,
            group_disabled: false,
            selection: SelectionCore::new(SelectionMode::Single),
            selection_delta: SelectionDelta::default(),
            path_writer: None,
            recent: SmallVec::new(),
            lifecycle: KeepLifecycle::Keep,
            indicator: Indicator::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tab {
    pub key: SmolStr,
    pub row_key: RowKey,
    pub header: NodeId,
    pub panel: Option<NodeId>,
    pub close: Option<NodeId>,
    pub closable: bool,
    pub dirty: bool,
    disabled: bool,
}

impl Tab {
    pub fn owns_focus(&self, tree: &UiTree, node: NodeId) -> bool {
        std::iter::successors(Some(node), |&node| tree.parent(node))
            .any(|node| node == self.header || Some(node) == self.close || Some(node) == self.panel)
    }
}

pub(crate) enum Event {
    Activate(NodeId),
    Navigate(NodeId),
}

pub(crate) fn step(
    state: &Tabs,
    event: Event,
    view: ControlReadView<'_>,
) -> StepOutput<Option<NodeId>> {
    let (header, navigate) = match event {
        Event::Activate(header) => (header, false),
        Event::Navigate(header) => (header, true),
    };
    for tab in &state.tabs {
        if tab.header != header {
            continue;
        }
        let mut result = StepOutput::default();
        if navigate {
            result.effects.push(EffectOp::Focus(header));
            result.changes = Some(header);
        }
        if view.writable && !navigate {
            result.proposal = Some(EditProposal::absolute(
                tab.row_key.to_value(),
                EditPhase::Commit,
                ChangeReason::TriggerToggle,
            ));
        }
        return result;
    }
    StepOutput::default()
}

impl Tabs {
    pub fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        self.orientation = if prop("orientation").as_str() == Some("vertical") {
            Orientation::Vertical
        } else {
            Orientation::Horizontal
        };
        self.automatic = prop("activation").as_str() != Some("manual");
        self.recent_fallback = prop("selection-fallback").as_str() == Some("recent");
        self.lifecycle = match prop("keep-lifecycle").as_str() {
            Some("release") => KeepLifecycle::Release,
            Some("destroy") => KeepLifecycle::Destroy,
            _ => KeepLifecycle::Keep,
        };
        self.indicator.transformed = prop("indicator-space").as_str() == Some("transformed");
        self.indicator.duration = crate::runtime::duration_prop(&prop("indicator-duration"), 160);
    }

    pub fn sync_parts(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        mount: &MountedBlueprint,
        store: &DataStore,
        parts: &[PartBinding],
    ) {
        self.path_writer = mount.write_binding(root, VALUE.name).map(|write| {
            let path = write.path;
            let vector = store.vector_projection(path);
            TabPathWriter {
                path,
                authority: store.writer_authority(path),
                vector,
            }
        });
        let keys = &self.keys;
        std::mem::swap(&mut self.tabs, &mut self.previous_order);
        self.tabs.clear();
        self.duplicate_parts.clear();
        let mut seen = FxHashSet::default();
        for part in parts {
            if matches!(part.owner.part, TAB | PANEL | CLOSE)
                && let Some(key) = keys.get(&part.node)
                && !seen.insert((part.owner.part, key))
            {
                self.duplicate_parts.push(*part);
            }
        }
        let unique = |part: &PartBinding| !self.duplicate_parts.contains(part);
        let panels: FxHashMap<_, _> = parts
            .iter()
            .filter(|part| part.owner.part == PANEL && unique(part))
            .filter_map(|part| Some((keys.get(&part.node)?, part.node)))
            .collect();
        self.tabs.extend(
            parts
                .iter()
                .filter(|part| part.owner.part == TAB && unique(part))
                .filter_map(|part| {
                    let key = keys.get(&part.node)?;
                    let close = parts
                        .iter()
                        .find(|close| {
                            close.owner.part == CLOSE
                                && unique(close)
                                && (std::iter::successors(tree.parent(close.node), |&node| {
                                    tree.parent(node)
                                })
                                .take_while(|&node| node != root)
                                .any(|node| node == part.node)
                                    || keys.get(&close.node) == Some(key))
                        })
                        .map(|close| close.node);
                    let closable = match mount.active_prop(store, part.node, "closable") {
                        Some(UiValue::Bool(value)) => value,
                        _ => {
                            close.is_some()
                                || mount
                                    .event_route(tree, root, &fret_core::EventKind::named("close"))
                                    .is_some()
                        }
                    };
                    Some(Tab {
                        key: key.focus_key(),
                        row_key: key.clone(),
                        header: part.node,
                        panel: panels.get(key).copied(),
                        close,
                        closable,
                        dirty: mount.active_prop(store, part.node, "dirty")
                            == Some(UiValue::Bool(true)),
                        disabled: mount.active_prop(store, part.node, "disabled")
                            == Some(UiValue::Bool(true))
                            || tree.authored_semantics(part.node).is_some_and(|semantics| {
                                semantics.flags.contains(SemanticsFlags::DISABLED)
                            }),
                    })
                }),
        );
        self.tabs
            .sort_by_cached_key(|tab| crate::runtime::authored_order(tree, root, tab.header));
        self.press_keys.retain(|_, (_, header, key)| {
            self.tabs
                .iter()
                .any(|tab| tab.header == *header && tab.row_key == *key && tab.closable)
        });
    }

    fn control_keys(&self) -> ControlKeys {
        ControlKeys::EDGES
            | ControlKeys::DELETE
            | match self.orientation {
                Orientation::Horizontal => ControlKeys::HORIZONTAL,
                Orientation::Vertical => ControlKeys::VERTICAL,
            }
    }

    pub fn prepare_headers(&self, tree: &mut UiTree) {
        for tab in &self.tabs {
            tree.set_control_hidden(tab.header, false);
            activation(tree, tab.header, FocusMode::All, self.control_keys());
        }
    }

    pub fn active_panel(&self) -> Option<NodeId> {
        self.selected_tab()?.panel
    }

    pub fn selected_key(&self) -> Option<&RowKey> {
        self.selection.iter().next()
    }

    pub fn selected_tab(&self) -> Option<&Tab> {
        let selected = self.selected_key()?;
        self.tabs.iter().find(|tab| &tab.row_key == selected)
    }

    pub fn set_selected(&mut self, tree: &UiTree, selected: Option<&RowKey>) {
        if self.selected_key() == selected {
            return;
        }
        if let Some(key) = selected {
            self.selection.add(
                key,
                &TabTopology::new(tree, &self.tabs, self.group_disabled),
                &mut self.selection_delta,
            );
        } else {
            self.selection.clear(&mut self.selection_delta);
        }
    }

    pub fn adjacent<'a>(&self, key: &RowKey, topology: &TabTopology<'a>) -> Option<&'a Tab> {
        nearby_tabs(&self.previous_order, key).find_map(|tab| topology.selectable(&tab.row_key))
    }

    pub fn fallback_selection<T>(
        &self,
        accepted: Option<&RowKey>,
        removed: Option<&RowKey>,
        previous_order: &[Tab],
        recent: bool,
        available: impl Fn(&RowKey) -> Option<T>,
    ) -> Option<T> {
        let adjacent =
            |key: &RowKey| nearby_tabs(previous_order, key).find_map(|tab| available(&tab.row_key));
        if recent && let Some(next) = self.recent.iter().find_map(&available) {
            return Some(next);
        }
        if let Some(stale) = removed {
            let next = match &self.fallback_request {
                Some(request) if request.stale == *stale => {
                    request.order.iter().find_map(&available)
                }
                _ => adjacent(stale),
            };
            if next.is_some() {
                return next;
            }
        }
        self.selected_key()
            .filter(|key| Some(*key) == accepted)
            .and_then(adjacent)
            .or_else(|| self.selected_key().and_then(available))
    }

    fn restore_focus(&self, tree: &mut UiTree, root: NodeId) {
        for request in tree.take_logical_focus_restores(|owner| owner == root) {
            if !request.is_current(tree) {
                continue;
            }
            let topology = TabTopology::new(tree, &self.tabs, false);
            let key = RowKey::from_focus_key(&request.key);
            let target = key
                .as_ref()
                .and_then(|key| topology.selectable(key))
                .map(|tab| {
                    tab.close
                        .filter(|&close| {
                            request.previous_parent.as_deref() == Some(CLOSE.0)
                                && tab.closable
                                && tree.is_available(close)
                        })
                        .unwrap_or(tab.header)
                })
                .or_else(|| {
                    key.as_ref()
                        .and_then(|key| self.adjacent(key, &topology))
                        .map(|tab| tab.header)
                })
                .or_else(|| self.selected_tab().map(|tab| tab.header));
            if let Some(target) = target {
                let _ = tree.set_focus_for_seat(request.surface, request.seat, target);
            } else {
                tree.clear_focus_for_seat(request.seat);
            }
        }
    }

    pub fn project(&self, projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
        let strip = control.part(STRIP);
        tree.set_control_focus_mode(control.root, Some(FocusMode::Click));
        let spec = if strip.is_some() {
            &STRIP_SPEC
        } else {
            control.spec
        };
        let direction = if self.orientation == Orientation::Vertical {
            "vertical"
        } else {
            "horizontal"
        };
        for (node, part) in
            std::iter::once((control.root, None)).chain(strip.map(|node| (node, Some(STRIP))))
        {
            let mut projection = Projection {
                pseudo: control.projected_state()
                    | if self.duplicate_parts.is_empty() {
                        PseudoState::empty()
                    } else {
                        PseudoState::INVALID
                    },
                ..Default::default()
            };
            if part.is_some() || strip.is_none() {
                projection.semantics.orientation = Some(self.orientation);
            }
            projection.attr("data-orientation", direction);
            projector.project(tree, spec, node, part, projection);
        }

        let accepted = self.selected_key();
        let value = control.controlled_value();
        let displayed = RowKey::from_value(value.draft.unwrap_or(value.accepted));
        let selected = self.selected_tab();
        if let Some(scope) = strip {
            // Core records focus within a roving scope from its member list. Keep the
            // sequential entry anchored to the selection while arrows visit every header.
            tree.set_focus_scope(
                scope,
                Some(FocusScope {
                    roving: true,
                    tab_order: selected.iter().map(|tab| tab.header).collect(),
                    last_focused: selected.map(|tab| tab.header),
                    ..Default::default()
                }),
            );
        }
        for part in &self.duplicate_parts {
            projector.clear(tree, part.node);
            tree.set_control_hidden(part.node, true);
        }
        for (index, tab) in self.tabs.iter().enumerate() {
            let active = Some(&tab.row_key) == accepted;
            let preview = Some(&tab.row_key) == displayed.as_ref();
            let mut projection = Projection {
                pseudo: control.projected_state(),
                active,
                state: Some(if active {
                    "selected"
                } else if preview {
                    "pending"
                } else {
                    "idle"
                }),
                ..Default::default()
            };
            projection.pseudo.set(PseudoState::SELECTED, active);
            projection.attr("data-orientation", direction);
            projection.attr(
                "data-activation",
                if self.automatic {
                    "automatic"
                } else {
                    "manual"
                },
            );
            projection.semantics.controls.extend(tab.panel);
            projection.semantics.actions = activatable(control.port.writable());
            for (node, part) in std::iter::once((tab.header, TAB))
                .chain(tab.close.map(|node| (node, CLOSE)))
                .chain(tab.panel.map(|node| (node, PANEL)))
            {
                tree.set_logical_focus_row(
                    node,
                    control.root,
                    LogicalFocusRow {
                        key: tab.key.clone(),
                        index,
                        parent: Some(part.0.into()),
                    },
                );
            }
            if let Some(close) = tab.close {
                activation(tree, close, FocusMode::Accessibility, ControlKeys::DELETE);
                let mut projection = Projection::default();
                projection.attr("data-closable", if tab.closable { "true" } else { "false" });
                projection.attr("data-dirty", if tab.dirty { "true" } else { "false" });
                projection.semantics.actions =
                    activatable(tab.closable && selection_eligible(tree, tab.header));
                projector.project(tree, control.spec, close, Some(CLOSE), projection);
                tree.set_control_hidden(close, !tab.closable);
            }
            projector.project(tree, control.spec, tab.header, Some(TAB), projection);
        }
        for part in control
            .parts
            .iter()
            .filter(|part| part.owner.part == DIRTY_INDICATOR)
        {
            let tab = self
                .keys
                .get(&part.node)
                .and_then(|key| self.tabs.iter().find(|tab| &tab.row_key == key));
            let mut projection = Projection::default();
            projection.attr(
                "data-dirty",
                if tab.is_some_and(|tab| tab.dirty) {
                    "true"
                } else {
                    "false"
                },
            );
            projection.attr(
                "data-closable",
                if tab.is_some_and(|tab| tab.closable) {
                    "true"
                } else {
                    "false"
                },
            );
            projector.project(
                tree,
                control.spec,
                part.node,
                Some(DIRTY_INDICATOR),
                projection,
            );
        }
        let panel = selected.and_then(|tab| tab.panel);
        for part in control.parts.iter().filter(|part| part.owner.part == PANEL) {
            let active = Some(part.node) == panel;
            let was_active = tree.state_attr(part.node, "data-state") == Some("active");
            let mut projection = Projection {
                active,
                state: Some(if active { "active" } else { "inactive" }),
                ..Default::default()
            };
            if let Some(index) = self
                .tabs
                .iter()
                .position(|tab| tab.panel == Some(part.node))
            {
                projection.semantics.labelled_by = Some(self.tabs[index].header);
            }
            projector.project(tree, control.spec, part.node, Some(PANEL), projection);
            tree.set_control_hidden(part.node, !active);
            if active && !was_active {
                sync_panel_focus(tree, part.node);
            } else if !active && was_active {
                tree.set_control_focus_mode(part.node, None);
            }
        }
        if let Some(node) = control.part(INDICATOR) {
            tree.set_control_hidden(node, selected.is_none() || !self.indicator.valid(node));
            projector.project(
                tree,
                control.spec,
                node,
                Some(INDICATOR),
                Projection {
                    attrs: smallvec::smallvec![("data-orientation", direction.into())],
                    semantics: fret_core::semantics::ControlSemantics {
                        inert: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            );
        }
        // Hiding a close affordance can queue restoration while its tab still survives.
        self.restore_focus(tree, control.root);
        let bare_entry = strip
            .is_none()
            .then(|| {
                tree.focused()
                    .filter(|node| self.tabs.iter().any(|tab| tab.header == *node))
                    .or_else(|| selected.map(|tab| tab.header))
            })
            .flatten();
        for tab in &self.tabs {
            // Non-entry headers remain available to arrow navigation and pointer input.
            tree.set_focus_scope(
                tab.header,
                (strip.is_none() && bare_entry != Some(tab.header)).then(|| FocusScope {
                    roving: true,
                    ..Default::default()
                }),
            );
        }
    }
}

pub(crate) fn nearby_tabs<'a>(order: &'a [Tab], key: &RowKey) -> impl Iterator<Item = &'a Tab> {
    order
        .iter()
        .position(|tab| tab.row_key == *key)
        .into_iter()
        .flat_map(|index| order[index + 1..].iter().chain(order[..index].iter().rev()))
}

fn selection_eligible(tree: &UiTree, node: NodeId) -> bool {
    tree.eligibility(node).is_focus_eligible()
        && !tree.pseudo_state(node).contains(PseudoState::DISABLED)
}

pub(crate) struct TabTopology<'a> {
    tree: &'a UiTree,
    tabs: &'a [Tab],
    group_disabled: bool,
}

impl<'a> TabTopology<'a> {
    pub fn new(tree: &'a UiTree, tabs: &'a [Tab], group_disabled: bool) -> Self {
        Self {
            tree,
            tabs,
            group_disabled,
        }
    }

    fn can_select(&self, tab: &Tab) -> bool {
        if self.group_disabled {
            !tab.disabled
                && self.tree.eligibility(tab.header).is_painted()
                && !self
                    .tree
                    .pseudo_state(tab.header)
                    .contains(PseudoState::EXITING)
                && self
                    .tree
                    .style(tab.header)
                    .is_some_and(|style| style.display != Display::Contents)
        } else {
            selection_eligible(self.tree, tab.header)
        }
    }

    pub fn selectable(&self, key: &RowKey) -> Option<&'a Tab> {
        self.tabs
            .iter()
            .find(|tab| &tab.row_key == key && self.can_select(tab))
    }

    pub fn first_selectable(&self) -> Option<&'a Tab> {
        self.tabs.iter().find(|tab| self.can_select(tab))
    }
}

impl CollectionTopology<RowKey> for TabTopology<'_> {
    fn eligibility(&self, key: &RowKey) -> ItemEligibility {
        if self.selectable(key).is_some() {
            ItemEligibility::EXISTS | ItemEligibility::VISIBLE | ItemEligibility::SELECTABLE
        } else if self.tabs.iter().any(|tab| &tab.row_key == key) {
            ItemEligibility::EXISTS
        } else {
            ItemEligibility::empty()
        }
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a RowKey>
    where
        RowKey: 'a,
    {
        self.tabs.iter().map(|tab| &tab.row_key)
    }
}

pub(crate) fn clear_part_focus(tree: &mut UiTree, node: NodeId, part: crate::PartId) {
    if matches!(part, TAB | STRIP) {
        tree.set_focus_scope(node, None);
    }
    if matches!(part, TAB | PANEL | CLOSE) {
        tree.clear_logical_focus_item(node);
    }
}

pub(crate) fn sync_panel_focus(tree: &mut UiTree, panel: NodeId) {
    let mut pending: SmallVec<[NodeId; 8]> = tree.children(panel).iter().rev().copied().collect();
    while let Some(node) = pending.pop() {
        if !tree.eligibility(node).is_painted()
            || tree
                .pseudo_state(node)
                .intersects(PseudoState::DISABLED | PseudoState::EXITING)
        {
            continue;
        }
        if tree.eligibility(node).is_focus_eligible()
            && tree.focus_mode(node) == FocusMode::All
            && tree
                .style(node)
                .is_some_and(|style| style.tab_index.unwrap_or_default() >= 0)
        {
            tree.set_control_focus_mode(panel, None);
            return;
        }
        pending.extend(tree.children(node).iter().rev().copied());
    }
    tree.set_control_focus_mode(panel, Some(FocusMode::All));
}

#[derive(Debug, Default)]
pub(crate) struct Indicator {
    from: Option<[f32; 2]>,
    value: Option<[f32; 2]>,
    target: Option<[f32; 2]>,
    elapsed: Duration,
    duration: Duration,
    transformed: bool,
    axis: usize,
    applied: Option<IndicatorStyle>,
}

#[derive(Debug)]
struct IndicatorStyle {
    node: NodeId,
    axis: usize,
    authored: [Option<Length>; 3],
    written: [Option<Length>; 3],
}

fn indicator_fields(style: &mut fret_core::NodeStyle, axis: usize) -> [Option<Length>; 3] {
    if axis == 0 {
        [style.inset.left, style.inset.right, Some(style.width)]
    } else {
        [
            Some(style.inset.top),
            Some(style.inset.bottom),
            Some(style.height),
        ]
    }
}

fn set_indicator_fields(
    style: &mut fret_core::NodeStyle,
    axis: usize,
    fields: [Option<Length>; 3],
) {
    let [first, second, size] = fields;
    if axis == 0 {
        style.inset.left = first;
        style.inset.right = second;
        style.width = size.unwrap_or(Length::Auto);
    } else {
        style.inset.top = first.unwrap_or(Length::Auto);
        style.inset.bottom = second.unwrap_or(Length::Auto);
        style.height = size.unwrap_or(Length::Auto);
    }
}

impl Indicator {
    pub fn valid(&self, node: NodeId) -> bool {
        self.value.is_some()
            && self
                .applied
                .as_ref()
                .is_some_and(|style| style.node == node)
    }

    pub fn clear(&mut self) {
        self.from = None;
        self.value = None;
        self.target = None;
        self.elapsed = Duration::ZERO;
    }

    pub fn update(
        &mut self,
        tree: &UiTree,
        node: NodeId,
        header: NodeId,
        orientation: Orientation,
    ) -> Option<[f32; 2]> {
        if self
            .applied
            .as_ref()
            .is_some_and(|style| style.node != node)
        {
            self.applied = None;
            self.clear();
        }
        let parent = tree.parent(node)?;
        let axis = usize::from(orientation == Orientation::Vertical);
        let parent_bounds = tree.bounds(parent)?;
        let header_rect = if self.transformed {
            tree.visual_bounds(header)?
        } else {
            tree.bounds(header)?
        };
        if header_rect.width <= 0.0 || header_rect.height <= 0.0 {
            return None;
        }
        let start = [header_rect.x, header_rect.y];
        let end = [start[0] + header_rect.width, start[1] + header_rect.height];
        let projected = if self.transformed {
            let corners = [start, end, [start[0], end[1]], [end[0], start[1]]];
            let mut first = f32::INFINITY;
            let mut last = f32::NEG_INFINITY;
            for corner in corners {
                let point = tree.layout_point(parent, corner)?[axis];
                first = first.min(point);
                last = last.max(point);
            }
            [first + tree.scroll_offset(parent)[axis], last - first]
        } else {
            [start[axis], [header_rect.width, header_rect.height][axis]]
        };
        if projected[1] <= 0.0 || !projected.iter().all(|value| value.is_finite()) {
            return None;
        }
        let parent_border = tree.box_model(parent).map_or(0.0, |model| {
            if axis == 0 {
                model.padding.x - model.border.x
            } else {
                model.padding.y - model.border.y
            }
        });
        let target = [
            projected[0] - [parent_bounds.x, parent_bounds.y][axis] - parent_border,
            projected[1],
        ];
        if self.target != Some(target) {
            self.from = self.value;
            self.target = Some(target);
            self.elapsed = Duration::ZERO;
        }
        if self.value.is_none()
            || self.duration.is_zero()
            || tree.reduced_motion()
            || self.axis != axis
        {
            self.value = Some(target);
            self.from = Some(target);
            self.elapsed = self.duration;
        }
        self.axis = axis;
        self.value
    }

    pub fn advance(&mut self, elapsed: Duration) {
        let (Some(from), Some(target)) = (self.from, self.target) else {
            return;
        };
        self.elapsed = self.elapsed.saturating_add(elapsed).min(self.duration);
        if self.elapsed == self.duration {
            self.value = Some(target);
            return;
        }
        let fraction = self.elapsed.as_secs_f32() / self.duration.as_secs_f32();
        let eased = fraction * fraction * (3.0 - 2.0 * fraction);
        self.value = Some(std::array::from_fn(|index| {
            from[index] + (target[index] - from[index]) * eased
        }));
    }

    pub fn moving(&self) -> bool {
        self.value != self.target
    }

    pub fn apply(&mut self, tree: &mut UiTree, node: NodeId) {
        if let Some([start, length]) = self.value
            && let Ok(mut marker) = tree.node_mut(node)
        {
            let _ = marker.edit_style(|style| {
                style.position = Position::Absolute;
                style.pointer_filter = PointerFilter::IgnoreTree;
                style.focus_mode = FocusMode::None;
                let previous = self.applied.take();
                if let Some(previous) = previous.as_ref().filter(|old| old.axis != self.axis) {
                    let current = indicator_fields(style, previous.axis);
                    let restored = std::array::from_fn(|index| {
                        if current[index] == previous.written[index] {
                            previous.authored[index]
                        } else {
                            current[index]
                        }
                    });
                    set_indicator_fields(style, previous.axis, restored);
                }
                let current = indicator_fields(style, self.axis);
                let authored =
                    previous
                        .filter(|old| old.axis == self.axis)
                        .map_or(current, |old| {
                            std::array::from_fn(|index| {
                                if current[index] == old.written[index] {
                                    old.authored[index]
                                } else {
                                    current[index]
                                }
                            })
                        });
                let written = [
                    Some(Length::Px(start)),
                    Some(Length::Auto),
                    Some(Length::Px(length)),
                ];
                set_indicator_fields(style, self.axis, written);
                self.applied = Some(IndicatorStyle {
                    node,
                    axis: self.axis,
                    authored,
                    written,
                });
            });
        }
    }
}
