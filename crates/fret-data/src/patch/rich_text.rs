use std::sync::Arc;

use fret_core::text::{InlineBox, InlineBoxKind, RichText};
use fret_core::{NodeId, NodeKind, UiTree};
use smol_str::SmolStr;

use crate::UiValue;
use crate::expr::EvalError;
use crate::i18n::{LocalizedPart, Localizer};

const PLACEHOLDER: char = '\u{fffc}';

pub(crate) fn localized(
    host: &dyn Localizer,
    names: &[SmolStr],
    args: &[UiValue],
    parts: Vec<LocalizedPart>,
    limit: usize,
) -> Result<Option<UiValue>, EvalError> {
    let mut text = String::new();
    let mut alt = String::new();
    let mut inline = Vec::new();
    let mut used = vec![false; names.len()];
    for part in parts {
        match part {
            LocalizedPart::Text(part) => {
                if part.contains(PLACEHOLDER) {
                    return Ok(None);
                }
                text.push_str(&part);
                alt.push_str(&part);
            }
            LocalizedPart::Inline(name) => {
                let Some(index) = names.iter().position(|candidate| *candidate == name) else {
                    return Ok(None);
                };
                if std::mem::replace(&mut used[index], true) {
                    return Ok(None);
                }
                let Some(fields) = args[index].as_object() else {
                    return Ok(None);
                };
                let Some(action) = fields.get("@prompt").and_then(UiValue::as_str) else {
                    return Ok(None);
                };
                let Some(family) = fields.get("family").and_then(UiValue::as_str) else {
                    return Ok(None);
                };
                let Some(engaged) = fields.get("engaged").and_then(UiValue::as_bool) else {
                    return Ok(None);
                };
                let Some(prompt) = host.input_prompt(action, family, engaged) else {
                    return Ok(None);
                };
                let alt_text = fields
                    .get("alt")
                    .and_then(UiValue::as_str)
                    .unwrap_or(&prompt.alt);
                if alt_text.trim().is_empty()
                    || alt_text.contains(PLACEHOLDER)
                    || [prompt.width, prompt.height]
                        .iter()
                        .any(|v| !v.is_finite() || *v <= 0.0)
                {
                    return Ok(None);
                }
                inline.push(UiValue::List(Arc::from([
                    UiValue::U64(text.len() as u64),
                    UiValue::F64(f64::from(prompt.width)),
                    UiValue::F64(f64::from(prompt.height)),
                ])));
                text.push(PLACEHOLDER);
                alt.push_str(alt_text);
            }
        }
        if text.len() > limit || alt.len() > limit {
            return Err(EvalError::StringLimit);
        }
    }
    if used.contains(&false) {
        return Ok(None);
    }
    Ok(Some(UiValue::Object(Arc::new(
        [
            ("@rich-text".into(), text.into()),
            ("alt".into(), alt.into()),
            ("boxes".into(), UiValue::List(inline.into())),
        ]
        .into(),
    ))))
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
        if !text.get(index..)?.starts_with(PLACEHOLDER)
            || [width, height].iter().any(|v| !v.is_finite() || *v <= 0.0)
        {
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
            kind: InlineBoxKind::InFlow,
            index,
            width,
            height,
            baseline: None,
            vertical_align: Default::default(),
        });
    }
    (text.matches(PLACEHOLDER).count() == boxes.len()).then(|| {
        (
            RichText {
                text: text.into(),
                spans: Vec::new(),
                inline_boxes,
            },
            alt,
        )
    })
}
