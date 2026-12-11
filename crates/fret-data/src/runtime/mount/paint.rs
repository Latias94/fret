//! Projection of checked VM values into core text, ink, and texture payloads.

use std::sync::Arc;

use fret_core::{
    NodeId, NodeKind, NodeStyle, UiTree,
    text::{FontWeight, RichText, RichToken, TextSpan},
};
use fret_render::{Gradient, GradientColorSpace, UvRect};

use super::{BundleError, FretBundle, tree_error, vm};

pub(super) fn set_text(
    tree: &mut UiTree,
    node: NodeId,
    bundle: &FretBundle,
    value: vm::ValueRef<'_>,
) -> Result<(), BundleError> {
    if let Some(text) = value.as_text() {
        if tree.text_edit(node).is_some() {
            if let Some(text) = text
                .resolve(tree, bundle.text_bytes())
                .and_then(|text| changed_editor_text(tree, node, text))
            {
                return set_editor_text(tree, node, text);
            }
            return Ok(());
        }
        if let Some(NodeKind::RichText(_)) = tree.kind(node) {
            tree.node_mut(node)
                .map_err(tree_error)?
                .set_kind(NodeKind::Text(Default::default()))
                .map_err(tree_error)?;
        }
        let reference = match text {
            vm::Text::Ref(text) => text,
            vm::Text::Borrowed(text) => tree.push_scratch_str(text).ok_or(super::QUOTA)?,
        };
        tree.set_node_text_from_str_ref(node, bundle.text_bytes(), reference);
        return Ok(());
    }
    let single = value.as_span();
    let count = if single.is_some() {
        1
    } else if let Some(count) = value.span_count() {
        count
    } else {
        return Ok(());
    };
    let spans = || (0..count).map(|i| single.or_else(|| value.span(i)));
    if let Some(NodeKind::RichText(current)) = tree.kind(node)
        && current.inline_boxes.is_empty()
        && current.spans.len() == count
        && matches_rich(tree, bundle, current, spans())
    {
        return Ok(());
    }
    let has_inline = spans().flatten().any(|span| span.inline_size.is_some());
    let mut text = String::new();
    let mut alternate = has_inline.then(String::new);
    let mut styles = Vec::new();
    let mut inline_boxes = Vec::new();
    let mut last_prompt_end = None;
    for span in spans() {
        let Some(span) = span else {
            return Ok(());
        };
        let Some(next) = span.text.resolve(tree, bundle.text_bytes()) else {
            return Ok(());
        };
        if let Some(alt) = &mut alternate {
            alt.push_str(next);
        }
        if let Some(size) = span.inline_size {
            let Some(token) = RichToken::new(inline_boxes.len() as u64, size, next.into()) else {
                return Ok(());
            };
            if let Some(end) = last_prompt_end {
                let connector = &text[end..];
                if connector.is_empty() || matches!(connector.trim_matches(' '), "+" | "＋") {
                    let connector = smol_str::SmolStr::new(connector);
                    text.truncate(end);
                    for ch in connector.chars() {
                        text.push(RichToken::JOINER);
                        text.push(ch);
                    }
                    text.push(RichToken::JOINER);
                }
            }
            inline_boxes.push(token.inline_box(text.len()));
            text.push(RichToken::PLACEHOLDER);
            last_prompt_end = Some(text.len());
            continue;
        }
        let start = text.len();
        text.push_str(next);
        let styled = span.style.iter().any(Option::is_some);
        if styled {
            last_prompt_end = None;
        }
        if styled || !has_inline {
            styles.push(span_style(span, start..text.len()));
        }
    }
    let alternate = alternate.map(smol_str::SmolStr::new);
    let rich = RichText {
        text: text.into(),
        spans: styles,
        inline_boxes,
    };
    let different =
        !matches!(tree.kind(node), Some(NodeKind::RichText(current)) if **current == rich);
    let mut target = tree.node_mut(node).map_err(tree_error)?;
    if different {
        target
            .set_kind(NodeKind::RichText(Arc::new(rich)))
            .map_err(tree_error)?;
    }
    target.set_inline_text_alt(alternate).map_err(tree_error)?;
    Ok(())
}

pub(super) fn changed_editor_text(
    tree: &UiTree,
    node: NodeId,
    text: &str,
) -> Option<smol_str::SmolStr> {
    tree.text_content(node)
        .is_none_or(|current| current.as_str() != text)
        .then(|| text.into())
}

pub(super) fn set_editor_text(
    tree: &mut UiTree,
    node: NodeId,
    text: smol_str::SmolStr,
) -> Result<(), BundleError> {
    if tree.text_edit(node).is_none() {
        return tree.set_text_authoritative(node, text).map_err(tree_error);
    }
    // The editor owns its draft, including deferred commits and IME composition.
    let _ = tree
        .node_mut(node)
        .map_err(tree_error)?
        .apply_property("value", &fret_core::UiValue::from(text.as_str()));
    Ok(())
}

fn matches_rich<'a>(
    tree: &UiTree,
    bundle: &FretBundle,
    current: &RichText,
    spans: impl Iterator<Item = Option<vm::RichSpan<'a>>>,
) -> bool {
    let mut end = 0;
    for (old, span) in current.spans.iter().zip(spans) {
        let Some(span) = span else {
            return false;
        };
        let Some(text) = span.text.resolve(tree, bundle.text_bytes()) else {
            return false;
        };
        let range = end..end + text.len();
        if span.inline_size.is_some()
            || current.text.get(range.clone()) != Some(text)
            || *old != span_style(span, range.clone())
        {
            return false;
        }
        end = range.end;
    }
    end == current.text.len()
}

fn span_style(span: vm::RichSpan<'_>, range: std::ops::Range<usize>) -> TextSpan {
    let mut style = TextSpan {
        range,
        ..TextSpan::default()
    };
    for value in span.style.into_iter().flatten() {
        if let Some(count) = value.len() {
            for field in (0..count).filter_map(|index| value.field(index)) {
                set_span_style(&mut style, field);
            }
        } else {
            set_span_style(&mut style, value);
        }
    }
    style
}

fn set_span_style(style: &mut TextSpan, value: vm::ValueRef<'_>) {
    if let Some(color) = value.as_color() {
        style.color = Some(color);
    } else if let Some(weight) = value.as_i64().filter(|weight| (1..=1000).contains(weight)) {
        style.weight = Some(FontWeight::new(weight as f32));
    }
}

pub(super) fn background(style: &mut NodeStyle, value: vm::ValueRef<'_>) {
    if let Some(color) = value.as_color() {
        style.background = color;
        if let Some(decoration) = &mut style.decoration {
            decoration.gradient = None;
        }
    } else if let Some(gradient) = value.as_gradient() {
        style.decoration.get_or_insert_default().gradient = Some(gradient_paint(gradient));
    }
}

fn gradient_paint(gradient: vm::GradientValue) -> Gradient {
    let stops = gradient.stops().iter().copied().collect();
    let color_space = GradientColorSpace::Linear;
    match gradient.kind {
        vm::GradientKind::Linear => Gradient::Linear {
            angle: gradient.angle,
            stops,
            color_space,
        },
        vm::GradientKind::Radial => Gradient::Radial {
            center: gradient.center,
            radius: [0.5; 2],
            stops,
            color_space,
        },
        vm::GradientKind::Conic => Gradient::Conic {
            center: gradient.center,
            start_angle: gradient.angle,
            stops,
            color_space,
        },
    }
}

pub(super) fn sprite(texture: fret_render::TextureId) -> NodeKind {
    NodeKind::Sprite {
        texture,
        uv: UvRect::FULL,
        nine_slice: None,
    }
}
