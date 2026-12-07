use std::{f32::consts::TAU, sync::Arc, time::Duration};

use fret_core::{
    ChangeReason, ChangeSource, CommandContext, EditPhase, FocusMode, InputEvent, NodeId,
    PointerId, PseudoState as P, SeatId, TransactionId, UiTree,
    behaviors::{
        FocusScope, Interaction, Layer, LayerKind, Placement, PlacementSide, PlacementSize,
        PlacementTarget,
    },
    input::{
        ControlKeys, EventKind, GestureSpec, HitFilter, InputDeviceId, KeyCode, NavDirection,
        PointerButton, PointerCapture, PointerLockCursor,
    },
    layout::LayoutDirection,
    semantics::{
        HasPopup, Orientation, SemanticsActions as A, SemanticsFlags as F, SemanticsRole as R,
    },
};
use fret_data::{
    DataStore, SandboxTags, UiValue,
    schema::{PropSpec, PropType},
};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{
    BaseRuntime, RoutedInput,
    layers::{DismissIntent, can_delegate_dismiss},
    next_roving, rtl,
};
use crate::{
    ControlEvent, ControlId, ControlInput, ControlKind, ControlPartSpec, ControlPortSpec,
    ControlProjector, ControlSpec, ControlState, DismissAttempt, EditKey, EditOrigin, EditProposal,
    OverlayOpenState, PartCardinality as Count, PartId, PortDelta, PortKind, PortMode, Typeahead,
    controls::{Behavior, drag_number::scalar},
    projector::{Projection, activation},
    registry::{CONTENT, ITEM, TRIGGER, action_port, project, schema_parts, value_ports},
    runtime::PointerContact,
};

const OPEN: ControlPortSpec = ControlPortSpec {
    phase: fret_data::schema::PortPhase::Presence,
    name: "open",
    default_prop: Some("default-open"),
    request_action: Some("open-change"),
    kind: PortKind::Bool,
};
const CHECKED: ControlPortSpec = ControlPortSpec::value(PortKind::Bool);
const RADIAL_VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::String);
const ENTRY: PartId = PartId("entry");
const INDICATOR: PartId = PartId("indicator");
const CHECK_PARTS: [ControlPartSpec; 1] = [ControlPartSpec::new(INDICATOR.0, Count::ZeroOrOne)];
const MENU_PARTS: [ControlPartSpec; 2] = [
    ControlPartSpec::new(ITEM.0, Count::ZeroOrMore),
    ControlPartSpec::new(ENTRY.0, Count::ZeroOrMore),
];
const POPUP_PARTS: [ControlPartSpec; 4] = [
    ControlPartSpec::new(TRIGGER.0, Count::ZeroOrOne),
    ControlPartSpec::new(CONTENT.0, Count::One),
    MENU_PARTS[0],
    MENU_PARTS[1],
];
const GROUP_PARTS: [ControlPartSpec; 1] = [ControlPartSpec::new(ITEM.0, Count::OneOrMore)];
const ITEM_STATE: &[&str] = &["data-state", "data-invalid", "data-disabled"];
const OPEN_STATE: &[&str] = &["data-state", "data-orientation"];
const PANEL_STATE: &[&str] = &["data-state", "data-orientation", "data-instant"];
const CLOSE_ON_SELECT: PropSpec = PropSpec::new("close-on-select", PropType::Bool);
const MENU_KEYS: ControlKeys = ControlKeys::VERTICAL
    .union(ControlKeys::HORIZONTAL)
    .union(ControlKeys::EDGES)
    .union(Typeahead::KEYS);
const BAR_KEYS: ControlKeys = ControlKeys::HORIZONTAL
    .union(ControlKeys::VERTICAL)
    .union(ControlKeys::EDGES);
const SUBMENU_DELAY: Duration = Duration::from_millis(160);
const CONTEXT_HOLD_DELAY: Duration = Duration::from_millis(500);

pub(crate) const MENU: ControlSpec = ControlSpec {
    tag: "menu",
    kind: ControlKind::Menu,
    sandbox_tag: SandboxTags::BOX,
    parts: &POPUP_PARTS,
    schema_parts: &schema_parts(POPUP_PARTS),
    ports: &[OPEN, action_port("open-change"), action_port("select")],
    focus_owner: Some(TRIGGER),
    active_descendant_target: None,
    keyed_parts: &[ITEM],
    visual_outputs: PANEL_STATE,
    parked_input_keepalive: false,
    properties: &[
        OPEN.value_properties()[0],
        OPEN.value_properties()[1],
        PropSpec::new("menu-group", PropType::Text),
    ],
    projections: &[
        project(None, R::Box, P::OPEN.union(P::INVALID), OPEN_STATE),
        project(
            Some(TRIGGER),
            R::Button,
            P::OPEN.union(P::INVALID),
            OPEN_STATE,
        ),
        project(Some(CONTENT), R::Menu, P::empty(), PANEL_STATE),
        project(Some(ITEM), R::MenuItem, P::empty(), ITEM_STATE),
    ],
};
pub(crate) const CONTEXT_MENU: ControlSpec = ControlSpec {
    tag: "context_menu",
    kind: ControlKind::ContextMenu,
    focus_owner: Some(ITEM),
    ..MENU
};
const COMPOSITE_TRIGGER: ControlSpec = ControlSpec {
    projections: &[project(
        Some(TRIGGER),
        R::MenuItem,
        P::OPEN.union(P::INVALID),
        OPEN_STATE,
    )],
    ..MENU
};
pub(crate) const MENU_BAR: ControlSpec = ControlSpec {
    tag: "menu_bar",
    kind: ControlKind::MenuBar,
    parts: &MENU_PARTS,
    schema_parts: &schema_parts(MENU_PARTS),
    ports: &[action_port("select")],
    properties: &[],
    projections: &[
        project(None, R::MenuBar, P::empty(), OPEN_STATE),
        project(Some(ITEM), R::MenuItem, P::empty(), ITEM_STATE),
    ],
    focus_owner: Some(ITEM),
    ..MENU
};
pub(crate) const MENU_ITEM: ControlSpec = ControlSpec {
    tag: "menu_item",
    kind: ControlKind::MenuItem,
    sandbox_tag: SandboxTags::BOX,
    parts: &[],
    schema_parts: &[],
    ports: &[action_port("select")],
    properties: &[CLOSE_ON_SELECT],
    projections: &[project(None, R::MenuItem, P::empty(), ITEM_STATE)],
    focus_owner: None,
    active_descendant_target: None,
    keyed_parts: &[],
    visual_outputs: ITEM_STATE,
    parked_input_keepalive: false,
};
pub(crate) const MENU_ITEM_CHECKBOX: ControlSpec = ControlSpec {
    tag: "menu_item_checkbox",
    kind: ControlKind::MenuItemCheckbox,
    ports: &value_ports(CHECKED),
    parts: &CHECK_PARTS,
    schema_parts: &schema_parts(CHECK_PARTS),
    properties: &[
        CHECKED.value_properties()[0],
        CHECKED.value_properties()[1],
        CLOSE_ON_SELECT,
    ],
    projections: &[
        project(
            None,
            R::MenuItemCheckBox,
            P::CHECKED.union(P::INVALID),
            ITEM_STATE,
        ),
        project(Some(INDICATOR), R::Box, P::CHECKED, ITEM_STATE),
    ],
    ..MENU_ITEM
};
pub(crate) const MENU_ITEM_RADIO: ControlSpec = ControlSpec {
    tag: "menu_item_radio",
    kind: ControlKind::MenuItemRadio,
    ports: &value_ports(CHECKED),
    properties: &[
        CHECKED.value_properties()[0],
        CHECKED.value_properties()[1],
        PropSpec::new("group", PropType::Text),
        PropSpec::new("host-owned-group", PropType::Bool),
        CLOSE_ON_SELECT,
    ],
    projections: &[
        project(
            None,
            R::MenuItemRadio,
            P::CHECKED.union(P::INVALID),
            ITEM_STATE,
        ),
        project(Some(INDICATOR), R::Box, P::CHECKED, ITEM_STATE),
    ],
    ..MENU_ITEM_CHECKBOX
};
pub(crate) const RADIAL_MENU: ControlSpec = ControlSpec {
    tag: "radial_menu",
    kind: ControlKind::RadialMenu,
    sandbox_tag: SandboxTags::BOX,
    parts: &GROUP_PARTS,
    schema_parts: &schema_parts(GROUP_PARTS),
    ports: &value_ports(RADIAL_VALUE),
    focus_owner: None,
    active_descendant_target: Some(ITEM),
    keyed_parts: &[ITEM],
    visual_outputs: OPEN_STATE,
    parked_input_keepalive: false,
    properties: &[
        RADIAL_VALUE.value_properties()[0],
        RADIAL_VALUE.value_properties()[1],
        PropSpec::new("deadzone", PropType::Scalar),
        PropSpec::new("drag-through", PropType::Bool),
        PropSpec::new("confirm-radius", PropType::Scalar),
        PropSpec::new("start-angle", PropType::Scalar),
    ],
    projections: &[
        project(None, R::Menu, P::INVALID, OPEN_STATE),
        project(Some(ITEM), R::MenuItem, P::SELECTED, ITEM_STATE),
    ],
};

#[derive(Debug)]
struct MenuOpening {
    surface: NodeId,
    seat: SeatId,
    target: NodeId,
    point: Option<[f32; 2]>,
    context: Option<Arc<CommandContext>>,
    focus: MenuInitialFocus,
    instant: bool,
    hovered: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct RadioGroupId {
    scope: NodeId,
    name: SmolStr,
}

#[derive(Debug, Default)]
pub(super) struct RadioGroup {
    members: SmallVec<[ControlId; 4]>,
    selected_key: Option<ControlId>,
    pub(super) pending: Option<RadioGroupEdit>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct RadioGroupEdit {
    /// The previous selection settles before the new selection.
    pub(super) members: [RadioEdit; 2],
}

#[derive(Debug, Clone, Copy)]
pub(super) struct RadioEdit {
    pub(super) key: EditKey,
    pub(super) state: RadioEditState,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum RadioEditState {
    Pending,
    Applied { revision: u64, readback: bool },
}

#[derive(Debug)]
pub(crate) struct Menus {
    kind: ControlKind,
    open: OverlayOpenState,
    detached: bool,
    layer: Option<NodeId>,
    dismiss_handler: Option<u64>,
    completion: Option<(EditKey, MenuClose)>,
    delegated_close: Option<Box<MenuClose>>,
    presentation: u64,
    closing: bool,
    opening: Option<MenuOpening>,
    close_on_select: Option<bool>,
    selected_close: Option<(EditKey, bool, MenuSelection)>,
    active_child: Option<ControlId>,
    hover: Option<MenuHover>,
    hover_leave: Option<MenuLeave>,
    context_hold: Option<ContextHold>,
    parent: Option<ControlId>,
    children: SmallVec<[ControlId; 4]>,
    trigger: Option<NodeId>,
    pending_open: Option<PendingMenuOpen>,
    context_anchor: Option<Option<NodeId>>,
    context_point: Option<[f32; 2]>,
    context_authored_focus: bool,
    select_args: FxHashMap<NodeId, UiValue>,
    focus_order: SmallVec<[NodeId; 12]>,
    composite_trigger: bool,
    group: SmolStr,
    host_owned_group: bool,
    radio_group: Option<RadioGroupId>,
    radio_checked: bool,
    radio_selected: bool,
    deadzone: f32,
    confirm_radius: Option<f32>,
    start_angle: f32,
    aims: SmallVec<[RadialAim; 1]>,
    pointer: Option<(PointerContact, NodeId)>,
    typeahead: SmallVec<[(NodeId, SeatId, MenuSearch); 1]>,
}

impl Menus {
    pub(crate) fn new(kind: ControlKind) -> Self {
        Self {
            kind,
            open: OverlayOpenState::default(),
            detached: false,
            layer: None,
            dismiss_handler: None,
            completion: None,
            delegated_close: None,
            presentation: 0,
            closing: false,
            opening: None,
            close_on_select: None,
            selected_close: None,
            active_child: None,
            hover: None,
            hover_leave: None,
            context_hold: None,
            parent: None,
            children: SmallVec::new(),
            trigger: None,
            pending_open: None,
            context_anchor: None,
            context_point: None,
            context_authored_focus: false,
            select_args: FxHashMap::default(),
            focus_order: SmallVec::new(),
            composite_trigger: false,
            group: SmolStr::default(),
            host_owned_group: false,
            radio_group: None,
            radio_checked: false,
            radio_selected: false,
            deadzone: 12.0,
            confirm_radius: None,
            start_angle: 0.0,
            aims: SmallVec::new(),
            pointer: None,
            typeahead: SmallVec::new(),
        }
    }

    pub(crate) fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        if self.kind == ControlKind::ContextMenu {
            self.context_point = prop("placement-point").as_vec2();
        }
        self.close_on_select = prop("close-on-select").as_bool();
        self.group = prop(if self.popup() { "menu-group" } else { "group" })
            .as_str()
            .map(SmolStr::new)
            .unwrap_or_default();
        self.host_owned_group = self.kind == ControlKind::MenuItemRadio
            && prop("host-owned-group").as_bool().unwrap_or_default();
        self.deadzone = scalar(&prop("deadzone"))
            .unwrap_or(12.0)
            .clamp(0.0, f64::from(f32::MAX)) as f32;
        if self.kind == ControlKind::RadialMenu {
            self.confirm_radius = prop("drag-through").as_bool().unwrap_or_default().then(|| {
                scalar(&prop("confirm-radius"))
                    .unwrap_or(48.0)
                    .clamp(f64::from(self.deadzone), f64::from(f32::MAX)) as f32
            });
        }
        self.start_angle = scalar(&prop("start-angle"))
            .unwrap_or(0.0)
            .rem_euclid(360.0)
            .to_radians() as f32;
    }

    pub(super) fn configure_context_anchor(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        value: Option<UiValue>,
        authored_focus: bool,
    ) {
        if self.kind == ControlKind::ContextMenu {
            self.context_authored_focus = authored_focus;
            self.context_anchor = value.as_ref().and_then(UiValue::as_str).map(|name| {
                let key = name.strip_prefix('#')?;
                tree.find_by_key(root, key)
                    .or_else(|| tree.find_by_key(tree.interaction_root(root), key))
            });
        }
    }

    pub(super) fn configure_select_args(
        &mut self,
        nodes: impl Iterator<Item = NodeId>,
        arg: impl Fn(NodeId) -> Option<UiValue>,
    ) {
        self.select_args.clear();
        if !self.checkable() && self.kind != ControlKind::RadialMenu {
            self.select_args
                .extend(nodes.filter_map(|node| Some((node, arg(node)?))));
        }
    }

    fn popup(&self) -> bool {
        matches!(self.kind, ControlKind::Menu | ControlKind::ContextMenu)
    }

    fn checkable(&self) -> bool {
        matches!(
            self.kind,
            ControlKind::MenuItemCheckbox | ControlKind::MenuItemRadio
        )
    }

    fn radial_target(
        &self,
        tree: &UiTree,
        control: &ControlState,
        surface: NodeId,
        seat: SeatId,
    ) -> Option<NodeId> {
        let aim = self
            .aims
            .iter()
            .find(|aim| (aim.surface, aim.seat) == (surface, seat))?;
        (tree.semantics_id(aim.node) == aim.identity
            && control.part_key(aim.node) == Some(aim.key.as_str())
            && tree.can_interact_for_seat(surface, seat, aim.node, Interaction::Activate))
        .then_some(aim.node)
    }

    fn aim_sector(
        &self,
        tree: &UiTree,
        control: &ControlState,
        surface: NodeId,
        seat: SeatId,
        vector: [f32; 2],
        deadzone: f32,
    ) -> Option<NodeId> {
        let items = control.parts.iter().filter(|part| part.owner.part == ITEM);
        let previous = self.radial_target(tree, control, surface, seat);
        let previous = previous.and_then(|node| items.clone().position(|part| part.node == node));
        let index = radial_index(
            vector[1].atan2(vector[0]),
            self.start_angle,
            vector[0].hypot(vector[1]),
            deadzone,
            items.clone().count(),
            previous,
        )?;
        Some(items.into_iter().nth(index)?.node)
    }

    fn set_radial_target(&mut self, surface: NodeId, seat: SeatId, target: Option<RadialAim>) {
        self.aims
            .retain(|aim| (aim.surface, aim.seat) != (surface, seat));
        self.aims.extend(target);
    }

    pub(crate) fn default_value(&self) -> UiValue {
        if self.popup() || self.checkable() {
            UiValue::Bool(false)
        } else {
            UiValue::Null
        }
    }

    pub(crate) fn accepts(&self, value: &UiValue) -> bool {
        if self.popup() || self.checkable() {
            matches!(value, UiValue::Bool(_))
        } else {
            matches!(value, UiValue::Str(_) | UiValue::Null)
        }
    }

    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        let is_entry = self.checkable() || self.kind == ControlKind::MenuItem;
        let disabled = |tree: &UiTree, node| tree.pseudo_state(node).contains(P::DISABLED);
        let mut root = Projection {
            pseudo: control.projected_state(),
            ..Default::default()
        };
        if self.popup() {
            root.pseudo.set(P::OPEN, self.open.presented);
        }
        let checked = if self.kind == ControlKind::MenuItemRadio && self.radio_group.is_some() {
            self.radio_selected
        } else {
            control.accepted == UiValue::Bool(true)
        };
        if is_entry {
            root.pseudo.set(P::CHECKED, checked);
            root.state = self
                .checkable()
                .then_some(if checked { "checked" } else { "unchecked" });
            if !disabled(tree, control.root) && control.writable() {
                root.semantics.actions = A::ACTIVATE;
            }
            root.semantics.focus_when_disabled = true;
            activation(tree, control.root, FocusMode::Click, MENU_KEYS);
        } else if self.kind == ControlKind::MenuBar {
            root.semantics.orientation = Some(Orientation::Horizontal);
        } else if self.kind == ControlKind::ContextMenu && control.part(TRIGGER).is_none() {
            root.semantics
                .actions
                .set(A::SHOW_CONTEXT_MENU, control.writable() && !control.secret);
        } else if self.kind == ControlKind::RadialMenu {
            root.semantics.active_descendant = self.radial_target(
                tree,
                control,
                tree.interaction_root(control.root),
                SeatId::PRIMARY,
            );
            if control.writable() && !disabled(tree, control.root) {
                root.semantics.actions = A::ACTIVATE;
            }
            activation(tree, control.root, FocusMode::All, BAR_KEYS);
        }
        projector.project(tree, control.spec, control.root, None, root);
        if let Some(indicator) = control.part(INDICATOR) {
            let mut projection = Projection {
                state: Some(if checked { "checked" } else { "unchecked" }),
                ..Default::default()
            };
            projection.pseudo.set(P::CHECKED, checked);
            projector.project(tree, control.spec, indicator, Some(INDICATOR), projection);
        }
        if let Some(trigger) = control.part(TRIGGER) {
            let mut entry = Projection {
                state: Some(if self.open.presented {
                    "open"
                } else {
                    "closed"
                }),
                ..Default::default()
            };
            entry.pseudo.set(P::OPEN, self.open.presented);
            entry.semantics.controls.extend(control.part(CONTENT));
            entry.semantics.has_popup = Some(HasPopup::Menu);
            if self.kind == ControlKind::ContextMenu {
                let role = tree
                    .authored_semantics(trigger)
                    .map_or(R::Auto, |node| node.role);
                entry.semantics.actions.set(
                    A::SHOW_CONTEXT_MENU,
                    control.writable() && !control.secret && !disabled(tree, trigger),
                );
                if control
                    .parts
                    .iter()
                    .any(|part| part.node == trigger && part.owner.part == TRIGGER)
                    && !tree.has_control_semantic_action(trigger, A::ACTIVATE)
                {
                    let authored_focus = self.context_authored_focus
                        || tree.style(trigger).is_some_and(|style| {
                            style.focus_mode != FocusMode::None || style.tab_index.is_some()
                        });
                    tree.set_control_focus_mode(
                        trigger,
                        (!authored_focus && tree.children(trigger).is_empty())
                            .then_some(FocusMode::All),
                    );
                }
                let rules = [project(
                    Some(TRIGGER),
                    role,
                    P::OPEN.union(P::INVALID),
                    OPEN_STATE,
                )];
                projector.project_rules(tree, trigger, &rules, Some(TRIGGER), entry);
            } else {
                if control.writable() && !control.secret && !disabled(tree, trigger) {
                    entry.semantics.actions = A::ACTIVATE;
                }
                entry.semantics.focus_when_disabled = self.composite_trigger;
                activation(
                    tree,
                    trigger,
                    if self.composite_trigger && !self.focus_order.contains(&trigger) {
                        FocusMode::Click
                    } else {
                        FocusMode::All
                    },
                    BAR_KEYS | Typeahead::KEYS,
                );
                let spec = if self.composite_trigger {
                    &COMPOSITE_TRIGGER
                } else {
                    control.spec
                };
                projector.project(tree, spec, trigger, Some(TRIGGER), entry);
            }
        }
        if let Some(content) = control.part(CONTENT) {
            let mut panel = Projection {
                state: Some(if self.open.presented {
                    "open"
                } else {
                    "closed"
                }),
                ..Default::default()
            };
            if tree.authored_semantics(content).is_none_or(|authored| {
                authored.label.as_deref().is_none_or(str::is_empty)
                    && authored.labelled_by_targets().next().is_none()
            }) {
                panel.semantics.labelled_by = control.part(TRIGGER);
            }
            if self.open.presented && self.opening.as_ref().is_some_and(|opening| opening.instant) {
                panel.attr("data-instant", "group");
            }
            projector.project(tree, control.spec, content, Some(CONTENT), panel);
        }
    }
}

impl BaseRuntime {
    pub(crate) fn menu_typeahead_active(
        &self,
        tree: &UiTree,
        target: NodeId,
        now: std::time::Duration,
    ) -> bool {
        self.current_menu_item(tree, target).map(|(id, _)| id).or_else(|| {
            let (id, _) = self.target(tree, target)?;
            self.menu_bar_for(tree, id)
        }).and_then(|id| self.controls.get(id)).is_some_and(|control| {
            matches!(&control.behavior, Behavior::Menus(menu) if menu.typeahead.iter().any(|(surface, seat, search)| *surface == tree.interaction_root(target) && *seat == SeatId::PRIMARY && search.buffer.is_active(now)))
        })
    }
    fn enclosing_menu(&self, tree: &UiTree, node: NodeId) -> Option<ControlId> {
        std::iter::successors(tree.parent(node), |&node| tree.parent(node)).find_map(|node| {
            let id = self.control(node)?;
            matches!(
                self.controls[id].spec.kind,
                ControlKind::Menu | ControlKind::ContextMenu | ControlKind::MenuBar
            )
            .then_some(id)
        })
    }

    fn menu_items(&self, id: ControlId) -> SmallVec<[NodeId; 12]> {
        self.controls[id]
            .parts
            .iter()
            .filter(|part| matches!(part.owner.part, ITEM | ENTRY))
            .filter_map(|part| {
                let node = part.node;
                let Some(child) = self.control(node) else {
                    return Some(node);
                };
                let child = &self.controls[child];
                if matches!(
                    child.spec.kind,
                    ControlKind::Menu | ControlKind::ContextMenu
                ) {
                    child.part(TRIGGER)
                } else {
                    Some(node)
                }
            })
            .collect()
    }

    pub(super) fn sync_menus(&mut self, tree: &mut UiTree, id: ControlId) {
        if self.controls[id].spec.kind == ControlKind::MenuItemRadio {
            self.retire_stale_menu_radio_group(tree, id);
        }
        let control = &self.controls[id];
        if !matches!(control.behavior, Behavior::Menus(_)) {
            return;
        }
        let root = control.root;
        let content = control.part(CONTENT);
        let trigger = control.part(TRIGGER);
        let owner = self.enclosing_menu(tree, root);
        if self.anchored_overlays.contains(&id) && self.detached_menu(tree, id) {
            let close = if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
                menu.detached = true;
                menu.closing = false;
                menu.open.retire();
                menu.completion.take().map(|(_, close)| close)
            } else {
                None
            };
            self.cancel(tree, id, true);
            let control = &self.controls[id];
            if matches!(control.port, crate::ValuePort::Local(_)) {
                self.publish_value(
                    id,
                    UiValue::Bool(false),
                    control.revision(),
                    ChangeSource::Programmatic,
                );
            }
            if let Some(close) = close {
                self.abort_menu_close(tree, close);
            }
        }
        let control = &self.controls[id];
        let Behavior::Menus(menu) = &control.behavior else {
            return;
        };
        let accepted_open = control.accepted == UiValue::Bool(true);
        let sibling_busy = owner
            .and_then(|owner| self.active_menu_child(tree, owner))
            .is_some_and(|active| active != id);
        let should_open = !menu.detached && !sibling_busy && (menu.closing || accepted_open);
        let previous_parent = menu.parent;
        let previous_trigger = menu.trigger;
        let retiring = menu.popup()
            && (menu.open.requested_open && !should_open
                || menu.layer.is_some() && menu.layer != content);
        let accepted_close =
            !should_open && control.accepted == UiValue::Bool(false) && menu.layer == content;
        let delegated_close = if retiring || !should_open {
            self.take_delegated_menu_close(tree, id, accepted_close)
        } else {
            None
        };
        if previous_parent != owner {
            self.unlink_menu_child(previous_parent, id);
            if let Some(owner) = owner
                && let Behavior::Menus(parent) = &mut self.controls[owner].behavior
            {
                parent.children.push(id);
            }
        }
        if retiring {
            self.retire_menu_children(tree, id, accepted_close);
        }
        let control = &self.controls[id];
        let Behavior::Menus(menu) = &control.behavior else {
            return;
        };
        let opening = menu.opening.as_ref();
        let items = self.menu_items(id);
        let parent = owner.and_then(|owner| self.controls[owner].part(CONTENT));
        let from_bar =
            owner.is_some_and(|owner| self.controls[owner].spec.kind == ControlKind::MenuBar);
        let surface = opening.map_or_else(|| tree.interaction_root(root), |entry| entry.surface);
        let authored_anchor = menu
            .context_anchor
            .flatten()
            .filter(|&anchor| tree.kind(anchor).is_some());
        let anchor = authored_anchor
            .or_else(|| opening.map(|entry| entry.target))
            .or(trigger);
        let context = opening.and_then(|entry| entry.context.clone()).or_else(|| {
            (menu.kind == ControlKind::ContextMenu)
                .then_some(trigger.or(Some(root)))
                .flatten()
                .and_then(|trigger| tree.context_menu_command_context(surface, trigger))
        });
        let point = menu
            .context_point
            .or_else(|| opening.and_then(|entry| entry.point))
            .or_else(|| {
                (menu.kind == ControlKind::ContextMenu)
                    .then_some(trigger.or(Some(root)))
                    .flatten()
                    .and_then(|trigger| tree.context_menu_point(surface, trigger))
            });
        let seat = opening.map_or(SeatId::PRIMARY, |entry| entry.seat);
        let focus = opening.map_or(MenuInitialFocus::FirstEnabled, |entry| entry.focus);
        let has_dismiss = content.is_some_and(|node| {
            tree.authored_handler(node, &EventKind::Dismiss)
                .map_or_else(
                    || tree.has_node_event(node, &EventKind::Dismiss),
                    |handler| menu.dismiss_handler == Some(handler),
                )
        });
        let dismissible = !control.secret && (control.writable() || has_dismiss);
        let occlude = parent.map_or(dismissible, |parent| {
            tree.surface_layers(surface)
                .any(|layer| layer.root == parent && layer.occlude)
        });
        let direction_source = opening
            .map(|entry| entry.target)
            .or(trigger)
            .or(anchor)
            .unwrap_or(root);
        let rtl = rtl(tree, direction_source);
        if should_open && let Some(content) = content {
            let direction = if rtl {
                LayoutDirection::Rtl
            } else {
                LayoutDirection::Ltr
            };
            if let Ok(mut node) = tree.node_mut(content) {
                let _ = node.edit_style(|style| style.direction = direction);
            }
        }
        let held: SmallVec<[_; 1]> = self
            .menu_bar_presses
            .iter()
            .filter_map(|(&(root, contact @ (device, pointer)), press)| {
                (press.bar == owner.filter(|_| from_bar)
                    && press.menu == id
                    && press.panel.is_none()
                    && root == surface
                    && tree.semantics_id(press.trigger) == press.identity
                    && tree
                        .pointer_capture_for_device(device, pointer)
                        .is_some_and(|capture| capture.target == press.capture))
                .then_some(contact)
            })
            .collect();
        let Behavior::Menus(menu) = &mut self.controls[id].behavior else {
            return;
        };
        menu.parent = owner;
        menu.trigger = trigger;
        if !accepted_open {
            menu.detached = false;
        } else if sibling_busy {
            // An external open value cannot preempt a sibling's pending receipt or presentation.
            menu.detached = true;
        }
        if menu.popup() {
            menu.composite_trigger = owner.is_some();
            menu.focus_order.clear();
            if from_bar {
                menu.focus_order.extend(trigger);
            }
        }
        if menu.layer != content {
            if let Some(old) = menu.layer.take() {
                tree.unregister_layer(old);
            }
            menu.open.retire();
            menu.layer = content;
            menu.presentation = menu.presentation.wrapping_add(1);
            menu.typeahead.clear();
            menu.hover = None;
            self.timed.remove(&id);
        }
        if let Some(content) = content {
            let was_open = tree.layer_surface(content).is_some()
                && !tree.pseudo_state(content).contains(P::EXITING);
            if !should_open {
                if menu.open.requested_open {
                    menu.presentation = menu.presentation.wrapping_add(1);
                }
                if was_open {
                    let _ = tree.retire_layer(content);
                }
                if !tree.layers().is_layer_root(content) {
                    let _ = tree.park_layer(content);
                }
                menu.open.set_requested_open(false);
                menu.open.retire();
                if menu.pending_open.is_none() {
                    menu.opening = None;
                }
                menu.typeahead.clear();
                menu.hover = None;
                menu.hover_leave = None;
                self.timed.remove(&id);
            } else if !was_open {
                menu.open.set_requested_open(true);
                menu.open.retire();
                let available = (menu.context_anchor.is_none() || authored_anchor.is_some())
                    && if let Some(parent) = parent {
                        tree.layer_surface(parent) == Some(surface)
                            && tree.layer_open_generation(parent).is_some()
                            && trigger.is_some_and(|trigger| {
                                tree.can_interact_for_seat(
                                    surface,
                                    seat,
                                    trigger,
                                    Interaction::Activate,
                                )
                            })
                    } else {
                        anchor.is_none_or(|anchor| {
                            tree.can_interact_for_seat(surface, seat, anchor, Interaction::Restore)
                        })
                    };
                if available {
                    let layer = Layer::new(content, LayerKind::Menu).with(|layer| {
                        layer.anchor = anchor;
                        layer.parent_layer = parent;
                        layer.occlude = occlude;
                        layer.toggle_opener = menu.kind == ControlKind::Menu
                            && trigger.is_some()
                            && trigger == layer.anchor;
                        layer.prefer_anchor_focus_on_close = parent.is_some();
                        layer.managed_dismissal = true;
                        layer.safe_corridor = parent.is_some();
                        layer.hide_when_detached = anchor.is_some();
                        layer.dismiss_on_escape = occlude;
                        layer.dismiss_on_backdrop = occlude;
                        layer.dismiss_on_blur = occlude;
                        layer.placement_size = if parent.is_some() {
                            PlacementSize::FIT_AVAILABLE_CROSS
                        } else {
                            PlacementSize::FIT_AVAILABLE_MAIN
                        };
                        layer.placement =
                            (anchor.is_some() || point.is_some()).then(|| Placement {
                                side: if parent.is_some() {
                                    if rtl {
                                        PlacementSide::Left
                                    } else {
                                        PlacementSide::Right
                                    }
                                } else {
                                    PlacementSide::Below
                                },
                                ..Default::default()
                            });
                        layer.placement_target = point.map(PlacementTarget::Point);
                    });
                    if let Some(context) = context {
                        let _ = tree.set_next_layer_command_context(content, context);
                    }
                    let _ = menu.open.present(tree, surface, layer);
                    if menu.open.presented {
                        menu.presentation = menu.presentation.wrapping_add(1);
                    }
                    if menu.open.presented && occlude {
                        focus.apply(tree, surface, seat, &items);
                    }
                }
            } else {
                menu.open.set_requested_open(true);
                menu.open.set_presented(true);
                {
                    let layer = tree
                        .surface_layers(surface)
                        .find(|layer| layer.root == content);
                    if let Some(mut layer) = layer {
                        if menu.kind == ControlKind::ContextMenu {
                            layer.anchor = anchor;
                            layer.placement_target = point.map(PlacementTarget::Point);
                            layer.placement = (anchor.is_some() || point.is_some())
                                .then_some(layer.placement.unwrap_or_default());
                        }
                        layer.occlude = occlude;
                        layer.dismiss_on_escape = occlude;
                        layer.dismiss_on_backdrop = occlude;
                        layer.dismiss_on_blur = occlude;
                        let _ = tree.update_open_layer(surface, layer);
                    }
                }
            }
        }
        let presented = menu.open.presented;
        if presented
            && let Some(owner) = owner
            && let Behavior::Menus(parent) = &mut self.controls[owner].behavior
        {
            parent.active_child = Some(id);
        }
        if presented && anchor.is_some() {
            self.anchored_overlays.insert(id);
        } else {
            self.anchored_overlays.remove(&id);
        }
        if self.controls[id].spec.kind == ControlKind::MenuBar {
            self.sync_menu_bar_focus(tree, id);
        }
        if from_bar
            && (previous_trigger != trigger || previous_parent != owner)
            && let Some(bar) = owner
        {
            self.sync_menu_bar_focus(tree, bar);
        }
        if let Some(content) = content
            && (from_bar || owner.is_none())
        {
            self.capture_menu_panel(tree, owner, id, content, surface, &held);
        }
        if let Some(close) = delegated_close {
            self.delegated_menu_closes.push(MenuSwitch(close));
        }
        if let Some(projector) = &self.projector {
            let control = &self.controls[id];
            let Behavior::Menus(menu) = &control.behavior else {
                return;
            };
            let is_bar = menu.kind == ControlKind::MenuBar;
            let is_radial = menu.kind == ControlKind::RadialMenu;
            for part in control
                .parts
                .iter()
                .filter(|part| matches!(part.owner.part, ITEM | ENTRY))
            {
                let node = part.node;
                if let Some(nested) = self.control(node) {
                    if is_bar && let Some(entry) = self.controls[nested].part(TRIGGER) {
                        activation(tree, entry, FocusMode::All, BAR_KEYS | Typeahead::KEYS);
                    }
                    continue;
                }
                let selected = is_radial
                    && menu.aims.iter().any(|aim| {
                        menu.radial_target(tree, control, aim.surface, aim.seat) == Some(node)
                    });
                let mut projection = Projection {
                    state: Some(if selected { "highlighted" } else { "idle" }),
                    ..Default::default()
                };
                projection.pseudo.set(P::SELECTED, selected && is_radial);
                projection.semantics.focus_when_disabled = !is_radial;
                if !tree.pseudo_state(node).contains(P::DISABLED) {
                    projection.semantics.actions = A::ACTIVATE;
                }
                let focus = if is_radial {
                    FocusMode::None
                } else if is_bar {
                    FocusMode::All
                } else {
                    FocusMode::Click
                };
                activation(
                    tree,
                    node,
                    focus,
                    if is_bar || from_bar {
                        BAR_KEYS.union(MENU_KEYS)
                    } else {
                        MENU_KEYS
                    },
                );
                projector.project(tree, control.spec, node, Some(ITEM), projection);
            }
        }
    }

    fn sync_menu_bar_focus(&mut self, tree: &mut UiTree, bar: ControlId) {
        let items = self.menu_items(bar);
        let control = &mut self.controls[bar];
        if let Behavior::Menus(menu) = &mut control.behavior
            && menu.focus_order != items
        {
            menu.focus_order = items;
            tree.set_focus_scope(
                control.root,
                Some(FocusScope {
                    roving: true,
                    remember_last: true,
                    tab_order: menu.focus_order.to_vec(),
                    ..Default::default()
                }),
            );
        }
    }

    fn unlink_menu_child(&mut self, parent: Option<ControlId>, id: ControlId) {
        if let Some(parent) = parent.and_then(|parent| self.controls.get_mut(parent))
            && let Behavior::Menus(menu) = &mut parent.behavior
        {
            menu.children.retain(|child| *child != id);
            if menu.active_child == Some(id) {
                menu.active_child = None;
            }
        }
    }

    fn take_delegated_menu_close(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        accepted_close: bool,
    ) -> Option<MenuClose> {
        let control = &mut self.controls[id];
        let content = control.part(CONTENT);
        let Behavior::Menus(menu) = &mut control.behavior else {
            return None;
        };
        let close = menu.delegated_close.take()?;
        let (step, intent) = *close.delegated.last()?;
        if accepted_close
            && menu.open.presented
            && menu.layer == content
            && content == Some(step.root)
            && menu.presentation == step.presentation
            && intent.is_current(tree)
        {
            if close.reason == ChangeReason::Escape {
                tree.prefer_layer_invoker_focus_on_close(step.root);
            }
            Some(*close)
        } else {
            None
        }
    }

    fn retire_menu_children(&mut self, tree: &mut UiTree, parent: ControlId, accepted_close: bool) {
        let Behavior::Menus(menu) = &self.controls[parent].behavior else {
            return;
        };
        let children = menu.children.clone();
        for id in children {
            let Some(control) = self.controls.get(id) else {
                continue;
            };
            let Behavior::Menus(menu) = &control.behavior else {
                continue;
            };
            if !menu.popup() {
                continue;
            }
            self.retire_menu_children(tree, id, accepted_close);
            if let Some(close) = self.take_delegated_menu_close(tree, id, accepted_close) {
                self.delegated_menu_closes.push(MenuSwitch(close));
            }
            if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
                menu.closing = false;
                menu.pending_open = None;
                menu.opening = None;
                menu.hover = None;
                // The child may already have reconciled this close.
                if menu.open.requested_open {
                    menu.presentation = menu.presentation.wrapping_add(1);
                }
                menu.open.set_requested_open(false);
            }
            self.cancel(tree, id, true);
            let revision = self.controls[id].revision();
            self.publish_value(
                id,
                UiValue::Bool(false),
                revision,
                ChangeSource::Programmatic,
            );
            self.project(tree, id);
        }
    }

    pub(super) fn retire_menus(&mut self, tree: &mut UiTree, id: ControlId) {
        self.anchored_overlays.remove(&id);
        self.unregister_menu_radio(tree, id);
        let Behavior::Menus(menu) = &self.controls[id].behavior else {
            return;
        };
        let parent = menu.parent;
        if menu.popup() {
            self.retire_menu_children(tree, id, false);
        }
        self.unlink_menu_child(parent, id);
        let root = self.controls[id].root;
        let Behavior::Menus(menu) = &mut self.controls[id].behavior else {
            return;
        };
        if let Some(layer) = menu.layer.take() {
            tree.unregister_layer(layer);
        }
        if let Some((contact @ (device, pointer), _)) = menu.pointer.take() {
            self.radials.remove(&contact);
            let _ = tree.release_pointer_capture_for_device(device, pointer, root);
        }
        self.menu_bar_presses
            .retain(|&(_, (device, pointer)), press| {
                if press.bar != Some(id)
                    && press.menu != id
                    && press.panel.is_none_or(|(owner, _)| owner != id)
                {
                    return true;
                }
                let _ = tree.release_pointer_capture_for_device(device, pointer, press.capture);
                false
            });
        self.radial_aims.retain(|_, active| {
            active.retain(|owner| *owner != id);
            !active.is_empty()
        });
        menu.typeahead.clear();
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn activate_menus(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
        enter: bool,
    ) -> Option<EditKey> {
        let control = self.controls.get(id)?;
        let Behavior::Menus(menu) = &control.behavior else {
            return None;
        };
        if menu.kind == ControlKind::ContextMenu && control.part(TRIGGER) == Some(target) {
            return None;
        }
        if menu.popup() && control.part(TRIGGER) == Some(target) {
            if !control.writable() || control.secret {
                return None;
            }
            if menu.open.presented {
                return self
                    .close_menu(
                        tree,
                        store,
                        id,
                        MenuClose {
                            surface,
                            seat,
                            source,
                            reason: ChangeReason::TriggerToggle,
                            ..MenuClose::default()
                        },
                    )
                    .edit();
            }
            return self.open_menu(
                tree,
                store,
                id,
                MenuIntent {
                    surface,
                    target,
                    seat,
                    source,
                    point: None,
                    open: true,
                    completion: None,
                    hover: None,
                    focus: MenuInitialFocus::FirstEnabled,
                    instant: false,
                },
            );
        }
        if menu.checkable() {
            let checked =
                menu.kind == ControlKind::MenuItemRadio || control.accepted != UiValue::Bool(true);
            if !control.writable()
                || control.port.is_secret(store)
                || !tree.can_interact_for_seat(surface, seat, target, Interaction::Edit)
            {
                return None;
            }
            let selection = menu
                .close_on_select
                .unwrap_or(enter)
                .then(|| {
                    let menu = self.enclosing_menu(tree, control.root)?;
                    let id = self.top_menu(tree, menu)?;
                    let Behavior::Menus(popup) = &self.controls[id].behavior else {
                        return None;
                    };
                    Some(MenuSelection {
                        id,
                        presentation: popup.presentation,
                        surface,
                        seat,
                        source,
                    })
                })
                .flatten();
            let origin = EditOrigin {
                target,
                surface,
                seat,
                source,
            };
            if menu.kind == ControlKind::MenuItemRadio {
                let host_owned =
                    control.port.mode() == PortMode::Controlled && menu.host_owned_group;
                if !host_owned {
                    return if menu.radio_selected {
                        self.close_menu_selection(tree, store, selection)
                    } else {
                        self.select_menu_radio(tree, store, id, origin, selection)
                    };
                }
                if control.accepted == UiValue::Bool(true) {
                    return self.close_menu_selection(tree, store, selection);
                }
            }
            let reason = ChangeReason::Programmatic;
            let key = self.begin_edit(tree, id, origin, reason)?;
            if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
                menu.selected_close = selection.map(|selection| (key, checked, selection));
            }
            let proposal =
                EditProposal::absolute(UiValue::Bool(checked), EditPhase::Commit, reason);
            let submitted = self
                .preview_edit(tree, id, proposal)
                .and_then(|_| self.submit(tree, store, id));
            if submitted.is_none() {
                self.finish_menu_write(tree, key, false);
            }
            return submitted;
        }
        if menu.kind == ControlKind::RadialMenu {
            let sector = if target == control.root {
                menu.radial_target(tree, control, surface, seat)?
            } else {
                target
            };
            if !control
                .parts
                .iter()
                .any(|part| part.node == sector && part.owner.part == ITEM)
                || !tree.can_interact_for_seat(surface, seat, sector, Interaction::Activate)
            {
                return None;
            }
            let value = UiValue::from(control.part_key(sector)?);
            self.clear_radial_aim(tree, id, surface, seat);
            return self.handle(
                tree,
                store,
                surface,
                ControlInput {
                    target,
                    seat,
                    source,
                    event: ControlEvent::Commit(value),
                },
            );
        }
        if menu.kind != ControlKind::MenuItem
            && !control
                .parts
                .iter()
                .any(|part| part.node == target && matches!(part.owner.part, ITEM | ENTRY))
        {
            return None;
        }
        let result = self.emit_control_action(
            tree,
            id,
            crate::EditOrigin {
                target,
                surface,
                seat,
                source,
            },
            "select",
            menu.select_args
                .get(&target)
                .cloned()
                .or_else(|| control.part_key(target).map(UiValue::from)),
        );
        let popup = if menu.popup() {
            Some(id)
        } else {
            self.enclosing_menu(tree, control.root)
        };
        let close = menu
            .close_on_select
            .unwrap_or(true)
            .then(|| self.close_menu_chain(tree, store, popup, surface, seat, source))
            .flatten();
        result.or(close)
    }

    pub(super) fn sync_menu_radio(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        activated: bool,
    ) {
        let control = &self.controls[id];
        let Behavior::Menus(menu) = &control.behavior else {
            return;
        };
        if menu.popup() {
            let handler = control.part(CONTENT).and_then(|content| {
                store
                    .has_deliverable_event(tree, content, &EventKind::Dismiss)
                    .then(|| tree.authored_handler(content, &EventKind::Dismiss))
                    .flatten()
            });
            if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
                menu.dismiss_handler = handler;
            }
            return;
        }
        if menu.kind != ControlKind::MenuItemRadio {
            return;
        }
        // The skin may give the host ownership of the group's checked values.
        if control.port.mode() == PortMode::Controlled && menu.host_owned_group {
            self.unregister_menu_radio(tree, id);
            let checked = self.controls[id].accepted == UiValue::Bool(true);
            self.project_menu_radio(tree, id, checked);
            return;
        }
        let checked = control.accepted == UiValue::Bool(true);
        let group = RadioGroupId {
            scope: self
                .enclosing_menu(tree, control.root)
                .map(|owner| self.controls[owner].root)
                .or_else(|| tree.parent(control.root))
                .unwrap_or(control.root),
            name: menu.group.clone(),
        };
        let joined = menu.radio_group.as_ref() != Some(&group);
        if joined {
            self.unregister_menu_radio(tree, id);
            self.menu_radio_groups
                .entry(group.clone())
                .or_default()
                .members
                .push(id);
        }
        let Behavior::Menus(menu) = &mut self.controls[id].behavior else {
            return;
        };
        menu.radio_group = Some(group.clone());
        let previously_checked = std::mem::replace(&mut menu.radio_checked, checked);
        let newly_checked = checked && !previously_checked;
        let group = self
            .menu_radio_groups
            .get_mut(&group)
            .expect("registered radio group");
        let previous = group.selected_key;
        if checked && (activated || !joined && newly_checked || previous.is_none()) {
            group.selected_key = Some(id);
        } else if !checked && previous == Some(id) {
            group.selected_key = group
                .members
                .iter()
                .copied()
                .find(|&member| self.controls[member].accepted == UiValue::Bool(true));
        }
        let selected = group.selected_key;
        if previous != selected {
            if let Some(previous) = previous {
                self.project_menu_radio(tree, previous, false);
            }
            if let Some(selected) = selected {
                self.project_menu_radio(tree, selected, true);
            }
        }
    }

    fn project_menu_radio(&mut self, tree: &mut UiTree, id: ControlId, selected: bool) {
        let control = &mut self.controls[id];
        if let Behavior::Menus(menu) = &mut control.behavior {
            menu.radio_selected = selected;
            if let Some(projector) = &self.projector {
                control.behavior.project(projector, tree, control);
            }
        }
    }

    fn select_menu_radio(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        origin: EditOrigin,
        selection: Option<MenuSelection>,
    ) -> Option<EditKey> {
        self.retire_stale_menu_radio_group(tree, id);
        let Behavior::Menus(menu) = &self.controls[id].behavior else {
            return None;
        };
        let group = self.menu_radio_groups.get(menu.radio_group.as_ref()?)?;
        if group.pending.is_some()
            || group
                .members
                .iter()
                .any(|&member| self.controls[member].waiting_for_receipt())
        {
            return None;
        }
        let loser = group.selected_key.filter(|&loser| loser != id);
        if loser.is_some_and(|loser| {
            let control = &self.controls[loser];
            !control.writable() || control.port.is_secret(store)
        }) {
            return None;
        }
        let reason = ChangeReason::TriggerToggle;
        let winner = self.prepare_menu_radio_edit(tree, id, origin, true, None)?;
        if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
            menu.selected_close = selection.map(|selection| (winner, true, selection));
        }
        let submitted = if let Some(loser) = loser {
            let origin = EditOrigin {
                target: self.controls[loser].root,
                ..origin
            };
            if let Some(loser_key) = self.prepare_menu_radio_edit(
                tree,
                loser,
                origin,
                false,
                Some(TransactionId(winner.tx)),
            ) {
                let submitted = self.submit_menu_radio_group(tree, store, winner, loser_key);
                if submitted.is_none() && self.controls[loser].edit_key() == Some(loser_key) {
                    self.cancel_edit(tree, loser, false, reason);
                }
                submitted
            } else {
                None
            }
        } else {
            self.submit(tree, store, id)
        };
        if submitted.is_none() && self.controls[id].edit_key() == Some(winner) {
            self.cancel_edit(tree, id, false, reason);
        }
        submitted
    }

    fn prepare_menu_radio_edit(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        origin: EditOrigin,
        checked: bool,
        tx: Option<TransactionId>,
    ) -> Option<EditKey> {
        if self.controls[id].draft.is_some() {
            self.cancel(tree, id, false);
        }
        let reason = ChangeReason::TriggerToggle;
        self.begin_edit_in(tree, id, origin, reason, tx)?;
        let key = self.preview_edit(
            tree,
            id,
            EditProposal::absolute(UiValue::Bool(checked), EditPhase::Commit, reason),
        );
        if key.is_none() {
            self.cancel_edit(tree, id, false, reason);
        }
        key
    }

    fn take_menu_open_delta(&mut self, id: ControlId) -> Option<PortDelta> {
        let index = self.delta.ports.iter().rposition(|delta| {
            matches!(delta,
            PortDelta::ValueChanged { control, current: UiValue::Bool(true), .. } if *control == id)
        })?;
        Some(self.delta.ports.remove(index))
    }

    pub(super) fn menu_radio_group_mut(&mut self, id: ControlId) -> Option<&mut RadioGroup> {
        let Behavior::Menus(menu) = &self.controls.get(id)?.behavior else {
            return None;
        };
        self.menu_radio_groups.get_mut(menu.radio_group.as_ref()?)
    }

    pub(super) fn has_pending_menu_radio_edit(&self, key: EditKey) -> bool {
        let Some(Behavior::Menus(menu)) =
            self.controls.get(key.control).map(|state| &state.behavior)
        else {
            return false;
        };
        menu.radio_group
            .as_ref()
            .and_then(|id| self.menu_radio_groups.get(id)?.pending.as_ref())
            .is_some_and(|group| group.members.iter().any(|member| member.key == key))
    }

    pub(super) fn take_radio_group_edit(&mut self, key: EditKey) -> Option<RadioGroupEdit> {
        self.menu_radio_group_mut(key.control)?
            .pending
            .take_if(|group| group.members.iter().any(|member| member.key == key))
    }

    fn retire_stale_menu_radio_group(&mut self, tree: &mut UiTree, id: ControlId) {
        let Some(group) = self
            .menu_radio_group_mut(id)
            .and_then(|group| group.pending)
        else {
            return;
        };
        if group.members.iter().any(|member| {
            self.controls.get(member.key.control).is_none_or(|control| {
                !control.draft.as_ref().is_some_and(|draft| {
                    draft.key == member.key && draft.matches_nodes(tree, control.root)
                })
            })
        }) && let Some(retired) = self.take_radio_group_edit(group.members[0].key)
        {
            self.cancel_radio_group_edit(tree, retired);
        }
    }

    pub(super) fn cancel_radio_group_edit(&mut self, tree: &mut UiTree, group: RadioGroupEdit) {
        for member in group.members {
            if self
                .controls
                .get(member.key.control)
                .and_then(ControlState::edit_key)
                == Some(member.key)
            {
                self.cancel_edit(tree, member.key.control, false, ChangeReason::TriggerToggle);
                self.project(tree, member.key.control);
            }
        }
    }

    fn unregister_menu_radio(&mut self, tree: &mut UiTree, id: ControlId) {
        if let Some(group) = self.menu_radio_group_mut(id).and_then(|group| {
            group.pending.take_if(|pending| {
                pending
                    .members
                    .iter()
                    .any(|member| member.key.control == id)
            })
        }) {
            self.cancel_radio_group_edit(tree, group);
        }
        let Behavior::Menus(menu) = &mut self.controls[id].behavior else {
            return;
        };
        if let Some(group_id) = menu.radio_group.take() {
            let group = self
                .menu_radio_groups
                .get_mut(&group_id)
                .expect("registered radio group");
            group.members.retain(|member| *member != id);
            let replacement = if group.selected_key == Some(id) {
                menu.radio_selected = false;
                group.selected_key = group
                    .members
                    .iter()
                    .copied()
                    .find(|&member| self.controls[member].accepted == UiValue::Bool(true));
                group.selected_key
            } else {
                None
            };
            if group.members.is_empty() {
                self.menu_radio_groups.remove(&group_id);
            }
            if let Some(replacement) = replacement {
                self.project_menu_radio(tree, replacement, true);
            }
        }
    }

    pub(super) fn menu_value_accepted(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        key: EditKey,
    ) {
        let id = key.control;
        let pending = match &mut self.controls[id].behavior {
            Behavior::Menus(menu) => menu.pending_open.take_if(|pending| pending.key == key).zip(
                menu.opening
                    .as_ref()
                    .map(|opening| (opening.surface, opening.target)),
            ),
            _ => None,
        };
        if let Some((pending, (surface, target))) = pending {
            if !self.menu_trigger_enabled(tree, id, target)
                || pending.owner.is_some_and(|(owner, identity)| {
                    let Some(group) = self.controls.get(owner) else { return true; };
                    tree.semantics_id(group.root) != identity
                        || self.enclosing_menu(tree, self.controls[id].root) != Some(owner)
                        || !matches!(&group.behavior, Behavior::Menus(menu) if menu.active_child == Some(id))
                })
                || pending.parent
                .is_some_and(|parent| !self.valid_menu_parent(tree, surface, parent))
                || pending.hover.is_some_and(|hover| {
                    !self.valid_menu_hover(tree, hover)
                        || self.submenu_hover_target(
                            tree,
                            hover.surface,
                            hover.parent.id,
                            hover.target,
                        ) != Some(id)
                })
            {
                if self.controls[id].accepted == UiValue::Bool(true) {
                    self.take_menu_open_delta(id);
                    self.controls[id].accepted = UiValue::Bool(false);
                }
                self.cancel(tree, id, true);
                if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
                    menu.opening = None;
                }
            } else if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
                menu.detached = false;
            }
        }
        self.sync_menu_radio(tree, store, id, true);
        let checked = self.controls[id].accepted.as_bool();
        let selection = match &mut self.controls[id].behavior {
            Behavior::Menus(menu) => menu
                .selected_close
                .take_if(|(pending, _, _)| *pending == key)
                .and_then(|(_, expected, selection)| {
                    (checked == Some(expected)).then_some(selection)
                }),
            _ => None,
        };
        self.close_menu_selection(tree, store, selection);
    }

    fn close_menu_selection(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        selection: Option<MenuSelection>,
    ) -> Option<EditKey> {
        let selection = selection?;
        if !matches!(&self.controls.get(selection.id)?.behavior, Behavior::Menus(menu) if menu.presentation == selection.presentation)
        {
            return None;
        }
        self.close_menu_chain(
            tree,
            store,
            Some(selection.id),
            selection.surface,
            selection.seat,
            selection.source,
        )
    }

    fn close_menu_chain(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        popup: Option<ControlId>,
        surface: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        let id = self.top_menu(tree, popup?)?;
        self.close_menu(
            tree,
            store,
            id,
            MenuClose {
                surface,
                seat,
                source,
                reason: ChangeReason::Programmatic,
                ..MenuClose::default()
            },
        )
        .edit()
    }

    fn top_menu(&self, tree: &UiTree, id: ControlId) -> Option<ControlId> {
        self.open_menu_content(tree, id)?;
        std::iter::successors(Some(id), |&id| {
            let parent = self.enclosing_menu(tree, self.controls[id].root)?;
            self.open_menu_content(tree, parent).map(|_| parent)
        })
        .last()
    }

    fn close_menu(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        mut close: MenuClose,
    ) -> MenuCloseResult {
        let Some(branch_root) = self.open_menu_content(tree, id) else {
            return MenuCloseResult::Ignored;
        };
        let origin = EditOrigin {
            target: branch_root,
            surface: close.surface,
            seat: close.seat,
            source: close.source,
        };
        let Some(intent) = close
            .dismiss
            .or_else(|| DismissIntent::new(tree, origin, close.reason))
        else {
            return MenuCloseResult::Ignored;
        };
        close.dismiss = Some(intent);
        close.focus_intent_revision = tree.focus_intent_revision_for_seat(close.seat);
        let mut branch = SmallVec::<[NodeId; 4]>::from_slice(&[branch_root]);
        for layer in tree.surface_layers(close.surface) {
            if layer.kind == LayerKind::Menu
                && layer
                    .parent_layer
                    .is_some_and(|parent| branch.contains(&parent))
                && tree.eligibility(layer.root).is_focus_eligible()
            {
                branch.push(layer.root);
            }
        }
        for root in branch.into_iter().rev() {
            let Some(owner) = self.part_owner(root) else {
                return MenuCloseResult::Ignored;
            };
            let id = owner.control;
            let Some(step) = self.menu_layer(tree, id) else {
                return MenuCloseResult::Ignored;
            };
            let Behavior::Menus(menu) = &self.controls[id].behavior else {
                unreachable!()
            };
            if menu.closing {
                intent.reject(tree);
                return MenuCloseResult::Handled;
            }
            close.steps.push(MenuLayer {
                parent: self
                    .menu_parent_generation(tree, id)
                    .map(|parent| (parent.id, parent.presentation)),
                ..step
            });
        }
        let mut outermost = None;
        for (index, &step) in close.steps.iter().enumerate() {
            if !can_delegate_dismiss(&self.controls[step.id], store, tree, step.root) {
                continue;
            }
            let origin = EditOrigin {
                target: step.root,
                ..origin
            };
            let Some(delegate) = DismissIntent::new(tree, origin, close.reason) else {
                intent.reject(tree);
                return MenuCloseResult::Handled;
            };
            if !delegate.delegate(tree, store) {
                intent.reject(tree);
                return MenuCloseResult::Handled;
            }
            close.delegated.push((step, delegate));
            outermost = Some((index, step.id));
        }
        if let Some((index, id)) = outermost
            && let Behavior::Menus(menu) = &mut self.controls[id].behavior
        {
            // Acceptance also retires descendants, so only the ancestors can need a new edit.
            intent.reject(tree);
            close.dismiss = None;
            close.steps.drain(..=index);
            menu.delegated_close = Some(Box::new(close));
            return MenuCloseResult::Handled;
        }
        self.start_menu_close(tree, store, close)
            .map_or(MenuCloseResult::Handled, MenuCloseResult::Edited)
    }

    fn start_menu_close(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        close: MenuClose,
    ) -> Option<EditKey> {
        for step in &close.steps {
            if !close.delegated.is_empty() && self.closed_menu_presentation(tree, *step) {
                continue;
            }
            if let Behavior::Menus(menu) = &mut self.controls[step.id].behavior {
                menu.closing = true;
                menu.hover = None;
                self.timed.remove(&step.id);
            }
        }
        self.continue_menu_close(tree, store, close)
    }

    pub(super) fn resume_delegated_menu_closes(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) {
        for MenuSwitch(mut close) in std::mem::take(&mut self.delegated_menu_closes) {
            if tree.focus_intent_revision_for_seat(close.seat) != close.focus_intent_revision
                || !self.delegated_menu_accepted(tree, &close)
                || close.steps.iter().any(|&step| {
                    !self.closed_menu_presentation(tree, step)
                        && (!self.same_menu_presentation(tree, close.surface, step)
                            || matches!(&self.controls[step.id].behavior, Behavior::Menus(menu) if menu.closing))
                })
            {
                continue;
            }
            if let Some(MenuAfter::Tab(tab)) = &mut close.after {
                tab.focus_revision = tree.focus_revision_for_seat(close.seat);
            }
            self.start_menu_close(tree, store, close);
        }
    }

    fn same_menu_presentation(&self, tree: &UiTree, surface: NodeId, step: MenuLayer) -> bool {
        self.controls.get(step.id).is_some_and(|control| {
            matches!(&control.behavior, Behavior::Menus(menu)
                if menu.presentation == step.presentation && menu.layer == Some(step.root))
                && self
                    .menu_parent_generation(tree, step.id)
                    .map(|parent| (parent.id, parent.presentation))
                    == step.parent
                && tree.layer_surface(step.root) == Some(surface)
                && tree.layer_open_generation(step.root) == Some(step.generation)
        })
    }

    fn closed_menu_presentation(&self, tree: &UiTree, step: MenuLayer) -> bool {
        self.controls.get(step.id).is_some_and(|control| {
            matches!(&control.behavior, Behavior::Menus(menu)
                if menu.presentation == step.presentation.wrapping_add(1)
                    && menu.layer == Some(step.root)
                    && !menu.open.requested_open)
                && control.part(CONTENT) == Some(step.root)
                && control.accepted == UiValue::Bool(false)
                && tree.kind(step.root).is_some()
                && self
                    .enclosing_menu(tree, control.root)
                    .filter(|&id| self.controls[id].spec.kind != ControlKind::MenuBar)
                    == step.parent.map(|(id, _)| id)
                && (tree.layer_surface(step.root).is_none()
                    || tree.pseudo_state(step.root).contains(P::EXITING))
        })
    }

    fn delegated_menu_accepted(&self, tree: &UiTree, close: &MenuClose) -> bool {
        // An ancestor can retire the child before its open binding is reconciled.
        // Require the authored close even if retirement already set the accepted value.
        close.delegated.iter().all(|&(step, intent)| {
            intent.occupants_live(tree)
                && self.closed_menu_presentation(tree, step)
                && self.controls[step.id].observed == UiValue::Bool(false)
        })
    }

    fn continue_menu_close(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mut close: MenuClose,
    ) -> Option<EditKey> {
        if !self.delegated_menu_accepted(tree, &close) {
            close.after = None;
            self.abort_menu_close(tree, close);
            return None;
        }
        if close.dismiss.is_some_and(|intent| !intent.is_current(tree))
            || close.steps.iter().any(|&step| {
                !self.same_menu_presentation(tree, close.surface, step)
                    && !(!close.delegated.is_empty() && self.closed_menu_presentation(tree, step))
            })
        {
            self.abort_menu_close(tree, close);
            return None;
        }
        let Some(step) = close.steps.get(close.settled).copied() else {
            if !matches!(close.after, Some(MenuAfter::Tab(_)))
                && tree.focus_intent_revision_for_seat(close.seat) != close.focus_intent_revision
            {
                close.after = None;
            }
            let focus_revision = tree.focus_revision_for_seat(close.seat);
            let mut handoff = None;
            let instant = if let Some(MenuAfter::Switch {
                target: Some(target),
                contact,
            }) = &close.after
            {
                if let (
                    MenuSwitchScope::Bar(bar),
                    Some(contact @ (device, pointer)),
                    Some(previous),
                ) = (target.scope, *contact, close.steps.last())
                {
                    let gesture = (close.surface, contact);
                    if self.menu_bar_presses.get(&gesture).is_some_and(|press| {
                        press.bar == Some(bar)
                            && press.menu == previous.id
                            && press.armed
                            && tree
                                .pointer_capture_for_device(device, pointer)
                                .is_some_and(|capture| capture.target == press.capture)
                    }) {
                        handoff = self
                            .menu_bar_presses
                            .remove(&gesture)
                            .map(|press| (contact, press));
                    }
                }
                true
            } else {
                false
            };
            for step in &close.steps {
                if !close.delegated.is_empty() && self.closed_menu_presentation(tree, *step) {
                    continue;
                }
                let control = &mut self.controls[step.id];
                let can_close = control.writable() && !control.port.is_secret(store);
                if let Behavior::Menus(menu) = &mut control.behavior {
                    menu.closing = false;
                    menu.detached |= !can_close;
                }
                if close.reason == ChangeReason::Escape {
                    tree.prefer_layer_invoker_focus_on_close(step.root);
                }
            }
            if let Some(attempt) = close.dismiss.and_then(|intent| intent.attempt) {
                let _ = tree.resolve_managed_dismiss_attempt(attempt, true);
            }
            for step in close.steps {
                if !close.delegated.is_empty() && self.closed_menu_presentation(tree, step) {
                    continue;
                }
                if instant {
                    let _ = tree.close_layer(step.root);
                    // This is an accepted controller close, not external anchor detachment.
                    self.anchored_overlays.remove(&step.id);
                }
                self.project(tree, step.id);
            }
            match close.after {
                Some(MenuAfter::Switch {
                    target: Some(target),
                    ..
                }) => {
                    if let Some((contact @ (device, pointer), mut press)) = handoff
                        && tree.semantics_id(target.trigger) == target.trigger_identity
                        && let Some(owner) = self.part_owner(target.trigger)
                        && self.menu_trigger_enabled(tree, owner.control, target.trigger)
                        && tree.capture_pointer_for_device(
                            device,
                            PointerCapture {
                                id: pointer,
                                target: target.trigger,
                                button: PointerButton::Primary,
                                pointer_lock: false,
                                cancel_on_escape: true,
                            },
                        )
                    {
                        press.menu = owner.control;
                        press.trigger = target.trigger;
                        press.identity = target.trigger_identity;
                        press.capture = target.trigger;
                        press.panel = None;
                        self.menu_bar_presses
                            .insert((close.surface, contact), press);
                    }
                    self.perform_menu_switch(tree, store, target, true);
                }
                Some(MenuAfter::FocusHovered(hover)) if self.valid_menu_hover(tree, hover) => {
                    let _ = tree.set_focus_for_seat(close.surface, close.seat, hover.target);
                }
                Some(MenuAfter::Reposition {
                    menu,
                    opening,
                    identity,
                }) => {
                    if tree.semantics_id(opening.target) == identity {
                        self.reposition_context_menu(tree, menu, opening);
                    }
                }
                Some(MenuAfter::Context {
                    menu,
                    target,
                    identity,
                    point,
                }) if tree.semantics_id(target) == identity
                    && self.context_menu_at(tree, target) == Some(menu)
                    && visible_menu_bounds(tree, close.surface, target)
                        .is_some_and(|bounds| bounds.contains(point[0], point[1])) =>
                {
                    self.invoke_context_menu(
                        tree,
                        store,
                        close.surface,
                        close.seat,
                        close.source,
                        target,
                        Some(point),
                    );
                }
                Some(MenuAfter::Tab(tab)) => {
                    self.continue_menu_tab(tree, close.surface, close.seat, tab, focus_revision)
                }
                _ => {}
            }
            return None;
        };
        let control = &self.controls[step.id];
        if control.accepted == UiValue::Bool(false)
            || !control.writable()
            || control.port.is_secret(store)
        {
            close.settled += 1;
            return self.continue_menu_close(tree, store, close);
        }
        self.write_menu(
            tree,
            store,
            step.id,
            MenuIntent {
                surface: close.surface,
                target: step.root,
                seat: close.seat,
                source: close.source,
                point: None,
                open: false,
                completion: Some(close),
                hover: None,
                focus: MenuInitialFocus::None,
                instant: false,
            },
        )
    }

    fn abort_menu_close(&mut self, tree: &mut UiTree, close: MenuClose) {
        if let Some(intent) = close.dismiss {
            intent.reject(tree);
        }
        let detached_tab = match close.after {
            Some(MenuAfter::Tab(tab))
                if close
                    .steps
                    .last()
                    .is_some_and(|step| tree.layer_surface(step.root).is_none())
                    && tab.live_trigger(tree).is_none() =>
            {
                Some(tab)
            }
            _ => None,
        };
        for step in close.steps {
            if let Some(control) = self.controls.get_mut(step.id)
                && let Behavior::Menus(menu) = &mut control.behavior
                && menu.presentation == step.presentation
            {
                menu.closing = false;
                self.project(tree, step.id);
            }
        }
        if let Some(tab) = detached_tab {
            self.continue_menu_tab(
                tree,
                close.surface,
                close.seat,
                tab,
                tree.focus_revision_for_seat(close.seat),
            );
        }
    }

    fn continue_menu_tab(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: SeatId,
        tab: MenuTab,
        revision: u64,
    ) {
        let trigger = tab.live_trigger(tree);
        if !tree.window_has_focus(surface)
            || revision != tab.focus_revision
                && (trigger.is_some()
                    || tree.focus_intent_revision_for_seat(seat) != tab.intent_revision)
        {
            return;
        }
        self.settle_logical_focus(tree);
        let anchor = trigger.or_else(|| {
            tab.bar
                .and_then(|bar| self.controls.get(bar).map(|control| control.root))
        });
        if let Some(anchor) = anchor {
            let _ = tree.tab_focus_from(surface, anchor, tab.backwards);
        } else {
            let _ = tree.tab_focus(surface, tab.backwards);
        }
    }

    fn write_menu(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        mut intent: MenuIntent,
    ) -> Option<EditKey> {
        let control = self.controls.get(id)?;
        let owner = intent
            .open
            .then(|| self.enclosing_menu(tree, control.root))
            .flatten();
        let parent = owner.and_then(|_| self.menu_parent_generation(tree, id));
        if intent.open
            && owner.is_some_and(|owner| {
                self.controls[owner].spec.kind != ControlKind::MenuBar && parent.is_none()
            })
        {
            return None;
        }
        if intent
            .hover
            .is_some_and(|hover| !self.valid_menu_hover(tree, hover))
        {
            return None;
        }
        if !control.writable()
            || control.port.is_secret(store)
            || intent.open && !self.menu_trigger_enabled(tree, id, intent.target)
        {
            if let Some(close) = intent.completion.take() {
                self.abort_menu_close(tree, close);
            }
            return None;
        }
        let reason = intent.completion.as_ref().map_or_else(
            || {
                if control.part(TRIGGER) == Some(intent.target) {
                    ChangeReason::TriggerToggle
                } else {
                    ChangeReason::Programmatic
                }
            },
            |close| close.reason,
        );
        let Some(key) = self.begin_edit(
            tree,
            id,
            crate::EditOrigin {
                target: intent.target,
                surface: intent.surface,
                seat: intent.seat,
                source: intent.source,
            },
            reason,
        ) else {
            if let Some(close) = intent.completion.take() {
                self.abort_menu_close(tree, close);
            }
            return None;
        };
        let owner = owner.map(|owner| {
            let group = &mut self.controls[owner];
            if let Behavior::Menus(menu) = &mut group.behavior {
                menu.active_child = Some(id);
            }
            (owner, tree.semantics_id(group.root))
        });
        let control = &mut self.controls[id];
        let Behavior::Menus(menu) = &mut control.behavior else {
            return None;
        };
        if intent.open {
            menu.pending_open = Some(PendingMenuOpen {
                key,
                parent,
                owner,
                hover: intent.hover,
            });
            menu.opening = Some(MenuOpening {
                surface: intent.surface,
                seat: intent.seat,
                target: intent.target,
                point: intent.point,
                context: tree
                    .capture_command_context(intent.surface, intent.seat, Some(intent.target))
                    .map(Arc::new),
                focus: intent.focus,
                instant: intent.instant,
                hovered: intent.hover.is_some(),
            });
        }
        menu.completion = intent.completion.map(|completion| (key, completion));
        let submitted = self
            .preview_edit(
                tree,
                id,
                EditProposal::absolute(UiValue::Bool(intent.open), EditPhase::Commit, reason),
            )
            .and_then(|_| self.submit(tree, store, id));
        if submitted.is_none() {
            self.finish_menu_write(tree, key, false);
        }
        submitted
    }

    fn open_menu(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        intent: MenuIntent,
    ) -> Option<EditKey> {
        if !self.controls[id].writable()
            || self.controls[id].port.is_secret(store)
            || !self.menu_trigger_enabled(tree, id, intent.target)
        {
            return None;
        }
        if let Some(parent) = self.enclosing_menu(tree, self.controls[id].root)
            && let Some(previous) = self
                .active_menu_child(tree, parent)
                .filter(|&previous| previous != id)
        {
            let is_bar = self.controls[parent].spec.kind == ControlKind::MenuBar;
            if self.open_menu_content(tree, previous).is_none() {
                self.cancel(tree, previous, true);
                self.project(tree, previous);
            } else {
                let scope = if is_bar {
                    MenuSwitchScope::Bar(parent)
                } else {
                    MenuSwitchScope::Branch(self.menu_parent_generation(tree, id)?)
                };
                return self
                    .close_for_menu_switch(
                        tree,
                        store,
                        previous,
                        MenuTarget {
                            scope,
                            trigger: intent.target,
                            trigger_identity: tree.semantics_id(intent.target),
                            surface: intent.surface,
                            seat: intent.seat,
                            source: intent.source,
                            hover: intent.hover,
                            focus: intent.focus,
                            point: intent.point,
                        },
                        intent.hover.map(|hover| hover.contact),
                    )
                    .edit();
            }
        }
        self.write_menu(tree, store, id, intent)
    }

    fn active_menu_child(&self, tree: &UiTree, owner: ControlId) -> Option<ControlId> {
        let Behavior::Menus(parent) = &self.controls.get(owner)?.behavior else {
            return None;
        };
        let id = parent.active_child?;
        let child = self.controls.get(id)?;
        (self.enclosing_menu(tree, child.root) == Some(owner)
            && (self.open_menu_content(tree, id).is_some()
                || matches!(&child.behavior, Behavior::Menus(menu) if menu.pending_open.is_some())))
        .then_some(id)
    }

    fn menu_trigger_enabled(&self, tree: &UiTree, id: ControlId, target: NodeId) -> bool {
        let control = &self.controls[id];
        [Some(control.root), control.part(TRIGGER), Some(target)]
            .into_iter()
            .flatten()
            .all(|node| {
                tree.kind(node).is_some() && !tree.semantic_flags(node).contains(F::DISABLED)
            })
    }

    fn open_child_menu(
        &self,
        tree: &UiTree,
        surface: NodeId,
        parent: ControlId,
    ) -> Option<ControlId> {
        let parent = self.open_menu_content(tree, parent)?;
        tree.surface_layers(surface)
            .rfind(|layer| {
                layer.kind == LayerKind::Menu
                    && layer.parent_layer == Some(parent)
                    && tree.eligibility(layer.root).is_focus_eligible()
            })
            .and_then(|layer| self.part_owner(layer.root).map(|owner| owner.control))
    }

    fn menu_parent_generation(&self, tree: &UiTree, id: ControlId) -> Option<MenuLayer> {
        self.menu_layer(
            tree,
            self.enclosing_menu(tree, self.controls.get(id)?.root)?,
        )
    }

    fn menu_layer(&self, tree: &UiTree, id: ControlId) -> Option<MenuLayer> {
        let root = self.open_menu_content(tree, id)?;
        let Behavior::Menus(menu) = &self.controls[id].behavior else {
            return None;
        };
        Some(MenuLayer {
            id,
            root,
            generation: tree.layer_open_generation(root)?,
            presentation: menu.presentation,
            parent: None,
        })
    }

    fn valid_menu_parent(&self, tree: &UiTree, surface: NodeId, parent: MenuLayer) -> bool {
        self.open_menu_content(tree, parent.id) == Some(parent.root)
            && tree.layer_surface(parent.root) == Some(surface)
            && tree.layer_open_generation(parent.root) == Some(parent.generation)
            && matches!(&self.controls[parent.id].behavior, Behavior::Menus(menu) if menu.presentation == parent.presentation && !menu.closing)
    }

    pub(super) fn dismiss_menus(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        attempt: DismissAttempt,
    ) -> bool {
        if !matches!(&self.controls[id].behavior, Behavior::Menus(menu) if menu.popup())
            || self.controls[id].part(CONTENT) != Some(attempt.root)
        {
            return false;
        }
        use fret_core::behaviors::DismissReason;
        let id = match attempt.reason {
            DismissReason::Backdrop | DismissReason::Blur => self.top_menu(tree, id).unwrap_or(id),
            DismissReason::Escape | DismissReason::Wheel => id,
        };
        let Some(intent) = DismissIntent::from_attempt(tree, attempt) else {
            let _ = tree.resolve_dismiss_attempt(attempt, false);
            return false;
        };
        let result = self.close_menu(
            tree,
            store,
            id,
            MenuClose {
                surface: attempt.surface,
                seat: attempt.seat,
                source: attempt.source,
                reason: intent.reason,
                dismiss: Some(intent),
                ..MenuClose::default()
            },
        );
        if !result.handled() {
            intent.reject(tree);
        }
        true
    }

    fn context_menu_at(&self, tree: &UiTree, target: NodeId) -> Option<ControlId> {
        std::iter::successors(Some(target), |&node| tree.parent(node)).find_map(|node| {
            if let Some(owner) = self.part_owner(node)
                && owner.part == TRIGGER
                && self.controls[owner.control].spec.kind == ControlKind::ContextMenu
            {
                return Some(owner.control);
            }
            let id = self.control(node)?;
            let control = &self.controls[id];
            (control.spec.kind == ControlKind::ContextMenu && control.part(TRIGGER).is_none())
                .then_some(id)
        })
    }

    pub(super) fn finish_menu_write(
        &mut self,
        tree: &mut UiTree,
        key: EditKey,
        closed: bool,
    ) -> Option<MenuSwitch> {
        if let Some(group) = self.take_radio_group_edit(key) {
            self.cancel_radio_group_edit(tree, group);
        }
        let Behavior::Menus(menu) = &mut self.controls.get_mut(key.control)?.behavior else {
            return None;
        };
        menu.selected_close
            .take_if(|(pending, _, _)| *pending == key);
        if menu
            .pending_open
            .as_ref()
            .is_some_and(|pending| pending.key == key)
        {
            menu.pending_open = None;
            menu.opening = None;
        }
        if menu
            .completion
            .as_ref()
            .is_none_or(|(pending, _)| *pending != key)
        {
            return None;
        }
        let mut close = menu.completion.take()?.1;
        if closed {
            close.settled += 1;
            Some(MenuSwitch(close))
        } else {
            self.abort_menu_close(tree, close);
            None
        }
    }

    pub(super) fn hover_switch_menu(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        device: InputDeviceId,
        filter: Option<&HitFilter<'_>>,
    ) {
        let contact = event.pointer_id().map(|id| (device, id));
        if let InputEvent::PointerMove { point, .. } = *event
            && let Some(contact) = contact
            && let Some(press) = self.menu_bar_presses.get_mut(&(surface, contact))
        {
            press.armed |= press.moved(point);
        }
        if matches!(
            event,
            InputEvent::Wheel { .. } | InputEvent::TrackpadScroll { .. }
        ) && self
            .menu_pointer_focus
            .is_some_and(|focus| focus.surface == surface)
        {
            if filter.is_some() {
                tree.reconcile_pointer_hover_with_hit_filter(surface, filter);
            }
            self.reconcile_menu_pointer_focus(tree);
        }
        if matches!(
            event,
            InputEvent::KeyDown { .. } | InputEvent::Navigate { .. } | InputEvent::TextCommit(_)
        ) && self
            .menu_pointer_focus
            .is_some_and(|focus| focus.surface == surface)
        {
            self.menu_pointer_focus = None;
        }
        let invalid: SmallVec<[_; 4]> = self
            .active_edits
            .iter()
            .copied()
            .filter(|&id| {
                let Behavior::Menus(menu) = &self.controls[id].behavior else {
                    return false;
                };
                let Some(hover) = menu.pending_open.as_ref().and_then(|pending| pending.hover)
                else {
                    return false;
                };
                if hover.surface != surface {
                    return false;
                }
                match *event {
                    InputEvent::WindowFocus(false) => true,
                    InputEvent::PointerLeave { .. }
                    | InputEvent::PointerCancel { .. }
                    | InputEvent::PointerDown { .. } => contact == Some(hover.contact),
                    InputEvent::PointerMove { id, .. } if contact == Some(hover.contact) => {
                        !self.valid_menu_hover(tree, hover)
                            || tree
                                .pointer_hit_in_for_device(surface, device, id)
                                .and_then(|hit| self.current_menu_item(tree, hit))
                                != Some((hover.parent.id, hover.target))
                    }
                    _ => false,
                }
            })
            .collect();
        for id in invalid {
            self.cancel(tree, id, true);
            self.project(tree, id);
        }
        let motion = match *event {
            InputEvent::PointerMove { id, point, .. }
                if tree.pointer_hover_eligible(id)
                    && (tree.pointer_capture_for_device(device, id).is_none()
                        || self.menu_bar_press(tree, surface, (device, id)).is_some()) =>
            {
                Some((id, point))
            }
            _ => None,
        };
        if let Some((id, point)) = motion {
            let hit = if tree.pointer_capture_for_device(device, id).is_none() {
                tree.pointer_hit_in_for_device(surface, device, id)
            } else {
                tree.hit_test_with(surface, point, filter)
            };
            self.update_menu_hover(tree, surface, (device, id), hit);
        } else if matches!(
            event,
            InputEvent::PointerMove { .. }
                | InputEvent::PointerDown { .. }
                | InputEvent::PointerLeave { .. }
                | InputEvent::PointerCancel { .. }
                | InputEvent::WindowFocus(false)
        ) {
            self.cancel_menu_hover(surface, contact);
            if let InputEvent::PointerLeave { id } = *event
                && tree.pointer_hover_eligible(id)
            {
                self.update_menu_hover(tree, surface, (device, id), None);
            }
        }
        if !matches!(
            event,
            InputEvent::PointerMove { .. }
                | InputEvent::PointerLeave { .. }
                | InputEvent::PointerCancel { .. }
                | InputEvent::WindowFocus(false)
        ) {
            return;
        }
        let mut hovered = motion.and_then(|(id, point)| {
            self.hovered_menu_switch(tree, surface, event.seat(), (device, id), point, filter)
        });
        for id in self.active_edits.iter().copied() {
            let control = &mut self.controls[id];
            if control.waiting_for_receipt()
                && let Some(pending_key) = control
                    .draft
                    .as_ref()
                    .filter(|draft| draft.surface.root == surface)
                    .map(|draft| draft.key)
                && let Behavior::Menus(menu) = &mut control.behavior
                && let Some((
                    key,
                    MenuClose {
                        after:
                            Some(MenuAfter::Switch {
                                target,
                                contact: Some(pending_contact),
                            }),
                        steps,
                        ..
                    },
                )) = &mut menu.completion
                && *key == pending_key
                && contact.is_none_or(|contact| *pending_contact == contact)
            {
                // Keep the close transaction and replace its continuation with the current hit.
                *target = if hovered.as_ref().is_some_and(|(previous, _)| {
                    steps.last().is_some_and(|step| *previous == step.id)
                }) {
                    hovered.take().map(|(_, switch)| switch)
                } else if target
                    .as_ref()
                    .and_then(|target| target.hover)
                    .is_some_and(|hover| {
                        let (device, pointer) = hover.contact;
                        motion.is_some()
                            && contact == Some(hover.contact)
                            && tree.pointer_hovers_for_device(device, pointer, hover.target)
                            && tree.pointer_capture_for_device(device, pointer).is_none()
                    })
                {
                    target.take()
                } else {
                    None
                };
            }
        }
        if let Some((previous, switch)) = hovered {
            self.close_for_menu_switch(tree, store, previous, switch, contact);
        }
    }

    fn cancel_menu_hover(&mut self, surface: NodeId, contact: Option<PointerContact>) {
        self.timed.retain(|&id| {
            let Some(control) = self.controls.get_mut(id) else {
                return false;
            };
            if let Behavior::Menus(menu) = &mut control.behavior
                && menu.hover.as_ref().is_some_and(|hover| {
                    hover.surface == surface
                        && contact.is_none_or(|contact| contact == hover.contact)
                })
            {
                menu.hover = None;
                return menu.hover_leave.is_some() || menu.context_hold.is_some();
            }
            true
        });
    }

    fn current_menu_item(&self, tree: &UiTree, hit: NodeId) -> Option<(ControlId, NodeId)> {
        let (id, target) = self.target(tree, hit)?;
        let control = self.controls.get(id)?;
        let Behavior::Menus(menu) = &control.behavior else {
            return None;
        };
        let entry = if menu.popup() && control.part(TRIGGER) != Some(target)
            || menu.kind == ControlKind::MenuBar
            || control
                .parts
                .iter()
                .any(|part| part.node == target && matches!(part.owner.part, ITEM | ENTRY))
        {
            id
        } else {
            self.enclosing_menu(tree, control.root)?
        };
        (self.open_menu_content(tree, entry).is_some() && self.menu_items(entry).contains(&target))
            .then_some((entry, target))
    }

    fn update_menu_hover(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        contact: PointerContact,
        hit: Option<NodeId>,
    ) {
        if hit.is_some()
            || self
                .menu_pointer_focus
                .is_some_and(|owner| owner.surface == surface && owner.contact == contact)
        {
            self.menu_pointer_focus = None;
        }
        let (device, pointer) = contact;
        self.schedule_menu_hover_leaves(tree, surface, contact, hit);
        let raw_hit = hit;
        let hit = hit.and_then(|hit| self.current_menu_item(tree, hit));
        self.timed.retain(|&id| {
            let Some(control) = self.controls.get_mut(id) else {
                return false;
            };
            if let Behavior::Menus(menu) = &mut control.behavior
                && menu
                    .hover
                    .as_ref()
                    .is_some_and(|hover| hover.surface == surface && hover.contact == contact)
            {
                if hit == menu.hover.as_ref().map(|hover| (id, hover.target)) {
                    return true;
                }
                menu.hover = None;
                return menu.hover_leave.is_some() || menu.context_hold.is_some();
            }
            true
        });
        let Some((parent, target)) = hit else {
            return;
        };
        let child = self.open_child_menu(tree, surface, parent);
        let next = self.submenu_hover_target(tree, surface, parent, target);
        let protected = next.is_none()
            && child
                .and_then(|child| self.controls[child].part(TRIGGER))
                .is_some_and(|anchor| {
                    anchor != target && tree.pointer_hovers_for_device(device, pointer, anchor)
                });
        if protected {
            return;
        }
        if (child.is_none() || next.is_some())
            && tree.set_focus_for_seat(surface, SeatId::PRIMARY, target)
        {
            self.menu_pointer_focus = Some(MenuPointerFocus {
                surface,
                contact,
                hit: raw_hit,
                focus_revision: tree.focus_revision_for_seat(SeatId::PRIMARY),
            });
        }
        if next == child {
            return;
        }
        let Some(parent_layer) = self.menu_layer(tree, parent) else {
            return;
        };
        let control = &mut self.controls[parent];
        let Behavior::Menus(menu) = &mut control.behavior else {
            return;
        };
        if menu.closing || menu.hover.is_some() || !self.timed.insert(tree, parent, control.root) {
            return;
        }
        menu.hover = Some(MenuHover {
            surface,
            contact,
            target,
            identity: tree.semantics_id(target),
            parent: parent_layer,
            remaining: SUBMENU_DELAY,
        });
        tree.request_anim_frame(target);
    }

    fn schedule_menu_hover_leaves(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        contact: PointerContact,
        hit: Option<NodeId>,
    ) {
        let panels: SmallVec<[_; 4]> = tree
            .surface_layers(surface)
            .filter(|layer| {
                layer.kind == LayerKind::Menu
                    && layer.parent_layer.is_some()
                    && !tree.pseudo_state(layer.root).contains(P::EXITING)
            })
            .filter_map(|layer| {
                self.part_owner(layer.root)
                    .map(|owner| (owner.control, layer.root))
            })
            .collect();
        for (id, panel) in panels {
            let keep_open = self.hit_in_hovered_branch(tree, id, surface, panel, hit);
            let control = &mut self.controls[id];
            let Behavior::Menus(menu) = &mut control.behavior else {
                continue;
            };
            if !menu.opening.as_ref().is_some_and(|opening| opening.hovered) || menu.closing {
                continue;
            }
            if keep_open {
                menu.hover_leave = None;
            } else if menu.hover_leave.is_none() && self.timed.insert(tree, id, control.root) {
                menu.hover_leave = Some(MenuLeave {
                    surface,
                    contact,
                    presentation: menu.presentation,
                    remaining: SUBMENU_DELAY,
                });
                tree.request_anim_frame(panel);
            }
        }
    }

    fn hit_in_hovered_branch(
        &self,
        tree: &UiTree,
        id: ControlId,
        surface: NodeId,
        panel: NodeId,
        hit: Option<NodeId>,
    ) -> bool {
        hit.is_some_and(|hit| {
            let within = |ancestor| {
                std::iter::successors(Some(hit), |&node| tree.parent(node))
                    .any(|node| node == ancestor)
            };
            if within(panel) || self.controls[id].part(TRIGGER).is_some_and(within) {
                return true;
            }
            let mut root = tree
                .surface_layers(surface)
                .rfind(|layer| within(layer.root));
            while let Some(layer) = root {
                if layer.root == panel {
                    return true;
                }
                root = layer.parent_layer.and_then(|parent| {
                    tree.surface_layers(surface)
                        .find(|layer| layer.root == parent)
                });
            }
            false
        })
    }

    fn submenu_hover_target(
        &self,
        tree: &UiTree,
        surface: NodeId,
        parent: ControlId,
        target: NodeId,
    ) -> Option<ControlId> {
        let panel = self.open_menu_content(tree, parent)?;
        let owner = self.part_owner(target)?;
        (owner.part == TRIGGER
            && self.controls[owner.control].spec.kind == ControlKind::Menu
            && self.enclosing_menu(tree, self.controls[owner.control].root) == Some(parent)
            && tree.layer_surface(panel) == Some(surface)
            && menu_scope_eligible(tree, target, panel)
            && !tree
                .semantic_flags(target)
                .contains(fret_core::semantics::SemanticsFlags::DISABLED))
        .then_some(owner.control)
    }

    fn valid_menu_hover(&self, tree: &UiTree, hover: MenuHover) -> bool {
        let (device, pointer) = hover.contact;
        self.valid_menu_parent(tree, hover.surface, hover.parent)
            && tree.semantics_id(hover.target) == hover.identity
            && tree.window_has_focus(hover.surface)
            && tree.pointer_hover_eligible(pointer)
            && tree.pointer_capture_for_device(device, pointer).is_none()
            && tree
                .pointer_hit_in_for_device(hover.surface, device, pointer)
                .and_then(|hit| self.current_menu_item(tree, hit))
                == Some((hover.parent.id, hover.target))
    }

    pub(super) fn reconcile_menu_pointer_focus(&mut self, tree: &mut UiTree) {
        let Some(owner) = self.menu_pointer_focus else {
            return;
        };
        let (device, pointer) = owner.contact;
        if tree.focus_revision_for_seat(SeatId::PRIMARY) != owner.focus_revision
            || !tree.window_has_focus(owner.surface)
            || !tree.pointer_hover_eligible(pointer)
            || tree.pointer_capture_for_device(device, pointer).is_some()
        {
            self.menu_pointer_focus = None;
            return;
        }
        let hit = tree.pointer_hit_in_for_device(owner.surface, device, pointer);
        if hit != owner.hit {
            self.update_menu_hover(tree, owner.surface, owner.contact, hit);
        }
    }

    pub(super) fn advance_menu_corridors(&mut self, tree: &mut UiTree) {
        while let Some((surface, contact, hit)) = tree.take_rested_submenu_pointer_hover() {
            if contact.1.source() == ChangeSource::Mouse {
                self.update_menu_hover(tree, surface, contact, hit);
            }
        }
    }

    pub(super) fn advance_menus(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        elapsed: Duration,
    ) {
        if let Some(control) = self.controls.get_mut(id)
            && let Behavior::Menus(menu) = &mut control.behavior
            && let Some(hold) = &mut menu.context_hold
        {
            let (device, pointer) = hold.contact;
            if !tree.window_has_focus(hold.surface)
                || tree.semantics_id(hold.target) != hold.identity
                || !tree.can_interact_in(hold.surface, hold.target, Interaction::Pointer)
                || tree.pointer_capture_for_device(device, pointer) != hold.capture
            {
                menu.context_hold = None;
            } else {
                hold.remaining = hold.remaining.saturating_sub(elapsed);
                if !hold.remaining.is_zero() {
                    tree.request_anim_frame(hold.target);
                    return;
                }
                let hold = *hold;
                menu.context_hold = None;
                self.timed.remove(&id);
                if let Some(capture) = hold.capture {
                    let _ =
                        tree.release_pointer_capture_for_device(device, pointer, capture.target);
                }
                self.invoke_context_menu(
                    tree,
                    store,
                    hold.surface,
                    SeatId::PRIMARY,
                    pointer.source(),
                    hold.target,
                    Some(hold.point),
                );
                return;
            }
        }
        let Some(panel) = self.open_menu_content(tree, id) else {
            self.timed.remove(&id);
            return;
        };
        if let Behavior::Menus(menu) = &mut self.controls[id].behavior
            && let Some(mut leave) = menu.hover_leave.take()
        {
            let (device, pointer) = leave.contact;
            leave.remaining = leave.remaining.saturating_sub(elapsed);
            if leave.presentation == menu.presentation
                && tree.window_has_focus(leave.surface)
                && tree.pointer_hover_eligible(pointer)
                && !self.hit_in_hovered_branch(
                    tree,
                    id,
                    leave.surface,
                    panel,
                    tree.pointer_hit_in_for_device(leave.surface, device, pointer),
                )
            {
                if leave.remaining.is_zero() {
                    self.close_menu(
                        tree,
                        store,
                        id,
                        MenuClose {
                            surface: leave.surface,
                            source: pointer.source(),
                            reason: ChangeReason::Blur,
                            ..MenuClose::default()
                        },
                    );
                } else if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
                    menu.hover_leave = Some(leave);
                    tree.request_anim_frame(panel);
                }
            }
        }
        let Behavior::Menus(menu) = &self.controls[id].behavior else {
            return;
        };
        let Some(mut hover) = menu.hover else {
            if menu.hover_leave.is_none() {
                self.timed.remove(&id);
            }
            return;
        };
        let next = self.submenu_hover_target(tree, hover.surface, id, hover.target);
        let child = self.open_child_menu(tree, hover.surface, id);
        let valid = if next.is_some() {
            self.valid_menu_hover(tree, hover)
        } else {
            child.is_some_and(|child| self.controls[child].part(TRIGGER) != Some(hover.target))
                && self.valid_menu_hover(tree, hover)
        };
        hover.remaining = hover.remaining.saturating_sub(elapsed);
        let Behavior::Menus(menu) = &mut self.controls[id].behavior else {
            return;
        };
        if valid && !hover.remaining.is_zero() {
            menu.hover = Some(hover);
            tree.request_anim_frame(hover.target);
            return;
        }
        menu.hover = None;
        if menu.hover_leave.is_none() {
            self.timed.remove(&id);
        }
        if !valid {
            return;
        }
        let surface = hover.surface;
        let target = hover.target;
        let seat = SeatId::PRIMARY;
        let source = hover.contact.1.source();
        if let Some(next) = next {
            let _ = self.open_menu(
                tree,
                store,
                next,
                MenuIntent {
                    surface,
                    target,
                    seat,
                    source,
                    point: None,
                    open: true,
                    completion: None,
                    hover: Some(hover),
                    focus: MenuInitialFocus::FirstEnabled,
                    instant: false,
                },
            );
        } else if let Some(child) = child {
            self.close_menu(
                tree,
                store,
                child,
                MenuClose {
                    surface,
                    seat,
                    source,
                    reason: ChangeReason::Blur,
                    after: Some(MenuAfter::FocusHovered(hover)),
                    ..MenuClose::default()
                },
            );
        }
    }

    fn hovered_menu_switch(
        &self,
        tree: &UiTree,
        surface: NodeId,
        seat: SeatId,
        contact: PointerContact,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
    ) -> Option<(ControlId, MenuTarget)> {
        let top = tree.surface_layers(surface).rfind(|layer| {
            layer.kind == LayerKind::Menu
                && tree.eligibility(layer.root).is_focus_eligible()
                && tree.layer_applies_at(layer.root, point)
        })?;
        // Find the top-level popup even when one of its submenus is active.
        let mut active = top;
        while let Some(parent) = active.parent_layer.and_then(|parent| {
            tree.layers()
                .paint_order_in(surface)
                .find(|layer| layer.root == parent && layer.kind == LayerKind::Menu)
        }) {
            active = parent;
        }
        let previous = self.part_owner(active.root)?.control;
        if self
            .menu_bar_presses
            .get(&(surface, contact))
            .is_some_and(|press| press.bar.is_some() && !press.armed)
        {
            return None;
        }
        let hit = tree.menu_bar_hit_test_for_device(surface, top.root, contact, point, filter)?;
        let (next, trigger) = self.target(tree, hit)?;
        if previous == next
            || self.controls[next].part(TRIGGER) != Some(trigger)
            || !tree.eligibility(trigger).is_focus_eligible()
            || !self.menu_trigger_enabled(tree, next, trigger)
            || !self.controls[next].writable()
            || self.controls[next].secret
        {
            return None;
        }
        let scope = if let Some(bar) = self.enclosing_menu(tree, self.controls[next].root)
            && self.controls[bar].spec.kind == ControlKind::MenuBar
            && self.menu_items(bar).contains(&trigger)
            && self.enclosing_menu(tree, self.controls[previous].root) == Some(bar)
        {
            MenuSwitchScope::Bar(bar)
        } else if self.same_menu_group(tree, previous, next) {
            MenuSwitchScope::Group { previous, next }
        } else {
            return None;
        };
        Some((
            previous,
            MenuTarget {
                scope,
                trigger,
                trigger_identity: tree.semantics_id(trigger),
                surface,
                seat,
                source: contact.1.source(),
                hover: None,
                focus: MenuInitialFocus::FirstEnabled,
                point: None,
            },
        ))
    }

    fn same_menu_group(&self, tree: &UiTree, previous: ControlId, next: ControlId) -> bool {
        let (Some(previous), Some(next)) = (self.controls.get(previous), self.controls.get(next))
        else {
            return false;
        };
        let (Behavior::Menus(active), Behavior::Menus(candidate)) =
            (&previous.behavior, &next.behavior)
        else {
            return false;
        };
        active.popup()
            && candidate.popup()
            && !active.group.is_empty()
            && active.group == candidate.group
            && tree.parent(previous.root) == tree.parent(next.root)
            && self.enclosing_menu(tree, previous.root).is_none()
    }

    fn cancel_blurred_menu_intents(&mut self, tree: &mut UiTree, surface: NodeId) {
        let pending: SmallVec<[_; 4]> = self.active_edits.iter().copied().filter(|&id| {
            let control = &self.controls[id];
            matches!(&control.behavior, Behavior::Menus(menu)
                if menu.pending_open.is_some() && menu.opening.as_ref().is_some_and(|opening| opening.surface == surface))
                && control.draft.as_ref().is_some_and(|draft| matches!(draft.source, ChangeSource::Mouse | ChangeSource::Touch | ChangeSource::Pen | ChangeSource::Ray3D))
        }).collect();
        for id in pending {
            self.cancel(tree, id, true);
            self.project(tree, id);
        }
        let passive: SmallVec<[_; 4]> = tree
            .surface_layers(surface)
            .filter(|layer| layer.kind == LayerKind::Menu && !layer.occlude)
            .filter_map(|layer| self.part_owner(layer.root).map(|owner| owner.control))
            .collect();
        for id in passive {
            if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
                menu.detached = true;
                self.project(tree, id);
            }
        }
    }

    pub(super) fn route_menus(&mut self, input: &mut RoutedInput<'_>) -> bool {
        if matches!(input.event, InputEvent::WindowFocus(false)) {
            self.cancel_blurred_menu_intents(input.tree, input.surface);
        }
        let seat = input.event.seat();
        let source = input.source();
        if let Some(handled) = self.route_radial(input) {
            return handled;
        }
        if (!input.composing || !matches!(input.event, InputEvent::PointerDown { .. }))
            && let Some(handled) = self.route_menu_bar_press(input)
        {
            return handled;
        }
        if input.cleanup_only || input.composing {
            if matches!(
                input.event,
                InputEvent::PointerUp { .. }
                    | InputEvent::PointerLeave { .. }
                    | InputEvent::PointerCancel { .. }
                    | InputEvent::WindowFocus(false)
            ) {
                self.route_context_hold(input);
            }
            return false;
        }
        self.route_context_hold(input);
        if let InputEvent::KeyDown {
            stroke,
            repeat: false,
        } = input.event
            && stroke.key == KeyCode::Tab
            && !stroke.modifiers.shortcut()
            && let Some(panel) = input.tree.input_control_key()
            && let Some(owner) = self.part_owner(panel).filter(|owner| owner.part == CONTENT)
            && let Some(top) = self.top_menu(input.tree, owner.control)
        {
            let trigger = self.controls[top].part(CONTENT).and_then(|panel| {
                input
                    .tree
                    .surface_layers(input.surface)
                    .find(|layer| layer.root == panel)
                    .and_then(|layer| layer.anchor)
            });
            self.close_menu(
                input.tree,
                input.store,
                top,
                MenuClose {
                    surface: input.surface,
                    seat,
                    source,
                    reason: ChangeReason::Blur,
                    after: Some(MenuAfter::Tab(MenuTab {
                        trigger: trigger.map(|node| (node, input.tree.semantics_id(node))),
                        bar: self.menu_bar_for(input.tree, top),
                        backwards: stroke.modifiers.shift,
                        focus_revision: input.tree.focus_revision_for_seat(seat),
                        intent_revision: input.tree.focus_intent_revision_for_seat(seat),
                    })),
                    ..MenuClose::default()
                },
            );
            return true;
        }
        let context_target = match input.event {
            InputEvent::PointerDown {
                button: PointerButton::Secondary,
                point,
                ..
            } => {
                if input.physical_pointer
                    && input.capture_before.is_none()
                    && self.route_context_switch(input, *point)
                {
                    return true;
                }
                input.target.map(|node| (node, Some(*point)))
            }
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            } if !stroke.modifiers.shortcut()
                && ((stroke.key == KeyCode::Function(10) && stroke.modifiers.shift)
                    || (stroke.key == KeyCode::ContextMenu && !stroke.modifiers.shift)) =>
            {
                input.before.map(|node| (node, None))
            }
            _ => None,
        };
        if let Some((target, point)) = context_target {
            return self.invoke_context_menu(
                input.tree,
                input.store,
                input.surface,
                seat,
                source,
                target,
                point,
            );
        }
        let Some(claimed) = Typeahead::input_owner(
            input.tree,
            input.surface,
            input.event,
            input.before,
            input.target,
        ) else {
            return false;
        };
        let Some((id, target)) = self.target(input.tree, claimed) else {
            return false;
        };
        let control = &self.controls[id];
        let Behavior::Menus(menu) = &control.behavior else {
            return false;
        };
        let parent = self.enclosing_menu(input.tree, control.root);
        let on_trigger = menu.popup() && control.part(TRIGGER) == Some(target);
        let popup = if menu.kind == ControlKind::MenuBar || menu.popup() && !on_trigger {
            Some(id)
        } else {
            parent
        };
        if let Some(text) = Typeahead::input_text(input.event, input.composing) {
            return self.route_menu_typeahead(input, popup, target, text);
        }
        let Some(key) = input.key() else {
            return false;
        };
        let bar = self.menu_bar_for(input.tree, id);
        let horizontal = matches!(
            key,
            KeyCode::Arrow(NavDirection::Left | NavDirection::Right)
        );
        let forward = matches!(key, KeyCode::Arrow(NavDirection::Right)) != rtl(input.tree, target);
        let submenu_trigger = on_trigger && parent.is_some() && parent != bar;
        let vertical = matches!(key, KeyCode::Arrow(NavDirection::Up | NavDirection::Down));
        if submenu_trigger && horizontal && forward || on_trigger && !submenu_trigger && vertical {
            if !input
                .tree
                .can_interact_for_seat(input.surface, seat, target, Interaction::Activate)
            {
                return true;
            }
            let focus = if key == KeyCode::Arrow(NavDirection::Up) {
                MenuInitialFocus::LastEnabled
            } else {
                MenuInitialFocus::FirstEnabled
            };
            if self.open_menu_content(input.tree, id).is_some() {
                focus.apply(input.tree, input.surface, seat, &self.menu_items(id));
            } else {
                self.open_menu(
                    input.tree,
                    input.store,
                    id,
                    MenuIntent {
                        surface: input.surface,
                        target,
                        seat,
                        source,
                        point: None,
                        open: true,
                        completion: None,
                        hover: None,
                        focus,
                        instant: false,
                    },
                );
            }
            return true;
        }
        if horizontal
            && !forward
            && let Some(popup) = popup
            && self.open_menu_content(input.tree, popup).is_some()
            && self
                .enclosing_menu(input.tree, self.controls[popup].root)
                .is_some_and(|parent| Some(parent) != bar)
        {
            return self
                .close_menu(
                    input.tree,
                    input.store,
                    popup,
                    MenuClose {
                        surface: input.surface,
                        seat,
                        source,
                        reason: ChangeReason::StepKey,
                        ..MenuClose::default()
                    },
                )
                .handled();
        }
        if let Some(bar) = bar
            && horizontal
        {
            let previous = self.bar_popup(input.tree, bar);
            let current = previous
                .and_then(|previous| self.controls[previous].part(TRIGGER))
                .or(Some(target));
            let order: SmallVec<[NodeId; 12]> = self
                .menu_items(bar)
                .into_iter()
                .filter(|&node| {
                    input.tree.focus_mode(node) == FocusMode::All
                        && input
                            .tree
                            .style(node)
                            .is_some_and(|style| style.tab_index.unwrap_or_default() >= 0)
                        && self.part_owner(node).is_none_or(|owner| {
                            owner.part != TRIGGER
                                || self.menu_trigger_enabled(input.tree, owner.control, node)
                        })
                        && input.tree.interaction_root(node) == input.surface
                        && menu_scope_eligible(input.tree, node, input.surface)
                })
                .collect();
            let step = fret_core::behaviors::FocusStep {
                direction: if forward {
                    fret_core::behaviors::FocusDirection::Forward
                } else {
                    fret_core::behaviors::FocusDirection::Backward
                },
                wrap: true,
            };
            if let Some(next) = fret_core::behaviors::RovingFocus::step(&order, current, step) {
                self.switch_bar_menu(input, bar, previous, next);
            }
            return true;
        }
        let Some(popup) = popup.or(bar.filter(|_| menu.kind == ControlKind::MenuBar)) else {
            return false;
        };
        let next = next_roving(
            input.tree,
            input.surface,
            seat,
            self.menu_items(popup),
            Some(target),
            &key,
            Orientation::Vertical,
        );
        next.is_some_and(|next| input.tree.set_focus_for_seat(input.surface, seat, next))
    }

    /// Routes a current accessibility ShowContextMenu request to the same path as pointer and keyboard input.
    pub fn show_context_menu(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        seat: SeatId,
        request: fret_core::semantics::SemanticActionRequest,
    ) -> bool {
        request.action == A::SHOW_CONTEXT_MENU
            && request.semantics_id == tree.semantics_id(request.target)
            && self.invoke_context_menu(
                tree,
                store,
                surface,
                seat,
                ChangeSource::Programmatic,
                request.target,
                None,
            )
    }

    fn route_context_switch(&mut self, input: &mut RoutedInput<'_>, point: [f32; 2]) -> bool {
        let tree = &mut *input.tree;
        let surface = input.surface;
        let seat = input.event.seat();
        let Some(top) = tree
            .surface_layers(surface)
            .rfind(|layer| {
                layer.occlude
                    && tree.eligibility(layer.root).is_focus_eligible()
                    && tree.layer_applies_at(layer.root, point)
            })
            .filter(|layer| layer.kind == LayerKind::Menu)
        else {
            return false;
        };
        let Some(previous) = self
            .part_owner(top.root)
            .and_then(|owner| self.top_menu(tree, owner.control))
        else {
            return false;
        };
        if self.controls[previous].spec.kind != ControlKind::ContextMenu {
            return false;
        }
        if tree.surface_layers(surface).any(|layer| {
            layer.kind == LayerKind::Menu
                && self
                    .part_owner(layer.root)
                    .and_then(|owner| self.top_menu(tree, owner.control))
                    == Some(previous)
                && tree
                    .hit_test_with(layer.root, point, input.hit_filter)
                    .is_some()
        }) {
            return true;
        }
        let source = input
            .event
            .pointer_id()
            .map_or(ChangeSource::Programmatic, PointerId::source);
        let next = tree
            .menu_bar_hit_test(surface, top.root, point, input.hit_filter)
            .and_then(|target| {
                let menu = self.context_menu_at(tree, target)?;
                (self.controls[menu].writable()
                    && !self.controls[menu].port.is_secret(input.store)
                    && self.menu_trigger_enabled(tree, menu, target)
                    && visible_menu_bounds(tree, surface, target)
                        .is_some_and(|bounds| bounds.contains(point[0], point[1])))
                .then_some((menu, target))
            });
        if let Some((menu, target)) = next
            && menu == previous
        {
            return self.invoke_context_menu(
                tree,
                input.store,
                surface,
                seat,
                source,
                target,
                Some(point),
            );
        }
        let after = next.map(|(menu, target)| MenuAfter::Context {
            menu,
            target,
            identity: tree.semantics_id(target),
            point,
        });
        for id in self.active_edits.iter().copied() {
            if let Behavior::Menus(menu) = &mut self.controls[id].behavior
                && let Some((_, close)) = &mut menu.completion
                && close.surface == surface
                && close.steps.last().is_some_and(|step| step.id == previous)
                && (matches!(close.after, Some(MenuAfter::Context { .. }))
                    || close.reason == ChangeReason::OutsidePress)
            {
                close.after = after;
                return true;
            }
        }
        self.close_menu(
            tree,
            input.store,
            previous,
            MenuClose {
                surface,
                seat,
                source,
                reason: ChangeReason::OutsidePress,
                after,
                ..MenuClose::default()
            },
        );
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke_context_menu(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        seat: SeatId,
        source: ChangeSource,
        target: NodeId,
        point: Option<[f32; 2]>,
    ) -> bool {
        let Some(id) = self.context_menu_at(tree, target) else {
            return false;
        };
        let open = self.open_menu_content(tree, id);
        if !self.owns(tree, store)
            || !(tree.can_interact_for_seat(surface, seat, target, Interaction::Activate)
                || open.is_some_and(|content| tree.layer_surface(content) == Some(surface))
                    && tree.can_interact_for_seat(surface, seat, target, Interaction::Restore)
                    && !tree
                        .semantic_flags(target)
                        .contains(fret_core::semantics::SemanticsFlags::DISABLED))
        {
            return false;
        }
        if !self.controls[id].writable()
            || self.controls[id].port.is_secret(store)
            || !self.menu_trigger_enabled(tree, id, target)
        {
            return false;
        }
        let Some(point) = point
            .filter(|point| point.iter().all(|value| value.is_finite()))
            .or_else(|| {
                let bounds = visible_menu_bounds(tree, surface, target)?;
                Some([
                    if rtl(tree, target) {
                        bounds.x + bounds.width
                    } else {
                        bounds.x
                    },
                    bounds.y + bounds.height,
                ])
            })
        else {
            return false;
        };
        if open.is_some() {
            let opening = MenuOpening {
                surface,
                seat,
                target,
                point: Some(point),
                context: tree
                    .capture_command_context(surface, seat, Some(target))
                    .map(Arc::new),
                focus: MenuInitialFocus::FirstEnabled,
                instant: false,
                hovered: false,
            };
            if let Some(child) = self.open_child_menu(tree, surface, id) {
                self.close_menu(
                    tree,
                    store,
                    child,
                    MenuClose {
                        surface,
                        seat,
                        source,
                        reason: ChangeReason::TriggerToggle,
                        after: Some(MenuAfter::Reposition {
                            menu: id,
                            opening,
                            identity: tree.semantics_id(target),
                        }),
                        ..MenuClose::default()
                    },
                );
                return true;
            }
            return self.reposition_context_menu(tree, id, opening);
        }
        self.open_menu(
            tree,
            store,
            id,
            MenuIntent {
                surface,
                target,
                seat,
                source,
                point: Some(point),
                open: true,
                completion: None,
                hover: None,
                focus: MenuInitialFocus::FirstEnabled,
                instant: false,
            },
        )
        .is_some()
    }

    fn reposition_context_menu(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        mut opening: MenuOpening,
    ) -> bool {
        let Some(content) = self.open_menu_content(tree, id) else {
            return false;
        };
        if tree.layer_surface(content) != Some(opening.surface)
            || !(tree.can_interact_for_seat(
                opening.surface,
                opening.seat,
                opening.target,
                Interaction::Activate,
            ) || tree.can_interact_for_seat(
                opening.surface,
                opening.seat,
                opening.target,
                Interaction::Restore,
            ))
        {
            return false;
        }
        let Behavior::Menus(menu) = &mut self.controls[id].behavior else {
            return false;
        };
        if menu.closing {
            return false;
        }
        let _ = tree.retire_layer(content);
        menu.open.retire();
        if opening.context.is_none() {
            opening.context = tree
                .capture_command_context(opening.surface, opening.seat, Some(opening.target))
                .map(Arc::new);
        }
        menu.opening = Some(opening);
        self.project(tree, id);
        self.open_menu_content(tree, id).is_some()
    }

    fn route_context_hold(&mut self, input: &mut RoutedInput<'_>) {
        let contact = match *input.event {
            InputEvent::WindowFocus(false) => None,
            _ => match input.pointer_contact() {
                Some(contact @ (_, PointerId::Touch(_))) => Some(contact),
                _ => return,
            },
        };
        let mut busy = false;
        self.timed.retain(|&id| {
            let Some(control) = self.controls.get_mut(id) else {
                return false;
            };
            let Behavior::Menus(menu) = &mut control.behavior else {
                return true;
            };
            let Some(hold) = menu.context_hold else {
                return true;
            };
            if hold.surface != input.surface {
                return true;
            }
            let cancel = match *input.event {
                InputEvent::PointerDown { .. } if input.pointer_device == hold.contact.0 => {
                    let same_mount = input.target.is_some_and(|target| {
                        input.tree.same_interaction_mount(hold.target, target)
                    });
                    busy |= same_mount;
                    same_mount
                }
                InputEvent::WindowFocus(false) => true,
                InputEvent::PointerMove { id, point, .. } if contact == Some(hold.contact) => {
                    (point[0] - hold.point[0]).hypot(point[1] - hold.point[1])
                        > input.tree.gesture_slop(id)
                }
                InputEvent::PointerUp { .. }
                | InputEvent::PointerLeave { .. }
                | InputEvent::PointerCancel { .. } => contact == Some(hold.contact),
                _ => false,
            };
            if cancel {
                menu.context_hold = None;
            }
            !cancel || menu.hover.is_some()
        });
        let InputEvent::PointerDown {
            button: PointerButton::Primary,
            point,
            ..
        } = *input.event
        else {
            return;
        };
        if busy || !point.iter().all(|value| value.is_finite()) {
            return;
        }
        if let (Some(contact @ (device, pointer)), Some(target)) = (contact, input.target)
            && input
                .tree
                .can_interact_in(input.surface, target, Interaction::Activate)
            && let Some(id) = self.context_menu_at(input.tree, target)
            && self.timed.insert(input.tree, id, self.controls[id].root)
            && let Behavior::Menus(menu) = &mut self.controls[id].behavior
            && menu.context_hold.is_none()
        {
            menu.context_hold = Some(ContextHold {
                surface: input.surface,
                contact,
                target,
                identity: input.tree.semantics_id(target),
                capture: input.tree.pointer_capture_for_device(device, pointer),
                point,
                remaining: CONTEXT_HOLD_DELAY,
            });
            input.tree.request_anim_frame(target);
        }
    }

    fn menu_bar_for(&self, tree: &UiTree, id: ControlId) -> Option<ControlId> {
        std::iter::successors(Some(id), |&id| {
            self.enclosing_menu(tree, self.controls[id].root)
        })
        .find(|&id| self.controls[id].spec.kind == ControlKind::MenuBar)
    }

    fn menu_bar_press(
        &self,
        tree: &UiTree,
        surface: NodeId,
        contact: PointerContact,
    ) -> Option<ControlId> {
        let press = self.menu_bar_presses.get(&(surface, contact))?;
        press
            .bar
            .filter(|_| tree.semantics_id(press.trigger) == press.identity)
    }

    fn capture_menu_panel(
        &mut self,
        tree: &mut UiTree,
        bar: Option<ControlId>,
        id: ControlId,
        content: NodeId,
        surface: NodeId,
        held: &[PointerContact],
    ) {
        let Behavior::Menus(popup) = &self.controls[id].behavior else {
            return;
        };
        let presentation = popup.presentation;
        let open = popup.open.presented;
        self.menu_bar_presses
            .retain(|&(root, contact @ (device, pointer)), press| {
                if root != surface || press.bar != bar || bar.is_none() && press.menu != id {
                    return true;
                }
                if tree.semantics_id(press.trigger) != press.identity {
                    return false;
                }
                let live = tree.pointer_capture_for_device(device, pointer);
                if open && press.menu == id && press.panel.is_none() && held.contains(&contact) {
                    let captured = if live.is_some_and(|capture| capture.target == press.capture) {
                        tree.transfer_pointer_capture_for_device(device, pointer, content)
                    } else {
                        live.is_none()
                            && tree.capture_pointer_for_device(
                                device,
                                PointerCapture {
                                    id: pointer,
                                    target: content,
                                    button: PointerButton::Primary,
                                    pointer_lock: false,
                                    cancel_on_escape: true,
                                },
                            )
                    };
                    if !captured {
                        let _ =
                            tree.release_pointer_capture_for_device(device, pointer, press.capture);
                        return false;
                    }
                    press.capture = content;
                    press.panel = Some((id, presentation));
                    return true;
                }
                live.is_some_and(|capture| capture.target == press.capture)
            });
    }

    fn route_menu_bar_press(&mut self, input: &mut RoutedInput<'_>) -> Option<bool> {
        if matches!(input.event, InputEvent::WindowFocus(false)) {
            self.menu_bar_presses
                .retain(|&(surface, _), _| surface != input.surface);
        }
        let contact @ (device, pointer) = input.pointer_contact()?;
        let gesture = (input.surface, contact);
        match *input.event {
            InputEvent::PointerDown {
                button: PointerButton::Primary,
                point,
                ..
            } if input.tree.pointer_hover_eligible(pointer) => {
                let (id, trigger) = self.target(input.tree, input.target?)?;
                let bar = self.enclosing_menu(input.tree, self.controls[id].root);
                if self.controls[id].spec.kind != ControlKind::Menu
                    || !self.controls[id].writable()
                    || self.controls[id].secret
                {
                    return None;
                }
                let eligible = match bar {
                    Some(bar) => self.controls[bar].spec.kind == ControlKind::MenuBar,
                    None => {
                        self.controls[id].spec.kind == ControlKind::Menu
                            && self.open_menu_content(input.tree, id).is_none()
                    }
                };
                if !eligible
                    || self.controls[id].part(TRIGGER) != Some(trigger)
                    || !input
                        .tree
                        .can_interact_in(input.surface, trigger, Interaction::Activate)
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
                    return None;
                }
                self.menu_bar_presses.insert(
                    gesture,
                    MenuBarPress {
                        bar,
                        menu: id,
                        trigger,
                        identity: input.tree.semantics_id(trigger),
                        capture: trigger,
                        panel: None,
                        origin: point,
                        armed: false,
                    },
                );
                self.activate_menus(
                    input.tree,
                    input.store,
                    input.surface,
                    id,
                    trigger,
                    input.event.seat(),
                    input.source(),
                    false,
                );
                Some(true)
            }
            InputEvent::PointerUp {
                point,
                button: PointerButton::Primary,
                ..
            } => {
                let press = self.menu_bar_presses.remove(&gesture)?;
                let armed = press.armed || press.moved(point);
                if input
                    .capture_before
                    .is_some_and(|capture| capture.target == press.capture)
                    && input.target == Some(press.capture)
                    && input.tree.semantics_id(press.trigger) == press.identity
                    && armed
                    && let Some((opened, generation)) = press.panel
                    && matches!(&self.controls[opened].behavior, Behavior::Menus(menu)
                        if menu.presentation == generation)
                    && let Some(hit) =
                        input
                            .tree
                            .hit_test_with(input.surface, point, input.hit_filter)
                    && let Some((panel, item)) = self.current_menu_item(input.tree, hit)
                    && release_allows_target(input.tree, point, item, input.hit_filter)
                    && self.top_menu(input.tree, panel) == Some(opened)
                {
                    let seat = input.event.seat();
                    let source = input.source();
                    if input.tree.can_interact_for_seat(
                        input.surface,
                        seat,
                        item,
                        Interaction::Activate,
                    ) {
                        let _ = input.tree.emit_cue(
                            item,
                            fret_core::input::CueTrigger::Click,
                            source,
                            seat,
                            point,
                        );
                        input.tree.with_input_origin(input.surface, seat, |tree| {
                            let _ = tree.trigger_for_seat(item, &EventKind::Click, source, seat);
                        });
                    }
                    self.handle(
                        input.tree,
                        input.store,
                        input.surface,
                        ControlInput {
                            target: item,
                            seat: input.event.seat(),
                            source: input.source(),
                            event: ControlEvent::Activate,
                        },
                    );
                }
                Some(true)
            }
            InputEvent::PointerCancel { .. } | InputEvent::PointerLeave { .. } => {
                if let Some(press) = self.menu_bar_presses.remove(&gesture) {
                    let _ = input.tree.release_pointer_capture_for_device(
                        device,
                        pointer,
                        press.capture,
                    );
                }
                None
            }
            _ => None,
        }
    }

    fn route_menu_typeahead(
        &mut self,
        input: &mut RoutedInput<'_>,
        popup: Option<ControlId>,
        target: NodeId,
        text: &str,
    ) -> bool {
        if let Some(popup) = popup.filter(|&id| {
            self.open_menu_content(input.tree, id).is_some()
                || self.controls[id].spec.kind == ControlKind::MenuBar
        }) {
            let items = self.menu_items(popup);
            let Behavior::Menus(menu) = &mut self.controls[popup].behavior else {
                return false;
            };
            let seat = input.event.seat();
            let index = menu
                .typeahead
                .iter()
                .position(|(surface, owner, _)| (*surface, *owner) == (input.surface, seat))
                .unwrap_or_else(|| {
                    let index = menu.typeahead.len();
                    menu.typeahead
                        .push((input.surface, seat, MenuSearch::default()));
                    index
                });
            let search = &mut menu.typeahead[index].2;
            let now = Typeahead::input_time(input.tree);
            let previous_key = search.key_text.take();
            if matches!(input.event, InputEvent::TextCommit(_))
                && previous_key.is_some_and(|(at, key)| {
                    now.saturating_sub(at) <= Duration::from_millis(50) && key == text
                })
            {
                return true;
            }
            if !search.buffer.push(now, text) {
                return false;
            }
            if matches!(input.event, InputEvent::KeyDown { .. }) {
                search.key_text = Some((now, text.into()));
            }
            let current = items.iter().position(|&node| node == target);
            if let Some(index) = search.buffer.find(items.len(), current, |index| {
                let node = items[index];
                if !input.tree.can_interact_for_seat(
                    input.surface,
                    seat,
                    node,
                    Interaction::Activate,
                ) {
                    return None;
                }
                input.tree.semantic_node(node)?.label
            }) {
                let _ = input
                    .tree
                    .set_focus_for_seat(input.surface, seat, items[index]);
            }
            return true;
        }
        false
    }

    fn bar_popup(&self, tree: &UiTree, bar: ControlId) -> Option<ControlId> {
        self.active_menu_child(tree, bar)
            .filter(|&id| self.open_menu_content(tree, id).is_some())
    }

    fn open_menu_content(&self, tree: &UiTree, id: ControlId) -> Option<NodeId> {
        let layer = self.controls.get(id)?.part(CONTENT)?;
        (tree.layers().contains(layer) && tree.eligibility(layer).is_focus_eligible())
            .then_some(layer)
    }

    pub(super) fn detached_menu(&self, tree: &UiTree, id: ControlId) -> bool {
        let Behavior::Menus(menu) = &self.controls[id].behavior else {
            return false;
        };
        menu.open.presented
            && menu
                .layer
                .is_some_and(|layer| !tree.layers().contains(layer))
    }

    fn switch_bar_menu(
        &mut self,
        input: &mut RoutedInput<'_>,
        bar: ControlId,
        previous: Option<ControlId>,
        next: NodeId,
    ) {
        let switch = MenuTarget {
            scope: MenuSwitchScope::Bar(bar),
            trigger: next,
            trigger_identity: input.tree.semantics_id(next),
            surface: input.surface,
            seat: input.event.seat(),
            source: input.source(),
            hover: None,
            focus: MenuInitialFocus::FirstEnabled,
            point: None,
        };
        if let Some(id) = previous {
            if self.controls[id].part(TRIGGER) == Some(next) {
                return;
            }
            self.close_for_menu_switch(input.tree, input.store, id, switch, None);
        } else {
            self.perform_menu_switch(input.tree, input.store, switch, false);
        }
    }

    fn close_for_menu_switch(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        switch: MenuTarget,
        contact: Option<PointerContact>,
    ) -> MenuCloseResult {
        self.close_menu(
            tree,
            store,
            id,
            MenuClose {
                surface: switch.surface,
                seat: switch.seat,
                source: switch.source,
                reason: ChangeReason::TriggerToggle,
                after: Some(MenuAfter::Switch {
                    target: Some(switch),
                    contact,
                }),
                ..MenuClose::default()
            },
        )
    }

    pub(super) fn finish_menu_switch(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        switch: MenuSwitch,
        _open: bool,
    ) {
        self.continue_menu_close(tree, store, switch.0);
    }

    fn perform_menu_switch(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        switch: MenuTarget,
        open: bool,
    ) {
        let MenuTarget {
            scope,
            trigger,
            trigger_identity,
            surface,
            seat,
            source,
            hover,
            focus,
            point,
        } = switch;
        let valid = match scope {
            MenuSwitchScope::Bar(bar) => {
                self.controls.contains_key(bar) && self.menu_items(bar).contains(&trigger)
            }
            MenuSwitchScope::Branch(parent) => {
                self.valid_menu_parent(tree, surface, parent)
                    && self.menu_items(parent.id).contains(&trigger)
            }
            MenuSwitchScope::Group { previous, next } => {
                self.same_menu_group(tree, previous, next)
                    && self.controls[next].part(TRIGGER) == Some(trigger)
                    && self.controls[next].writable()
            }
        };
        if !valid
            || tree.semantics_id(trigger) != trigger_identity
            || hover.is_some_and(|hover| !self.valid_menu_hover(tree, hover))
            || (hover.is_none() && !tree.set_focus_for_seat(surface, seat, trigger))
        {
            return;
        }
        if open
            && let Some(owner) = self.part_owner(trigger)
            && matches!(
                self.controls[owner.control].spec.kind,
                ControlKind::Menu | ControlKind::ContextMenu
            )
            && self.menu_trigger_enabled(tree, owner.control, trigger)
        {
            self.open_menu(
                tree,
                store,
                owner.control,
                MenuIntent {
                    surface,
                    target: trigger,
                    seat,
                    source,
                    point,
                    open: true,
                    completion: None,
                    hover,
                    focus,
                    instant: true,
                },
            );
        }
    }

    fn route_radial(&mut self, input: &mut RoutedInput<'_>) -> Option<bool> {
        let contact = input.pointer_contact();
        let released = match *input.event {
            InputEvent::PointerUp {
                id,
                button: PointerButton::Primary,
                ..
            } if !input.cleanup_only => input
                .capture_before
                .filter(|capture| capture.id == id && input.target == Some(capture.target)),
            _ => None,
        };
        let mut lost = SmallVec::<[_; 2]>::new();
        self.radials.retain(|&(device, pointer), id| {
            let keep = self.controls.get(*id).is_some_and(|control| {
                (contact == Some((device, pointer))
                    && released.is_some_and(|capture| capture.target == control.root))
                    || input
                        .tree
                        .pointer_capture_for_device(device, pointer)
                        .is_some_and(|capture| capture.target == control.root)
            });
            if !keep {
                lost.push(((device, pointer), *id));
            }
            keep
        });
        let lost_current = lost.iter().any(|(lost, _)| Some(*lost) == contact);
        for (lost, id) in lost {
            if let Some(control) = self.controls.get_mut(id)
                && let Behavior::Menus(menu) = &mut control.behavior
                && let Some((owner, surface)) = menu.pointer
                && owner == lost
            {
                menu.pointer = None;
                self.clear_radial_aim(input.tree, id, surface, SeatId::PRIMARY);
            }
        }
        match *input.event {
            InputEvent::Cancel { seat, .. } => {
                return self
                    .clear_radial_surface(input.tree, input.surface, Some(seat))
                    .then_some(true);
            }
            InputEvent::WindowFocus(false) => {
                self.clear_radial_surface(input.tree, input.surface, None);
                return None;
            }
            _ if lost_current => return Some(true),
            _ if input.cleanup_only
                && !matches!(
                    input.event,
                    InputEvent::PointerCancel { .. } | InputEvent::PointerLeave { .. }
                ) =>
            {
                return None;
            }
            _ => {}
        }
        let Some(contact @ (device, pointer)) = contact else {
            if let Some((id, _)) = input.before.and_then(|node| self.target(input.tree, node))
                && self.controls[id].spec.kind == ControlKind::RadialMenu
            {
                let seat = input.event.seat();
                if input.key() == Some(KeyCode::Escape) {
                    self.clear_radial_aim(input.tree, id, input.surface, seat);
                    return Some(true);
                }
                if let Some(KeyCode::Arrow(direction)) = input.key()
                    && input.tree.input_control_key().is_some()
                {
                    let vector = match direction {
                        NavDirection::Left => [-1.0, 0.0],
                        NavDirection::Right => [1.0, 0.0],
                        NavDirection::Up => [0.0, -1.0],
                        NavDirection::Down => [0.0, 1.0],
                        NavDirection::UpLeft => [-1.0, -1.0],
                        NavDirection::UpRight => [1.0, -1.0],
                        NavDirection::DownLeft => [-1.0, 1.0],
                        NavDirection::DownRight => [1.0, 1.0],
                    };
                    self.aim_radial_menu(input.tree, input.surface, seat, id, vector, 0.0);
                    return Some(true);
                }
            }
            return None;
        };
        let id = self.radials.get(&contact).copied().or_else(|| {
            let (id, _) = self.target(input.tree, input.target?)?;
            (self.controls.get(id)?.spec.kind == ControlKind::RadialMenu).then_some(id)
        })?;
        let control = self.controls.get(id)?;
        let Behavior::Menus(menu) = &control.behavior else {
            return None;
        };
        let root = control.root;
        let surface = input.surface;
        let seat = input.event.seat();
        let release = matches!(
            input.event,
            InputEvent::PointerUp {
                button: PointerButton::Primary,
                ..
            }
        );
        if menu
            .pointer
            .is_some_and(|(_, owner_surface)| owner_surface != surface)
        {
            return None;
        }
        let session = Some((contact, surface));
        let point = match input.event {
            InputEvent::PointerDown {
                button: PointerButton::Primary,
                point,
                ..
            } if menu.pointer.is_none() => {
                let capture = PointerCapture {
                    id: pointer,
                    target: root,
                    button: PointerButton::Primary,
                    pointer_lock: false,
                    cancel_on_escape: true,
                };
                if menu.confirm_radius.is_some() {
                    let gesture = input.tree.pointer_gesture_for_device(
                        surface,
                        device,
                        pointer,
                        capture.button,
                    )?;
                    let candidate = self
                        .register_control_gesture(
                            input.tree,
                            gesture,
                            id,
                            root,
                            GestureSpec::FreeDrag { slop: 0.0 },
                            true,
                        )
                        .ok()?;
                    if !input.tree.capture_gesture_edit_pointer(
                        gesture,
                        candidate,
                        capture,
                        PointerLockCursor::Visible,
                    ) {
                        input.tree.cancel_gesture_candidate(gesture, candidate);
                        return None;
                    }
                } else if !input.tree.capture_controller_edit_pointer_for_device(
                    device,
                    capture,
                    PointerLockCursor::Visible,
                ) {
                    return None;
                }
                if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
                    menu.pointer = session;
                }
                self.radials.insert(contact, id);
                Some(*point)
            }
            InputEvent::PointerMove { point, .. } if menu.pointer == session => Some(*point),
            InputEvent::PointerUp {
                button: PointerButton::Primary,
                point,
                ..
            } if menu.pointer == session => Some(*point),
            InputEvent::PointerCancel { .. } | InputEvent::PointerLeave { .. }
                if menu.pointer == session =>
            {
                None
            }
            _ => return None,
        };
        let control = &self.controls[id];
        let Behavior::Menus(menu) = &control.behavior else {
            return None;
        };
        let vector = point.and_then(|point| {
            let bounds = input.tree.bounds(root)?;
            let point = input.tree.layout_point(root, point).unwrap_or(point);
            Some([
                point[0] - (bounds.x + bounds.width * 0.5),
                point[1] - (bounds.y + bounds.height * 0.5),
            ])
        });
        let sector_at = |filter: Option<&HitFilter<'_>>| {
            std::iter::successors(input.tree.hit_test_with(surface, point?, filter), |&node| {
                input.tree.parent(node)
            })
            .take_while(|&node| node != root)
            .find(|node| control.keys.contains_key(node))
        };
        let explicit = release.then(|| sector_at(input.hit_filter)).flatten();
        let filtered_sector = release
            && input.hit_filter.is_some()
            && explicit.is_none()
            && sector_at(None).is_some();
        let chosen = explicit
            .or_else(|| {
                if filtered_sector {
                    return None;
                }
                vector.and_then(|vector| {
                    menu.aim_sector(input.tree, control, surface, seat, vector, menu.deadzone)
                })
            })
            .filter(|&target| {
                (!release
                    || point.is_some_and(|point| {
                        release_allows_target(input.tree, point, target, input.hit_filter)
                    }))
                    && input.tree.can_interact_for_seat(
                        surface,
                        seat,
                        target,
                        Interaction::Activate,
                    )
            });
        let confirmed = input.physical_pointer
            && matches!(input.event, InputEvent::PointerMove { .. })
            && menu
                .confirm_radius
                .zip(vector)
                .is_some_and(|(radius, [x, y])| x.hypot(y) > radius)
            && input
                .tree
                .pointer_gesture_for_device(surface, device, pointer, PointerButton::Primary)
                .and_then(|gesture| input.tree.gesture_arena().sequence(gesture))
                .is_some_and(|sequence| sequence.max_excursion > 0.0)
            && chosen.is_some_and(|target| {
                point.is_some_and(|point| {
                    release_allows_target(input.tree, point, target, input.hit_filter)
                }) && input
                    .tree
                    .can_interact_for_seat(surface, seat, target, Interaction::Edit)
            })
            && control.writable()
            && !control.port.is_secret(input.store);
        let terminal = release || confirmed;
        let active = chosen
            .filter(|_| !terminal)
            .and_then(|node| radial_aim(input.tree, &control.keys, surface, seat, node));
        if (terminal || point.is_none())
            && let Behavior::Menus(menu) = &mut self.controls[id].behavior
        {
            menu.pointer = None;
            self.radials.remove(&contact);
            let _ = input
                .tree
                .release_pointer_capture_for_device(device, pointer, root);
        }
        self.set_radial_aim(input.tree, id, surface, seat, active);
        if terminal && let Some(target) = chosen {
            let _ = self.activate_menus(
                input.tree,
                input.store,
                input.surface,
                id,
                target,
                seat,
                pointer.source(),
                false,
            );
        }
        Some(true)
    }

    /// Updates a radial menu from a caller-supplied stick direction and magnitude.
    #[allow(clippy::too_many_arguments)]
    pub fn aim_radial_menu(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: SeatId,
        id: ControlId,
        direction: [f32; 2],
        deadzone: f32,
    ) -> Option<NodeId> {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return None;
        }
        let control = self.controls.get(id)?;
        let Behavior::Menus(menu) = &control.behavior else {
            return None;
        };
        if menu.kind != ControlKind::RadialMenu
            || !tree.can_interact_for_seat(surface, seat, control.root, Interaction::Activate)
        {
            return None;
        }
        let active = menu
            .aim_sector(tree, control, surface, seat, direction, deadzone.max(0.0))
            .filter(|&node| tree.can_interact_for_seat(surface, seat, node, Interaction::Activate));
        let aim = active.and_then(|node| radial_aim(tree, &control.keys, surface, seat, node));
        self.set_radial_aim(tree, id, surface, seat, aim);
        active
    }

    /// Clears one seat's aim without affecting another seat's selection.
    pub fn clear_radial_aim(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        surface: NodeId,
        seat: SeatId,
    ) {
        self.set_radial_aim(tree, id, surface, seat, None);
    }

    /// Clears all seats' aims on this radial menu's surface.
    pub fn clear_radial_aims(&mut self, tree: &mut UiTree, id: ControlId, surface: NodeId) {
        let seats: SmallVec<[_; 2]> = self
            .controls
            .get(id)
            .into_iter()
            .flat_map(|control| match &control.behavior {
                Behavior::Menus(menu) => menu.aims.as_slice(),
                _ => &[],
            })
            .filter_map(|aim| (aim.surface == surface).then_some(aim.seat))
            .collect();
        for seat in seats {
            self.clear_radial_aim(tree, id, surface, seat);
        }
    }

    fn clear_radial_surface(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: Option<SeatId>,
    ) -> bool {
        let keys: SmallVec<[_; 2]> = self
            .radial_aims
            .keys()
            .copied()
            .filter(|&(root, owner)| root == surface && seat.is_none_or(|seat| seat == owner))
            .collect();
        for &key @ (_, seat) in &keys {
            for id in self.radial_aims.remove(&key).unwrap_or_default() {
                self.clear_radial_aim(tree, id, surface, seat);
            }
        }
        !keys.is_empty()
    }

    fn set_radial_aim(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        surface: NodeId,
        seat: SeatId,
        aim: Option<RadialAim>,
    ) {
        if self.owner.is_some_and(|owner| owner.0 == tree.id())
            && let Some(control) = self.controls.get_mut(id)
            && let Behavior::Menus(menu) = &mut control.behavior
        {
            let key = (surface, seat);
            if aim.is_some() {
                let active = self.radial_aims.entry(key).or_default();
                if !active.contains(&id) {
                    active.push(id);
                }
            } else if let Some(active) = self.radial_aims.get_mut(&key) {
                active.retain(|owner| *owner != id);
                if active.is_empty() {
                    self.radial_aims.remove(&key);
                }
            }
            menu.set_radial_target(surface, seat, aim);
            self.project(tree, id);
        }
    }
}

#[derive(Debug)]
struct RadialAim {
    surface: NodeId,
    seat: SeatId,
    node: NodeId,
    identity: u64,
    key: SmolStr,
}

fn radial_aim(
    tree: &UiTree,
    keys: &rustc_hash::FxHashMap<NodeId, SmolStr>,
    surface: NodeId,
    seat: SeatId,
    node: NodeId,
) -> Option<RadialAim> {
    Some(RadialAim {
        surface,
        seat,
        node,
        identity: tree.semantics_id(node),
        key: keys.get(&node)?.clone(),
    })
}

fn radial_index(
    angle: f32,
    start: f32,
    distance: f32,
    deadzone: f32,
    count: usize,
    previous: Option<usize>,
) -> Option<usize> {
    if count == 0 || distance <= deadzone || !distance.is_finite() || !angle.is_finite() {
        return None;
    }
    let width = TAU / count as f32;
    let angle = (angle - start).rem_euclid(TAU);
    let hysteresis = 4.0_f32.to_radians().min(width * 0.25);
    if let Some(previous) = previous {
        let offset = (angle - previous as f32 * width).abs();
        if offset.min(TAU - offset) <= width * 0.5 + hysteresis {
            return Some(previous);
        }
    }
    Some(((angle / width + 0.5).floor() as usize) % count)
}

struct MenuIntent {
    surface: NodeId,
    target: NodeId,
    seat: SeatId,
    source: ChangeSource,
    point: Option<[f32; 2]>,
    open: bool,
    completion: Option<MenuClose>,
    hover: Option<MenuHover>,
    focus: MenuInitialFocus,
    instant: bool,
}

#[derive(Clone, Copy, Debug, Default)]
enum MenuInitialFocus {
    #[default]
    FirstEnabled,
    LastEnabled,
    None,
}

impl MenuInitialFocus {
    fn apply(self, tree: &mut UiTree, surface: NodeId, seat: SeatId, items: &[NodeId]) {
        if matches!(self, Self::None) {
            return;
        }
        let last = matches!(self, Self::LastEnabled);
        let ordered = || {
            (0..items.len()).map(|index| items[if last { items.len() - 1 - index } else { index }])
        };
        for include_disabled in [false, true] {
            for item in ordered() {
                if (include_disabled || !tree.semantic_flags(item).contains(F::DISABLED))
                    && tree.set_focus_for_seat(surface, seat, item)
                {
                    return;
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct MenuSelection {
    id: ControlId,
    presentation: u64,
    surface: NodeId,
    seat: SeatId,
    source: ChangeSource,
}

#[derive(Debug)]
struct PendingMenuOpen {
    key: EditKey,
    parent: Option<MenuLayer>,
    owner: Option<(ControlId, u64)>,
    hover: Option<MenuHover>,
}

#[derive(Debug, Default)]
struct MenuClose {
    steps: SmallVec<[MenuLayer; 4]>,
    settled: usize,
    delegated: SmallVec<[(MenuLayer, DismissIntent); 1]>,
    surface: NodeId,
    seat: SeatId,
    source: ChangeSource,
    reason: ChangeReason,
    dismiss: Option<DismissIntent>,
    focus_intent_revision: u64,
    after: Option<MenuAfter>,
}

enum MenuCloseResult {
    Ignored,
    Handled,
    Edited(EditKey),
}

impl MenuCloseResult {
    fn handled(&self) -> bool {
        !matches!(self, Self::Ignored)
    }

    fn edit(self) -> Option<EditKey> {
        match self {
            Self::Edited(key) => Some(key),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct MenuLayer {
    id: ControlId,
    root: NodeId,
    generation: u64,
    presentation: u64,
    parent: Option<(ControlId, u64)>,
}

#[derive(Clone, Copy, Debug)]
struct MenuTab {
    trigger: Option<(NodeId, u64)>,
    bar: Option<ControlId>,
    backwards: bool,
    focus_revision: u64,
    intent_revision: u64,
}

impl MenuTab {
    fn live_trigger(self, tree: &UiTree) -> Option<NodeId> {
        let (node, identity) = self.trigger?;
        (tree.kind(node).is_some()
            && tree.semantics_id(node) == identity
            && !tree
                .semantic_flags(node)
                .intersects(F::DISABLED | F::HIDDEN))
        .then_some(node)
    }
}

#[derive(Debug)]
enum MenuAfter {
    FocusHovered(MenuHover),
    Switch {
        target: Option<MenuTarget>,
        contact: Option<PointerContact>,
    },
    Tab(MenuTab),
    Reposition {
        menu: ControlId,
        opening: MenuOpening,
        identity: u64,
    },
    Context {
        menu: ControlId,
        target: NodeId,
        identity: u64,
        point: [f32; 2],
    },
}

fn release_allows_target(
    tree: &UiTree,
    point: [f32; 2],
    node: NodeId,
    filter: Option<&HitFilter<'_>>,
) -> bool {
    filter.is_none_or(|filter| {
        tree.layout_point(node, point)
            .zip(tree.bounds(node))
            .is_some_and(|(point, bounds)| filter(node, [point[0] - bounds.x, point[1] - bounds.y]))
    })
}

#[derive(Clone, Copy, Debug)]
enum MenuSwitchScope {
    Bar(ControlId),
    Branch(MenuLayer),
    Group {
        previous: ControlId,
        next: ControlId,
    },
}

#[derive(Clone, Copy, Debug)]
struct MenuHover {
    surface: NodeId,
    contact: PointerContact,
    target: NodeId,
    identity: u64,
    parent: MenuLayer,
    remaining: Duration,
}

#[derive(Clone, Copy, Debug)]
struct MenuLeave {
    surface: NodeId,
    contact: PointerContact,
    presentation: u64,
    remaining: Duration,
}

#[derive(Clone, Copy, Debug)]
struct ContextHold {
    surface: NodeId,
    contact: PointerContact,
    target: NodeId,
    identity: u64,
    capture: Option<PointerCapture>,
    point: [f32; 2],
    remaining: Duration,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MenuBarPress {
    bar: Option<ControlId>,
    menu: ControlId,
    trigger: NodeId,
    identity: u64,
    capture: NodeId,
    panel: Option<(ControlId, u64)>,
    origin: [f32; 2],
    armed: bool,
}

impl MenuBarPress {
    fn moved(&self, point: [f32; 2]) -> bool {
        (point[0] - self.origin[0]).hypot(point[1] - self.origin[1]) >= 5.0
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MenuPointerFocus {
    surface: NodeId,
    contact: PointerContact,
    hit: Option<NodeId>,
    focus_revision: u64,
}

#[derive(Debug, Default)]
struct MenuSearch {
    buffer: Typeahead,
    key_text: Option<(Duration, SmolStr)>,
}

fn visible_menu_bounds(
    tree: &UiTree,
    surface: NodeId,
    target: NodeId,
) -> Option<fret_render::Rect> {
    let mut bounds = tree.visual_bounds(target)?;
    for ancestor in
        std::iter::successors(tree.parent(target), |&node| tree.parent(node)).chain([surface])
    {
        let axes = if ancestor == surface {
            [true, true]
        } else {
            tree.clip_axes(ancestor)
        };
        if !axes[0] && !axes[1] {
            continue;
        }
        let clip = tree.visual_bounds(ancestor)?;
        if axes[0] {
            let right = (bounds.x + bounds.width).min(clip.x + clip.width);
            bounds.x = bounds.x.max(clip.x);
            bounds.width = right - bounds.x;
        }
        if axes[1] {
            let bottom = (bounds.y + bounds.height).min(clip.y + clip.height);
            bounds.y = bounds.y.max(clip.y);
            bounds.height = bottom - bounds.y;
        }
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return None;
        }
    }
    Some(bounds)
}

fn menu_scope_eligible(tree: &UiTree, target: NodeId, scope: NodeId) -> bool {
    for node in std::iter::successors(Some(target), |&node| tree.parent(node)) {
        if !tree.eligibility(node).is_focus_eligible() {
            return false;
        }
        if node == scope {
            return true;
        }
    }
    false
}

#[derive(Debug)]
pub(super) struct MenuSwitch(MenuClose);

#[derive(Debug)]
struct MenuTarget {
    scope: MenuSwitchScope,
    trigger: NodeId,
    trigger_identity: u64,
    surface: NodeId,
    seat: SeatId,
    source: ChangeSource,
    hover: Option<MenuHover>,
    focus: MenuInitialFocus,
    point: Option<[f32; 2]>,
}

#[cfg(test)]
mod tests {
    use fret_core::{
        EditMode, UiAction,
        layout::{LayoutPass, ViewportMetrics},
    };
    use fret_data::{WriterAuthority, parse_blueprint, patch::MountOptions};

    use super::*;
    use crate::{CONTROL_TAGS, WriteOutcome};

    #[test]
    fn radio_loser_settles_through_its_writer_authority() {
        let module = parse_blueprint(
            r#"
            @fret(1)
            struct Row { id: Int; checked: Bool }
            extern host_checked: Bool = "host_checked"
            extern next_checked: Bool = "next_checked"
            extern initial_rows: List<Row> = "initial_rows"
            template Main {
                state rows: List<Row> = initial_rows
                state mounted_checked: Bool = false
                menu {
                    box @part(trigger) { key: "trigger"; width: 100px; height: 32px }
                    col @part(content) {
                        menu_item_radio &host @part(entry) {
                            key: "host"; value <=> host_checked; height: 24px
                        }
                        for row in (rows) key (row.id) {
                            menu_item_radio &projected @part(entry) {
                                key: "projected"; value <=> row.checked; height: 24px
                            }
                        }
                        menu_item_radio &local @part(entry) { key: "local"; height: 24px }
                        menu_item_radio &next @part(entry) {
                            key: "next"; value <=> next_checked; height: 24px
                        }
                        menu_item_radio &mounted @part(entry) {
                            key: "mounted"; value <=> mounted_checked; height: 24px
                        }
                    }
                }
            }
            "#,
        )
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap();
        let row_model = |checked| {
            let row = UiValue::Object(Arc::new(
                [
                    ("id".into(), UiValue::I64(1)),
                    ("checked".into(), UiValue::Bool(checked)),
                ]
                .into_iter()
                .collect(),
            ));
            UiValue::List([row].into())
        };

        for (loser_name, winner_name, transactional, compatible) in [
            ("host", "local", false, true),
            ("host", "next", false, true),
            ("projected", "local", true, true),
            ("projected", "local", false, true),
            ("projected", "mounted", false, true),
            ("host", "mounted", false, false),
            ("projected", "mounted", true, false),
        ] {
            let projected = loser_name == "projected";
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let host = store.path("host_checked");
            let next = store.path("next_checked");
            let seed = store.path("initial_rows");
            assert!(store.set(host, UiValue::Bool(!projected)));
            assert!(store.set(next, UiValue::Bool(false)));
            assert!(store.set(seed, row_model(projected)));
            let mut mount = module
                .mount(
                    &mut tree,
                    &mut store,
                    "Main",
                    MountOptions {
                        track_changes: true,
                        ..Default::default()
                    },
                )
                .unwrap();
            let surface = mount.root();
            let rows = mount.local_path(mount.root_instance(), "rows").unwrap();
            let mut base = BaseRuntime::default();
            if transactional {
                assert!(store.register_transactional_row_source(&mount, rows));
            }
            base.attach(&mut tree, &mut store, &mount).unwrap();
            let [trigger, loser, winner] = ["trigger", loser_name, winner_name]
                .map(|name| tree.find_by_key(surface, name).unwrap());
            let loser_id = base.control(loser).unwrap();
            let winner_id = base.control(winner).unwrap();
            let occupant = tree.occupant_id(loser).unwrap();
            let path = mount.write_binding(loser, "value").unwrap().path;
            let backing = if projected { rows } else { host };
            let original = store.get(backing).unwrap().clone();
            assert_eq!(store.get(path), Some(&UiValue::Bool(true)));
            assert_eq!(
                base.state(loser_id).unwrap().accepted_value(),
                &UiValue::Bool(true)
            );

            let activate =
                |base: &mut BaseRuntime, tree: &mut UiTree, store: &mut DataStore, target| {
                    base.handle(
                        tree,
                        store,
                        surface,
                        ControlInput {
                            target,
                            seat: SeatId::PRIMARY,
                            source: ChangeSource::Keyboard,
                            event: ControlEvent::Activate,
                        },
                    )
                };
            tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 160.0])));
            activate(&mut base, &mut tree, &mut store, trigger).unwrap();
            tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 160.0])));
            base.sync_layout(&mut tree);
            base.take_delta();
            let key = activate(&mut base, &mut tree, &mut store, winner);
            if !compatible {
                assert!(key.is_none());
                let batch = store.publish_frame(&mut tree, [&mut mount]).unwrap();
                assert!(batch.actions.is_empty() && batch.settlements.is_empty());
                let mounted = mount.write_binding(winner, "value").unwrap().path;
                assert_eq!(store.get(mounted), Some(&UiValue::Bool(false)));
                assert_eq!(store.get(backing), Some(&original));
                for id in [loser_id, winner_id] {
                    assert!(base.state(id).unwrap().edit_key().is_none());
                }
                assert!(tree.pseudo_state(loser).contains(P::CHECKED));
                assert!(!tree.pseudo_state(winner).contains(P::CHECKED));
                continue;
            }
            let key = key.unwrap();

            if projected && !transactional {
                let batch = store.publish_frame(&mut tree, [&mut mount]).unwrap();
                assert!(batch.actions.is_empty());
                assert_eq!(
                    batch.settlements.len(),
                    if winner_name == "mounted" { 2 } else { 1 }
                );
                assert!(batch.settlements.iter().all(|settlement| {
                    settlement.tx.0 == key.tx
                        && matches!(
                            settlement.outcome,
                            fret_data::frame::SettlementOutcome::Applied { .. }
                        )
                }));
                base.flush(&mut tree, &mut store, &mut mount).unwrap();
                assert_eq!(store.get(rows), Some(&row_model(false)));
            } else {
                let writer = if projected {
                    WriterAuthority::ProjectedHostPath {
                        local: path,
                        host: rows,
                    }
                } else {
                    WriterAuthority::HostPath(path)
                };
                let (routed, actions): (Vec<_>, Vec<_>) = store
                    .publish_frame(&mut tree, [&mut mount])
                    .unwrap()
                    .actions
                    .into_iter()
                    .partition(|published| {
                        published.occupant == Some(occupant) && published.writer == Some(writer)
                    });
                let [begin, commit] = routed.as_slice() else {
                    panic!("expected the loser's Begin and Commit, got {routed:?} and {actions:?}");
                };
                let loser_key = base.edit_key_for_action(&commit.action).unwrap();
                assert_eq!(loser_key.control, loser_id);
                assert_eq!(loser_key.tx, key.tx);
                for (published, phase, checked) in [
                    (begin, EditPhase::Begin, true),
                    (commit, EditPhase::Commit, false),
                ] {
                    let mode = EditMode::Absolute(UiValue::Bool(checked));
                    assert!(matches!(&published.action, UiAction::SetPath {
                        source, path: action_path, phase: action_phase, mode: edit_mode, ..
                    } if (*source, *action_path, *action_phase, edit_mode) == (loser, path, phase, &mode)));
                    let edit = published.edit.as_ref().unwrap();
                    assert_eq!(edit.mode, mode);
                    assert_eq!(edit.phase, phase);
                    assert_eq!(edit.tx.0, key.tx);
                    assert_eq!(edit.reason, ChangeReason::TriggerToggle);
                }
                assert_eq!(store.get(backing), Some(&original));
                assert_eq!(store.get(path), Some(&UiValue::Bool(true)));
                if winner_name == "next" {
                    assert!(actions.iter().any(|published| {
                        matches!(&published.action, UiAction::SetPath {
                            path, phase: EditPhase::Commit, mode: EditMode::Absolute(UiValue::Bool(true)), ..
                        } if *path == next && base.edit_key_for_action(&published.action) == Some(key))
                    }));
                    let revision = store.revision(next).unwrap() + 1;
                    assert!(base.acknowledge_write(
                        &mut tree,
                        &mut store,
                        key,
                        WriteOutcome::Accepted {
                            canonical: UiValue::Bool(true),
                            revision
                        }
                    ));
                }
                assert_eq!(
                    base.state(loser_id).unwrap().accepted_value(),
                    &UiValue::Bool(true)
                );
                assert_eq!(
                    base.state(winner_id).unwrap().accepted_value(),
                    &UiValue::Bool(false)
                );
                assert!(base.take_delta().ports.is_empty());

                let revision = store.revision(path).unwrap() + 1;
                assert!(base.acknowledge_write(
                    &mut tree,
                    &mut store,
                    loser_key,
                    WriteOutcome::Accepted {
                        canonical: UiValue::Bool(false),
                        revision
                    }
                ));
                assert_eq!(base.state(loser_id).unwrap().edit_key(), None);
                assert_eq!(base.state(loser_id).unwrap().revision(), revision);
                assert_eq!(store.get(backing), Some(&original));
                let accepted = if projected {
                    row_model(false)
                } else {
                    UiValue::Bool(false)
                };
                assert!(store.set(backing, accepted));
                if winner_name == "next" {
                    assert!(store.set(next, UiValue::Bool(true)));
                }
            }
            assert!(matches!(base.take_delta().ports.as_slice(), [
                PortDelta::ValueChanged { control: cleared, current: UiValue::Bool(false), .. },
                PortDelta::ValueChanged { control: selected, current: UiValue::Bool(true), .. },
            ] if (*cleared, *selected) == (loser_id, winner_id)));

            base.flush(&mut tree, &mut store, &mut mount).unwrap();
            assert_eq!(store.get(path), Some(&UiValue::Bool(false)));
            assert!(!tree.pseudo_state(loser).contains(P::CHECKED));
            assert!(tree.pseudo_state(winner).contains(P::CHECKED));
            assert!(
                store
                    .publish_frame(&mut tree, [&mut mount])
                    .unwrap()
                    .actions
                    .is_empty()
            );
        }
    }
}
