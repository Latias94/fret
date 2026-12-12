//! Projection of checked VM values into core text, ink, and texture payloads.

use std::sync::Arc;

use fret_core::{
    NodeId, NodeKind, NodeStyle, UiTree,
    text::{FontStyle, FontWeight, RichText, RichToken, TextSpan},
};
use fret_loader::schema::{FontNumericKeyword, FontStyleKeyword, rich_span_fields};
use fret_render::{
    BoxShadow, Gradient, GradientColorSpace, Icon, IconPath, IconStyle, Rect, StrokeLineCap,
    StrokeLineJoin,
};

use super::{BundleError, FretBundle, style::PixelUnits, tree_error, vm};

#[derive(Default)]
pub(super) struct InlineIcon {
    pub(super) path: Option<InlinePath>,
    pub(super) asset: Option<Icon>,
    pub(super) view_box: Option<Rect>,
    pub(super) stroke_width: Option<f32>,
    pub(super) even_odd: Option<bool>,
    pub(super) cap: Option<StrokeLineCap>,
    pub(super) join: Option<StrokeLineJoin>,
}

pub(super) enum InlinePath {
    Current,
    Updated(String),
}

impl InlineIcon {
    pub(super) fn has_icon(&self) -> bool {
        self.path.is_some() || self.asset.is_some()
    }

    pub(super) fn read_path(&mut self, path: Option<&str>, current: Option<&NodeKind>) {
        self.path = path.filter(|path| !path.is_empty()).map(|path| {
            if Self::current(current).is_some_and(|(_, previous)| previous.data == path) {
                InlinePath::Current
            } else {
                InlinePath::Updated(path.to_owned())
            }
        });
    }

    fn current(kind: Option<&NodeKind>) -> Option<(&Icon, &IconPath)> {
        let NodeKind::Icon(icon) = kind? else {
            return None;
        };
        let [path] = icon.paths() else {
            return None;
        };
        Some((icon, path))
    }

    pub(super) fn publish(self, tree: &mut UiTree, id: NodeId) -> Result<(), BundleError> {
        let Some(path) = self.path else {
            let Some(mut icon) = self.asset else {
                return Ok(());
            };
            if let Some(view_box) = self.view_box {
                let _ = icon.set_view_box(view_box);
            }
            if let Some(width) = self
                .stroke_width
                .filter(|width| width.is_finite() && *width >= 0.0)
            {
                let _ = icon.set_stroke_width(width);
            }
            if let Some(even_odd) = self.even_odd {
                let _ = icon.set_even_odd_fill(even_odd);
            }
            if let Some(cap) = self.cap {
                let _ = icon.set_stroke_line_cap(cap);
            }
            if let Some(join) = self.join {
                let _ = icon.set_stroke_line_join(join);
            }
            if let Some(NodeKind::Icon(existing)) = tree.kind(id)
                && (existing == &icon
                    || (existing.view_box() == icon.view_box() && existing.paths() == icon.paths()))
            {
                return Ok(());
            }
            return tree
                .node_mut(id)
                .map_err(tree_error)?
                .set_kind(NodeKind::Icon(icon))
                .map_err(tree_error);
        };
        let stroke = self
            .stroke_width
            .filter(|width| width.is_finite() && *width > 0.0);
        let (style, cap, join) = if let Some(width) = stroke {
            (
                IconStyle::Stroke { width },
                self.cap.unwrap_or_default(),
                self.join.unwrap_or_default(),
            )
        } else {
            let style = if self.even_odd.unwrap_or(false) {
                IconStyle::EvenOddFill
            } else {
                IconStyle::Fill
            };
            (style, StrokeLineCap::default(), StrokeLineJoin::default())
        };
        let view_box = self.view_box.unwrap_or(Icon::DEFAULT_VIEW_BOX);
        let data = match path {
            InlinePath::Current => {
                let Some((icon, path)) = Self::current(tree.kind(id)) else {
                    return Ok(());
                };
                if (path.style, path.line_cap, path.line_join) == (style, cap, join)
                    && icon.view_box() == view_box
                {
                    return Ok(());
                }
                path.data.as_ref().to_owned()
            }
            InlinePath::Updated(data) => data,
        };
        let icon = Icon::new([IconPath::new(data, style).with_stroke_style(cap, join)])
            .with_view_box(view_box);
        tree.node_mut(id)
            .map_err(tree_error)?
            .set_kind(NodeKind::Icon(icon))
            .map_err(tree_error)
    }
}

pub(super) fn box_shadow(
    value: vm::ValueRef<'_>,
    density: f32,
    root_font: f32,
    limit_dp: Option<f32>,
) -> Option<BoxShadow> {
    use fret_core::layout::Length;

    // The compiler lowers shadow records to six fields in lexical name order.
    let pixels = |slot| match value.field(slot)?.as_length()?.to_core(density)? {
        Length::Px(px) => Some(px),
        Length::Rem(rem) if limit_dp.is_none() => Some(rem * root_font),
        _ => None,
    };
    let mut shadow = BoxShadow {
        blur: pixels(0)?.max(0.0),
        color: value.field(1)?.as_color()?,
        inset: value.field(2)?.as_bool()?,
        offset: [pixels(3)?, pixels(4)?],
        spread: pixels(5)?,
    };
    if let Some(limit_dp) = limit_dp {
        let extent = 32.0 * density;
        shadow.blur = shadow.blur.min(limit_dp.min(64.0) * density);
        shadow.offset = shadow.offset.map(|px| px.clamp(-extent, extent));
        shadow.spread = shadow.spread.clamp(-extent, extent);
    }
    Some(shadow.sanitized())
}

pub(super) fn clip_path(value: vm::ValueRef<'_>, density: f32) -> Option<fret_core::ClipPath> {
    use fret_core::layout::Length;

    let mut points = [[Length::Auto; 2]; fret_render::MAX_CLIP_POLYGON_VERTICES];
    let points = points.get_mut(..value.len()?)?;
    for (index, point) in points.iter_mut().enumerate() {
        let pair = value.field(index)?;
        for (axis, coordinate) in point.iter_mut().enumerate() {
            *coordinate = pair.field(axis)?.as_length()?.to_core(density)?;
        }
    }
    fret_core::ClipPath::polygon(points)
}

pub(super) fn set_text(
    tree: &mut UiTree,
    node: NodeId,
    bundle: &FretBundle,
    value: vm::ValueRef<'_>,
    is_editor: bool,
    (previous_hash, projected_hash): (Option<u64>, &mut Option<u64>),
    units: PixelUnits,
) -> Result<(), BundleError> {
    if let Some(text) = value.as_text() {
        if is_editor || tree.text_edit(node).is_some() {
            if let Some(resolved) = text.resolve(tree, bundle.text_bytes()) {
                let (hash, next) = changed_editor_text(tree, node, resolved, previous_hash);
                if let Some(text) = next {
                    if set_editor_text(tree, node, text)? {
                        *projected_hash = Some(hash);
                    }
                } else {
                    *projected_hash = Some(hash);
                }
            }
            return Ok(());
        }
        let is_rich = matches!(tree.kind(node), Some(NodeKind::RichText(_)));
        if let Some(resolved) = text.resolve(tree, bundle.text_bytes()) {
            let hash = fret_loader::blake3_64(resolved.as_bytes());
            *projected_hash = Some(hash);
            if !is_rich && previous_hash == Some(hash) {
                return Ok(());
            }
        }
        if is_rich {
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
        && matches_rich(tree, bundle, current, spans(), units)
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
            styles.push(span_style(span, start..text.len(), tree, bundle, units));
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
    previous_hash: Option<u64>,
) -> (u64, Option<smol_str::SmolStr>) {
    let hash = fret_loader::blake3_64(text.as_bytes());
    if previous_hash == Some(hash) {
        return (hash, None);
    }
    let next = tree
        .text_content(node)
        .is_none_or(|current| current.as_str() != text)
        .then(|| text.into());
    (hash, next)
}

pub(super) fn set_editor_text(
    tree: &mut UiTree,
    node: NodeId,
    text: smol_str::SmolStr,
) -> Result<bool, BundleError> {
    if tree.text_edit(node).is_none() {
        tree.set_text_authoritative(node, text)
            .map_err(tree_error)?;
        return Ok(true);
    }
    // The editor owns its draft, including deferred commits and IME composition.
    let applied = tree
        .node_mut(node)
        .map_err(tree_error)?
        .apply_property("value", &fret_core::UiValue::from(text.as_str()));
    Ok(applied)
}

fn matches_rich<'a>(
    tree: &UiTree,
    bundle: &FretBundle,
    current: &RichText,
    spans: impl Iterator<Item = Option<vm::RichSpan<'a>>>,
    units: PixelUnits,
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
            || *old != span_style(span, range.clone(), tree, bundle, units)
        {
            return false;
        }
        end = range.end;
    }
    end == current.text.len()
}

fn span_style(
    span: vm::RichSpan<'_>,
    range: std::ops::Range<usize>,
    tree: &UiTree,
    bundle: &FretBundle,
    units: PixelUnits,
) -> TextSpan {
    let mut style = TextSpan {
        range,
        ..TextSpan::default()
    };
    for value in span.style.into_iter().flatten() {
        use rich_span_fields as fields;
        if value.len() == Some(fields::CANONICAL_LEN) {
            if let Some(color) = value.field(fields::COLOR).and_then(vm::ValueRef::as_color) {
                style.color = Some(color);
            }
            if let Some(family) = value
                .field(fields::FONT_FAMILY)
                .and_then(vm::ValueRef::as_text)
                .and_then(|text| text.resolve(tree, bundle.text_bytes()))
            {
                style.font_family = Some(family.into());
            }
            if let Some(numeric) = value
                .field(fields::FONT_NUMERIC)
                .and_then(vm::ValueRef::as_u64)
                .and_then(FontNumericKeyword::from_hash)
            {
                let tabular = u16::from(numeric == FontNumericKeyword::Tabular);
                style.font_features = Some(
                    [(*b"tnum", tabular), (*b"pnum", 1 - tabular)]
                        .into_iter()
                        .collect(),
                );
            }
            if let Some(size) = value
                .field(fields::FONT_SIZE)
                .and_then(vm::ValueRef::as_length)
                .and_then(|length| units.for_font().pixels(length))
            {
                style.size = Some(size.max(1.0));
            }
            if let Some(slant) = value
                .field(fields::FONT_STYLE)
                .and_then(vm::ValueRef::as_u64)
                .and_then(FontStyleKeyword::from_hash)
            {
                style.font_style = Some(match slant {
                    FontStyleKeyword::Normal => FontStyle::Normal,
                    FontStyleKeyword::Italic => FontStyle::Italic,
                });
            }
            if let Some(weight) = value.field(fields::FONT_WEIGHT).and_then(span_weight) {
                style.weight = Some(weight);
            }
            if let Some(spacing) = value
                .field(fields::LETTER_SPACING)
                .and_then(vm::ValueRef::as_length)
                .and_then(|length| units.for_font().pixels(length))
            {
                style.letter_spacing = Some(spacing);
            }
        } else if let Some(count) = value.len() {
            for field in (0..count).filter_map(|index| value.field(index)) {
                legacy_span_style(&mut style, field);
            }
        } else {
            legacy_span_style(&mut style, value);
        }
    }
    style
}

fn legacy_span_style(style: &mut TextSpan, value: vm::ValueRef<'_>) {
    if let Some(color) = value.as_color() {
        style.color = Some(color);
    } else if let Some(weight) = span_weight(value) {
        style.weight = Some(weight);
    }
}

fn span_weight(value: vm::ValueRef<'_>) -> Option<FontWeight> {
    let weight = value
        .as_i64()
        .filter(|weight| (1..=1000).contains(weight))?;
    Some(FontWeight::new(weight as f32))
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
