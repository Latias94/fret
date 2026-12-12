use std::collections::BTreeMap;

use fret_core::{
    NodeId, NodeKind, NodeStyle, PointerFilter, UiTree,
    layout::{Display, DisplayMode, Length, Overflow},
    runtime::AxisSizing,
    semantics::{SemanticsFlags, SemanticsRole},
    text::{TextContent, TextLayoutCache, TextOverflow},
};
use fret_data::{DataStore, UiBlueprint, patch::MountedBlueprint};
use fret_render::Rect;

use super::{
    CoverageLimit, Measurements, OracleFinding, OracleStatus, OracleVerdict, valid_bounds,
};
use crate::RelatedSpan;

const TOLERANCE: f32 = 0.01;

/// Existing callers differ in whether an empty layout-only box needs an extent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutPolicy {
    Preview,
    AllBoxes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutIssueKind {
    InvalidRect,
    ZeroWidth,
    ZeroHeight,
    ChildOverflow { container: NodeId },
    TextTruncation,
    ConcentricRadius { container: NodeId },
}

#[derive(Debug)]
pub struct LayoutIssue {
    pub node: NodeId,
    pub kind: LayoutIssueKind,
    pub finding: OracleFinding,
}

#[derive(Debug, Clone, Copy)]
pub enum LayoutPosition {
    Root,
    Layer(usize),
    Child { parent: NodeId, index: usize },
}

#[derive(Debug)]
pub struct LayoutNode {
    pub node: NodeId,
    pub position: LayoutPosition,
    pub bounds: Option<Rect>,
}

#[derive(Debug, Default)]
pub struct LayoutInspection {
    pub nodes: Vec<LayoutNode>,
    pub issues: Vec<LayoutIssue>,
    pub text_scale: Option<OracleFinding>,
}

/// Retained source metadata is optional for surfaces created directly in Rust.
#[derive(Debug, Clone, Copy)]
pub struct LayoutSource<'a> {
    pub store: &'a DataStore,
    pub mount: &'a MountedBlueprint,
    /// Used to resolve the source URI of imported spans.
    pub blueprint: Option<&'a UiBlueprint>,
    pub uri: &'a str,
}

impl LayoutSource<'_> {
    pub(super) fn related(
        self,
        node: NodeId,
        property: Option<&str>,
        message: &str,
        file_uris: &BTreeMap<u32, &str>,
    ) -> Option<RelatedSpan> {
        let span = property
            .and_then(|prop| self.mount.property_source(node, prop))
            .or_else(|| self.mount.source_span(node))?;
        let snapshot = self
            .blueprint
            .and_then(|blueprint| blueprint.source_snapshot(span.file_id));
        let uri = file_uris
            .get(&span.file_id)
            .copied()
            .or_else(|| snapshot?.uri().map(|uri| uri.as_str()))
            .or_else(|| (span.file_id == 0).then_some(self.uri))?;
        Some(RelatedSpan::at(snapshot, span, uri, message))
    }
}

#[derive(Debug)]
pub struct LayoutInput<'a> {
    pub tree: &'a UiTree,
    pub root: NodeId,
    pub source: Option<LayoutSource<'a>>,
    pub text: &'a mut TextLayoutCache,
    /// Root text scale relative to the fixture's unscaled root font.
    pub text_scale: f32,
    pub policy: LayoutPolicy,
}

#[derive(Clone, Copy)]
struct Visit {
    node: NodeId,
    position: LayoutPosition,
    clip_depth: usize,
    intentional_zero: [bool; 2],
    alert: bool,
    inspect: bool,
}

#[derive(Clone, Copy)]
struct Clip {
    node: NodeId,
    bounds: Rect,
    axes: [bool; 2],
    intentional: [bool; 2],
    surface: bool,
}

pub fn inspect_layout(input: LayoutInput<'_>) -> LayoutInspection {
    inspect_layout_with_file_uris(input, None, &BTreeMap::new())
}

/// Includes the actual surface edge in overflow checks, independent of the root box size.
pub fn inspect_layout_in_viewport(input: LayoutInput<'_>, viewport: Rect) -> LayoutInspection {
    inspect_layout_with_file_uris(input, Some(viewport), &BTreeMap::new())
}

/// Uses physical URIs for package-compiled source snapshots.
pub fn inspect_layout_with_file_uris(
    input: LayoutInput<'_>,
    viewport: Option<Rect>,
    file_uris: &BTreeMap<u32, &str>,
) -> LayoutInspection {
    let LayoutInput {
        tree,
        root,
        source,
        text,
        text_scale,
        policy,
    } = input;
    let surface_clip = viewport
        .or_else(|| (text_scale == 2.0).then(|| tree.bounds(root)).flatten())
        .filter(|rect| valid_bounds(*rect))
        .map(|bounds| Clip {
            node: root,
            bounds,
            axes: [true; 2],
            intentional: [false; 2],
            surface: viewport.is_some(),
        });
    let visit = |node, position| Visit {
        node,
        position,
        clip_depth: usize::from(surface_clip.is_some()),
        intentional_zero: [false; 2],
        alert: false,
        inspect: true,
    };
    let mut pending: Vec<_> = tree
        .surface_layers(root)
        .enumerate()
        .map(|(index, layer)| visit(layer.root, LayoutPosition::Layer(index)))
        .collect();
    pending.reverse();
    pending.push(visit(root, LayoutPosition::Root));
    let mut clips: Vec<_> = surface_clip.into_iter().collect();
    let mut result = LayoutInspection::default();
    let (mut scalable, mut fixed) = (0, 0);
    while let Some(Visit {
        node,
        position,
        clip_depth,
        intentional_zero,
        alert,
        inspect,
    }) = pending.pop()
    {
        clips.truncate(clip_depth);
        let flags = tree.semantic_flags(node);
        if !tree.eligibility(node).is_painted()
            || policy == LayoutPolicy::Preview
                && flags.intersects(SemanticsFlags::AGENT_HIDDEN | SemanticsFlags::DEBUG_OVERLAY)
        {
            continue;
        }
        let Some(style) = tree.style(node) else {
            continue;
        };
        let role = tree.authored_semantics(node).map(|semantic| semantic.role);
        let alert = alert || role == Some(SemanticsRole::Alert);
        let reveals = [style.reveal_width, style.reveal_height];
        let inspect = inspect && style.opacity > 0.0 && !reveals.contains(&Some(0.0));
        if !inspect && policy == LayoutPolicy::AllBoxes {
            continue;
        }
        let bounds = tree.visual_bounds(node).or_else(|| tree.bounds(node));
        result.nodes.push(LayoutNode {
            node,
            position,
            bounds,
        });
        let axes = tree.clip_axes(node);
        let scroll = tree.scroll_axes(node);
        let intentional = std::array::from_fn(|axis| scroll[axis] || reveals[axis].is_some());
        let mut zero_axes = intentional_zero;
        // Contents still participates in traversal. Missing geometry on an ordinary
        // box remains an InvalidRect finding.
        let boxless_contents = (style.display == Display::Contents
            || style.display_mode == DisplayMode::Contents)
            && tree.layout_box_model(node).is_none();
        if inspect && !boxless_contents {
            let mut issue = |kind, measurements, overflow_px| {
                let mut issue = layout_issue(tree, source, node, kind, measurements, file_uris);
                issue.finding.overflow_px = overflow_px;
                result.issues.push(issue);
            };
            if let Some(rect) = bounds.filter(|rect| valid_bounds(*rect)) {
                let local = tree.local_bounds(node).unwrap_or(rect);
                let collapsed = [local.width <= 0.0, local.height <= 0.0];
                let dimensions = [(style.w, style.width), (style.h, style.height)];
                let tag = source.and_then(|source| source.mount.tag(node));
                let kind = tree.kind(node);
                let content = tree.text_content(node);
                let secret = flags.contains(SemanticsFlags::SECRET);
                let empty_label = content.is_some_and(|text| {
                    secret || matches!(text, TextContent::Plain(value) if value.trim().is_empty())
                }) && tree.text_edit(node).is_none();
                // A decorative host projection can have no extent, such as
                // the guide slot on a depth-zero outliner row.
                let passive_host_slot_wrapper = style.pointer_filter == PointerFilter::IgnoreTree
                    && style.background.a == 0.0
                    && tree.children(node).iter().all(|&child| {
                        source.is_some_and(|source| source.mount.tag(child) == Some("host_slot"))
                    });
                let expects_size = policy == LayoutPolicy::AllBoxes
                    || !empty_label
                        && (!matches!(kind, Some(NodeKind::Box))
                            || tag.is_some_and(|tag| {
                                tag != "host_slot"
                                    && !tree.children(node).is_empty()
                                    && !passive_host_slot_wrapper
                            }));
                for (axis, kind) in [LayoutIssueKind::ZeroWidth, LayoutIssueKind::ZeroHeight]
                    .into_iter()
                    .enumerate()
                {
                    zero_axes[axis] = collapsed[axis]
                        && (intentional_zero[axis] || explicit_zero(dimensions[axis]));
                    if expects_size && collapsed[axis] && !zero_axes[axis] {
                        issue(kind, Measurements::Geometry { bounds, clip: None }, None);
                    }
                }
                if !collapsed.contains(&true) {
                    if let Some((clip, overflow_px)) = clipping_ancestor(rect, &clips)
                        .filter(|(clip, _)| clip.surface || clip.node != node)
                    {
                        issue(
                            LayoutIssueKind::ChildOverflow {
                                container: clip.node,
                            },
                            Measurements::Geometry {
                                bounds,
                                clip: Some(clip.bounds),
                            },
                            Some(overflow_px),
                        );
                    }
                    if let LayoutPosition::Child { parent, .. } = position
                        && let Some(measurements) =
                            concentric_radius(tree, parent, &style, tree.bounds(node))
                    {
                        issue(
                            LayoutIssueKind::ConcentricRadius { container: parent },
                            measurements,
                            None,
                        );
                    }
                    if !secret
                        && !reveals.into_iter().flatten().any(|ratio| ratio < 1.0)
                        && let Some(content) = content
                        && !match content {
                            TextContent::Plain(value) => value,
                            TextContent::Rich(value) => &value.text,
                        }
                        .trim()
                        .is_empty()
                    {
                        let rem = matches!(tree.effective_font_size(node), Some(Length::Rem(size)) if size > 0.0);
                        if rem {
                            scalable += 1;
                        } else {
                            fixed += 1;
                        }
                        let requires_full_text = alert || text_scale == 2.0 && rem;
                        if let Some(measurements) =
                            text_loss(tree, text, node, &style, requires_full_text)
                        {
                            issue(LayoutIssueKind::TextTruncation, measurements, None);
                        }
                    }
                }
            } else {
                issue(
                    LayoutIssueKind::InvalidRect,
                    Measurements::Geometry {
                        bounds: None,
                        clip: None,
                    },
                    None,
                );
            }
        }
        let inspect = inspect && !(0..2).any(|axis| axes[axis] && zero_axes[axis]);
        if axes.contains(&true)
            && let Some(boxes) = tree.box_model(node)
        {
            clips.push(Clip {
                node,
                bounds: boxes.padding,
                axes,
                intentional,
                surface: false,
            });
        }
        let first = pending.len();
        pending.extend(
            tree.children(node)
                .iter()
                .copied()
                .filter(|&child| !tree.layers().is_layer_root(child))
                .enumerate()
                .map(|(index, child)| Visit {
                    node: child,
                    position: LayoutPosition::Child {
                        parent: node,
                        index,
                    },
                    clip_depth: clips.len(),
                    intentional_zero: zero_axes,
                    alert,
                    inspect,
                }),
        );
        pending[first..].reverse();
    }
    if text_scale > 1.0 && fixed > 0 && scalable == 0 {
        result.text_scale = Some(
            OracleFinding::new(
                "non-scalable-px-font-token",
                OracleVerdict::NeedsReview,
                OracleStatus::Measured,
                "All sampled text uses fixed font sizes at the requested root text scale",
                Measurements::TextScale {
                    factor: text_scale,
                    scalable,
                    fixed,
                },
            )
            .limited(CoverageLimit::NonScalablePxFonts),
        );
    }
    result
}

fn layout_issue(
    tree: &UiTree,
    source: Option<LayoutSource<'_>>,
    node: NodeId,
    kind: LayoutIssueKind,
    measurements: Measurements,
    file_uris: &BTreeMap<u32, &str>,
) -> LayoutIssue {
    use LayoutIssueKind::*;
    let (rule, message, property, container, status) = match kind {
        InvalidRect => (
            "invalid_rect",
            "the node has missing or invalid geometry",
            None,
            None,
            OracleStatus::Enforced,
        ),
        ZeroWidth => (
            "zero_width",
            "the node has no layout extent on this axis",
            Some("width"),
            None,
            OracleStatus::Enforced,
        ),
        ZeroHeight => (
            "zero_height",
            "the node has no layout extent on this axis",
            Some("height"),
            None,
            OracleStatus::Enforced,
        ),
        ChildOverflow { container } => (
            "clipped_child",
            "node exceeds the clipping box",
            None,
            Some(container),
            OracleStatus::Enforced,
        ),
        TextTruncation => (
            "truncated_text",
            "shaped text exceeds the content box or line limit",
            Some("text-overflow"),
            None,
            OracleStatus::Enforced,
        ),
        ConcentricRadius { container } => (
            "FRT-RT-006",
            "child corner does not fit the rounded parent contour",
            Some("radius"),
            Some(container),
            OracleStatus::Measured,
        ),
    };
    let exiting = matches!(kind, ChildOverflow { container }
        if tree.is_exiting_subtree(node) || tree.is_exiting_subtree(container));
    let mut finding = OracleFinding::new(
        rule,
        if exiting {
            OracleVerdict::NeedsReview
        } else {
            OracleVerdict::Fail
        },
        status,
        if exiting {
            "Clipping on an unsettled exiting branch is not a settled layout result"
        } else {
            message
        },
        measurements,
    )
    .at(tree, node);
    if exiting {
        finding.coverage_limit = Some(CoverageLimit::UnsettledMotion);
    }
    if let Some(source) = source {
        finding
            .related_spans
            .extend(source.related(node, property, "Inspected node", file_uris));
        if let Some(container) = container {
            finding.related_spans.extend(source.related(
                container,
                Some("clip-children"),
                "Clipping container",
                file_uris,
            ));
        }
    }
    LayoutIssue {
        node,
        kind,
        finding,
    }
}

fn explicit_zero((size, length): (Option<AxisSizing>, Length)) -> bool {
    let length = match size {
        Some(AxisSizing::Length(value) | AxisSizing::Fixed(value)) => value,
        Some(AxisSizing::Percent(value)) => Length::Percent(value),
        Some(_) => return false,
        None => length,
    };
    matches!(
        length,
        Length::Px(0.0)
            | Length::Percent(0.0)
            | Length::Rem(0.0)
            | Length::Vw(0.0)
            | Length::Vh(0.0)
            | Length::Vmin(0.0)
            | Length::Vmax(0.0)
    )
}

fn edges(rect: Rect) -> [[f32; 2]; 2] {
    [
        [rect.x, rect.x + rect.width],
        [rect.y, rect.y + rect.height],
    ]
}

fn clipping_ancestor(rect: Rect, clips: &[Clip]) -> Option<(Clip, [f32; 4])> {
    let mut visible = edges(rect);
    for &clip in clips.iter().rev() {
        let bounds = edges(clip.bounds);
        for axis in 0..2 {
            if clip.axes[axis] && clip.intentional[axis] {
                visible[axis][0] = visible[axis][0].max(bounds[axis][0]);
                visible[axis][1] = visible[axis][1].min(bounds[axis][1]);
                if visible[axis][0] >= visible[axis][1] {
                    return None;
                }
            }
        }
        let overflow = std::array::from_fn(|edge| {
            let axis = edge % 2;
            if !clip.axes[axis] || clip.intentional[axis] {
                0.0
            } else if edge < 2 {
                (bounds[axis][0] - visible[axis][0]).max(0.0)
            } else {
                (visible[axis][1] - bounds[axis][1]).max(0.0)
            }
        });
        if overflow.into_iter().any(|excess| excess > TOLERANCE) {
            return Some((clip, overflow));
        }
    }
    None
}

fn concentric_radius(
    tree: &UiTree,
    parent: NodeId,
    child: &NodeStyle,
    child_bounds: Option<Rect>,
) -> Option<Measurements> {
    // A transparent label or layout wrapper has no painted corner to compare.
    if child.background.a <= 0.0
        && child.border_color.a <= 0.0
        && child
            .decoration
            .as_ref()
            .is_none_or(|d| d.gradient.is_none())
    {
        return None;
    }
    let parent_style = tree.style(parent)?;
    if tree.clip_axes(parent) != [true; 2] {
        return None;
    }
    let bounds = tree.bounds(parent)?;
    let child_bounds = child_bounds?;
    let limits = |style: &NodeStyle, bounds: Rect| {
        let c = style.corners;
        let limit = bounds.width.min(bounds.height) * 0.5;
        [c.top_left, c.top_right, c.bottom_right, c.bottom_left]
            .map(|corner| corner.clamp(0.0, limit))
    };
    let parents = limits(&parent_style, bounds);
    let children = limits(child, child_bounds);
    // Local bounds are in the layout surface coordinate space, before visual transforms.
    let inset = [
        child_bounds.x - bounds.x,
        (bounds.x + bounds.width) - (child_bounds.x + child_bounds.width),
        child_bounds.y - bounds.y,
        (bounds.y + bounds.height) - (child_bounds.y + child_bounds.height),
    ];
    for (corner, (horizontal, vertical)) in [(0, 2), (1, 2), (1, 3), (0, 3)].into_iter().enumerate()
    {
        let outer = parents[corner];
        let inner = children[corner];
        let offsets = [inset[horizontal], inset[vertical]].map(|value| value.max(0.0));
        if offsets[0].max(offsets[1]) >= outer {
            continue;
        }
        let inset = offsets[0].min(offsets[1]);
        let flush_square = inner == 0.0 && inset <= TOLERANCE;
        let max_radius = (outer - inset).max(0.0);
        if outer > 0.0 && (inner > max_radius + TOLERANCE || flush_square) {
            return Some(Measurements::ConcentricRadius {
                outer,
                inner,
                inset,
                corner,
            });
        }
    }
    None
}

fn text_loss(
    tree: &UiTree,
    text: &mut TextLayoutCache,
    node: NodeId,
    style: &NodeStyle,
    requires_full_text: bool,
) -> Option<Measurements> {
    let edit = tree.text_edit(node);
    if edit.is_some_and(|edit| edit.config().is_some() || edit.is_editing()) {
        return None;
    }
    let bounds = tree.content_bounds(node)?;
    let available = [bounds.width, bounds.height];
    let metrics = text.full_text_metrics(tree, node)?;
    if !requires_full_text && metrics.overflow != TextOverflow::Clip {
        return None;
    }
    let lines = metrics
        .max_lines
        .filter(|_| edit.is_none())
        .map(|limit| [metrics.lines, limit]);
    let overflows = [style.overflow_x, style.overflow_y];
    (lines.is_some_and(|[actual, limit]| actual > limit)
        || (0..2).any(|axis| {
            (requires_full_text || overflows[axis] == Overflow::Visible)
                && metrics.size[axis] > available[axis] + TOLERANCE
        }))
    .then_some(Measurements::Text {
        available,
        measured: metrics.size,
        lines,
    })
}
