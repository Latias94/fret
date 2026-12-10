//! Pure hostless interactive runtime oracles (`FRT-RT-009` through `FRT-RT-012`).
//!
//! All checks inspect settled `UiTree`, `BaseRuntime`, `PaintCache`, `DrawList`, and
//! caller-captured observations with zero wall-clock, filesystem, or GPU dependencies.

use fret_base::{BaseRuntime, ControlKind, PartId};
use fret_core::{
    EditMode, EditPhase, NodeId, OccupantId, PointerId, PseudoState, ScopeExtent, SeatId, UiAction,
    UiTree,
    behaviors::{Interaction, LayerKind},
    paint::PaintCache,
    semantics::{SemanticsFlags, SemanticsRole},
};
use fret_render::{ClipPolygon, ClipShape, Color, DrawCmd, DrawList, Rect};

use super::{
    CoverageLimit, Measurements, OracleFinding, OracleStatus, OracleVerdict, valid_bounds,
    visual::{background, contrast_ratio, over},
    wake::WakeObservation,
};

const EPS: f32 = 1.0;

#[derive(Debug, Clone, PartialEq)]
struct FocusPaintBand {
    color: Color,
    quad_rect: Rect,
    strips: Vec<Rect>,
    inset: bool,
    clipped: bool,
    imprecise: bool,
    occluded_translucent: bool,
}

impl FocusPaintBand {
    fn visible(&self) -> Option<Rect> {
        self.strips
            .iter()
            .copied()
            .filter(|rect| rect.width > 0.0 && rect.height > 0.0)
            .reduce(|a, b| a.bounding_union(b).unwrap_or(a))
    }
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
    let in_overlay = std::iter::successors(Some(target), |&node| tree.parent(node))
        .any(|node| tree.layer_surface(node) == Some(root));
    inspect_focus_frame(
        tree,
        root,
        surface,
        (resting, focused),
        paint,
        backdrop,
        in_overlay,
    )
}

/// Checks a settled 2× overlay or inline list after moving keyboard focus.
/// The resting frame should have the same scroll position and layout as the focused frame.
pub fn inspect_text_scale_overlay_focus(
    tree: &UiTree,
    root: NodeId,
    surface: Rect,
    resting: &DrawList,
    focused: &DrawList,
    paint: &PaintCache,
    backdrop: Color,
) -> OracleFinding {
    let mut finding = inspect_focus_frame(
        tree,
        root,
        surface,
        (resting, focused),
        paint,
        backdrop,
        true,
    )
    .unwrap_or_else(|| {
        OracleFinding::new(
            "text-scale-2x-overlay-focus",
            OracleVerdict::Fail,
            OracleStatus::Enforced,
            "The 2× overlay or list did not establish visible keyboard focus",
            Measurements::Focus {
                indicator_node_id: None,
                visible_bounds: None,
                contrast: None,
            },
        )
    });
    finding.rule_id = "text-scale-2x-overlay-focus".into();
    finding
}

fn inspect_focus_frame(
    tree: &UiTree,
    root: NodeId,
    surface: Rect,
    (resting, focused): (&DrawList, &DrawList),
    paint: &PaintCache,
    backdrop: Color,
    require_unclipped: bool,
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

    let mut best: Option<(NodeId, Rect, Option<f32>, bool)> = None;
    let mut clipped = None;
    for band in &focused_bands {
        let Some(visible) = band.visible() else {
            continue;
        };
        if resting_bands.iter().any(|rest| same_band(rest, band)) {
            continue;
        }
        let Some(&(owner, _)) = owners.iter().find(|&&(owner, owner_bounds)| {
            quad_rect_matches_owner(band.quad_rect, owner_bounds)
                && paint_owner_matches(tree, paint, root, owner, visible)
        }) else {
            continue;
        };
        if require_unclipped && band.clipped {
            clipped.get_or_insert((owner, visible));
            continue;
        }
        let uncertain = band.imprecise || band.occluded_translucent;
        let contrast = background(tree, owner, band.inset, backdrop)
            .map(|bg| contrast_ratio(over(band.color, bg), bg));
        let replace = match &best {
            None => true,
            Some((_, _, current_contrast, current_uncertain)) => {
                (!uncertain && *current_uncertain)
                    || (uncertain == *current_uncertain && contrast > *current_contrast)
            }
        };
        if replace {
            best = Some((owner, visible, contrast, uncertain));
        }
    }

    let (verdict, status, message, measurements, coverage_limit) = match best {
        Some((owner, visible, Some(ratio), false)) if ratio >= 3.0 => (
            OracleVerdict::Pass,
            OracleStatus::Enforced,
            "Focused DrawList emits a visible focus indicator meeting 3:1 contrast",
            Measurements::Focus {
                indicator_node_id: Some(owner),
                visible_bounds: Some(visible),
                contrast: Some(ratio),
            },
            None,
        ),
        Some((owner, visible, Some(ratio), true)) if ratio >= 3.0 => (
            OracleVerdict::NeedsReview,
            OracleStatus::Measured,
            "Focused DrawList emits a candidate focus stroke, but non-rectangular clipping or translucent occlusion prevented proving final pixel visibility",
            Measurements::Focus {
                indicator_node_id: Some(owner),
                visible_bounds: Some(visible),
                contrast: Some(ratio),
            },
            Some(CoverageLimit::UnknownPaintBackdrop),
        ),
        Some((owner, visible, Some(ratio), _)) => (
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
        Some((owner, visible, None, _)) => (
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
        None if clipped.is_some() => (
            OracleVerdict::Fail,
            OracleStatus::Enforced,
            "The focused stroke is cut by the surface or an active clip",
            Measurements::Focus {
                indicator_node_id: clipped.map(|(owner, _)| owner),
                visible_bounds: clipped.map(|(_, visible)| visible),
                contrast: None,
            },
            None,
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

/// Companion check for `FRT-RT-009` after disabling a settled high-contrast control.
/// Supply aligned RGBA8 samples of the same control on the same backdrop, with all
/// other states held constant, including the control's opacity. Include the border,
/// surface, and label in the crop. `enabled_opacity` is the resolved opacity of
/// the enabled control when sampled.
/// Samples can come from either renderer, including a surface with author-defined paint.
pub fn inspect_high_contrast_disabled(
    tree: &UiTree,
    node: NodeId,
    enabled_opacity: f32,
    enabled: &[[u8; 4]],
    disabled: &[[u8; 4]],
) -> OracleFinding {
    let mut guards = Vec::new();
    if !tree.semantic_flags(node).contains(SemanticsFlags::DISABLED) {
        guards.push("disabled_state_missing".into());
    }
    let opacity = tree.style(node).map(|style| style.opacity);
    if !tree.is_painted(node) || opacity == Some(0.0) {
        guards.push("disabled_control_hidden".into());
    }
    if opacity != Some(enabled_opacity) {
        guards.push("disabled_samples_require_equal_opacity".into());
    }
    if enabled.is_empty() || enabled.len() != disabled.len() {
        guards.push("incomparable_control_samples".into());
    } else if enabled
        .iter()
        .zip(disabled)
        .all(|(a, b)| a == b || (a[3] == 0 && b[3] == 0))
    {
        guards.push("no_visible_disabled_state_change".into());
    }

    let (verdict, message) = if guards.is_empty() {
        (
            OracleVerdict::Pass,
            "High-contrast disabled paint differs at equal opacity",
        )
    } else {
        (
            OracleVerdict::Fail,
            "High-contrast probe could not verify a visible disabled appearance",
        )
    };
    OracleFinding::new(
        "high-contrast-disabled-state",
        verdict,
        OracleStatus::Enforced,
        message,
        Measurements::Constraints { guards },
    )
    .at(tree, node)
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
    mixed_channel_finding(
        mixed_channel_guards(observation),
        "Mixed-channel scrub preserved initial offsets across all channels",
        "Mixed-channel scrub failed to preserve per-channel relative edits",
        tree.zip(node),
    )
}

/// Companion check for `FRT-RT-010` for one keyboard, wheel, or accessibility step.
/// Supply the emitted edit and the independently expected signed delta in `observation`.
pub fn inspect_mixed_channel_step(
    observation: &MixedChannelScrubObservation,
    mode: &EditMode,
    tree: Option<&UiTree>,
    node: Option<NodeId>,
) -> OracleFinding {
    let mut guards = mixed_channel_guards(observation);
    let tol = comparison_tolerance(observation.tolerance);
    match (mode, observation.expected_delta, observation.expected_scale) {
        (EditMode::RelativeDelta(delta), Some(expected), None)
            if expected.is_finite() && delta.is_finite() && (*delta - expected).abs() <= tol => {}
        _ => guards.push("expected_relative_step_delta".into()),
    }
    mixed_channel_finding(
        guards,
        "Mixed-channel step emitted a relative edit and preserved the channel offsets",
        "Mixed-channel step intent or settled values differ from the expected relative edit",
        tree.zip(node),
    )
}

/// Captured values from a single-axis proportional drag with an unclamped preview and a vetoed
/// commit. Include every axis in the same order in each sample, including zero-valued axes.
#[derive(Debug, Clone, Copy)]
pub struct ProportionalLockObservation<'a> {
    pub initial_values: &'a [f64],
    pub preview_values: &'a [f64],
    pub accepted_while_pending: &'a [f64],
    pub displayed_after_rejection: &'a [f64],
    pub accepted_after_rejection: &'a [f64],
    /// Ratio expected from the injected horizontal travel, independent of the observed edits.
    pub expected_ratio: f64,
    /// Per-axis absolute tolerance (defaults to `1e-4` if non-positive or non-finite).
    pub tolerance: f64,
}

/// Companion check for `FRT-RT-010` for the group preview, pending truth, and rejection
/// of a single-axis proportional drag. The pending and rejected samples are whole frames.
pub fn inspect_proportional_lock(
    observation: &ProportionalLockObservation<'_>,
    tree: Option<&UiTree>,
    node: Option<NodeId>,
) -> OracleFinding {
    let initial = observation.initial_values;
    let samples = [
        observation.preview_values,
        observation.accepted_while_pending,
        observation.displayed_after_rejection,
        observation.accepted_after_rejection,
    ];
    let ratio = observation.expected_ratio;
    let tol = comparison_tolerance(observation.tolerance);
    let matches_initial = |values: &[f64]| {
        initial
            .iter()
            .zip(values)
            .all(|(initial, current)| (initial - current).abs() <= tol)
    };
    let mut guards = Vec::new();
    if initial.len() < 2 || samples.iter().any(|sample| sample.len() != initial.len()) {
        guards.push("channel_count_mismatch".into());
    } else if !samples
        .into_iter()
        .chain([initial])
        .flatten()
        .all(|v| v.is_finite())
    {
        guards.push("non_finite_channel_value".into());
    } else {
        if !ratio.is_finite() || ratio <= 0.0 {
            guards.push("invalid_scale_ratio".into());
        } else if initial
            .iter()
            .zip(observation.preview_values)
            .any(|(initial, preview)| (initial * ratio - preview).abs() > tol)
        {
            guards.push("scale_ratio_drift".into());
        }
        if matches_initial(observation.preview_values) {
            guards.push("no_proportional_movement".into());
        }
        if !matches_initial(observation.accepted_while_pending) {
            guards.push("accepted_axis_changed_before_receipt".into());
        }
        if !matches_initial(observation.displayed_after_rejection)
            || !matches_initial(observation.accepted_after_rejection)
        {
            guards.push("axis_not_restored_after_rejection".into());
        }
    }
    mixed_channel_finding(
        guards,
        "Single-axis drag scaled the group and rejection restored all axes together",
        "Proportional drag failed its group preview or atomic rejection contract",
        tree.zip(node),
    )
}

fn comparison_tolerance(tolerance: f64) -> f64 {
    if tolerance.is_finite() && tolerance > 0.0 {
        tolerance
    } else {
        1e-4
    }
}

fn mixed_channel_guards(observation: &MixedChannelScrubObservation) -> Vec<String> {
    let tol = comparison_tolerance(observation.tolerance);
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
        } else if observation.expected_delta.is_some_and(|d| !d.is_finite()) {
            guards.push("non_finite_delta".into());
        } else {
            let deltas: Vec<f64> = observation
                .initial_values
                .iter()
                .zip(&observation.edited_values)
                .map(|(init, edit)| edit - init)
                .collect();
            if !deltas.iter().all(|d| d.is_finite()) {
                guards.push("non_finite_delta".into());
            } else {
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
    }

    guards
}

fn mixed_channel_finding(
    guards: Vec<String>,
    pass: &str,
    fail: &str,
    location: Option<(&UiTree, NodeId)>,
) -> OracleFinding {
    let (verdict, message) = if guards.is_empty() {
        (OracleVerdict::Pass, pass)
    } else {
        (OracleVerdict::Fail, fail)
    };
    let mut finding = OracleFinding::new(
        "mixed-channel-scrub",
        verdict,
        OracleStatus::Enforced,
        message,
        Measurements::Constraints { guards },
    );
    if let Some((tree, node)) = location {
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
            .filter(|part| matches!(part.owner.part.0, "option" | "item" | "entry"))
            .map(|part| part.node)
            .filter(|&item| !tree.pseudo_state(item).contains(PseudoState::DISABLED))
            .collect();
        if items.len() < min_items.max(2) {
            continue;
        }

        let mut guards = Vec::new();
        let viewport_bottom = viewport.y + viewport.height;
        let content_bottom = content_bounds.y + content_bounds.height;
        if content_bounds.height > viewport.height + EPS
            || content_bounds.y < viewport.y - EPS
            || content_bottom > viewport_bottom + EPS
        {
            guards.push("unconstrained_overlay_height".into());
        }

        let item_union = items
            .iter()
            .filter_map(|&item| tree.visual_bounds(item))
            .reduce(|a, b| a.bounding_union(b).unwrap_or(a));
        let scroller = find_items_vertical_scroller(tree, content, &items);
        let panel_clip = scroller
            .and_then(|node| surface_scroll_viewport(tree, node))
            .unwrap_or(content_bounds);
        let panel_bottom = panel_clip.y + panel_clip.height;
        let overflow_px = item_union.map_or(0.0, |union| {
            let top_over = (panel_clip.y - union.y).max(0.0);
            let bottom_over = (union.y + union.height - panel_bottom).max(0.0);
            top_over + bottom_over
        });
        let exceeds_panel = item_union.is_some_and(|union| {
            union.height > panel_clip.height + EPS
                || union.y < panel_clip.y - EPS
                || union.y + union.height > panel_bottom + EPS
                || union.y < viewport.y - EPS
                || union.y + union.height > viewport_bottom + EPS
        });
        if exceeds_panel {
            let sufficient = scroller.is_some_and(|node| {
                let limit = tree.scroll_limit(node)[1];
                limit.is_finite() && limit > 0.5 && limit + EPS >= overflow_px
            });
            if !sufficient {
                guards.push("missing_positive_scroll_range".into());
            }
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
/// that `last_item` can receive a hit in its visible area or is the visible keyboard target.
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
    let Some(scroll_clip) = surface_scroll_viewport(tree, scroller) else {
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
    let root = tree.interaction_root(scroller);
    let within_item = |node| node == last_item || is_ancestor_of(tree, last_item, node);
    let active_item = tree.focused().is_some_and(|focused| {
        within_item(focused)
            || tree
                .semantic_node(focused)
                .and_then(|node| node.active_descendant)
                == Some(last_item)
    });
    let reachable = visible.is_some_and(|visible| {
        visible.width > EPS
            && visible.height > EPS
            && tree.is_available(last_item)
            && [0.5, 0.25, 0.75].into_iter().any(|x| {
                [0.5, 0.25, 0.75].into_iter().any(|y| {
                    let point = [
                        visible.x + x * visible.width,
                        visible.y + y * visible.height,
                    ];
                    tree.hit_test(root, point).is_some_and(within_item)
                        || active_item
                            && tree.can_interact_in(root, last_item, Interaction::Activate)
                            && tree.inspect_hit_test(root, point).is_some_and(within_item)
                })
            })
    });
    if !reachable {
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

/// A target behind the modal which can receive focus and be picked at `point`
/// once the modal closes. Use a surviving target if the opener is removed.
#[derive(Debug, Clone, Copy)]
pub struct ModalExitProbe {
    pub seat: SeatId,
    pub target: NodeId,
    pub point: [f32; 2],
}

/// Checks a settled close or unmount against the live layer, hit, and focus routes.
/// `modal` is the former layer root, even if it is no longer retained.
pub fn inspect_stale_modal_backdrop(
    tree: &UiTree,
    surface: NodeId,
    modal: NodeId,
    probe: ModalExitProbe,
) -> OracleFinding {
    let mut guards = modal_exit_residue(tree, surface, modal);
    if tree.kind(probe.target).is_none()
        || tree.interaction_root(probe.target) != surface
        || within_node(tree, probe.target, modal)
        || !tree
            .visual_bounds(probe.target)
            .is_some_and(|bounds| bounds.contains(probe.point[0], probe.point[1]))
    {
        return if guards.is_empty() {
            modal_exit_finding(
                tree,
                modal,
                guards,
                OracleVerdict::NeedsReview,
                "The modal exit probe needs a visible target outside the closing modal",
            )
            .limited(CoverageLimit::HostFixtureIncomplete)
        } else {
            stale_modal_failure(tree, modal, guards)
        };
    }
    if tree
        .pointer_modal_shield_at(surface, probe.point)
        .is_some_and(|layer| layer.root == modal)
        || !tree
            .hit_test(surface, probe.point)
            .is_some_and(|hit| within_node(tree, hit, probe.target))
    {
        guards.push("backdrop_intercepts_pointer".into());
    }
    if !tree.can_interact_for_seat(surface, probe.seat, probe.target, Interaction::Focus) {
        guards.push("focus_route_remains_blocked".into());
    }
    if !guards.is_empty() {
        stale_modal_failure(tree, modal, guards)
    } else if tree.layer_surface(modal) == Some(surface) && tree.is_exiting_subtree(modal) {
        modal_exit_finding(
            tree,
            modal,
            guards,
            OracleVerdict::NeedsReview,
            "The modal exit is still animating",
        )
        .limited(CoverageLimit::UnsettledMotion)
    } else {
        modal_exit_finding(
            tree,
            modal,
            guards,
            OracleVerdict::Pass,
            "The modal released its backdrop, pointer route, and focus trap",
        )
    }
}

fn modal_exit_residue(tree: &UiTree, surface: NodeId, modal: NodeId) -> Vec<String> {
    let mut guards = Vec::new();
    if tree.layer_surface(modal) == Some(surface) && !tree.is_exiting_subtree(modal) {
        guards.push("modal_layer_remains_presented".into());
    }
    if let Some(scope) = tree.scope_tree().presentation_scope(modal)
        && scope.surface_root == Some(surface)
        && scope.active
    {
        if scope.policy.pointer {
            guards.push("modal_pointer_scope_remains_active".into());
        }
        if scope.policy.traps_tab {
            guards.push("modal_focus_scope_remains_active".into());
        }
    }
    if tree.focused_seats().any(|(seat, node)| {
        tree.focus_surface(seat) == Some(surface) && within_node(tree, node, modal)
    }) {
        guards.push("focus_remains_inside_closed_modal".into());
    }
    guards
}

fn stale_modal_failure(tree: &UiTree, modal: NodeId, guards: Vec<String>) -> OracleFinding {
    modal_exit_finding(
        tree,
        modal,
        guards,
        OracleVerdict::Fail,
        "The closed modal still presents a layer or blocks input or focus",
    )
}

fn modal_exit_finding(
    tree: &UiTree,
    modal: NodeId,
    guards: Vec<String>,
    verdict: OracleVerdict,
    message: &str,
) -> OracleFinding {
    OracleFinding::new(
        "stale-modal-backdrop",
        verdict,
        if verdict == OracleVerdict::NeedsReview {
            OracleStatus::Measured
        } else {
            OracleStatus::Enforced
        },
        message,
        Measurements::Constraints { guards },
    )
    .at(tree, modal)
}

/// Opening generations captured during an intentional mouse outside-press replay.
#[derive(Debug, Clone, Copy)]
pub struct OverlayOutsidePressReplay {
    pub opening: u64,
    pub after_inside_release: Option<u64>,
    pub after_outside_down: Option<u64>,
}

/// Checks a settled inside-down/outside-up followed by an outside-down/outside-up.
/// Callers select the points and dispatch the primary mouse events on the same opening.
pub fn inspect_overlay_outside_press(
    tree: &UiTree,
    surface: NodeId,
    overlay: NodeId,
    replay: OverlayOutsidePressReplay,
) -> OracleFinding {
    let mut guards = Vec::new();
    if replay.after_inside_release != Some(replay.opening) {
        guards.push("inside_down_outside_up_did_not_preserve_opening".into());
    }
    if replay.after_outside_down != Some(replay.opening) {
        guards.push("outside_down_did_not_preserve_opening_until_release".into());
    }
    if tree.layer_open_generation(overlay).is_some()
        || tree.layer_surface(overlay).is_some() && !tree.is_exiting_subtree(overlay)
    {
        guards.push("outside_down_outside_up_did_not_close_overlay".into());
    }
    if tree
        .scope_tree()
        .presentation_scope(overlay)
        .is_some_and(|scope| scope.active)
    {
        guards.push("closed_overlay_retains_active_scope".into());
    }
    if tree.focused_seats().any(|(seat, node)| {
        tree.focus_surface(seat) == Some(surface) && within_node(tree, node, overlay)
    }) {
        guards.push("focus_remains_inside_closed_overlay".into());
    }
    if tree
        .pointer_capture(PointerId::Mouse)
        .is_some_and(|capture| within_node(tree, capture.target, overlay))
    {
        guards.push("closed_overlay_retains_mouse_capture".into());
    }
    const RULE: &str = "overlay-outside-press";
    let finding = if guards.is_empty() && tree.layer_surface(overlay) == Some(surface) {
        OracleFinding::new(
            RULE,
            OracleVerdict::NeedsReview,
            OracleStatus::Measured,
            "The overlay exit is still animating",
            Measurements::Constraints { guards },
        )
        .limited(CoverageLimit::UnsettledMotion)
    } else {
        super::constraint_finding(
            RULE,
            guards,
            "The overlay survived an inside-origin press and dismissed cleanly on an outside release",
            "The overlay did not preserve or dismiss its opening at the expected pointer phase",
        )
    };
    finding.at(tree, overlay)
}

/// Expected state of one rectangular pane in a settled dual-seat replay frame.
#[derive(Debug, Clone, Copy)]
pub struct SeatModalProbe {
    pub seat: SeatId,
    pub seat_generation: u64,
    pub panel: NodeId,
    pub modal: NodeId,
    pub focus: Option<NodeId>,
    /// Supply the previously observed generation when an opening must survive a replay step.
    pub open_generation: Option<u64>,
}

/// Checks one replay frame on a shared surface, including exact action ownership and
/// samples just inside and outside each edge of both panel-local pointer shields.
pub fn inspect_dual_seat_modals(
    tree: &UiTree,
    surface: NodeId,
    panes: [SeatModalProbe; 2],
    actions: &[UiAction],
    expected_action_seat: Option<SeatId>,
) -> OracleFinding {
    let expected = panes.map(|pane| tree.box_model(pane.panel).map(|boxes| boxes.padding));
    inspect_seat_modal_frame(
        tree,
        surface,
        panes,
        actions,
        expected_action_seat,
        expected,
        None,
    )
}

/// Uses fixture-defined pane bounds in surface coordinates and checks the settled
/// scrim draw commands. Use disjoint rectangular panes and scrim colors that are
/// distinct from unrelated fills so the commands can be attributed to the modals.
pub fn inspect_dual_seat_modal_geometry(
    tree: &UiTree,
    surface: NodeId,
    panes: [SeatModalProbe; 2],
    actions: &[UiAction],
    expected_action_seat: Option<SeatId>,
    expected_pane_bounds: [Rect; 2],
    draw: &DrawList,
) -> OracleFinding {
    inspect_seat_modal_frame(
        tree,
        surface,
        panes,
        actions,
        expected_action_seat,
        expected_pane_bounds.map(Some),
        Some(draw),
    )
}

fn inspect_seat_modal_frame(
    tree: &UiTree,
    surface: NodeId,
    panes: [SeatModalProbe; 2],
    actions: &[UiAction],
    expected_action_seat: Option<SeatId>,
    expected_bounds: [Option<Rect>; 2],
    draw: Option<&DrawList>,
) -> OracleFinding {
    let mut guards = Vec::new();
    let [first, second] = panes;
    if first.seat == second.seat || first.panel == second.panel || first.modal == second.modal {
        guards.push("distinct_panes_and_seats_required".into());
    }
    for (index, (pane, bounds)) in panes.into_iter().zip(expected_bounds).enumerate() {
        if tree.input_seat_generation(pane.seat) != pane.seat_generation {
            guards.push(format!("pane_{index}_seat_generation"));
        }
        if tree.focused_for_seat(pane.seat) != pane.focus
            || pane.focus.is_some_and(|node| {
                tree.focus_surface(pane.seat) != Some(surface)
                    || !within_node(
                        tree,
                        node,
                        pane.open_generation.map_or(pane.panel, |_| pane.modal),
                    )
            })
        {
            guards.push(format!("pane_{index}_focus"));
        }
        let generation = tree.layer_open_generation(pane.modal);
        if generation != pane.open_generation
            || generation.is_some() && tree.layer_surface(pane.modal) != Some(surface)
        {
            guards.push(format!("pane_{index}_open_generation"));
        }
        let pane_bounds_match = bounds.is_some_and(|expected| {
            valid_bounds(expected)
                && expected.width > 1.0
                && expected.height > 1.0
                && tree
                    .box_model(pane.panel)
                    .is_some_and(|actual| close_rect(actual.padding, expected))
        });
        if !pane_bounds_match {
            guards.push(format!("pane_{index}_host_bounds"));
        }
        if !bounds.is_some_and(|bounds| panel_shield_matches(tree, surface, pane, bounds)) {
            guards.push(format!("pane_{index}_shield_bounds"));
        }
        if pane.open_generation.is_some() {
            if !tree
                .portal_host(pane.modal)
                .is_some_and(|host| host.panel() == pane.panel && host.is_live(tree))
                || !tree
                    .scope_tree()
                    .presentation_scope(pane.modal)
                    .is_some_and(|scope| {
                        scope.active && scope.scope_extent == ScopeExtent::LocalPanel
                    })
            {
                guards.push(format!("pane_{index}_portal_host"));
            }
            if let (Some(draw), Some(bounds)) = (draw, bounds)
                && !panel_scrim_matches(tree, surface, pane.modal, bounds, draw)
            {
                guards.push(format!("pane_{index}_scrim_bounds"));
            }
        }
    }
    let action_matches = match (expected_action_seat, actions) {
        (None, []) => true,
        (Some(expected), [UiAction::Trigger { seat, source, .. }]) if expected == *seat => {
            panes.iter().any(|pane| {
                pane.seat == expected
                    && (within_node(tree, *source, pane.panel)
                        || within_node(tree, *source, pane.modal))
            })
        }
        _ => false,
    };
    if !action_matches {
        guards.push("action_seat_or_pane".into());
    }
    super::constraint_finding(
        "dual-seat-modal-isolation",
        guards,
        "Each seat retains its own focus, modal generation, pointer shield, and action route",
        "The modal replay diverged from its seat or pane boundaries",
    )
    .at(tree, surface)
}

fn panel_shield_matches(
    tree: &UiTree,
    surface: NodeId,
    pane: SeatModalProbe,
    bounds: Rect,
) -> bool {
    if !valid_bounds(bounds) || bounds.width <= 1.0 || bounds.height <= 1.0 {
        return false;
    }
    let Rect {
        x,
        y,
        width,
        height,
    } = bounds;
    let left = x + 0.5;
    let right = x + width - 0.5;
    let top = y + 0.5;
    let bottom = y + height - 0.5;
    let mid_x = x + width * 0.5;
    let mid_y = y + height * 0.5;
    let shield_at = |point| {
        tree.pointer_modal_shield_at(surface, point)
            .map(|layer| layer.root)
    };
    let expected = pane.open_generation.map(|_| pane.modal);
    tree.interaction_root(pane.panel) == surface
        && [
            [left, top],
            [right, top],
            [left, bottom],
            [right, bottom],
            [mid_x, mid_y],
        ]
        .into_iter()
        .all(|point| shield_at(point) == expected)
        && [
            [x - 0.5, mid_y],
            [x + width + 0.5, mid_y],
            [mid_x, y - 0.5],
            [mid_x, y + height + 0.5],
        ]
        .into_iter()
        .all(|point| shield_at(point) != Some(pane.modal))
}

fn panel_scrim_matches(
    tree: &UiTree,
    surface: NodeId,
    modal: NodeId,
    expected: Rect,
    draw: &DrawList,
) -> bool {
    let Some(layer) = tree
        .surface_layers(surface)
        .find(|layer| layer.root == modal)
    else {
        return false;
    };
    let opacity = tree
        .style(modal)
        .map_or(0.0, |style| style.opacity.clamp(0.0, 1.0));
    let fill = layer
        .scrim_color
        .modulate_alpha(opacity * layer.scrim_opacity.clamp(0.0, 1.0));
    fill.a <= 0.0
        || draw.commands().iter().any(|cmd| {
            matches!(cmd, DrawCmd::SdfQuad { bounds, fill: actual, paint: None, opacity, .. }
            if close_color(actual.modulate_alpha(*opacity), fill) && close_rect(*bounds, expected))
        })
}

/// A settled form sample. The numeric value belongs to the public field under test.
/// Sensitive inputs are recorded only as a redaction result.
#[derive(Debug, Clone, Copy)]
pub struct FormResetFrame {
    pub value: Option<f64>,
    pub dirty: bool,
    pub invalid: bool,
    pub commits: usize,
    pub sensitive_redacted: bool,
}

impl FormResetFrame {
    /// `state_nodes` contains the form and the fields whose projected state must reset.
    /// `actions` contains the drained output of this step only.
    pub fn capture(
        tree: &UiTree,
        state_nodes: &[NodeId],
        value: Option<f64>,
        actions: &[UiAction],
        sensitive: NodeId,
    ) -> Self {
        let dirty = state_nodes
            .iter()
            .any(|&node| tree.state_attr(node, "data-dirty") == Some("true"));
        let invalid = state_nodes.iter().any(|&node| {
            tree.semantic_flags(node).contains(SemanticsFlags::INVALID)
                || tree.state_attr(node, "data-error-code").is_some()
        });
        let commits = actions
            .iter()
            .filter(|action| {
                matches!(
                    action,
                    UiAction::SetPath {
                        phase: EditPhase::Commit,
                        ..
                    }
                )
            })
            .count();
        let sensitive_redacted = tree
            .semantic_node(sensitive)
            .is_some_and(|sem| sem.flags.contains(SemanticsFlags::SECRET) && sem.value.is_none());
        Self {
            value,
            dirty,
            invalid,
            commits,
            sensitive_redacted,
        }
    }
}

/// Samples bracketing a reset, a late receipt from the first edit, and a second reset.
#[derive(Debug, Clone, Copy)]
pub struct FormResetReplay {
    pub initial: FormResetFrame,
    pub edited: FormResetFrame,
    pub reset: FormResetFrame,
    pub late_receipt: FormResetFrame,
    pub second_reset: FormResetFrame,
    pub late_receipt_accepted: bool,
}

pub fn inspect_form_initial_reset(replay: &FormResetReplay) -> OracleFinding {
    let mut guards = Vec::new();
    if !replay.initial.value.is_some_and(f64::is_finite)
        || !replay.edited.value.is_some_and(f64::is_finite)
        || replay.edited.value == replay.initial.value
        || !replay.edited.dirty
        || !replay.edited.invalid
    {
        guards.push("edited_invalid_state_not_exercised".into());
    }
    if replay.late_receipt_accepted {
        guards.push("late_edit_receipt_accepted".into());
    }
    if replay.reset.commits > 1 {
        guards.push("reset_emitted_duplicate_writes".into());
    }
    for (stage, frame) in [
        ("reset", replay.reset),
        ("late_receipt", replay.late_receipt),
        ("second_reset", replay.second_reset),
    ] {
        if frame.value != replay.initial.value || frame.dirty || frame.invalid {
            guards.push(format!("{stage}_initial_state_not_restored"));
        }
        if stage != "reset" && frame.commits != 0 {
            guards.push(format!("{stage}_emitted_a_write"));
        }
    }
    if ![
        replay.initial,
        replay.edited,
        replay.reset,
        replay.late_receipt,
        replay.second_reset,
    ]
    .iter()
    .all(|frame| frame.sensitive_redacted)
    {
        guards.push("sensitive_value_not_redacted".into());
    }
    super::constraint_finding(
        "form-initial-value-reset",
        guards,
        "The form restores its initial value and ignores the late edit while preserving redaction",
        "The form reset replay lost its initial state, write isolation, or redaction",
    )
}

/// Identifies the authored invalid-state cue whose visibility the scenario expects.
#[derive(Debug, Clone, Copy)]
pub enum ValidationCue {
    /// A dedicated feedback node, such as error text, an icon, or an error badge.
    Marker(NodeId),
    /// A border, ring, or inset shadow of the given color on the named node.
    Stroke { owner: NodeId, color: Color },
}

/// Captures one phase of validation from the retained tree and its painted frame.
#[derive(Debug, Clone, Copy)]
pub struct ValidationFrame {
    target: Option<OccupantId>,
    focused: bool,
    invalid: Option<bool>,
    error: Option<NodeId>,
    visible_cue: Option<bool>,
}

impl ValidationFrame {
    /// Supply a settled frame and its damage-tracked paint cache. The semantic
    /// target is the field's focus owner, and the cue may be on a different node.
    pub fn capture(
        tree: &UiTree,
        root: NodeId,
        surface: Rect,
        target: NodeId,
        cue: ValidationCue,
        draw: &DrawList,
        paint: &PaintCache,
    ) -> Self {
        let exposed = |node| {
            tree.interaction_root(node) == root
                && tree.eligibility(node).is_a11y_projected()
                && !tree
                    .semantic_flags(node)
                    .intersects(SemanticsFlags::HIDDEN | SemanticsFlags::DEBUG_OVERLAY)
        };
        let semantic = tree.semantic_node(target).filter(|_| exposed(target));
        Self {
            target: tree.occupant_id(target),
            focused: tree.focused() == Some(target),
            invalid: semantic
                .as_ref()
                .map(|node| node.flags.contains(SemanticsFlags::INVALID)),
            error: semantic
                .and_then(|node| node.properties?.error_message)
                .filter(|&node| {
                    node != target
                        && exposed(node)
                        && !tree.semantic_flags(node).contains(SemanticsFlags::SECRET)
                }),
            visible_cue: validation_cue_visible(tree, root, surface, cue, draw, paint),
        }
    }
}

fn validation_cue_visible(
    tree: &UiTree,
    root: NodeId,
    surface: Rect,
    cue: ValidationCue,
    draw: &DrawList,
    paint: &PaintCache,
) -> Option<bool> {
    let owner = match cue {
        ValidationCue::Marker(node) | ValidationCue::Stroke { owner: node, .. } => node,
    };
    let mut records = paint.inspect_paint_bounds(tree.id(), root)?;
    let painted = super::presents_public_text(tree, owner)
        && !tree.is_exiting_subtree(owner)
        && records.any(|(node, bounds)| {
            node == owner && bounds.is_some_and(|bounds| surface.intersection(bounds).is_some())
        });
    let ValidationCue::Stroke { color, .. } = cue else {
        return Some(painted);
    };
    let same_ink =
        |ink: Color| ink.a > 0.0 && close_color(Color { a: 1.0, ..ink }, Color { a: 1.0, ..color });
    let declares_ink = tree.style(owner).is_some_and(|style| {
        same_ink(style.border_color)
            || style.decoration.as_ref().is_some_and(|decoration| {
                same_ink(decoration.ring_color)
                    || decoration
                        .shadows
                        .iter()
                        .any(|shadow| shadow.inset && same_ink(shadow.color))
            })
    });
    Some(
        painted
            && declares_ink
            && tree.visual_bounds(owner).is_some_and(|bounds| {
                extract_paint_bands(draw, surface).iter().any(|band| {
                    same_ink(band.color)
                        && quad_rect_matches_owner(band.quad_rect, bounds)
                        && band.visible().is_some_and(|visible| {
                            paint_owner_matches(tree, paint, root, owner, visible)
                        })
                        && !band.imprecise
                        && !band.occluded_translucent
                })
            }),
    )
}

/// Checks `valid → invalid+focused → invalid+blurred → fixed` for one retained
/// field. An optional expected error relation is required in both invalid frames.
/// A relation observed in the focused frame must also survive blur.
pub fn inspect_validation_persistence(
    tree: &UiTree,
    [valid, focused, blurred, fixed]: [ValidationFrame; 4],
    expected_error: Option<NodeId>,
) -> OracleFinding {
    let expected_error = expected_error.or(focused.error);
    let mut guards = Vec::new();
    if valid.target.is_none()
        || [focused, blurred, fixed]
            .iter()
            .any(|frame| frame.target != valid.target)
        || !fixed.target.is_some_and(|target| target.is_live_in(tree))
    {
        guards.push("validation_target_changed".into());
    }
    if !focused.focused || blurred.focused {
        guards.push("validation_focus_transition_missing".into());
    }
    let mut missing_paint = false;
    for (name, frame, invalid) in [
        ("valid", valid, false),
        ("invalid_focused", focused, true),
        ("invalid_blurred", blurred, true),
        ("fixed", fixed, false),
    ] {
        if frame.invalid != Some(invalid) {
            guards.push(format!("{name}_invalid_semantics_mismatch"));
        }
        if frame.error != expected_error.filter(|_| invalid) {
            guards.push(format!("{name}_error_relation_mismatch"));
        }
        match frame.visible_cue {
            Some(visible) if visible != invalid => {
                guards.push(format!("{name}_invalid_paint_mismatch"))
            }
            None => missing_paint = true,
            _ => {}
        }
    }
    let (verdict, status, message) = if !guards.is_empty() {
        (
            OracleVerdict::Fail,
            OracleStatus::Enforced,
            "The field's invalid paint or accessibility did not track validation through blur and correction",
        )
    } else if missing_paint {
        (
            OracleVerdict::NeedsReview,
            OracleStatus::Measured,
            "The validation replay needs tracked paint in all four frames",
        )
    } else {
        (
            OracleVerdict::Pass,
            OracleStatus::Enforced,
            "The field retains invalid paint and accessibility on blur and clears both after correction",
        )
    };
    let mut finding = OracleFinding::new(
        "validation-persistence",
        verdict,
        status,
        message,
        Measurements::Constraints { guards },
    );
    if let Some(target) = fixed.target.filter(|target| target.is_live_in(tree)) {
        finding = finding.at(tree, target.node);
    }
    if missing_paint {
        finding.coverage_limit = Some(CoverageLimit::HostFixtureIncomplete);
    }
    finding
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
    if replay.dismiss_exit_closed
        && let (Some(tree), Some(control)) = (tree, node)
    {
        let surface = tree.interaction_root(control);
        for candidate in tree.node_ids().filter(|&candidate| {
            tree.scope_tree().presentation_scope(candidate).is_some()
                && within_node(tree, candidate, control)
                && (tree.state_attr(candidate, "data-state") == Some("closed")
                    || !tree.is_painted(candidate))
        }) {
            let modal = tree
                .layers()
                .paint_order_in(surface)
                .any(|layer| layer.root == candidate && layer.kind == LayerKind::Modal)
                || tree.semantic_node(candidate).is_some_and(|node| {
                    matches!(
                        node.role,
                        SemanticsRole::Dialog | SemanticsRole::AlertDialog
                    )
                });
            if modal {
                let residue = modal_exit_residue(tree, surface, candidate);
                if !residue.is_empty() {
                    return stale_modal_failure(tree, candidate, residue);
                }
            }
        }
    }
    let mut guards = Vec::new();
    if !replay.opened {
        guards.push("overlay_failed_to_open".into());
    }
    if !replay.navigated {
        guards.push("overlay_navigation_failed".into());
    }
    if replay.preference_checks.is_empty() {
        guards.push("missing_live_preference_checks".into());
    } else {
        for required in [
            PreferenceKind::HighContrast,
            PreferenceKind::ReducedMotion,
            PreferenceKind::Rtl,
        ] {
            if !replay
                .preference_checks
                .iter()
                .any(|check| check.preference == required)
            {
                guards.push(format!("missing_{}_preference_check", required.tag()));
            }
        }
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

fn quad_rect_matches_owner(quad: Rect, owner: Rect) -> bool {
    const TOL: f32 = 2.0;
    (quad.x - owner.x).abs() <= TOL
        && (quad.y - owner.y).abs() <= TOL
        && (quad.width - owner.width).abs() <= TOL
        && (quad.height - owner.height).abs() <= TOL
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
    let mut saw_any_record = false;
    let mut matched = false;
    for (record_owner, footprint) in records {
        saw_any_record = true;
        if record_owner != owner {
            continue;
        }
        if footprint.is_none_or(|rect| band.intersection(inflate_rect(rect, 4.0)).is_some()) {
            matched = true;
            break;
        }
    }
    if !saw_any_record {
        return true;
    }
    matched
}

#[derive(Clone, Copy)]
struct ActiveClip {
    rect: Option<Rect>,
    /// Safe inner region guaranteed inside any rounded clip; `None` if clip is a polygon or fully rounded.
    safe_inner: Option<Rect>,
    has_non_rect: bool,
}

fn extract_paint_bands(list: &DrawList, surface: Rect) -> Vec<FocusPaintBand> {
    let mut out: Vec<FocusPaintBand> = Vec::new();
    let mut clips: Vec<ActiveClip> = vec![ActiveClip {
        rect: Some(surface),
        safe_inner: Some(surface),
        has_non_rect: false,
    }];
    let mut transforms: Vec<[[f32; 4]; 4]> = vec![identity_matrix()];
    let mut layer_opacities: Vec<f32> = vec![1.0];

    for cmd in list.commands() {
        match *cmd {
            DrawCmd::PushClip(shape) => {
                let current = *clips.last().unwrap();
                let matrix = *transforms.last().unwrap();
                let next = match (current.rect, shape) {
                    (None, _) => ActiveClip {
                        rect: None,
                        safe_inner: None,
                        has_non_rect: current.has_non_rect,
                    },
                    (Some(active), ClipShape::Box(clip_box)) => {
                        let contour = clip_box.resolve(None);
                        let transformed = transform_rect(matrix, contour.bounds);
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
                        let box_rect = Rect::new(x, y, w, h);
                        let intersected = active.intersection(box_rect);
                        let max_r = contour.radii.into_iter().fold(0.0_f32, f32::max);
                        let is_rounded = max_r > 0.0 && contour.axes == [true; 2];
                        let safe_inner = if !is_rounded {
                            current
                                .safe_inner
                                .and_then(|inner| inner.intersection(box_rect))
                        } else {
                            let local_safe = Rect::new(
                                contour.bounds.x + max_r,
                                contour.bounds.y + max_r,
                                (contour.bounds.width - 2.0 * max_r).max(0.0),
                                (contour.bounds.height - 2.0 * max_r).max(0.0),
                            );
                            let safe = transform_rect(matrix, local_safe);
                            current
                                .safe_inner
                                .and_then(|inner| inner.intersection(safe))
                        };
                        ActiveClip {
                            rect: intersected,
                            safe_inner,
                            has_non_rect: current.has_non_rect || is_rounded,
                        }
                    }
                    (Some(active), ClipShape::Polygon(poly_id)) => {
                        let poly_rect = list
                            .clip_polygon(poly_id)
                            .map(ClipPolygon::contour)
                            .map(|contour| transform_rect(matrix, contour.bounds));
                        let intersected = match poly_rect {
                            Some(bounds) => active.intersection(bounds),
                            None => Some(active),
                        };
                        ActiveClip {
                            rect: intersected,
                            safe_inner: None,
                            has_non_rect: true,
                        }
                    }
                };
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
                fill,
                border_width,
                paint,
                opacity,
            } => {
                let eff_opacity = opacity.clamp(0.0, 1.0) * *layer_opacities.last().unwrap();
                if eff_opacity <= 0.0 {
                    continue;
                }
                let matrix = *transforms.last().unwrap();
                let rect = transform_rect(matrix, bounds);
                let active_clip_state = *clips.last().unwrap();
                let active_clip = active_clip_state.rect;

                // Apply paint-order occlusion from this quad's fill against all earlier bands.
                let fill_alpha = fill.a * eff_opacity;
                if fill_alpha > 0.0
                    && let Some(clip) = active_clip
                    && let Some(occluder) = rect.intersection(clip)
                    && occluder.width > 0.0
                    && occluder.height > 0.0
                {
                    if fill_alpha >= 0.99 {
                        let r = paint.and_then(|id| list.quad_paint(id)).map_or(0.0, |p| {
                            [
                                p.corners.top_left,
                                p.corners.top_right,
                                p.corners.bottom_right,
                                p.corners.bottom_left,
                            ]
                            .into_iter()
                            .filter(|v| v.is_finite())
                            .fold(0.0_f32, f32::max)
                        });
                        if r <= 0.0 {
                            for earlier in &mut out {
                                earlier.strips =
                                    subtract_rect_from_strips(&earlier.strips, occluder);
                            }
                            out.retain(|band| !band.strips.is_empty());
                        } else {
                            let inner_occ = transform_rect(
                                matrix,
                                Rect::new(
                                    bounds.x + r,
                                    bounds.y + r,
                                    (bounds.width - 2.0 * r).max(0.0),
                                    (bounds.height - 2.0 * r).max(0.0),
                                ),
                            );
                            if let Some(solid_core) = inner_occ.intersection(clip)
                                && solid_core.width > 0.0
                                && solid_core.height > 0.0
                            {
                                for earlier in &mut out {
                                    earlier.strips =
                                        subtract_rect_from_strips(&earlier.strips, solid_core);
                                }
                                out.retain(|band| !band.strips.is_empty());
                            }
                            for earlier in &mut out {
                                if earlier
                                    .strips
                                    .iter()
                                    .any(|s| s.intersection(occluder).is_some())
                                {
                                    earlier.occluded_translucent = true;
                                }
                            }
                        }
                    } else {
                        for earlier in &mut out {
                            if earlier
                                .strips
                                .iter()
                                .any(|s| s.intersection(occluder).is_some())
                            {
                                earlier.occluded_translucent = true;
                            }
                        }
                    }
                }

                let Some(paint_data) = paint.and_then(|id| list.quad_paint(id)) else {
                    continue;
                };
                let Some(clip) = active_clip else {
                    continue;
                };

                // 1. Border bands (constructed in local space before transform, then clipped).
                let widths = border_width.sanitized().0;
                if paint_data.border_color.a > 0.0 && widths.iter().any(|&w| w > 0.0) {
                    let local_inner = Rect::new(
                        bounds.x + widths[0],
                        bounds.y + widths[2],
                        (bounds.width - widths[0] - widths[1]).max(0.0),
                        (bounds.height - widths[2] - widths[3]).max(0.0),
                    );
                    let inner = transform_rect(matrix, local_inner);
                    let (strips, clipped) = visible_frame_strips(rect, inner, clip);
                    if !strips.is_empty() {
                        let imprecise = active_clip_state.has_non_rect
                            && !strips_proven_in_safe_clip(&strips, active_clip_state.safe_inner);
                        out.push(FocusPaintBand {
                            color: paint_data.border_color.modulate_alpha(eff_opacity),
                            quad_rect: rect,
                            strips,
                            inset: true,
                            clipped,
                            imprecise,
                            occluded_translucent: false,
                        });
                    }
                }

                // 2. Focus ring and inset shadows (always bounded by active clip stack).
                if let Some(dec) = paint_data.decoration.and_then(|id| list.decoration(id)) {
                    if dec.ring_width > 0.0 && dec.ring_color.a > 0.0 {
                        let local_outer = inflate_rect(bounds, dec.ring_offset + dec.ring_width);
                        let local_inner = inflate_rect(bounds, dec.ring_offset);
                        let outer = transform_rect(matrix, local_outer);
                        let inner = transform_rect(matrix, local_inner);
                        let (strips, clipped) = visible_frame_strips(outer, inner, clip);
                        if !strips.is_empty() {
                            let imprecise = active_clip_state.has_non_rect
                                && !strips_proven_in_safe_clip(
                                    &strips,
                                    active_clip_state.safe_inner,
                                );
                            out.push(FocusPaintBand {
                                color: dec.ring_color.modulate_alpha(eff_opacity),
                                quad_rect: rect,
                                strips,
                                inset: dec.ring_offset < 0.0,
                                clipped,
                                imprecise,
                                occluded_translucent: false,
                            });
                        }
                    }
                    for shadow in dec.shadows.iter().filter(|s| s.inset && s.color.a > 0.0) {
                        if (shadow.spread > 0.0 || shadow.blur > 0.0 || shadow.offset != [0.0; 2])
                            && let Some(visible) = rect.intersection(clip)
                        {
                            let strips = vec![visible];
                            let imprecise = active_clip_state.has_non_rect
                                && !strips_proven_in_safe_clip(
                                    &strips,
                                    active_clip_state.safe_inner,
                                );
                            out.push(FocusPaintBand {
                                color: shadow.color.modulate_alpha(eff_opacity),
                                quad_rect: rect,
                                strips,
                                inset: true,
                                clipped: !close_rect(rect, visible),
                                imprecise,
                                occluded_translucent: false,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn strips_proven_in_safe_clip(strips: &[Rect], safe_inner: Option<Rect>) -> bool {
    let Some(safe) = safe_inner else {
        return false;
    };
    strips.iter().any(|strip| {
        strip
            .intersection(safe)
            .is_some_and(|inside| inside.width > 0.5 && inside.height > 0.5)
    })
}

fn subtract_rect_from_strips(strips: &[Rect], occluder: Rect) -> Vec<Rect> {
    let mut next = Vec::with_capacity(strips.len());
    for &strip in strips {
        let Some(hit) = strip.intersection(occluder) else {
            next.push(strip);
            continue;
        };
        if hit.width <= 0.0 || hit.height <= 0.0 {
            next.push(strip);
            continue;
        }
        let s_right = strip.x + strip.width;
        let s_bottom = strip.y + strip.height;
        let h_right = hit.x + hit.width;
        let h_bottom = hit.y + hit.height;
        // Top remainder
        if hit.y > strip.y {
            next.push(Rect::new(strip.x, strip.y, strip.width, hit.y - strip.y));
        }
        // Bottom remainder
        if s_bottom > h_bottom {
            next.push(Rect::new(
                strip.x,
                h_bottom,
                strip.width,
                s_bottom - h_bottom,
            ));
        }
        // Left remainder
        if hit.x > strip.x {
            next.push(Rect::new(strip.x, hit.y, hit.x - strip.x, hit.height));
        }
        // Right remainder
        if s_right > h_right {
            next.push(Rect::new(h_right, hit.y, s_right - h_right, hit.height));
        }
    }
    next.retain(|r| r.width > 0.25 && r.height > 0.25);
    next
}

pub(super) fn surface_scroll_viewport(tree: &UiTree, scroller: NodeId) -> Option<Rect> {
    tree.scroll_viewport_rect(scroller)
        .and_then(|local| tree.visual_rect(scroller, local))
        .or_else(|| tree.visual_bounds(scroller))
}

pub(super) fn is_ancestor_of(tree: &UiTree, ancestor: NodeId, mut node: NodeId) -> bool {
    while let Some(parent) = tree.parent(node) {
        if parent == ancestor {
            return true;
        }
        node = parent;
    }
    false
}

fn within_node(tree: &UiTree, node: NodeId, ancestor: NodeId) -> bool {
    node == ancestor || is_ancestor_of(tree, ancestor, node)
}

/// Finds the deepest vertical scroll container within `content` that presents all `items`.
pub fn find_overlay_vertical_scroller(
    tree: &UiTree,
    content: NodeId,
    items: &[NodeId],
) -> Option<NodeId> {
    find_items_vertical_scroller(tree, content, items)
}

fn find_items_vertical_scroller(
    tree: &UiTree,
    content: NodeId,
    items: &[NodeId],
) -> Option<NodeId> {
    let first = *items.first()?;
    let mut current = tree.parent(first);
    while let Some(candidate) = current {
        let limit = tree.scroll_limit(candidate)[1];
        if limit.is_finite()
            && limit > 0.5
            && items
                .iter()
                .all(|&item| item == candidate || is_ancestor_of(tree, candidate, item))
        {
            return Some(candidate);
        }
        if candidate == content {
            break;
        }
        current = tree.parent(candidate);
    }
    let limit = tree.scroll_limit(content)[1];
    if limit.is_finite()
        && limit > 0.5
        && items
            .iter()
            .all(|&item| item == content || is_ancestor_of(tree, content, item))
    {
        return Some(content);
    }
    None
}

fn same_band(a: &FocusPaintBand, b: &FocusPaintBand) -> bool {
    let (Some(av), Some(bv)) = (a.visible(), b.visible()) else {
        return false;
    };
    a.inset == b.inset
        && close_color(a.color, b.color)
        && close_rect(a.quad_rect, b.quad_rect)
        && close_rect(av, bv)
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

fn visible_frame_strips(outer: Rect, inner: Rect, clip: Rect) -> (Vec<Rect>, bool) {
    let right = outer.x + outer.width;
    let bottom = outer.y + outer.height;
    let inner_right = inner.x + inner.width;
    let inner_bottom = inner.y + inner.height;
    let bands = [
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
    ];
    let mut visible = Vec::new();
    let mut clipped = false;
    for band in bands
        .into_iter()
        .filter(|band| band.width > 0.0 && band.height > 0.0)
    {
        let hit = band.intersection(clip);
        clipped |= hit.is_none_or(|hit| !close_rect(hit, band));
        visible.extend(hit);
    }
    (visible, clipped)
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

        // Missing ReducedMotion / Rtl (single or duplicated kind) must fail explicitly.
        let single_kind = InteractiveOverlayReplay {
            preference_checks: vec![PreferenceSnapshot {
                preference: PreferenceKind::HighContrast,
                overlay_still_open: true,
                focus_inside_overlay: true,
                visible_in_viewport: true,
                wake: quiet_wake(),
            }],
            ..replay.clone()
        };
        let single_res = inspect_interactive_preference_replay(&single_kind, None, None);
        assert_eq!(single_res.verdict, OracleVerdict::Fail);
        let Measurements::Constraints { guards } = single_res.measurements else {
            panic!("expected constraint measurements");
        };
        assert!(
            guards
                .iter()
                .any(|g| g == "missing_reduced_motion_preference_check")
        );
        assert!(guards.iter().any(|g| g == "missing_rtl_preference_check"));

        let duplicated_kind = InteractiveOverlayReplay {
            preference_checks: vec![
                single_kind.preference_checks[0].clone(),
                single_kind.preference_checks[0].clone(),
                single_kind.preference_checks[0].clone(),
            ],
            ..replay
        };
        let dup_res = inspect_interactive_preference_replay(&duplicated_kind, None, None);
        assert_eq!(dup_res.verdict, OracleVerdict::Fail);
    }

    #[test]
    fn drawlist_focus_clips_outward_ring_tracks_occlusion_transforms_and_rejects_sibling_borders() {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|s| {
                s.width = Length::Px(300.0);
                s.height = Length::Px(120.0);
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
            LayoutPass::new(ViewportMetrics::new([300.0, 120.0])).with_text(&mut text, 1.0),
        );
        let tab = InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Tab, Modifiers::default()),
            repeat: false,
        };
        assert!(tree.dispatch(root, tab, Default::default()).consumed);
        assert_eq!(tree.focused(), Some(button));
        let surface = Rect::new(0.0, 0.0, 300.0, 120.0);
        let paint = PaintCache::new();
        let mut resting = DrawList::new();
        resting.push_quad(
            Rect::new(0.0, 0.0, 80.0, 32.0),
            Color::from_srgb8(24, 24, 28, 255),
            BorderWidths::default(),
            1.0,
            QuadPaint::default(),
        );

        // 1. Outward ring under disjoint clip -> Enforced Fail (must NOT fall back to surface).
        let mut clipped_ring = DrawList::new();
        clipped_ring.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
            200.0, 80.0, 30.0, 30.0,
        ))));
        let ring = clipped_ring.push_decoration(&QuadDecoration {
            ring_width: 2.0,
            ring_offset: 2.0,
            ring_color: Color::WHITE,
            ..Default::default()
        });
        clipped_ring.push_quad(
            Rect::new(0.0, 0.0, 80.0, 32.0),
            Color::from_srgb8(24, 24, 28, 255),
            BorderWidths::default(),
            1.0,
            QuadPaint {
                border_color: Color::TRANSPARENT,
                corners: Corners::all(0.0),
                decoration: Some(ring),
            },
        );
        clipped_ring.push(DrawCmd::PopClip);
        let res = inspect_drawlist_focus(
            &tree,
            root,
            surface,
            &resting,
            &clipped_ring,
            &paint,
            Color::BLACK,
        )
        .unwrap();
        assert_eq!(res.verdict, OracleVerdict::Fail);
        assert_eq!(res.status, OracleStatus::Enforced);

        // 2. Adjacent sibling border next to unfocused-styled button -> Enforced Fail.
        let mut sibling_border = resting.clone();
        sibling_border.push_quad(
            Rect::new(82.0, 0.0, 80.0, 32.0),
            Color::from_srgb8(24, 24, 28, 255),
            BorderWidths::all(2.0),
            1.0,
            QuadPaint {
                border_color: Color::WHITE,
                corners: Corners::all(0.0),
                decoration: None,
            },
        );
        let sib_res = inspect_drawlist_focus(
            &tree,
            root,
            surface,
            &resting,
            &sibling_border,
            &paint,
            Color::BLACK,
        )
        .unwrap();
        assert_eq!(sib_res.verdict, OracleVerdict::Fail);

        // 3. Opaque later quad covering focus ring -> Enforced Fail.
        let mut occluded = DrawList::new();
        let ring = occluded.push_decoration(&QuadDecoration {
            ring_width: 2.0,
            ring_offset: 1.0,
            ring_color: Color::WHITE,
            ..Default::default()
        });
        occluded.push_quad(
            Rect::new(0.0, 0.0, 80.0, 32.0),
            Color::from_srgb8(24, 24, 28, 255),
            BorderWidths::default(),
            1.0,
            QuadPaint {
                border_color: Color::TRANSPARENT,
                corners: Corners::all(0.0),
                decoration: Some(ring),
            },
        );
        occluded.push_quad(
            Rect::new(-8.0, -8.0, 120.0, 60.0),
            Color::BLACK,
            BorderWidths::default(),
            1.0,
            QuadPaint::default(),
        );
        let occ_res = inspect_drawlist_focus(
            &tree,
            root,
            surface,
            &resting,
            &occluded,
            &paint,
            Color::BLACK,
        )
        .unwrap();
        assert_eq!(occ_res.verdict, OracleVerdict::Fail);

        // 4. Translucent later quad over focus ring -> NeedsReview.
        let mut translucent = DrawList::new();
        let ring = translucent.push_decoration(&QuadDecoration {
            ring_width: 2.0,
            ring_offset: 1.0,
            ring_color: Color::WHITE,
            ..Default::default()
        });
        translucent.push_quad(
            Rect::new(0.0, 0.0, 80.0, 32.0),
            Color::from_srgb8(24, 24, 28, 255),
            BorderWidths::default(),
            1.0,
            QuadPaint {
                border_color: Color::TRANSPARENT,
                corners: Corners::all(0.0),
                decoration: Some(ring),
            },
        );
        translucent.push_quad(
            Rect::new(-8.0, -8.0, 120.0, 60.0),
            Color::from_linear(0.0, 0.0, 0.0, 0.5),
            BorderWidths::default(),
            1.0,
            QuadPaint::default(),
        );
        let trans_res = inspect_drawlist_focus(
            &tree,
            root,
            surface,
            &resting,
            &translucent,
            &paint,
            Color::BLACK,
        )
        .unwrap();
        assert_eq!(trans_res.verdict, OracleVerdict::NeedsReview);

        // 5. Polygon clip over ring -> NeedsReview.
        let mut poly_list = DrawList::new();
        poly_list.push_clip_polygon(
            ClipPolygon::new(&[[0.0, 0.0], [100.0, 0.0], [100.0, 50.0], [0.0, 50.0]]).unwrap(),
        );
        let ring = poly_list.push_decoration(&QuadDecoration {
            ring_width: 2.0,
            ring_offset: 1.0,
            ring_color: Color::WHITE,
            ..Default::default()
        });
        poly_list.push_quad(
            Rect::new(0.0, 0.0, 80.0, 32.0),
            Color::from_srgb8(24, 24, 28, 255),
            BorderWidths::default(),
            1.0,
            QuadPaint {
                border_color: Color::TRANSPARENT,
                corners: Corners::all(0.0),
                decoration: Some(ring),
            },
        );
        poly_list.push(DrawCmd::PopClip);
        let poly_res = inspect_drawlist_focus(
            &tree,
            root,
            surface,
            &resting,
            &poly_list,
            &paint,
            Color::BLACK,
        )
        .unwrap();
        assert_eq!(poly_res.verdict, OracleVerdict::NeedsReview);
    }

    #[test]
    fn mixed_channel_scrub_rejects_non_finite_expected_delta() {
        let finding = inspect_mixed_channel_scrub(
            &MixedChannelScrubObservation {
                initial_values: vec![10.0, 25.0],
                edited_values: vec![11.0, 45.0],
                expected_delta: Some(f64::NAN),
                expected_scale: None,
                tolerance: 1e-4,
            },
            None,
            None,
        );
        assert_eq!(finding.verdict, OracleVerdict::Fail);
        let Measurements::Constraints { guards } = finding.measurements else {
            panic!("expected constraint measurements");
        };
        assert!(guards.iter().any(|g| g == "non_finite_delta"));
    }

    #[test]
    fn real_translated_and_scaled_scroller_projects_scroll_viewport_to_surface_space() {
        use fret_core::layout::{FlexDirection, Overflow};

        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|s| {
                s.width = Length::Px(400.0);
                s.height = Length::Px(500.0);
                s.flex_direction = FlexDirection::Column;
            }),
        );
        // Push scroller down to y = 200 and apply 1.5x scale transform.
        let _spacer = tree
            .spawn_child(
                root,
                NodeKind::Box,
                NodeStyle::default().with(|s| {
                    s.width = Length::Px(400.0);
                    s.height = Length::Px(200.0);
                }),
            )
            .unwrap();
        let scroller = tree
            .spawn_child(
                root,
                NodeKind::Box,
                NodeStyle::default().with(|s| {
                    s.width = Length::Px(160.0);
                    s.height = Length::Px(80.0);
                    s.flex_direction = FlexDirection::Column;
                    s.overflow_y = Overflow::Scroll;
                    s.clip_children = true;
                }),
            )
            .unwrap();
        let _ = tree
            .node_mut(scroller)
            .unwrap()
            .set_transform(fret_core::Transform2d {
                scale: [1.5, 1.5],
                ..Default::default()
            });
        let mut tail = scroller;
        for _ in 0..8 {
            tail = tree
                .spawn_child(
                    scroller,
                    NodeKind::Box,
                    NodeStyle::default().with(|s| {
                        s.width = Length::Px(160.0);
                        s.height = Length::Px(24.0);
                        s.flex_shrink = 0.0;
                    }),
                )
                .unwrap();
        }
        let mut text = TextLayoutCache::new();
        let vp = ViewportMetrics::new([400.0, 500.0]);
        tree.layout(LayoutPass::new(vp).with_text(&mut text, 1.0));
        let limit = tree.scroll_limit(scroller)[1];
        assert!(
            limit > 50.0,
            "expected real vertical scroll range, got {limit}"
        );

        // Before scrolling, tail is below the scrollport -> Fail.
        let before = inspect_overlay_tail_reachability(
            &tree,
            Rect::new(0.0, 0.0, 400.0, 500.0),
            scroller,
            tail,
        );
        assert_eq!(before.verdict, OracleVerdict::Fail);

        // Scroll to bottom -> tail enters projected scrollport -> Pass.
        assert!(tree.set_scroll_offset(scroller, [0.0, limit]));
        tree.layout(LayoutPass::new(vp).with_text(&mut text, 1.0));
        let after = inspect_overlay_tail_reachability(
            &tree,
            Rect::new(0.0, 0.0, 400.0, 500.0),
            scroller,
            tail,
        );
        assert_eq!(after.verdict, OracleVerdict::Pass, "{after:?}");
    }

    #[test]
    fn long_overlay_scrollability_catches_top_overflow_internal_clip_and_unrelated_scroller() {
        use fret_data::{DataStore, parse_blueprint};

        let run = |source: &str, viewport: Rect| -> Vec<OracleFinding> {
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let mut base = BaseRuntime::default();
            let mounted = base
                .mount(
                    &mut tree,
                    &mut store,
                    parse_blueprint(source).unwrap(),
                    "Main",
                    Default::default(),
                )
                .unwrap();
            let mut text = TextLayoutCache::new();
            tree.layout(
                LayoutPass::new(ViewportMetrics::new([viewport.width, viewport.height]))
                    .with_text(&mut text, 1.0),
            );
            inspect_long_overlay_scrollability(&tree, mounted.root(), &base, viewport, 2)
        };

        // 1. Internal panel clip without scroller inside a tall viewport.
        let internal_clip = r#"@fret(1)
template Main {
    col {
        box { width: 200px; height: 100px }
        select {
            open: true
            button("Pick") @part(trigger) { width: 120px; height: 24px }
            col @part(content) {
                width: 160px
                height: 100px
                clip-children: true
                box { height: 60px; flex-shrink: 0 }
                box @part(option) { item-key: "a"; width: 160px; height: 40px; flex-shrink: 0; text("A") }
                box @part(option) { item-key: "b"; width: 160px; height: 40px; flex-shrink: 0; text("B") }
            }
        }
    }
}"#;
        let findings = run(internal_clip, Rect::new(0.0, 0.0, 400.0, 600.0));
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].verdict, OracleVerdict::Fail, "{findings:?}");

        // 2. Unrelated scrollable help sidebar beside clipped static options.
        let side_help = r#"@fret(1)
template Main {
    select {
        open: true
        button("Pick") @part(trigger) { width: 120px; height: 24px }
        row @part(content) {
            width: 240px
            height: 80px
            clip-children: true
            col {
                width: 100px
                height: 80px
                scroll-axis: "vertical"
                box { height: 300px; flex-shrink: 0 }
            }
            col {
                width: 140px
                height: 80px
                clip-children: true
                box @part(option) { item-key: "a"; width: 140px; height: 60px; flex-shrink: 0; text("A") }
                box @part(option) { item-key: "b"; width: 140px; height: 60px; flex-shrink: 0; text("B") }
            }
        }
    }
}"#;
        let findings = run(side_help, Rect::new(0.0, 0.0, 400.0, 600.0));
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].verdict, OracleVerdict::Fail, "{findings:?}");

        // 3. Panel overflowing above the viewport top edge (content.y < viewport.y).
        let top_overflow = r#"@fret(1)
template Main {
    select {
        open: true
        button("Pick") @part(trigger) { width: 120px; height: 24px }
        col @part(content) {
            width: 160px
            height: 80px
            box @part(option) { item-key: "a"; width: 160px; height: 30px; flex-shrink: 0; text("A") }
            box @part(option) { item-key: "b"; width: 160px; height: 30px; flex-shrink: 0; text("B") }
        }
    }
}"#;
        let findings = run(top_overflow, Rect::new(0.0, 60.0, 400.0, 300.0));
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].verdict, OracleVerdict::Fail, "{findings:?}");
    }
}
