use std::time::Duration;

use fret_core::{
    ChangeReason, ChangeSource, EditPhase, EventKind, FocusMode, GestureId, InputEvent, KeyCode,
    NodeId, OccupantId, PointerButton, PointerId, PseudoState as P, SeatId, TransactionId, UiTree,
    WakeReason,
    behaviors::{
        Interaction, Layer, LayerKind, Placement, PlacementAdjustments, PlacementAlign,
        PlacementSide, PlacementSize, PlacementTarget, SpringState,
    },
    input::{ControlKeys, InputDeviceId, PointerCapture, PointerLockCursor, SafeCorridor},
    semantics::{HasPopup, SemanticsFlags as Flags, SemanticsRole as Role},
    text::{TextLayoutCache, TextOverflow, WhiteSpace},
};
use fret_data::{
    DataStore, SandboxTags, UiValue,
    patch::MountedBlueprint,
    schema::{PropSpec, PropType},
};
use fret_render::Color;
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{BaseRuntime, RoutedInput, timers::TimedControls, within};
use crate::{
    ControlId, ControlKind, ControlPartSpec, ControlPortSpec, ControlProjector, ControlSpec,
    ControlState, DismissAttempt, DismissReason, EditKey, EditOrigin, EditProposal,
    OverlayOpenState, PartCardinality as Count, PartId, PortDelta, PortKind,
    controls::{Behavior, drag_number::scalar},
    overlay::present_managed_layer,
    projector::{Projection, activatable, activation},
    registry::{CONTENT, HANDLE, TRIGGER, project, schema_parts, value_ports},
    runtime::PointerContact,
};

const SAFE_ACTION: PartId = PartId("safe-action");
const CLOSE: PartId = PartId("close");
const AUTHORED_CLOSE: PartId = PartId("authored-close");
const OPEN: ControlPortSpec = ControlPortSpec {
    phase: fret_data::schema::PortPhase::Presence,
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
    "data-anchor-hidden",
    "data-instant",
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
    PropSpec::new("allow-alert-backdrop", PropType::Bool),
    PropSpec::new("dismiss-on-wheel", PropType::Bool),
    PropSpec::new("sloppy-outside-press", PropType::Bool),
    PropSpec::new("dismiss-on-blur", PropType::Bool),
    PropSpec::new("delay-ms", PropType::Scalar),
    PropSpec::new("warm-group", PropType::Text),
    PropSpec::new("interactive", PropType::Bool),
    PropSpec::new("follow-cursor", PropType::Bool),
    PropSpec::new("only-when-truncated", PropType::Bool),
    PropSpec::new("swipe-threshold", PropType::Scalar),
    PropSpec::new("swipe", PropType::Bool),
    PropSpec::new("delegate-open", PropType::Bool),
    PropSpec::new("delegate-close", PropType::Bool),
    PropSpec::new("delegate-dismiss", PropType::Bool),
    PropSpec::new("trigger-wrapper", PropType::Bool),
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
        ..ControlPartSpec::new(SAFE_ACTION.0, Count::ZeroOrOne)
    },
];
const DIALOG_PARTS: [ControlPartSpec; 5] = [
    ALERT_PARTS[0],
    ALERT_PARTS[1],
    ALERT_PARTS[2],
    ALERT_PARTS[3],
    ControlPartSpec::new(AUTHORED_CLOSE.0, Count::ZeroOrMore),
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
const TRIGGER_WRAPPER: &[crate::ProjectionSpec] =
    &[project(Some(TRIGGER), Role::Box, P::OPEN, ATTRS)];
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
    &DIALOG_PARTS,
    &schema_parts(DIALOG_PARTS),
    &[
        ROOT,
        BUTTON,
        DISMISS,
        DIALOG_CONTENT,
        project(Some(SAFE_ACTION), Role::Button, P::empty(), ATTRS),
        project(Some(AUTHORED_CLOSE), Role::Button, P::empty(), ATTRS),
    ],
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
pub(crate) const DRAWER: ControlSpec = ControlSpec {
    tag: "drawer",
    kind: ControlKind::Drawer,
    ..SHEET
};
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
    contact: PointerContact,
    point: [f32; 2],
    origin: [f32; 2],
    on_trigger: bool,
    on_content: bool,
    corridor: Option<HoverCorridor>,
    toward_trigger: bool,
}

impl HoverPointer {
    fn holds(self) -> bool {
        self.on_trigger || self.on_content || self.corridor.is_some()
    }
}

#[derive(Debug, Clone, Copy)]
struct HoverCorridor {
    geometry: SafeCorridor,
    sampled_at: Duration,
}

impl HoverCorridor {
    fn sample(&mut self, now: Duration) -> bool {
        self.geometry
            .tick(now.saturating_sub(self.sampled_at).as_secs_f32());
        self.sampled_at = now;
        self.geometry.is_active()
    }

    fn deadline(self) -> Duration {
        self.sampled_at
            .saturating_add(Duration::from_secs_f32(self.geometry.remaining_seconds()))
    }
}

#[derive(Debug, Default)]
struct Hover {
    pointer: Option<HoverPointer>,
    follow_point: Option<[f32; 2]>,
    focus: Option<SeatId>,
    suppressed_focus: Option<(SeatId, u64)>,
    dwell: Option<Duration>,
    warm: Option<Duration>,
    warm_open: bool,
    patient_after: Option<Duration>,
    automatic: bool,
    suppressed: bool,
    close_attempted: bool,
}

impl Hover {
    fn interested(&self) -> bool {
        self.focus.is_some() || self.pointer.is_some_and(HoverPointer::holds)
    }

    fn sample(&mut self, now: Duration) {
        self.warm = self.warm.filter(|&deadline| deadline > now);
        if let Some(pointer) = &mut self.pointer
            && let Some(mut corridor) = pointer.corridor
        {
            pointer.corridor = corridor.sample(now).then_some(corridor);
        }
    }

    fn rebase(&mut self, previous: Duration, now: Duration) {
        self.sample(previous);
        let rebase = |deadline: Duration| now.saturating_add(deadline.saturating_sub(previous));
        self.dwell = self.dwell.map(rebase);
        self.warm = self.warm.map(rebase);
        if let Some(pointer) = &mut self.pointer
            && let Some(corridor) = &mut pointer.corridor
        {
            corridor.sampled_at = now;
        }
    }

    fn reconcile_pointer(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        trigger: NodeId,
        content: NodeId,
        passthrough: bool,
    ) -> bool {
        let Some(pointer) = &mut self.pointer else {
            return false;
        };
        let (device, id) = pointer.contact;
        let hit = tree.pointer_hit_in_for_device(surface, device, id);
        let on_trigger = hit.is_some_and(|hit| within(tree, hit, trigger));
        let on_content = hit.is_some_and(|hit| within(tree, hit, content))
            || passthrough
                && pointer.on_content
                && layer_live(tree, content)
                && tree
                    .overlay_anchor_bounds(surface, content)
                    .is_some_and(|bounds| bounds.contains(pointer.point[0], pointer.point[1]));
        let lost_trigger = pointer.on_trigger && !on_trigger;
        let lost_content = pointer.on_content && !on_content;
        if lost_trigger || lost_content {
            pointer.on_trigger = on_trigger;
            pointer.on_content = on_content;
            pointer.corridor = None;
            self.dwell = None;
            self.follow_point = None;
            self.pointer = (on_trigger || on_content).then_some(*pointer);
        }
        lost_trigger || lost_content
    }

    fn update_pointer(
        &mut self,
        input: &RoutedInput<'_>,
        targets: (NodeId, NodeId),
        nearest: bool,
        passthrough: bool,
        open: bool,
        (now, delay): (Duration, Duration),
    ) {
        let device = input.pointer_device;
        let (id, point) = match *input.event {
            InputEvent::PointerMove { id, point, .. } if input.tree.pointer_hover_eligible(id) => {
                (id, point)
            }
            InputEvent::PointerLeave { id } | InputEvent::PointerCancel { id } => {
                if self
                    .pointer
                    .is_some_and(|pointer| pointer.contact == (device, id))
                {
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
        let (trigger, content) = targets;
        let on_trigger = nearest
            && input
                .target
                .is_some_and(|hit| within(input.tree, hit, trigger))
            && input
                .tree
                .can_interact_in(input.surface, trigger, Interaction::Pointer);
        let on_content = open
            && (input
                .target
                .is_some_and(|hit| within(input.tree, hit, content))
                || passthrough
                    && input.tree.visual_bounds(content).is_some_and(|bounds| {
                        point[0] >= bounds.x
                            && point[0] <= bounds.x + bounds.width
                            && point[1] >= bounds.y
                            && point[1] <= bounds.y + bounds.height
                    }));
        let contact = (device, id);
        let previous = self.pointer.filter(|pointer| pointer.contact == contact);
        let toward_trigger = previous.is_some_and(|pointer| {
            pointer.on_content || pointer.toward_trigger && !pointer.on_trigger
        });
        let corridor = if open && !on_trigger && !on_content {
            previous.and_then(|pointer| {
                let anchor = input.tree.overlay_anchor_bounds(input.surface, trigger)?;
                let popup = input.tree.overlay_anchor_bounds(input.surface, content)?;
                let placed = input.tree.layer_placement(content)?.side;
                let (bounds, side) = if toward_trigger {
                    (anchor, opposite(placed))
                } else {
                    (popup, placed)
                };
                let mut corridor = pointer.corridor.or_else(|| {
                    (pointer.on_trigger || pointer.on_content).then(|| HoverCorridor {
                        geometry: SafeCorridor::new(pointer.point),
                        sampled_at: now,
                    })
                })?;
                (corridor
                    .geometry
                    .advance(bounds, Some(side), pointer.point, point)
                    || corridor.geometry.is_active()
                        && in_hover_bridge(anchor, popup, placed, point))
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
            self.dwell = Some(now.saturating_add(delay));
        }
        if !on_trigger && !on_content && corridor.is_none() && previous.is_none() {
            return;
        }
        if on_trigger {
            self.follow_point = Some(point);
        } else if !on_content && corridor.is_none() {
            self.follow_point = None;
        }
        self.pointer = (on_trigger || on_content || corridor.is_some()).then_some(HoverPointer {
            contact,
            point,
            on_trigger,
            on_content,
            corridor,
            toward_trigger,
            origin: stable.map_or(point, |pointer| pointer.origin),
        });
    }
}

#[derive(Debug)]
pub(crate) struct Layers {
    scrim: Color,
    scrim_blur: f32,
    kind: ControlKind,
    requested_open: bool,
    content: Option<NodeId>,
    trigger: Option<OccupantId>,
    retired: bool,
    opening: Option<LayerOpening>,
    pending_close: Option<PendingClose>,
    exit_handlers: SmallVec<[(NodeId, u64); 2]>,
    guarded_revision: Option<u64>,
    anchor_hidden: bool,
    safe_focus: Option<(NodeId, bool)>,
    placement: Placement,
    dismiss_escape: bool,
    dismiss_backdrop: bool,
    allow_alert_backdrop: bool,
    dismiss_blur: bool,
    dismiss_wheel: bool,
    sloppy_outside_press: bool,
    follow_cursor: bool,
    interactive: bool,
    truncation: Option<Truncation>,
    delegate_open: bool,
    delegate_close: bool,
    delegate_dismiss: bool,
    trigger_wrapper: bool,
    delay: Duration,
    warm_group: SmolStr,
    hover: Hover,
    swipe_threshold: f32,
    swipe_enabled: bool,
    release: Option<Swipe>,
    swipe: Option<Swipe>,
    touch_target: Option<NodeId>,
    recovery: Option<SpringState>,
}

#[derive(Debug, Default)]
struct Truncation {
    measured: Option<TruncationSample>,
}

#[derive(Debug, Clone, Copy)]
struct TruncationSample {
    trigger: OccupantId,
    revision: u64,
    overflows: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LayerOpening {
    surface: NodeId,
    generation: u64,
    surface_parent: Option<NodeId>,
}

impl LayerOpening {
    fn current(tree: &UiTree, content: NodeId) -> Option<Self> {
        let surface = tree.layer_surface(content)?;
        Some(Self {
            surface,
            generation: tree.layer_open_generation(content)?,
            surface_parent: tree.parent(surface),
        })
    }
}

#[derive(Debug)]
struct PendingClose {
    key: EditKey,
    intent: DismissIntent,
    previous_source: ChangeSource,
    previous_reason: fret_core::ChangeReason,
}

impl PendingClose {
    fn matches_opening(&self, tree: &UiTree, surface: NodeId, content: NodeId) -> bool {
        self.intent.content.node == content
            && self.intent.surface.node == surface
            && self.intent.matches_opening(tree)
    }
}

impl Layers {
    pub fn new(kind: ControlKind) -> Self {
        let mut layers = Self {
            scrim: Color::TRANSPARENT,
            scrim_blur: 0.0,
            kind,
            requested_open: false,
            content: None,
            trigger: None,
            retired: false,
            opening: None,
            pending_close: None,
            exit_handlers: SmallVec::new(),
            guarded_revision: None,
            anchor_hidden: false,
            safe_focus: None,
            placement: Placement::default(),
            dismiss_escape: true,
            dismiss_backdrop: false,
            allow_alert_backdrop: false,
            dismiss_blur: false,
            dismiss_wheel: false,
            sloppy_outside_press: false,
            follow_cursor: false,
            interactive: false,
            truncation: None,
            delegate_open: false,
            delegate_close: false,
            delegate_dismiss: false,
            trigger_wrapper: false,
            delay: PATIENT_CLICK,
            warm_group: SmolStr::default(),
            hover: Hover::default(),
            swipe_threshold: 48.0,
            swipe_enabled: false,
            release: None,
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
        self.allow_alert_backdrop = flag("allow-alert-backdrop", false);
        self.dismiss_backdrop = flag("dismiss-on-backdrop", !self.hover_kind());
        self.dismiss_blur = !self.modal() && flag("dismiss-on-blur", true);
        self.dismiss_wheel = flag("dismiss-on-wheel", false);
        self.sloppy_outside_press = flag("sloppy-outside-press", false);
        self.interactive = self.kind != ControlKind::Tooltip || flag("interactive", false);
        if self.kind == ControlKind::Tooltip && flag("only-when-truncated", false) {
            self.truncation.get_or_insert_with(Truncation::default);
        } else {
            self.truncation = None;
        }
        self.delegate_open = flag("delegate-open", false);
        self.delegate_close = flag("delegate-close", false);
        self.delegate_dismiss = flag("delegate-dismiss", false);
        self.trigger_wrapper = flag("trigger-wrapper", false);
        self.follow_cursor = self.hover_kind() && flag("follow-cursor", false);
        self.delay = scalar(&prop("delay-ms"))
            .filter(|&value| value >= 0.0)
            .map_or(PATIENT_CLICK, |value| Duration::from_millis(value as u64));
        self.warm_group = prop("warm-group")
            .as_str()
            .map_or_else(SmolStr::default, SmolStr::new);
        self.swipe_threshold = positive("swipe-threshold", 48.0).max(1.0);
        self.swipe_enabled = self.at_edge() && flag("swipe", self.kind == ControlKind::Drawer);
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

    fn schedule_hover(
        &self,
        timed: &mut TimedControls,
        tree: &UiTree,
        id: ControlId,
        owner: NodeId,
        now: Duration,
    ) {
        let hover = &self.hover;
        let presented = self.presented(tree);
        let unavailable = self
            .truncation_allows_presentation(tree, self.trigger.map(|id| id.node))
            .is_some_and(|permitted| !permitted);
        let close_needed = (presented || unavailable)
            && hover.automatic
            && self.requested_open
            && !hover.interested()
            && !hover.close_attempted;
        let waiting_to_open = !self.requested_open
            && !hover.suppressed
            && hover.pointer.is_some_and(|pointer| pointer.on_trigger);
        let deadline = [
            close_needed.then_some(now),
            hover.dwell.filter(|_| waiting_to_open),
            hover.warm,
            hover
                .pointer
                .and_then(|pointer| pointer.corridor.map(HoverCorridor::deadline)),
        ]
        .into_iter()
        .flatten()
        .min();
        if let Some(deadline) = deadline {
            timed.schedule_deadline(tree, id, owner, WakeReason::Tooltip, deadline);
        } else {
            timed.remove(&id);
        }
    }

    fn truncation_allows_presentation(
        &self,
        tree: &UiTree,
        trigger: Option<NodeId>,
    ) -> Option<bool> {
        let Some(truncation) = &self.truncation else {
            return Some(true);
        };
        let Some(trigger) = trigger.and_then(|node| tree.occupant_id(node)) else {
            return Some(false);
        };
        truncation
            .measured
            .filter(|sample| {
                sample.trigger == trigger && sample.revision == tree.settled_layout_revision()
            })
            .map_or_else(
                || trigger_overflows(tree, trigger.node, None),
                |sample| sample.overflows,
            )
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

    fn alert(&self, tree: &UiTree, content: NodeId) -> bool {
        self.kind == ControlKind::AlertDialog
            || self.kind == ControlKind::Dialog
                && tree
                    .authored_semantics(content)
                    .is_some_and(|node| node.role == Role::AlertDialog)
    }

    fn dismisses_on_backdrop(&self, alert: bool) -> bool {
        if alert {
            self.allow_alert_backdrop
        } else {
            self.dismiss_backdrop
        }
    }

    fn at_edge(&self) -> bool {
        matches!(self.kind, ControlKind::Sheet | ControlKind::Drawer)
    }

    fn presented(&self, tree: &UiTree) -> bool {
        self.content.is_some_and(|node| layer_live(tree, node))
    }

    fn surface(&self, tree: &UiTree, root: NodeId) -> NodeId {
        let surface = tree.interaction_root(root);
        let Some(opening) = self.opening else {
            return surface;
        };
        if self.presented(tree) {
            if within(tree, surface, opening.surface) {
                return opening.surface;
            }
        } else if surface == opening.surface
            && let Some(parent) = tree
                .parent(surface)
                .filter(|&parent| Some(parent) != opening.surface_parent)
        {
            // The former standalone input root may still be the last dispatch root.
            return tree.interaction_root(parent);
        }
        surface
    }

    fn swipe_offset(&self) -> Option<f32> {
        self.swipe
            .filter(|swipe| swipe.claimed)
            .map(|swipe| swipe.offset)
            .or_else(|| self.release.map(|swipe| swipe.offset))
            .or_else(|| self.recovery.map(|spring| spring.pos))
    }

    fn has_exit_event(&self, tree: &UiTree, node: NodeId, event: &EventKind) -> bool {
        tree.authored_handler(node, event).map_or_else(
            || tree.has_node_event(node, event),
            |handler| self.exit_handlers.contains(&(node, handler)),
        )
    }

    fn swipe_extent(&self, tree: &UiTree, content: NodeId) -> Option<f32> {
        let bounds = tree.local_bounds(content)?;
        let extent = match self.placement.side {
            PlacementSide::Above | PlacementSide::Below => bounds.height,
            PlacementSide::Left | PlacementSide::Right => bounds.width,
        };
        (extent > 0.0).then_some(extent)
    }

    fn recover_swipe(&mut self, tree: &UiTree, previous: Option<Swipe>) {
        self.recovery = previous
            .filter(|swipe| {
                swipe.is_live(tree)
                    && swipe.claimed
                    && swipe.offset != 0.0
                    && !tree.reduced_motion()
            })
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
                placement.side = opposite(placement.side);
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
        let alert = self.alert(tree, content);
        Layer::new(content, kind).with(|layer| {
            layer.anchor = anchor;
            layer.placement_target = Some(target);
            layer.placement = Some(placement);
            layer.initial_focus = safe;
            layer.initial_focus_or_root = alert;
            layer.occlude = self.interactive;
            layer.safe_corridor = self.kind == ControlKind::Popover;
            layer.managed_dismissal = true;
            layer.click_through_dismiss = self.kind == ControlKind::Popover;
            if self.kind == ControlKind::Popover {
                layer.placement_size = PlacementSize::FIT_AVAILABLE_MAIN;
            }
            layer.hide_when_detached = !self.modal() && anchor.is_some();
            layer.dismiss_on_escape = self.dismiss_escape;
            layer.dismiss_on_backdrop = self.dismisses_on_backdrop(alert);
            layer.dismiss_on_blur = self.dismiss_blur;
            layer.dismiss_on_wheel = !alert && self.dismiss_wheel;
            if self.sloppy_outside_press {
                layer.outside_press = fret_core::behaviors::OutsidePressPolicy::Sloppy;
            }
            if self.modal() {
                layer.scrim_color = self.scrim;
                layer.backdrop_blur = self.scrim_blur;
                if let Some(offset) = self.swipe_offset()
                    && let Some(extent) = self.swipe_extent(tree, content)
                {
                    layer.scrim_opacity = 1.0 - (offset.abs() / extent).min(1.0);
                }
            }
        })
    }

    pub fn project(&self, projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
        let writable = control.writable();
        let presented = self.content.is_some_and(|node| layer_live(tree, node));
        if self.kind == ControlKind::Tooltip
            && let Some(content) = self.content
        {
            projector.project_description(
                tree,
                content,
                control.part(TRIGGER).filter(|_| presented),
            );
        }
        let projection = || {
            // The open port controls presentation. It does not govern edits inside the overlay.
            let mut pseudo = control.projected_state() - P::READ_ONLY;
            pseudo.set(P::OPEN, presented);
            let mut projection = Projection {
                pseudo,
                state: Some(if self.requested_open {
                    "open"
                } else {
                    "closed"
                }),
                ..Default::default()
            };
            if presented {
                projection.attr("data-presented", "true");
            }
            if self.anchor_hidden {
                projection.attr("data-anchor-hidden", "true");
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
            if part == CONTENT && self.requested_open && self.hover.warm_open {
                next.attr("data-instant", "group");
            }
            if part == TRIGGER && self.kind != ControlKind::Tooltip {
                next.semantics.has_popup = Some(HasPopup::Dialog);
                next.semantics.controls.extend(self.content);
                next.semantics.actions =
                    activatable(!self.trigger_wrapper && (writable || self.delegate_open));
            } else if part == AUTHORED_CLOSE {
                let actionable = self.has_exit_event(tree, binding.node, &EventKind::Click);
                next.semantics.actions = activatable(presented && actionable);
                next.pseudo.set(P::DISABLED, !actionable);
            } else if matches!(part, CLOSE | SAFE_ACTION) {
                let delegated = self.has_exit_event(tree, binding.node, &EventKind::Click)
                    || self.content.is_some_and(|content| {
                        self.has_exit_event(tree, content, &EventKind::Dismiss)
                    });
                next.semantics.actions = activatable(presented && (writable || delegated));
                next.pseudo.set(P::DISABLED, !writable && !delegated);
            }
            let spec = if part == TRIGGER && self.trigger_wrapper {
                &ControlSpec {
                    projections: TRIGGER_WRAPPER,
                    ..*control.spec
                }
            } else if part == CONTENT
                && self.kind == ControlKind::Dialog
                && tree
                    .authored_semantics(binding.node)
                    .is_some_and(|node| node.role == Role::AlertDialog)
            {
                &ControlSpec {
                    projections: ALERT_DIALOG.projections,
                    ..*control.spec
                }
            } else {
                control.spec
            };
            projector.project(tree, spec, binding.node, Some(part), next);
        }
    }
}

impl BaseRuntime {
    pub(super) fn rebase_layer_deadlines(
        &mut self,
        tree: &UiTree,
        previous: Duration,
        now: Duration,
    ) {
        for &id in &self.anchored_overlays {
            if let Some(control) = self.controls.get_mut(id)
                && let Behavior::Layers(layers) = &mut control.behavior
            {
                layers.hover.patient_after = layers
                    .hover
                    .patient_after
                    .filter(|&deadline| deadline > previous)
                    .map(|deadline| now.saturating_add(deadline - previous));
            }
        }
        let active: SmallVec<[_; 4]> = self.timed.iter().copied().collect();
        for id in active {
            let control = &mut self.controls[id];
            if let Behavior::Layers(layers) = &mut control.behavior
                && layers.hover_kind()
            {
                layers.hover.rebase(previous, now);
                layers.schedule_hover(&mut self.timed, tree, id, control.root, now);
            }
        }
    }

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
            layers.exit_handlers.clear();
            for part in &control.parts {
                let event = match part.owner.part {
                    CONTENT => EventKind::Dismiss,
                    CLOSE | AUTHORED_CLOSE | SAFE_ACTION => EventKind::Click,
                    _ => continue,
                };
                if store.has_deliverable_event(tree, part.node, &event)
                    && let Some(handler) = tree.authored_handler(part.node, &event)
                {
                    layers.exit_handlers.push((part.node, handler));
                }
            }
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
        Some(OverlayOpenState {
            requested_open: layers.requested_open,
            presented: layers.presented(tree),
        })
    }

    pub(super) fn sync_layers(&mut self, tree: &mut UiTree, id: ControlId) {
        let control = &self.controls[id];
        if let Behavior::Layers(layers) = &control.behavior
            && let Some(pending) = &layers.pending_close
            && control.edit_key() == Some(pending.key)
        {
            let surface = layers.surface(tree, control.root);
            let content = control.part(CONTENT);
            let trigger = control.part(TRIGGER);
            let anchor_changed = !layers.modal()
                && (layers.trigger != trigger.and_then(|node| tree.occupant_id(node))
                    || trigger.is_some_and(|node| !anchor_visible(tree, surface, node)));
            let same_opening =
                content.is_some_and(|node| pending.matches_opening(tree, surface, node));
            let blocked = same_opening
                && layers.modal()
                && content.is_some_and(|node| top_modal(tree, surface, node) != Some(node));
            if layers.content != content
                || anchor_changed
                || !same_opening
                || !pending.intent.is_current(tree)
                || blocked
                || tree
                    .semantic_flags(control.root)
                    .intersects(Flags::HIDDEN | Flags::DISABLED)
            {
                self.cancel_layer_close(tree, id, blocked);
            }
        }
        let now = self.timed.now(tree);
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
        let mut requested = control.controlled_value().accepted.as_bool() == Some(true);
        let revision = control.revision;
        let key = control.edit_key();
        let issue = control.issue.is_some();
        let bound = matches!(control.port, crate::ValuePort::TwoWay { .. });
        let writable = control.writable();
        let public = !control.value_state.secret;
        let Behavior::Layers(layers) = &mut control.behavior else {
            return;
        };
        let was_presented = layers.opening.is_some();
        let was_requested = layers.requested_open;
        if layers.content != content {
            if let Some(previous) = layers.content {
                tree.unregister_layer(previous);
            }
            layers.content = content;
            layers.opening = None;
            cancel_swipe(tree, &mut layers.swipe);
            layers.recovery = None;
        }
        let Some(content) = content else {
            self.anchored_overlays.remove(&id);
            return;
        };
        let surface = layers.surface(tree, root);
        let trigger_identity = trigger.and_then(|node| tree.occupant_id(node));
        let live = tree.layer_surface(content) == Some(surface) && layer_live(tree, content);
        if let Some(pending) = &layers.pending_close
            && (key != Some(pending.key) || issue || !live)
        {
            let same_opening = pending.matches_opening(tree, surface, content);
            let accepted = key.is_none() && !requested && !issue;
            let accept = accepted && same_opening;
            let committed = if let Some(attempt) = pending.intent.attempt {
                tree.resolve_managed_dismiss_attempt(attempt, accept) && accept
            } else {
                accept && (!layers.modal() || top_modal(tree, surface, content) == Some(content))
            };
            if accepted && !committed && live {
                layers.guarded_revision = Some(revision);
                control.value_state.source = pending.previous_source;
                control.value_state.reason = pending.previous_reason;
                self.delta.ports.retain(|change| {
                    !matches!(change, PortDelta::ValueChanged {
                        control, current: UiValue::Bool(false), revision: changed_revision, ..
                    } if *control == id && *changed_revision == revision)
                });
            }
            if !committed && let Some(release) = layers.release.take() {
                layers.recover_swipe(tree, Some(release));
            }
            if issue && layers.hover_kind() && layers.hover.automatic && !layers.hover.interested()
            {
                layers.hover.close_attempted = true;
            }
            layers.pending_close = None;
        }
        if layers.guarded_revision != Some(revision) {
            layers.guarded_revision = None;
        } else {
            control.value_state.accepted = UiValue::Bool(true);
            requested = true;
        }
        let live = tree.layer_surface(content) == Some(surface) && layer_live(tree, content);
        if let Some(opening) = layers.opening.filter(|_| !live) {
            let attached = opening.surface != surface
                && within(tree, root, opening.surface)
                && within(tree, opening.surface, surface);
            layers.retired =
                requested && !attached && (layers.modal() || layers.trigger != trigger_identity);
            layers.opening = None;
        }
        if !requested {
            layers.retired = false;
            layers.trigger = None;
            if was_requested && layers.hover_kind() {
                layers.hover.automatic = false;
                layers.hover.suppressed = layers.hover.interested();
            }
        } else if !layers.modal() && layers.trigger.is_some() && layers.trigger != trigger_identity
        {
            layers.retired = true;
        }
        if (requested || layers.truncation.is_some())
            && !layers.retired
            && (layers.modal() || trigger.is_some())
        {
            self.anchored_overlays.insert(id);
        } else {
            self.anchored_overlays.remove(&id);
        }
        let available = !tree
            .semantic_flags(root)
            .intersects(Flags::HIDDEN | Flags::DISABLED)
            && (layers.modal()
                || trigger.is_none_or(|node| {
                    !tree
                        .semantic_flags(node)
                        .intersects(Flags::HIDDEN | Flags::DISABLED)
                }));
        layers.anchor_hidden = requested
            && !layers.modal()
            && !layers.retired
            && trigger.is_some_and(|node| !anchor_visible(tree, surface, node));
        layers.requested_open = requested;
        for binding in &control.parts {
            match binding.owner.part {
                TRIGGER if layers.trigger_wrapper => {}
                TRIGGER if layers.kind != ControlKind::Tooltip => {
                    activation(tree, binding.node, FocusMode::All, ControlKeys::empty())
                }
                TRIGGER if tree.focus_mode(binding.node) == FocusMode::None => {
                    let _ = tree.node_mut(binding.node).and_then(|mut node| {
                        node.edit_style(|style| style.focus_mode = FocusMode::All)
                    });
                }
                CLOSE | AUTHORED_CLOSE => {
                    activation(tree, binding.node, FocusMode::All, ControlKeys::empty());
                }
                _ => {}
            }
        }
        let has_dismiss_delegate = layers.has_exit_event(tree, content, &EventKind::Dismiss);
        let has_exit = !layers.modal()
            || writable && !layers.delegate_dismiss
            || public
                && has_dismiss_delegate
                && (layers.swipe_enabled
                    || layers.dismiss_escape
                    || layers.dismisses_on_backdrop(layers.alert(tree, content)))
            || control.parts.iter().any(|binding| {
                matches!(binding.owner.part, CLOSE | AUTHORED_CLOSE | SAFE_ACTION)
                    && (layers.has_exit_event(tree, binding.node, &EventKind::Click)
                        || public
                            && has_dismiss_delegate
                            && !layers.delegate_close
                            && matches!(binding.owner.part, CLOSE | SAFE_ACTION))
                    && interactive_modal_close(tree, binding.node, content)
            });
        // Placement can advance the layout revision without changing the trigger text.
        // Keep a live opening while waiting for a current text measurement.
        let permitted = layers
            .truncation_allows_presentation(tree, trigger)
            .unwrap_or(live);
        if !permitted {
            layers.hover.dwell = None;
        }
        if requested
            && has_exit
            && available
            && permitted
            && !layers.retired
            && !layers.anchor_hidden
            && (layers.modal() || trigger.is_some())
        {
            if !live && layers.release.is_some() {
                let release = layers.release.take();
                if tree.pseudo_state(content).contains(P::EXITING) {
                    layers.recover_swipe(tree, release);
                }
            }
            let mut layer = layers.spec(tree, surface, content, trigger, safe);
            if layers.modal() && layers.delegate_open && has_dismiss_delegate && bound {
                layer.dismiss_open_target = Some(root);
            }
            if live {
                let _ = tree.update_open_layer(surface, layer);
                layers.opening = LayerOpening::current(tree, content);
            } else {
                if tree
                    .layer_surface(content)
                    .is_some_and(|previous| previous != surface)
                {
                    let _ = tree.close_layer(content);
                }
                if present_managed_layer(tree, surface, layer).is_ok() {
                    layers.opening = LayerOpening::current(tree, content);
                    layers.trigger = trigger_identity;
                    if layers.hover_kind() {
                        layers.hover.dwell = None;
                        layers.hover.patient_after = Some(now.saturating_add(PATIENT_CLICK));
                        layers.hover.warm = None;
                    }
                }
            }
        } else {
            let exiting = live && !requested && tree.retire_layer(content);
            if !exiting && (live || !tree.layers().is_layer_root(content)) {
                let _ = tree.park_layer(content);
            }
            layers.opening = None;
            cancel_swipe(tree, &mut layers.swipe);
            if !tree.pseudo_state(content).contains(P::EXITING) {
                layers.release = None;
            }
            layers.recovery = None;
        }
        let presented = layers.presented(tree);
        if !layers.requested_open && key.is_none() {
            layers.hover.warm_open = false;
        }
        if was_presented && !presented && layers.hover_kind() {
            layers.hover.warm = Some(now.saturating_add(WARM_GRACE));
            layers.hover.patient_after = None;
        }
        let touch_target = handle.filter(|_| layers.swipe_enabled && presented);
        if layers.touch_target != touch_target {
            if let Some(node) = layers.touch_target {
                tree.set_touch_drag(node, false);
            }
            if let Some(node) = touch_target {
                tree.set_touch_drag(node, true);
            }
            layers.touch_target = touch_target;
        }
        if layers.recovery.is_some() || layers.swipe.is_some() {
            if self.timed.insert(tree, id, root) {
                tree.request_anim_frame(root);
            } else {
                cancel_swipe(tree, &mut layers.swipe);
                layers.recovery = None;
            }
        } else {
            layers.schedule_hover(&mut self.timed, tree, id, root, now);
        }
        if layers.modal() && presented && !live {
            self.validate_pending_layer_closes(tree, surface);
        }
    }

    fn cancel_layer_close(&mut self, tree: &mut UiTree, id: ControlId, blocked: bool) {
        let control = &mut self.controls[id];
        let Behavior::Layers(layers) = &mut control.behavior else {
            return;
        };
        let Some(pending) = layers.pending_close.take() else {
            return;
        };
        pending.intent.reject(tree);
        let release = layers.release.take();
        layers.recover_swipe(tree, release);
        if control.edit_key() == Some(pending.key) {
            self.cancel(tree, id, false);
            if blocked {
                self.controls[id].issue =
                    Some(crate::WriteIssue::Rejected(crate::WriteRejection {
                        code: "layer-blocked".into(),
                        message: "Another modal owns dismissal".into(),
                    }));
            }
        }
    }

    fn validate_pending_layer_closes(&mut self, tree: &mut UiTree, surface: NodeId) {
        let cancelled: SmallVec<[(ControlId, bool); 4]> = self
            .active_edits
            .iter()
            .filter_map(|&id| {
                let control = self.controls.get(id)?;
                if !control.waiting_for_receipt() {
                    return None;
                }
                let key = control.draft.as_ref()?.key;
                let Behavior::Layers(layers) = &control.behavior else {
                    return None;
                };
                let pending = layers.pending_close.as_ref()?;
                if pending.key != key || layers.surface(tree, control.root) != surface {
                    return None;
                }
                let content = control.part(CONTENT);
                let current =
                    content.is_some_and(|content| pending.matches_opening(tree, surface, content));
                let blocked = current
                    && layers.modal()
                    && content.is_some_and(|node| top_modal(tree, surface, node) != Some(node));
                (!current || blocked || !pending.intent.is_current(tree)).then_some((id, blocked))
            })
            .collect();
        for (id, blocked) in cancelled {
            self.cancel_layer_close(tree, id, blocked);
            self.project(tree, id);
        }
    }

    /// Reconciles overlay anchors after the surface's scroll or layout geometry changes.
    pub fn sync_overlay_layout(&mut self, tree: &mut UiTree, surface: NodeId) {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return;
        }
        self.validate_pending_layer_closes(tree, surface);
        self.sync_overlay_anchors(tree, Some(surface));
    }

    pub(super) fn reconcile_pending_layer_hover(&mut self, tree: &mut UiTree) {
        if !self.anchored_overlays.is_empty() && tree.has_pending_pointer_hover() {
            tree.reconcile_active_pointer_hover();
            self.sync_layer_hover_pointers(tree, None);
        }
    }

    fn sync_layer_hover_pointers(&mut self, tree: &UiTree, surface: Option<NodeId>) {
        for &id in &self.anchored_overlays {
            let Some(control) = self.controls.get_mut(id) else {
                continue;
            };
            let (Some(trigger), Some(content)) = (control.part(TRIGGER), control.part(CONTENT))
            else {
                continue;
            };
            let Behavior::Layers(layers) = &mut control.behavior else {
                continue;
            };
            let owner = layers.surface(tree, control.root);
            if surface.is_none_or(|surface| surface == owner)
                && layers.hover_kind()
                && layers.hover.reconcile_pointer(
                    tree,
                    owner,
                    trigger,
                    content,
                    !layers.interactive,
                )
            {
                let now = self.timed.now(tree);
                layers.schedule_hover(&mut self.timed, tree, id, control.root, now);
            }
        }
    }

    pub(super) fn sync_overlay_anchors(&mut self, tree: &mut UiTree, surface: Option<NodeId>) {
        self.sync_layer_hover_pointers(tree, surface);
        let changed: SmallVec<[ControlId; 4]> = self
            .anchored_overlays
            .iter()
            .filter_map(|&id| {
                let control = self.controls.get(id)?;
                let owner = match &control.behavior {
                    Behavior::Layers(layers) => layers.surface(tree, control.root),
                    _ => tree.interaction_root(control.root),
                };
                if surface.is_some_and(|surface| owner != surface) {
                    return None;
                }
                let Behavior::Layers(layers) = &control.behavior else {
                    return (self.detached_menu(tree, id) || self.detached_collection(tree, id))
                        .then_some(id);
                };
                let trigger = control
                    .part(TRIGGER)
                    .filter(|&node| tree.kind(node).is_some());
                let opening = layers
                    .content
                    .and_then(|node| LayerOpening::current(tree, node));
                let anchor_changed = layers.requested_open
                    && !layers.modal()
                    && (layers.trigger.is_some_and(|identity| {
                        Some(identity) != trigger.and_then(|node| tree.occupant_id(node))
                    }) || layers.anchor_hidden
                        != trigger.is_some_and(|node| !anchor_visible(tree, owner, node)));
                (opening != layers.opening
                    || opening.is_some_and(|opening| opening.surface != owner)
                    || anchor_changed)
                    .then_some(id)
            })
            .collect();
        for id in changed {
            self.project(tree, id);
        }
    }

    pub(super) fn sync_tooltip_truncation(
        &mut self,
        tree: &mut UiTree,
        mut text: Option<&mut TextLayoutCache>,
    ) {
        let revision = tree.settled_layout_revision();
        let mut pending = SmallVec::<[_; 4]>::new();
        for &id in &self.anchored_overlays {
            let control = &self.controls[id];
            let Behavior::Layers(layers) = &control.behavior else {
                continue;
            };
            let Some(truncation) = &layers.truncation else {
                continue;
            };
            let Some(trigger) = control
                .part(TRIGGER)
                .and_then(|node| tree.occupant_id(node))
            else {
                continue;
            };
            if truncation.measured.is_none_or(|sample| {
                sample.revision != revision
                    || sample.trigger != trigger
                    || (sample.overflows.is_none() && text.is_some())
            }) {
                pending.push((id, trigger));
            }
        }
        for (id, trigger) in pending {
            // Projecting an earlier tooltip can publish new placement metrics.
            let revision = tree.settled_layout_revision();
            let control = &mut self.controls[id];
            let Behavior::Layers(layers) = &mut control.behavior else {
                continue;
            };
            let Some(truncation) = &mut layers.truncation else {
                continue;
            };
            let overflows = trigger_overflows(tree, trigger.node, text.as_deref_mut());
            let previous = truncation.measured.replace(TruncationSample {
                trigger,
                revision,
                overflows,
            });
            let Some(overflows) = overflows else { continue };
            let changed = previous.is_none_or(|sample| {
                sample.trigger != trigger || sample.overflows != Some(overflows)
            });
            let waiting = if layers.requested_open {
                !layers.presented(tree)
            } else {
                layers.hover.interested() && layers.hover.dwell.is_none()
            };
            if !(changed || overflows && waiting) {
                continue;
            }
            self.project(tree, id);
            let control = &mut self.controls[id];
            let (Some(trigger), Some(content)) = (control.part(TRIGGER), control.part(CONTENT))
            else {
                continue;
            };
            let Behavior::Layers(layers) = &mut control.behavior else {
                continue;
            };
            if layers.requested_open || !overflows {
                continue;
            }
            let surface = layers.surface(tree, control.root);
            let hover = &mut layers.hover;
            hover.reconcile_pointer(tree, surface, trigger, content, !layers.interactive);
            let now = self.timed.now(tree);
            if hover.pointer.is_some_and(|pointer| pointer.on_trigger) && hover.dwell.is_none() {
                hover.dwell = Some(now.saturating_add(layers.delay));
            }
            if hover.focus.is_some() && !hover.suppressed && !hover.automatic {
                self.timed
                    .schedule_deadline(tree, id, control.root, WakeReason::Tooltip, now);
            } else {
                layers.schedule_hover(&mut self.timed, tree, id, control.root, now);
            }
        }
    }

    pub(super) fn retire_layers(&mut self, tree: &mut UiTree, id: ControlId) {
        self.anchored_overlays.remove(&id);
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
                if layers.kind == ControlKind::Tooltip
                    || layers.delegate_open && !layers.requested_open
                {
                    return None;
                }
                let pointer = matches!(
                    source,
                    ChangeSource::Mouse | ChangeSource::Pen | ChangeSource::Ray3D
                );
                if layers.hover_kind()
                    && pointer
                    && (!layers.presented(tree)
                        || layers
                            .hover
                            .patient_after
                            .is_some_and(|deadline| deadline > self.timed.now(tree)))
                {
                    if !layers.requested_open {
                        layers.hover.suppressed = true;
                        layers.hover.dwell = None;
                    }
                    return None;
                }
                !layers.requested_open
            }
            SAFE_ACTION | CLOSE if layers.presented(tree) && !layers.delegate_close => false,
            _ => return None,
        };
        if layers.hover_kind() && open {
            layers.hover.suppressed = false;
            layers.hover.automatic = false;
        }
        let reason = ChangeReason::TriggerToggle;
        if !open {
            let intent = DismissIntent::new(
                tree,
                EditOrigin {
                    target: layers.content?,
                    surface,
                    seat,
                    source,
                },
                reason,
            )?;
            return self
                .request_layer_close(tree, store, id, target, intent)
                .edit();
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
                dismiss: None,
                reason,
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
        if let Some(intent) = DismissIntent::from_attempt(tree, attempt) {
            self.request_layer_close(tree, store, id, attempt.root, intent);
        } else {
            let _ = tree.resolve_dismiss_attempt(attempt, false);
        }
        true
    }

    fn request_layer_close(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        target: NodeId,
        intent: DismissIntent,
    ) -> LayerDismiss {
        let control = &self.controls[id];
        let Behavior::Layers(layers) = &control.behavior else {
            return LayerDismiss::Rejected;
        };
        let content = intent.content.node;
        let surface = intent.surface.node;
        if !intent.is_current(tree)
            || !layers.presented(tree)
            || layers.content != Some(content)
            || layers.modal() && top_modal(tree, surface, content) != Some(content)
            || intent.attempt.is_none()
                && !tree.can_interact_for_seat(surface, intent.seat, target, Interaction::Activate)
            || control.port.is_secret(store)
        {
            intent.reject(tree);
            return LayerDismiss::Rejected;
        }
        if layers.delegate_dismiss || can_delegate_dismiss(control, store, tree, content) {
            return if intent.delegate(tree, store) {
                LayerDismiss::Delegated
            } else {
                LayerDismiss::Rejected
            };
        }
        let write = LayerWrite {
            id,
            target,
            surface,
            seat: intent.seat,
            source: intent.source,
            open: false,
            dismiss: Some(intent),
            reason: intent.reason,
        };
        if let Some(key) = self.write_layer(tree, store, write) {
            LayerDismiss::Proposed(key)
        } else {
            intent.reject(tree);
            LayerDismiss::Rejected
        }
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
            || matches!(&control.behavior, Behavior::Layers(layers) if layers.requested_open == request.open)
            || control
                .draft_phase()
                .is_some_and(|phase| phase != crate::DraftPhase::Editing)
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
        self.preview_edit(
            tree,
            request.id,
            EditProposal::absolute(
                UiValue::Bool(request.open),
                EditPhase::Commit,
                request.reason,
            ),
        )?;
        let control = &mut self.controls[request.id];
        let previous_source = control.source;
        let previous_reason = control.reason;
        if let Behavior::Layers(layers) = &mut control.behavior {
            layers.pending_close = request.dismiss.map(|intent| PendingClose {
                key,
                intent,
                previous_source,
                previous_reason,
            });
        }
        let submitted = self.submit(tree, store, request.id);
        if submitted.is_none() {
            self.cancel_layer_close(tree, request.id, false);
            if self.controls[request.id].edit_key() == Some(key) {
                self.cancel_edit(tree, request.id, false, request.reason);
            }
        }
        submitted
    }

    pub(super) fn route_layers(&mut self, input: &mut RoutedInput<'_>) -> bool {
        if matches!(
            input.event,
            InputEvent::Wheel { .. }
                | InputEvent::TrackpadScroll { .. }
                | InputEvent::PointerMove {
                    id: PointerId::Touch(_),
                    ..
                }
        ) {
            self.sync_overlay_layout(input.tree, input.surface);
        } else {
            self.validate_pending_layer_closes(input.tree, input.surface);
        }
        let attempts = if input.defer_dismissals {
            SmallVec::new()
        } else {
            let authored: SmallVec<[_; 4]> = input
                .tree
                .surface_layers(input.surface)
                .filter(|layer| {
                    layer.kind == LayerKind::Modal && layer.dismiss_open_target.is_some()
                })
                .map(|layer| layer.root)
                .collect();
            input.tree.take_matching_dismiss_attempts(|attempt| {
                attempt.surface == input.surface
                    && (!input.cleanup_only || attempt.reason == DismissReason::Blur)
                    && !authored.contains(&attempt.root)
                    && self.part_owner(attempt.root).is_some_and(|owner| {
                        matches!(self.controls[owner.control].behavior, Behavior::Layers(_))
                    })
            })
        };
        let mut consumed = false;
        let mut dismissed: SmallVec<[NodeId; 4]> = SmallVec::new();
        for attempt in attempts {
            if let Some(owner) = self.part_owner(attempt.root) {
                consumed |= self.dismiss_layers(input.tree, input.store, owner.control, attempt);
                dismissed.push(attempt.root);
            }
        }
        let seat = input.event.seat();
        if !input.cleanup_only {
            consumed |= self.route_attached_context(input, seat);
        }
        let mut ids: SmallVec<[ControlId; 8]> = self.timed.iter().copied().filter(|&id| {
            let control = &self.controls[id];
            matches!(&control.behavior, Behavior::Layers(layers) if layers.hover_kind() || layers.swipe.is_some())
                && input.tree.interaction_root(control.root) == input.surface
        }).collect();
        for layer in input.tree.layers().paint_order_in(input.surface) {
            if let Some(owner) = self.part_owner(layer.root)
                && matches!(&self.controls[owner.control].behavior, Behavior::Layers(layers) if layers.hover_kind() || layers.kind == ControlKind::Popover)
                && !ids.contains(&owner.control)
            {
                ids.push(owner.control);
            }
        }
        for &id in &self.anchored_overlays {
            let control = &self.controls[id];
            if matches!(&control.behavior, Behavior::Layers(layers)
                if layers.truncation.is_some() && layers.hover.interested() && !layers.presented(input.tree)
                    && layers.surface(input.tree, control.root) == input.surface)
                && !ids.contains(&id)
            {
                ids.push(id);
            }
        }
        for target in [
            input.target,
            input.before,
            input.tree.focused_for_seat(seat),
        ]
        .into_iter()
        .flatten()
        {
            for node in std::iter::successors(Some(target), |&node| input.tree.parent(node)) {
                for id in self
                    .part_owner(node)
                    .map(|owner| owner.control)
                    .into_iter()
                    .chain(self.part_decorators(node).iter().copied())
                {
                    if matches!(self.controls[id].behavior, Behavior::Layers(_))
                        && !ids.contains(&id)
                    {
                        ids.push(id);
                    }
                }
            }
        }
        let mut hover_ids: SmallVec<[_; 4]> = SmallVec::new();
        let nearest_tooltip = input
            .target
            .and_then(|target| self.nearest_tooltip(input.tree, target));
        let now = self.timed.now(input.tree);
        for id in ids {
            let control = &mut self.controls[id];
            let trigger = control.part(TRIGGER);
            let content = control.part(CONTENT);
            let handle = control.part(HANDLE).or(content);
            let Behavior::Layers(layers) = &mut control.behavior else {
                continue;
            };
            if layers.swipe_enabled
                && let Some(content) = content.filter(|&node| layer_live(input.tree, node))
                && top_modal(input.tree, input.surface, content) == Some(content)
                && layers.release.is_none()
            {
                let previous = layers.swipe;
                let owner = previous.map(Swipe::owner).unwrap_or_else(|| {
                    if matches!(
                        input.event,
                        InputEvent::PointerDown {
                            id: PointerId::Touch(_),
                            ..
                        }
                    ) {
                        handle
                            .filter(|&node| {
                                input
                                    .target
                                    .is_some_and(|target| within(input.tree, target, node))
                            })
                            .unwrap_or(content)
                    } else {
                        handle.unwrap_or(content)
                    }
                });
                let result = route_swipe(
                    input,
                    &mut layers.swipe,
                    owner,
                    SwipeDirection::from(layers.placement.side),
                    layers.swipe_threshold,
                    owner == content,
                    now,
                );
                if result.changed {
                    consumed |= result.consumed;
                    if let Some(release) = result.release {
                        layers.release = Some(release);
                    } else if layers.swipe.is_none() {
                        layers.recover_swipe(input.tree, previous);
                    } else if layers.swipe.is_some_and(|swipe| swipe.claimed) {
                        layers.recovery = None;
                    }
                    self.project(input.tree, id);
                }
                if let Some(release) = result.release {
                    let close = DismissIntent::new(
                        input.tree,
                        EditOrigin {
                            target: content,
                            surface: input.surface,
                            seat: release.seat,
                            source: release.pointer.source(),
                        },
                        ChangeReason::Drag,
                    );
                    let proposed = close.is_some_and(|intent| {
                        matches!(
                            self.request_layer_close(input.tree, input.store, id, owner, intent,),
                            LayerDismiss::Proposed(_)
                        )
                    });
                    if !proposed {
                        if let Behavior::Layers(layers) = &mut self.controls[id].behavior {
                            let release = layers.release.take();
                            layers.recover_swipe(input.tree, release);
                        }
                        self.project(input.tree, id);
                    }
                }
            } else if layers.hover_kind()
                && let (Some(trigger), Some(content)) = (trigger, content)
            {
                let presented = layers.presented(input.tree);
                let hover = &mut layers.hover;
                let interested = hover.interested();
                hover.sample(now);
                hover.update_pointer(
                    input,
                    (trigger, content),
                    layers.kind != ControlKind::Tooltip || nearest_tooltip == Some(id),
                    !layers.interactive,
                    layer_live(input.tree, content),
                    (now, layers.delay),
                );
                if !matches!(input.event, InputEvent::PointerMove { .. }) {
                    hover.reconcile_pointer(
                        input.tree,
                        input.surface,
                        trigger,
                        content,
                        !layers.interactive,
                    );
                }
                let tooltip = layers.kind == ControlKind::Tooltip;
                if tooltip && matches!(input.event, InputEvent::WindowFocus(true)) {
                    hover.suppressed_focus = input
                        .tree
                        .focused_for_seat(seat)
                        .filter(|&focus| within(input.tree, focus, trigger))
                        .map(|_| (seat, input.tree.focus_revision_for_seat(seat)));
                }
                if matches!(input.event, InputEvent::WindowFocus(false)) {
                    hover.focus = None;
                } else if !input.composing {
                    hover.focus = hover_focus(
                        input.tree,
                        input.surface,
                        trigger,
                        content,
                        layers.interactive && presented,
                        tooltip,
                        hover.suppressed_focus,
                    );
                }
                if !input.cleanup_only
                    && tooltip
                    && input
                        .tree
                        .input_activation()
                        .is_some_and(|target| within(input.tree, target, trigger))
                {
                    hover.dwell = None;
                    hover.suppressed = true;
                    hover.suppressed_focus = hover
                        .focus
                        .map(|seat| (seat, input.tree.focus_revision_for_seat(seat)));
                    if let Some(intent) = DismissIntent::new(
                        input.tree,
                        EditOrigin {
                            target: content,
                            surface: input.surface,
                            seat,
                            source: input.source(),
                        },
                        ChangeReason::TriggerToggle,
                    ) {
                        self.request_layer_close(input.tree, input.store, id, trigger, intent);
                    }
                    continue;
                }
                if !input.cleanup_only {
                    hover_ids.push((hover.interested(), id));
                } else if interested != hover.interested() {
                    self.project(input.tree, id);
                }
            } else if !input.cleanup_only
                && layers.kind == ControlKind::Popover
                && layers.dismiss_blur
                && let (Some(trigger), Some(content), Some(before), after) = (
                    trigger,
                    content,
                    input.before,
                    input.tree.focused_for_seat(seat),
                )
                && Some(before) != after
                && !dismissed.contains(&content)
                && !input.tree.has_pending_outside_press(content)
                && layer_live(input.tree, content)
                && in_layer_branch(input.tree, input.surface, before, trigger, content)
                && after.is_none_or(|after| {
                    !in_layer_branch(input.tree, input.surface, after, trigger, content)
                })
            {
                let origin = EditOrigin {
                    target: content,
                    surface: input.surface,
                    seat,
                    source: input.source(),
                };
                if let Some(intent) = DismissIntent::new(input.tree, origin, ChangeReason::Blur) {
                    consumed |= !matches!(
                        self.request_layer_close(input.tree, input.store, id, content, intent),
                        LayerDismiss::Rejected
                    );
                }
            }
        }
        hover_ids.sort_unstable();
        for (_, id) in hover_ids {
            self.drive_hover(input.tree, input.store, id, input.surface);
        }
        consumed
    }

    fn route_attached_context(&mut self, input: &mut RoutedInput<'_>, seat: SeatId) -> bool {
        if !input.physical_pointer
            || !matches!(
                input.event,
                InputEvent::PointerDown {
                    button: PointerButton::Secondary,
                    ..
                }
            )
        {
            return false;
        }
        let Some((target, id)) =
            std::iter::successors(input.target, |&node| input.tree.parent(node)).find_map(|node| {
                self.part_decorators(node).iter().copied().find_map(|id| {
                    let control = &self.controls[id];
                    (control.spec.kind == ControlKind::Popover
                        && control.decorator_route.as_deref() == Some("context"))
                    .then_some((node, id))
                })
            })
        else {
            return false;
        };
        if !input
            .tree
            .can_interact_for_seat(input.surface, seat, target, Interaction::Activate)
        {
            return false;
        }
        let source = input.source();
        self.write_layer(
            input.tree,
            input.store,
            LayerWrite {
                id,
                target,
                surface: input.surface,
                seat,
                source,
                open: true,
                dismiss: None,
                reason: fret_core::ChangeReason::TriggerToggle,
            },
        )
        .is_some()
    }

    fn nearest_tooltip(&self, tree: &UiTree, target: NodeId) -> Option<ControlId> {
        std::iter::successors(Some(target), |&node| tree.parent(node)).find_map(|node| {
            self.part_owner(node)
                .filter(|owner| owner.part == TRIGGER)
                .map(|owner| owner.control)
                .into_iter()
                .chain(self.part_decorators(node).iter().copied())
                .find(|&id| self.controls[id].spec.kind == ControlKind::Tooltip)
        })
    }

    pub(super) fn advance_layers(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        elapsed: Duration,
    ) {
        let now = self.timed.now(tree);
        let control = &mut self.controls[id];
        let surface = tree.interaction_root(control.root);
        let trigger = control.part(TRIGGER);
        let content = control.part(CONTENT);
        let Behavior::Layers(layers) = &mut control.behavior else {
            return;
        };
        if layers
            .swipe
            .is_some_and(|swipe| !swipe.has_capture(tree) && !swipe.scroll_capture(tree))
        {
            let previous = layers.swipe.take();
            layers.recover_swipe(tree, previous);
        }
        if let Some(spring) = &mut layers.recovery {
            spring.advance(elapsed.as_secs_f32(), 0.32, 1.0);
            if tree.reduced_motion() || spring.pos.abs() < 0.1 && spring.vel.abs() < 0.5 {
                layers.recovery = None;
            }
        }
        if layers.hover_kind() {
            if layers.kind == ControlKind::Tooltip {
                tree.reconcile_active_pointer_hover();
            }
            let presented = layers.presented(tree);
            let hover = &mut layers.hover;
            hover.sample(now);
            if let (Some(trigger), Some(content)) = (trigger, content) {
                if !tree.window_has_focus(surface)
                    || hover
                        .pointer
                        .is_some_and(|pointer| !tree.pointer_hover_eligible(pointer.contact.1))
                    || !tree.can_interact_in(surface, trigger, Interaction::Pointer)
                {
                    hover.pointer = None;
                    hover.follow_point = None;
                }
                hover.reconcile_pointer(tree, surface, trigger, content, !layers.interactive);
                hover.focus = hover_focus(
                    tree,
                    surface,
                    trigger,
                    content,
                    layers.interactive && presented,
                    layers.kind == ControlKind::Tooltip,
                    hover.suppressed_focus,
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
        let now = self.timed.now(tree);
        let control = &self.controls[id];
        let Behavior::Layers(layers) = &control.behavior else {
            return;
        };
        let focus = layers.hover.focus.filter(|&seat| {
            layers.kind != ControlKind::Tooltip
                || tree
                    .focused_for_seat(seat)
                    .is_some_and(|node| self.nearest_tooltip(tree, node) == Some(id))
        });
        let interested = focus.is_some()
            || layers.hover.pointer.is_some_and(HoverPointer::holds)
            || control
                .part(CONTENT)
                .is_some_and(|content| tree.layers().active_descendant_lock(content));
        let warming = layers.hover.warm.is_some_and(|deadline| deadline > now) || self.timed.iter().copied().chain(
            tree.layers().paint_order_in(surface).filter_map(|layer| self.part_owner(layer.root).map(|owner| owner.control)),
        ).any(|other| {
            let other = &self.controls[other];
            matches!(&other.behavior, Behavior::Layers(peer) if peer.kind == layers.kind
                && (peer.presented(tree) || peer.hover.warm.is_some_and(|deadline| deadline > now)) && peer.warm_group == layers.warm_group)
                && tree.interaction_root(other.root) == surface
                && tree.same_interaction_mount(control.root, other.root)
        });
        let target = control.part(TRIGGER);
        let content = control.part(CONTENT);
        let warm_open = layers.kind == ControlKind::Tooltip
            && focus.is_none()
            && warming
            && layers.hover.dwell.is_some_and(|deadline| deadline > now);
        let ready = focus.is_some()
            || layers.hover.pointer.is_some_and(|pointer| {
                pointer.on_trigger
                    && (warming || layers.hover.dwell.is_some_and(|deadline| deadline <= now))
            });
        let permitted = layers.truncation_allows_presentation(tree, target) == Some(true);
        let request_open = interested
            && ready
            && permitted
            && !layers.hover.suppressed
            && !layers.hover.automatic
            && !layers.requested_open;
        let draft_busy = control
            .draft_phase()
            .is_some_and(|phase| phase != crate::DraftPhase::Editing);
        let can_close = !interested
            && layers.hover.automatic
            && layers.requested_open
            && !draft_busy
            && !layers.hover.close_attempted;
        let (seat, source) = focus.map_or_else(
            || {
                (
                    SeatId::PRIMARY,
                    layers
                        .hover
                        .pointer
                        .map_or(ChangeSource::Programmatic, |pointer| {
                            pointer.contact.1.source()
                        }),
                )
            },
            |seat| (seat, tree.active_input_device_for_seat(seat).source()),
        );
        let Behavior::Layers(layers) = &mut self.controls[id].behavior else {
            return;
        };
        layers.hover.dwell = layers.hover.dwell.filter(|&deadline| deadline > now);
        if !interested {
            layers.hover.dwell = None;
            layers.hover.suppressed = false;
            if !layers.requested_open && !draft_busy {
                layers.hover.automatic = false;
            }
        } else {
            layers.hover.close_attempted = false;
        }
        let reason = ChangeReason::Programmatic;
        if let Some(target) = target {
            if request_open {
                layers.hover.automatic = true;
                layers.hover.warm_open = warm_open;
                let opening = self.write_layer(
                    tree,
                    store,
                    LayerWrite {
                        id,
                        target,
                        surface,
                        seat,
                        source,
                        open: true,
                        dismiss: None,
                        reason,
                    },
                );
                if opening.is_none()
                    && let Behavior::Layers(layers) = &mut self.controls[id].behavior
                {
                    layers.hover.automatic = false;
                    layers.hover.warm_open = false;
                }
            } else if can_close && let Some(content) = content {
                layers.hover.close_attempted = true;
                if let Some(intent) = DismissIntent::new(
                    tree,
                    EditOrigin {
                        target: content,
                        surface,
                        seat,
                        source,
                    },
                    reason,
                ) {
                    self.request_layer_close(tree, store, id, target, intent);
                } else if !permitted {
                    self.write_layer(
                        tree,
                        store,
                        LayerWrite {
                            id,
                            target,
                            surface,
                            seat,
                            source,
                            open: false,
                            dismiss: None,
                            reason,
                        },
                    );
                }
            }
        }
        self.project(tree, id);
    }
}

fn layer_live(tree: &UiTree, node: NodeId) -> bool {
    tree.layer_open_generation(node).is_some()
}

pub(super) fn can_delegate_dismiss(
    control: &ControlState,
    store: &DataStore,
    tree: &UiTree,
    content: NodeId,
) -> bool {
    !control.writable()
        && !control.port.is_secret(store)
        && has_deliverable_dismiss(tree, store, content)
}

fn has_deliverable_dismiss(tree: &UiTree, store: &DataStore, content: NodeId) -> bool {
    if tree
        .authored_handler(content, &EventKind::Dismiss)
        .is_some()
    {
        store.has_deliverable_event(tree, content, &EventKind::Dismiss)
    } else {
        tree.has_node_event(content, &EventKind::Dismiss)
    }
}

fn dismiss_change_reason(reason: DismissReason) -> ChangeReason {
    match reason {
        DismissReason::Backdrop => ChangeReason::OutsidePress,
        DismissReason::Escape => ChangeReason::Escape,
        DismissReason::Blur => ChangeReason::Blur,
        DismissReason::Wheel => ChangeReason::Wheel,
    }
}

/// A close request tied to one live presentation, including programmatic gestures.
#[derive(Debug, Clone, Copy)]
pub(super) struct DismissIntent {
    content: OccupantId,
    surface: OccupantId,
    generation: u64,
    pub(super) seat: SeatId,
    pub(super) source: ChangeSource,
    pub(super) reason: ChangeReason,
    pub(super) attempt: Option<DismissAttempt>,
}

impl DismissIntent {
    pub(super) fn new(tree: &UiTree, origin: EditOrigin, reason: ChangeReason) -> Option<Self> {
        let intent = Self {
            content: tree.occupant_id(origin.target)?,
            surface: tree.occupant_id(origin.surface)?,
            generation: tree.layer_open_generation(origin.target)?,
            seat: origin.seat,
            source: origin.source,
            reason,
            attempt: None,
        };
        intent.is_current(tree).then_some(intent)
    }

    pub(super) fn from_attempt(tree: &UiTree, attempt: DismissAttempt) -> Option<Self> {
        let mut intent = Self::new(
            tree,
            EditOrigin {
                target: attempt.root,
                surface: attempt.surface,
                seat: attempt.seat,
                source: attempt.source,
            },
            dismiss_change_reason(attempt.reason),
        )?;
        intent.attempt = Some(attempt);
        intent.is_current(tree).then_some(intent)
    }

    fn matches_opening(self, tree: &UiTree) -> bool {
        self.occupants_live(tree)
            && tree.layer_surface(self.content.node) == Some(self.surface.node)
            && tree.layer_open_generation(self.content.node) == Some(self.generation)
    }

    pub(super) fn is_current(self, tree: &UiTree) -> bool {
        self.matches_opening(tree)
            && self
                .attempt
                .is_none_or(|attempt| tree.is_current_dismiss_attempt(attempt))
    }

    pub(super) fn occupants_live(self, tree: &UiTree) -> bool {
        self.content.is_live_in(tree) && self.surface.is_live_in(tree)
    }

    pub(super) fn reject(self, tree: &mut UiTree) {
        if let Some(attempt) = self.attempt {
            let _ = tree.resolve_dismiss_attempt(attempt, false);
        }
    }

    pub(super) fn delegate(self, tree: &mut UiTree, store: &DataStore) -> bool {
        let deliver =
            self.is_current(tree) && has_deliverable_dismiss(tree, store, self.content.node);
        self.reject(tree);
        deliver && delegate_dismiss(tree, self.content.node, self.seat, self.source, None)
    }
}

pub(super) fn delegate_dismiss(
    tree: &mut UiTree,
    content: NodeId,
    seat: SeatId,
    source: ChangeSource,
    attempt: Option<DismissAttempt>,
) -> bool {
    // The authored handler can request a close while the current opening stays live.
    if attempt.is_some_and(|attempt| !tree.resolve_dismiss_attempt(attempt, false)) {
        return false;
    }
    tree.trigger_for_seat(content, &EventKind::Dismiss, source, seat)
}

pub(super) fn interactive_modal_close(tree: &UiTree, node: NodeId, content: NodeId) -> bool {
    tree.eligibility(node).is_focus_eligible()
        && std::iter::successors(Some(node), |&node| tree.parent(node)).find(|&node| {
            node == content
                || !tree.eligibility(node).is_painted()
                || tree.pseudo_state(node).intersects(P::DISABLED | P::EXITING)
        }) == Some(content)
}

fn top_modal(tree: &UiTree, surface: NodeId, target: NodeId) -> Option<NodeId> {
    tree.active_modal_for(surface, target)
        .map(|layer| layer.root)
}

fn in_layer_branch(
    tree: &UiTree,
    surface: NodeId,
    node: NodeId,
    trigger: NodeId,
    content: NodeId,
) -> bool {
    if within(tree, node, trigger) || within(tree, node, content) {
        return true;
    }
    let mut layers = tree.layers().paint_order_in(surface);
    let Some(mut child) = layers.rfind(|layer| within(tree, node, layer.root)) else {
        return false;
    };
    while let Some(parent) = child.parent_layer {
        if parent == content {
            return true;
        }
        let Some(next) = tree
            .layers()
            .paint_order_in(surface)
            .find(|layer| layer.root == parent)
        else {
            return false;
        };
        child = next;
    }
    false
}

fn anchor_visible(tree: &UiTree, surface: NodeId, anchor: NodeId) -> bool {
    if tree.interaction_root(anchor) != surface || !tree.is_available(anchor) {
        return false;
    }
    tree.local_bounds(anchor).is_none() || tree.overlay_anchor_bounds(surface, anchor).is_some()
}

fn trigger_overflows(
    tree: &UiTree,
    trigger: NodeId,
    text: Option<&mut TextLayoutCache>,
) -> Option<bool> {
    const EPSILON: f32 = 0.01;
    let oversize = |node| {
        tree.content_bounds(node).is_some_and(|bounds| {
            let [_, _, width, height] = tree.layout_metrics(node);
            width > bounds.width + EPSILON || height > bounds.height + EPSILON
        }) || tree
            .scroll_limit(node)
            .iter()
            .any(|limit| limit.abs() > EPSILON)
    };
    if oversize(trigger) {
        return Some(true);
    }
    let mut pending = SmallVec::<[NodeId; 8]>::from_slice(&[trigger]);
    let label = loop {
        let Some(node) = pending.pop() else {
            return Some(false);
        };
        if !tree.eligibility(node).is_painted() {
            continue;
        }
        if tree
            .kind(node)
            .and_then(|kind| kind.text_content())
            .is_some()
        {
            break node;
        }
        pending.extend(tree.children(node).iter().rev().copied());
    };
    if label != trigger && oversize(label) {
        return Some(true);
    }
    let (Some(bounds), Some(style)) = (tree.content_bounds(label), tree.text_style(label)) else {
        return Some(false);
    };
    let text = text?;
    let line_limit = style.max_lines.filter(|_| tree.text_edit(label).is_none());
    let mut constrained_line = false;
    for (index, (range, line)) in text.semantic_lines(tree, label).enumerate() {
        if line_limit.is_some_and(|limit| index >= limit.get() as usize)
            || line.width > bounds.width + EPSILON
        {
            return Some(true);
        }
        constrained_line |= !range.is_empty() && line.width + EPSILON >= bounds.width;
    }
    // Bounded line boxes report the available width. Use actual run advances when
    // alignment or elision can conceal overflow in that width.
    let needs_advances = style.text_overflow != TextOverflow::Clip
        || !style.wrap
        || matches!(style.white_space, WhiteSpace::NoWrap | WhiteSpace::Pre);
    Some(
        constrained_line
            && needs_advances
            && text.semantic_runs(tree, label).is_some_and(|runs| {
                runs.chunk_by(|left, right| left.line == right.line)
                    .any(|line| {
                        let (left, right) = line.iter().fold(
                            (f32::INFINITY, f32::NEG_INFINITY),
                            |(left, right), run| {
                                (
                                    left.min(run.bounds.x),
                                    right.max(run.bounds.x + run.bounds.width),
                                )
                            },
                        );
                        right - left > bounds.width + EPSILON
                    })
            }),
    )
}

struct LayerWrite {
    id: ControlId,
    target: NodeId,
    surface: NodeId,
    seat: SeatId,
    source: ChangeSource,
    open: bool,
    dismiss: Option<DismissIntent>,
    reason: fret_core::ChangeReason,
}

#[derive(Clone, Copy)]
enum LayerDismiss {
    Rejected,
    Delegated,
    Proposed(EditKey),
}

impl LayerDismiss {
    fn edit(self) -> Option<EditKey> {
        match self {
            Self::Proposed(key) => Some(key),
            _ => None,
        }
    }
}

fn hover_focus(
    tree: &UiTree,
    surface: NodeId,
    trigger: NodeId,
    content: NodeId,
    interactive: bool,
    tooltip: bool,
    suppressed_focus: Option<(SeatId, u64)>,
) -> Option<SeatId> {
    if !tree.window_has_focus(surface) {
        return None;
    }
    tree.focused_seats().find_map(|(seat, node)| {
        (tree.focus_visible_for_seat(seat)
            && within(tree, node, trigger)
            && (!tooltip
                || tree.focus_cause_for_seat(seat)
                    != Some(fret_core::behaviors::FocusCause::Restored)
                    && suppressed_focus != Some((seat, tree.focus_revision_for_seat(seat))))
            || interactive && within(tree, node, content))
        .then_some(seat)
        .filter(|&seat| tree.can_interact_for_seat(surface, seat, node, Interaction::Focus))
    })
}

fn opposite(side: PlacementSide) -> PlacementSide {
    match side {
        PlacementSide::Above => PlacementSide::Below,
        PlacementSide::Below => PlacementSide::Above,
        PlacementSide::Left => PlacementSide::Right,
        PlacementSide::Right => PlacementSide::Left,
    }
}

fn in_hover_bridge(
    anchor: fret_render::Rect,
    popup: fret_render::Rect,
    side: PlacementSide,
    point: [f32; 2],
) -> bool {
    let (on_axis, cross) = match side {
        PlacementSide::Above => (
            popup.y + popup.height..=anchor.y,
            anchor.x.min(popup.x)..=(anchor.x + anchor.width).max(popup.x + popup.width),
        ),
        PlacementSide::Below => (
            anchor.y + anchor.height..=popup.y,
            anchor.x.min(popup.x)..=(anchor.x + anchor.width).max(popup.x + popup.width),
        ),
        PlacementSide::Left => (
            popup.x + popup.width..=anchor.x,
            anchor.y.min(popup.y)..=(anchor.y + anchor.height).max(popup.y + popup.height),
        ),
        PlacementSide::Right => (
            anchor.x + anchor.width..=popup.x,
            anchor.y.min(popup.y)..=(anchor.y + anchor.height).max(popup.y + popup.height),
        ),
    };
    let axis = usize::from(matches!(side, PlacementSide::Above | PlacementSide::Below));
    on_axis.contains(&point[axis]) && cross.contains(&point[1 - axis])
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
    device: InputDeviceId,
    pointer: PointerId,
    seat: SeatId,
    gesture: GestureId,
    capture: Option<TransactionId>,
    owner: OccupantId,
    pressed: OccupantId,
    surface: OccupantId,
    origin: [f32; 2],
    sample_at: Duration,
    sample_distance: f32,
    velocity: f32,
    scroll_has_room: bool,
    pub(super) offset: f32,
    pub(super) claimed: bool,
}

impl Swipe {
    pub(super) fn owner(self) -> NodeId {
        self.owner.node
    }

    fn is_live(self, tree: &UiTree) -> bool {
        self.owner.is_live_in(tree)
            && self.pressed.is_live_in(tree)
            && self.surface.is_live_in(tree)
    }

    pub(super) fn has_capture(self, tree: &UiTree) -> bool {
        let target = if self.claimed {
            self.owner.node
        } else {
            self.pressed.node
        };
        self.is_live(tree) && self.captures(tree, target)
    }

    fn captures(self, tree: &UiTree, target: NodeId) -> bool {
        tree.pointer_capture_for_device(self.device, self.pointer)
            .is_some_and(|capture| {
                capture.target == target && capture.button == PointerButton::Primary
            })
            && if let Some(token) = self.capture {
                tree.controller_capture_token_for_device(self.device, self.pointer) == Some(token)
            } else {
                self.current_press(tree)
            }
    }

    fn current_press(self, tree: &UiTree) -> bool {
        tree.pointer_gesture_for_device(
            self.surface.node,
            self.device,
            self.pointer,
            PointerButton::Primary,
        ) == Some(self.gesture)
    }

    fn scroll_capture(self, tree: &UiTree) -> bool {
        self.is_live(tree)
            && !self.claimed
            && matches!(self.pointer, PointerId::Touch(_))
            && self.current_press(tree)
            && tree
                .pointer_capture_for_device(self.device, self.pointer)
                .is_some_and(|capture| {
                    within(tree, capture.target, self.owner.node)
                        && within(tree, self.pressed.node, capture.target)
                        && tree.scroll_viewport_rect(capture.target).is_some()
                })
    }

    fn sample(&mut self, distance: f32, now: Duration) {
        let elapsed = now.saturating_sub(self.sample_at);
        if elapsed.is_zero() {
            return;
        }
        self.velocity = if elapsed <= SWIPE_SAMPLE_WINDOW {
            (distance - self.sample_distance) / elapsed.as_secs_f32().max(0.004)
        } else {
            0.0
        };
        self.sample_at = now;
        self.sample_distance = distance;
    }
}

pub(super) fn cancel_swipe(tree: &mut UiTree, swipe: &mut Option<Swipe>) {
    if let Some(swipe) = swipe.take()
        && swipe.claimed
        && swipe.owner.is_live_in(tree)
        && swipe.surface.is_live_in(tree)
        && swipe.captures(tree, swipe.owner.node)
        && tree
            .pointer_press_count_for_device(swipe.device, swipe.pointer)
            .is_none()
    {
        let _ =
            tree.release_pointer_capture_for_device(swipe.device, swipe.pointer, swipe.owner.node);
    }
}

#[derive(Default)]
pub(super) struct SwipeResult {
    pub(super) changed: bool,
    pub(super) consumed: bool,
    pub(super) release: Option<Swipe>,
}

pub(super) fn route_swipe(
    input: &mut RoutedInput<'_>,
    swipe: &mut Option<Swipe>,
    owner: NodeId,
    direction: SwipeDirection,
    threshold: f32,
    scroll_handoff: bool,
    now: Duration,
) -> SwipeResult {
    let tree = &mut *input.tree;
    let device = input.pointer_device;
    if swipe.is_none() {
        if !input.cleanup_only
            && let InputEvent::PointerDown {
                id,
                point,
                button: PointerButton::Primary,
            } = *input.event
            && point.into_iter().all(f32::is_finite)
            && let Some(pressed) = input.target.filter(|&target| within(tree, target, owner))
            && !tree.swipe_press_reserved(pressed, owner)
            && let Some(capture) = tree.pointer_capture_for_device(device, id)
            && capture.target == pressed
            && tree.pointer_press_count_for_device(device, id).is_some()
            && let Some(gesture) =
                tree.pointer_gesture_for_device(input.surface, device, id, PointerButton::Primary)
            && let (Some(owner_occupant), Some(pressed_occupant), Some(surface)) = (
                tree.occupant_id(owner),
                tree.occupant_id(pressed),
                tree.occupant_id(input.surface),
            )
        {
            *swipe = Some(Swipe {
                device,
                pointer: id,
                seat: input.event.seat(),
                gesture,
                capture: None,
                owner: owner_occupant,
                pressed: pressed_occupant,
                surface,
                origin: point,
                offset: 0.0,
                claimed: false,
                sample_at: now,
                sample_distance: 0.0,
                velocity: 0.0,
                scroll_has_room: scroll_handoff && !at_scroll_edge(tree, pressed, owner, direction),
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
    if !gesture.is_live(tree)
        || gesture.owner.node != owner
        || gesture.surface.node != input.surface
    {
        cancel_swipe(tree, swipe);
        return SwipeResult {
            changed: true,
            ..Default::default()
        };
    }
    let matches_capture = if let Some(token) = gesture.capture {
        input.capture_token_before == Some(token)
    } else {
        input.gesture_before == Some(gesture.gesture)
    };
    let cancelled = matches!(input.event, InputEvent::WindowFocus(false))
        || input.event.seat() == gesture.seat
            && (matches!(input.event, InputEvent::Cancel { .. })
                || matches!(input.event, InputEvent::KeyDown { stroke, .. } if stroke.key == KeyCode::Escape))
        || matches!(*input.event, InputEvent::PointerCancel { id } if (device, id) == (gesture.device, gesture.pointer) && matches_capture);
    let scrolling = scroll_handoff && gesture.scroll_capture(tree);
    if input.cleanup_only {
        if cancelled || (!gesture.has_capture(tree) && !scrolling) {
            cancel_swipe(tree, swipe);
            return SwipeResult {
                changed: true,
                ..Default::default()
            };
        }
        return SwipeResult::default();
    }
    if let InputEvent::PointerUp {
        id,
        point,
        button: PointerButton::Primary,
    } = *input.event
        && (device, id) == (gesture.device, gesture.pointer)
    {
        let (distance, cross, sign) =
            direction.axes([point[0] - gesture.origin[0], point[1] - gesture.origin[1]]);
        let target = if gesture.claimed {
            gesture.owner.node
        } else {
            gesture.pressed.node
        };
        let held = input.capture_before.is_some_and(|capture| {
            capture.target == target && capture.button == PointerButton::Primary
        }) && matches_capture
            && input.target == Some(target);
        let fresh = now.saturating_sub(gesture.sample_at) <= SWIPE_SAMPLE_WINDOW;
        gesture.sample(distance, now);
        let fling = fresh
            && gesture.velocity >= SWIPE_FLING_SPEED
            && distance >= gesture.offset.abs() - 1.0
            && distance > tree.gesture_slop(id);
        let dismissed = held
            && !gesture.scroll_has_room
            && distance.is_finite()
            && distance >= cross.abs()
            && (gesture.claimed && distance >= threshold || fling);
        *swipe = None;
        return SwipeResult {
            changed: true,
            consumed: held && (gesture.claimed || dismissed),
            release: dismissed.then_some(Swipe {
                offset: distance.max(0.0) * sign,
                claimed: true,
                ..gesture
            }),
        };
    }
    if cancelled || (!gesture.has_capture(tree) && !scrolling) {
        cancel_swipe(tree, swipe);
        return SwipeResult {
            changed: true,
            consumed: gesture.claimed && cancelled,
            ..Default::default()
        };
    }
    if let InputEvent::PointerMove { id, point, .. } = *input.event
        && (device, id) == (gesture.device, gesture.pointer)
        && point.into_iter().all(f32::is_finite)
    {
        let (distance, cross, sign) =
            direction.axes([point[0] - gesture.origin[0], point[1] - gesture.origin[1]]);
        if !distance.is_finite() || !cross.is_finite() {
            return SwipeResult::default();
        }
        if !gesture.claimed {
            if scroll_handoff {
                let had_room = gesture.scroll_has_room;
                gesture.scroll_has_room =
                    !at_scroll_edge(tree, gesture.pressed.node, owner, direction);
                if gesture.scroll_has_room || scrolling && had_room {
                    gesture.origin = point;
                    gesture.sample_at = now;
                    gesture.sample_distance = 0.0;
                    gesture.velocity = 0.0;
                    *swipe = Some(gesture);
                    return SwipeResult::default();
                }
            }
            let slop = tree.gesture_slop(id);
            if distance < -slop || cross.abs() > slop && cross.abs() > distance {
                *swipe = None;
                return SwipeResult {
                    changed: true,
                    ..Default::default()
                };
            }
            if distance <= slop {
                return SwipeResult::default();
            }
            let spec = PointerCapture {
                id,
                target: owner,
                button: PointerButton::Primary,
                pointer_lock: false,
                cancel_on_escape: true,
            };
            if scrolling
                && (!tree.can_interact_in(input.surface, owner, Interaction::Edit)
                    || !tree.transfer_pointer_capture_for_device(device, id, owner))
                || !tree.capture_controller_edit_pointer_for_device(
                    device,
                    spec,
                    PointerLockCursor::Visible,
                )
            {
                return SwipeResult::default();
            }
            gesture.capture = tree.controller_capture_token_for_device(device, id);
        }
        gesture.sample(distance, now);
        *swipe = Some(Swipe {
            claimed: true,
            offset: distance.max(0.0) * sign,
            ..gesture
        });
        return SwipeResult {
            changed: true,
            consumed: true,
            ..Default::default()
        };
    }
    SwipeResult::default()
}

fn at_scroll_edge(
    tree: &UiTree,
    pressed: NodeId,
    owner: NodeId,
    direction: SwipeDirection,
) -> bool {
    let axis = usize::from(matches!(
        direction,
        SwipeDirection::Up | SwipeDirection::Down
    ));
    let toward_start = matches!(direction, SwipeDirection::Right | SwipeDirection::Down);
    std::iter::successors(Some(pressed), |&node| tree.parent(node))
        .take_while(|&node| within(tree, node, owner))
        .all(|node| {
            let limit = tree.scroll_limit(node)[axis];
            let offset = tree.scroll_offset(node)[axis];
            if toward_start {
                offset <= limit.min(0.0)
            } else {
                offset >= limit.max(0.0)
            }
        })
}
