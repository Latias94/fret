use std::{f32::consts::TAU, sync::Arc};

use fret_core::{
    ChangeSource, CommandContext, FocusMode, InputEvent, NodeId, PointerId, PseudoState as P,
    SeatId, UiTree,
    behaviors::{Interaction, Layer, LayerKind, Placement, PlacementSide, PlacementTarget},
    input::{ControlKeys, HitFilter, KeyCode, NavDirection, PointerButton, PointerCapture},
    semantics::{HasPopup, Orientation, SemanticsActions as A, SemanticsRole as R},
};
use fret_data::{
    DataStore, SandboxTags, UiValue,
    schema::{PropSpec, PropType},
};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{BaseRuntime, RoutedInput, next_roving, rtl};
use crate::{
    ControlEvent, ControlId, ControlInput, ControlKind, ControlPartSpec, ControlPortSpec,
    ControlProjector, ControlSpec, ControlState, DismissAttempt, EditKey, OverlayOpenState,
    PartCardinality as Count, PartId, PortKind, Typeahead,
    controls::{Behavior, drag_number::scalar},
    projector::{Projection, activation},
    registry::{CONTENT, ITEM, TRIGGER, action_port, project, schema_parts, value_ports},
};

const OPEN: ControlPortSpec = ControlPortSpec {
    name: "open",
    default_prop: Some("default-open"),
    request_action: Some("open-change"),
    kind: PortKind::Bool,
};
const CHECKED: ControlPortSpec = ControlPortSpec::value(PortKind::Bool);
const RADIAL_VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::String);
const ENTRY: PartId = PartId("entry");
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
const MENU_KEYS: ControlKeys = ControlKeys::VERTICAL
    .union(ControlKeys::HORIZONTAL)
    .union(ControlKeys::EDGES)
    .union(Typeahead::KEYS);
const BAR_KEYS: ControlKeys = ControlKeys::HORIZONTAL
    .union(ControlKeys::VERTICAL)
    .union(ControlKeys::EDGES);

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
    visual_outputs: OPEN_STATE,
    parked_input_keepalive: false,
    properties: &[
        OPEN.value_properties()[0],
        OPEN.value_properties()[1],
        PropSpec::new("menu-group", PropType::Text),
    ],
    projections: &[
        project(None, R::Box, P::INVALID, OPEN_STATE),
        project(
            Some(TRIGGER),
            R::Button,
            P::OPEN.union(P::INVALID),
            OPEN_STATE,
        ),
        project(Some(CONTENT), R::Menu, P::empty(), OPEN_STATE),
        project(Some(ITEM), R::MenuItem, P::empty(), ITEM_STATE),
    ],
};
pub(crate) const CONTEXT_MENU: ControlSpec = ControlSpec {
    tag: "context_menu",
    kind: ControlKind::ContextMenu,
    focus_owner: Some(ITEM),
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
    properties: &[],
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
    properties: &CHECKED.value_properties(),
    projections: &[project(
        None,
        R::MenuItemCheckBox,
        P::CHECKED.union(P::INVALID),
        ITEM_STATE,
    )],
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
    ],
    projections: &[project(
        None,
        R::MenuItemRadio,
        P::CHECKED.union(P::INVALID),
        ITEM_STATE,
    )],
    ..MENU_ITEM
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
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct RadioGroupId {
    scope: NodeId,
    name: SmolStr,
}

#[derive(Debug, Default)]
pub(super) struct RadioGroup {
    members: SmallVec<[ControlId; 4]>,
    selected: Option<ControlId>,
}

#[derive(Debug)]
pub(crate) struct Menus {
    kind: ControlKind,
    open: OverlayOpenState,
    layer: Option<NodeId>,
    completion: Option<(EditKey, MenuCompletion)>,
    opening: Option<MenuOpening>,
    group: SmolStr,
    radio_group: Option<RadioGroupId>,
    radio_value: bool,
    radio_selected: bool,
    deadzone: f32,
    start_angle: f32,
    active: Option<NodeId>,
    pointer: Option<PointerId>,
    tab_stop: Option<NodeId>,
    typeahead: Typeahead,
}

impl Menus {
    pub(crate) fn new(kind: ControlKind) -> Self {
        Self {
            kind,
            open: OverlayOpenState::default(),
            layer: None,
            completion: None,
            opening: None,
            group: SmolStr::default(),
            radio_group: None,
            radio_value: false,
            radio_selected: false,
            deadzone: 12.0,
            start_angle: 0.0,
            active: None,
            pointer: None,
            tab_stop: None,
            typeahead: Typeahead::default(),
        }
    }

    pub(crate) fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        self.group = prop(if self.popup() { "menu-group" } else { "group" })
            .as_str()
            .map(SmolStr::new)
            .unwrap_or_default();
        self.deadzone = scalar(&prop("deadzone"))
            .unwrap_or(12.0)
            .clamp(0.0, f64::from(f32::MAX)) as f32;
        self.start_angle = scalar(&prop("start-angle"))
            .unwrap_or(0.0)
            .rem_euclid(360.0)
            .to_radians() as f32;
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
        let disabled = |node| tree.pseudo_state(node).contains(P::DISABLED);
        let mut root = Projection {
            pseudo: control.projected_state(),
            ..Default::default()
        };
        if is_entry {
            let checked = if self.kind == ControlKind::MenuItemRadio {
                self.radio_selected
            } else {
                control.accepted == UiValue::Bool(true)
            };
            root.pseudo.set(P::CHECKED, checked);
            root.state = self
                .checkable()
                .then_some(if checked { "checked" } else { "unchecked" });
            if !disabled(control.root) && control.writable() {
                root.semantics.actions = A::ACTIVATE;
            }
            root.semantics.focus_when_disabled = true;
            activation(tree, control.root, FocusMode::Click, MENU_KEYS);
        } else if self.kind == ControlKind::MenuBar {
            root.semantics.orientation = Some(Orientation::Horizontal);
        } else if self.kind == ControlKind::RadialMenu {
            root.semantics.active_descendant = self.active;
            activation(tree, control.root, FocusMode::All, BAR_KEYS);
        }
        projector.project(tree, control.spec, control.root, None, root);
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
            if control.writable() {
                entry.semantics.actions = A::ACTIVATE;
            }
            activation(
                tree,
                trigger,
                self.tab_stop.map_or(FocusMode::All, |stop| {
                    if stop == trigger {
                        FocusMode::All
                    } else {
                        FocusMode::Click
                    }
                }),
                BAR_KEYS | Typeahead::KEYS,
            );
            projector.project(tree, control.spec, trigger, Some(TRIGGER), entry);
        }
        if let Some(content) = control.part(CONTENT) {
            projector.project(
                tree,
                control.spec,
                content,
                Some(CONTENT),
                Projection::default(),
            );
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
        self.enclosing_menu(tree, target).and_then(|id| self.controls.get(id)).is_some_and(|control| {
            matches!(&control.behavior, Behavior::Menus(menu) if menu.typeahead.is_active(now))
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
        self.sync_menu_radio(tree, id, false);
        let control = &self.controls[id];
        let Behavior::Menus(menu) = &control.behavior else {
            return;
        };
        let root = control.root;
        let content = control.part(CONTENT);
        let opening = menu.opening.as_ref();
        let trigger = control.part(TRIGGER);
        let owner = self.enclosing_menu(tree, root);
        let should_open = control.accepted == UiValue::Bool(true);
        let items = self.menu_items(id);
        let parent = owner.and_then(|owner| self.controls[owner].part(CONTENT));
        let from_bar =
            owner.is_some_and(|owner| self.controls[owner].spec.kind == ControlKind::MenuBar);
        let inherited_stop = owner.and_then(|owner| {
            let Behavior::Menus(parent) = &self.controls[owner].behavior else {
                return None;
            };
            if parent.kind == ControlKind::MenuBar {
                parent
                    .tab_stop
                    .or_else(|| self.menu_items(owner).first().copied())
            } else {
                Some(root)
            }
        });
        let anchor = opening.map(|entry| entry.target).or(trigger);
        let surface = opening.map_or_else(|| tree.interaction_root(root), |entry| entry.surface);
        let context = opening.and_then(|entry| entry.context.clone());
        let point = opening.and_then(|entry| entry.point);
        let seat = opening.map_or(SeatId::PRIMARY, |entry| entry.seat);
        let Behavior::Menus(menu) = &mut self.controls[id].behavior else {
            return;
        };
        if menu.popup() {
            menu.tab_stop = inherited_stop;
        }
        if menu.layer != content {
            if let Some(old) = menu.layer.take() {
                tree.unregister_layer(old);
            }
            menu.open.retire();
            menu.layer = content;
            menu.typeahead.clear();
        }
        if let Some(content) = content {
            let was_open = tree.layer_surface(content).is_some()
                && !tree.pseudo_state(content).contains(P::EXITING);
            if !should_open {
                if was_open {
                    let _ = tree.retire_layer(content);
                }
                if !tree.layers().is_layer_root(content) {
                    let _ = tree.park_layer(content);
                }
                menu.open.set_requested_open(false);
                menu.open.retire();
                menu.opening = None;
                menu.typeahead.clear();
            } else if !was_open {
                menu.open.set_requested_open(true);
                menu.open.retire();
                let available = anchor.is_none_or(|anchor| {
                    tree.can_interact_for_seat(surface, seat, anchor, Interaction::Restore)
                });
                if available
                    && parent.is_none_or(|parent| tree.layer_surface(parent) == Some(surface))
                {
                    let first = items.first().copied();
                    let layer = Layer::new(content, LayerKind::Menu).with(|layer| {
                        layer.anchor = anchor;
                        layer.parent_layer = parent;
                        layer.managed_dismissal = true;
                        layer.safe_corridor = parent.is_some();
                        layer.hide_when_detached = anchor.is_some();
                        layer.dismiss_on_escape = true;
                        layer.dismiss_on_backdrop = true;
                        layer.initial_focus = first;
                        layer.placement =
                            (anchor.is_some() || point.is_some()).then(|| Placement {
                                side: if parent.is_some() {
                                    if rtl(tree, root) {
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
                    if menu.open.presented
                        && let Some(first) = first
                    {
                        let _ = tree.set_focus_for_seat(surface, seat, first);
                    }
                }
            } else {
                menu.open.set_requested_open(true);
                menu.open.set_presented(true);
            }
        }
        if let Some(projector) = &self.projector {
            let control = &self.controls[id];
            let Behavior::Menus(menu) = &control.behavior else {
                return;
            };
            let is_bar = menu.kind == ControlKind::MenuBar;
            let is_radial = menu.kind == ControlKind::RadialMenu;
            let tab_stop = menu.tab_stop.or_else(|| items.first().copied());
            for part in control
                .parts
                .iter()
                .filter(|part| matches!(part.owner.part, ITEM | ENTRY))
            {
                let node = part.node;
                if let Some(nested) = self.control(node) {
                    if is_bar && let Some(entry) = self.controls[nested].part(TRIGGER) {
                        activation(
                            tree,
                            entry,
                            if Some(entry) == tab_stop {
                                FocusMode::All
                            } else {
                                FocusMode::Click
                            },
                            BAR_KEYS | Typeahead::KEYS,
                        );
                    }
                    continue;
                }
                let selected = menu.active == Some(node);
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
                } else if is_bar && Some(node) == tab_stop {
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

    pub(super) fn retire_menus(&mut self, tree: &mut UiTree, id: ControlId) {
        self.unregister_menu_radio(tree, id);
        let root = self.controls[id].root;
        let Behavior::Menus(menu) = &mut self.controls[id].behavior else {
            return;
        };
        if let Some(layer) = menu.layer.take() {
            tree.unregister_layer(layer);
        }
        if let Some(pointer) = menu.pointer.take() {
            let _ = tree.release_pointer_capture(pointer, root);
        }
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
    ) -> Option<EditKey> {
        let control = self.controls.get(id)?;
        let Behavior::Menus(menu) = &control.behavior else {
            return None;
        };
        if menu.popup() && control.part(TRIGGER) == Some(target) {
            return self.write_menu(
                tree,
                store,
                id,
                MenuIntent {
                    surface,
                    target,
                    seat,
                    source,
                    point: None,
                    open: !menu.open.presented,
                    completion: None,
                },
            );
        }
        if menu.checkable() {
            let checked =
                menu.kind == ControlKind::MenuItemRadio || control.accepted != UiValue::Bool(true);
            return self.handle(
                tree,
                store,
                surface,
                ControlInput {
                    target,
                    seat,
                    source,
                    event: ControlEvent::Commit(UiValue::Bool(checked)),
                },
            );
        }
        if menu.kind == ControlKind::RadialMenu {
            let key =
                control.part_key(menu.active.or((target != control.root).then_some(target))?)?;
            return self.handle(
                tree,
                store,
                surface,
                ControlInput {
                    target,
                    seat,
                    source,
                    event: ControlEvent::Commit(UiValue::from(key)),
                },
            );
        }
        if menu.kind != ControlKind::MenuItem
            && !control
                .parts
                .iter()
                .any(|part| part.node == target && part.owner.part == ITEM)
        {
            return None;
        }
        let result = self.emit_control_action(
            tree,
            id,
            target,
            surface,
            seat,
            source,
            "select",
            control.part_key(target).map(UiValue::from),
        );
        if result.is_some() {
            let popup = if menu.popup() {
                Some(id)
            } else {
                self.enclosing_menu(tree, control.root)
            };
            self.close_menu_chain(tree, store, popup, surface, seat, source);
        }
        result
    }

    fn sync_menu_radio(&mut self, tree: &mut UiTree, id: ControlId, activated: bool) {
        let control = &self.controls[id];
        let Behavior::Menus(menu) = &control.behavior else {
            return;
        };
        if menu.kind != ControlKind::MenuItemRadio {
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
        if !joined && !activated && checked == menu.radio_value {
            return;
        }
        let preferred = checked && (activated || !joined && !menu.radio_value);
        if joined {
            self.unregister_menu_radio(tree, id);
            self.menu_radio_groups
                .entry(group.clone())
                .or_default()
                .members
                .push(id);
        }
        if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
            menu.radio_group = Some(group.clone());
            menu.radio_value = checked;
        }
        self.select_menu_radio(tree, &group, preferred.then_some(id));
    }

    fn unregister_menu_radio(&mut self, tree: &mut UiTree, id: ControlId) {
        let Behavior::Menus(menu) = &mut self.controls[id].behavior else {
            return;
        };
        if let Some(group_id) = menu.radio_group.take() {
            let group = self
                .menu_radio_groups
                .get_mut(&group_id)
                .expect("registered radio group");
            group.members.retain(|member| *member != id);
            if group.members.is_empty() {
                self.menu_radio_groups.remove(&group_id);
                menu.radio_selected = false;
            } else {
                self.select_menu_radio(tree, &group_id, None);
            }
        }
    }

    fn select_menu_radio(
        &mut self,
        tree: &mut UiTree,
        id: &RadioGroupId,
        preferred: Option<ControlId>,
    ) {
        let group = self
            .menu_radio_groups
            .get_mut(id)
            .expect("registered radio group");
        let checked = |id| self.controls[id].accepted == UiValue::Bool(true);
        let selected = preferred
            .or_else(|| {
                group
                    .selected
                    .filter(|id| group.members.contains(id) && checked(*id))
            })
            .or_else(|| group.members.iter().copied().find(|&id| checked(id)));
        let previous = std::mem::replace(&mut group.selected, selected);
        if previous != selected {
            for (id, checked) in previous
                .map(|id| (id, false))
                .into_iter()
                .chain(selected.map(|id| (id, true)))
            {
                let control = &mut self.controls[id];
                if let Behavior::Menus(menu) = &mut control.behavior {
                    menu.radio_selected = checked;
                }
                if let Some(projector) = &self.projector {
                    control.behavior.project(projector, tree, control);
                }
            }
        }
    }

    pub(super) fn menu_value_accepted(
        &mut self,
        tree: &mut UiTree,
        key: EditKey,
        source: ChangeSource,
    ) {
        let id = key.control;
        if self.controls[id].spec.kind != ControlKind::MenuItemRadio
            || self.controls[id].accepted != UiValue::Bool(true)
        {
            return;
        }
        self.sync_menu_radio(tree, id, true);
        let Behavior::Menus(menu) = &self.controls[id].behavior else {
            return;
        };
        let Some(group) = &menu.radio_group else {
            return;
        };
        let peers = self.menu_radio_groups[group].members.clone();
        for peer in peers.into_iter().filter(|&peer| peer != id) {
            let candidate = &self.controls[peer];
            if matches!(candidate.port(), crate::ValuePort::Local(_))
                && candidate.accepted == UiValue::Bool(true)
            {
                let revision = candidate.revision().wrapping_add(1);
                self.publish_value(peer, UiValue::Bool(false), revision, source);
                self.project(tree, peer);
            }
        }
    }

    fn close_menu_chain(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mut popup: Option<ControlId>,
        surface: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) {
        while let Some(id) = popup {
            let root = self.controls[id].root;
            if !matches!(
                self.controls[id].spec.kind,
                ControlKind::Menu | ControlKind::ContextMenu
            ) {
                break;
            }
            let target = self.controls[id].part(CONTENT).unwrap_or(root);
            if self
                .write_menu(
                    tree,
                    store,
                    id,
                    MenuIntent {
                        surface,
                        target,
                        seat,
                        source,
                        point: None,
                        open: false,
                        completion: None,
                    },
                )
                .is_none()
                || self.controls[id].draft_phase().is_some()
            {
                break;
            }
            popup = self.enclosing_menu(tree, root);
        }
    }

    fn write_menu(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        intent: MenuIntent,
    ) -> Option<EditKey> {
        let control = self.controls.get(id)?;
        if !control.writable()
            || control.port.is_secret(store)
            || tree.pseudo_state(control.root).contains(P::DISABLED)
        {
            return None;
        }
        let reason = match &intent.completion {
            Some(MenuCompletion::Dismiss(attempt)) => match attempt.reason {
                fret_core::behaviors::DismissReason::Backdrop => {
                    fret_core::ChangeReason::OutsidePress
                }
                fret_core::behaviors::DismissReason::Escape => fret_core::ChangeReason::Escape,
                fret_core::behaviors::DismissReason::Blur => fret_core::ChangeReason::Blur,
                fret_core::behaviors::DismissReason::Wheel => fret_core::ChangeReason::Wheel,
            },
            _ if control.part(TRIGGER) == Some(intent.target) => {
                fret_core::ChangeReason::TriggerToggle
            }
            _ => fret_core::ChangeReason::Programmatic,
        };
        let key = self.begin_edit(
            tree,
            id,
            crate::EditOrigin {
                target: intent.target,
                surface: intent.surface,
                seat: intent.seat,
                source: intent.source,
            },
            reason,
        )?;
        let control = &mut self.controls[id];
        let Behavior::Menus(menu) = &mut control.behavior else {
            return None;
        };
        if intent.open {
            menu.opening = Some(MenuOpening {
                surface: intent.surface,
                seat: intent.seat,
                target: intent.target,
                point: intent.point,
                context: tree
                    .capture_command_context(intent.surface, intent.seat, Some(intent.target))
                    .map(Arc::new),
            });
        }
        menu.completion = intent.completion.map(|completion| (key, completion));
        let draft = control.draft.as_mut()?;
        draft.reason = reason;
        draft.value = UiValue::Bool(intent.open);
        draft.mode = fret_core::EditMode::Absolute(draft.value.clone());
        let submitted = self.submit(tree, store, id);
        if submitted.is_none() {
            self.finish_menu_write(tree, key, false);
        }
        submitted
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
        if self
            .write_menu(
                tree,
                store,
                id,
                MenuIntent {
                    surface: attempt.surface,
                    target: attempt.root,
                    seat: attempt.seat,
                    source: attempt.source,
                    point: None,
                    open: false,
                    completion: Some(MenuCompletion::Dismiss(attempt)),
                },
            )
            .is_none()
        {
            let _ = tree.resolve_dismiss_attempt(attempt, false);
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
        let Behavior::Menus(menu) = &mut self.controls[key.control].behavior else {
            return None;
        };
        if menu
            .completion
            .as_ref()
            .is_none_or(|(pending, _)| *pending != key)
        {
            return None;
        }
        match menu.completion.take()?.1 {
            MenuCompletion::Dismiss(attempt) => {
                let _ = menu.open.resolve_dismissal(tree, attempt, closed);
                None
            }
            MenuCompletion::Switch { target, .. } => target.filter(|_| closed),
        }
    }

    pub(super) fn hover_switch_menu(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        filter: Option<&HitFilter<'_>>,
    ) {
        let (pointer, point) = match *event {
            InputEvent::PointerMove { id, point, .. }
                if tree.pointer_hover_eligible(id) && tree.pointer_capture(id).is_none() =>
            {
                (Some(id), Some(point))
            }
            InputEvent::PointerMove { id, .. }
            | InputEvent::PointerLeave { id }
            | InputEvent::PointerCancel { id } => (Some(id), None),
            InputEvent::WindowFocus(false) => (None, None),
            _ => return,
        };
        let mut hovered = pointer.zip(point).and_then(|(pointer, point)| {
            self.hovered_menu_switch(tree, surface, event.seat(), pointer, point, filter)
        });
        for write in &self.in_flight_writes {
            let id = write.key.control;
            let control = &mut self.controls[id];
            if control
                .draft
                .as_ref()
                .is_some_and(|draft| draft.surface.root == surface)
                && let Behavior::Menus(menu) = &mut control.behavior
                && let Some((
                    key,
                    MenuCompletion::Switch {
                        target,
                        pointer: Some(pending_pointer),
                    },
                )) = &mut menu.completion
                && *key == write.key
                && pointer.is_none_or(|pointer| *pending_pointer == pointer)
            {
                // Keep the close transaction and replace its continuation with the current hit.
                *target = if hovered
                    .as_ref()
                    .is_some_and(|(previous, _)| *previous == id)
                {
                    hovered.take().map(|(_, switch)| switch)
                } else {
                    None
                };
            }
        }
        if let Some((previous, switch)) = hovered {
            self.close_for_menu_switch(tree, store, previous, switch, pointer);
        }
    }

    fn hovered_menu_switch(
        &self,
        tree: &UiTree,
        surface: NodeId,
        seat: SeatId,
        pointer: PointerId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
    ) -> Option<(ControlId, MenuSwitch)> {
        let top = tree.surface_layers(surface).rfind(|layer| {
            layer.kind == LayerKind::Menu && tree.eligibility(layer.root).is_focus_eligible()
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
        let hit = tree.menu_bar_hit_test(surface, top.root, point, filter)?;
        let (next, trigger) = self.target(tree, hit)?;
        if previous == next
            || self.controls[next].part(TRIGGER) != Some(trigger)
            || !tree.eligibility(trigger).is_focus_eligible()
            || !self.controls[next].writable()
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
            MenuSwitch {
                scope,
                trigger,
                trigger_identity: tree.semantics_id(trigger),
                surface,
                seat,
                source: pointer.source(),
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

    pub(super) fn route_menus(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let seat = input.event.seat();
        let source = input.source();
        if let Some(handled) = self.route_radial(input) {
            return handled;
        }
        if input.composing {
            return false;
        }
        let context_target = match input.event {
            InputEvent::PointerDown {
                button: PointerButton::Secondary,
                point,
                ..
            } => input.target.map(|node| (node, Some(*point))),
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
        if let Some((target, point)) = context_target
            && let Some(id) = self.context_menu_at(input.tree, target)
        {
            let point = point.or_else(|| {
                input
                    .tree
                    .visual_bounds(target)
                    .map(|bounds| [bounds.x, bounds.y + bounds.height])
            });
            return self
                .write_menu(
                    input.tree,
                    input.store,
                    id,
                    MenuIntent {
                        surface: input.surface,
                        target,
                        seat,
                        source,
                        point,
                        open: true,
                        completion: None,
                    },
                )
                .is_some();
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
        if let Some(text) = Typeahead::input_text(input.event, input.composing) {
            let popup = if menu.popup() && control.part(TRIGGER) != Some(target) {
                Some(id)
            } else {
                parent
            };
            return self.route_menu_typeahead(input, popup, target, text);
        }
        let Some(key) = input.key() else {
            return false;
        };
        let bar = if menu.kind == ControlKind::MenuBar {
            Some(id)
        } else {
            parent
                .filter(|&id| self.controls[id].spec.kind == ControlKind::MenuBar)
                .or_else(|| {
                    parent
                        .and_then(|menu| self.enclosing_menu(input.tree, self.controls[menu].root))
                        .filter(|&id| self.controls[id].spec.kind == ControlKind::MenuBar)
                })
        };
        let horizontal = matches!(
            key,
            KeyCode::Arrow(NavDirection::Left | NavDirection::Right)
        );
        let forward = matches!(key, KeyCode::Arrow(NavDirection::Right)) != rtl(input.tree, target);
        if menu.popup()
            && control.part(TRIGGER) == Some(target)
            && horizontal
            && forward
            && parent.is_some_and(|id| self.controls[id].spec.kind != ControlKind::MenuBar)
        {
            return menu.open.presented
                || self
                    .write_menu(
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
                        },
                    )
                    .is_some();
        }
        if let Some(bar) = bar
            && horizontal
        {
            let previous = self.bar_popup(input.tree, bar);
            let current = previous
                .and_then(|previous| self.controls[previous].part(TRIGGER))
                .or(Some(target));
            let order = self.menu_items(bar);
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
        if menu.popup() && control.part(TRIGGER) == Some(target) {
            if matches!(key, KeyCode::Arrow(NavDirection::Down | NavDirection::Up))
                || horizontal && forward && parent.is_some()
            {
                if !menu.open.presented {
                    return self
                        .write_menu(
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
                            },
                        )
                        .is_some();
                }
                return true;
            }
            return false;
        }
        let popup = if menu.popup() { Some(id) } else { parent };
        let Some(popup) = popup else {
            return false;
        };
        if horizontal
            && !forward
            && self
                .enclosing_menu(input.tree, self.controls[popup].root)
                .is_some_and(|parent| self.controls[parent].spec.kind != ControlKind::MenuBar)
        {
            let target = self.controls[popup].part(CONTENT).unwrap_or(target);
            return self
                .write_menu(
                    input.tree,
                    input.store,
                    popup,
                    MenuIntent {
                        surface: input.surface,
                        target,
                        seat,
                        source,
                        point: None,
                        open: false,
                        completion: None,
                    },
                )
                .is_some();
        }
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

    fn route_menu_typeahead(
        &mut self,
        input: &mut RoutedInput<'_>,
        popup: Option<ControlId>,
        target: NodeId,
        text: &str,
    ) -> bool {
        if let Some(popup) = popup.filter(|&id| self.open_menu_content(input.tree, id).is_some())
            && let Behavior::Menus(menu) = &mut self.controls[popup].behavior
            && menu.typeahead.push(Typeahead::input_time(input.tree), text)
        {
            let items = self.menu_items(popup);
            let Behavior::Menus(menu) = &self.controls[popup].behavior else {
                return false;
            };
            let seat = input.event.seat();
            let current = items.iter().position(|&node| node == target);
            if let Some(index) = menu.typeahead.find(items.len(), current, |index| {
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
        self.controls[bar]
            .parts
            .iter()
            .filter_map(|part| self.control(part.node))
            .find(|&id| self.open_menu_content(tree, id).is_some())
    }

    fn open_menu_content(&self, tree: &UiTree, id: ControlId) -> Option<NodeId> {
        let layer = self.controls[id].part(CONTENT)?;
        (tree.layers().contains(layer) && tree.eligibility(layer).is_focus_eligible())
            .then_some(layer)
    }

    fn switch_bar_menu(
        &mut self,
        input: &mut RoutedInput<'_>,
        bar: ControlId,
        previous: Option<ControlId>,
        next: NodeId,
    ) {
        let switch = MenuSwitch {
            scope: MenuSwitchScope::Bar(bar),
            trigger: next,
            trigger_identity: input.tree.semantics_id(next),
            surface: input.surface,
            seat: input.event.seat(),
            source: input.source(),
        };
        if let Some(id) = previous {
            if self.controls[id].part(TRIGGER) == Some(next) {
                return;
            }
            self.close_for_menu_switch(input.tree, input.store, id, switch, None);
        } else {
            self.finish_menu_switch(input.tree, input.store, switch, false);
        }
    }

    fn close_for_menu_switch(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        switch: MenuSwitch,
        pointer: Option<PointerId>,
    ) {
        let Some(target) = self.open_menu_content(tree, id) else {
            return;
        };
        self.write_menu(
            tree,
            store,
            id,
            MenuIntent {
                surface: switch.surface,
                target,
                seat: switch.seat,
                source: switch.source,
                point: None,
                open: false,
                completion: Some(MenuCompletion::Switch {
                    target: Some(switch),
                    pointer,
                }),
            },
        );
    }

    pub(super) fn finish_menu_switch(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        switch: MenuSwitch,
        open: bool,
    ) {
        let MenuSwitch {
            scope,
            trigger,
            trigger_identity,
            surface,
            seat,
            source,
        } = switch;
        let valid = match scope {
            MenuSwitchScope::Bar(bar) => {
                self.controls.contains_key(bar) && self.menu_items(bar).contains(&trigger)
            }
            MenuSwitchScope::Group { previous, next } => {
                self.same_menu_group(tree, previous, next)
                    && self.controls[next].part(TRIGGER) == Some(trigger)
                    && self.controls[next].writable()
            }
        };
        if !valid
            || tree.semantics_id(trigger) != trigger_identity
            || !tree.set_focus_for_seat(surface, seat, trigger)
        {
            return;
        }
        if let MenuSwitchScope::Bar(bar) = scope {
            if let Behavior::Menus(menu) = &mut self.controls[bar].behavior {
                menu.tab_stop = Some(trigger);
            }
            self.project(tree, bar);
        }
        if open
            && let Some(owner) = self.part_owner(trigger)
            && matches!(
                self.controls[owner.control].spec.kind,
                ControlKind::Menu | ControlKind::ContextMenu
            )
        {
            self.write_menu(
                tree,
                store,
                owner.control,
                MenuIntent {
                    surface,
                    target: trigger,
                    seat,
                    source,
                    point: None,
                    open: true,
                    completion: None,
                },
            );
        }
    }

    fn route_radial(&mut self, input: &mut RoutedInput<'_>) -> Option<bool> {
        let pointer = match input.event {
            InputEvent::PointerDown { id, .. }
            | InputEvent::PointerMove { id, .. }
            | InputEvent::PointerUp { id, .. }
            | InputEvent::PointerCancel { id }
            | InputEvent::PointerLeave { id } => *id,
            _ => return None,
        };
        let id = self.radials.get(&pointer).copied().or_else(|| {
            let (id, _) = self.target(input.tree, input.target?)?;
            (self.controls[id].spec.kind == ControlKind::RadialMenu).then_some(id)
        })?;
        let control = &mut self.controls[id];
        let Behavior::Menus(menu) = &mut control.behavior else {
            return None;
        };
        let root = control.root;
        let point = match input.event {
            InputEvent::PointerDown {
                button: PointerButton::Primary,
                point,
                ..
            } if menu.pointer.is_none() => {
                if !input.tree.capture_controller_edit_pointer(PointerCapture {
                    id: pointer,
                    target: root,
                    button: PointerButton::Primary,
                    pointer_lock: false,
                    cancel_on_escape: true,
                }) {
                    return None;
                }
                menu.pointer = Some(pointer);
                self.radials.insert(pointer, id);
                Some(*point)
            }
            InputEvent::PointerMove { point, .. } if menu.pointer == Some(pointer) => Some(*point),
            InputEvent::PointerUp {
                button: PointerButton::Primary,
                point,
                ..
            } if menu.pointer == Some(pointer) => Some(*point),
            InputEvent::PointerCancel { .. } | InputEvent::PointerLeave { .. }
                if menu.pointer == Some(pointer) =>
            {
                None
            }
            _ => return None,
        };
        let release = matches!(input.event, InputEvent::PointerUp { .. });
        let has_capture = input
            .tree
            .pointer_capture(pointer)
            .is_some_and(|capture| capture.target == root);
        menu.active = point
            .filter(|_| has_capture || release && input.target == Some(root))
            .and_then(|point| {
                let bounds = input.tree.bounds(root)?;
                let point = input.tree.layout_point(root, point).unwrap_or(point);
                let vector = [
                    point[0] - (bounds.x + bounds.width * 0.5),
                    point[1] - (bounds.y + bounds.height * 0.5),
                ];
                let angle = vector[1].atan2(vector[0]);
                let count = control.parts.len();
                let index = radial_index(
                    angle,
                    menu.start_angle,
                    vector[0].hypot(vector[1]),
                    menu.deadzone,
                    count,
                )?;
                let target = control.parts[index].node;
                input
                    .tree
                    .can_interact_in(input.surface, target, Interaction::Activate)
                    .then_some(target)
            });
        let chosen = release.then_some(menu.active).flatten();
        if release || !has_capture || point.is_none() {
            menu.pointer = None;
            self.radials.remove(&pointer);
            let _ = input.tree.release_pointer_capture(pointer, root);
        }
        self.project(input.tree, id);
        if let Some(target) = chosen {
            let _ = self.activate_menus(
                input.tree,
                input.store,
                input.surface,
                id,
                target,
                SeatId::PRIMARY,
                pointer.source(),
            );
        }
        Some(true)
    }

    /// Updates a radial menu from a caller-supplied stick direction and magnitude.
    pub fn aim_radial_menu(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        direction: [f32; 2],
        deadzone: f32,
    ) -> Option<NodeId> {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return None;
        }
        let control = self.controls.get_mut(id)?;
        let Behavior::Menus(menu) = &mut control.behavior else {
            return None;
        };
        if menu.kind != ControlKind::RadialMenu {
            return None;
        }
        menu.active = radial_index(
            direction[1].atan2(direction[0]),
            menu.start_angle,
            direction[0].hypot(direction[1]),
            deadzone.max(0.0),
            control.parts.len(),
        )
        .map(|index| control.parts[index].node)
        .filter(|&node| !tree.pseudo_state(node).contains(P::DISABLED));
        let active = menu.active;
        self.project(tree, id);
        active
    }
}

fn radial_index(
    angle: f32,
    start: f32,
    distance: f32,
    deadzone: f32,
    count: usize,
) -> Option<usize> {
    if count == 0 || distance <= deadzone || !distance.is_finite() {
        return None;
    }
    let sectors = count as f32;
    Some((((angle - start).rem_euclid(TAU) / TAU * sectors + 0.5).floor() as usize) % count)
}

struct MenuIntent {
    surface: NodeId,
    target: NodeId,
    seat: SeatId,
    source: ChangeSource,
    point: Option<[f32; 2]>,
    open: bool,
    completion: Option<MenuCompletion>,
}

#[derive(Debug)]
enum MenuCompletion {
    Dismiss(DismissAttempt),
    Switch {
        target: Option<MenuSwitch>,
        pointer: Option<PointerId>,
    },
}

#[derive(Debug)]
enum MenuSwitchScope {
    Bar(ControlId),
    Group {
        previous: ControlId,
        next: ControlId,
    },
}

#[derive(Debug)]
pub(super) struct MenuSwitch {
    scope: MenuSwitchScope,
    trigger: NodeId,
    trigger_identity: u64,
    surface: NodeId,
    seat: SeatId,
    source: ChangeSource,
}
