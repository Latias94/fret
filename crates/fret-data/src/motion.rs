//! Lowering for literal cue and motion declarations.

use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintNode as Node, Parsed as Result, PropExpr, SourceSpan,
    SpanCheck, UiBlueprint, fail, invalid, need,
};
use crate::macros::{accessors, data_records};
use crate::value::UiValue::{self, Bool, Color, F64, I64, Null};
use MotionProperty::*;
use PropExpr::{Asset, Literal};
use fret_core::behaviors::{
    Animation,
    Curve::{self, *},
    KeyframeTrack, MotionProperty, TransitionSpec,
};
use fret_core::input::{
    CueId, CueSpec,
    CueTrigger::{self, *},
    HapticKind,
};
use fret_core::layout::Length::Px;
use fret_core::{NodeId, NodeStyle, UiTree};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::{collections::BTreeMap, sync::Arc};

pub(crate) type Keyframes = FxHashMap<SmolStr, Vec<KeyframeTrack>>;
macro_rules! named_values {
    ($($vis:vis const $table:ident: $ty:ty = $($name:literal => $variant:ident),+;)+) => {
        $($vis const $table: &[(&str, $ty)] = &[$(($name, $variant)),+];)+
    };
}
named_values! {
    pub(crate) const TRANSFORM_PROPERTIES: MotionProperty = "translate-x" => TranslateX,
        "translate-y" => TranslateY, "scale-x" => ScaleX, "scale-y" => ScaleY, "rotation" => Rotation;
    const CUES: CueTrigger = "cue-hover" => Hover, "cue-focus" => Focus,
        "cue-click" => Click, "cue-disabled" => Disabled, "cue-value-change" => ValueChange,
        "cue-open" => Open, "cue-close" => Close, "cue-drag-start" => DragStart,
        "cue-drop" => Drop, "cue-boundary" => Boundary;
}

pub(crate) fn keyframes(source: &UiBlueprint) -> Result<Keyframes> {
    let mut names = Keyframes::default();
    for node in source.declarations("keyframes") {
        let name = source.qualified(node)?;
        let mut tracks = BTreeMap::<_, (MotionProperty, Vec<_>)>::new();
        let mut offsets = FxHashSet::default();
        for frame in &node.children {
            let entry = frame.require_arg(0)?;
            let offset = entry.need(unit_interval(entry), "expected an offset in 0..=1")?;
            let valid = frame.tag == "at" && frame.entries.len() == 1 && !frame.children.is_empty();
            frame
                .span
                .ensure(valid, "expected `at <offset>` with a property block")?;
            let unique = offsets.insert(offset.abs().to_bits());
            entry.span.ensure(unique, "duplicate keyframe offset")?;
            for node in &frame.children {
                let prop = property(&node.tag, node.span)?;
                let entry = node.require_arg(0)?;
                let valid = node.entries.len() == 1 && node.children.is_empty();
                node.span
                    .ensure(valid, "expected one keyframe property value")?;
                let (_, frames) = tracks.entry(prop as u8).or_insert((prop, Vec::new()));
                let unique = frames.last().is_none_or(|&(at, _)| at != offset);
                node.span.ensure(unique, "duplicate keyframe property")?;
                frames.push((offset, keyframe_value(prop, entry)?));
            }
        }
        node.span.ensure(
            !tracks.is_empty(),
            "keyframes require at least one property",
        )?;
        let tracks = tracks
            .into_values()
            .map(|(property, mut frames)| {
                frames.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                KeyframeTrack::new(property, frames)
                    .map_err(|error| crate::blueprint::invalid(node.span, error.to_string()))
            })
            .collect::<Result<_>>()?;
        let unique = names.insert(name.into(), tracks).is_none();
        node.span.ensure(unique, "duplicate keyframes name")?;
    }
    Ok(names)
}
data_records! {
    [Clone, PartialEq] pub(crate) enum Effect {
        Cue(CueTrigger, Option<CueSpec>), Transition(MotionProperty, TransitionSpec),
        Animation(Option<Arc<Animation>>),
    }
}
impl Effect {
    accessors! {
        pub(crate) fn style(node: &Node, source: &UiBlueprint, keyframes: &Keyframes) -> Result<Option<Self>> = {
            let tag = node.tag.as_str();
            let cue = tag.starts_with("cue-");
            let params: &[&str] = match tag {
                "transition" => &["duration", "curve"],
                "animation" => &["duration", "curve", "loop", "essential"],
                _ if cue => &["haptic"],
                _ => return Ok(None),
            };
            let first = node.require_arg(0)?;
            let names = node
                .entries
                .iter()
                .filter_map(|entry| entry.name.as_deref());
            let valid =
                node.children.is_empty() && names.into_iter().all(|name| params.contains(&name));
            if cue {
                node.span.ensure(valid && node.arg(1).is_none(), "expected a cue URI and optional haptic")?;
                return Self::cue(source, tag, first, node.prop("haptic")).map(Some);
            }
            node.span.ensure(valid, "unexpected motion parameter")?;
            if tag == "transition" {
                let property = property(first.require_text("expected a name")?, node.span)?;
                return Ok(Some(Self::Transition(property, timing(node)?)));
            }
            if first.value == Literal(Null) && node.entries.len() == 1 {
                return Ok(Some(Self::Animation(None)));
            }
            let name = source.canonical_name(first.span.file_id, first.require_text("expected a name")?);
            let tracks = keyframes.get(name.as_ref()).ok_or_else(|| invalid(first.span, format!("unknown keyframes `{name}`")))?;
            let TransitionSpec { duration, curve } = timing(node)?;
            node.span.ensure(duration > 0.0, "animation duration must be positive")?;
            Ok(Some(Self::Animation(Some(Arc::new(Animation {
                duration, curve, tracks: tracks.clone(),
                looping: flag(node.prop("loop"))?, essential: flag(node.prop("essential"))?,
            })))))
        };
        pub(crate) fn inline(source: &UiBlueprint, node: &Node, name: &str, entry: &Entry) -> Result<Option<Self>> = match name {
            "transition" | "animation" => fail(entry.span, "motion declarations belong in style blocks"),
            name if name.starts_with("cue-") => Self::cue(source, name, entry, node.prop("haptic")).map(Some),
            _ => Ok(None),
        };
    }
    fn cue(
        source: &UiBlueprint,
        name: &str,
        entry: &Entry,
        haptic: Option<&Entry>,
    ) -> Result<Self> {
        let &(_, trigger) = CUES
            .iter()
            .find(|&&(key, _)| key == name)
            .ok_or_else(|| invalid(entry.span, format!("unknown cue `{name}`")))?;
        let haptic = haptic.map_or(Ok(HapticKind::None), parse_haptic)?;
        let cue = match &entry.value {
            Asset(reference) => Some(CueSpec {
                cue: CueId(source.asset_uri(entry.span, reference)?.as_str().into()),
                haptic,
            }),
            Literal(Null) => None,
            _ => return fail(entry.span, "expected a literal cue URI or #null"),
        };
        Ok(Self::Cue(trigger, cue))
    }
}
accessors! {
    fn parse_haptic(entry: &Entry) -> Result<HapticKind> = Ok(match entry.as_str() {
        Some("none") => HapticKind::None, Some("light") => HapticKind::Light,
        Some("medium") => HapticKind::Medium, Some("heavy") => HapticKind::Heavy,
        _ => return fail(entry.span, "expected none, light, medium, or heavy"),
    });
    fn property(name: &str, span: SourceSpan) -> Result<MotionProperty> = MotionProperty::from_name(name)
        .ok_or_else(|| invalid(span, format!("unsupported motion property `{name}`")));
    fn number(entry: &Entry) -> Option<f32> = numeric(entry, false);
    fn unit_interval(entry: &Entry) -> Option<f32> = number(entry).filter(|value| (0.0..=1.0).contains(value));
    fn keyframe_value(property: MotionProperty, entry: &Entry) -> Result<UiValue> = {
        if matches!(property, Background | BorderColor | TextColor | Tint) {
            return entry.need(entry.literal().filter(|value| matches!(value, Color(_))), "expected a keyframe color");
        }
        let value = numeric(entry, matches!(property, TranslateX | TranslateY));
        entry.need(value, "expected a finite keyframe number").map(|value| F64(value.into()))
    };
    fn numeric(entry: &Entry, pixels: bool) -> Option<f32> = {
        let value = match entry.value {
            Literal(I64(value)) => value as f32,
            Literal(F64(value)) => value as f32,
            Literal(UiValue::Length(Px(value))) if pixels => value,
            _ => return None,
        };
        value.is_finite().then_some(value)
    };
    fn flag(entry: Option<&Entry>) -> Result<bool> = entry.map_or(Ok(false), |entry| match entry.value {
        Literal(Bool(value)) => Ok(value), _ => fail(entry.span, "expected a boolean"),
    });
    fn timing(node: &Node) -> Result<TransitionSpec> = {
        let mut args = node.args().skip(1);
        let duration = need(node.prop("duration").or_else(|| args.next()), node.span, "expected a motion duration")?;
        let ms = number(duration).filter(|ms| *ms >= 0.0);
        let duration = duration.need(ms, "expected a finite, non-negative duration")? / 1000.0;
        let curve = node.prop("curve").or_else(|| args.next()).map_or(Ok(Linear), |entry| {
            entry.need(easing(entry, args), "invalid motion curve or parameters")
        })?;
        Ok(TransitionSpec { duration, curve })
    };
}
fn easing<'a>(curve: &Entry, args: impl Iterator<Item = &'a Entry>) -> Option<Curve> {
    let args: SmallVec<[_; 4]> = args.collect();
    Some(match (curve.as_str()?, args.as_slice()) {
        ("linear", []) => Linear,
        ("ease", []) => CubicBezier(0.25, 0.1, 0.25, 1.0),
        ("ease-in", []) => CubicBezier(0.42, 0.0, 1.0, 1.0),
        ("ease-out", []) => CubicBezier(0.0, 0.0, 0.58, 1.0),
        ("ease-in-out", []) => CubicBezier(0.42, 0.0, 0.58, 1.0),
        ("cubic-bezier", [x1, y1, x2, y2]) => {
            let x1 = unit_interval(x1)?;
            let x2 = unit_interval(x2)?;
            CubicBezier(x1, number(y1)?, x2, number(y2)?)
        }
        ("spring", [response, damping]) => Spring {
            response: number(response).filter(|n| *n > 0.0)?,
            damping: number(damping).filter(|n| *n >= 0.0)?,
        },
        ("steps", [count, edge]) => {
            let Literal(I64(count @ 1..=65535)) = count.value else {
                return None;
            };
            let edge @ ("start" | "end") = edge.as_str()? else {
                return None;
            };
            Steps(count as u16, edge == "start")
        }
        _ => return None,
    })
}

data_records! {
    [Default, PartialEq] pub(crate) struct Effects {
        transitions: SmallVec<[(MotionProperty, TransitionSpec); 2]>,
        cues: [Option<Option<CueSpec>>; CUES.len()], pub(crate) animation: Option<Arc<Animation>>,
    }
}
impl Effects {
    pub(crate) fn apply(&mut self, effect: &Effect) {
        match effect {
            Effect::Transition(property, spec) => {
                self.transitions.retain(|(p, _)| p != property);
                self.transitions.push((*property, *spec));
            }
            Effect::Cue(trigger, cue) => self.cues[*trigger as usize] = Some(cue.clone()),
            Effect::Animation(animation) => self.animation.clone_from(animation),
        }
    }
    pub(crate) fn finish(&mut self) {
        let animation = self.animation.as_deref();
        self.transitions
            .retain(|(prop, spec)| spec.duration > 0.0 && !animates(animation, *prop));
        self.transitions.sort_unstable_by_key(|(p, _)| *p as u8);
    }
    accessors! {
        pub(crate) fn set_transitions(&self, tree: &mut UiTree, id: NodeId, old: &Self) -> () = {
            if self.transitions != old.transitions { tree.set_transitions(id, &self.transitions); }
        };
        pub(crate) fn animates(&self, property: MotionProperty) -> bool = animates(self.animation.as_deref(), property);
    }

    pub(crate) fn set_cues(&self, tree: &mut UiTree, id: NodeId, old: &Self) {
        for &(_, trigger) in CUES {
            let index = trigger as usize;
            if self.cues[index] != old.cues[index] {
                tree.set_cue(id, trigger, self.cues[index].clone().flatten());
            }
        }
    }
    pub(crate) fn preserve_animation_style(&self, style: &mut NodeStyle, current: &NodeStyle) {
        for track in self.animation.iter().flat_map(|a| &a.tracks) {
            match track.property() {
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
accessors! {
    fn animates(animation: Option<&Animation>, property: MotionProperty) -> bool =
        animation.is_some_and(|animation| animation.tracks.iter().any(|track| track.property() == property));
}
