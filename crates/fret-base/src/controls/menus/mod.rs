mod context_menu;
mod dismissal;
mod hover;
mod input;
mod menu;
mod menu_bar;
mod press_lease;
mod projection;
mod radial_menu;
mod radio;

use std::{sync::Arc, time::Duration};

use fret_core::{
    ChangeReason, ChangeSource, EditPhase, FocusMode, InputEvent, NodeId, OccupantId,
    PseudoState as P, SeatId, UiTree,
    behaviors::{Interaction, LayerKind},
    input::{ControlKeys, EventKind, HitFilter, KeyCode, NavDirection, PointerButton},
    semantics::{Orientation, SemanticsActions as A, SemanticsFlags as F, SemanticsRole as R},
};
use fret_data::{
    DataStore, SandboxTags, UiValue, ValueKind,
    schema::{PropSpec, PropType, PropertyCoercion, PropertyCoercionSpec},
};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{BaseRuntime, RoutedInput};
use crate::{
    ControlEvent, ControlId, ControlInput, ControlKind, ControlPartSpec, ControlPortSpec,
    ControlSpec, ControlState, EditKey, EditOrigin, EditProposal, OverlayOpenState,
    PartCardinality as Count, PartId, PortDelta, PortKind, PortMode, Typeahead,
    controls::{Behavior, drag_number::length_px_or_scalar},
    hover::HoverTracker,
    logical_axis::is_rtl,
    pending_intent::{PendingIntent, PendingIntentSlot},
    projector::{Projection, activation},
    registry::{CONTENT, ITEM, TRIGGER, action_port, project, schema_parts, value_ports},
    runtime::PointerContact,
};

use context_menu::{ContextHold, ContextInvocation};
pub(super) use dismissal::MenuSwitch;
use dismissal::{MenuAfter, MenuClose, MenuCloseResult, MenuSelection, MenuTab};
pub(super) use hover::MenuPointerFocusTable;
use hover::{MenuHover, MenuLeave, menu_scope_eligible};
use input::{MenuSearch, release_allows_target};
use menu::{MenuInitialFocus, MenuIntent, MenuLayer, MenuOpening, PendingMenuOpenPayload};
pub(super) use menu_bar::{MenuBarPress, MenuKeyEntry};
use menu_bar::{MenuSwitchScope, MenuTarget};
pub(super) use radial_menu::RadialTriggerPress;
use radial_menu::{RadialAim, RadialPointer};
pub(super) use radio::{RadioEdit, RadioEditState, RadioGroup, RadioGroupEdit, RadioGroupId};

const OPEN: ControlPortSpec = ControlPortSpec {
    phase: fret_data::schema::PortPhase::Presence,
    name: "open",
    default_prop: Some("default-open"),
    request_action: Some("open_change"),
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
const ARG: PropSpec = PropSpec::new("arg", PropType::Any);
const MENU_GROUP: PropSpec = PropSpec::new("menu-group", PropType::Text);
const MENU_PROPERTIES: [PropSpec; 5] = [
    OPEN.value_properties()[0],
    OPEN.value_properties()[1],
    MENU_GROUP,
    CLOSE_ON_SELECT,
    ARG,
];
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
    ports: &[
        OPEN,
        action_port("open_change"),
        action_port("select"),
        action_port("dismiss"),
    ],
    focus_owner: Some(TRIGGER),
    active_descendant_target: None,
    keyed_parts: &[ITEM],
    visual_outputs: PANEL_STATE,
    parked_input_keepalive: false,
    metadata: crate::spec::TagMetadata::EMPTY,
    properties: &MENU_PROPERTIES,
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
    properties: &[
        OPEN.value_properties()[0],
        OPEN.value_properties()[1],
        MENU_GROUP,
        CLOSE_ON_SELECT,
        ARG,
        PropSpec::new("placement-point", PropType::Value(ValueKind::Vec2)),
    ],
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
    properties: &[CLOSE_ON_SELECT, ARG],
    projections: &[project(None, R::MenuItem, P::empty(), ITEM_STATE)],
    focus_owner: None,
    active_descendant_target: None,
    keyed_parts: &[],
    visual_outputs: ITEM_STATE,
    parked_input_keepalive: false,
    metadata: crate::spec::TagMetadata::RESETTABLE,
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
    metadata: crate::spec::TagMetadata {
        scalar_coercions: &[
            PropertyCoercionSpec::new("deadzone", "deadzone", PropertyCoercion::LengthPxToF64),
            PropertyCoercionSpec::new(
                "confirm-radius",
                "confirm-radius",
                PropertyCoercion::LengthPxToF64,
            ),
        ],
        ..crate::spec::TagMetadata::EMPTY
    },
    properties: &[
        RADIAL_VALUE.value_properties()[0],
        RADIAL_VALUE.value_properties()[1],
        PropSpec::new("cue-asset", PropType::Asset),
        PropSpec::new("cue-haptic", PropType::Text),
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
pub(crate) struct Menus {
    kind: ControlKind,
    open: OverlayOpenState,
    detached: bool,
    layer: Option<NodeId>,
    dismiss_handler: Option<u64>,
    completion: Option<(EditKey, MenuClose)>,
    delegated_close: Option<Box<MenuClose>>,
    delegated_dismissal: Option<crate::overlay::PendingDismiss>,
    guarded_revision: Option<u64>,
    closing: bool,
    opening: Option<MenuOpening>,
    direction: fret_core::layout::LayoutDirection,
    close_on_select: Option<bool>,
    selected_close: Option<(EditKey, bool, MenuSelection)>,
    active_child: Option<ControlId>,
    hover: Option<MenuHover>,
    hover_leave: Option<MenuLeave>,
    branch_hovers: HoverTracker,
    context_hold: Option<ContextHold>,
    parent: Option<ControlId>,
    children: SmallVec<[ControlId; 4]>,
    trigger: Option<OccupantId>,
    pending_open: PendingIntentSlot<PendingMenuOpenPayload>,
    context_anchor: Option<Option<NodeId>>,
    context_anchor_source: Option<crate::AnchorSource>,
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
    pointer: Option<RadialPointer>,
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
            delegated_dismissal: None,
            guarded_revision: None,
            closing: false,
            opening: None,
            direction: fret_core::layout::LayoutDirection::Inherit,
            close_on_select: None,
            selected_close: None,
            active_child: None,
            hover: None,
            hover_leave: None,
            branch_hovers: HoverTracker::default(),
            context_hold: None,
            parent: None,
            children: SmallVec::new(),
            trigger: None,
            pending_open: PendingIntentSlot::default(),
            context_anchor: None,
            context_anchor_source: None,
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
            self.context_anchor_source = prop("placement-point")
                .as_vec2()
                .map(crate::AnchorSource::Point);
        }
        self.close_on_select = prop("close-on-select").as_bool();
        self.group = prop(if self.popup() { "menu-group" } else { "group" })
            .as_str()
            .map(SmolStr::new)
            .unwrap_or_default();
        self.host_owned_group = self.kind == ControlKind::MenuItemRadio
            && prop("host-owned-group").as_bool().unwrap_or_default();
        self.deadzone = length_px_or_scalar(&prop("deadzone"))
            .unwrap_or(12.0)
            .clamp(0.0, f64::from(f32::MAX)) as f32;
        if self.kind == ControlKind::RadialMenu {
            self.confirm_radius = prop("drag-through").as_bool().unwrap_or_default().then(|| {
                length_px_or_scalar(&prop("confirm-radius"))
                    .unwrap_or(48.0)
                    .clamp(f64::from(self.deadzone), f64::from(f32::MAX)) as f32
            });
            // Typed angles are published as radians. Integer start angles use degrees.
            let radians = match prop("start-angle") {
                UiValue::I64(degrees) => (degrees.rem_euclid(360) as f64).to_radians(),
                UiValue::U64(degrees) => ((degrees % 360) as f64).to_radians(),
                UiValue::F64(radians) if radians.is_finite() => radians,
                _ => 0.0,
            };
            self.start_angle = radians.rem_euclid(std::f64::consts::TAU) as f32;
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
}

#[cfg(test)]
mod menus_tests;
