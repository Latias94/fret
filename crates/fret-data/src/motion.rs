//! Lowering for cues, timelines, and typed material motion.

use crate::asset::{AssetRef, ModuleNames};
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintNode as Node, ManifestEntry, Parsed as Result, PropExpr,
    SourceSpan, SpanCheck, UiBlueprint, fail, invalid, literal_string, need,
};
use crate::macros::{accessors, data_records};
use crate::sandbox::{Checked, Sandbox};
use crate::store::{BindingEffect, BindingExpr, DataStore, EffectRead};
use crate::value::UiValue::{self, Bool, Color, F64, I64, Null};
use MotionProperty::*;
use PropExpr::{Asset, Literal};
use fret_core::behaviors::{
    Animation, AnimationDirection, AnimationFill, AnimationIterations,
    AnimationMarker as TimelineMarker,
    Curve::{self, *},
    KeyframeTrack, MarkerEvent, MotionProperty, TransitionSpec,
};
use fret_core::input::{
    CueId, CueSpec,
    CueTrigger::{self, *},
    HapticKind,
};
use fret_core::layout::Length::Px;
use fret_core::{ActionId, NodeId, UiTree};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU32,
    sync::Arc,
};

pub(crate) mod choreography;
pub(crate) mod scrub;

pub(crate) const FOCUS_REQUEST: &str = "@focus-request";
const FINITE_MOTION_SECONDS: u64 = 60;
pub(crate) const FINITE_EXIT_SECONDS: u64 = 10;

pub(crate) struct Keyframes {
    names: ModuleNames,
    frames: FxHashMap<SmolStr, KeyframeDefinition>,
}

impl Keyframes {
    fn resolve(&self, source: &UiBlueprint, entry: &Entry) -> Result<&KeyframeDefinition> {
        let name = entry.require_text("expected a keyframes name")?;
        let key = self.names.resolve(source, &[], name, entry.span)?;
        entry.need(self.frames.get(key), "missing linked keyframes")
    }
}

#[derive(Debug)]
pub(crate) struct KeyframeDefinition {
    tracks: Arc<[AuthoredTrack]>,
    markers: Arc<[AuthoredMarker]>,
    style_writes: Arc<[SmolStr]>,
}

#[derive(Debug)]
struct AuthoredTrack {
    property: MotionProperty,
    frames: Vec<AuthoredStop>,
}

#[derive(Debug)]
struct AuthoredStop {
    offset: f32,
    entry: Entry,
    curve: Option<Curve>,
}

impl PartialEq for AuthoredTrack {
    fn eq(&self, other: &Self) -> bool {
        self.property == other.property
            && self
                .frames
                .iter()
                .map(|stop| (stop.offset, &stop.entry.value, stop.curve))
                .eq(other
                    .frames
                    .iter()
                    .map(|stop| (stop.offset, &stop.entry.value, stop.curve)))
    }
}

#[derive(Debug, Clone)]
struct AuthoredMarker {
    offset: f32,
    span: SourceSpan,
    event: AuthoredMarkerEvent,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AuthoredMarkerEvent {
    Cue(CueSpec),
    Emit(Arc<str>),
}

impl PartialEq for AuthoredMarker {
    fn eq(&self, other: &Self) -> bool {
        self.offset == other.offset && self.event == other.event
    }
}

pub(crate) enum MarkerDependency {
    Action(ManifestEntry),
    Asset(ManifestEntry),
}

pub(crate) fn marker_dependencies<'a>(
    source: &'a UiBlueprint,
    declaration: &'a Node,
) -> impl Iterator<Item = Result<MarkerDependency>> + 'a {
    declaration
        .children
        .iter()
        .flat_map(|frame| &frame.children)
        .filter_map(move |node| {
            parse_marker(source, node).transpose().map(|parsed| {
                parsed.map(|(event, span)| match event {
                    AuthoredMarkerEvent::Cue(cue) => MarkerDependency::Asset(ManifestEntry {
                        name: cue.cue.0,
                        span,
                        channel: None,
                        instance_local: false,
                        local_declaration: None,
                    }),
                    AuthoredMarkerEvent::Emit(name) => MarkerDependency::Action(ManifestEntry {
                        name: name.as_ref().into(),
                        span,
                        channel: None,
                        instance_local: false,
                        local_declaration: None,
                    }),
                })
            })
        })
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Timeline {
    animation: Arc<Animation>,
    tokens: Option<Arc<[AuthoredTrack]>>,
    markers: Arc<[AuthoredMarker]>,
    style_writes: Arc<[SmolStr]>,
    delay: Option<MotionInput>,
    restart: Option<MotionInput>,
    delay_limit_ms: f64,
    delay_ms: f64,
    restart_value: Option<UiValue>,
}

#[derive(Debug, Clone, PartialEq)]
enum MotionInput {
    Authored(Arc<Entry>),
    Bound(Arc<EffectRead>),
}

impl MotionInput {
    fn bind(
        &mut self,
        name: SmolStr,
        effect: BindingEffect,
        read: &mut impl FnMut(&Entry) -> Checked<BindingExpr>,
    ) -> Checked<()> {
        if let Self::Authored(entry) = self {
            *self = Self::Bound(Arc::new(EffectRead {
                name,
                expr: read(entry)?,
                effect,
            }));
        }
        Ok(())
    }

    fn binding(&self) -> Option<&EffectRead> {
        match self {
            Self::Bound(read) => Some(read),
            Self::Authored(_) => None,
        }
    }
}

pub(crate) fn impulse_fired(previous: Option<&UiValue>, next: Option<&UiValue>) -> bool {
    matches!((previous, next), (Some(previous), Some(next)) if *next != Null && previous != next)
}

impl Timeline {
    /// The properties and marker grants of the linked definition, including token-backed tracks.
    pub(crate) fn style_writes(&self) -> impl Iterator<Item = &str> {
        self.style_writes.iter().map(SmolStr::as_str)
    }

    pub(crate) fn has_markers(&self) -> bool {
        !self.markers.is_empty()
    }

    pub(crate) fn affects_opacity(&self) -> bool {
        self.animation
            .tracks
            .iter()
            .any(|track| track.property() == MotionProperty::Opacity)
            || self
                .tokens
                .iter()
                .flat_map(|tracks| tracks.iter())
                .any(|track| track.property == MotionProperty::Opacity)
    }

    fn new(mut animation: Animation, keyframes: &KeyframeDefinition) -> Result<Self> {
        let uses_tokens = keyframes
            .tracks
            .iter()
            .flat_map(|track| &track.frames)
            .any(|stop| matches!(stop.entry.value, PropExpr::Token(_)));
        if !uses_tokens {
            animation.tracks = resolve_tracks(&keyframes.tracks, |entry| -> Result<_> {
                Ok(entry.literal().unwrap_or(Null))
            })?;
        }
        Ok(Self {
            animation: Arc::new(animation),
            tokens: uses_tokens.then(|| keyframes.tracks.clone()),
            markers: keyframes.markers.clone(),
            style_writes: keyframes.style_writes.clone(),
            delay: None,
            restart: None,
            delay_limit_ms: 0.0,
            delay_ms: 0.0,
            restart_value: None,
        })
    }

    fn resolve_markers(&self, mut intern: impl FnMut(&str) -> ActionId) -> Arc<Animation> {
        if self.markers.is_empty() {
            return self.animation.clone();
        }
        let mut animation = (*self.animation).clone();
        animation.markers = self
            .markers
            .iter()
            .map(|marker| {
                let event = match &marker.event {
                    AuthoredMarkerEvent::Cue(cue) => MarkerEvent::Cue(cue.clone()),
                    AuthoredMarkerEvent::Emit(name) => MarkerEvent::Emit(intern(name)),
                };
                TimelineMarker {
                    offset: marker.offset,
                    event,
                }
            })
            .collect();
        Arc::new(animation)
    }
}

fn resolve_tracks<E: From<crate::BlueprintError>>(
    tracks: &[AuthoredTrack],
    mut read: impl FnMut(&Entry) -> std::result::Result<UiValue, E>,
) -> std::result::Result<Vec<KeyframeTrack>, E> {
    tracks
        .iter()
        .map(|track| {
            let frames = track
                .frames
                .iter()
                .map(|stop| {
                    let value = read(&stop.entry)?;
                    Ok((
                        stop.offset,
                        keyframe_value(track.property, value, stop.entry.span)?,
                    ))
                })
                .collect::<std::result::Result<_, E>>()?;
            let span = track
                .frames
                .first()
                .map_or(SourceSpan::default(), |stop| stop.entry.span);
            let mut resolved = KeyframeTrack::new(track.property, frames)
                .map_err(|error| invalid(span, error.to_string()))?;
            for stop in &track.frames {
                if let Some(curve) = stop.curve {
                    resolved = resolved
                        .with_stop_curve(stop.offset, curve)
                        .map_err(|error| invalid(stop.entry.span, error.to_string()))?;
                }
            }
            Ok(resolved)
        })
        .collect()
}
macro_rules! named_values {
    ($($vis:vis const $table:ident: $ty:ty = $($name:literal => $variant:ident),+;)+) => {
        $($vis const $table: &[(&str, $ty)] = &[$(($name, $variant)),+];)+
    };
}
named_values! {
    pub(crate) const TRANSFORM_PROPERTIES: MotionProperty = "translate-x" => TranslateX,
        "translate-y" => TranslateY, "scale-x" => ScaleX, "scale-y" => ScaleY, "rotation" => Rotation,
        "skew-x" => SkewX, "skew-y" => SkewY, "rotate-x" => RotateX, "rotate-y" => RotateY,
        "translate-z" => TranslateZ, "perspective" => Perspective,
        "origin-x" => OriginX, "origin-y" => OriginY;
    const CUES: CueTrigger = "cue-hover" => Hover, "cue-focus" => Focus,
        "cue-click" => Click, "cue-disabled" => Disabled, "cue-value-change" => ValueChange,
        "cue-open" => Open, "cue-close" => Close, "cue-drag-start" => DragStart,
        "cue-drop" => Drop, "cue-boundary" => Boundary, "cue-navigate" => Navigate,
        "cue-confirm" => Confirm, "cue-cancel" => Cancel, "cue-invalid" => Invalid,
        "cue-animation-start" => AnimationStart, "cue-animation-cancel" => AnimationCancel;
}

pub(crate) fn authored_spatial_scalar(name: &str) -> Option<MotionProperty> {
    MotionProperty::from_name(name).filter(|property| extended_spatial_scalar(*property))
}

fn extended_spatial_scalar(property: MotionProperty) -> bool {
    matches!(
        property,
        Rotation | SkewX | SkewY | RotateX | RotateY | TranslateZ | Perspective
    )
}

fn depth_scalar(property: MotionProperty) -> bool {
    matches!(property, TranslateZ | Perspective)
}

pub(crate) fn authored_transform_number(property: MotionProperty, value: &UiValue) -> Option<f32> {
    let number = match value {
        I64(number) => *number as f32,
        F64(number) => *number as f32,
        UiValue::Length(Px(number)) if depth_scalar(property) => *number,
        UiValue::Str(unit) if depth_scalar(property) => {
            let UiValue::Length(Px(number)) = literal_string(unit)?? else {
                return None;
            };
            number
        }
        UiValue::Str(angle) => {
            if let Some(degrees) = angle.strip_suffix("deg") {
                degrees.parse::<f32>().ok()?.to_radians()
            } else {
                angle.strip_suffix("rad")?.parse().ok()?
            }
        }
        _ => return None,
    };
    (number.is_finite() && (property != Perspective || number <= 0.0 || number.recip().is_finite()))
        .then_some(number)
}

pub(crate) fn keyframes(source: &UiBlueprint, sandbox: Option<&Sandbox>) -> Checked<Keyframes> {
    let names = ModuleNames::index(source, "keyframes")?;
    let mut definitions = FxHashMap::default();
    let mut declarations = source.declarations("keyframes").peekable();
    if declarations.peek().is_none() {
        return Ok(Keyframes {
            names,
            frames: definitions,
        });
    }
    let actions = source
        .declarations("action")
        .filter(|node| node.prop("@type").is_none())
        .map(|node| Ok((node.span.file_id, node.name()?)))
        .collect::<Result<FxHashSet<_>>>()?;
    for node in declarations {
        let name = names.declaration(source, node)?;
        let mut tracks = BTreeMap::<MotionProperty, Vec<_>>::new();
        let mut markers = Vec::new();
        let mut style_writes = BTreeSet::new();
        let mut offsets = FxHashSet::default();
        for frame in &node.children {
            let entry = frame.require_arg(0)?;
            let offset = entry.need(unit_interval(entry), "expected an offset in 0..=1")?;
            let terminal = matches!(entry.value, Literal(F64(1.0)) | Literal(I64(1)));
            let valid = frame.tag == "at" && frame.entries.len() == 1 && !frame.children.is_empty();
            frame
                .span
                .ensure(valid, "expected `at <offset>` with properties or markers")?;
            let unique = offsets.insert(offset.abs().to_bits());
            entry.span.ensure(unique, "duplicate keyframe offset")?;
            let mut curve = None;
            for field in frame.children.iter().filter(|node| node.tag == "curve") {
                field.span.ensure(
                    curve.is_none() && field.entries.len() == 1 && field.children.is_empty(),
                    "expected at most one curve per keyframe",
                )?;
                let entry = field.require_arg(0)?;
                curve =
                    Some(entry.need(easing(entry, std::iter::empty()), "invalid keyframe curve")?);
            }
            for node in &frame.children {
                if node.tag == "curve" {
                    continue;
                }
                if let Some((mut event, span)) = parse_marker(source, node)? {
                    if let AuthoredMarkerEvent::Emit(name) = &mut event {
                        span.ensure(terminal, "keyframes emit is allowed only at to or 100%")?;
                        span.ensure(
                            actions.contains(&(span.file_id, name.as_ref())),
                            "action is not declared without a payload in this module",
                        )?;
                        if let Some(sandbox) = sandbox {
                            *name = Arc::from(sandbox.action(name, span)?.as_str());
                        }
                    }
                    style_writes.insert(SmolStr::new(match &event {
                        AuthoredMarkerEvent::Cue(_) => "cue",
                        AuthoredMarkerEvent::Emit(_) => "action",
                    }));
                    markers.push(AuthoredMarker {
                        offset,
                        span,
                        event,
                    });
                    continue;
                }
                let prop = property(&node.tag, node.span)?;
                let entry = node.require_arg(0)?;
                let valid = node.entries.len() == 1 && node.children.is_empty();
                node.span
                    .ensure(valid, "expected one keyframe property value")?;
                let frames = tracks.entry(prop).or_insert_with(|| {
                    let name = crate::schema::canonical_property("", &node.tag);
                    style_writes.insert(SmolStr::new(name));
                    Vec::new()
                });
                let unique = frames
                    .last()
                    .is_none_or(|stop: &AuthoredStop| stop.offset != offset);
                node.span.ensure(unique, "duplicate keyframe property")?;
                if !matches!(entry.value, PropExpr::Token(_)) {
                    let value = entry.need(
                        entry.literal(),
                        "expected a literal keyframe value or theme token",
                    )?;
                    keyframe_value(prop, value, entry.span)?;
                }
                frames.push(AuthoredStop {
                    offset,
                    entry: entry.clone(),
                    curve,
                });
            }
        }
        node.span.ensure(
            !tracks.is_empty() || !markers.is_empty(),
            "keyframes require at least one property or marker",
        )?;
        markers.sort_by(|a, b| a.offset.total_cmp(&b.offset));
        let tracks = tracks
            .into_iter()
            .map(|(property, mut frames)| {
                frames.sort_unstable_by(|a, b| a.offset.total_cmp(&b.offset));
                AuthoredTrack { property, frames }
            })
            .collect();
        let keyframes = KeyframeDefinition {
            tracks,
            markers: markers.into(),
            style_writes: style_writes.into_iter().collect(),
        };
        definitions.insert(name, keyframes);
    }
    Ok(Keyframes {
        names,
        frames: definitions,
    })
}

fn parse_marker(
    source: &UiBlueprint,
    node: &Node,
) -> Result<Option<(AuthoredMarkerEvent, SourceSpan)>> {
    let event = match node.tag.as_str() {
        "cue" => {
            let entry = node.require_arg(0)?;
            node.span.ensure(
                node.children.is_empty()
                    && node.arg(1).is_none()
                    && node
                        .entries
                        .iter()
                        .filter_map(|entry| entry.name.as_deref())
                        .all(|name| matches!(name, "haptic" | "param")),
                "expected a cue URI and optional haptic or param",
            )?;
            let spec = cue_spec(source, entry, node, true)?;
            AuthoredMarkerEvent::Cue(entry.need(spec, "expected a literal cue URI")?)
        }
        "emit" => {
            let entry = node.require_arg(0)?;
            node.span.ensure(
                node.entries.len() == 1 && node.children.is_empty(),
                "expected one literal action name",
            )?;
            let Literal(UiValue::Str(name)) = &entry.value else {
                return fail(entry.span, "expected a literal action name");
            };
            entry
                .span
                .ensure(!name.trim().is_empty(), "expected a literal action name")?;
            AuthoredMarkerEvent::Emit(name.clone())
        }
        _ => return Ok(None),
    };
    Ok(Some((event, node.require_arg(0)?.span)))
}

#[derive(Debug, PartialEq)]
struct AnimationTrack {
    name: Option<SmolStr>,
    animation: Arc<Animation>,
    restart: Option<RestartObservation>,
    delay_ms: f64,
    delay_limit_ms: f64,
}

#[derive(Debug, PartialEq)]
struct RestartObservation {
    last_observed: Option<UiValue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlaybackKey<'a> {
    Animation(Option<&'a SmolStr>),
    Exit,
}

data_records! {
    [Clone, PartialEq] pub(crate) enum Effect {
        Cue(CueTrigger, Option<CueSpec>), Transition(MotionProperty, TransitionSpec),
        Animation(Option<SmolStr>, Option<Timeline>), Exit(Option<Timeline>), Layout(Option<TransitionSpec>),
    }
}
impl Effect {
    accessors! {
        pub(crate) fn style(node: &Node, source: &UiBlueprint, keyframes: &Keyframes) -> Result<Option<Self>> = {
            let tag = node.tag.as_str();
            let cue = tag.starts_with("cue-");
            let params: &[&str] = match tag {
                "transition" => &["duration", "curve"],
                "animation" => &["duration", "delay", "curve", "fill", "iterations", "direction", "essential", "track", "restart"],
                "exit" => &["duration", "delay", "curve", "fill", "iterations", "direction", "essential", "restart"],
                "layout-transition" => &["duration", "curve"],
                _ if cue => &["haptic", "param"],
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
                node.span.ensure(valid && node.arg(1).is_none(), "expected a cue URI and optional haptic or param")?;
                return Self::cue(source, node, tag, first).map(Some);
            }
            node.span.ensure(valid, "unexpected motion parameter")?;
            if tag == "transition" {
                let property = property(first.require_text("expected a name")?, node.span)?;
                return Ok(Some(Self::Transition(property, timing(node)?)));
            }
            if tag == "layout-transition" {
                if first.value == Literal(Null) {
                    return Ok(Some(Self::Layout(None)));
                }
                let spec = timing_at(node, 0)?;
                return Ok(Some(Self::Layout((spec.duration > 0.0).then_some(spec))));
            }
            let track = node.prop("track").map(|entry| {
                entry.need(entry.as_str().filter(|name| !name.trim().is_empty()), "expected an animation track name")
                    .map(SmolStr::new)
            }).transpose()?;
            if first.value == Literal(Null) && node.entries.len() == 1 + usize::from(track.is_some()) {
                return Ok(Some(if tag == "exit" { Self::Exit(None) } else { Self::Animation(track, None) }));
            }
            let tracks = keyframes.resolve(source, first)?;
            let (duration_ms, curve) = timing_ms(node, 1)?;
            let duration = (duration_ms / 1000.0) as f32;
            let fill = node.prop("fill").map_or(Ok(AnimationFill::None), |entry| Ok(match entry.as_str() {
                Some("none") => AnimationFill::None, Some("forwards") => AnimationFill::Forwards,
                Some("backwards") => AnimationFill::Backwards, Some("both") => AnimationFill::Both,
                _ => return fail(entry.span, "expected none, forwards, backwards, or both"),
            }))?;
            let direction = node.prop("direction").map_or(Ok(AnimationDirection::Normal), |entry| Ok(match entry.as_str() {
                Some("normal") => AnimationDirection::Normal, Some("alternate") => AnimationDirection::Alternate,
                Some("reverse") => AnimationDirection::Reverse, Some("alternate-reverse") => AnimationDirection::AlternateReverse,
                _ => return fail(entry.span, "expected normal, alternate, reverse, or alternate-reverse"),
            }))?;
            let iterations = node.prop("iterations").map_or(Ok(AnimationIterations::Count(NonZeroU32::MIN)), parse_iterations)?;
            node.span.ensure(tag != "exit" || iterations != AnimationIterations::Infinite, "exit animations must be finite")?;
            node.span.ensure(duration > 0.0 || iterations != AnimationIterations::Infinite,
                "infinite animation requires a positive duration")?;
            let restart = node.prop("restart").map(|entry| -> Result<_> {
                entry.span.ensure(tag != "exit", "animation restart is forbidden in exit phase")?;
                entry.span.ensure(iterations != AnimationIterations::Infinite, "animation restart requires finite iterations")?;
                Ok(MotionInput::Authored(Arc::new(entry.clone())))
            }).transpose()?;
            let mut timeline = Timeline::new(Animation {
                duration, delay: 0.0, curve, fill, iterations, direction,
                essential: flag(node.prop("essential"))?, tracks: Vec::new(), markers: Vec::new(),
            }, tracks)?;
            let ceiling_ms = if tag == "exit" { FINITE_EXIT_SECONDS } else { FINITE_MOTION_SECONDS } as f64 * 1000.0;
            let playback_ms = match iterations {
                AnimationIterations::Count(count) => duration_ms * f64::from(count.get()),
                AnimationIterations::Infinite => 0.0,
            };
            node.span.ensure(playback_ms <= ceiling_ms, "animation playback exceeds the finite motion limit")?;
            timeline.delay_limit_ms = ceiling_ms - playback_ms;
            timeline.delay = node.prop("delay").map(|entry| MotionInput::Authored(Arc::new(entry.clone())));
            timeline.restart = restart;
            Ok(Some(if tag == "exit" { Self::Exit(Some(timeline)) } else { Self::Animation(track, Some(timeline)) }))
        };
        pub(crate) fn inline(source: &UiBlueprint, node: &Node, name: &str, entry: &Entry) -> Result<Option<Self>> = match name {
            "transition" | "animation" => fail(entry.span, "motion declarations belong in style blocks"),
            "layout-transition" => {
                let duration = number(entry).filter(|duration| *duration >= 0.0);
                if entry.value == Literal(Null) { return Ok(Some(Self::Layout(None))); }
                let duration = entry.need(duration, "expected a layout transition duration")? / 1000.0;
                Ok(Some(Self::Layout((duration > 0.0).then_some(TransitionSpec { duration, curve: Linear }))))
            }
            name if name.starts_with("cue-") => Self::cue(source, node, name, entry).map(Some),
            _ => Ok(None),
        };
    }

    pub(crate) fn resolve(
        &self,
        mut read: impl FnMut(&Entry) -> Checked<UiValue>,
    ) -> Checked<Self> {
        let (Self::Animation(_, Some(timeline)) | Self::Exit(Some(timeline))) = self else {
            return Ok(self.clone());
        };
        let mut timeline = timeline.clone();
        if let Some(tracks) = timeline.tokens.take() {
            Arc::make_mut(&mut timeline.animation).tracks = resolve_tracks(&tracks, &mut read)?;
        }
        let timeline = Some(timeline);
        Ok(match self {
            Self::Animation(track, _) => Self::Animation(track.clone(), timeline),
            _ => Self::Exit(timeline),
        })
    }

    pub(crate) fn bind_inputs(
        mut self,
        mut read: impl FnMut(&Entry) -> Checked<BindingExpr>,
    ) -> Checked<Self> {
        let (track, exit, timeline) = match &mut self {
            Self::Animation(name, Some(timeline)) => {
                (name.as_deref().unwrap_or(""), false, timeline)
            }
            Self::Exit(Some(timeline)) => ("", true, timeline),
            _ => return Ok(self),
        };
        if let Some(restart) = &mut timeline.restart {
            restart.bind(
                format!("@motion:restart:{track}").into(),
                BindingEffect::Restart,
                &mut read,
            )?;
        }
        let name = if exit {
            "@motion:exit-delay".into()
        } else {
            format!("@motion:delay:{track}").into()
        };
        if let Some(delay) = &mut timeline.delay {
            delay.bind(
                name,
                BindingEffect::Delay(timeline.delay_limit_ms),
                &mut read,
            )?;
        }
        Ok(self)
    }

    pub(crate) fn playback_key(&self) -> Option<PlaybackKey<'_>> {
        match self {
            Self::Animation(name, _) => Some(PlaybackKey::Animation(name.as_ref())),
            Self::Exit(_) => Some(PlaybackKey::Exit),
            _ => None,
        }
    }

    pub(crate) fn inputs(&self) -> impl Iterator<Item = &EffectRead> {
        let timeline = match self {
            Self::Animation(_, Some(timeline)) | Self::Exit(Some(timeline)) => Some(timeline),
            _ => None,
        };
        timeline.into_iter().flat_map(|timeline| {
            [&timeline.delay, &timeline.restart]
                .into_iter()
                .filter_map(|input| input.as_ref()?.binding())
        })
    }

    pub(crate) fn sample_inputs(
        &mut self,
        tree: &UiTree,
        store: &mut DataStore,
        node: NodeId,
        max_bytes: usize,
    ) {
        let timeline = match self {
            Self::Animation(_, Some(timeline)) | Self::Exit(Some(timeline)) => timeline,
            _ => return,
        };
        if let Some(read) = timeline.delay.as_ref().and_then(MotionInput::binding) {
            timeline.delay_ms = store
                .motion_binding_value(tree, node, read, max_bytes)
                .and_then(UiValue::as_f64)
                .unwrap_or_default();
        }
        if let Some(read) = timeline.restart.as_ref().and_then(MotionInput::binding) {
            timeline.restart_value = store
                .motion_binding_value(tree, node, read, max_bytes)
                .cloned();
        }
    }
    fn cue(source: &UiBlueprint, node: &Node, name: &str, entry: &Entry) -> Result<Self> {
        let &(_, trigger) = CUES
            .iter()
            .find(|&&(key, _)| key == name)
            .ok_or_else(|| invalid(entry.span, format!("unknown cue `{name}`")))?;
        Ok(Self::Cue(trigger, cue_spec(source, entry, node, false)?))
    }
}

fn cue_spec(
    source: &UiBlueprint,
    entry: &Entry,
    node: &Node,
    marker: bool,
) -> Result<Option<CueSpec>> {
    let haptic = node
        .prop("haptic")
        .map_or(Ok(HapticKind::None), parse_haptic)?;
    let param = node
        .prop("param")
        .map(|entry| entry.need(number(entry), "expected a finite cue parameter"))
        .transpose()?;
    let cue = match &entry.value {
        Asset(reference) => source.asset_uri(entry.span, reference)?,
        Literal(UiValue::Str(uri)) if marker => {
            let reference = AssetRef::new(uri.as_ref())
                .map_err(|error| invalid(entry.span, error.to_string()))?;
            source.asset_uri(entry.span, &reference)?
        }
        Literal(Null) => return Ok(None),
        _ => return fail(entry.span, "expected a literal cue URI or #null"),
    };
    Ok(Some(CueSpec {
        cue: CueId(cue.as_str().into()),
        haptic,
        param,
    }))
}

accessors! {
    fn parse_haptic(entry: &Entry) -> Result<HapticKind> = Ok(match entry.as_str() {
        Some("none") => HapticKind::None, Some("light") => HapticKind::Light,
        Some("medium") => HapticKind::Medium, Some("heavy") => HapticKind::Heavy,
        Some("selection") => HapticKind::Selection, Some("success") => HapticKind::Success,
        Some("warning") => HapticKind::Warning, Some("error") => HapticKind::Error,
        _ => return fail(entry.span, "expected none, light, medium, heavy, selection, success, warning or error"),
    });
    fn property(name: &str, span: SourceSpan) -> Result<MotionProperty> = MotionProperty::from_name(name)
        .ok_or_else(|| invalid(span, format!("unsupported motion property `{name}`")));
    fn number(entry: &Entry) -> Option<f32> = numeric(entry, false);
    fn unit_interval(entry: &Entry) -> Option<f32> = number(entry).filter(|value| (0.0..=1.0).contains(value));
    pub(crate) fn keyframe_value(property: MotionProperty, value: UiValue, span: SourceSpan) -> Result<UiValue> = {
        if let MotionProperty::MaterialParam(param) = property {
            return need(param.authored_value(&value), span, "expected a finite material parameter of the declared type");
        }
        if matches!(property, Background | BorderColor | TextColor | Tint | ShadowColor | InsetShadowColor) {
            let value = super::patch::coerce_kind(value, crate::ValueKind::Color);
            return need(matches!(value, Color(_) | Null).then_some(value), span, "expected a keyframe color");
        }
        if property == ShadowOffset {
            let valid = value == Null || value.as_vec2().is_some_and(|offset| offset.into_iter().all(f32::is_finite));
            return need(valid.then_some(value), span, "expected a finite keyframe vec2");
        }
        if extended_spatial_scalar(property) {
            if value == Null { return Ok(Null); }
            let message = if depth_scalar(property) {
                "expected a finite keyframe value in logical pixels"
            } else {
                "expected a finite keyframe angle in radians or with a deg/rad unit"
            };
            return Ok(F64(need(authored_transform_number(property, &value), span, message)?.into()));
        }
        let pixels = matches!(property,
            TranslateX | TranslateY | ShadowOffsetX | ShadowOffsetY | ShadowBlur | ShadowSpread
            | InsetShadowOffsetX | InsetShadowOffsetY | InsetShadowBlur | InsetShadowSpread);
        let number = match value {
            I64(value) => Some(value as f32), F64(value) => Some(value as f32),
            UiValue::Length(Px(value)) if pixels => Some(value),
            Null => return Ok(Null), _ => None,
        };
        let number = need(number.filter(|value| value.is_finite()), span, "expected a finite keyframe number")?;
        span.ensure(
            number >= 0.0 || !matches!(property, ShadowBlur | InsetShadowBlur),
            "expected a non-negative keyframe blur",
        )?;
        Ok(F64(number.into()))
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
    fn timing(node: &Node) -> Result<TransitionSpec> = timing_at(node, 1);
    fn timing_at(node: &Node, skip: usize) -> Result<TransitionSpec> = {
        let (ms, curve) = timing_ms(node, skip)?;
        Ok(TransitionSpec { duration: (ms / 1000.0) as f32, curve })
    };
    fn timing_ms(node: &Node, skip: usize) -> Result<(f64, Curve)> = {
        let mut args = node.args().skip(skip);
        let duration = need(node.prop("duration").or_else(|| args.next()), node.span, "expected a motion duration")?;
        let ms = match duration.value {
            Literal(I64(ms)) => Some(ms as f64),
            Literal(F64(ms)) => Some(ms),
            _ => None,
        };
        let ms = duration.need(ms.filter(|ms| (0.0..=f64::from(f32::MAX)).contains(ms)), "expected a finite, non-negative duration")?;
        let curve = node.prop("curve").or_else(|| args.next()).map_or(Ok(Linear), |entry| {
            entry.need(easing(entry, args), "invalid motion curve or parameters")
        })?;
        Ok((ms, curve))
    };
}
fn parse_iterations(entry: &Entry) -> Result<AnimationIterations> {
    if entry.as_str() == Some("infinite") {
        return Ok(AnimationIterations::Infinite);
    }
    let count = match entry.value {
        Literal(I64(value)) => u32::try_from(value).ok().and_then(NonZeroU32::new),
        _ => None,
    };
    entry
        .need(count, "expected a positive iteration count or infinite")
        .map(AnimationIterations::Count)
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
        cues: SmallVec<[(CueTrigger, Option<CueSpec>); 2]>,
        animations: Vec<AnimationTrack>, stagger: f64,
        pub(crate) exit: Option<Arc<Animation>>, pub(crate) layout: Option<TransitionSpec>,
    }
}
impl Effects {
    pub(crate) fn apply(&mut self, effect: &Effect, intern: impl FnMut(&str) -> ActionId) {
        match effect {
            Effect::Transition(property, spec) => {
                self.transitions.retain(|(p, _)| p != property);
                self.transitions.push((*property, *spec));
            }
            Effect::Cue(trigger, cue) => {
                if let Some((_, current)) = self.cues.iter_mut().find(|item| item.0 == *trigger) {
                    current.clone_from(cue);
                } else {
                    self.cues.push((*trigger, cue.clone()));
                }
            }
            Effect::Animation(track, timeline) => {
                self.animations.retain(|animation| animation.name != *track);
                if let Some(timeline) = timeline {
                    self.animations.push(AnimationTrack {
                        name: track.clone(),
                        animation: timeline.resolve_markers(intern),
                        restart: timeline.restart.as_ref().map(|_| RestartObservation {
                            last_observed: timeline.restart_value.clone(),
                        }),
                        delay_ms: timeline.delay_ms,
                        delay_limit_ms: timeline.delay_limit_ms,
                    });
                }
            }
            Effect::Exit(timeline) => {
                self.exit = timeline.as_ref().map(|timeline| {
                    let mut animation = timeline.resolve_markers(intern);
                    if timeline.delay_ms != 0.0 {
                        Arc::make_mut(&mut animation).delay = (timeline.delay_ms / 1000.0) as f32;
                    }
                    animation
                });
            }
            Effect::Layout(spec) => self.layout = *spec,
        }
    }
    pub(crate) fn finish(&mut self) {
        self.transitions
            .retain(|(prop, spec)| spec.duration > 0.0 && !animates(&self.animations, *prop));
        self.transitions.sort_unstable_by_key(|(p, _)| *p);
        self.cues
            .sort_unstable_by_key(|(trigger, _)| *trigger as u8);
    }
    accessors! {
        pub(crate) fn set_transitions(&self, tree: &mut UiTree, id: NodeId, old: &Self) -> () = {
            if self.transitions != old.transitions { tree.set_transitions(id, &self.transitions); }
        };
        pub(crate) fn animates(&self, property: MotionProperty) -> bool = animates(&self.animations, property);
        pub(crate) fn has_animations(&self) -> bool = !self.animations.is_empty();
        pub(crate) fn same_animations(&self, old: &Self) -> bool = self.stagger == old.stagger
            && self.animations == old.animations;
    }

    fn track(&self, name: Option<&SmolStr>) -> Option<&AnimationTrack> {
        self.animations
            .iter()
            .find(|track| track.name.as_ref() == name)
    }

    pub(crate) fn set_stagger(&mut self, delay: Option<&UiValue>) -> bool {
        let next = delay
            .filter(|_| self.has_animations())
            .and_then(animation_delay)
            .unwrap_or_default();
        std::mem::replace(&mut self.stagger, next) != next
    }

    pub(crate) fn stagger_matches(&self, delay: Option<&UiValue>) -> bool {
        !self.has_animations()
            || self.stagger == delay.and_then(animation_delay).unwrap_or_default()
    }

    pub(crate) fn invalid_staggers(
        &self,
    ) -> impl Iterator<Item = (Option<SmolStr>, f64, f64, f64)> + '_ {
        self.animations.iter().filter_map(|track| {
            let combined = track.delay_ms + self.stagger;
            (!(0.0..=track.delay_limit_ms).contains(&combined)).then(|| {
                (
                    track.name.clone(),
                    track.delay_ms,
                    self.stagger,
                    track.delay_limit_ms,
                )
            })
        })
    }

    pub(crate) fn remove_replaced_animations(
        &self,
        tree: &mut UiTree,
        id: NodeId,
        old: &Self,
        (source, seat): (fret_core::ChangeSource, fret_core::SeatId),
    ) {
        for previous in &old.animations {
            if !self.track(previous.name.as_ref()).is_some_and(|next| {
                next.restart.is_some() == previous.restart.is_some()
                    && next.animation == previous.animation
            }) {
                tree.set_animation_track_for_seat(id, previous.name.as_deref(), None, source, seat);
            }
        }
    }

    pub(crate) fn cancel_restart_animations(&self, tree: &mut UiTree, id: NodeId) {
        let (source, seat) = tree.motion_origin();
        for track in self
            .animations
            .iter()
            .filter(|track| track.restart.is_some())
        {
            tree.set_animation_track_for_seat(id, track.name.as_deref(), None, source, seat);
        }
    }

    pub(crate) fn reset_restart_observations(&mut self) {
        for observation in self
            .animations
            .iter_mut()
            .filter_map(|track| track.restart.as_mut())
        {
            observation.last_observed = None;
        }
    }

    pub(crate) fn play_animations(
        &self,
        tree: &mut UiTree,
        id: NodeId,
        old: Option<&Self>,
        deferred: bool,
        origin: (fret_core::ChangeSource, fret_core::SeatId),
    ) {
        let (source, seat) = if origin
            == (
                fret_core::ChangeSource::Programmatic,
                fret_core::SeatId::PRIMARY,
            ) {
            tree.motion_origin()
        } else {
            origin
        };
        for track in &self.animations {
            let previous = old.and_then(|old| old.track(track.name.as_ref()));
            let restart = track.restart.is_some();
            let play = if restart {
                impulse_fired(
                    previous.and_then(AnimationTrack::observed_restart),
                    track.observed_restart(),
                )
            } else {
                previous.is_none_or(|previous| {
                    previous.restart.is_some()
                        || previous.animation != track.animation
                        || previous.delay_ms != track.delay_ms
                }) || old.is_some_and(|old| self.stagger != old.stagger)
            };
            if !play {
                continue;
            }
            let mut animation = (*track.animation).clone();
            let combined = track.delay_ms + self.stagger;
            let delay_ms = if (0.0..=track.delay_limit_ms).contains(&combined) {
                combined
            } else {
                track.delay_ms
            };
            animation.delay = (delay_ms / 1000.0) as f32;
            let track = track.name.as_deref();
            if restart {
                tree.restart_animation_track(id, track, animation, source, seat, deferred);
            } else if deferred {
                tree.defer_animation_track(id, track, animation, source, seat);
            } else {
                tree.set_animation_track_for_seat(id, track, Some(animation), source, seat);
            }
        }
    }

    pub(crate) fn set_cues(&self, tree: &mut UiTree, id: NodeId, old: &Self) {
        for (trigger, cue) in &self.cues {
            if old.cue(*trigger) != Some(cue) {
                tree.set_cue(id, *trigger, cue.clone());
            }
        }
        for (trigger, _) in &old.cues {
            if self.cue(*trigger).is_none() {
                tree.set_cue(id, *trigger, None);
            }
        }
    }

    fn cue(&self, trigger: CueTrigger) -> Option<&Option<CueSpec>> {
        self.cues
            .iter()
            .find_map(|(kind, cue)| (*kind == trigger).then_some(cue))
    }
}

impl AnimationTrack {
    fn observed_restart(&self) -> Option<&UiValue> {
        self.restart.as_ref()?.last_observed.as_ref()
    }
}
fn animates(animations: &[AnimationTrack], property: MotionProperty) -> bool {
    animations.iter().any(|track| {
        track
            .animation
            .tracks
            .iter()
            .any(|track| track.property() == property)
    })
}

pub(crate) fn animation_delay(value: &UiValue) -> Option<f64> {
    let ms = match value {
        I64(value) => *value as f64,
        F64(value) => *value,
        UiValue::Str(value) => match literal_string(value.trim())?? {
            F64(ms) => ms,
            _ => return None,
        },
        Null => 0.0,
        _ => return None,
    };
    ms.is_finite().then_some(ms)
}
