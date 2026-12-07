use std::{collections::VecDeque, iter::successors, num::NonZeroUsize};

use fret_core::{
    EffectiveWakeSource, NodeId, OccupantId, PointerFilter, PseudoState, RoutingEvent,
    RoutingReason, RoutingTraceEntry, RoutingTraceSubscription, ScrollCandidate, ScrollDecision,
    UiTree, WakeDemand, WakeLeaseSnapshot, WakeReason,
    behaviors::LayerKind,
    layout::{Display, FlexDirection, Length, Overflow, Position},
};
use fret_data::UiValue;
use fret_render::Rect;

use crate::{
    skin::{list, object},
    views::{enum_name, node_value},
};

mod reactive;

pub use reactive::{
    NodeDependencyTrace, ReactiveBinding, ReactiveEdge, ReactiveEdgeDiagnostic, ReactivePath,
};

/// A recorded route with context from the current tree. The route keeps the original
/// blocker identity even if the node has since been removed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InputDiagnostic<'a> {
    pub sequence: u64,
    pub route: &'a RoutingTraceEntry,
    pub explanation: &'static str,
    pub blocker_pointer_filter: Option<PointerFilter>,
    pub blocker_clip_axes: Option<[bool; 2]>,
    pub blocker_layer: Option<LayerKind>,
    /// A recorded blocker or skipped candidate belongs to a currently exiting branch.
    pub blocker_exiting: bool,
}

impl<'a> InputDiagnostic<'a> {
    fn new(sequence: u64, route: &'a RoutingTraceEntry, tree: &UiTree) -> Self {
        let blocker = route.blocked_by;
        let exiting = |node| exiting_in_route(tree, route.surface, node);
        let blocked_by_exit = blocker.is_some_and(exiting);
        let skipped_exit = route.skipped_hits.iter().any(|hit| exiting(hit.node));
        Self {
            sequence,
            route,
            explanation: match (route.reason, blocked_by_exit, skipped_exit) {
                (RoutingReason::SwallowingUntilEnded, true, _) => {
                    "The scroll owner is exiting. The gesture is swallowed until it ends."
                }
                (_, true, _) => {
                    "The recorded blocker belongs to an exiting subtree that is retiring input."
                }
                (_, false, true) => "Hit-testing skipped a candidate in an exiting subtree.",
                _ => explain_route(route),
            },
            blocker_pointer_filter: blocker.and_then(|id| Some(tree.style(id)?.pointer_filter)),
            blocker_clip_axes: blocker
                .filter(|&id| tree.kind(id).is_some())
                .map(|id| tree.clip_axes(id)),
            blocker_layer: blocker
                .filter(|&id| tree.layers().contains(id))
                .and_then(|id| {
                    tree.layers()
                        .paint_order()
                        .find(|layer| layer.root == id)
                        .map(|layer| layer.kind)
                }),
            blocker_exiting: blocked_by_exit || skipped_exit,
        }
    }

    pub(crate) fn model(self) -> UiValue {
        let route = self.route;
        object([
            ("id", self.sequence.into()),
            ("event", enum_name(route.event)),
            ("surface", node_value(Some(route.surface))),
            ("seat", route.seat.0.into()),
            ("hit_target", node_value(route.hit_target)),
            (
                "hit_path",
                list(route.hit_path.iter().map(|&id| node_value(Some(id)))),
            ),
            (
                "scroll_candidates",
                list(route.scroll_candidates.iter().map(scroll_model)),
            ),
            ("final_target", node_value(route.final_target)),
            ("gesture_owner", node_value(route.gesture_owner)),
            (
                "skipped_hits",
                list(route.skipped_hits.iter().map(|hit| {
                    object([
                        ("node", node_value(Some(hit.node))),
                        ("reason", enum_name(hit.reason)),
                    ])
                })),
            ),
            ("outcome", enum_name(route.outcome)),
            ("blocked_by", node_value(route.blocked_by)),
            ("reason", enum_name(route.reason)),
            ("explanation", self.explanation.into()),
            ("blocker_exiting", self.blocker_exiting.into()),
            (
                "blocker_pointer_filter",
                self.blocker_pointer_filter.map_or(UiValue::Null, enum_name),
            ),
            (
                "blocker_clip_axes",
                self.blocker_clip_axes.map_or(UiValue::Null, axes_model),
            ),
            (
                "blocker_layer",
                self.blocker_layer.map_or(UiValue::Null, enum_name),
            ),
        ])
    }
}

fn exiting_in_route(tree: &UiTree, surface: NodeId, node: NodeId) -> bool {
    let mut next = Some(node);
    let mut exiting = false;
    while let Some(node) = next {
        exiting |= tree.pseudo_state(node).contains(PseudoState::EXITING);
        if node == surface {
            return exiting;
        }
        next = tree
            .portal_host(node)
            .map(|host| host.panel())
            .or_else(|| tree.layer_surface(node))
            .or_else(|| tree.parent(node));
    }
    false
}

fn explain_route(route: &RoutingTraceEntry) -> &'static str {
    use RoutingReason as R;
    match route.reason {
        R::Routed => "Input reached its target.",
        R::NoTarget => "No eligible target was found.",
        R::NoHandler | R::Chained if only_zero_scroll_ranges(&route.scroll_candidates) => {
            "The scroll candidates had no overflow on the requested axes."
        }
        R::NoHandler => "No handler or scroll container consumed the input.",
        R::NoScrollDelta => "The input supplied no usable scroll delta.",
        R::Scrolled => "A scroll container consumed the delta.",
        R::Contained => "Overscroll containment stopped the remaining delta from chaining.",
        R::LockedScrollBoundary => "The locked gesture target reached its scroll boundary.",
        R::Chained => "The scroll candidate passed the delta along the route.",
        R::WheelHandler => "A wheel handler consumed the input.",
        R::OverlayBoundary
            if matches!(
                route.event,
                RoutingEvent::Wheel | RoutingEvent::TrackpadScroll(_)
            ) =>
        {
            "The overlay boundary stopped wheel input from reaching the underlying surface."
        }
        R::OverlayBoundary => "The overlay boundary shielded the underlying surface.",
        R::CtrlWheel => "Ctrl+Wheel bypasses default scrolling and is offered to wheel handlers.",
        R::SwallowingUntilEnded => {
            "The scroll owner retired. The gesture is swallowed until it ends."
        }
        R::PointerFilter => "A pointer filter rejected a hit or stopped input propagation.",
        R::Clip => "The hit point was outside the node's clip.",
        R::Capture => "A capture handler intercepted the input.",
        R::ModalTrap => "The active modal or focus scope trapped input inside its boundary.",
        R::ImePreedit => "The focused editor consumed the key during IME composition.",
        R::Ineligible => "The target was ineligible for this input.",
        R::WindowInactive => "The surface has no window focus.",
    }
}

fn only_zero_scroll_ranges(candidates: &[ScrollCandidate]) -> bool {
    let mut axes = candidates.iter().flat_map(|candidate| {
        candidate
            .axes
            .into_iter()
            .zip(candidate.scroll_limit)
            .filter_map(|(decision, limit)| Some((decision?, limit)))
    });
    let has_no_overflow = |(decision, limit)| decision == ScrollDecision::Chained && limit == 0.0;
    axes.next().is_some_and(has_no_overflow) && axes.all(has_no_overflow)
}

fn scroll_model(candidate: &ScrollCandidate) -> UiValue {
    object([
        ("hit", node_value(Some(candidate.hit))),
        ("scroll_target", node_value(Some(candidate.scroll_target))),
        ("scroll_limit", numbers(candidate.scroll_limit)),
        (
            "overscroll_behavior",
            enum_name(candidate.overscroll_behavior),
        ),
        (
            "axes",
            list(
                candidate
                    .axes
                    .into_iter()
                    .map(|decision| decision.map_or(UiValue::Null, enum_name)),
            ),
        ),
    ])
}

#[derive(Default)]
pub(crate) struct InputTrace {
    entries: VecDeque<(u64, RoutingTraceEntry)>,
    sequence: u64,
}

impl InputTrace {
    pub fn collect(&mut self, subscription: &RoutingTraceSubscription, capacity: NonZeroUsize) {
        for entry in subscription.drain() {
            if self.entries.len() == capacity.get() {
                self.entries.pop_front();
            }
            self.sequence = self.sequence.wrapping_add(1);
            self.entries.push_back((self.sequence, entry));
        }
    }

    pub fn diagnostics<'a>(
        &'a self,
        tree: &'a UiTree,
    ) -> impl DoubleEndedIterator<Item = InputDiagnostic<'a>> {
        self.entries
            .iter()
            .map(|(sequence, entry)| InputDiagnostic::new(*sequence, entry, tree))
    }
}

/// Geometry and style for one retained node, read after layout. Axes are horizontal and vertical.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutBlame {
    pub node: NodeId,
    pub bounds: Rect,
    /// The nearest ancestor with a layout box. `Display::Contents` wrappers are skipped.
    pub parent: Option<NodeId>,
    pub parent_bounds: Option<Rect>,
    /// Available content box before scrolling and visual transforms.
    pub content_bounds: Option<Rect>,
    pub parent_content_bounds: Option<Rect>,
    /// Settled `self.width`, `self.height`, `self.content-width` and `self.content-height`.
    pub layout_metrics: [f32; 4],
    /// Placement constraint for `self.available-width` and `self.available-height`, when present.
    pub available_size: Option<[f32; 2]>,
    pub overflow: [Overflow; 2],
    pub clip_axes: [bool; 2],
    pub display: Display,
    pub flex_shrink: f32,
    /// Signed far-edge offsets measured from the layout origin.
    pub scroll_limit: [f32; 2],
    pub issues: Vec<LayoutIssue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutIssue {
    DisplayContents,
    DisplayNone { by: NodeId },
    ZeroSize { axes: [bool; 2] },
    FlexShrink { parent: NodeId, axis: usize },
    ParentOverflow { parent: NodeId, axes: [bool; 2] },
    ContentOverflow { axes: [bool; 2] },
    Clipped { by: NodeId, axes: [bool; 2] },
    ClipPath { by: NodeId },
}

impl LayoutIssue {
    pub fn explanation(self) -> &'static str {
        match self {
            Self::DisplayContents => {
                "Display::Contents flattens the children into the parent layout and generates no box."
            }
            Self::DisplayNone { .. } => "Display::None suppresses layout for this branch.",
            Self::ZeroSize { .. } => "The computed box has zero extent on the indicated axes.",
            Self::FlexShrink { .. } => {
                "The item's positive requested size collapsed on the parent's main axis with flex-shrink enabled."
            }
            Self::ParentOverflow { .. } => {
                "The computed box extends outside the parent's content box."
            }
            Self::ContentOverflow { .. } => {
                "Content extends beyond this container's available area."
            }
            Self::Clipped { .. } => "The box extends past the indicated ancestor's overflow clip.",
            Self::ClipPath { .. } => "The box extends outside the indicated node's clip path.",
        }
    }

    fn model(self) -> UiValue {
        let (kind, by, axes) = match self {
            Self::DisplayContents => ("DisplayContents", None, [false; 2]),
            Self::DisplayNone { by } => ("DisplayNone", Some(by), [false; 2]),
            Self::ZeroSize { axes } => ("ZeroSize", None, axes),
            Self::FlexShrink { parent, axis } => {
                ("FlexShrink", Some(parent), [axis == 0, axis == 1])
            }
            Self::ParentOverflow { parent, axes } => ("ParentOverflow", Some(parent), axes),
            Self::ContentOverflow { axes } => ("ContentOverflow", None, axes),
            Self::Clipped { by, axes } => ("Clipped", Some(by), axes),
            Self::ClipPath { by } => ("ClipPath", Some(by), [false; 2]),
        };
        object([
            ("kind", kind.into()),
            ("node", node_value(by)),
            ("axes", axes_model(axes)),
            ("explanation", self.explanation().into()),
        ])
    }
}

impl LayoutBlame {
    /// Inspects the node and each containing layout ancestor, nearest first. Each entry
    /// reports its own collapse and overflow issues and the clips affecting it.
    pub fn inspect_containers(tree: &UiTree, node: NodeId) -> impl Iterator<Item = Self> + '_ {
        successors(Some(node), |&node| tree.layout_parent(node))
            .filter_map(|node| Self::inspect(tree, node))
    }

    /// Inspects the physical layout ancestry and the node's layer-local overflow clips.
    /// Clip issues compare bounds in the clipping ancestor's coordinate space.
    pub fn inspect(tree: &UiTree, node: NodeId) -> Option<Self> {
        let style = tree.style(node)?;
        let bounds = tree.bounds(node)?;
        let ancestors = successors(Some(node), |&id| tree.layout_parent(id))
            .filter_map(|id| Some((id, tree.style(id)?)));
        let parent = ancestors
            .clone()
            .skip(1)
            .find(|(_, style)| style.display != Display::Contents);
        let parent_id = parent.as_ref().map(|(id, _)| *id);
        let parent_content_bounds = parent_id.and_then(|parent| tree.content_bounds(parent));
        let content_bounds = tree.content_bounds(node);
        let layout_metrics = tree.layout_metrics(node);
        let scroll_limit = tree.scroll_limit(node);
        let mut issues = Vec::new();
        if let Some((by, _)) = ancestors
            .clone()
            .find(|(_, style)| style.display == Display::None)
        {
            issues.push(LayoutIssue::DisplayNone { by });
        } else if style.display == Display::Contents {
            issues.push(LayoutIssue::DisplayContents);
        } else {
            let zero = [bounds.width <= 0.0, bounds.height <= 0.0];
            if zero.contains(&true) {
                issues.push(LayoutIssue::ZeroSize { axes: zero });
            }
            if let Some((parent, parent_style)) = &parent {
                let axis = usize::from(matches!(
                    parent_style.flex_direction,
                    FlexDirection::Column | FlexDirection::ColumnReverse
                ));
                let requested = if style.flex_basis == Length::Auto {
                    [style.width, style.height][axis]
                } else {
                    style.flex_basis
                };
                let max = [style.max_width, style.max_height][axis];
                let reveal = [style.reveal_width, style.reveal_height][axis];
                let positive_size = match requested {
                    Length::Px(px) => px > 0.0,
                    Length::Percent(fraction) => {
                        fraction > 0.0
                            && parent_content_bounds
                                .is_some_and(|content| [content.width, content.height][axis] > 0.0)
                    }
                    _ => false,
                };
                if zero[axis]
                    && parent_style.display == Display::Flex
                    && style.position != Position::Absolute
                    && style.flex_shrink > 0.0
                    && positive_size
                    && !matches!(max, Length::Px(max) | Length::Percent(max) if max <= 0.0)
                    && reveal != Some(0.0)
                {
                    issues.push(LayoutIssue::FlexShrink {
                        parent: *parent,
                        axis,
                    });
                }
                if let Some(content) = parent_content_bounds {
                    let axes = outside_axes(bounds, content);
                    if axes.contains(&true) {
                        issues.push(LayoutIssue::ParentOverflow {
                            parent: *parent,
                            axes,
                        });
                    }
                }
            }
            let overflow = content_bounds.map_or_else(
                || scroll_limit.map(|limit| limit != 0.0),
                |content| {
                    let [_, _, width, height] = layout_metrics;
                    [
                        width > content.width || scroll_limit[0] != 0.0,
                        height > content.height || scroll_limit[1] != 0.0,
                    ]
                },
            );
            if overflow.contains(&true) {
                issues.push(LayoutIssue::ContentOverflow { axes: overflow });
            }
            if let Some(world) = tree.world_homography(node) {
                let local = Rect::new(0.0, 0.0, bounds.width, bounds.height);
                let clip_ancestors = successors(Some(node), |&id| clip_parent(tree, id))
                    .filter_map(|id| Some((id, tree.style(id)?)));
                for (by, clip_style) in clip_ancestors {
                    if clip_style.display == Display::Contents {
                        continue;
                    }
                    let clip_axes = if by == node {
                        [false; 2]
                    } else {
                        tree.clip_axes(by)
                    };
                    if !clip_axes.contains(&true) && clip_style.clip_path.is_none() {
                        continue;
                    }
                    let Some(inverse) = tree.world_homography(by).and_then(|world| world.inverse())
                    else {
                        continue;
                    };
                    let projection = inverse.compose(world);
                    if clip_axes.contains(&true)
                        && let Some(rect) = projection.bounds(local)
                        && let Some(clip) = tree
                            .scroll_viewport_rect(by)
                            .or_else(|| inverse.bounds(tree.box_model(by)?.padding))
                    {
                        let outside = outside_axes(rect, clip);
                        let axes = [outside[0] && clip_axes[0], outside[1] && clip_axes[1]];
                        if axes.contains(&true) {
                            issues.push(LayoutIssue::Clipped { by, axes });
                        }
                    }
                    if let Some(path) = clip_style.clip_path
                        && let Some(clip) = tree.local_bounds(by)
                        && let Some(polygon) =
                            path.resolve(Rect::new(0.0, 0.0, clip.width, clip.height))
                        && [
                            [0.0, 0.0],
                            [local.width, 0.0],
                            [0.0, local.height],
                            [local.width, local.height],
                        ]
                        .into_iter()
                        .filter_map(|point| projection.point(point))
                        .any(|point| !polygon.contour().contains(point))
                    {
                        issues.push(LayoutIssue::ClipPath { by });
                    }
                }
            }
        }
        Some(Self {
            node,
            bounds,
            parent: parent_id,
            parent_bounds: parent_id.and_then(|parent| tree.bounds(parent)),
            content_bounds,
            parent_content_bounds,
            layout_metrics,
            available_size: tree
                .layer_placement(node)
                .map(|placement| placement.available_size),
            overflow: [style.overflow_x, style.overflow_y],
            clip_axes: tree.clip_axes(node),
            display: style.display,
            flex_shrink: style.flex_shrink,
            scroll_limit,
            issues,
        })
    }

    pub(crate) fn model(self) -> UiValue {
        let rect = |rect: Rect| numbers([rect.x, rect.y, rect.width, rect.height]);
        object([
            ("node", node_value(Some(self.node))),
            ("bounds", rect(self.bounds)),
            ("parent", node_value(self.parent)),
            (
                "parent_bounds",
                self.parent_bounds.map_or(UiValue::Null, rect),
            ),
            (
                "content_bounds",
                self.content_bounds.map_or(UiValue::Null, rect),
            ),
            (
                "parent_content_bounds",
                self.parent_content_bounds.map_or(UiValue::Null, rect),
            ),
            ("layout_metrics", numbers(self.layout_metrics)),
            (
                "available_size",
                self.available_size.map_or(UiValue::Null, numbers),
            ),
            ("overflow", list(self.overflow.map(enum_name))),
            ("clip_axes", axes_model(self.clip_axes)),
            ("display", enum_name(self.display)),
            ("flex_shrink", number(self.flex_shrink)),
            ("scroll_limit", numbers(self.scroll_limit)),
            (
                "issues",
                list(self.issues.into_iter().map(LayoutIssue::model)),
            ),
        ])
    }
}

/// Effective scheduling demand and its producers for the inspected surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeDiagnostics {
    pub surface: NodeId,
    pub monotonic_ns: u64,
    pub demand: WakeDemand,
    pub sources: Vec<EffectiveWakeSource>,
    pub leases: Vec<WakeLeaseSnapshot>,
}

impl WakeDiagnostics {
    pub fn inspect(tree: &UiTree, surface: NodeId, monotonic_ns: u64) -> Option<Self> {
        let snapshot = tree.surface_wake_snapshot(surface, monotonic_ns)?;
        Some(Self {
            surface,
            monotonic_ns: snapshot.monotonic_ns,
            demand: snapshot.wake.demand,
            sources: snapshot.sources,
            leases: snapshot.leases,
        })
    }

    pub(crate) fn model(&self) -> UiValue {
        let (kind, deadline) = wake_demand_fields(self.demand);
        object([
            ("surface", node_value(Some(self.surface))),
            ("monotonic_ns", (self.monotonic_ns as f64).into()),
            ("demand", kind.into()),
            ("deadline_ns", deadline),
            (
                "sources",
                list(
                    self.sources.iter().map(|source| {
                        wake_source_model(source.owner, source.reason, source.demand)
                    }),
                ),
            ),
            (
                "leases",
                list(self.leases.iter().map(|snapshot| {
                    let lease = snapshot.lease;
                    wake_source_model(lease.owner, lease.reason, lease.demand)
                })),
            ),
        ])
    }
}

fn wake_source_model(owner: Option<OccupantId>, reason: WakeReason, demand: WakeDemand) -> UiValue {
    let (kind, deadline) = wake_demand_fields(demand);
    object([
        ("owner", node_value(owner.map(|owner| owner.node))),
        ("reason", wake_reason_name(reason).into()),
        ("demand", kind.into()),
        ("deadline_ns", deadline),
    ])
}

fn wake_demand_fields(demand: WakeDemand) -> (&'static str, UiValue) {
    match demand {
        WakeDemand::Parked => ("Parked", UiValue::Null),
        WakeDemand::ContinuousFrame => ("ContinuousFrame", UiValue::Null),
        WakeDemand::OneShotDeadline { deadline_ns } => {
            ("OneShotDeadline", (deadline_ns as f64).into())
        }
    }
}

fn wake_reason_name(reason: WakeReason) -> &'static str {
    match reason {
        WakeReason::Animation => "Animation",
        WakeReason::Transition => "Transition",
        WakeReason::Entrance => "Entrance",
        WakeReason::Exit => "Exit",
        WakeReason::Flip => "Flip",
        WakeReason::Scroll => "Scroll",
        WakeReason::Toast => "Toast",
        WakeReason::Tooltip => "Tooltip",
        WakeReason::Caret => "Caret",
        WakeReason::ShortcutChord => "ShortcutChord",
        WakeReason::PointerWork => "PointerWork",
        WakeReason::TextEffect => "TextEffect",
        WakeReason::TextSelectionScroll => "TextSelectionScroll",
        WakeReason::ExternalFrameRequest => "ExternalFrameRequest",
        WakeReason::TransferRevocation => "TransferRevocation",
        WakeReason::Controller => "Controller",
        WakeReason::Custom(name) => name,
        _ => "Unknown",
    }
}

fn clip_parent(tree: &UiTree, node: NodeId) -> Option<NodeId> {
    (!tree.layers().is_layer_root(node))
        .then(|| tree.parent(node))
        .flatten()
}

fn outside_axes(bounds: Rect, container: Rect) -> [bool; 2] {
    const EPSILON: f32 = 0.001;
    [
        bounds.x < container.x - EPSILON
            || bounds.x + bounds.width > container.x + container.width + EPSILON,
        bounds.y < container.y - EPSILON
            || bounds.y + bounds.height > container.y + container.height + EPSILON,
    ]
}

fn axes_model(axes: [bool; 2]) -> UiValue {
    list(axes.map(UiValue::from))
}

fn numbers<const N: usize>(values: [f32; N]) -> UiValue {
    list(values.map(number))
}

fn number(value: f32) -> UiValue {
    if value.is_finite() {
        f64::from(value).into()
    } else {
        UiValue::Null
    }
}
