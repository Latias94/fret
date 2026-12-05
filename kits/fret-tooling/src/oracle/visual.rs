use std::collections::HashMap;

use fret_core::{
    NodeId, NodeStyle, PseudoState, UiTree, paint::PaintCache, semantics::SemanticsFlags,
};
use fret_render::{Affine2d, BoxShadow, Color, PixelSnap, Rect};

use super::{CoverageLimit, Measurements, OracleFinding, OracleStatus, OracleVerdict};

#[derive(Debug, Clone, Copy, PartialEq)]
struct IndicatorPaint {
    ring: Option<(Color, f32, f32)>,
    border: Option<(Color, [f32; 4])>,
}

impl IndicatorPaint {
    fn from_style(tree: &UiTree, node: NodeId, style: &NodeStyle) -> Self {
        let ring = style.decoration.as_ref().and_then(|decoration| {
            (decoration.ring_width > 0.0 && decoration.ring_color.a > 0.0).then_some((
                decoration.ring_color,
                decoration.ring_width,
                decoration.ring_offset,
            ))
        });
        let widths = tree
            .inspect_paint_border_widths(node)
            .unwrap_or_default()
            .sanitized()
            .0;
        let border = (style.border_color.a > 0.0 && widths.iter().any(|&width| width > 0.0))
            .then_some((style.border_color, widths));
        Self { ring, border }
    }
}

/// Unfocused paint sampled before sending keyboard focus to the target.
#[derive(Debug, Default)]
pub struct FocusBaseline {
    nodes: HashMap<NodeId, (IndicatorPaint, Vec<BoxShadow>)>,
    dpi: Option<f32>,
}

impl FocusBaseline {
    pub fn capture(tree: &UiTree, nodes: impl IntoIterator<Item = NodeId>) -> Self {
        Self::capture_with_dpi(tree, nodes, 1.0)
    }

    /// Captures resting paint for an offscreen fixture with the given density.
    /// A surface mapping, when present, supplies the renderer's density instead.
    pub fn capture_with_dpi(
        tree: &UiTree,
        nodes: impl IntoIterator<Item = NodeId>,
        dpi: f32,
    ) -> Self {
        Self {
            nodes: nodes
                .into_iter()
                .filter_map(|node| {
                    let style = tree.style(node)?;
                    let shadows = style
                        .decoration
                        .as_ref()
                        .into_iter()
                        .flat_map(|d| &d.shadows)
                        .filter(|shadow| shadow.inset)
                        .copied()
                        .collect();
                    Some((
                        node,
                        (IndicatorPaint::from_style(tree, node, &style), shadows),
                    ))
                })
                .collect(),
            dpi: (dpi.is_finite() && dpi > 0.0).then_some(dpi),
        }
    }
}

struct Evidence {
    owner: NodeId,
    visible: Rect,
    contrast: Option<f32>,
    reliable: bool,
}

/// Checks the focus owner and its routed composite ancestors in the focused frame.
/// The fixture backdrop, when known, must be opaque and in linear light.
pub fn inspect_focus(
    tree: &UiTree,
    root: NodeId,
    surface: Rect,
    baseline: &FocusBaseline,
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
    let mapping = tree.surface_mapping(root);
    let dpi = mapping.map_or(baseline.dpi.unwrap_or(1.0), |mapping| mapping.scale());
    let origin = mapping.map_or([0.0; 2], |mapping| {
        mapping.physical_point([0.0; 2]).map(|pixel| pixel / dpi)
    });
    let mut best: Option<Evidence> = None;
    for owner in ancestors(tree, target).take_while(|&node| tree.interaction_root(node) == root) {
        let Some(style) = tree.style(owner) else {
            continue;
        };
        if owner != target
            && !tree
                .pseudo_state(owner)
                .intersects(PseudoState::FOCUS_WITHIN | PseudoState::FOCUS_VISIBLE_WITHIN)
        {
            continue;
        }
        if ancestors(tree, owner)
            .any(|node| tree.style(node).is_some_and(|style| style.opacity <= 0.0))
        {
            continue;
        }
        let Some(bounds) = tree.visual_bounds(owner) else {
            continue;
        };
        let Some((rest, resting_shadows)) = baseline.nodes.get(&owner) else {
            continue;
        };
        let active = IndicatorPaint::from_style(tree, owner, &style);
        let mut consider = |color, visible: Option<Rect>, include_owner, reliable| {
            if let Some(visible) = visible {
                let contrast = background(tree, owner, include_owner, backdrop)
                    .map(|background| contrast_ratio(over(color, background), background));
                if best.as_ref().is_none_or(|evidence| {
                    (contrast, reliable) > (evidence.contrast, evidence.reliable)
                }) {
                    best = Some(Evidence {
                        owner,
                        visible,
                        contrast,
                        reliable,
                    });
                }
            }
        };
        if active.ring != rest.ring {
            let transform = ancestors(tree, owner).fold(Affine2d::IDENTITY, |world, node| {
                tree.local_affine(node)
                    .map_or(world, |local| local.compose(world))
            });
            let density = PixelSnap::new(dpi, transform).map(PixelSnap::density);
            let snap = density.and_then(|_| PixelSnap::new(dpi, Affine2d::translation(origin)));
            let geometry = |ring| ring_bands(ring, bounds, snap, density, dpi);
            let resting = rest.ring.and_then(geometry);
            if let Some(focused) = active.ring.and_then(geometry)
                && Some(focused) != resting
            {
                // Outward rings escape ancestor clip-children scopes.
                consider(
                    focused.color,
                    visible_bands(focused.outer, focused.inner, surface),
                    focused.inset,
                    focused.uniform_backdrop,
                );
            }
        }
        let clipped = |rect: Rect| clipped_box(tree, owner, rect, surface, paint, root);
        if active.border != rest.border
            && let Some((color, widths)) = active.border
        {
            let [left, right, top, bottom] = widths.map(|w| w.max(0.0));
            let inner = Rect::new(
                bounds.x + left,
                bounds.y + top,
                (bounds.width - left - right).max(0.0),
                (bounds.height - top - bottom).max(0.0),
            );
            let visible = clipped(bounds).and_then(|clip| visible_bands(bounds, inner, clip));
            consider(color, visible, true, true);
        }
        if let Some(decoration) = style.decoration {
            for shadow in decoration.shadows.iter().filter(|shadow| {
                shadow.inset && shadow.color.a > 0.0 && !resting_shadows.contains(shadow)
            }) {
                if shadow.spread > 0.0 || shadow.blur > 0.0 || shadow.offset != [0.0; 2] {
                    consider(shadow.color, clipped(bounds), true, false);
                }
            }
        }
    }
    use OracleVerdict::*;
    let (verdict, message, measurements, status) = match best {
        Some(evidence) => {
            let (verdict, message) = match evidence.contrast {
                Some(ratio) if ratio >= 3.0 => (Pass, "Keyboard focus has a visible indicator"),
                Some(_) => (Fail, "Focus indicator contrast is below 3:1"),
                None => (
                    NeedsReview,
                    "Focus indicator contrast needs a resolved backdrop",
                ),
            };
            (
                verdict,
                message,
                Measurements::Focus {
                    indicator_node_id: Some(evidence.owner),
                    visible_bounds: Some(evidence.visible),
                    contrast: evidence.contrast,
                },
                if evidence.reliable && evidence.contrast.is_some() {
                    OracleStatus::Enforced
                } else {
                    OracleStatus::Measured
                },
            )
        }
        None => (
            Fail,
            "No visible focus paint changed on the focused node or its composite ancestors",
            Measurements::Focus {
                indicator_node_id: None,
                visible_bounds: None,
                contrast: None,
            },
            OracleStatus::Measured,
        ),
    };
    let mut finding = OracleFinding::new("focus_indicator", verdict, status, message, measurements)
        .at(tree, target);
    if verdict == NeedsReview {
        finding.coverage_limit = Some(CoverageLimit::UnknownPaintBackdrop);
    }
    Some(finding)
}

#[derive(Clone, Copy, PartialEq)]
struct RingBands {
    color: Color,
    outer: Rect,
    inner: Rect,
    inset: bool,
    uniform_backdrop: bool,
}

fn ring_bands(
    (color, width, offset): (Color, f32, f32),
    bounds: Rect,
    snap: Option<PixelSnap>,
    density: Option<[f32; 2]>,
    dpi: f32,
) -> Option<RingBands> {
    let finite_length = |value: f32| {
        if (12.0 * value).is_finite() {
            value
        } else {
            0.0
        }
    };
    let mut width = finite_length(width);
    let mut offset = finite_length(offset);
    if width <= 0.0 {
        return None;
    }
    if let Some([x, y]) = density
        && x == y
        && x.is_finite()
        && x > 0.0
    {
        // Both renderers snap the two offsets independently and keep a band
        // at least one physical pixel wide.
        let scale = f64::from(x);
        let near = (f64::from(offset) * scale).round();
        let far = ((f64::from(offset) + f64::from(width)) * scale).round();
        let snapped_width = ((far - near).max(1.0) / scale) as f32;
        let snapped_offset = (near / scale) as f32;
        if finite_length(snapped_width) > 0.0 && (12.0 * snapped_offset).is_finite() {
            width = snapped_width;
            offset = snapped_offset;
        }
    }
    let bounds = snap.map_or(bounds, |snap| snap.rect(bounds));
    let [x, y] = density.unwrap_or([dpi; 2]).map(|density| density / dpi);
    let outset = |pad| {
        Rect::new(
            bounds.x - pad * x,
            bounds.y - pad * y,
            bounds.width + 2.0 * pad * x,
            bounds.height + 2.0 * pad * y,
        )
    };
    let far = offset + width;
    Some(RingBands {
        color,
        outer: outset(far),
        inner: outset(offset),
        inset: offset < 0.0,
        uniform_backdrop: offset >= 0.0 || far <= 0.0,
    })
}

fn ancestors(tree: &UiTree, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    std::iter::successors(Some(node), |&node| {
        (!tree.layers().is_layer_root(node))
            .then(|| tree.parent(node))
            .flatten()
    })
}

fn clipped_box(
    tree: &UiTree,
    node: NodeId,
    bounds: Rect,
    surface: Rect,
    paint: &PaintCache,
    root: NodeId,
) -> Option<Rect> {
    let mut visible = bounds.intersection(surface)?;
    for parent in ancestors(tree, node).skip(1) {
        let [x, y] = tree.clip_axes(parent);
        if (x || y)
            && let Some(boxes) = tree.box_model(parent)
        {
            let rect = boxes.padding;
            let [left, width] = if x {
                [rect.x, rect.width]
            } else {
                [visible.x, visible.width]
            };
            let [top, height] = if y {
                [rect.y, rect.height]
            } else {
                [visible.y, visible.height]
            };
            visible = visible.intersection(Rect::new(left, top, width, height))?;
        }
    }
    if let Some(records) = paint.inspect_paint_bounds(tree.id(), root) {
        return records
            .filter_map(|(owner, footprint)| (owner == node).then_some(footprint))
            .filter_map(|footprint| {
                footprint.map_or(Some(visible), |rect| visible.intersection(rect))
            })
            .reduce(|a, b| a.bounding_union(b).unwrap_or(a));
    }
    Some(visible)
}

fn visible_bands(outer: Rect, inner: Rect, clip: Rect) -> Option<Rect> {
    let [right, bottom] = [outer.x + outer.width, outer.y + outer.height];
    let [inner_right, inner_bottom] = [inner.x + inner.width, inner.y + inner.height];
    [
        Rect::new(outer.x, outer.y, outer.width, inner.y - outer.y),
        Rect::new(outer.x, inner_bottom, outer.width, bottom - inner_bottom),
        Rect::new(outer.x, inner.y, inner.x - outer.x, inner.height),
        Rect::new(inner_right, inner.y, right - inner_right, inner.height),
    ]
    .into_iter()
    .filter_map(|band| band.intersection(clip))
    .reduce(|a, b| a.bounding_union(b).unwrap_or(a))
}

/// App resting boundaries use a deliberately quieter 1.15–1.75:1 band.
/// Call with the actual surface backdrop and the resting border/fill colors.
pub fn inspect_resting_border(
    tree: &UiTree,
    node: NodeId,
    backdrop: Color,
) -> Option<OracleFinding> {
    let style = tree.style(node)?;
    let (border, _) = IndicatorPaint::from_style(tree, node, &style).border?;
    let min = 1.15;
    let max = 1.75;
    let Some(background) = background(tree, node, true, backdrop) else {
        return Some(
            OracleFinding::new(
                "app_resting_border",
                OracleVerdict::NeedsReview,
                OracleStatus::Measured,
                "Resting border contrast needs a resolved backdrop",
                Measurements::Contrast {
                    ratio: None,
                    min,
                    max: Some(max),
                },
            )
            .at(tree, node)
            .limited(CoverageLimit::UnknownPaintBackdrop),
        );
    };
    let ratio = contrast_ratio(over(border, background), background);
    let verdict = if (min..=max).contains(&ratio) {
        OracleVerdict::Pass
    } else {
        OracleVerdict::Fail
    };
    Some(
        OracleFinding::new(
            "app_resting_border",
            verdict,
            OracleStatus::Enforced,
            "App resting border contrast against its composited fill",
            Measurements::Contrast {
                ratio: Some(ratio),
                min,
                max: Some(max),
            },
        )
        .at(tree, node),
    )
}

fn background(tree: &UiTree, node: NodeId, include_node: bool, backdrop: Color) -> Option<Color> {
    let mut chain: Vec<_> = ancestors(tree, node)
        .skip(usize::from(!include_node))
        .collect();
    let mut result = backdrop;
    while let Some(id) = chain.pop() {
        let style = tree.style(id)?;
        if style.opacity < 1.0 || style.decoration.is_some_and(|d| d.gradient.is_some()) {
            return None;
        }
        result = over(style.background, result);
    }
    (result.a >= 1.0).then_some(result)
}

fn over(fg: Color, bg: Color) -> Color {
    let alpha = fg.a + bg.a * (1.0 - fg.a);
    if alpha <= 0.0 {
        return Color::TRANSPARENT;
    }
    let channel = |front, back| (front * fg.a + back * bg.a * (1.0 - fg.a)) / alpha;
    Color::from_linear(
        channel(fg.r, bg.r),
        channel(fg.g, bg.g),
        channel(fg.b, bg.b),
        alpha,
    )
}

fn contrast_ratio(a: Color, b: Color) -> f32 {
    let luminance = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
    let [a, b] = [luminance(a), luminance(b)];
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}
