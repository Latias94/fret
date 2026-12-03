use std::time::Duration;

use fret_core::{
    ChangeSource, EditMode, FocusMode, InputEvent, KeyCode, NodeId, PointerButton, PointerId,
    PseudoState as P, SeatId, UiTree,
    behaviors::{
        Interaction, Layer, LayerKind, Placement, PlacementAdjustments, PlacementAlign,
        PlacementSide, PlacementTarget, SpringState,
    },
    input::{ControlKeys, PointerCapture, SafeCorridor},
    semantics::{HasPopup, SemanticsFlags as Flags, SemanticsRole as Role},
};
use fret_data::{
    DataStore, SandboxTags, UiValue,
    patch::MountedBlueprint,
    schema::{PropSpec, PropType},
};
use fret_render::Color;
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{BaseRuntime, RoutedInput, within};
use crate::{
    ControlId, ControlKind, ControlPartSpec, ControlPortSpec, ControlProjector, ControlSpec,
    ControlState, DismissAttempt, DismissReason, EditKey, OverlayOpenState,
    PartCardinality as Count, PartId, PortKind,
    controls::{Behavior, drag_number::scalar},
    projector::{Projection, activatable, activation},
    registry::{CONTENT, HANDLE, TRIGGER, project, schema_parts, value_ports},
};

const SAFE_ACTION: PartId = PartId("safe-action");
const CLOSE: PartId = PartId("close");
const OPEN: ControlPortSpec = ControlPortSpec {
    name: "open",
    kind: PortKind::Bool,
    default_prop: Some("default-open"),
    request_action: Some("open-change"),
};
const OPEN_PORTS: &[ControlPortSpec] = &value_ports(OPEN);
const ATTRS: &[&str] = &[
    "data-state",
    "data-presented",
    "data-invalid",
    "data-disabled",
    "data-edge",
    "data-swiping",
    "data-swipe-offset",
    "data-swipe-recovering",
];
const PROPERTIES: &[PropSpec] = &[
    OPEN.value_properties()[0],
    OPEN.value_properties()[1],
    PropSpec::new("side", PropType::Enum(&["top", "right", "bottom", "left"])),
    PropSpec::new("align", PropType::Enum(&["start", "center", "end"])),
    PropSpec::new("placement-gap", PropType::Scalar),
    PropSpec::new("placement-margin", PropType::Scalar),
    PropSpec::new("dismiss-on-escape", PropType::Bool),
    PropSpec::new("dismiss-on-backdrop", PropType::Bool),
    PropSpec::new("dismiss-on-wheel", PropType::Bool),
    PropSpec::new("sloppy-outside-press", PropType::Bool),
    PropSpec::new("dismiss-on-blur", PropType::Bool),
    PropSpec::new("delay-ms", PropType::Scalar),
    PropSpec::new("warm-group", PropType::Text),
    PropSpec::new("interactive", PropType::Bool),
    PropSpec::new("follow-cursor", PropType::Bool),
    PropSpec::new("swipe-threshold", PropType::Scalar),
    PropSpec::new("scrim-blur", PropType::Scalar),
];

const MODAL_PARTS: [ControlPartSpec; 3] = [
    ControlPartSpec::new(TRIGGER.0, Count::ZeroOrOne),
    ControlPartSpec::new(CONTENT.0, Count::One),
    ControlPartSpec::new(CLOSE.0, Count::ZeroOrMore),
];
const ANCHORED_PARTS: [ControlPartSpec; 3] = [
    ControlPartSpec::new(TRIGGER.0, Count::One),
    MODAL_PARTS[1],
    MODAL_PARTS[2],
];
const ALERT_PARTS: [ControlPartSpec; 4] = [
    MODAL_PARTS[0],
    MODAL_PARTS[1],
    MODAL_PARTS[2],
    ControlPartSpec {
        placement: fret_data::schema::PartPlacement::DescendantOf(CONTENT.0),
        ..ControlPartSpec::new(SAFE_ACTION.0, Count::One)
    },
];
const DRAWER_PARTS: [ControlPartSpec; 4] = [
    MODAL_PARTS[0],
    MODAL_PARTS[1],
    MODAL_PARTS[2],
    ControlPartSpec::new(HANDLE.0, Count::ZeroOrOne),
];

const fn overlay_spec(
    tag: &'static str,
    kind: ControlKind,
    parts: &'static [ControlPartSpec],
    schema_parts: &'static [fret_data::schema::PartSpec],
    projections: &'static [crate::ProjectionSpec],
) -> ControlSpec {
    ControlSpec {
        tag,
        kind,
        sandbox_tag: SandboxTags::BOX,
        parts,
        schema_parts,
        ports: OPEN_PORTS,
        properties: PROPERTIES,
        projections,
        focus_owner: match kind {
            ControlKind::AlertDialog => Some(SAFE_ACTION),
            ControlKind::Dialog | ControlKind::Sheet | ControlKind::Drawer => Some(CONTENT),
            _ => Some(TRIGGER),
        },
        active_descendant_target: None,
        keyed_parts: &[],
        visual_outputs: ATTRS,
        parked_input_keepalive: false,
    }
}

const ROOT: crate::ProjectionSpec = project(None, Role::Box, P::OPEN.union(P::INVALID), ATTRS);
const BUTTON: crate::ProjectionSpec = project(Some(TRIGGER), Role::Button, P::OPEN, ATTRS);
const DISMISS: crate::ProjectionSpec = project(Some(CLOSE), Role::Button, P::empty(), ATTRS);
const DIALOG_CONTENT: crate::ProjectionSpec = project(
    Some(CONTENT),
    Role::Dialog,
    P::OPEN.union(P::INVALID),
    ATTRS,
);
const DIALOG_PROJECTIONS: &[crate::ProjectionSpec] = &[ROOT, BUTTON, DISMISS, DIALOG_CONTENT];
pub(crate) const DIALOG: ControlSpec = overlay_spec(
    "dialog",
    ControlKind::Dialog,
    &MODAL_PARTS,
    &schema_parts(MODAL_PARTS),
    DIALOG_PROJECTIONS,
);
pub(crate) const ALERT_DIALOG: ControlSpec = overlay_spec(
    "alert_dialog",
    ControlKind::AlertDialog,
    &ALERT_PARTS,
    &schema_parts(ALERT_PARTS),
    &[
        ROOT,
        BUTTON,
        DISMISS,
        project(
            Some(CONTENT),
            Role::AlertDialog,
            P::OPEN.union(P::INVALID),
            ATTRS,
        ),
        project(Some(SAFE_ACTION), Role::Button, P::empty(), ATTRS),
    ],
);
pub(crate) const SHEET: ControlSpec = overlay_spec(
    "sheet",
    ControlKind::Sheet,
    &MODAL_PARTS,
    &schema_parts(MODAL_PARTS),
    DIALOG_PROJECTIONS,
);
pub(crate) const DRAWER: ControlSpec = overlay_spec(
    "drawer",
    ControlKind::Drawer,
    &DRAWER_PARTS,
    &schema_parts(DRAWER_PARTS),
    &[
        ROOT,
        BUTTON,
        DISMISS,
        DIALOG_CONTENT,
        project(Some(HANDLE), Role::Box, P::empty(), ATTRS),
    ],
);
pub(crate) const POPOVER: ControlSpec = overlay_spec(
    "popover",
    ControlKind::Popover,
    &ANCHORED_PARTS,
    &schema_parts(ANCHORED_PARTS),
    DIALOG_PROJECTIONS,
);
pub(crate) const TOOLTIP: ControlSpec = overlay_spec(
    "tooltip",
    ControlKind::Tooltip,
    &ANCHORED_PARTS,
    &schema_parts(ANCHORED_PARTS),
    &[
        ROOT,
        DISMISS,
        project(Some(TRIGGER), Role::Auto, P::empty(), ATTRS),
        project(Some(CONTENT), Role::Tooltip, P::OPEN, ATTRS),
    ],
);
pub(crate) const HOVER_CARD: ControlSpec = overlay_spec(
    "hover_card",
    ControlKind::HoverCard,
    &ANCHORED_PARTS,
    &schema_parts(ANCHORED_PARTS),
    DIALOG_PROJECTIONS,
);

const WARM_GRACE: Duration = Duration::from_millis(400);
const PATIENT_CLICK: Duration = Duration::from_millis(500);
const HOVER_JITTER: f32 = 5.0;
const SWIPE_FLING_SPEED: f32 = 650.0;
const SWIPE_SAMPLE_WINDOW: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy)]
struct HoverPointer {
    id: PointerId,
    point: [f32; 2],
    origin: [f32; 2],
    on_trigger: bool,
    on_content: bool,
    corridor: Option<SafeCorridor>,
}

impl HoverPointer {
    fn holds(self) -> bool {
        self.on_trigger || self.on_content || self.corridor.is_some_and(SafeCorridor::is_active)
    }
}

#[derive(Debug, Default)]
struct Hover {
    pointer: Option<HoverPointer>,
    follow_point: Option<[f32; 2]>,
    focus: Option<SeatId>,
    dwell: Option<Duration>,
    warm: Duration,
    shown_for: Duration,
    automatic: bool,
    suppressed: bool,
}

impl Hover {
    fn interested(&self) -> bool {
        self.focus.is_some() || self.pointer.is_some_and(HoverPointer::holds)
    }

    fn update_pointer(
        &mut self,
        input: &RoutedInput<'_>,
        trigger: NodeId,
        content: NodeId,
        interactive: bool,
        open: bool,
        delay: Duration,
    ) {
        let (id, point) = match *input.event {
            InputEvent::PointerMove { id, point, .. } if input.tree.pointer_hover_eligible(id) => {
                (id, point)
            }
            InputEvent::PointerLeave { id } | InputEvent::PointerCancel { id } => {
                if self.pointer.is_some_and(|pointer| pointer.id == id) {
                    self.pointer = None;
                    self.follow_point = None;
                }
                return;
            }
            InputEvent::WindowFocus(false) => {
                self.pointer = None;
                self.follow_point = None;
                return;
            }
            _ => return,
        };
        if !point.into_iter().all(f32::is_finite) {
            return;
        }
        let on_trigger = input
            .target
            .is_some_and(|hit| within(input.tree, hit, trigger))
            && input
                .tree
                .can_interact_in(input.surface, trigger, Interaction::Pointer);
        let on_content = interactive
            && open
            && input
                .target
                .is_some_and(|hit| within(input.tree, hit, content));
        let previous = self.pointer.filter(|pointer| pointer.id == id);
        let corridor = if interactive && open && !on_trigger && !on_content {
            previous.and_then(|pointer| {
                let bounds = input.tree.visual_bounds(content)?;
                let side = input
                    .tree
                    .layer_placement(content)
                    .map(|placed| placed.side);
                let mut corridor = pointer
                    .corridor
                    .or_else(|| pointer.on_trigger.then(|| SafeCorridor::new(pointer.point)))?;
                corridor
                    .advance(bounds, side, pointer.point, point)
                    .then_some(corridor)
            })
        } else {
            None
        };
        let stable = previous.filter(|pointer| {
            pointer.on_trigger
                && (point[0] - pointer.origin[0]).hypot(point[1] - pointer.origin[1])
                    <= HOVER_JITTER
        });
        if on_trigger && stable.is_none() && !open && !self.suppressed {
            self.dwell = Some(delay);
        }
        if on_trigger {
            self.follow_point = Some(point);
        } else if !on_content && corridor.is_none() {
            self.follow_point = None;
        }
        self.pointer = (on_trigger || on_content || corridor.is_some()).then_some(HoverPointer {
            id,
            point,
            on_trigger,
            on_content,
            corridor,
            origin: stable.map_or(point, |pointer| pointer.origin),
        });
    }
}

#[derive(Debug)]
pub(crate) struct Layers {
    scrim: Color,
    scrim_blur: f32,
    kind: ControlKind,
    open: OverlayOpenState,
    content: Option<NodeId>,
    trigger: Option<(NodeId, u64)>,
    retired: bool,
    pending_dismissal: Option<(EditKey, DismissAttempt)>,
    safe_focus: Option<(NodeId, bool)>,
    placement: Placement,
    dismiss_escape: bool,
    dismiss_backdrop: bool,
    dismiss_blur: bool,
    dismiss_wheel: bool,
    sloppy_outside_press: bool,
    follow_cursor: bool,
    interactive: bool,
    delay: Duration,
    warm_group: SmolStr,
    hover: Hover,
    swipe_threshold: f32,
    swipe: Option<Swipe>,
    touch_target: Option<NodeId>,
    recovery: Option<SpringState>,
}

impl Layers {
    pub fn new(kind: ControlKind) -> Self {
        let mut layers = Self {
            scrim: Color::TRANSPARENT,
            scrim_blur: 0.0,
            kind,
            open: OverlayOpenState::default(),
            content: None,
            trigger: None,
            retired: false,
            pending_dismissal: None,
            safe_focus: None,
            placement: Placement::default(),
            dismiss_escape: true,
            dismiss_backdrop: false,
            dismiss_blur: false,
            dismiss_wheel: false,
            sloppy_outside_press: false,
            follow_cursor: false,
            interactive: false,
            delay: PATIENT_CLICK,
            warm_group: SmolStr::default(),
            hover: Hover::default(),
            swipe_threshold: 48.0,
            swipe: None,
            touch_target: None,
            recovery: None,
        };
        layers.configure(|_| UiValue::Null);
        layers
    }

    pub fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        self.placement.side = match prop("side").as_str() {
            Some("top") => PlacementSide::Above,
            Some("left") => PlacementSide::Left,
            Some("right") => PlacementSide::Right,
            Some("bottom") => PlacementSide::Below,
            _ if self.kind == ControlKind::Sheet => PlacementSide::Right,
            _ => PlacementSide::Below,
        };
        self.placement.align = match prop("align").as_str() {
            Some("center") => PlacementAlign::Center,
            Some("end") => PlacementAlign::End,
            _ => PlacementAlign::Start,
        };
        let positive = |name, default| {
            scalar(&prop(name))
                .map(|value| value as f32)
                .filter(|value| value.is_finite() && *value >= 0.0)
                .unwrap_or(default)
        };
        let flag = |name, default| prop(name).as_bool().unwrap_or(default);
        self.scrim = prop("scrim-color").as_color().unwrap_or(Color::TRANSPARENT);
        self.scrim_blur = positive("scrim-blur", 0.0);
        self.placement.gap = positive("placement-gap", if self.modal() { 0.0 } else { 8.0 });
        self.placement.margin = positive("placement-margin", if self.modal() { 0.0 } else { 4.0 });
        self.dismiss_escape = flag("dismiss-on-escape", true);
        self.dismiss_backdrop = self.kind != ControlKind::AlertDialog
            && flag("dismiss-on-backdrop", !self.hover_kind());
        self.dismiss_blur = !self.modal() && flag("dismiss-on-blur", true);
        self.dismiss_wheel =
            self.kind != ControlKind::AlertDialog && flag("dismiss-on-wheel", false);
        self.sloppy_outside_press = flag("sloppy-outside-press", false);
        self.interactive = self.kind != ControlKind::Tooltip || flag("interactive", false);
        self.follow_cursor = self.hover_kind() && flag("follow-cursor", false);
        self.delay = scalar(&prop("delay-ms"))
            .filter(|&value| value >= 0.0)
            .map_or(PATIENT_CLICK, |value| Duration::from_millis(value as u64));
        self.warm_group = prop("warm-group")
            .as_str()
            .map_or_else(SmolStr::default, SmolStr::new);
        self.swipe_threshold = positive("swipe-threshold", 48.0).max(1.0);
    }

    pub fn default_value(&self) -> UiValue {
        UiValue::Bool(false)
    }

    pub fn accepts(&self, value: &UiValue) -> bool {
        matches!(value, UiValue::Null | UiValue::Bool(_))
    }

    fn hover_kind(&self) -> bool {
        matches!(self.kind, ControlKind::Tooltip | ControlKind::HoverCard)
    }

    fn modal(&self) -> bool {
        matches!(
            self.kind,
            ControlKind::Dialog
                | ControlKind::AlertDialog
                | ControlKind::Sheet
                | ControlKind::Drawer
        )
    }

    fn at_edge(&self) -> bool {
        matches!(self.kind, ControlKind::Sheet | ControlKind::Drawer)
    }

    fn swipe_offset(&self) -> Option<f32> {
        self.swipe
            .filter(|swipe| swipe.claimed)
            .map(|swipe| swipe.offset)
            .or_else(|| self.recovery.map(|spring| spring.pos))
    }

    fn recover_swipe(&mut self, tree: &UiTree, previous: Option<Swipe>) {
        self.recovery = previous
            .filter(|swipe| swipe.claimed && swipe.offset != 0.0 && !tree.reduced_motion())
            .map(|swipe| SpringState::new(swipe.offset, 0.0));
    }

    fn spec(
        &self,
        tree: &UiTree,
        surface: NodeId,
        content: NodeId,
        anchor: Option<NodeId>,
        safe: Option<NodeId>,
    ) -> Layer {
        let kind = match self.kind {
            ControlKind::Tooltip => LayerKind::Tooltip,
            ControlKind::HoverCard => LayerKind::HoverCard,
            ControlKind::Popover => LayerKind::Popover,
            _ => LayerKind::Modal,
        };
        let mut placement = self.placement;
        let cursor = self
            .follow_cursor
            .then_some(self.hover.follow_point)
            .flatten();
        let target = if self.at_edge() {
            let extent = tree
                .surface_mapping(surface)
                .map(|mapping| mapping.logical_size())
                .or_else(|| {
                    tree.bounds(surface)
                        .map(|bounds| [bounds.width, bounds.height])
                })
                .filter(|extent| extent.iter().all(|value| *value > 0.0));
            if let Some([width, height]) = extent {
                let offset = self.swipe_offset().unwrap_or(0.0);
                let point = match placement.side {
                    PlacementSide::Above => [width * 0.5, offset],
                    PlacementSide::Below => [width * 0.5, height + offset],
                    PlacementSide::Left => [offset, height * 0.5],
                    PlacementSide::Right => [width + offset, height * 0.5],
                };
                if offset != 0.0 {
                    placement.adjustments.remove(match placement.side {
                        PlacementSide::Above | PlacementSide::Below => {
                            PlacementAdjustments::SLIDE_Y
                        }
                        PlacementSide::Left | PlacementSide::Right => PlacementAdjustments::SLIDE_X,
                    });
                }
                placement.side = match placement.side {
                    PlacementSide::Above => PlacementSide::Below,
                    PlacementSide::Below => PlacementSide::Above,
                    PlacementSide::Left => PlacementSide::Right,
                    PlacementSide::Right => PlacementSide::Left,
                };
                placement.align = PlacementAlign::Center;
                placement
                    .adjustments
                    .remove(PlacementAdjustments::FLIP_X | PlacementAdjustments::FLIP_Y);
                PlacementTarget::Point(point)
            } else {
                PlacementTarget::ViewportCenter
            }
        } else if self.modal() {
            PlacementTarget::ViewportCenter
        } else if let Some(point) = cursor {
            PlacementTarget::Point(point)
        } else {
            anchor.map_or(PlacementTarget::ViewportCenter, PlacementTarget::Anchor)
        };
        Layer::new(content, kind).with(|layer| {
            layer.anchor = anchor;
            layer.placement_target = Some(target);
            layer.placement = Some(placement);
            layer.initial_focus = safe;
            layer.initial_focus_or_root = self.kind == ControlKind::AlertDialog;
            layer.occlude = self.interactive;
            layer.safe_corridor = self.kind == ControlKind::Popover;
            layer.managed_dismissal = true;
            layer.hide_when_detached = anchor.is_some();
            layer.dismiss_on_escape = self.dismiss_escape;
            layer.dismiss_on_backdrop = self.dismiss_backdrop;
            layer.dismiss_on_blur = self.dismiss_blur;
            layer.dismiss_on_wheel = self.dismiss_wheel;
            if self.sloppy_outside_press {
                layer.outside_press = fret_core::behaviors::OutsidePressPolicy::Sloppy;
            }
            if self.modal() {
                layer.scrim_color = self.scrim;
                layer.backdrop_blur = self.scrim_blur;
            }
        })
    }

    pub fn project(&self, projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
        let writable = control.writable();
        let projection = || {
            let mut projection = Projection {
                pseudo: control.projected_state()
                    | if self.open.presented {
                        P::OPEN
                    } else {
                        P::empty()
                    },
                state: Some(if self.open.requested_open {
                    "open"
                } else {
                    "closed"
                }),
                ..Default::default()
            };
            if self.open.presented {
                projection.attr("data-presented", "true");
            }
            if self.at_edge() {
                projection.attr(
                    "data-edge",
                    match self.placement.side {
                        PlacementSide::Above => "top",
                        PlacementSide::Below => "bottom",
                        PlacementSide::Left => "left",
                        PlacementSide::Right => "right",
                    },
                );
            }
            if self.swipe.is_some_and(|swipe| swipe.claimed) {
                projection.attr("data-swiping", "true");
            }
            if let Some(offset) = self.swipe_offset() {
                projection.attr("data-swipe-offset", offset.to_string());
            }
            if self.recovery.is_some() {
                projection.attr("data-swipe-recovering", "true");
            }
            projection
        };
        projector.project(tree, control.spec, control.root, None, projection());
        for binding in &control.parts {
            let part = binding.owner.part;
            let mut next = projection();
            if part == TRIGGER {
                if self.kind == ControlKind::Tooltip {
                    next.semantics.described_by = self.content.filter(|_| self.open.presented);
                } else {
                    next.semantics.has_popup = Some(HasPopup::Dialog);
                    next.semantics.controls.extend(self.content);
                    next.semantics.actions = activatable(writable);
                }
            } else if matches!(part, CLOSE | SAFE_ACTION) {
                next.semantics.actions = activatable(writable && self.open.presented);
            }
            projector.project(tree, control.spec, binding.node, Some(part), next);
        }
    }
}

impl BaseRuntime {
    pub(super) fn configure_layer_parts(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        id: ControlId,
    ) {
        let control = &mut self.controls[id];
        let safe_focus = control
            .part(SAFE_ACTION)
            .map(|safe| (safe, mount.active_prop(store, safe, "focus-mode").is_some()));
        if let Behavior::Layers(layers) = &mut control.behavior {
            let previous = std::mem::replace(&mut layers.safe_focus, safe_focus);
            if let Some((safe, authored)) = safe_focus {
                if authored {
                    tree.set_control_focus_mode(safe, None);
                    tree.set_control_activation(safe, true);
                } else if safe_focus != previous {
                    activation(tree, safe, FocusMode::All, ControlKeys::empty());
                } else {
                    tree.set_control_activation(safe, true);
                }
            }
        }
    }

    /// Returns accepted open intent and the current presentation of an overlay control.
    pub fn overlay_state(&self, tree: &UiTree, id: ControlId) -> Option<OverlayOpenState> {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return None;
        }
        let Behavior::Layers(layers) = &self.controls.get(id)?.behavior else {
            return None;
        };
        let mut open = layers.open;
        open.set_presented(layers.content.is_some_and(|content| {
            tree.layers().contains(content) && !tree.pseudo_state(content).contains(P::EXITING)
        }));
        Some(open)
    }

    pub(super) fn sync_layers(&mut self, tree: &mut UiTree, id: ControlId) {
        let control = &mut self.controls[id];
        let root = control.root;
        let content = control.part(CONTENT);
        let handle = control.part(HANDLE).or(content);
        let trigger = control
            .part(TRIGGER)
            .filter(|&node| tree.kind(node).is_some());
        let safe = control
            .part(SAFE_ACTION)
            .filter(|&node| content.is_some_and(|content| within(tree, node, content)));
        let requested = control.accepted == UiValue::Bool(true);
        let key = control.edit_key();
        let issue = control.issue.is_some();
        let Behavior::Layers(layers) = &mut control.behavior else {
            return;
        };
        let previous_open = layers.open;
        if let Some((pending_key, attempt)) = layers.pending_dismissal
            && (key != Some(pending_key) || !requested || !tree.layers().contains(attempt.root))
        {
            layers.pending_dismissal = None;
            let accept = key.is_none() && !requested && !issue;
            let _ = layers.open.resolve_dismissal(tree, attempt, accept);
        }
        if layers.content != content {
            if let Some(previous) = layers.content {
                tree.unregister_layer(previous);
            }
            layers.content = content;
            layers.open.retire();
            cancel_swipe(tree, &mut layers.swipe);
            layers.recovery = None;
        }
        let Some(content) = content else {
            return;
        };
        let surface = tree.interaction_root(root);
        let live = tree.layer_surface(content) == Some(surface)
            && !tree.pseudo_state(content).contains(P::EXITING);
        if layers.open.presented && !live {
            layers.retired = requested;
            layers.open.retire();
        }
        let trigger_identity = trigger.map(|node| (node, tree.semantics_id(node)));
        if !requested {
            layers.retired = false;
            layers.trigger = None;
            if previous_open.requested_open && layers.hover_kind() {
                layers.hover.automatic = false;
                layers.hover.suppressed = layers.hover.interested();
            }
        } else if layers.trigger.is_some() && layers.trigger != trigger_identity {
            layers.retired = true;
        }
        let available = !tree
            .semantic_flags(root)
            .intersects(Flags::HIDDEN | Flags::DISABLED)
            && trigger.is_none_or(|node| {
                !tree
                    .semantic_flags(node)
                    .intersects(Flags::HIDDEN | Flags::DISABLED)
            });
        layers.open.set_requested_open(requested);
        for binding in &control.parts {
            match binding.owner.part {
                TRIGGER if layers.kind != ControlKind::Tooltip => {
                    activation(tree, binding.node, FocusMode::All, ControlKeys::empty())
                }
                TRIGGER if tree.focus_mode(binding.node) == FocusMode::None => {
                    let _ = tree.node_mut(binding.node).and_then(|mut node| {
                        node.edit_style(|style| style.focus_mode = FocusMode::All)
                    });
                }
                CLOSE => activation(tree, binding.node, FocusMode::All, ControlKeys::empty()),
                _ => {}
            }
        }
        if requested && available && !layers.retired && (layers.modal() || trigger.is_some()) {
            let layer = layers.spec(tree, surface, content, trigger, safe);
            if live {
                layers
                    .open
                    .set_presented(tree.update_open_layer(surface, layer) == Ok(true));
            } else {
                if tree
                    .layer_surface(content)
                    .is_some_and(|previous| previous != surface)
                {
                    let _ = tree.close_layer(content);
                }
                if layers.open.present(tree, surface, layer).is_ok() {
                    layers.trigger = trigger_identity;
                    if layers.hover_kind() {
                        layers.hover.shown_for = Duration::ZERO;
                        layers.hover.warm = Duration::ZERO;
                    }
                }
            }
        } else {
            let exiting = live && !requested && tree.retire_layer(content);
            if !exiting && (live || !tree.layers().is_layer_root(content)) {
                let _ = tree.park_layer(content);
            }
            layers.open.retire();
            cancel_swipe(tree, &mut layers.swipe);
            layers.recovery = None;
        }
        if previous_open.presented && !layers.open.presented && layers.hover_kind() {
            layers.hover.warm = WARM_GRACE;
        }
        let touch_target =
            handle.filter(|_| layers.kind == ControlKind::Drawer && layers.open.presented);
        if layers.touch_target != touch_target {
            if let Some(node) = layers.touch_target {
                tree.set_touch_drag(node, false);
            }
            if let Some(node) = touch_target {
                tree.set_touch_drag(node, true);
            }
            layers.touch_target = touch_target;
        }
        let busy = layers.open.presented
            || layers.swipe.is_some()
            || layers.hover.interested()
            || !layers.hover.warm.is_zero()
            || layers.hover.automatic;
        if busy {
            self.timed.insert(id);
        } else {
            self.timed.remove(&id);
        }
        if layers.recovery.is_some()
            || layers.hover.dwell.is_some_and(|delay| !delay.is_zero())
                && !layers.open.requested_open
            || layers
                .hover
                .pointer
                .is_some_and(|pointer| pointer.corridor.is_some_and(SafeCorridor::is_active))
            || layers.open.presented
                && layers.hover_kind()
                && layers.hover.shown_for < PATIENT_CLICK
        {
            tree.request_anim_frame(root);
        }
    }

    pub(super) fn retire_layers(&mut self, tree: &mut UiTree, id: ControlId) {
        if let Behavior::Layers(layers) = &mut self.controls[id].behavior {
            cancel_swipe(tree, &mut layers.swipe);
            if let Some(node) = layers.touch_target {
                tree.set_touch_drag(node, false);
            }
            if let Some(content) = layers.content {
                tree.unregister_layer(content);
            }
        }
        self.timed.remove(&id);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn activate_layers(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        let control = self.controls.get_mut(id)?;
        let Behavior::Layers(layers) = &mut control.behavior else {
            return None;
        };
        if !tree.can_interact_for_seat(surface, seat, target, Interaction::Activate) {
            return None;
        }
        let open = match self.owners.get(&target)?.part {
            TRIGGER => {
                let pointer = matches!(
                    source,
                    ChangeSource::Mouse | ChangeSource::Pen | ChangeSource::Ray3D
                );
                if layers.hover_kind()
                    && pointer
                    && (!layers.open.presented || layers.hover.shown_for < PATIENT_CLICK)
                {
                    if !layers.open.requested_open {
                        layers.hover.suppressed = true;
                        layers.hover.dwell = None;
                    }
                    return None;
                }
                !layers.open.requested_open
            }
            SAFE_ACTION | CLOSE if layers.open.presented => false,
            _ => return None,
        };
        if layers.hover_kind() {
            layers.hover.suppressed = !open;
            layers.hover.automatic = false;
        }
        self.write_layer(
            tree,
            store,
            LayerWrite {
                id,
                target,
                surface,
                seat,
                source,
                open,
                attempt: None,
                reason: fret_core::ChangeReason::TriggerToggle,
            },
        )
    }

    pub(super) fn dismiss_layers(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        attempt: DismissAttempt,
    ) -> bool {
        let Some(control) = self.controls.get(id) else {
            return false;
        };
        let Behavior::Layers(layers) = &control.behavior else {
            return false;
        };
        if layers.content != Some(attempt.root) {
            return false;
        }
        let allowed = layers.open.presented
            && (layers.kind != ControlKind::AlertDialog
                || attempt.reason != DismissReason::Backdrop);
        if !allowed
            || self
                .write_layer(
                    tree,
                    store,
                    LayerWrite {
                        id,
                        target: attempt.root,
                        surface: attempt.surface,
                        seat: attempt.seat,
                        source: attempt.source,
                        open: false,
                        attempt: Some(attempt),
                        reason: match attempt.reason {
                            DismissReason::Backdrop => fret_core::ChangeReason::OutsidePress,
                            DismissReason::Escape => fret_core::ChangeReason::Escape,
                            DismissReason::Blur => fret_core::ChangeReason::Blur,
                            DismissReason::Wheel => fret_core::ChangeReason::Wheel,
                        },
                    },
                )
                .is_none()
        {
            let _ = tree.resolve_dismiss_attempt(attempt, false);
        }
        true
    }

    fn write_layer(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        request: LayerWrite,
    ) -> Option<EditKey> {
        let control = self.controls.get(request.id)?;
        if !control.writable()
            || control.port.is_secret(store)
            || tree
                .semantic_flags(control.root)
                .intersects(Flags::HIDDEN | Flags::DISABLED | Flags::READ_ONLY)
            || control.accepted == UiValue::Bool(request.open)
        {
            return None;
        }
        let key = self.begin_edit(
            tree,
            request.id,
            crate::EditOrigin {
                target: request.target,
                surface: request.surface,
                seat: request.seat,
                source: request.source,
            },
            request.reason,
        )?;
        let control = &mut self.controls[request.id];
        let draft = control.draft.as_mut()?;
        draft.reason = request.reason;
        draft.value = UiValue::Bool(request.open);
        draft.mode = EditMode::Absolute(draft.value.clone());
        if let Behavior::Layers(layers) = &mut control.behavior {
            layers.pending_dismissal = request.attempt.map(|attempt| (key, attempt));
        }
        self.submit(tree, store, request.id)
    }

    pub(super) fn route_layers(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let attempts = input.tree.take_matching_dismiss_attempts(|attempt| {
            self.part_owner(attempt.root).is_some_and(|owner| {
                matches!(self.controls[owner.control].behavior, Behavior::Layers(_))
            })
        });
        let mut consumed = false;
        for attempt in attempts {
            if let Some(owner) = self.part_owner(attempt.root) {
                consumed |= self.dismiss_layers(input.tree, input.store, owner.control, attempt);
            }
        }
        let seat = input.event.seat();
        let mut ids: SmallVec<[ControlId; 8]> = self.timed.iter().copied().filter(|&id| {
            let control = &self.controls[id];
            matches!(&control.behavior, Behavior::Layers(layers) if layers.hover_kind() || layers.swipe.is_some())
                && input.tree.interaction_root(control.root) == input.surface
        }).collect();
        for target in [
            input.target,
            input.before,
            input.tree.focused_for_seat(seat),
        ]
        .into_iter()
        .flatten()
        {
            for node in std::iter::successors(Some(target), |&node| input.tree.parent(node)) {
                if let Some(id) = self.part_owner(node).map(|owner| owner.control)
                    && matches!(self.controls[id].behavior, Behavior::Layers(_))
                    && !ids.contains(&id)
                {
                    ids.push(id);
                }
            }
        }
        let mut hover_ids: SmallVec<[_; 4]> = SmallVec::new();
        for id in ids {
            let control = &mut self.controls[id];
            let trigger = control.part(TRIGGER);
            let content = control.part(CONTENT);
            let handle = control.part(HANDLE).or(content);
            let Behavior::Layers(layers) = &mut control.behavior else {
                continue;
            };
            if layers.kind == ControlKind::Drawer
                && layers.open.presented
                && let Some(handle) = handle
            {
                let previous = layers.swipe;
                let result = route_swipe(
                    input,
                    &mut layers.swipe,
                    handle,
                    SwipeDirection::from(layers.placement.side),
                    layers.swipe_threshold,
                    Some(SWIPE_FLING_SPEED),
                );
                if result.changed {
                    consumed |= result.consumed;
                    if layers.swipe.is_none() {
                        layers.recover_swipe(input.tree, previous);
                    } else if layers.swipe.is_some_and(|swipe| swipe.claimed) {
                        layers.recovery = None;
                    }
                    self.project(input.tree, id);
                }
                if let Some(source) = result.dismiss {
                    let _ = self.write_layer(
                        input.tree,
                        input.store,
                        LayerWrite {
                            id,
                            target: handle,
                            surface: input.surface,
                            seat,
                            source,
                            open: false,
                            attempt: None,
                            reason: fret_core::ChangeReason::Drag,
                        },
                    );
                }
            } else if layers.hover_kind()
                && let (Some(trigger), Some(content)) = (trigger, content)
            {
                let hover = &mut layers.hover;
                hover.update_pointer(
                    input,
                    trigger,
                    content,
                    layers.interactive,
                    layers.open.presented,
                    layers.delay,
                );
                if matches!(input.event, InputEvent::WindowFocus(false)) {
                    hover.focus = None;
                } else if !input.composing {
                    hover.focus = hover_focus(
                        input.tree,
                        input.surface,
                        trigger,
                        content,
                        layers.interactive && layers.open.presented,
                    );
                }
                hover_ids.push((hover.interested(), id));
            }
        }
        hover_ids.sort_unstable();
        for (_, id) in hover_ids {
            self.drive_hover(input.tree, input.store, id, input.surface);
        }
        consumed
    }

    pub(super) fn advance_layers(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        elapsed: Duration,
    ) {
        let control = &mut self.controls[id];
        let surface = tree.interaction_root(control.root);
        let trigger = control.part(TRIGGER);
        let content = control.part(CONTENT);
        let Behavior::Layers(layers) = &mut control.behavior else {
            return;
        };
        if layers.swipe.is_some_and(|swipe| !swipe.has_capture(tree)) {
            let previous = layers.swipe.take();
            layers.recover_swipe(tree, previous);
        }
        if let Some(swipe) = &mut layers.swipe {
            swipe.sample_elapsed = swipe.sample_elapsed.saturating_add(elapsed);
        }
        if let Some(spring) = &mut layers.recovery {
            spring.advance(elapsed.as_secs_f32(), 0.32, 1.0);
            if tree.reduced_motion() || spring.pos.abs() < 0.1 && spring.vel.abs() < 0.5 {
                layers.recovery = None;
            }
        }
        if layers.hover_kind() {
            let hover = &mut layers.hover;
            if layers.open.presented {
                hover.shown_for = hover.shown_for.saturating_add(elapsed).min(PATIENT_CLICK);
            }
            hover.warm = hover.warm.saturating_sub(elapsed);
            hover.dwell = hover
                .dwell
                .map(|remaining| remaining.saturating_sub(elapsed));
            if let Some(pointer) = &mut hover.pointer
                && let Some(corridor) = &mut pointer.corridor
            {
                corridor.tick(elapsed.as_secs_f32());
            }
            if let (Some(trigger), Some(content)) = (trigger, content) {
                if !tree.window_has_focus(surface)
                    || hover
                        .pointer
                        .is_some_and(|pointer| !tree.pointer_hover_eligible(pointer.id))
                    || !tree.can_interact_in(surface, trigger, Interaction::Pointer)
                {
                    hover.pointer = None;
                    hover.follow_point = None;
                }
                hover.focus = hover_focus(
                    tree,
                    surface,
                    trigger,
                    content,
                    layers.interactive && layers.open.presented,
                );
            }
            self.drive_hover(tree, store, id, surface);
        } else {
            self.project(tree, id);
        }
    }

    fn drive_hover(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        surface: NodeId,
    ) {
        let control = &self.controls[id];
        let Behavior::Layers(layers) = &control.behavior else {
            return;
        };
        let interested = layers.hover.interested()
            || control
                .part(CONTENT)
                .is_some_and(|content| tree.layers().active_descendant_lock(content));
        let warming = !layers.hover.warm.is_zero() || self.timed.iter().copied().any(|other| {
            let other = &self.controls[other];
            matches!(&other.behavior, Behavior::Layers(peer) if peer.hover_kind()
                && (peer.open.presented || !peer.hover.warm.is_zero()) && peer.warm_group == layers.warm_group)
                && tree.interaction_root(other.root) == surface
        });
        let target = control.part(TRIGGER);
        let ready = layers.hover.focus.is_some()
            || layers.hover.pointer.is_some_and(|pointer| {
                pointer.on_trigger && (warming || layers.hover.dwell == Some(Duration::ZERO))
            });
        let request_open = interested
            && ready
            && !layers.hover.suppressed
            && !layers.hover.automatic
            && !layers.open.requested_open;
        let draft_busy = control
            .draft_phase()
            .is_some_and(|phase| phase != crate::DraftPhase::Editing);
        let can_close =
            !interested && layers.hover.automatic && layers.open.requested_open && !draft_busy;
        let (seat, source) = layers.hover.focus.map_or_else(
            || {
                (
                    SeatId::PRIMARY,
                    layers
                        .hover
                        .pointer
                        .map_or(ChangeSource::Programmatic, |pointer| pointer.id.source()),
                )
            },
            |seat| (seat, tree.active_input_device_for_seat(seat).source()),
        );
        let Behavior::Layers(layers) = &mut self.controls[id].behavior else {
            return;
        };
        if !interested {
            layers.hover.dwell = None;
            layers.hover.suppressed = false;
            if !layers.open.requested_open && !draft_busy {
                layers.hover.automatic = false;
            }
        }
        if request_open || can_close {
            layers.hover.automatic = request_open;
            if let Some(target) = target {
                let _ = self.write_layer(
                    tree,
                    store,
                    LayerWrite {
                        id,
                        target,
                        surface,
                        seat,
                        source,
                        open: request_open,
                        attempt: None,
                        reason: fret_core::ChangeReason::Programmatic,
                    },
                );
            }
        }
        self.project(tree, id);
    }
}

struct LayerWrite {
    id: ControlId,
    target: NodeId,
    surface: NodeId,
    seat: SeatId,
    source: ChangeSource,
    open: bool,
    attempt: Option<DismissAttempt>,
    reason: fret_core::ChangeReason,
}

fn hover_focus(
    tree: &UiTree,
    surface: NodeId,
    trigger: NodeId,
    content: NodeId,
    interactive: bool,
) -> Option<SeatId> {
    if !tree.window_has_focus(surface) {
        return None;
    }
    tree.focused_seats().find_map(|(seat, node)| {
        (tree.focus_visible_for_seat(seat) && within(tree, node, trigger)
            || interactive && within(tree, node, content))
        .then_some(seat)
        .filter(|&seat| tree.can_interact_for_seat(surface, seat, node, Interaction::Focus))
    })
}

#[derive(Debug, Clone, Copy)]
pub(super) enum SwipeDirection {
    Left,
    Right,
    Up,
    Down,
}

impl From<PlacementSide> for SwipeDirection {
    fn from(side: PlacementSide) -> Self {
        match side {
            PlacementSide::Above => Self::Up,
            PlacementSide::Below => Self::Down,
            PlacementSide::Left => Self::Left,
            PlacementSide::Right => Self::Right,
        }
    }
}

impl SwipeDirection {
    fn axes(self, delta: [f32; 2]) -> (f32, f32, f32) {
        match self {
            Self::Left => (-delta[0], delta[1], -1.0),
            Self::Right => (delta[0], delta[1], 1.0),
            Self::Up => (-delta[1], delta[0], -1.0),
            Self::Down => (delta[1], delta[0], 1.0),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Swipe {
    pointer: PointerId,
    pub(super) owner: NodeId,
    pressed: NodeId,
    origin: [f32; 2],
    sample_elapsed: Duration,
    sample_distance: f32,
    velocity: f32,
    pub(super) offset: f32,
    pub(super) claimed: bool,
}

impl Swipe {
    pub(super) fn has_capture(self, tree: &UiTree) -> bool {
        let target = if self.claimed {
            self.owner
        } else {
            self.pressed
        };
        tree.pointer_capture(self.pointer)
            .is_some_and(|capture| capture.target == target)
    }

    fn sample(&mut self, distance: f32) {
        if self.sample_elapsed.is_zero() {
            return;
        }
        self.velocity = if self.sample_elapsed <= SWIPE_SAMPLE_WINDOW {
            (distance - self.sample_distance) / self.sample_elapsed.as_secs_f32().max(0.004)
        } else {
            0.0
        };
        self.sample_elapsed = Duration::ZERO;
        self.sample_distance = distance;
    }
}

pub(super) fn cancel_swipe(tree: &mut UiTree, swipe: &mut Option<Swipe>) {
    if let Some(swipe) = swipe.take().filter(|swipe| swipe.claimed) {
        let _ = tree.release_pointer_capture(swipe.pointer, swipe.owner);
    }
}

#[derive(Default)]
pub(super) struct SwipeResult {
    pub(super) changed: bool,
    pub(super) consumed: bool,
    pub(super) dismiss: Option<ChangeSource>,
}

pub(super) fn route_swipe(
    input: &mut RoutedInput<'_>,
    swipe: &mut Option<Swipe>,
    owner: NodeId,
    direction: SwipeDirection,
    threshold: f32,
    fling_speed: Option<f32>,
) -> SwipeResult {
    let tree = &mut *input.tree;
    if swipe.is_none() {
        if let InputEvent::PointerDown {
            id,
            point,
            button: PointerButton::Primary,
        } = *input.event
            && point.into_iter().all(f32::is_finite)
            && let Some(pressed) = input.target.filter(|&target| within(tree, target, owner))
            && let Some(capture) = tree.pointer_capture(id)
            && capture.target == pressed
            && tree.pointer_press_count(id).is_some()
        {
            *swipe = Some(Swipe {
                pointer: id,
                owner,
                pressed,
                origin: point,
                offset: 0.0,
                claimed: false,
                sample_elapsed: Duration::ZERO,
                sample_distance: 0.0,
                velocity: 0.0,
            });
            return SwipeResult {
                changed: true,
                ..Default::default()
            };
        }
        return SwipeResult::default();
    }
    let Some(mut gesture) = *swipe else {
        return SwipeResult::default();
    };
    let cancelled = matches!(
        input.event,
        InputEvent::WindowFocus(false) | InputEvent::Cancel { .. }
    ) || matches!(input.event, InputEvent::KeyDown { stroke, .. } if stroke.key == KeyCode::Escape)
        || matches!(*input.event, InputEvent::PointerCancel { id } if id == gesture.pointer);
    if let InputEvent::PointerUp {
        id,
        point,
        button: PointerButton::Primary,
    } = *input.event
        && id == gesture.pointer
    {
        let (distance, cross, _) =
            direction.axes([point[0] - gesture.origin[0], point[1] - gesture.origin[1]]);
        let held = gesture.claimed
            && input
                .capture_before
                .is_some_and(|capture| capture.target == gesture.owner)
            && input.target == Some(gesture.owner);
        let fling = fling_speed.is_some_and(|speed| {
            gesture.sample_elapsed < SWIPE_SAMPLE_WINDOW
                && gesture.velocity >= speed
                && distance >= gesture.offset.abs() - 1.0
                && distance > tree.gesture_slop(id)
        });
        *swipe = None;
        return SwipeResult {
            changed: true,
            consumed: held,
            dismiss: (held
                && distance.is_finite()
                && distance >= cross.abs()
                && (distance >= threshold || fling))
                .then(|| id.source()),
        };
    }
    if cancelled || !gesture.has_capture(tree) || gesture.owner != owner {
        cancel_swipe(tree, swipe);
        return SwipeResult {
            changed: true,
            consumed: gesture.claimed && cancelled,
            dismiss: None,
        };
    }
    if let InputEvent::PointerMove { id, point, .. } = *input.event
        && id == gesture.pointer
        && point.into_iter().all(f32::is_finite)
    {
        let (distance, cross, sign) =
            direction.axes([point[0] - gesture.origin[0], point[1] - gesture.origin[1]]);
        if !distance.is_finite() || !cross.is_finite() {
            return SwipeResult::default();
        }
        if !gesture.claimed {
            let slop = tree.gesture_slop(id);
            if distance < -slop || cross.abs() > slop && cross.abs() > distance {
                *swipe = None;
                return SwipeResult {
                    changed: true,
                    ..Default::default()
                };
            }
            if distance <= slop
                || !tree.capture_pointer(PointerCapture {
                    id,
                    target: owner,
                    button: PointerButton::Primary,
                    pointer_lock: false,
                    cancel_on_escape: true,
                })
            {
                return SwipeResult::default();
            }
        }
        gesture.sample(distance);
        *swipe = Some(Swipe {
            claimed: true,
            offset: distance.max(0.0) * sign,
            ..gesture
        });
        return SwipeResult {
            changed: true,
            consumed: true,
            dismiss: None,
        };
    }
    SwipeResult::default()
}
