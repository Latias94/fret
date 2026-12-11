use std::{
    collections::VecDeque, fmt, num::ParseIntError, str::FromStr, sync::Arc, time::Duration,
};

use fret_core::{
    ActionId, ChangeSource, EditPhase, FocusMode, InputEvent, KeyCode, MotionSampleLease, NodeId,
    NodeKind, NodeStyle, OccupantId, PointerButton, PseudoState as P, SeatId, TransactionId,
    UiAction, UiTree,
    behaviors::{FocusScope, Interaction, MotionProperty, MountTimer},
    input::ControlKeys,
    layout::{ContainerTopology, GridPlacement, Line, Position},
    semantics::{
        ControlSemantics, LiveRegion, SemanticsFlags as Flags, SemanticsNode, SemanticsNumeric,
        SemanticsProperties, SemanticsRole as Role,
    },
    text::TextContent,
};
use fret_data::{
    DataStore, SandboxTags, UiValue,
    schema::{PropSpec, PropType},
};
use fret_render::Rect;
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::layers::{Swipe, SwipeDirection, cancel_swipe, route_swipe};
use super::{BaseRuntime, RoutedInput, authored_order, within};
use crate::{
    ControlId, ControlKind, ControlPartSpec, ControlPortSpec, ControlProjector, ControlSpec,
    ControlState, EditKey, EditProposal, PartCardinality as Count, PartId, PortKind,
    controls::{Behavior, drag_number::scalar},
    hover::{HoverEntry, HoverTracker},
    projector::{Projection, activatable, activation},
    registry::{ITEM, TRIGGER, project, schema_parts, value_ports},
    runtime::PointerContact,
};

const MESSAGE: PartId = PartId("message");
const TOAST_ACTION: PartId = PartId("toast_action");
const TOAST_DISMISS: PartId = PartId("toast_dismiss");
const TOAST_PARTS: [ControlPartSpec; 5] = [
    ControlPartSpec::new(ITEM.0, Count::OneOrMore),
    ControlPartSpec::new(TRIGGER.0, Count::ZeroOrOne),
    ControlPartSpec::new(MESSAGE.0, Count::ZeroOrMore),
    ControlPartSpec::new(TOAST_ACTION.0, Count::ZeroOrMore),
    ControlPartSpec::new(TOAST_DISMISS.0, Count::ZeroOrMore),
];
const EXPANDED: ControlPortSpec = ControlPortSpec {
    phase: fret_data::schema::PortPhase::Value,
    name: "expanded",
    kind: PortKind::Bool,
    default_prop: Some("default-expanded"),
    request_action: Some("expanded_change"),
};
const TOAST_ATTRS: &[&str] = &[
    "data-state",
    "data-toast-id",
    "data-depth",
    "data-stack-depth",
    "data-peek-offset",
    "data-timer",
    "data-tone",
    "data-urgent",
    "data-actionable",
    "data-swiping",
    "data-swipe-offset",
    "data-expanded",
];
pub(crate) const TOAST_VIEWPORT: ControlSpec = ControlSpec {
    tag: "toast_viewport",
    kind: ControlKind::ToastViewport,
    sandbox_tag: SandboxTags::BOX,
    parts: &TOAST_PARTS,
    schema_parts: &schema_parts(TOAST_PARTS),
    ports: &value_ports(EXPANDED),
    focus_owner: Some(TRIGGER),
    active_descendant_target: None,
    keyed_parts: &[ITEM],
    visual_outputs: TOAST_ATTRS,
    parked_input_keepalive: false,
    metadata: crate::spec::TagMetadata::EMPTY,
    properties: &[
        EXPANDED.value_properties()[0],
        EXPANDED.value_properties()[1],
        PropSpec::new("queue-capacity", PropType::Scalar),
        PropSpec::new("visible-count", PropType::Scalar),
        PropSpec::new("peek-size", PropType::Scalar),
        PropSpec::new("swipe-threshold", PropType::Scalar),
        PropSpec::new("swipe-motion", PropType::Bool),
        PropSpec::new(
            "swipe-direction",
            PropType::Enum(&["left", "right", "up", "down"]),
        ),
    ],
    projections: &[
        project(None, Role::Box, P::OPEN, &["data-state"]),
        project(Some(TRIGGER), Role::Button, P::OPEN, &["data-state"]),
        project(Some(ITEM), Role::Status, P::ACTIVE, TOAST_ATTRS),
        project(
            Some(MESSAGE),
            Role::Text,
            P::empty(),
            &["data-tone", "data-urgent"],
        ),
        project(Some(TOAST_ACTION), Role::Button, P::empty(), &[]),
        project(Some(TOAST_DISMISS), Role::Button, P::empty(), &[]),
    ],
};

const METER_VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Number);
const METER_FILL: PartId = PartId("fill");
const METER_READING: PartId = PartId("value");
const METER_PARTS: [ControlPartSpec; 2] = [
    ControlPartSpec::new(METER_FILL.0, Count::ZeroOrOne),
    ControlPartSpec::new(METER_READING.0, Count::ZeroOrOne),
];
const METER_OUTPUTS: &[&str] = &[
    "data-state",
    "data-level",
    "data-threshold",
    "data-quality",
    "data-invalid",
    "data-fill",
    "data-readout",
];
pub(crate) const METER: ControlSpec = ControlSpec {
    tag: "meter",
    kind: ControlKind::Meter,
    sandbox_tag: SandboxTags::BOX,
    parts: &METER_PARTS,
    schema_parts: &schema_parts(METER_PARTS),
    ports: &value_ports(METER_VALUE),
    properties: &[
        METER_VALUE.value_properties()[0],
        METER_VALUE.value_properties()[1],
        PropSpec::new("min", PropType::Scalar),
        PropSpec::new("max", PropType::Scalar),
        PropSpec::new("minimum", PropType::Scalar),
        PropSpec::new("maximum", PropType::Scalar),
        PropSpec::new("low", PropType::Scalar),
        PropSpec::new("high", PropType::Scalar),
        PropSpec::new("optimum", PropType::Scalar),
        PropSpec::new("invalid-reading", PropType::Text),
        PropSpec::new("value-text", PropType::Text),
    ],
    projections: &[
        project(None, Role::Meter, P::INVALID, METER_OUTPUTS),
        project(Some(METER_FILL), Role::Auto, P::INVALID, METER_OUTPUTS),
        project(Some(METER_READING), Role::Text, P::INVALID, METER_OUTPUTS),
    ],
    focus_owner: None,
    active_descendant_target: None,
    keyed_parts: &[],
    visual_outputs: METER_OUTPUTS,
    parked_input_keepalive: false,
    metadata: crate::spec::TagMetadata::RESETTABLE,
};

/// Identifies an individual toast, independent of the retained node presenting it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ToastId(u64);

impl fmt::Display for ToastId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, formatter)
    }
}

impl FromStr for ToastId {
    type Err = ParseIntError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.parse().map(Self)
    }
}

/// Notification data supplied by the caller. Urgent toasts and those with actions stay until dismissed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    /// Message shown on the card and announced for urgent notifications.
    pub message: SmolStr,
    /// Countdown duration while the card is interactive. `None` keeps the toast until dismissed.
    pub timeout: Option<Duration>,
    /// Requests an assertive announcement and disables automatic dismissal.
    pub urgent: bool,
    /// Optional action invoked from the card. Toasts with an action stay until dismissed.
    pub action: Option<ActionId>,
}

impl Toast {
    /// Creates an ordinary notification with no action and the supplied timeout.
    pub fn new(message: impl Into<SmolStr>, timeout: Option<Duration>) -> Self {
        Self {
            message: message.into(),
            timeout,
            urgent: false,
            action: None,
        }
    }
}

/// Effective timer state. Hover, focus and gestures pause an otherwise active card.
/// Queued and peek cards, hidden decks and inactive windows suspend timers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastTimer {
    /// Counts down the remaining time while the card is interactive.
    Running(Duration),
    /// Retains the remaining time while hover, focus, or a gesture holds the card.
    Paused(Duration),
    /// Retains the remaining time while the card or its surface is inactive.
    Suspended(Duration),
    /// The toast has no automatic dismissal timer.
    Persistent,
}

/// A caller-visible snapshot of a queue entry and its assigned skin slot.
#[derive(Debug, Clone, Copy)]
pub struct ToastPresentation<'a> {
    /// Stable queue identity, independent of the assigned node.
    pub id: ToastId,
    /// Notification payload borrowed from the queue.
    pub toast: &'a Toast,
    /// Assigned card root. A queued entry without a slot has no node.
    pub node: Option<NodeId>,
    /// Zero-based position from the front of the presented stack, if assigned.
    pub depth: Option<usize>,
    /// Logical-pixel offset from the front card along the collapsed stack axis.
    pub peek_offset: f32,
    /// Whether the assigned card can receive input in the current stack state.
    pub interactive: bool,
    /// Effective timer state at the caller's sampled time.
    pub timer: ToastTimer,
}

#[derive(Debug)]
struct Entry {
    id: ToastId,
    toast: Toast,
    tone: Option<SmolStr>,
    deadline: Option<ToastDeadline>,
    _timer: Option<MountTimer>,
    node: Option<NodeId>,
    announcement: Option<NodeId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToastDeadline {
    Running(Duration),
    Remaining(Duration),
}

#[derive(Debug, Clone, Copy)]
struct Slot {
    node: NodeId,
    toast: ToastId,
    index: usize,
}

#[derive(Debug)]
struct RetainedSlot {
    owner: OccupantId,
    exiting: bool,
    deferred: Option<DeferredSlot>,
    authored_opacity: Option<f32>,
    translation: Option<MotionSampleLease>,
}

#[derive(Debug, Clone, Copy)]
struct DeferredSlot {
    contact: PointerContact,
    exit_bounds: Option<Rect>,
}

impl RetainedSlot {
    fn conceal(&mut self, tree: &mut UiTree) {
        let node = self.owner.node;
        if self.authored_opacity.is_none() {
            tree.set_transitions_suspended(node, true);
        }
        if let Some(style) = tree.style(node) {
            if self.authored_opacity.is_none() || style.opacity != 0.0 {
                self.authored_opacity = Some(style.opacity);
            }
            if style.opacity != 0.0
                && let Ok(mut node) = tree.node_mut(node)
            {
                let _ = node.set_opacity(0.0);
            }
        }
    }

    fn restore(&self, tree: &mut UiTree) {
        let node = self.owner.node;
        if let Some(lease) = self.translation {
            let _ = tree.release_motion_sample(lease);
        }
        let Some(opacity) = self
            .authored_opacity
            .filter(|_| self.owner.is_live_in(tree))
        else {
            return;
        };
        if tree.style(node).is_some_and(|style| style.opacity == 0.0)
            && let Ok(mut node) = tree.node_mut(node)
        {
            let _ = node.set_opacity(opacity);
        }
        tree.set_transitions_suspended(node, false);
    }

    fn sync(&mut self, tree: &mut UiTree, deferred: bool) -> bool {
        let node = self.owner.node;
        if !deferred {
            self.deferred = None;
        }
        if self.exiting && !tree.animation_running(node) {
            tree.clear_completed_exit(node);
            self.exiting = false;
        }
        if self.deferred.is_some() && !self.exiting {
            self.conceal(tree);
        }
        self.exiting || self.deferred.is_some()
    }
}

#[derive(Debug)]
struct SwipeTranslation {
    node: NodeId,
    lease: MotionSampleLease,
    resting: f32,
}

#[derive(Debug)]
struct SlotRow {
    owner: OccupantId,
    authored: i16,
    applied: i16,
}

impl SlotRow {
    fn read(tree: &UiTree, node: NodeId) -> Option<i16> {
        let Line {
            start: GridPlacement::Line(row),
            end: GridPlacement::Auto,
        } = tree.style(node)?.grid_row?
        else {
            return None;
        };
        Some(row)
    }

    fn apply(&mut self, tree: &mut UiTree, row: i16) {
        if self.applied != row
            && let Ok(mut node) = tree.node_mut(self.owner.node)
        {
            let _ = node.apply_property("grid-row", &UiValue::I64(i64::from(row)));
            self.applied = row;
        }
    }

    fn restore(&mut self, tree: &mut UiTree) {
        if self.owner.is_live_in(tree) && Self::read(tree, self.owner.node) == Some(self.applied) {
            self.apply(tree, self.authored);
        }
    }
}

#[derive(Debug)]
pub(crate) struct Deck {
    queue: VecDeque<Entry>,
    slots: SmallVec<[Slot; 3]>,
    retained: SmallVec<[RetainedSlot; 3]>,
    grid_rows: SmallVec<[SlotRow; 3]>,
    pointer_dismissed: Option<(ToastId, PointerContact)>,
    hover: HoverTracker<Option<OccupantId>>,
    capacity: usize,
    visible_count: usize,
    peek_size: f32,
    expanded: bool,
    paused: bool,
    suspended: bool,
    manually_suspended: bool,
    timer_time: Duration,
    timer_projection_dirty: bool,
    swipe: Option<Swipe>,
    release: Option<Swipe>,
    swipe_direction: Option<SwipeDirection>,
    swipe_threshold: f32,
    swipe_motion: bool,
    swipe_config_changed: bool,
    swipe_translation: Option<SwipeTranslation>,
    tab_order: SmallVec<[NodeId; 8]>,
    prior_focus: SmallVec<[(SeatId, NodeId, u64); 1]>,
}

impl Default for Deck {
    fn default() -> Self {
        Self {
            queue: VecDeque::new(),
            slots: SmallVec::new(),
            retained: SmallVec::new(),
            grid_rows: SmallVec::new(),
            pointer_dismissed: None,
            hover: HoverTracker::default(),
            capacity: 32,
            visible_count: 3,
            peek_size: 8.0,
            expanded: false,
            paused: false,
            suspended: false,
            manually_suspended: false,
            timer_time: Duration::ZERO,
            timer_projection_dirty: false,
            swipe: None,
            release: None,
            swipe_direction: None,
            swipe_threshold: 48.0,
            swipe_motion: false,
            swipe_config_changed: false,
            swipe_translation: None,
            tab_order: SmallVec::new(),
            prior_focus: SmallVec::new(),
        }
    }
}

impl Deck {
    fn sync_grid_rows(&mut self, tree: &mut UiTree, nodes: &[NodeId]) {
        let parent = nodes.first().and_then(|&node| tree.parent(node));
        let grid = parent
            .and_then(|id| tree.style(id))
            .and_then(|style| style.topology)
            == Some(ContainerTopology::Grid);
        let rows: SmallVec<[_; 3]> = nodes
            .iter()
            .filter_map(|&node| {
                let owner = tree.occupant_id(node)?;
                let actual = SlotRow::read(tree, node)?;
                let authored = self
                    .grid_rows
                    .iter()
                    .find(|row| row.owner.node == node && row.applied == actual)
                    .map_or(actual, |row| row.authored);
                (tree.parent(node) == parent).then_some(SlotRow {
                    owner,
                    authored,
                    applied: actual,
                })
            })
            .collect();
        let distinct_rows = rows.iter().enumerate().all(|(index, row)| {
            !rows[..index]
                .iter()
                .any(|prior| prior.authored == row.authored)
        });
        for row in &mut self.grid_rows {
            if !grid
                || !distinct_rows
                || rows.len() != nodes.len()
                || !rows.iter().any(|current| current.owner == row.owner)
            {
                row.restore(tree);
            }
        }
        if !grid || !distinct_rows || rows.len() != nodes.len() {
            self.grid_rows.clear();
            return;
        }
        self.grid_rows = rows;
        let held: SmallVec<[_; 3]> = self
            .retained
            .iter()
            .filter_map(|slot| {
                self.grid_rows
                    .iter()
                    .find(|row| row.owner == slot.owner)
                    .map(|row| row.applied)
            })
            .collect();
        let mut free = SmallVec::<[_; 3]>::new();
        free.extend(
            self.grid_rows
                .iter()
                .map(|row| row.authored)
                .filter(|row| !held.contains(row)),
        );
        let mut free = free.into_iter();
        for node in self.slots.iter().map(|slot| slot.node).chain(
            nodes
                .iter()
                .copied()
                .filter(|node| !self.slots.iter().any(|slot| slot.node == *node)),
        ) {
            if let Some(row) = self.grid_rows.iter_mut().find(|row| row.owner.node == node)
                && !self.retained.iter().any(|slot| slot.owner == row.owner)
                && let Some(next) = free.next()
            {
                row.apply(tree, next);
            }
        }
    }

    fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        let count = |name, default| {
            scalar(&prop(name))
                .filter(|&value| value >= 1.0)
                .map_or(default, |value| value as usize)
        };
        let distance = |name, default| {
            scalar(&prop(name))
                .map(|value| value as f32)
                .filter(|value| value.is_finite() && *value >= 0.0)
                .unwrap_or(default)
        };
        self.capacity = count("queue-capacity", 32);
        self.visible_count = count("visible-count", 3).min(self.capacity);
        self.peek_size = distance("peek-size", 8.0);
        self.swipe_threshold = distance("swipe-threshold", 48.0).max(1.0);
        let motion = prop("swipe-motion").as_bool().unwrap_or(false);
        let direction = match prop("swipe-direction").as_str() {
            Some("left") => Some(SwipeDirection::Left),
            Some("right") => Some(SwipeDirection::Right),
            Some("up") => Some(SwipeDirection::Up),
            Some("down") => Some(SwipeDirection::Down),
            _ => None,
        };
        self.swipe_config_changed |= self.swipe.is_some()
            && (self.swipe_motion != motion || self.swipe_direction != direction);
        self.swipe_motion = motion;
        self.swipe_direction = direction;
    }

    fn remove(&mut self, tree: &mut UiTree, id: ToastId) -> bool {
        let Some(index) = self.queue.iter().position(|entry| entry.id == id) else {
            return false;
        };
        if let Some(node) = self
            .queue
            .remove(index)
            .and_then(|entry| entry.announcement)
        {
            let _ = tree.remove_subtree(node);
        }
        true
    }

    fn presentation<'a>(
        &self,
        index: usize,
        entry: &'a Entry,
        now: Duration,
    ) -> ToastPresentation<'a> {
        let interactive = entry.node.is_some() && (self.expanded || index == 0);
        let timer = match entry.deadline {
            None => ToastTimer::Persistent,
            Some(ToastDeadline::Running(deadline)) => {
                ToastTimer::Running(deadline.saturating_sub(now))
            }
            Some(ToastDeadline::Remaining(remaining)) if self.suspended || !interactive => {
                ToastTimer::Suspended(remaining)
            }
            Some(ToastDeadline::Remaining(remaining)) => ToastTimer::Paused(remaining),
        };
        ToastPresentation {
            id: entry.id,
            toast: &entry.toast,
            node: entry.node,
            depth: entry.node.map(|_| index),
            peek_offset: if self.expanded || entry.node.is_none() {
                0.0
            } else {
                index as f32 * self.peek_size
            },
            interactive,
            timer,
        }
    }

    fn entry_at(&self, tree: &UiTree, node: NodeId) -> Option<(usize, &Entry)> {
        let slot = self
            .slots
            .iter()
            .find(|slot| within(tree, node, slot.node))?;
        Some((slot.index, self.queue.get(slot.index)?))
    }

    fn interactive_slots(&self) -> impl DoubleEndedIterator<Item = &Slot> + Clone + '_ {
        self.slots
            .iter()
            .filter(|slot| self.expanded || slot.index == 0)
    }

    fn card(&self, tree: &UiTree, node: NodeId) -> Option<ToastPresentation<'_>> {
        let (index, entry) = self.entry_at(tree, node)?;
        Some(self.presentation(index, entry, self.timer_time))
    }

    fn should_pause(&self, tree: &UiTree, root: NodeId) -> bool {
        tree.pseudo_state(root).contains(P::HOVERED)
            || self.hover.iter().any(|entry| {
                entry.live_position(tree).is_some_and(|point| {
                    Self::hover_contains(tree, root, entry, point, &self.retained)
                })
            })
            || self.swipe.is_some_and(|swipe| swipe.has_capture(tree))
            || tree
                .focused_seats()
                .any(|(_, focus)| within(tree, focus, root))
    }

    fn should_suspend(&self, tree: &UiTree, root: NodeId) -> bool {
        self.manually_suspended
            || !tree.window_has_focus(tree.interaction_root(root))
            || tree
                .semantic_flags(root)
                .intersects(Flags::HIDDEN | Flags::DISABLED)
    }

    fn pause_state_changed(&self, tree: &UiTree, root: NodeId) -> bool {
        self.suspended != self.should_suspend(tree, root)
            || self.paused != self.should_pause(tree, root)
    }

    fn observe_timer_state(&mut self, tree: &UiTree, root: NodeId, now: Duration) -> bool {
        let paused = self.should_pause(tree, root);
        let suspended = self.should_suspend(tree, root);
        if (self.paused, self.suspended) == (paused, suspended) {
            return false;
        }
        self.paused = paused;
        self.suspended = suspended;
        self.sync_timers(now);
        true
    }

    fn has_exits(&self) -> bool {
        self.retained.iter().any(|slot| slot.exiting)
    }

    fn hover_contains(
        tree: &UiTree,
        root: NodeId,
        entry: &HoverEntry<Option<OccupantId>>,
        point: [f32; 2],
        retained: &[RetainedSlot],
    ) -> bool {
        entry
            .metadata
            .is_some_and(|owner| owner.node == root && owner.is_live_in(tree))
            && Self::in_viewport(
                tree,
                root,
                entry.surface.node,
                entry.seat.seat,
                entry.contact,
                point,
                retained,
            )
    }

    fn in_viewport(
        tree: &UiTree,
        root: NodeId,
        surface: NodeId,
        seat: SeatId,
        contact: PointerContact,
        point: [f32; 2],
        retained: &[RetainedSlot],
    ) -> bool {
        let contains = |bounds: Rect| bounds.contains(point[0], point[1]);
        tree.interaction_root(root) == surface
            && tree.can_interact_for_seat(surface, seat, root, Interaction::Pointer)
            && (tree
                .overlay_anchor_bounds(surface, root)
                .is_some_and(contains)
                || retained.iter().any(|slot| {
                    let Some(held) = slot.deferred.filter(|held| held.contact == contact) else {
                        return false;
                    };
                    if !slot.owner.is_live_in(tree) {
                        return false;
                    }
                    // Exit paint is outside layout and cannot be used as an interactive anchor.
                    let bounds = if slot.exiting {
                        held.exit_bounds
                            .zip(tree.placement_viewport(surface))
                            .and_then(|(bounds, viewport)| bounds.intersection(viewport))
                    } else {
                        tree.overlay_anchor_bounds(surface, slot.owner.node)
                    };
                    bounds.is_some_and(contains)
                }))
    }

    fn retain_hover(&mut self, tree: &UiTree, root: NodeId) -> bool {
        let retained = &self.retained;
        self.hover.retain_live(tree, |entry, point| {
            Self::hover_contains(tree, root, entry, point, retained)
        })
    }

    fn update_hover(&mut self, input: &RoutedInput<'_>, root: NodeId) -> bool {
        let changed = match *input.event {
            InputEvent::PointerMove { id, .. }
            | InputEvent::PointerDown { id, .. }
            | InputEvent::PointerUp { id, .. }
                if input.physical_pointer =>
            {
                let contact = (input.pointer_device, id);
                let tree = &*input.tree;
                if tree
                    .pointer_position_in_for_device(input.surface, contact.0, id)
                    .is_some_and(|point| {
                        Self::in_viewport(
                            tree,
                            root,
                            input.surface,
                            input.seat,
                            contact,
                            point,
                            &self.retained,
                        )
                    })
                {
                    self.hover
                        .insert(tree, input.surface, contact, tree.occupant_id(root))
                } else {
                    self.hover.remove(contact)
                }
            }
            InputEvent::PointerLeave { id } | InputEvent::PointerCancel { id }
                if input.physical_pointer =>
            {
                self.hover.remove((input.pointer_device, id))
            }
            InputEvent::WindowFocus(false) => self.hover.clear_surface(input.surface),
            _ => false,
        };
        self.retain_hover(input.tree, root) || changed
    }

    fn needs_geometry_sync(&self, tree: &UiTree, root: NodeId) -> bool {
        self.timer_projection_dirty
            || self.pause_state_changed(tree, root)
            || self.hover.iter().any(|entry| {
                entry.live_position(tree).is_none_or(|point| {
                    !Self::hover_contains(tree, root, entry, point, &self.retained)
                })
            })
            || self.swipe.is_some_and(|swipe| !swipe.has_capture(tree))
            || self.retained.iter().any(|slot| {
                !slot.owner.is_live_in(tree)
                    || slot.authored_opacity.is_some()
                        && tree
                            .style(slot.owner.node)
                            .is_some_and(|style| style.opacity != 0.0)
            })
    }

    fn countdowns(&self) -> impl Iterator<Item = ToastDeadline> + '_ {
        self.queue.iter().enumerate().filter_map(|(index, entry)| {
            (entry.node.is_some() && (self.expanded || index == 0))
                .then_some(entry.deadline)
                .flatten()
        })
    }

    fn next_deadline(&self) -> Option<Duration> {
        self.countdowns()
            .filter_map(|timer| match timer {
                ToastDeadline::Running(deadline) => Some(deadline),
                ToastDeadline::Remaining(_) => None,
            })
            .min()
    }

    pub(super) fn rebase_deadlines(&mut self, old: Duration, now: Duration) {
        self.timer_time = now;
        for entry in &mut self.queue {
            if let Some(ToastDeadline::Running(deadline)) = &mut entry.deadline {
                *deadline = now.saturating_add(deadline.saturating_sub(old));
            }
        }
    }

    fn sync_slots(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        nodes: &[NodeId],
        reset_reflow: bool,
    ) {
        let mut recycled = SmallVec::<[NodeId; 3]>::new();
        self.retain_hover(tree, root);
        let hover = &self.hover;
        let holds_slot = |contact| !reset_reflow && hover.contains(contact);
        self.retained.retain_mut(|slot| {
            if !slot.owner.is_live_in(tree) {
                return false;
            }
            let node = slot.owner.node;
            let deferred = slot.deferred.is_some_and(|held| holds_slot(held.contact));
            if nodes.contains(&node) && slot.sync(tree, deferred) {
                return true;
            }
            if slot.exiting {
                tree.cancel_exit(node);
            }
            slot.restore(tree);
            recycled.push(node);
            false
        });
        let pointer_dismissed = self.pointer_dismissed.take();
        for &Slot { node, toast, .. } in &self.slots {
            if nodes.contains(&node)
                && !self.queue.iter().any(|entry| entry.id == toast)
                && let Some(owner) = tree.occupant_id(node)
            {
                tree.set_pseudo_state(node, P::ACTIVE, false);
                let deferred = pointer_dismissed
                    .filter(|&(dismissed, contact)| {
                        dismissed == toast && self.expanded && holds_slot(contact)
                    })
                    .map(|(_, contact)| DeferredSlot {
                        contact,
                        exit_bounds: tree.overlay_anchor_bounds(tree.interaction_root(root), node),
                    });
                let exiting = tree.start_exit(node);
                if exiting || deferred.is_some() {
                    let translation = self
                        .swipe_translation
                        .take_if(|translation| {
                            exiting && self.swipe.is_none() && translation.node == node
                        })
                        .map(|translation| translation.lease);
                    let mut slot = RetainedSlot {
                        owner,
                        exiting,
                        deferred,
                        authored_opacity: None,
                        translation,
                    };
                    if deferred.is_some() {
                        // Inert slots retain layout while ending paint and interaction independently.
                        tree.set_control_semantics(
                            node,
                            Some(ControlSemantics {
                                role: Role::Status,
                                inert: true,
                                ..Default::default()
                            }),
                        );
                        if !exiting {
                            slot.conceal(tree);
                        }
                    }
                    tree.set_touch_drag(node, false);
                    self.retained.push(slot);
                }
            }
        }
        let held = |node| self.retained.iter().any(|slot| slot.owner.node == node);
        let visible = self.visible_count.min(nodes.len()).saturating_sub(
            self.retained
                .iter()
                .filter(|slot| slot.deferred.is_some())
                .count(),
        );
        let assigned = |node| {
            self.queue
                .iter()
                .take(visible)
                .any(|entry| entry.node == Some(node))
        };
        let mut available = nodes
            .iter()
            .copied()
            .filter(|&node| !assigned(node) && !held(node))
            .collect::<SmallVec<[_; 3]>>()
            .into_iter();
        for (index, entry) in self.queue.iter_mut().enumerate() {
            if index >= visible {
                entry.node = None;
            } else if entry.node.is_none_or(|node| !nodes.contains(&node)) {
                entry.node = available.next();
            }
        }
        let next: SmallVec<[_; 3]> = self
            .queue
            .iter()
            .take(visible)
            .enumerate()
            .filter_map(|(index, entry)| {
                Some(Slot {
                    node: entry.node?,
                    toast: entry.id,
                    index,
                })
            })
            .collect();
        recycled.extend(
            self.slots
                .iter()
                .filter(|old| {
                    !next
                        .iter()
                        .any(|slot| slot.node == old.node && slot.toast == old.toast)
                        && !held(old.node)
                })
                .map(|slot| slot.node),
        );
        if !recycled.is_empty() {
            tree.reset_interactive_subtrees(recycled.iter().copied());
            for node in recycled {
                let _ = tree.retire_occupant(node);
            }
        }
        self.slots = next;
        if self.swipe.is_some_and(|swipe| {
            !swipe.has_capture(tree)
                || !self
                    .interactive_slots()
                    .any(|slot| slot.node == swipe.owner())
        }) {
            cancel_swipe(tree, &mut self.swipe);
        }
    }

    fn clear_swipe_translation(&mut self, tree: &mut UiTree) {
        if let Some(translation) = self.swipe_translation.take() {
            let _ = tree.release_motion_sample(translation.lease);
        }
    }

    fn sync_swipe_translation(&mut self, tree: &mut UiTree) {
        let swipe = self
            .swipe
            .or(self.release)
            .filter(|swipe| self.swipe_motion && swipe.claimed);
        if self.swipe_translation.as_ref().is_some_and(|translation| {
            swipe.is_none_or(|swipe| swipe.owner() != translation.node)
                || !tree.motion_sample_lease_live(translation.lease)
        }) {
            self.clear_swipe_translation(tree);
        }
        let Some(swipe) = swipe else {
            return;
        };
        let node = swipe.owner();
        if self.swipe_translation.is_none() {
            let channel = match self.swipe_direction {
                Some(SwipeDirection::Up | SwipeDirection::Down) => MotionProperty::TranslateY,
                _ => MotionProperty::TranslateX,
            };
            self.swipe_translation =
                tree.lease_motion_sample(node, channel)
                    .map(|lease| SwipeTranslation {
                        node,
                        lease,
                        resting: tree.motion_sample(node, channel).unwrap_or_default()[0],
                    });
        }
        if let Some(translation) = &self.swipe_translation {
            let _ = tree.write_leased_motion_sample(
                translation.lease,
                Some([translation.resting + swipe.offset, 0.0, 0.0, 0.0]),
            );
        }
    }

    fn sync_timers(&mut self, now: Duration) {
        self.sync_timers_with_promotions(now, now, &[]);
    }

    fn sync_timers_with_promotions(
        &mut self,
        now: Duration,
        sampled: Duration,
        presented: &[ToastId],
    ) {
        self.timer_time = now;
        let expanded = self.expanded;
        let running = !self.paused && !self.suspended;
        for (index, entry) in self.queue.iter_mut().enumerate() {
            let active = running && entry.node.is_some() && (expanded || index == 0);
            match (active, entry.deadline) {
                (true, Some(ToastDeadline::Remaining(remaining))) => {
                    let start = if presented.contains(&entry.id) {
                        now
                    } else {
                        sampled
                    };
                    entry.deadline = Some(ToastDeadline::Running(start.saturating_add(remaining)));
                }
                (false, Some(ToastDeadline::Running(deadline))) if deadline > now => {
                    entry.deadline = Some(ToastDeadline::Remaining(deadline - now));
                }
                _ => {}
            }
        }
    }

    fn sync_tab_order(&mut self, tree: &mut UiTree, root: NodeId, nodes: &[NodeId]) {
        let mut order = SmallVec::<[NodeId; 8]>::new();
        {
            let logical = self.interactive_slots().map(|slot| slot.node);
            let authored = nodes
                .iter()
                .copied()
                .filter(|node| logical.clone().any(|card| card == *node));
            if !logical.clone().eq(authored) {
                let mut cards = logical.clone();
                let mut pending = SmallVec::<[NodeId; 8]>::new();
                pending.push(root);
                while let Some(mut node) = pending.pop() {
                    if nodes.contains(&node) {
                        if !logical.clone().any(|card| card == node) {
                            continue;
                        }
                        node = cards
                            .next()
                            .expect("one traversal position per interactive card");
                    }
                    if node != root && tree.layers().is_layer_root(node) {
                        continue;
                    }
                    if tree.focus_mode(node) == FocusMode::All
                        && tree
                            .style(node)
                            .is_some_and(|style| style.tab_index.unwrap_or_default() >= 0)
                    {
                        order.push(node);
                    }
                    pending.extend(tree.children(node).iter().rev().copied());
                }
            }
        }
        if self.tab_order != order {
            tree.set_focus_scope(
                root,
                (!order.is_empty()).then(|| FocusScope {
                    tab_order: order.to_vec(),
                    ..Default::default()
                }),
            );
            self.tab_order = order;
        }
    }

    fn project(&self, projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
        let viewport = || Projection {
            pseudo: if self.expanded { P::OPEN } else { P::empty() },
            state: Some(if self.expanded {
                "expanded"
            } else {
                "collapsed"
            }),
            ..Default::default()
        };
        let mut root = viewport();
        root.semantics.live = Some(LiveRegion::Polite);
        projector.project(tree, control.spec, control.root, None, root);
        if let Some(trigger) = control.part(TRIGGER) {
            tree.set_control_hidden(trigger, self.queue.is_empty());
            activation(tree, trigger, FocusMode::All, ControlKeys::empty());
            let mut next = viewport();
            next.semantics.actions = activatable(control.writable() && !self.queue.is_empty());
            next.semantics
                .controls
                .extend(self.slots.iter().map(|slot| slot.node));
            projector.project(tree, control.spec, trigger, Some(TRIGGER), next);
        }
        let mut held_depths: SmallVec<[usize; 3]> = self
            .retained
            .iter()
            .filter_map(|slot| {
                tree.state_attr(slot.owner.node, "data-stack-depth")?
                    .parse()
                    .ok()
            })
            .collect();
        held_depths.sort_unstable();
        for binding in &control.parts {
            let node = binding.node;
            if self
                .retained
                .iter()
                .any(|slot| within(tree, node, slot.owner.node))
            {
                continue;
            }
            let part = binding.owner.part;
            let entry = self.entry_at(tree, node);
            let card = entry.map(|(index, entry)| self.presentation(index, entry, self.timer_time));
            let mut next = Projection::default();
            match part {
                ITEM => {
                    tree.set_pseudo_state(
                        node,
                        P::ACTIVE,
                        card.as_ref().is_some_and(|card| {
                            card.node == Some(node) && matches!(card.timer, ToastTimer::Running(_))
                        }),
                    );
                    let Some(card) = card.filter(|card| card.node == Some(node)) else {
                        next.semantics.live_off = true;
                        tree.set_control_hidden(node, true);
                        tree.set_touch_drag(node, false);
                        projector.project(tree, control.spec, node, Some(part), next);
                        continue;
                    };
                    if card.toast.urgent {
                        // Urgent toasts are announced via their dedicated assertive alert node.
                        next.semantics.live_off = true;
                    }
                    tree.set_control_hidden(node, false);
                    let fallback_focus = card.interactive
                        && tree
                            .style(node)
                            .is_some_and(|style| style.focus_mode == FocusMode::None);
                    tree.set_control_focus_mode(
                        node,
                        fallback_focus.then_some(FocusMode::Accessibility),
                    );
                    tree.set_touch_drag(node, card.interactive);
                    next.semantics.inert = !card.interactive;
                    next.state = Some(if card.interactive { "visible" } else { "peek" });
                    if self.expanded {
                        next.attr("data-expanded", "true");
                    }
                    next.attr("data-toast-id", card.id.to_string());
                    if let Some(depth) = card.depth {
                        next.attr("data-depth", depth.to_string());
                        let depth = held_depths
                            .iter()
                            .fold(depth, |depth, &held| depth + usize::from(held <= depth));
                        next.attr("data-stack-depth", depth.to_string());
                    }
                    next.attr("data-peek-offset", card.peek_offset.to_string());
                    next.attr(
                        "data-timer",
                        match card.timer {
                            ToastTimer::Running(_) => "running",
                            ToastTimer::Paused(_) => "paused",
                            ToastTimer::Suspended(_) => "suspended",
                            ToastTimer::Persistent => "persistent",
                        },
                    );
                    if let Some(tone) = entry.and_then(|(_, entry)| entry.tone.as_ref()) {
                        next.attr("data-tone", tone.as_str());
                    }
                    if card.toast.urgent {
                        next.attr("data-urgent", "true");
                    }
                    if card.toast.action.is_some() {
                        next.attr("data-actionable", "true");
                    }
                    let swipe = self
                        .swipe
                        .or(self.release)
                        .filter(|swipe| swipe.claimed && swipe.owner() == node);
                    if let Some(swipe) = swipe {
                        next.attr("data-swiping", "true");
                        next.attr("data-swipe-offset", swipe.offset.to_string());
                    }
                    next.semantics.label = Some(card.toast.message.clone());
                }
                MESSAGE => {
                    // The owning ITEM status node already announces the toast message once.
                    next.semantics.live_off = true;
                    if let Some(tone) = entry.and_then(|(_, entry)| entry.tone.as_ref()) {
                        next.attr("data-tone", tone.as_str());
                    }
                    if let Some(card) = card {
                        if card.toast.urgent {
                            next.attr("data-urgent", "true");
                        }
                        if !matches!(tree.text_content(node), Some(TextContent::Plain(text)) if text == card.toast.message)
                        {
                            let _ = tree
                                .node_mut(node)
                                .and_then(|mut node| node.set_text(card.toast.message.clone()));
                        }
                    }
                }
                TOAST_ACTION | TOAST_DISMISS => {
                    next.semantics.live_off = true;
                    let active = card
                        .is_some_and(|card| part == TOAST_DISMISS || card.toast.action.is_some());
                    tree.set_control_hidden(node, !active);
                    if active {
                        activation(tree, node, FocusMode::All, ControlKeys::empty());
                        next.semantics.actions =
                            activatable(card.is_some_and(|card| card.interactive));
                    }
                }
                _ => continue,
            }
            projector.project(tree, control.spec, node, Some(part), next);
        }
    }
}

#[derive(Debug)]
pub(crate) enum Feedback {
    Toast(Box<Deck>),
    Meter(Meter),
}

impl Feedback {
    pub fn new(kind: ControlKind) -> Self {
        if kind == ControlKind::ToastViewport {
            Self::Toast(Box::default())
        } else {
            Self::Meter(Meter::default())
        }
    }

    pub fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        match self {
            Self::Toast(deck) => deck.configure(prop),
            Self::Meter(meter) => *meter = Meter::from_props(prop),
        }
    }

    pub fn default_value(&self) -> UiValue {
        match self {
            Self::Toast(_) => UiValue::Bool(false),
            Self::Meter(meter) => UiValue::F64(meter.min),
        }
    }

    pub fn accepts(&self, value: &UiValue) -> bool {
        match self {
            Self::Toast(_) => matches!(value, UiValue::Null | UiValue::Bool(_)),
            Self::Meter(_) => *value == UiValue::Null || scalar(value).is_some(),
        }
    }

    pub fn project(&self, projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
        match self {
            Self::Toast(deck) => deck.project(projector, tree, control),
            Self::Meter(meter) => meter.project(projector, tree, control),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Meter {
    min: f64,
    max: f64,
    low: f64,
    high: f64,
    optimum: f64,
    invalid_reading: SmolStr,
    value_text: Option<SmolStr>,
}

impl Default for Meter {
    fn default() -> Self {
        Self::from_props(|_| UiValue::Null)
    }
}

impl Meter {
    fn from_props(prop: impl Fn(&str) -> UiValue) -> Self {
        let number = |name, default| scalar(&prop(name)).unwrap_or(default);
        let [min, max] = crate::controls::drag_number::numeric_bounds(&prop);
        let min = min.unwrap_or(0.0);
        let max = max.unwrap_or(1.0).max(min);
        let low = number("low", min).clamp(min, max);
        let high = number("high", max).clamp(low, max);
        let optimum = number("optimum", min.midpoint(max)).clamp(min, max);
        Self {
            min,
            max,
            low,
            high,
            optimum,
            invalid_reading: prop("invalid-reading")
                .as_str()
                .map_or_else(|| SmolStr::new_static("Unavailable"), SmolStr::new),
            value_text: prop("value-text").as_str().map(SmolStr::new),
        }
    }

    fn project(&self, projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
        let value = scalar(&control.accepted)
            .unwrap_or(self.min)
            .clamp(self.min, self.max);
        let zone = |value| {
            if value < self.low {
                0_i32
            } else if value > self.high {
                2
            } else {
                1
            }
        };
        let valid = self.max > self.min;
        let threshold = match (valid, zone(value)) {
            (false, _) => "invalid",
            (_, 0) => "low",
            (_, 2) => "high",
            _ => "normal",
        };
        let quality = match (valid, (zone(value) - zone(self.optimum)).abs()) {
            (false, _) => "invalid",
            (_, 0) => "optimum",
            (_, 1) => "suboptimal",
            _ => "least-optimal",
        };
        let span = self.max - self.min;
        let fill = if !valid {
            0.0
        } else if span.is_finite() {
            (value - self.min) / span
        } else {
            (value * 0.5 - self.min * 0.5) / (self.max * 0.5 - self.min * 0.5)
        };
        let reading = if valid {
            SmolStr::new(format_args!("{value} / {}", self.max).to_string())
        } else {
            self.invalid_reading.clone()
        };
        let projection = || {
            let mut next = Projection {
                pseudo: control.projected_state() | if valid { P::empty() } else { P::INVALID },
                state: Some(threshold),
                ..Default::default()
            };
            next.attr(
                "data-level",
                if valid && value == self.optimum {
                    "optimum"
                } else {
                    threshold
                },
            );
            next.attr("data-threshold", threshold);
            next.attr("data-quality", quality);
            next.attr("data-fill", fill.to_string());
            next.attr("data-readout", reading.clone());
            next
        };
        let mut next = projection();
        next.semantics.numeric = valid.then_some(SemanticsNumeric {
            value,
            min: self.min,
            max: self.max,
            step: 0.0,
        });
        let mut properties = SemanticsProperties::default();
        properties.valuetext = if valid {
            tree.authored_semantics(control.root)
                .and_then(|node| node.properties.as_ref()?.valuetext.clone())
                .or_else(|| self.value_text.clone())
        } else {
            None
        }
        .or(Some(reading.clone()));
        next.semantics.properties = Some(Arc::new(properties));
        projector.project(tree, control.spec, control.root, None, next);
        if let Some(node) = control.part(METER_FILL) {
            if let Ok(mut fill_node) = tree.node_mut(node) {
                let _ = fill_node.apply_property("scale-x", &UiValue::F64(fill));
            }
            projector.project(tree, control.spec, node, Some(METER_FILL), projection());
        }
        if let Some(node) = control.part(METER_READING) {
            if !matches!(tree.text_content(node), Some(TextContent::Plain(text)) if text == reading)
                && let Ok(mut reading_node) = tree.node_mut(node)
            {
                let _ = reading_node.set_text(reading.clone());
            }
            projector.project(tree, control.spec, node, Some(METER_READING), projection());
        }
    }
}

impl BaseRuntime {
    fn toast_deck(&self, viewport: ControlId) -> Option<&Deck> {
        let Behavior::Feedback(feedback) = &self.controls.get(viewport)?.behavior else {
            return None;
        };
        let Feedback::Toast(deck) = feedback.as_ref() else {
            return None;
        };
        Some(deck)
    }

    fn toast_deck_mut(&mut self, viewport: ControlId) -> Option<&mut Deck> {
        let Behavior::Feedback(feedback) = &mut self.controls.get_mut(viewport)?.behavior else {
            return None;
        };
        let Feedback::Toast(deck) = feedback.as_mut() else {
            return None;
        };
        Some(deck)
    }

    /// Enqueues a notification in arrival order. Returns `None` when the queue or mount timer budget is full.
    pub fn push_toast(
        &mut self,
        tree: &mut UiTree,
        viewport: ControlId,
        toast: Toast,
    ) -> Option<ToastId> {
        self.enqueue_toast(tree, viewport, toast, None)
    }

    /// Enqueues a notification with a per-item `data-tone` value for the skin.
    pub fn push_toast_with_tone(
        &mut self,
        tree: &mut UiTree,
        viewport: ControlId,
        toast: Toast,
        tone: impl Into<SmolStr>,
    ) -> Option<ToastId> {
        self.enqueue_toast(tree, viewport, toast, Some(tone.into()))
    }

    fn enqueue_toast(
        &mut self,
        tree: &mut UiTree,
        viewport: ControlId,
        toast: Toast,
        tone: Option<SmolStr>,
    ) -> Option<ToastId> {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return None;
        }
        let root = self.controls.get(viewport)?.root;
        self.sync_due_toasts(tree, viewport);
        let deck = self.toast_deck(viewport)?;
        if deck.queue.len() >= deck.capacity {
            return None;
        }
        let id = ToastId(TransactionId::allocate().0);
        let remaining = if toast.urgent || toast.action.is_some() {
            None
        } else {
            toast.timeout
        };
        let timer = if remaining.is_some() {
            tree.reserve_mount_timer(root).ok()?
        } else {
            None
        };
        let announcement = (toast.urgent && !toast.message.trim().is_empty())
            .then(|| {
                let node = tree.spawn(NodeKind::Box, NodeStyle::default());
                if let Ok(mut item) = tree.node_mut(node) {
                    let _ = item.edit_style(|style| style.position = Position::Absolute);
                    let _ = item.apply_property("width", &UiValue::F64(0.0));
                    let _ = item.apply_property("height", &UiValue::F64(0.0));
                    let _ = item.apply_property("pointer-filter", &UiValue::from("ignore-tree"));
                    let mut semantics = SemanticsNode::default();
                    semantics.role = Role::Alert;
                    semantics.label = Some(toast.message.clone());
                    semantics.live = Some(LiveRegion::Assertive);
                    let _ = item.set_semantics(Some(semantics));
                }
                if tree.append_child(root, node).is_ok() {
                    Some(node)
                } else {
                    let _ = tree.remove_subtree(node);
                    None
                }
            })
            .flatten();
        self.toast_deck_mut(viewport)?.queue.push_back(Entry {
            id,
            toast,
            tone,
            deadline: remaining.map(ToastDeadline::Remaining),
            _timer: timer,
            node: None,
            announcement,
        });
        self.project(tree, viewport);
        Some(id)
    }

    /// Removes a toast from the queue, retaining its painted slot until any exit completes.
    pub fn dismiss_toast(
        &mut self,
        tree: &mut UiTree,
        viewport: ControlId,
        toast: ToastId,
    ) -> bool {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return false;
        }
        if self
            .toast_deck_mut(viewport)
            .is_some_and(|deck| deck.remove(tree, toast))
        {
            self.project(tree, viewport);
            true
        } else {
            false
        }
    }

    /// Returns all queued entries in order, including those that have no current skin slot.
    pub fn toast_presentations(
        &self,
        viewport: ControlId,
    ) -> impl Iterator<Item = ToastPresentation<'_>> + '_ {
        self.toast_deck(viewport).into_iter().flat_map(|deck| {
            deck.queue.iter().enumerate().map(|(index, entry)| {
                deck.presentation(index, entry, self.timed.sampled_time().max(deck.timer_time))
            })
        })
    }

    /// Suspends automatic expiry until the caller resumes the viewport.
    /// Supply the transition time with [`Self::sample_timer_time`] between clocked frames.
    pub fn set_toast_suspended(
        &mut self,
        tree: &mut UiTree,
        viewport: ControlId,
        suspended: bool,
    ) -> bool {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return false;
        }
        self.sync_due_toasts(tree, viewport);
        let Some(deck) = self.toast_deck_mut(viewport) else {
            return false;
        };
        if deck.manually_suspended == suspended {
            return false;
        }
        deck.manually_suspended = suspended;
        self.project(tree, viewport);
        true
    }

    pub(super) fn sync_feedback(&mut self, tree: &mut UiTree, id: ControlId) {
        let now = self.timed.now(tree);
        let root = self.controls[id].root;
        let mut presented = SmallVec::<[_; 3]>::new();
        if let Some(deck) = self.toast_deck_mut(id) {
            deck.observe_timer_state(tree, root, now);
            presented.extend(deck.slots.iter().map(|slot| slot.toast));
        }
        while let Some(deadline) = self
            .toast_deck(id)
            .and_then(Deck::next_deadline)
            .filter(|&deadline| deadline <= now)
        {
            if let Some(deck) = self.toast_deck_mut(id) {
                deck.queue
                    .retain(|entry| entry.deadline != Some(ToastDeadline::Running(deadline)));
            }
            self.sync_feedback_at(tree, id, deadline, now, &presented);
        }
        self.sync_feedback_at(tree, id, now, now, &presented);
    }

    fn sync_due_toasts(&mut self, tree: &mut UiTree, id: ControlId) {
        if self
            .toast_deck(id)
            .and_then(Deck::next_deadline)
            .is_some_and(|deadline| deadline <= self.timed.now(tree))
        {
            self.project(tree, id);
        }
    }

    fn sync_feedback_at(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        now: Duration,
        sampled: Duration,
        presented: &[ToastId],
    ) {
        let control = &mut self.controls[id];
        let root = control.root;
        let Behavior::Feedback(feedback) = &mut control.behavior else {
            return;
        };
        let Feedback::Toast(deck) = feedback.as_mut() else {
            return;
        };
        if std::mem::take(&mut deck.swipe_config_changed) {
            cancel_swipe(tree, &mut deck.swipe);
            deck.clear_swipe_translation(tree);
        }
        tree.set_outside_dismiss_exempt(root, true);
        let mut nodes: SmallVec<[_; 3]> = control
            .parts
            .iter()
            .filter(|binding| binding.owner.part == ITEM && tree.kind(binding.node).is_some())
            .map(|binding| binding.node)
            .collect();
        nodes.sort_by_cached_key(|&node| authored_order(tree, root, node));
        let expanded = control.value_state.accepted == UiValue::Bool(true);
        let reset_reflow = expanded != deck.expanded;
        deck.expanded = expanded;
        let displaced: SmallVec<[_; 2]> = tree
            .focused_seats()
            .filter_map(|(seat, focused)| {
                let slot = deck
                    .slots
                    .iter()
                    .find(|slot| within(tree, focused, slot.node))?;
                Some((seat, focused, *slot))
            })
            .collect();
        deck.sync_slots(tree, root, &nodes, reset_reflow);
        deck.sync_grid_rows(tree, &nodes);
        if deck.grid_rows.is_empty() {
            self.toast_grids.remove(&id);
        } else {
            self.toast_grids.insert(id);
        }
        deck.sync_swipe_translation(tree);
        deck.sync_tab_order(tree, root, &nodes);
        let displaced: SmallVec<[_; 2]> = displaced
            .into_iter()
            .filter(|(_, _, old)| {
                !deck
                    .interactive_slots()
                    .any(|slot| slot.node == old.node && slot.toast == old.toast)
            })
            .collect();
        if !displaced.is_empty()
            && let Some(projector) = &self.projector
        {
            control.behavior.project(projector, tree, control);
            let Behavior::Feedback(feedback) = &control.behavior else {
                return;
            };
            let Feedback::Toast(deck) = feedback.as_ref() else {
                return;
            };
            let surface = tree.interaction_root(root);
            for (seat, old_focus, old) in displaced {
                let cards = deck
                    .interactive_slots()
                    .filter(|slot| slot.index >= old.index)
                    .chain(
                        deck.interactive_slots()
                            .rev()
                            .filter(|slot| slot.index < old.index),
                    );
                let mut restored = false;
                for card in cards {
                    let parts = |part| {
                        control.parts.iter().filter_map(move |binding| {
                            (binding.owner.part == part).then_some(binding.node)
                        })
                    };
                    if parts(TOAST_DISMISS)
                        .chain(parts(TOAST_ACTION))
                        .chain(std::iter::once(card.node))
                        .any(|node| {
                            within(tree, node, card.node)
                                && tree.set_focus_for_seat(surface, seat, node)
                        })
                    {
                        restored = true;
                        break;
                    }
                }
                if !restored {
                    let previous = deck
                        .prior_focus
                        .iter()
                        .find(|&&(owner, node, identity)| {
                            owner == seat
                                && tree.kind(node).is_some()
                                && tree.semantics_id(node) == identity
                        })
                        .map(|&(_, node, _)| node);
                    if !previous.is_some_and(|node| tree.set_focus_for_seat(surface, seat, node))
                        && !control
                            .part(TRIGGER)
                            .is_some_and(|node| tree.set_focus_for_seat(surface, seat, node))
                        && tree.focused_for_seat(seat) == Some(old_focus)
                    {
                        tree.clear_focus_for_seat(seat);
                    }
                }
            }
        }
        let Behavior::Feedback(feedback) = &mut control.behavior else {
            return;
        };
        let Feedback::Toast(deck) = feedback.as_mut() else {
            return;
        };
        deck.paused = deck.should_pause(tree, root);
        deck.suspended = deck.should_suspend(tree, root);
        deck.timer_projection_dirty = false;
        deck.sync_timers_with_promotions(now, sampled, presented);
        if deck.hover.is_hovered()
            || deck.swipe.is_some()
            || (deck.paused || deck.suspended) && deck.countdowns().next().is_some()
        {
            self.paused_toasts.insert(id);
        } else {
            self.paused_toasts.remove(&id);
        }
        self.timed
            .schedule_toast_deck(tree, id, root, deck.next_deadline(), deck.has_exits());
    }

    pub(super) fn rebase_toast_control(
        &mut self,
        tree: &UiTree,
        id: ControlId,
        old: Duration,
        now: Duration,
    ) {
        if !self.timed.contains(&id) {
            return;
        }
        let root = self.controls[id].root;
        let Some(deck) = self.toast_deck_mut(id) else {
            return;
        };
        deck.rebase_deadlines(old, now);
        let deadline = deck.next_deadline();
        let exiting = deck.has_exits();
        self.timed
            .schedule_toast_deck(tree, id, root, deadline, exiting);
    }

    pub(super) fn pause_elapsed_toasts(&mut self, tree: &mut UiTree) {
        // An elapsed-only frame can observe direct focus changes without an input sample.
        let mut paused: SmallVec<[_; 4]> = self
            .timed
            .toast_decks()
            .filter(|&id| {
                self.toast_deck(id).is_some_and(|deck| {
                    let root = self.controls[id].root;
                    deck.next_deadline().is_some()
                        && (deck.should_pause(tree, root) || deck.should_suspend(tree, root))
                })
            })
            .collect();
        paused.sort_unstable();
        for id in paused {
            self.project(tree, id);
        }
    }

    fn toast_lifecycle_decks(&self) -> impl Iterator<Item = ControlId> + '_ {
        self.timed.toast_decks().chain(
            self.paused_toasts
                .iter()
                .copied()
                .filter(|id| !self.timed.contains(id)),
        )
    }

    pub(super) fn sample_toast_timer_transitions(&mut self, tree: &UiTree, now: Duration) {
        let decks: SmallVec<[_; 4]> = self.toast_lifecycle_decks().collect();
        for id in decks {
            let root = self.controls[id].root;
            let Some(deck) = self.toast_deck_mut(id) else {
                continue;
            };
            if deck.observe_timer_state(tree, root, now) {
                deck.timer_projection_dirty = true;
                let deadline = deck.next_deadline();
                let exiting = deck.has_exits();
                self.paused_toasts.insert(id);
                self.timed
                    .schedule_toast_deck(tree, id, root, deadline, exiting);
            }
        }
    }

    pub(super) fn sync_paused_toasts(&mut self, tree: &mut UiTree) {
        let mut changed: SmallVec<[_; 4]> = self
            .toast_lifecycle_decks()
            .filter(|&id| {
                self.toast_deck(id)
                    .is_some_and(|deck| deck.needs_geometry_sync(tree, self.controls[id].root))
            })
            .collect();
        changed.sort_unstable();
        for id in changed {
            self.project(tree, id);
        }
    }

    pub(super) fn sync_toast_grid_layout(&mut self, tree: &mut UiTree) {
        // A style projection can restore an authored grid line after the deck has reflowed.
        let changed: SmallVec<[_; 4]> = self
            .toast_grids
            .iter()
            .copied()
            .filter(|&id| {
                self.toast_deck(id).is_some_and(|deck| {
                    deck.grid_rows.iter().any(|row| {
                        !row.owner.is_live_in(tree)
                            || SlotRow::read(tree, row.owner.node) != Some(row.applied)
                    })
                })
            })
            .collect();
        for id in changed {
            self.project(tree, id);
        }
    }

    pub(super) fn retire_feedback(&mut self, tree: &mut UiTree, id: ControlId) {
        self.paused_toasts.remove(&id);
        self.toast_grids.remove(&id);
        let root = self.controls[id].root;
        tree.set_outside_dismiss_exempt(root, false);
        if let Some(deck) = self.toast_deck_mut(id) {
            cancel_swipe(tree, &mut deck.swipe);
            deck.clear_swipe_translation(tree);
            for mut row in deck.grid_rows.drain(..) {
                row.restore(tree);
            }
            if !deck.tab_order.is_empty() {
                tree.set_focus_scope(root, None);
            }
            for node in deck.queue.iter().filter_map(|entry| entry.announcement) {
                let _ = tree.remove_subtree(node);
            }
            for slot in &deck.slots {
                tree.set_touch_drag(slot.node, false);
            }
            for slot in &deck.retained {
                if slot.owner.is_live_in(tree) {
                    if slot.exiting {
                        tree.cancel_exit(slot.owner.node);
                    }
                    slot.restore(tree);
                }
            }
        }
        self.timed.remove(&id);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn activate_feedback(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        let deck = self.toast_deck(id)?;
        let part = self.part_owner(target)?.part;
        if !tree.can_interact_for_seat(surface, seat, target, Interaction::Activate) {
            return None;
        }
        if part == TRIGGER {
            let control = &self.controls[id];
            if deck.queue.is_empty() || !control.writable() || control.port.is_secret(store) {
                return None;
            }
            let value = UiValue::Bool(!deck.expanded);
            let reason = fret_core::ChangeReason::TriggerToggle;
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
            self.preview_edit(
                tree,
                id,
                EditProposal::absolute(value, EditPhase::Commit, reason),
            )?;
            return self.submit(tree, store, id);
        }
        let card = deck.card(tree, target).filter(|card| card.interactive)?;
        let toast = card.id;
        let tx = TransactionId::allocate();
        let key = EditKey {
            control: id,
            generation: self.controls[id].generation,
            seat,
            tx: tx.0,
        };
        if part == TOAST_ACTION {
            tree.emit_action(UiAction::Trigger {
                source: target,
                action: card.toast.action?,
                payload: Some(UiValue::from(toast.to_string().as_str())),
                source_kind: source,
                seat,
                surface: tree.surface_origin(surface),
                tx,
                point: None,
                command_context: None,
            });
        } else if part == TOAST_DISMISS {
            if !self.dismiss_toast(tree, id, toast) {
                return None;
            }
        } else {
            return None;
        }
        Some(key)
    }

    pub(super) fn cleanup_toast_hover(&mut self, input: &mut RoutedInput<'_>) {
        if !input.physical_pointer {
            return;
        }
        let tracked: SmallVec<[_; 4]> = self
            .paused_toasts
            .iter()
            .copied()
            .filter(|&id| {
                self.toast_deck(id).is_some_and(|deck| {
                    deck.hover
                        .iter()
                        .any(|entry| entry.surface.node == input.surface)
                })
            })
            .collect();
        for id in tracked {
            let root = self.controls[id].root;
            if self
                .toast_deck_mut(id)
                .is_some_and(|deck| deck.update_hover(input, root))
            {
                self.project(input.tree, id);
            }
        }
    }

    pub(super) fn route_feedback(
        &mut self,
        input: &mut RoutedInput<'_>,
        escape_handled: bool,
    ) -> bool {
        super::carousel::Carousel::cancel_swipes_for_seat(self, input);
        let mut consumed = false;
        let now = self.timed.now(input.tree);
        let escape = !escape_handled
            && !input.cleanup_only
            && !input.composing
            && !input.confirmed_field_edit
            && matches!(input.event, InputEvent::KeyDown { stroke, repeat: false }
                if stroke.key == KeyCode::Escape && !stroke.modifiers.shortcut());
        let focused_toast = if escape
            && let Some(target) = input.before.filter(|&node| input.target == Some(node))
        {
            std::iter::successors(Some(target), |&node| input.tree.parent(node)).find_map(|node| {
                let owner = self.part_owner(node).filter(|owner| owner.part == ITEM)?;
                let card = self.toast_deck(owner.control)?.card(input.tree, node)?;
                card.interactive.then_some((owner.control, target, card.id))
            })
        } else {
            None
        };
        let activation = if !input.cleanup_only {
            input.tree.input_activation().and_then(|target| {
                let owner = self.part_owner(target)?;
                if !matches!(owner.part, TOAST_DISMISS | TOAST_ACTION) {
                    return None;
                }
                let card = self.toast_deck(owner.control)?.card(input.tree, target)?;
                Some((owner.control, target, card.id))
            })
        } else {
            None
        };
        let ids: SmallVec<[_; 4]> = self
            .controls
            .iter()
            .filter_map(|(id, control)| {
                let Behavior::Feedback(feedback) = &control.behavior else {
                    return None;
                };
                matches!(feedback.as_ref(), Feedback::Toast(deck) if !deck.slots.is_empty() || !deck.retained.is_empty())
                    .then_some(id)
                    .filter(|_| input.tree.interaction_root(control.root) == input.surface)
            })
            .collect();
        for id in ids {
            let root = self.controls[id].root;
            if !input.cleanup_only {
                self.sync_due_toasts(input.tree, id);
            }
            let Some(deck) = self.toast_deck_mut(id) else {
                continue;
            };
            let hover_changed = deck.update_hover(input, root);
            let target = input
                .target
                .filter(|&target| within(input.tree, target, root));
            let swipe_target = deck.swipe.map(Swipe::owner).or_else(|| {
                deck.card(input.tree, target?)
                    .filter(|card| card.interactive)?
                    .node
            });
            let mut swipe_changed = false;
            let mut dismissed = None;
            if let Some(node) = swipe_target {
                let direction = deck.swipe_direction.unwrap_or_else(|| {
                    if input.tree.resolved_layout_direction(root).is_rtl() {
                        SwipeDirection::Left
                    } else {
                        SwipeDirection::Right
                    }
                });
                let result = route_swipe(
                    input,
                    &mut deck.swipe,
                    node,
                    direction,
                    deck.swipe_threshold,
                    false,
                    now,
                );
                consumed |= result.consumed;
                swipe_changed = result.changed;
                if result.release.is_some()
                    && let Some(card) = deck.card(input.tree, node)
                {
                    dismissed = Some(card.id);
                    deck.release = result.release;
                }
            }
            let focused = input.tree.focused_for_seat(input.seat);
            let focus_changed = input.before != focused;
            if focus_changed
                && focused.is_some_and(|node| within(input.tree, node, root))
                && let Some(previous) = input.before.filter(|&node| !within(input.tree, node, root))
            {
                let seat = input.seat;
                deck.prior_focus.retain(|(owner, _, _)| *owner != seat);
                deck.prior_focus
                    .push((seat, previous, input.tree.semantics_id(previous)));
            }
            let window_changed = matches!(input.event, InputEvent::WindowFocus(_));
            let paused = deck.should_pause(input.tree, root);
            if let Some(toast) = dismissed {
                self.project(input.tree, id);
                if let Some(deck) = self.toast_deck_mut(id) {
                    let _ = deck.remove(input.tree, toast);
                    deck.release = None;
                }
                self.project(input.tree, id);
            } else if swipe_changed
                || focus_changed
                || window_changed
                || paused != deck.paused
                || hover_changed
            {
                self.project(input.tree, id);
            }
        }
        if let Some((id, target, toast)) = focused_toast {
            if input.tree.focused_for_seat(input.seat) == Some(target)
                && self
                    .toast_deck(id)
                    .and_then(|deck| deck.card(input.tree, target))
                    .is_some_and(|card| card.interactive && card.id == toast)
            {
                let _ = self.dismiss_toast(input.tree, id, toast);
            }
            return true;
        }
        // Core has already accepted the release. A due timer can recycle its slot before
        // Base handles the activation, including the generic action path after this router.
        if let Some((id, target, toast)) = activation
            && self
                .toast_deck(id)
                .and_then(|deck| deck.card(input.tree, target))
                .is_none_or(|card| card.id != toast)
        {
            return true;
        }
        if !consumed
            && !input.cleanup_only
            && input.physical_pointer
            && !input.composing
            && !input.confirmed_field_edit
            && let InputEvent::PointerUp {
                id: pointer,
                button: PointerButton::Primary,
                ..
            } = *input.event
            && let Some(target) = input.tree.input_activation()
            && let Some(owner) = self
                .part_owner(target)
                .filter(|owner| owner.part == TOAST_DISMISS)
            && input.tree.can_interact_for_seat(
                input.surface,
                input.seat,
                target,
                Interaction::Activate,
            )
            && let Some(deck) = self.toast_deck_mut(owner.control)
            && deck.hover.contains((input.pointer_device, pointer))
            && let Some(card) = deck
                .card(input.tree, target)
                .filter(|card| card.interactive)
        {
            let toast = card.id;
            deck.pointer_dismissed = Some((toast, (input.pointer_device, pointer)));
            if deck.remove(input.tree, toast) {
                self.project(input.tree, owner.control);
                consumed = true;
            } else {
                deck.pointer_dismissed = None;
            }
        }
        consumed
    }

    pub(super) fn advance_feedback(
        &mut self,
        tree: &mut UiTree,
        _store: &mut DataStore,
        id: ControlId,
        _elapsed: Duration,
    ) {
        self.project(tree, id);
    }
}
