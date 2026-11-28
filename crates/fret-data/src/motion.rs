//! Lowering for literal cue and motion declarations.

use crate::blueprint::{
    BlueprintEntry, BlueprintError, BlueprintNode, PropExpr, UiBlueprint, invalid,
};
use crate::value::UiValue;
use fret_core::behaviors::{Animation, Curve, KeyframeTrack, MotionProperty, TransitionSpec};
use fret_core::input::{CueId, CueSpec, CueTrigger, HapticKind};
use fret_core::layout::Length;
use fret_core::{NodeId, NodeStyle, UiTree};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::sync::Arc;

type Result<T> = std::result::Result<T, BlueprintError>;
pub(crate) type Keyframes = FxHashMap<SmolStr, Vec<KeyframeTrack>>;
pub(crate) const TRANSFORM_PROPERTIES: [(&str, MotionProperty); 5] = [
    ("translate-x", MotionProperty::TranslateX),
    ("translate-y", MotionProperty::TranslateY),
    ("scale-x", MotionProperty::ScaleX),
    ("scale-y", MotionProperty::ScaleY),
    ("rotation", MotionProperty::Rotation),
];

pub(crate) fn keyframes(source: &UiBlueprint) -> Result<Keyframes> {
    let mut names = Keyframes::default();
    for node in source.declarations("keyframes") {
        let name = source.qualified(node)?;
        let mut tracks: Vec<KeyframeTrack> = Vec::new();
        let mut offsets = Vec::new();
        for frame in &node.children {
            let entry = frame.require_arg(0)?;
            let offset = number(entry).filter(|offset| (0.0..=1.0).contains(offset));
            let offset =
                offset.ok_or_else(|| invalid(entry.span, "expected an offset in 0..=1"))?;
            if frame.tag != "at" || frame.entries.len() != 1 || frame.children.is_empty() {
                return Err(invalid(
                    frame.span,
                    "expected `at <offset>` with a property block",
                ));
            }
            if offsets.contains(&offset) {
                return Err(invalid(entry.span, "duplicate keyframe offset"));
            }
            offsets.push(offset);
            for child in &frame.children {
                let property = property(&child.tag, child)?;
                let entry = child.require_arg(0)?;
                if child.entries.len() != 1 || !child.children.is_empty() {
                    return Err(invalid(child.span, "expected one keyframe property value"));
                }
                use MotionProperty::*;
                let value = match (property, &entry.value) {
                    (
                        Background | BorderColor | TextColor | Tint,
                        PropExpr::Literal(UiValue::Color(color)),
                    ) => UiValue::Color(*color),
                    (Background | BorderColor | TextColor | Tint, _) => {
                        return Err(invalid(entry.span, "expected a keyframe color"));
                    }
                    (
                        TranslateX | TranslateY,
                        PropExpr::Literal(UiValue::Length(Length::Px(value))),
                    ) if value.is_finite() => UiValue::F64((*value).into()),
                    _ => number(entry)
                        .map(|value| UiValue::F64(value.into()))
                        .ok_or_else(|| invalid(entry.span, "expected a finite keyframe number"))?,
                };
                if let Some(track) = tracks.iter_mut().find(|track| track.property == property) {
                    if track.frames.last().is_some_and(|&(at, _)| at == offset) {
                        return Err(invalid(child.span, "duplicate keyframe property"));
                    }
                    track.frames.push((offset, value));
                } else {
                    tracks.push(KeyframeTrack {
                        property,
                        frames: vec![(offset, value)],
                    });
                }
            }
        }
        if tracks.is_empty() {
            return Err(invalid(
                node.span,
                "keyframes require at least one property",
            ));
        }
        for track in &mut tracks {
            track.frames.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        tracks.sort_unstable_by_key(|track| track.property as u8);
        if names.insert(name.into(), tracks).is_some() {
            return Err(invalid(node.span, "duplicate keyframes name"));
        }
    }
    Ok(names)
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Effect {
    Cue(CueTrigger, Option<CueSpec>),
    Transition(MotionProperty, TransitionSpec),
    Animation(Option<Arc<Animation>>),
}
impl Effect {
    pub(crate) fn style(
        node: &BlueprintNode,
        source: &UiBlueprint,
        keyframes: &Keyframes,
    ) -> Result<Option<Self>> {
        let tag = node.tag.as_str();
        let effect = match tag {
            "transition" | "animation" => {
                let first = node.require_arg(0)?;
                if !node.children.is_empty()
                    || node.entries.iter().any(|entry| {
                        entry.name.as_deref().is_some_and(|name| {
                            !matches!(name, "duration" | "curve")
                                && !(tag == "animation" && matches!(name, "loop" | "essential"))
                        })
                    })
                {
                    return Err(invalid(node.span, "unexpected motion parameter"));
                }
                if tag == "transition" {
                    let property = property(node.name()?, node)?;
                    let (duration, curve) = timing(node)?;
                    Self::Transition(property, TransitionSpec { duration, curve })
                } else if first.value == PropExpr::Literal(UiValue::Null) && node.entries.len() == 1
                {
                    Self::Animation(None)
                } else {
                    let name = source.canonical_name(first.span.file_id, node.name()?);
                    let tracks = keyframes.get(name.as_ref()).ok_or_else(|| {
                        invalid(first.span, format!("unknown keyframes `{name}`"))
                    })?;
                    let (duration, curve) = timing(node)?;
                    if duration == 0.0 {
                        return Err(invalid(node.span, "animation duration must be positive"));
                    }
                    Self::Animation(Some(Arc::new(Animation {
                        duration,
                        curve,
                        looping: flag(node.prop("loop"))?,
                        essential: flag(node.prop("essential"))?,
                        tracks: tracks.clone(),
                    })))
                }
            }
            cue if cue.starts_with("cue-") => {
                let first = node.require_arg(0)?;
                if node.arg(1).is_some()
                    || node
                        .entries
                        .iter()
                        .any(|entry| entry.name.as_deref().is_some_and(|name| name != "haptic"))
                    || !node.children.is_empty()
                {
                    return Err(invalid(node.span, "expected a cue URI and optional haptic"));
                }
                Self::cue(cue, first, node.prop("haptic"))?
            }
            _ => return Ok(None),
        };
        Ok(Some(effect))
    }

    pub(crate) fn cue(
        name: &str,
        entry: &BlueprintEntry,
        haptic: Option<&BlueprintEntry>,
    ) -> Result<Self> {
        let trigger = match name {
            "cue-hover" => CueTrigger::Hover,
            "cue-focus" => CueTrigger::Focus,
            "cue-click" => CueTrigger::Click,
            "cue-disabled" => CueTrigger::Disabled,
            _ => return Err(invalid(entry.span, format!("unknown cue `{name}`"))),
        };
        let haptic = if let Some(entry) = haptic {
            match entry.as_str() {
                Some("none") => HapticKind::None,
                Some("light") => HapticKind::Light,
                Some("medium") => HapticKind::Medium,
                Some("heavy") => HapticKind::Heavy,
                _ => {
                    return Err(invalid(
                        entry.span,
                        "expected none, light, medium, or heavy",
                    ));
                }
            }
        } else {
            HapticKind::None
        };
        let cue = match &entry.value {
            PropExpr::Asset(uri) => Some(CueSpec {
                cue: CueId(uri.as_str().into()),
                haptic,
            }),
            PropExpr::Literal(UiValue::Null) => None,
            _ => return Err(invalid(entry.span, "expected a literal cue URI or #null")),
        };
        Ok(Self::Cue(trigger, cue))
    }
}

fn property(name: &str, node: &BlueprintNode) -> Result<MotionProperty> {
    MotionProperty::from_name(name)
        .ok_or_else(|| invalid(node.span, format!("unsupported motion property `{name}`")))
}

fn number(entry: &BlueprintEntry) -> Option<f32> {
    match entry.value {
        PropExpr::Literal(UiValue::I64(value)) => Some(value as f32),
        PropExpr::Literal(UiValue::F64(value)) => Some(value as f32).filter(|v| v.is_finite()),
        _ => None,
    }
}

fn flag(entry: Option<&BlueprintEntry>) -> Result<bool> {
    match entry {
        None => Ok(false),
        Some(BlueprintEntry {
            value: PropExpr::Literal(UiValue::Bool(value)),
            ..
        }) => Ok(*value),
        Some(entry) => Err(invalid(entry.span, "expected a boolean")),
    }
}

fn timing(node: &BlueprintNode) -> Result<(f32, Curve)> {
    let mut args = node
        .entries
        .iter()
        .filter(|entry| entry.name.is_none())
        .skip(1);
    let duration = node
        .prop("duration")
        .or_else(|| args.next())
        .ok_or_else(|| invalid(node.span, "expected a motion duration"))?;
    let seconds = number(duration)
        .filter(|ms| *ms >= 0.0)
        .ok_or_else(|| invalid(duration.span, "expected a finite, non-negative duration"))?
        / 1000.0;
    let Some(curve) = node.prop("curve").or_else(|| args.next()) else {
        return Ok((seconds, Curve::Linear));
    };
    let args: SmallVec<[_; 4]> = args.collect();
    let easing = match (curve.as_str(), args.as_slice()) {
        (Some("linear"), []) => Some(Curve::Linear),
        (Some("ease"), []) => Some(Curve::CubicBezier(0.25, 0.1, 0.25, 1.0)),
        (Some("ease-in"), []) => Some(Curve::CubicBezier(0.42, 0.0, 1.0, 1.0)),
        (Some("ease-out"), []) => Some(Curve::CubicBezier(0.0, 0.0, 0.58, 1.0)),
        (Some("ease-in-out"), []) => Some(Curve::CubicBezier(0.42, 0.0, 0.58, 1.0)),
        (Some("cubic-bezier"), [x1, y1, x2, y2]) => {
            let x = |entry| number(entry).filter(|n| (0.0..=1.0).contains(n));
            x(x1)
                .zip(number(y1))
                .zip(x(x2).zip(number(y2)))
                .map(|((x1, y1), (x2, y2))| Curve::CubicBezier(x1, y1, x2, y2))
        }
        (Some("spring"), [response, damping]) => number(response)
            .filter(|n| *n > 0.0)
            .zip(number(damping).filter(|n| *n >= 0.0))
            .map(|(response, damping)| Curve::Spring { response, damping }),
        (Some("steps"), [count, edge]) => match (&count.value, edge.as_str()) {
            (PropExpr::Literal(UiValue::I64(count)), Some(edge @ ("start" | "end"))) => {
                u16::try_from(*count)
                    .ok()
                    .filter(|n| *n != 0)
                    .map(|n| Curve::Steps(n, edge == "start"))
            }
            _ => None,
        },
        _ => None,
    }
    .ok_or_else(|| invalid(curve.span, "invalid motion curve or parameters"))?;
    Ok((seconds, easing))
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Effects {
    transitions: SmallVec<[(MotionProperty, TransitionSpec); 2]>,
    cues: SmallVec<[(CueTrigger, Option<CueSpec>); 1]>,
    pub(crate) animation: Option<Arc<Animation>>,
}
impl Effects {
    pub(crate) fn collect<'a>(effects: impl Iterator<Item = &'a Effect>) -> Self {
        let mut result = Self::default();
        for effect in effects {
            match effect {
                Effect::Transition(property, spec) => {
                    result.transitions.retain(|(p, _)| p != property);
                    if spec.duration > 0.0 {
                        result.transitions.push((*property, *spec));
                    }
                }
                Effect::Cue(trigger, cue) => {
                    result.cues.retain(|(t, _)| t != trigger);
                    result.cues.push((*trigger, cue.clone()));
                }
                Effect::Animation(animation) => result.animation.clone_from(animation),
            }
        }
        if let Some(animation) = &result.animation {
            result.transitions.retain(|(property, _)| {
                !animation
                    .tracks
                    .iter()
                    .any(|track| track.property == *property)
            });
        }
        result
            .transitions
            .sort_unstable_by_key(|(property, _)| *property as u8);
        result
            .cues
            .sort_unstable_by_key(|(trigger, _)| *trigger as u8);
        result
    }

    pub(crate) fn set_transitions(&self, tree: &mut UiTree, id: NodeId, old: &Self) {
        if self.transitions != old.transitions {
            tree.set_transitions(id, &self.transitions);
        }
    }

    pub(crate) fn set_cues(&self, tree: &mut UiTree, id: NodeId, old: &Self) {
        for &(trigger, _) in &old.cues {
            if !self.cues.iter().any(|(t, _)| *t == trigger) {
                tree.set_cue(id, trigger, None);
            }
        }
        for (trigger, cue) in &self.cues {
            if !old
                .cues
                .iter()
                .any(|(t, previous)| t == trigger && previous == cue)
            {
                tree.set_cue(id, *trigger, cue.clone());
            }
        }
    }

    pub(crate) fn animates(&self, property: MotionProperty) -> bool {
        self.animation
            .as_ref()
            .is_some_and(|a| a.tracks.iter().any(|track| track.property == property))
    }

    pub(crate) fn animates_prop(&self, name: &str) -> bool {
        self.animation.is_some()
            && MotionProperty::from_name(name).is_some_and(|property| self.animates(property))
    }

    pub(crate) fn preserve_animation_style(&self, style: &mut NodeStyle, current: &NodeStyle) {
        use MotionProperty::*;
        for track in self.animation.iter().flat_map(|a| &a.tracks) {
            match track.property {
                Background => style.background = current.background,
                BorderColor => style.border_color = current.border_color,
                TextColor => style.text_color = current.text_color,
                Tint => style.tint = current.tint,
                Opacity => style.opacity = current.opacity,
                _ => {}
            }
        }
    }
}
