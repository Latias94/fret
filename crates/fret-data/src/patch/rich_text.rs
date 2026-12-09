use std::sync::Arc;

use fret_core::layout::Length;
use fret_core::text::{FontWeight, InlineBox, RichText, RichToken, TextSpan};
use fret_core::{NodeId, NodeKind, UiTree};
use smol_str::SmolStr;

use crate::expr::EvalError;
use crate::i18n::{LocalizedPart, Localizer};
#[cfg(feature = "source")]
use crate::value::ValueKind;
use crate::value::{UiObject, UiValue};

const PLACEHOLDER: char = RichToken::PLACEHOLDER;
const WORD_JOINER: &str = "\u{2060}";

#[derive(Clone, Copy, Debug)]
pub(crate) enum SpanStyle {
    Color,
    Weight,
    Size,
    Underline,
    Strikethrough,
    Overline,
    Link,
}

impl SpanStyle {
    pub(crate) fn named(name: &str) -> Option<Self> {
        Some(match name {
            "color" => Self::Color,
            "weight" => Self::Weight,
            "size" => Self::Size,
            "underline" => Self::Underline,
            "strikethrough" => Self::Strikethrough,
            "overline" => Self::Overline,
            "link" => Self::Link,
            _ => return None,
        })
    }

    #[cfg(feature = "source")]
    pub(crate) fn accepts(self, kind: ValueKind) -> bool {
        match self {
            Self::Color => kind == ValueKind::Color,
            Self::Weight => matches!(kind, ValueKind::I64 | ValueKind::F64),
            Self::Size => matches!(kind, ValueKind::Length | ValueKind::I64 | ValueKind::F64),
            Self::Underline | Self::Strikethrough | Self::Overline => kind == ValueKind::Bool,
            Self::Link => kind == ValueKind::Str,
        }
    }

    pub(crate) fn apply(self, span: &mut TextSpan, value: &UiValue) -> Option<()> {
        match self {
            Self::Color => {
                let color = value.as_color()?;
                if !color.to_array().into_iter().all(f32::is_finite) {
                    return None;
                }
                span.color = Some(color);
            }
            Self::Weight => span.weight = Some(FontWeight::new(number(value)?)),
            Self::Size => {
                let size = match value {
                    UiValue::Length(Length::Px(size)) => *size,
                    _ => number(value)?,
                };
                if !size.is_finite() || size <= 0.0 {
                    return None;
                }
                span.size = Some(size);
            }
            Self::Underline => span.underline = value.as_bool()?,
            Self::Strikethrough => span.strikethrough = value.as_bool()?,
            Self::Overline => span.overline = value.as_bool()?,
            Self::Link => {
                let link = value.as_str()?;
                if link.trim().is_empty()
                    || link.contains([RichToken::PLACEHOLDER, RichToken::JOINER])
                {
                    return None;
                }
                span.link_id = Some(link.into());
            }
        }
        Some(())
    }
}

fn number(value: &UiValue) -> Option<f32> {
    let value = match value {
        UiValue::I64(value) => *value as f32,
        UiValue::F64(value) => *value as f32,
        _ => return None,
    };
    value.is_finite().then_some(value)
}

fn read_style(value: &UiValue) -> Option<TextSpan> {
    let mut span = TextSpan::default();
    for (name, value) in value.as_object()? {
        SpanStyle::named(name)?.apply(&mut span, value)?;
    }
    Some(span)
}

pub(crate) fn span(values: &[UiValue]) -> Result<UiValue, EvalError> {
    let [text, style @ ..] = values else {
        return Err(EvalError::InvalidOperand);
    };
    if text.as_str().is_none_or(|text| text.contains(PLACEHOLDER)) {
        return Err(EvalError::InvalidOperand);
    }
    let mut fields = UiObject::from([("@span".into(), text.clone())]);
    match style {
        [] => {}
        [style] if read_style(style).is_some() => {
            fields.insert("style".into(), style.clone());
        }
        _ => return Err(EvalError::InvalidOperand),
    }
    Ok(UiValue::Object(Arc::new(fields)))
}

#[derive(Default)]
struct Projection {
    text: String,
    alt: String,
    boxes: Vec<UiValue>,
    spans: Vec<UiValue>,
    prompt_end: usize,
}

impl Projection {
    fn append(&mut self, text: &str, alt: &str, limit: usize) -> Result<(), EvalError> {
        if text.len() > limit.saturating_sub(self.text.len())
            || alt.len() > limit.saturating_sub(self.alt.len())
        {
            return Err(EvalError::StringLimit);
        }
        self.text.push_str(text);
        self.alt.push_str(alt);
        Ok(())
    }

    fn push_text(&mut self, text: &str, limit: usize) -> Result<bool, EvalError> {
        if text.contains(PLACEHOLDER) {
            return Ok(false);
        }
        self.append(text, text, limit)?;
        Ok(true)
    }

    fn push_span(&mut self, fields: &UiObject, limit: usize) -> Result<bool, EvalError> {
        let Some(text) = fields.get("@span").and_then(UiValue::as_str) else {
            return Ok(false);
        };
        let style = fields.get("style");
        if style.is_some_and(|style| read_style(style).is_none()) {
            return Ok(false);
        }
        let start = self.text.len();
        if !self.push_text(text, limit)? {
            return Ok(false);
        }
        if let Some(style) = style
            && !text.is_empty()
        {
            self.spans.push(UiValue::List(Arc::from([
                UiValue::U64(start as u64),
                UiValue::U64(self.text.len() as u64),
                style.clone(),
            ])));
        }
        Ok(true)
    }

    fn push_prompt(
        &mut self,
        host: Option<&dyn Localizer>,
        fields: &UiObject,
        limit: usize,
    ) -> Result<bool, EvalError> {
        let (Some(host), Some(action), Some(family), Some(engaged)) = (
            host,
            fields.get("@prompt").and_then(UiValue::as_str),
            fields.get("family").and_then(UiValue::as_str),
            fields.get("engaged").and_then(UiValue::as_bool),
        ) else {
            return Ok(false);
        };
        let Some(prompt) = host.input_prompt(action, family, engaged) else {
            return Ok(false);
        };
        let alt = fields
            .get("alt")
            .and_then(UiValue::as_str)
            .unwrap_or(&prompt.alt);
        let Some(token) = RichToken::new(
            self.boxes.len() as u64,
            [prompt.width, prompt.height],
            alt.into(),
        ) else {
            return Ok(false);
        };
        self.join_combo(limit)?;
        let index = self.text.len();
        self.append(PLACEHOLDER.encode_utf8(&mut [0; 4]), token.alt(), limit)?;
        self.prompt_end = self.text.len();
        let inline = token.inline_box(index);
        self.boxes.push(UiValue::List(Arc::from([
            UiValue::U64(inline.index as u64),
            UiValue::F64(f64::from(inline.width)),
            UiValue::F64(f64::from(inline.height)),
        ])));
        Ok(true)
    }

    fn join_combo(&mut self, limit: usize) -> Result<(), EvalError> {
        let connector = &self.text[self.prompt_end..];
        let last_span_end = self
            .spans
            .last()
            .and_then(UiValue::as_list)
            .and_then(|span| span[1].as_u64())
            .unwrap_or(0);
        if self.prompt_end == 0
            || last_span_end > self.prompt_end as u64
            || !(connector.is_empty() || matches!(connector.trim_matches(' '), "+" | "＋"))
        {
            return Ok(());
        }
        let added = (connector.chars().count() + 1).saturating_mul(WORD_JOINER.len());
        if added > limit.saturating_sub(self.text.len()) {
            return Err(EvalError::StringLimit);
        }
        let connector = SmolStr::new(connector);
        self.text.truncate(self.prompt_end);
        for ch in connector.chars() {
            self.text.push_str(WORD_JOINER);
            self.text.push(ch);
        }
        self.text.push_str(WORD_JOINER);
        Ok(())
    }

    fn push_rich(
        &mut self,
        value: &UiValue,
        fields: &UiObject,
        limit: usize,
    ) -> Result<bool, EvalError> {
        let Some((rich, alt)) = read(value) else {
            return Ok(false);
        };
        let start = self.text.len() as u64;
        self.append(&rich.text, alt, limit)?;
        self.boxes.extend(rich.inline_boxes.into_iter().map(|item| {
            UiValue::List(Arc::from([
                UiValue::U64(start + item.index as u64),
                UiValue::F64(f64::from(item.width)),
                UiValue::F64(f64::from(item.height)),
            ]))
        }));
        if let Some(spans) = fields.get("spans").and_then(UiValue::as_list) {
            for (span, source) in rich.spans.into_iter().zip(spans) {
                let [_, _, style] = source.as_list().ok_or(EvalError::InvalidOperand)? else {
                    return Err(EvalError::InvalidOperand);
                };
                self.spans.push(UiValue::List(Arc::from([
                    UiValue::U64(start + span.range.start as u64),
                    UiValue::U64(start + span.range.end as u64),
                    style.clone(),
                ])));
            }
        }
        Ok(true)
    }

    fn finish(self) -> UiValue {
        let mut fields = UiObject::from([
            ("@rich-text".into(), self.text.into()),
            ("alt".into(), self.alt.into()),
            ("boxes".into(), UiValue::List(self.boxes.into())),
        ]);
        if !self.spans.is_empty() {
            fields.insert("spans".into(), UiValue::List(self.spans.into()));
        }
        UiValue::Object(Arc::new(fields))
    }
}

fn valid_geometry(width: f32, height: f32) -> bool {
    [width, height]
        .into_iter()
        .all(|value| value.is_finite() && value > 0.0)
}

/// Projects authored spans and inline prompts in list order.
pub(crate) fn structured(
    host: Option<&dyn Localizer>,
    values: &[UiValue],
    limit: usize,
) -> Result<Option<UiValue>, EvalError> {
    let mut projection = Projection::default();
    for value in values {
        let valid = match value {
            UiValue::Str(text) => projection.push_text(text, limit)?,
            UiValue::Object(fields) if fields.contains_key("@span") => {
                projection.push_span(fields, limit)?
            }
            UiValue::Object(fields) if fields.contains_key("@rich-text") => {
                projection.push_rich(value, fields, limit)?
            }
            UiValue::Object(fields) => projection.push_prompt(host, fields, limit)?,
            _ => false,
        };
        if !valid {
            return Ok(None);
        }
    }
    Ok(Some(projection.finish()))
}

pub(crate) fn localized(
    host: &dyn Localizer,
    names: &[SmolStr],
    args: &[UiValue],
    parts: Vec<LocalizedPart>,
    limit: usize,
) -> Result<Option<UiValue>, EvalError> {
    let mut projection = Projection::default();
    let mut used = vec![false; names.len()];
    for part in parts {
        let valid = match part {
            LocalizedPart::Text(part) => projection.push_text(&part, limit)?,
            LocalizedPart::Inline(name) => {
                let Some(index) = names.iter().position(|candidate| *candidate == name) else {
                    return Ok(None);
                };
                if std::mem::replace(&mut used[index], true) {
                    return Ok(None);
                }
                let Some(fields) = args.get(index).and_then(UiValue::as_object) else {
                    return Ok(None);
                };
                projection.push_prompt(Some(host), fields, limit)?
            }
        };
        if !valid {
            return Ok(None);
        }
    }
    if used.contains(&false) {
        return Ok(None);
    }
    Ok(Some(projection.finish()))
}

pub(super) fn apply(tree: &mut UiTree, id: NodeId, value: &UiValue) -> bool {
    let rich = read(value);
    let (kind, alt) = if let Some((rich, alt)) = rich {
        (NodeKind::RichText(Arc::new(rich)), Some(SmolStr::new(alt)))
    } else {
        let text: SmolStr = value.as_str().unwrap_or("").replace(PLACEHOLDER, "").into();
        (
            NodeKind::RichText(Arc::new(RichText {
                text,
                spans: Vec::new(),
                inline_boxes: Vec::new(),
            })),
            None,
        )
    };
    let changed = tree.kind(id) != Some(&kind);
    let Ok(mut node) = tree.node_mut(id) else {
        return false;
    };
    if changed && node.set_kind(kind).is_err() {
        return false;
    }
    node.set_inline_text_alt(alt).unwrap_or(false) || changed
}

fn read(value: &UiValue) -> Option<(RichText, &str)> {
    let fields = value.as_object()?;
    let text = fields.get("@rich-text")?.as_str()?;
    let alt = fields.get("alt")?.as_str()?.trim_matches(PLACEHOLDER);
    if alt.contains(PLACEHOLDER) {
        return None;
    }
    let boxes = fields.get("boxes")?.as_list()?;
    let mut inline_boxes = Vec::with_capacity(boxes.len());
    for (id, item) in boxes.iter().enumerate() {
        let [index, width, height] = item.as_list()? else {
            return None;
        };
        let index = usize::try_from(index.as_u64()?).ok()?;
        let width = width.as_f64()? as f32;
        let height = height.as_f64()? as f32;
        if !text.get(index..)?.starts_with(PLACEHOLDER) || !valid_geometry(width, height) {
            return None;
        }
        if inline_boxes
            .last()
            .is_some_and(|item: &InlineBox| item.index >= index)
        {
            return None;
        }
        inline_boxes.push(InlineBox {
            id: id as u64,
            index,
            width,
            height,
            baseline: None,
            vertical_align: Default::default(),
        });
    }
    if text.matches(PLACEHOLDER).count() != boxes.len() {
        return None;
    }
    let mut spans = Vec::<TextSpan>::new();
    if let Some(items) = fields.get("spans") {
        for item in items.as_list()? {
            let [start, end, style] = item.as_list()? else {
                return None;
            };
            let start = usize::try_from(start.as_u64()?).ok()?;
            let end = usize::try_from(end.as_u64()?).ok()?;
            if start >= end
                || spans.last().is_some_and(|span| span.range.end > start)
                || text.get(start..end)?.contains(PLACEHOLDER)
            {
                return None;
            }
            let mut span = read_style(style)?;
            span.range = start..end;
            spans.push(span);
        }
    }
    Some((
        RichText {
            text: text.into(),
            spans,
            inline_boxes,
        },
        alt,
    ))
}

pub(crate) fn valid_structured(value: &UiValue) -> bool {
    read(value).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{InputPrompt, L10nRequest};
    use fret_core::layout::Direction;

    struct Prompt;

    impl Localizer for Prompt {
        fn revision(&self) -> u64 {
            0
        }

        fn locale(&self) -> &str {
            "en"
        }

        fn direction(&self) -> Direction {
            Direction::Ltr
        }

        fn format(&self, _: &L10nRequest<'_>, _: &mut String) -> bool {
            false
        }

        fn input_prompt(&self, _: &str, _: &str, _: bool) -> Option<InputPrompt> {
            Some(InputPrompt {
                width: 20.0,
                height: 10.0,
                alt: "Cross".into(),
            })
        }
    }

    #[test]
    fn projections_share_the_cumulative_alt_byte_limit() {
        let prompt = UiValue::Object(Arc::new(UiObject::from([
            ("@prompt".into(), "cast".into()),
            ("family".into(), "playstation".into()),
            ("engaged".into(), false.into()),
        ])));
        let span = span(&["é".into()]).unwrap();
        let values = [span, prompt];
        let names = [SmolStr::new("key")];
        let parts = || {
            vec![
                LocalizedPart::Text("é".into()),
                LocalizedPart::Inline("key".into()),
            ]
        };

        assert_eq!(
            structured(Some(&Prompt), &values, 6),
            Err(EvalError::StringLimit)
        );
        assert_eq!(
            localized(&Prompt, &names, &values[1..], parts(), 6),
            Err(EvalError::StringLimit)
        );
        let rich = structured(Some(&Prompt), &values, 7).unwrap().unwrap();
        assert_eq!(read(&rich).unwrap().1, "éCross");
        assert_eq!(
            localized(&Prompt, &names, &values[1..], parts(), 7),
            Ok(Some(rich))
        );
    }
}
