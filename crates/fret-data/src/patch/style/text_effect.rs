use fret_core::text::TextEffect;
use fret_core::{NodeId, NodeKind, UiTree};
use smallvec::SmallVec;

use crate::UiValue;

pub(super) fn parse(value: &UiValue) -> Option<Option<TextEffect>> {
    if *value == UiValue::Null {
        return Some(None);
    }
    parse_str(value.as_str()?)
}

pub(crate) fn parse_str(source: &str) -> Option<Option<TextEffect>> {
    let source = source.trim();
    if source == "none" {
        return Some(None);
    }
    let (name, arguments) = source.strip_suffix(')')?.split_once('(')?;
    let mut numbers = SmallVec::<[f32; 3]>::new();
    for argument in arguments.split(',') {
        let number = argument.trim().parse::<f32>().ok()?;
        if !number.is_finite() || numbers.len() == 3 {
            return None;
        }
        numbers.push(number);
    }
    use TextEffect::*;
    Some(Some(match (name, numbers.as_slice()) {
        ("wave", &[amplitude, frequency, speed]) => Wave {
            amplitude,
            frequency,
            speed,
        },
        ("shake", &[amplitude, frequency, speed]) => Shake {
            amplitude,
            frequency,
            speed,
        },
        ("shake", &[amplitude, speed]) => Shake {
            amplitude,
            frequency: 0.0,
            speed,
        },
        ("pulse", &[min_alpha, speed]) if (0.0..=1.0).contains(&min_alpha) => {
            Pulse { min_alpha, speed }
        }
        ("fade", &[speed, span_chars]) if span_chars > 0.0 => Fade { speed, span_chars },
        ("rainbow", &[speed, frequency]) => Rainbow { speed, frequency },
        ("rainbow", &[speed]) => Rainbow {
            speed,
            frequency: 0.1,
        },
        ("jitter", &[amplitude, rate_hz]) if rate_hz >= 0.0 => Jitter { amplitude, rate_hz },
        _ => return None,
    }))
}

pub(super) fn patch(tree: &mut UiTree, id: NodeId, value: &UiValue) -> bool {
    let Some(effect) = parse(value) else {
        return false;
    };
    if tree.kind(id).and_then(NodeKind::text_content).is_none() {
        return false;
    }
    let current = tree.text_style(id);
    if current.and_then(|style| style.text_effect) == effect {
        return false;
    }
    let mut style = current.cloned().unwrap_or_default();
    style.text_effect = effect;
    tree.node_mut(id)
        .and_then(|mut node| node.set_text_style(Some(style)))
        .is_ok()
}
