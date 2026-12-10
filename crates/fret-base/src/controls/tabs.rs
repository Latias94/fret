use std::time::Duration;

use fret_core::{
    ChangeReason, CollectionTopology, EditPhase, FocusMode, ItemEligibility, NodeId, NodeStyle,
    OccupantId, PointerFilter, PointerId, PseudoState, SelectionCore, SelectionDelta, UiTree,
    behaviors::{FocusScope, KeepLifecycle, LogicalFocusRow, SelectionMode, SpringState},
    input::ControlKeys,
    layout::{AxisSizing, Display, Length, Position},
    semantics::{Orientation, SemanticsFlags, SemanticsRole as Role},
};
use fret_data::{
    DataStore, PathId, SandboxTags, UiValue, WriterAuthority,
    expr::VectorChannel,
    patch::MountedBlueprint,
    schema::{PropSpec, PropType},
};
use fret_render::{Affine2d, Rect};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    ControlKind, ControlPartSpec, ControlPortSpec, ControlProjector, ControlReadView, ControlSpec,
    ControlState, EditKey, EditProposal, EffectOp, PartBinding, PartCardinality as Count, PortKind,
    RowKey, StepOutput, ValuePort,
    pending_intent::DeferredActivations,
    projector::{Projection, activatable, activation},
    registry::{
        CLOSE, INDICATOR, PANEL, STRIP, TAB, action_port, project, schema_parts, value_ports,
    },
};

const VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Value);
pub(crate) const DIRTY_INDICATOR: crate::PartId = crate::PartId("dirty_indicator");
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
        PropSpec::new("lock-close-width", PropType::Bool),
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
    metadata: crate::spec::TagMetadata {
        port_domains: &[fret_data::schema::PortDomainSpec::new("value").with_row_key()],
        ..crate::spec::TagMetadata::EMPTY
    },
};

#[derive(Debug)]
pub(crate) struct Tabs {
    pub tabs: SmallVec<[Tab; 4]>,
    pub previous_order: SmallVec<[Tab; 4]>,
    pub recent_fallback: bool,
    pub fallback_request: Option<FallbackRequest>,
    pub queued_activations: DeferredActivations,
    pub keys: FxHashMap<NodeId, RowKey>,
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
    pub lock_close_width: bool,
    pub close_widths: Option<Box<TabCloseWidths>>,
}

#[derive(Debug)]
pub(crate) struct FallbackRequest {
    pub stale: RowKey,
    pub order: SmallVec<[RowKey; 4]>,
    pub requested: Option<(UiValue, EditKey, OccupantId)>,
}

#[derive(Debug)]
pub(crate) struct TabCloseWidths {
    strip: OccupantId,
    pub surface: OccupantId,
    viewport: Rect,
    pub pointer: PointerId,
    pub point: [f32; 2],
    orientation: Orientation,
    headers: SmallVec<[LockedTabWidth; 4]>,
}

impl TabCloseWidths {
    fn is_current(&self, tree: &UiTree) -> bool {
        self.strip.is_live_in(tree)
            && self.surface.is_live_in(tree)
            && tree.interaction_root(self.strip.node) == self.surface.node
            && tree.placement_viewport(self.surface.node) == Some(self.viewport)
            && tree.window_has_focus(self.surface.node)
            && tree.is_available(self.strip.node)
    }

    pub fn contains(&self, tree: &UiTree, [x, y]: [f32; 2]) -> bool {
        self.is_current(tree)
            && tree
                .overlay_anchor_bounds(self.surface.node, self.strip.node)
                .is_some_and(|bounds| bounds.contains(x, y))
    }
}

#[derive(Debug)]
struct LockedTabWidth {
    owner: OccupantId,
    key: RowKey,
    size: Length,
    authored: TabWidth,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TabWidth {
    Slot(AxisSizing),
    Limits([Length; 2]),
}

impl LockedTabWidth {
    fn apply(&mut self, tree: &mut UiTree, orientation: Orientation, locked: bool) {
        let node = self.owner.node;
        if !self.owner.is_live_in(tree) {
            return;
        }
        let Some(style) = tree.style(node) else {
            return;
        };
        let current = TabWidth::read(&style, orientation);
        let written = match current {
            TabWidth::Slot(_) => TabWidth::Slot(AxisSizing::Fixed(self.size)),
            TabWidth::Limits(_) => TabWidth::Limits([self.size; 2]),
        };
        self.authored = match (current, self.authored) {
            (TabWidth::Limits(current), TabWidth::Limits(authored)) => {
                TabWidth::Limits(std::array::from_fn(|index| {
                    if current[index] == self.size {
                        authored[index]
                    } else {
                        current[index]
                    }
                }))
            }
            (current, _) if current != written => current,
            (_, authored) => authored,
        };
        let next = if locked { written } else { self.authored };
        if current != next
            && let Ok(mut header) = tree.node_mut(node)
        {
            let _ = header.edit_style(|style| next.write(style, orientation));
        }
    }
}

impl TabWidth {
    fn read(style: &NodeStyle, orientation: Orientation) -> Self {
        let (slot, limits) = match orientation {
            Orientation::Horizontal => (style.w, [style.min_width, style.max_width]),
            Orientation::Vertical => (style.h, [style.min_height, style.max_height]),
        };
        slot.map_or(Self::Limits(limits), Self::Slot)
    }

    fn write(self, style: &mut NodeStyle, orientation: Orientation) {
        match (orientation, self) {
            (Orientation::Horizontal, Self::Slot(size)) => style.w = Some(size),
            (Orientation::Vertical, Self::Slot(size)) => style.h = Some(size),
            (Orientation::Horizontal, Self::Limits(limits)) => {
                style.w = None;
                [style.min_width, style.max_width] = limits;
            }
            (Orientation::Vertical, Self::Limits(limits)) => {
                style.h = None;
                [style.min_height, style.max_height] = limits;
            }
        }
    }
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
            queued_activations: DeferredActivations::default(),
            keys: FxHashMap::default(),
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
            lock_close_width: false,
            close_widths: None,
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
    pub navigable: bool,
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
        if navigate && tab.navigable {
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
        self.lock_close_width = prop("lock-close-width").as_bool() == Some(true);
        self.lifecycle = match prop("keep-lifecycle").as_str() {
            Some("release") => KeepLifecycle::Release,
            Some("destroy") => KeepLifecycle::Destroy,
            _ => KeepLifecycle::Keep,
        };
        self.indicator.transformed = prop("indicator-space").as_str() == Some("transformed");
        self.indicator.duration = crate::runtime::duration_prop(&prop("indicator-duration"), 160);
    }

    pub fn lock_remaining_widths(
        &mut self,
        tree: &mut UiTree,
        strip: NodeId,
        close: NodeId,
        pointer: PointerId,
        point: [f32; 2],
    ) {
        if self.close_widths.is_some() {
            return;
        }
        let surface = tree.interaction_root(strip);
        let (Some(strip), Some(surface), Some(viewport)) = (
            tree.occupant_id(strip),
            tree.occupant_id(surface),
            tree.placement_viewport(surface),
        ) else {
            return;
        };
        let orientation = self.orientation;
        let mut widths = TabCloseWidths {
            strip,
            surface,
            viewport,
            pointer,
            point,
            orientation,
            headers: SmallVec::new(),
        };
        if !widths.contains(tree, point) {
            return;
        }
        for tab in &self.tabs {
            let node = tab.header;
            if tab.close == Some(close) || !tree.is_painted(node) {
                continue;
            }
            let Some((owner, rect)) = tree.occupant_id(node).zip(tree.local_bounds(node)) else {
                continue;
            };
            let size = match orientation {
                Orientation::Horizontal => rect.width,
                Orientation::Vertical => rect.height,
            };
            if size > 0.0
                && size.is_finite()
                && let Some(style) = tree.style(node)
            {
                let mut header = LockedTabWidth {
                    owner,
                    key: tab.row_key.clone(),
                    size: Length::Px(size),
                    authored: TabWidth::read(&style, orientation),
                };
                header.apply(tree, orientation, true);
                widths.headers.push(header);
            }
        }
        if !widths.headers.is_empty() {
            self.close_widths = Some(Box::new(widths));
        }
    }

    pub fn sync_close_widths(
        &mut self,
        tree: &mut UiTree,
        strip: NodeId,
        is_header: impl Fn(NodeId) -> bool,
    ) {
        let Some(widths) = &mut self.close_widths else {
            return;
        };
        if !self.lock_close_width
            || widths.orientation != self.orientation
            || widths.strip.node != strip
            || !widths.is_current(tree)
        {
            self.release_close_widths(tree);
            return;
        }
        widths.headers.retain_mut(|header| {
            let node = header.owner.node;
            let keep = header.owner.is_live_in(tree)
                && is_header(node)
                && self.keys.get(&node) == Some(&header.key)
                && tree.is_painted(node);
            header.apply(tree, widths.orientation, keep);
            keep
        });
        if widths.headers.is_empty() {
            self.close_widths = None;
        }
    }

    pub fn release_close_widths(&mut self, tree: &mut UiTree) {
        if let Some(mut widths) = self.close_widths.take() {
            for header in &mut widths.headers {
                header.apply(tree, widths.orientation, false);
            }
        }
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
                        navigable: mount
                            .active_prop(store, part.node, "tab-index")
                            .and_then(|value| value.as_i64())
                            .is_none_or(|index| index >= 0),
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
            self.restore_focus_request(tree, request);
        }
    }

    pub(crate) fn restore_focus_request(
        &self,
        tree: &mut UiTree,
        request: fret_core::behaviors::LogicalFocusRestore,
    ) {
        if !request.is_current(tree) {
            return;
        }
        let topology = TabTopology::new(tree, &self.tabs, self.group_disabled);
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
            .or_else(|| {
                // The overlay can outlive later tab reconciliations. Use the captured
                // position when the removed key has aged out of the previous order.
                let index = request.previous_index.min(self.tabs.len());
                self.tabs[index..]
                    .iter()
                    .chain(self.tabs[..index].iter().rev())
                    .find(|tab| topology.can_select(tab))
                    .map(|tab| tab.header)
            })
            .or_else(|| self.selected_tab().map(|tab| tab.header));
        if let Some(target) = target {
            let _ = tree.set_focus_for_seat(request.surface, request.seat, target);
        } else {
            tree.clear_focus_for_seat(request.seat);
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
                tree.set_control_pointer_focus(close, Some(tab.header));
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
            tree.set_control_hidden(
                node,
                selected.is_none() || !self.indicator.valid(tree, node),
            );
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
    if part == INDICATOR {
        tree.set_paint_transform(node, None);
    }
    if matches!(part, TAB | PANEL | CLOSE) {
        tree.clear_logical_focus_item(node);
    }
    if part == CLOSE {
        tree.set_control_pointer_focus(node, None);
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
    edges: Option<[SpringState; 2]>,
    anchor: Option<IndicatorAnchor>,
    elapsed: Duration,
    duration: Duration,
    transformed: bool,
    axis: usize,
    forward: bool,
    applied: Option<IndicatorStyle>,
}

#[derive(Debug, Clone, Copy)]
struct IndicatorAnchor {
    header: OccupantId,
    layout: [f32; 2],
    projected: [f32; 2],
}

#[derive(Debug)]
struct IndicatorStyle {
    owner: OccupantId,
    axis: usize,
    authored: IndicatorFields,
    written: IndicatorFields,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct IndicatorFields {
    insets: [Option<Length>; 4],
    size: IndicatorSize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum IndicatorSize {
    Slot(AxisSizing),
    Length(Length),
}

fn indicator_fields(style: &NodeStyle, axis: usize) -> IndicatorFields {
    let (insets, slot, length) = if axis == 0 {
        (
            [
                style.inset.left,
                style.inset.right,
                Some(style.inset.start),
                Some(style.inset.end),
            ],
            style.w,
            style.width,
        )
    } else {
        (
            [Some(style.inset.top), Some(style.inset.bottom), None, None],
            style.h,
            style.height,
        )
    };
    IndicatorFields {
        insets,
        size: slot.map_or(IndicatorSize::Length(length), IndicatorSize::Slot),
    }
}

fn set_indicator_fields(style: &mut NodeStyle, axis: usize, fields: IndicatorFields) {
    let [first, second, inline_start, inline_end] = fields.insets;
    let (slot, length) = if axis == 0 {
        (&mut style.w, &mut style.width)
    } else {
        (&mut style.h, &mut style.height)
    };
    match fields.size {
        IndicatorSize::Slot(size) => *slot = Some(size),
        IndicatorSize::Length(size) => {
            *slot = None;
            *length = size;
        }
    }
    if axis == 0 {
        style.inset.left = first;
        style.inset.right = second;
        style.inset.start = inline_start.unwrap_or(Length::Auto);
        style.inset.end = inline_end.unwrap_or(Length::Auto);
    } else {
        style.inset.top = first.unwrap_or(Length::Auto);
        style.inset.bottom = second.unwrap_or(Length::Auto);
    }
}

fn authored_fields(style: &NodeStyle, previous: &IndicatorStyle) -> IndicatorFields {
    let current = indicator_fields(style, previous.axis);
    IndicatorFields {
        insets: std::array::from_fn(|index| {
            if current.insets[index] == previous.written.insets[index] {
                previous.authored.insets[index]
            } else {
                current.insets[index]
            }
        }),
        size: if current.size == previous.written.size {
            previous.authored.size
        } else {
            current.size
        },
    }
}

impl Indicator {
    pub fn valid(&self, tree: &UiTree, node: NodeId) -> bool {
        self.edges.is_some()
            && self
                .applied
                .as_ref()
                .is_some_and(|style| style.owner.node == node && style.owner.is_live_in(tree))
    }

    pub fn clear(&mut self, tree: &mut UiTree) {
        if let Some(style) = &self.applied
            && style.owner.is_live_in(tree)
        {
            tree.set_paint_transform(style.owner.node, None);
        }
        self.edges = None;
        self.anchor = None;
    }

    pub fn sync_target(
        &mut self,
        tree: &mut UiTree,
        node: NodeId,
        header: NodeId,
        orientation: Orientation,
    ) -> Option<()> {
        let owner = tree.occupant_id(node)?;
        if self
            .applied
            .as_ref()
            .is_some_and(|style| style.owner != owner)
        {
            self.clear(tree);
            self.applied = None;
        }
        let axis = usize::from(orientation == Orientation::Vertical);
        let header_id = tree.occupant_id(header)?;
        let (layout, target) = self.target_edges(tree, node, header, axis)?;
        let anchor_changed = self.axis != axis
            || self
                .anchor
                .is_none_or(|anchor| anchor.header != header_id || anchor.layout != layout);
        if anchor_changed {
            self.anchor = Some(IndicatorAnchor {
                header: header_id,
                layout,
                projected: target,
            });
        }
        let moving = self.moving();
        if let Some(edges) = &mut self.edges
            && self.axis == axis
        {
            if edges
                .iter()
                .zip(target)
                .any(|(edge, to)| (edge.target - to).abs() > 0.0001)
            {
                if anchor_changed {
                    self.forward =
                        target[0].midpoint(target[1]) >= edges[0].pos.midpoint(edges[1].pos);
                    self.elapsed = Duration::ZERO;
                }
                for (edge, to) in edges.iter_mut().zip(target) {
                    if anchor_changed || moving {
                        edge.target = to;
                    } else {
                        *edge = SpringState::new(to, to);
                    }
                }
            }
        } else {
            self.edges = Some(target.map(|to| SpringState::new(to, to)));
        }
        self.axis = axis;
        if self.duration.is_zero() || tree.reduced_motion() {
            self.settle();
        }
        self.apply_layout(tree, owner, self.anchor?.projected);
        Some(())
    }

    fn target_edges(
        &self,
        tree: &UiTree,
        node: NodeId,
        header: NodeId,
        axis: usize,
    ) -> Option<([f32; 2], [f32; 2])> {
        let parent = tree.parent(node)?;
        if !tree.is_painted(parent) || !tree.is_painted(header) {
            return None;
        }
        let model = tree.layout_box_model(parent)?;
        let rect = tree.bounds(header)?;
        if rect.width <= 0.0 || rect.height <= 0.0 {
            return None;
        }
        let padding_start = [
            model.padding.x - model.border.x,
            model.padding.y - model.border.y,
        ][axis];
        let layout_start = [rect.x - model.border.x, rect.y - model.border.y][axis];
        let layout = [layout_start, layout_start + [rect.width, rect.height][axis]];
        let [start, end] = if self.transformed {
            let header_space = tree.world_homography(header)?;
            let child_space = tree.child_homography(parent)?;
            let mut edges = [f32::INFINITY, f32::NEG_INFINITY];
            for corner in [
                [0.0, 0.0],
                [rect.width, 0.0],
                [0.0, rect.height],
                [rect.width, rect.height],
            ] {
                let px = child_space.unproject(header_space.point(corner)?)?[axis];
                edges = [edges[0].min(px), edges[1].max(px)];
            }
            edges
        } else {
            layout
        };
        (end > start && [start, end].into_iter().all(f32::is_finite)).then_some((
            layout.map(|edge| edge - padding_start),
            [start - padding_start, end - padding_start],
        ))
    }

    fn apply_layout(&mut self, tree: &mut UiTree, owner: OccupantId, [start, end]: [f32; 2]) {
        let node = owner.node;
        let axis = self.axis;
        let horizontal = (axis == 0).then_some(Length::Auto);
        let Some(style) = tree.style(node) else {
            return;
        };
        let current = indicator_fields(&style, axis);
        let size = Length::Px(end - start);
        let written = IndicatorFields {
            insets: [
                Some(Length::Px(start)),
                Some(Length::Auto),
                horizontal,
                horizontal,
            ],
            size: match current.size {
                IndicatorSize::Slot(_) => IndicatorSize::Slot(AxisSizing::Fixed(size)),
                IndicatorSize::Length(_) => IndicatorSize::Length(size),
            },
        };
        if self
            .applied
            .as_ref()
            .is_some_and(|old| old.axis == axis && old.written == written)
            && current == written
            && style.position == Position::Absolute
            && style.pointer_filter == PointerFilter::IgnoreTree
            && tree.focus_mode(node) == FocusMode::None
        {
            return;
        }
        let previous = self.applied.take();
        let authored = previous
            .as_ref()
            .filter(|old| old.axis == axis)
            .map_or_else(
                || indicator_fields(&style, axis),
                |old| authored_fields(&style, old),
            );
        if let Ok(mut marker) = tree.node_mut(node) {
            let _ = marker.edit_style(|style| {
                style.position = Position::Absolute;
                style.pointer_filter = PointerFilter::IgnoreTree;
                style.focus_mode = FocusMode::None;
                if let Some(old) = previous.as_ref().filter(|old| old.axis != axis) {
                    let restored = authored_fields(style, old);
                    set_indicator_fields(style, old.axis, restored);
                }
                set_indicator_fields(style, axis, written);
            });
        }
        self.applied = Some(IndicatorStyle {
            owner,
            axis,
            authored,
            written,
        });
    }

    pub fn advance(&mut self, elapsed: Duration) {
        self.elapsed = self.elapsed.saturating_add(elapsed);
        if self.elapsed >= self.duration {
            self.settle();
        } else if let Some(edges) = &mut self.edges {
            let duration = self.duration.as_secs_f32();
            let mut response = [duration * 0.7, duration * 0.55];
            if !self.forward {
                response.reverse();
            }
            for (edge, response) in edges.iter_mut().zip(response) {
                edge.advance(elapsed.as_secs_f32(), response, 1.0);
            }
        }
    }

    pub fn settle(&mut self) {
        if let Some(edges) = &mut self.edges {
            *edges = edges.map(|edge| SpringState::new(edge.target, edge.target));
        }
    }

    pub fn moving(&self) -> bool {
        self.edges.is_some_and(|edges| {
            edges
                .iter()
                .any(|edge| edge.pos != edge.target || edge.vel != 0.0)
        })
    }

    pub fn apply_paint(&self, tree: &mut UiTree, node: NodeId) {
        let transform = self.edges.zip(self.anchor).map(|([start, end], anchor)| {
            let mut translate = [0.0; 2];
            let mut scale = [1.0; 2];
            let [left, right] = anchor.projected;
            translate[self.axis] = start.pos - left;
            scale[self.axis] = (end.pos - start.pos).max(0.0) / (right - left);
            Affine2d::from_cols([scale[0], 0.0], [0.0, scale[1]], translate)
        });
        tree.set_paint_transform(node, transform);
    }
}
