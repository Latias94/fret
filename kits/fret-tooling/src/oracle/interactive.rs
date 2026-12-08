//! Pure hostless interactive runtime oracles (`FRT-RT-009` through `FRT-RT-012`).
//!
//! All checks inspect settled `UiTree`, `BaseRuntime`, `PaintCache`, `DrawList`, and
//! caller-captured observations with zero wall-clock, filesystem, or GPU dependencies.

use std::collections::VecDeque;

use fret_base::{BaseRuntime, ControlKind, PartId};
use fret_core::{NodeId, PseudoState, UiTree, paint::PaintCache, semantics::SemanticsFlags};
use fret_render::{ClipShape, Color, DrawCmd, DrawList, Rect};

use super::{
    CoverageLimit, Measurements, OracleFinding, OracleStatus, OracleVerdict,
    visual::{background, contrast_ratio, over},
    wake::WakeObservation,
};

const EPS: f32 = 1.0;

#[derive(Debug, Clone, PartialEq)]
struct FocusPaintBand {
    color: Color,
    visible: Rect,
    inset: bool,
}

/// `FRT-RT-009` (`drawlist-focus-indicator`): compares resting and focused `DrawList`s
/// after clip-stack intersection and transform projection.
///
/// Unlike heuristic style checks, an absence of attributable visible focus paint after
/// clipping and compositing is always an `Enforced` failure.
pub fn inspect_drawlist_focus(
    tree: &UiTree,
    root: NodeId,
    surface: Rect,
    resting: &DrawList,
    focused: &DrawList,
    paint: &PaintCache,
    backdrop: Color,
) -> Option<OracleFinding> {
    let target = tree.focused()?;
    if tree.interaction_root(target) != root
        || !tree.focus_visible()
        || tree
            .semantic_flags(target)
            .intersects(SemanticsFlags::AGENT_HIDDEN | SemanticsFlags::DEBUG_OVERLAY)
    {
        return None;
    }

    let owners: Vec<(NodeId, Rect)> = focus_owners(tree, target, root)
        .filter_map(|node| {
            let bounds = tree.visual_bounds(node)?;
            (bounds.width > 0.0 && bounds.height > 0.0).then_some((node, bounds))
        })
        .collect();
    if owners.is_empty() {
        return Some(
            OracleFinding::new(
                "drawlist-focus-indicator",
                OracleVerdict::Fail,
                OracleStatus::Enforced,
                "Focused node has no positive layout bounds to attribute focus paint",
                Measurements::Focus {
                    indicator_node_id: None,
                    visible_bounds: None,
                    contrast: None,
                },
            )
            .at(tree, target),
        );
    }

    let resting_bands = extract_paint_bands(resting, surface);
    let focused_bands = extract_paint_bands(focused, surface);

    let mut best: Option<(NodeId, Rect, Option<f32>)> = None;
    for band in &focused_bands {
        if resting_bands.iter().any(|rest| same_band(rest, band)) {
            continue;
        }
        let Some(&(owner, _)) = owners.iter().find(|&&(owner, owner_bounds)| {
            let expanded = inflate_rect(owner_bounds, 16.0);
            band.visible.intersection(expanded).is_some()
                && paint_owner_matches(tree, paint, root, owner, band.visible)
        }) else {
            continue;
        };
        let contrast = background(tree, owner, band.inset, backdrop)
            .map(|bg| contrast_ratio(over(band.color, bg), bg));
        if best
            .as_ref()
            .is_none_or(|(_, _, current)| contrast > *current)
        {
            best = Some((owner, band.visible, contrast));
        }
    }

    let (verdict, status, message, measurements, coverage_limit) = match best {
        Some((owner, visible, Some(ratio))) if ratio >= 3.0 => (
            OracleVerdict::Pass,
            OracleStatus::Enforced,
            "Focused DrawList emits a visible, unclipped focus indicator meeting 3:1 contrast",
            Measurements::Focus {
                indicator_node_id: Some(owner),
                visible_bounds: Some(visible),
                contrast: Some(ratio),
            },
            None,
        ),
        Some((owner, visible, Some(ratio))) => (
            OracleVerdict::Fail,
            OracleStatus::Enforced,
            "Focused DrawList indicator contrast is below 3:1 after compositing",
            Measurements::Focus {
                indicator_node_id: Some(owner),
                visible_bounds: Some(visible),
                contrast: Some(ratio),
            },
            None,
        ),
        Some((owner, visible, None)) => (
            OracleVerdict::NeedsReview,
            OracleStatus::Measured,
            "Focused DrawList emits visible focus paint, but backdrop contrast could not be resolved",
            Measurements::Focus {
                indicator_node_id: Some(owner),
                visible_bounds: Some(visible),
                contrast: None,
            },
            Some(CoverageLimit::UnknownPaintBackdrop),
        ),
        None => (
            OracleVerdict::Fail,
            OracleStatus::Enforced,
            "Focused DrawList produced no attributable visible focus stroke after clipping",
            Measurements::Focus {
                indicator_node_id: None,
                visible_bounds: None,
                contrast: None,
            },
            None,
        ),
    };

    let mut finding = OracleFinding::new(
        "drawlist-focus-indicator",
        verdict,
        status,
        message,
        measurements,
    )
    .at(tree, target);
    finding.coverage_limit = coverage_limit;
    Some(finding)
}

/// Captured multi-channel scrub before/after values for `FRT-RT-010`.
#[derive(Debug, Clone, PartialEq)]
pub struct MixedChannelScrubObservation {
    pub initial_values: Vec<f64>,
    pub edited_values: Vec<f64>,
    /// Expected additive delta applied equally to every channel (`EditMode::RelativeDelta`).
    pub expected_delta: Option<f64>,
    /// Expected multiplicative ratio applied equally to every channel (`EditMode::ScaleRatio`).
    pub expected_scale: Option<f64>,
    /// Comparison tolerance per channel (defaults to `1e-4` if non-positive or non-finite).
    pub tolerance: f64,
}

/// `FRT-RT-010` (`mixed-channel-scrub`): verifies multi-selection scrubbing preserves each
/// channel's relative offset instead of overwriting all channels with one absolute value.
pub fn inspect_mixed_channel_scrub(
    observation: &MixedChannelScrubObservation,
    tree: Option<&UiTree>,
    node: Option<NodeId>,
) -> OracleFinding {
    let tol = if observation.tolerance.is_finite() && observation.tolerance > 0.0 {
        observation.tolerance
    } else {
        1e-4
    };
    let mut guards = Vec::new();
    if observation.initial_values.len() < 2
        || observation.initial_values.len() != observation.edited_values.len()
    {
        guards.push("channel_count_mismatch".into());
    } else if !observation
        .initial_values
        .iter()
        .chain(&observation.edited_values)
        .all(|v| v.is_finite())
    {
        guards.push("non_finite_channel_value".into());
    } else {
        let initial_span = observation
            .initial_values
            .iter()
            .copied()
            .fold(f64::INFINITY, f64::min)
            ..=observation
                .initial_values
                .iter()
                .copied()
                .fold(f64::NEG_INFINITY, f64::max);
        if (initial_span.end() - initial_span.start()).abs() <= tol {
            guards.push("identical_initial_channels".into());
        } else if let Some(scale) = observation.expected_scale {
            if !scale.is_finite() {
                guards.push("non_finite_scale".into());
            } else {
                for (&init, &edit) in observation
                    .initial_values
                    .iter()
                    .zip(&observation.edited_values)
                {
                    if (edit - init * scale).abs() > tol {
                        guards.push("scale_ratio_drift".into());
                        break;
                    }
                }
            }
        } else {
            let deltas: Vec<f64> = observation
                .initial_values
                .iter()
                .zip(&observation.edited_values)
                .map(|(init, edit)| edit - init)
                .collect();
            let reference = observation.expected_delta.unwrap_or(deltas[0]);
            let all_edited_equal = observation
                .edited_values
                .windows(2)
                .all(|pair| (pair[0] - pair[1]).abs() <= tol);
            if all_edited_equal {
                guards.push("absolute_value_collapse".into());
            }
            if deltas.iter().any(|&d| (d - reference).abs() > tol) {
                guards.push("relative_delta_mismatch".into());
            }
            if observation.expected_delta.is_none_or(|d| d.abs() > tol)
                && deltas.iter().all(|&d| d.abs() <= tol)
            {
                guards.push("no_scrub_movement".into());
            }
        }
    }

    let (verdict, message) = if guards.is_empty() {
        (
            OracleVerdict::Pass,
            "Mixed-channel scrub preserved initial offsets across all channels",
        )
    } else {
        (
            OracleVerdict::Fail,
            "Mixed-channel scrub failed to preserve per-channel relative edits",
        )
    };
    let mut finding = OracleFinding::new(
        "mixed-channel-scrub",
        verdict,
        OracleStatus::Enforced,
        message,
        Measurements::Constraints { guards },
    );
    if let (Some(tree), Some(node)) = (tree, node) {
        finding = finding.at(tree, node);
    }
    finding
}

/// `FRT-RT-011` (`long-overlay-scrollability`): verifies open popup collections/overlays with
/// at least `min_items` items stay bounded to `viewport` height and expose a vertical scroll
/// container with positive scroll range when items overflow the visible panel.
pub fn inspect_long_overlay_scrollability(
    tree: &UiTree,
    root: NodeId,
    base: &BaseRuntime,
    viewport: Rect,
    min_items: usize,
) -> Vec<OracleFinding> {
    let mut findings = Vec::new();
    for node in tree.node_ids() {
        let Some(control_id) = base.control(node) else {
            continue;
        };
        let Some(control) = base.state(control_id) else {
            continue;
        };
        if tree.interaction_root(control.node()) != root {
            continue;
        }
        if !matches!(
            control.spec().kind,
            ControlKind::Select
                | ControlKind::Combobox
                | ControlKind::Autocomplete
                | ControlKind::CommandPalette
                | ControlKind::Menu
                | ControlKind::ContextMenu
                | ControlKind::Popover
        ) {
            continue;
        }
        let Some(content) = control.part(PartId("content")) else {
            continue;
        };
        if tree.state_attr(content, "data-state") == Some("closed") {
            continue;
        }
        let Some(content_bounds) = tree.visual_bounds(content) else {
            continue;
        };
        if content_bounds.width <= 0.0 || content_bounds.height <= 0.0 {
            continue;
        }
        let items: Vec<NodeId> = control
            .parts()
            .iter()
            .filter(|part| matches!(part.owner.part.0, "option" | "item"))
            .map(|part| part.node)
            .filter(|&item| !tree.pseudo_state(item).contains(PseudoState::DISABLED))
            .collect();
        if items.len() < min_items.max(2) {
            continue;
        }

        let mut guards = Vec::new();
        let viewport_bottom = viewport.y + viewport.height;
        let content_bottom = content_bounds.y + content_bounds.height;
        if content_bounds.height > viewport.height + EPS || content_bottom > viewport_bottom + EPS {
            guards.push("unconstrained_overlay_height".into());
        }

        let item_union = items
            .iter()
            .filter_map(|&item| tree.visual_bounds(item))
            .reduce(|a, b| a.bounding_union(b).unwrap_or(a));
        let scroller = find_vertical_scroller(tree, content);
        let exceeds_panel = item_union.is_some_and(|union| {
            union.height > content_bounds.height + EPS
                || union.y + union.height > viewport_bottom + EPS
        });
        if exceeds_panel && scroller.is_none() {
            guards.push("missing_positive_scroll_range".into());
        }

        let (verdict, message) = if guards.is_empty() {
            (
                OracleVerdict::Pass,
                "Long overlay constrains height to viewport and exposes vertical scrolling",
            )
        } else {
            (
                OracleVerdict::Fail,
                "Long overlay overflows viewport height or lacks a positive vertical scroll range",
            )
        };
        let mut finding = OracleFinding::new(
            "long-overlay-scrollability",
            verdict,
            OracleStatus::Enforced,
            message,
            Measurements::Constraints { guards },
        )
        .at(tree, content);
        finding.visual_bounds = Some(content_bounds);
        findings.push(finding);
    }
    findings
}

/// Companion check for `FRT-RT-011`: after replaying keyboard `End` or wheel scroll, verifies
/// that `last_item` intersects both the scroll container's visible viewport and `viewport`.
pub fn inspect_overlay_tail_reachability(
    tree: &UiTree,
    viewport: Rect,
    scroller: NodeId,
    last_item: NodeId,
) -> OracleFinding {
    let mut guards = Vec::new();
    let Some(item_bounds) = tree.visual_bounds(last_item) else {
        guards.push("missing_last_item_bounds".into());
        return OracleFinding::new(
            "long-overlay-scrollability",
            OracleVerdict::Fail,
            OracleStatus::Enforced,
            "Last enabled overlay item has no visual bounds after scrolling to tail",
            Measurements::Constraints { guards },
        )
        .at(tree, last_item);
    };
    let Some(scroll_clip) = tree
        .scroll_viewport_rect(scroller)
        .or_else(|| tree.visual_bounds(scroller))
    else {
        guards.push("missing_scroll_viewport".into());
        return OracleFinding::new(
            "long-overlay-scrollability",
            OracleVerdict::Fail,
            OracleStatus::Enforced,
            "Overlay scroll container has no visible viewport rect",
            Measurements::Constraints { guards },
        )
        .at(tree, scroller);
    };
    let visible = item_bounds
        .intersection(scroll_clip)
        .and_then(|rect| rect.intersection(viewport));
    if visible.is_none_or(|rect| rect.width <= EPS || rect.height <= EPS) {
        guards.push("tail_item_not_in_visible_hit_area".into());
    }
    let (verdict, message) = if guards.is_empty() {
        (
            OracleVerdict::Pass,
            "Last enabled overlay item reached the visible hit area",
        )
    } else {
        (
            OracleVerdict::Fail,
            "Last enabled overlay item did not reach the visible hit area after tail navigation",
        )
    };
    OracleFinding::new(
        "long-overlay-scrollability",
        verdict,
        OracleStatus::Enforced,
        message,
        Measurements::Constraints { guards },
    )
    .at(tree, last_item)
}

/// Live accessibility/appearance preference toggled while an overlay remains open (`FRT-RT-012`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreferenceKind {
    HighContrast,
    ReducedMotion,
    Rtl,
}

impl PreferenceKind {
    fn tag(self) -> &'static str {
        match self {
            Self::HighContrast => "high_contrast",
            Self::ReducedMotion => "reduced_motion",
            Self::Rtl => "rtl",
        }
    }
}

/// Captured state immediately after toggling a live preference while an overlay is open.
#[derive(Debug, Clone, PartialEq)]
pub struct PreferenceSnapshot {
    pub preference: PreferenceKind,
    pub overlay_still_open: bool,
    pub focus_inside_overlay: bool,
    pub visible_in_viewport: bool,
    pub wake: WakeObservation,
}

/// Multi-step open → navigate → live preference flips → select/dismiss → restore evidence (`FRT-RT-012`).
#[derive(Debug, Clone, PartialEq)]
pub struct InteractiveOverlayReplay {
    pub opened: bool,
    pub navigated: bool,
    pub preference_checks: Vec<PreferenceSnapshot>,
    pub select_exit_closed: bool,
    pub select_receipt_settled: bool,
    pub select_focus_restored: bool,
    pub dismiss_exit_closed: bool,
    pub dismiss_focus_restored: bool,
    pub final_idle: WakeObservation,
}

/// `FRT-RT-012` (`interactive-preference-replay`): enforces multi-step interactive overlay
/// continuity across select/dismiss exit paths and live high-contrast, reduced-motion, and RTL flips.
pub fn inspect_interactive_preference_replay(
    replay: &InteractiveOverlayReplay,
    tree: Option<&UiTree>,
    node: Option<NodeId>,
) -> OracleFinding {
    let mut guards = Vec::new();
    if !replay.opened {
        guards.push("overlay_failed_to_open".into());
    }
    if !replay.navigated {
        guards.push("overlay_navigation_failed".into());
    }
    if replay.preference_checks.is_empty() {
        guards.push("missing_live_preference_checks".into());
    }
    for check in &replay.preference_checks {
        let prefix = check.preference.tag();
        if !check.overlay_still_open {
            guards.push(format!("{prefix}_closed_open_overlay"));
        }
        if !check.focus_inside_overlay {
            guards.push(format!("{prefix}_lost_overlay_focus"));
        }
        if !check.visible_in_viewport {
            guards.push(format!("{prefix}_clipped_out_of_viewport"));
        }
        if !check.wake.is_quiet() {
            guards.push(format!("{prefix}_left_active_wake"));
        }
    }
    if !replay.select_exit_closed {
        guards.push("select_exit_failed_to_close".into());
    }
    if !replay.select_receipt_settled {
        guards.push("select_receipt_unsettled".into());
    }
    if !replay.select_focus_restored {
        guards.push("select_exit_lost_focus_restore".into());
    }
    if !replay.dismiss_exit_closed {
        guards.push("dismiss_exit_failed_to_close".into());
    }
    if !replay.dismiss_focus_restored {
        guards.push("dismiss_exit_lost_focus_restore".into());
    }
    if !replay.final_idle.is_quiet() {
        guards.push("post_replay_wake_leak".into());
    }

    let (verdict, message) = if guards.is_empty() {
        (
            OracleVerdict::Pass,
            "Interactive overlay preserved focus, receipts, hit geometry, and quiescence across both exit paths and live preference changes",
        )
    } else {
        (
            OracleVerdict::Fail,
            "Interactive overlay failed continuity across exit paths or live preference toggles",
        )
    };
    let mut finding = OracleFinding::new(
        "interactive-preference-replay",
        verdict,
        OracleStatus::Enforced,
        message,
        Measurements::Constraints { guards },
    );
    if let (Some(tree), Some(node)) = (tree, node) {
        finding = finding.at(tree, node);
    }
    finding
}

fn focus_owners(tree: &UiTree, target: NodeId, root: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    std::iter::successors(Some(target), |&node| {
        (!tree.layers().is_layer_root(node))
            .then(|| tree.parent(node))
            .flatten()
    })
    .take_while(move |&node| tree.interaction_root(node) == root)
    .filter(move |&node| {
        node == target
            || tree
                .pseudo_state(node)
                .intersects(PseudoState::FOCUS_WITHIN | PseudoState::FOCUS_VISIBLE_WITHIN)
    })
}

fn paint_owner_matches(
    tree: &UiTree,
    paint: &PaintCache,
    root: NodeId,
    owner: NodeId,
    band: Rect,
) -> bool {
    let Some(records) = paint.inspect_paint_bounds(tree.id(), root) else {
        return true;
    };
    let mut saw_owner = false;
    for (record_owner, footprint) in records {
        if record_owner != owner {
            continue;
        }
        saw_owner = true;
        if footprint.is_none_or(|rect| band.intersection(inflate_rect(rect, 16.0)).is_some()) {
            return true;
        }
    }
    !saw_owner
}

fn extract_paint_bands(list: &DrawList, surface: Rect) -> Vec<FocusPaintBand> {
    let mut out = Vec::new();
    let mut clips: Vec<Option<Rect>> = vec![Some(surface)];
    let mut transforms: Vec<[[f32; 4]; 4]> = vec![identity_matrix()];
    let mut layer_opacities: Vec<f32> = vec![1.0];

    for cmd in list.commands() {
        match *cmd {
            DrawCmd::PushClip(shape) => {
                let current = clips.last().copied().flatten();
                let next = current.and_then(|active| match shape {
                    ClipShape::Box(clip_box) => {
                        let contour = clip_box.resolve(None);
                        let transformed =
                            transform_rect(*transforms.last().unwrap(), contour.bounds);
                        let (x, w) = if contour.axes[0] {
                            (transformed.x, transformed.width)
                        } else {
                            (active.x, active.width)
                        };
                        let (y, h) = if contour.axes[1] {
                            (transformed.y, transformed.height)
                        } else {
                            (active.y, active.height)
                        };
                        active.intersection(Rect::new(x, y, w, h))
                    }
                    ClipShape::Polygon(_) => Some(active),
                });
                clips.push(next);
            }
            DrawCmd::PopClip => {
                if clips.len() > 1 {
                    clips.pop();
                }
            }
            DrawCmd::PushTransform(id) => {
                let next = list.transform(id).map_or(*transforms.last().unwrap(), |m| {
                    mul_mat4(*transforms.last().unwrap(), *m)
                });
                transforms.push(next);
            }
            DrawCmd::PopTransform => {
                if transforms.len() > 1 {
                    transforms.pop();
                }
            }
            DrawCmd::PushLayer { opacity, .. } => {
                let parent = *layer_opacities.last().unwrap();
                layer_opacities.push((parent * opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0));
            }
            DrawCmd::PopLayer => {
                if layer_opacities.len() > 1 {
                    layer_opacities.pop();
                }
            }
            DrawCmd::SdfQuad {
                bounds,
                border_width,
                paint,
                opacity,
                ..
            } => {
                let eff_opacity = opacity.clamp(0.0, 1.0) * *layer_opacities.last().unwrap();
                if eff_opacity <= 0.0 {
                    continue;
                }
                let rect = transform_rect(*transforms.last().unwrap(), bounds);
                let active_clip = clips.last().copied().flatten();
                let Some(paint_data) = paint.and_then(|id| list.quad_paint(id)) else {
                    continue;
                };

                // 1. Border bands (clipped by ancestor clips).
                let widths = border_width.sanitized().0;
                if paint_data.border_color.a > 0.0
                    && widths.iter().any(|&w| w > 0.0)
                    && let Some(clip) = active_clip
                {
                    let inner = Rect::new(
                        rect.x + widths[0],
                        rect.y + widths[2],
                        (rect.width - widths[0] - widths[1]).max(0.0),
                        (rect.height - widths[2] - widths[3]).max(0.0),
                    );
                    if let Some(visible) = visible_frame_bands(rect, inner, clip) {
                        out.push(FocusPaintBand {
                            color: paint_data.border_color.modulate_alpha(eff_opacity),
                            visible,
                            inset: true,
                        });
                    }
                }

                // 2. Focus ring and inset shadows.
                if let Some(dec) = paint_data.decoration.and_then(|id| list.decoration(id)) {
                    if dec.ring_width > 0.0 && dec.ring_color.a > 0.0 {
                        let outer = inflate_rect(rect, dec.ring_offset + dec.ring_width);
                        let inner = inflate_rect(rect, dec.ring_offset);
                        // Outward rings bypass ancestor clip-children, bounded by surface.
                        let ring_clip = if dec.ring_offset >= 0.0 {
                            Some(surface)
                        } else {
                            active_clip
                        };
                        if let Some(clip) = ring_clip
                            && let Some(visible) = visible_frame_bands(outer, inner, clip)
                        {
                            out.push(FocusPaintBand {
                                color: dec.ring_color.modulate_alpha(eff_opacity),
                                visible,
                                inset: dec.ring_offset < 0.0,
                            });
                        }
                    }
                    if let Some(clip) = active_clip {
                        for shadow in dec.shadows.iter().filter(|s| s.inset && s.color.a > 0.0) {
                            if shadow.spread > 0.0 || shadow.blur > 0.0 || shadow.offset != [0.0; 2]
                            {
                                if let Some(visible) = rect.intersection(clip) {
                                    out.push(FocusPaintBand {
                                        color: shadow.color.modulate_alpha(eff_opacity),
                                        visible,
                                        inset: true,
                                    });
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn find_vertical_scroller(tree: &UiTree, root: NodeId) -> Option<NodeId> {
    let mut queue = VecDeque::from([root]);
    while let Some(node) = queue.pop_front() {
        let limit = tree.scroll_limit(node)[1];
        if limit.is_finite() && limit > 0.5 {
            return Some(node);
        }
        queue.extend(tree.children(node).iter().copied());
    }
    None
}

fn same_band(a: &FocusPaintBand, b: &FocusPaintBand) -> bool {
    a.inset == b.inset && close_color(a.color, b.color) && close_rect(a.visible, b.visible)
}

fn close_color(a: Color, b: Color) -> bool {
    (a.r - b.r).abs() < 1e-3
        && (a.g - b.g).abs() < 1e-3
        && (a.b - b.b).abs() < 1e-3
        && (a.a - b.a).abs() < 1e-3
}

fn close_rect(a: Rect, b: Rect) -> bool {
    (a.x - b.x).abs() < 0.25
        && (a.y - b.y).abs() < 0.25
        && (a.width - b.width).abs() < 0.25
        && (a.height - b.height).abs() < 0.25
}

fn inflate_rect(rect: Rect, pad: f32) -> Rect {
    Rect::new(
        rect.x - pad,
        rect.y - pad,
        (rect.width + 2.0 * pad).max(0.0),
        (rect.height + 2.0 * pad).max(0.0),
    )
}

fn visible_frame_bands(outer: Rect, inner: Rect, clip: Rect) -> Option<Rect> {
    let right = outer.x + outer.width;
    let bottom = outer.y + outer.height;
    let inner_right = inner.x + inner.width;
    let inner_bottom = inner.y + inner.height;
    [
        Rect::new(outer.x, outer.y, outer.width, (inner.y - outer.y).max(0.0)),
        Rect::new(
            outer.x,
            inner_bottom,
            outer.width,
            (bottom - inner_bottom).max(0.0),
        ),
        Rect::new(outer.x, inner.y, (inner.x - outer.x).max(0.0), inner.height),
        Rect::new(
            inner_right,
            inner.y,
            (right - inner_right).max(0.0),
            inner.height,
        ),
    ]
    .into_iter()
    .filter(|band| band.width > 0.0 && band.height > 0.0)
    .filter_map(|band| band.intersection(clip))
    .reduce(|a, b| a.bounding_union(b).unwrap_or(a))
}

fn identity_matrix() -> [[f32; 4]; 4] {
    [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

fn mul_mat4(a: [[f32; 4]; 4], b: [[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let mut out = [[0.0; 4]; 4];
    for col in 0..4 {
        for row in 0..4 {
            out[col][row] = a[0][row] * b[col][0]
                + a[1][row] * b[col][1]
                + a[2][row] * b[col][2]
                + a[3][row] * b[col][3];
        }
    }
    out
}

fn transform_rect(m: [[f32; 4]; 4], rect: Rect) -> Rect {
    let corners = [
        [rect.x, rect.y],
        [rect.x + rect.width, rect.y],
        [rect.x, rect.y + rect.height],
        [rect.x + rect.width, rect.y + rect.height],
    ];
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for [x, y] in corners {
        let tx = m[0][0] * x + m[1][0] * y + m[3][0];
        let ty = m[0][1] * x + m[1][1] * y + m[3][1];
        let tw = m[0][3] * x + m[1][3] * y + m[3][3];
        let (px, py) = if tw.abs() > 1e-6 {
            (tx / tw, ty / tw)
        } else {
            (tx, ty)
        };
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }
    Rect::new(
        min_x,
        min_y,
        (max_x - min_x).max(0.0),
        (max_y - min_y).max(0.0),
    )
}

#[cfg(test)]
mod tests {
    use fret_core::{
        FocusMode, InputEvent, KeyCode, KeyStroke, Modifiers, NodeKind, NodeStyle,
        layout::{LayoutPass, Length, ViewportMetrics},
        text::TextLayoutCache,
    };
    use fret_render::{BorderWidths, ClipShape, Color, Corners, QuadDecoration, QuadPaint};

    use super::*;

    fn quiet_wake() -> WakeObservation {
        WakeObservation {
            sources: Vec::new(),
            repainted: false,
            motion_busy: false,
            pending_layout_feedback: false,
        }
    }

    #[test]
    fn drawlist_focus_indicator_enforces_visible_diff_and_catches_clipped_or_missing_strokes() {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|s| {
                s.width = Length::Px(200.0);
                s.height = Length::Px(100.0);
                s.background = Color::BLACK;
            }),
        );
        let button = tree
            .spawn_child(
                root,
                NodeKind::Box,
                NodeStyle::default().with(|s| {
                    s.width = Length::Px(80.0);
                    s.height = Length::Px(32.0);
                    s.background = Color::from_srgb8(24, 24, 28, 255);
                    s.focus_mode = FocusMode::All;
                }),
            )
            .unwrap();
        let mut text = TextLayoutCache::new();
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_text(&mut text, 1.0),
        );
        let tab = InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Tab, Modifiers::default()),
            repeat: false,
        };
        assert!(tree.dispatch(root, tab, Default::default()).consumed);
        assert_eq!(tree.focused(), Some(button));
        assert!(tree.focus_visible());

        let surface = Rect::new(0.0, 0.0, 200.0, 100.0);
        let paint = PaintCache::new();
        let mut resting = DrawList::new();
        resting.push_quad(
            Rect::new(0.0, 0.0, 80.0, 32.0),
            Color::from_srgb8(24, 24, 28, 255),
            BorderWidths::default(),
            1.0,
            QuadPaint::default(),
        );

        // 1. Identical focused DrawList -> hard Enforced Fail (never soft Measured pass).
        let missing = inspect_drawlist_focus(
            &tree,
            root,
            surface,
            &resting,
            &resting,
            &paint,
            Color::BLACK,
        )
        .unwrap();
        assert_eq!(missing.rule_id, "drawlist-focus-indicator");
        assert_eq!(missing.verdict, OracleVerdict::Fail);
        assert_eq!(missing.status, OracleStatus::Enforced);

        // 2. High-contrast focus ring -> Enforced Pass.
        let mut focused = DrawList::new();
        let ring = focused.push_decoration(&QuadDecoration {
            ring_width: 2.0,
            ring_offset: 1.0,
            ring_color: Color::WHITE,
            ..Default::default()
        });
        focused.push_quad(
            Rect::new(0.0, 0.0, 80.0, 32.0),
            Color::from_srgb8(24, 24, 28, 255),
            BorderWidths::default(),
            1.0,
            QuadPaint {
                border_color: Color::TRANSPARENT,
                corners: Corners::all(4.0),
                decoration: Some(ring),
            },
        );
        let pass = inspect_drawlist_focus(
            &tree,
            root,
            surface,
            &resting,
            &focused,
            &paint,
            Color::BLACK,
        )
        .unwrap();
        assert_eq!(pass.verdict, OracleVerdict::Pass);
        assert_eq!(pass.status, OracleStatus::Enforced);

        // 3. Inset border completely clipped away -> Enforced Fail.
        let mut clipped = DrawList::new();
        clipped.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
            150.0, 80.0, 20.0, 20.0,
        ))));
        clipped.push_quad(
            Rect::new(0.0, 0.0, 80.0, 32.0),
            Color::from_srgb8(24, 24, 28, 255),
            BorderWidths::all(2.0),
            1.0,
            QuadPaint {
                border_color: Color::WHITE,
                corners: Corners::all(0.0),
                decoration: None,
            },
        );
        clipped.push(DrawCmd::PopClip);
        let clipped_fail = inspect_drawlist_focus(
            &tree,
            root,
            surface,
            &resting,
            &clipped,
            &paint,
            Color::BLACK,
        )
        .unwrap();
        assert_eq!(clipped_fail.verdict, OracleVerdict::Fail);
        assert_eq!(clipped_fail.status, OracleStatus::Enforced);
    }

    #[test]
    fn mixed_channel_scrub_enforces_relative_offsets_and_catches_absolute_collapse() {
        let pass = inspect_mixed_channel_scrub(
            &MixedChannelScrubObservation {
                initial_values: vec![10.0, 25.0],
                edited_values: vec![15.0, 30.0],
                expected_delta: Some(5.0),
                expected_scale: None,
                tolerance: 1e-4,
            },
            None,
            None,
        );
        assert_eq!(pass.rule_id, "mixed-channel-scrub");
        assert_eq!(pass.verdict, OracleVerdict::Pass);
        assert_eq!(pass.status, OracleStatus::Enforced);

        let collapsed = inspect_mixed_channel_scrub(
            &MixedChannelScrubObservation {
                initial_values: vec![10.0, 25.0],
                edited_values: vec![15.0, 15.0],
                expected_delta: Some(5.0),
                expected_scale: None,
                tolerance: 1e-4,
            },
            None,
            None,
        );
        assert_eq!(collapsed.verdict, OracleVerdict::Fail);
        let Measurements::Constraints { guards } = collapsed.measurements else {
            panic!("expected constraint measurements");
        };
        assert!(guards.iter().any(|g| g == "absolute_value_collapse"));
    }

    #[test]
    fn overlay_tail_reachability_detects_offscreen_and_visible_tail_items() {
        let mut tree = UiTree::new();
        let scroller = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|s| {
                s.width = Length::Px(160.0);
                s.height = Length::Px(80.0);
                s.clip_children = true;
            }),
        );
        let tail = tree
            .spawn_child(
                scroller,
                NodeKind::Box,
                NodeStyle::default().with(|s| {
                    s.width = Length::Px(160.0);
                    s.height = Length::Px(24.0);
                }),
            )
            .unwrap();
        let mut text = TextLayoutCache::new();
        tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 80.0])).with_text(&mut text, 1.0));

        let visible = inspect_overlay_tail_reachability(
            &tree,
            Rect::new(0.0, 0.0, 200.0, 200.0),
            scroller,
            tail,
        );
        assert_eq!(visible.rule_id, "long-overlay-scrollability");
        assert_eq!(visible.verdict, OracleVerdict::Pass);

        let offscreen = inspect_overlay_tail_reachability(
            &tree,
            Rect::new(0.0, 100.0, 200.0, 50.0),
            scroller,
            tail,
        );
        assert_eq!(offscreen.verdict, OracleVerdict::Fail);
    }

    #[test]
    fn interactive_preference_replay_verifies_exit_paths_and_live_toggles() {
        let mut replay = InteractiveOverlayReplay {
            opened: true,
            navigated: true,
            preference_checks: vec![
                PreferenceSnapshot {
                    preference: PreferenceKind::HighContrast,
                    overlay_still_open: true,
                    focus_inside_overlay: true,
                    visible_in_viewport: true,
                    wake: quiet_wake(),
                },
                PreferenceSnapshot {
                    preference: PreferenceKind::ReducedMotion,
                    overlay_still_open: true,
                    focus_inside_overlay: true,
                    visible_in_viewport: true,
                    wake: quiet_wake(),
                },
                PreferenceSnapshot {
                    preference: PreferenceKind::Rtl,
                    overlay_still_open: true,
                    focus_inside_overlay: true,
                    visible_in_viewport: true,
                    wake: quiet_wake(),
                },
            ],
            select_exit_closed: true,
            select_receipt_settled: true,
            select_focus_restored: true,
            dismiss_exit_closed: true,
            dismiss_focus_restored: true,
            final_idle: quiet_wake(),
        };
        let ok = inspect_interactive_preference_replay(&replay, None, None);
        assert_eq!(ok.rule_id, "interactive-preference-replay");
        assert_eq!(ok.verdict, OracleVerdict::Pass);
        assert_eq!(ok.status, OracleStatus::Enforced);

        replay.preference_checks[0].focus_inside_overlay = false;
        replay.dismiss_focus_restored = false;
        let failed = inspect_interactive_preference_replay(&replay, None, None);
        assert_eq!(failed.verdict, OracleVerdict::Fail);
        let Measurements::Constraints { guards } = failed.measurements else {
            panic!("expected constraint measurements");
        };
        assert!(
            guards
                .iter()
                .any(|g| g == "high_contrast_lost_overlay_focus")
        );
        assert!(
            guards
                .iter()
                .any(|g| g == "dismiss_exit_lost_focus_restore")
        );
    }
}
