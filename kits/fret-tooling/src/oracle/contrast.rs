use fret_core::{
    NodeId, NodeKind, UiTree,
    layout::{Direction, Display},
    semantics::SemanticsFlags,
    text::{FontWeight, TextContent, TextStyle},
};
use fret_render::{Color, Rect};

use super::{
    CoverageLimit, LayoutSource, Measurements, OracleFinding, OracleStatus, OracleVerdict,
    visual::{contrast_ratio, over},
};

#[derive(Debug)]
pub struct TextContrastInput<'a> {
    pub tree: &'a UiTree,
    pub node: NodeId,
    pub source: Option<LayoutSource<'a>>,
    pub viewport: Rect,
    pub backdrop: Color,
    pub root_font_size: f32,
    pub high_contrast: bool,
}

/// Measures solid paint contrast in linear sRGB. Unsupported paint is reported as
/// unknown instead of assuming a background behind transparent or complex content.
pub fn inspect_text_contrast(input: TextContrastInput<'_>) -> Option<OracleFinding> {
    let TextContrastInput {
        tree,
        node,
        source,
        viewport,
        backdrop,
        root_font_size,
        high_contrast,
    } = input;
    let flags = tree.semantic_flags(node);
    if flags.intersects(
        SemanticsFlags::SECRET
            | SemanticsFlags::AGENT_HIDDEN
            | SemanticsFlags::DEBUG_OVERLAY
            | SemanticsFlags::DISABLED,
    ) || !tree.eligibility(node).is_painted()
        || tree.is_exiting_subtree(node)
    {
        return None;
    }
    let content = tree.kind(node)?.text_content()?;
    let (text, uniform) = match content {
        TextContent::Plain(text) => (text, true),
        TextContent::Rich(rich) => (
            rich.text.as_str(),
            !rich.spans.iter().any(|span| {
                span.color.is_some()
                    || span.background_color.is_some()
                    || span.size.is_some()
                    || span.weight.is_some()
            }),
        ),
    };
    if text.trim().is_empty() {
        return None;
    }
    let style = tree.style(node)?;
    let text_style = tree.text_style(node);
    if style.text_color.a == 0.0
        || text_style
            .is_some_and(|style| style.visible_chars == Some(0) || style.visible_ratio == Some(0.0))
    {
        return None;
    }
    let sample = tree.box_model(node)?.content.intersection(viewport)?;
    let (background, sample) = backdrop_at(tree, node, sample, backdrop)?;
    let default = TextStyle::default();
    let text_style = text_style.unwrap_or(&default);
    let size = text_style
        .resolve(Direction::Ltr, None, root_font_size)
        .font_size;
    let large = size >= 24.0 || (size >= 56.0 / 3.0 && text_style.font_weight >= FontWeight::BOLD);
    let min = match (high_contrast, large) {
        (true, false) => 7.0,
        (false, true) => 3.0,
        _ => 4.5,
    };
    let ratio = background
        .filter(|_| uniform && text_style.text_effect.is_none() && text_style.stroke.is_none())
        .map(|background| contrast_ratio(over(style.text_color, background), background))
        .filter(|ratio| ratio.is_finite());
    let (verdict, status, message) = match ratio {
        Some(ratio) if ratio >= min => (
            OracleVerdict::Pass,
            OracleStatus::Enforced,
            "Text contrast meets the minimum against the solid backdrop",
        ),
        Some(_) => (
            OracleVerdict::Fail,
            OracleStatus::Enforced,
            "Text contrast is below the minimum against the solid backdrop",
        ),
        None => (
            OracleVerdict::NeedsReview,
            OracleStatus::Measured,
            "Text contrast needs a uniform foreground and a resolved solid backdrop",
        ),
    };
    let mut finding = OracleFinding::new(
        "text_contrast",
        verdict,
        status,
        message,
        Measurements::Contrast {
            ratio,
            min,
            max: None,
        },
    )
    .at(tree, node);
    finding.visual_bounds = Some(sample);
    if ratio.is_none() {
        finding = finding.limited(CoverageLimit::UnknownPaintBackdrop);
    }
    if let Some(source) = source {
        finding
            .related_spans
            .extend(source.related(node, Some("color"), "Inspected text color"));
    }
    Some(finding)
}

fn backdrop_at(
    tree: &UiTree,
    node: NodeId,
    mut sample: Rect,
    backdrop: Color,
) -> Option<(Option<Color>, Rect)> {
    let mut layers = Vec::new();
    let mut current = Some(node);
    while let Some(id) = current {
        let style = tree.style(id)?;
        if style.opacity <= 0.0
            || style.reveal_width == Some(0.0)
            || style.reveal_height == Some(0.0)
        {
            return None;
        }
        if id != node {
            let axes = tree.clip_axes(id);
            if axes.contains(&true) {
                let clip = tree.box_model(id)?.padding;
                let clip = Rect::new(
                    if axes[0] { clip.x } else { sample.x },
                    if axes[1] { clip.y } else { sample.y },
                    if axes[0] { clip.width } else { sample.width },
                    if axes[1] { clip.height } else { sample.height },
                );
                sample = sample.intersection(clip)?;
            }
        }
        let textured = matches!(
            tree.kind(id),
            Some(
                NodeKind::Sprite { .. }
                    | NodeKind::Viewport { .. }
                    | NodeKind::RenderSlot { .. }
                    | NodeKind::Custom { .. }
            )
        );
        layers.push((id, style, textured));
        current = if tree.layers().is_layer_root(id) {
            None
        } else {
            tree.parent(id)
        };
    }
    if layers.iter().any(|(_, style, _)| style.opacity < 1.0) {
        return Some((None, sample));
    }
    let mut result = (backdrop.a >= 1.0).then_some(backdrop);
    for (id, style, textured) in layers.into_iter().rev() {
        if style.display == Display::Contents {
            continue;
        }
        if textured
            || style
                .decoration
                .is_some_and(|decoration| decoration.gradient.is_some())
        {
            result = None;
        } else if style.background.a > 0.0 {
            let bounds = tree.visual_bounds(id)?;
            result = if !bounds.contains(sample.x, sample.y)
                || !bounds.contains(sample.x + sample.width, sample.y + sample.height)
            {
                None
            } else if style.background.a >= 1.0 {
                Some(style.background)
            } else {
                result.map(|back| over(style.background, back))
            };
        }
    }
    Some((result, sample))
}
