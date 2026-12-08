//! Lowering for cues, timelines, and typed material motion.

use crate::asset::{AssetRef, ModuleNames};
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintNode as Node, ManifestEntry, Parsed as Result, PropExpr,
    SourceSpan, SpanCheck, UiBlueprint, fail, invalid, literal_string, need,
};
use crate::expr::EvalFault;
use crate::macros::{accessors, data_records};
use crate::sandbox::{Checked, Sandbox, ValidationKind};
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
use std::{collections::BTreeMap, num::NonZeroU32, sync::Arc};

pub(crate) mod choreography;

// Use the configuration binding schema until focus requests have their own typed slot.
pub(crate) const FOCUS_REQUEST: &str = "context-slot:@focus-request";
const FINITE_MOTION_SECONDS: u64 = 60;
pub(crate) const FINITE_EXIT_SECONDS: u64 = 10;

pub(crate) struct Keyframes {
    names: ModuleNames,
    visible: Arc<[FxHashSet<u32>]>,
    frames: FxHashMap<SmolStr, KeyframeDefinition>,
}

impl Keyframes {
    fn resolve(&self, source: &UiBlueprint, entry: &Entry) -> Result<&KeyframeDefinition> {
        // TODO(wave-4-cutover): Drop quoted references at the syntax boundary.
        let name = entry.require_text("expected a keyframes name")?;
        let key = self
            .names
            .resolve(source, &self.visible, name, entry.span)?;
        entry.need(self.frames.get(key), "missing linked keyframes")
    }
}

#[derive(Debug)]
pub(crate) struct KeyframeDefinition {
    tracks: Arc<[AuthoredTrack]>,
    markers: Arc<[AuthoredMarker]>,
}

#[derive(Debug)]
struct AuthoredTrack {
    property: MotionProperty,
    frames: Vec<(f32, Entry)>,
}

impl PartialEq for AuthoredTrack {
    fn eq(&self, other: &Self) -> bool {
        self.property == other.property
            && self
                .frames
                .iter()
                .map(|(at, entry)| (at, &entry.value))
                .eq(other.frames.iter().map(|(at, entry)| (at, &entry.value)))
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
    delay: Option<Delay>,
    restart: Option<Impulse>,
}

#[derive(Debug, Clone, PartialEq)]
struct Delay {
    entry: Arc<Entry>,
    ceiling: f64,
    fault: Option<DelayFault>,
    privacy_generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum DelayFault {
    OutOfRange,
    Arithmetic(EvalFault),
}

#[derive(Debug, Clone, PartialEq)]
enum Impulse {
    Expression(Entry),
    Observed(UiValue),
}

impl Impulse {
    fn authored(entry: &Entry) -> Result<Self> {
        match &entry.value {
            Literal(value) => {
                validate_impulse(entry.span, value)?;
                Ok(Self::Observed(value.clone()))
            }
            PropExpr::Expression(_) | PropExpr::Token(_) => Ok(Self::Expression(entry.clone())),
            _ => fail(entry.span, "expected a discrete impulse value"),
        }
    }

    fn resolve(&self, read: &mut impl FnMut(&Entry) -> Checked<UiValue>) -> Checked<Self> {
        match self {
            Self::Expression(entry) => {
                let value = read(entry)?;
                validate_impulse(entry.span, &value)?;
                Ok(Self::Observed(value))
            }
            Self::Observed(_) => Ok(self.clone()),
        }
    }

    fn value(&self) -> Option<&UiValue> {
        match self {
            Self::Observed(value) => Some(value),
            Self::Expression(_) => None,
        }
    }
}

pub(crate) fn validate_impulse(span: SourceSpan, value: &UiValue) -> Result<()> {
    let discrete = match value {
        Null | Bool(_) | I64(_) | UiValue::U64(_) | UiValue::Str(_) => true,
        UiValue::Object(fields) => {
            fields.len() == 1
                && fields.first_key_value().is_some_and(|(case, _)| {
                    case.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
                })
                && crate::value::value_is_finite(value)
        }
        _ => false,
    };
    span.ensure(discrete, "expected a discrete impulse value")
}

pub(crate) fn impulse_fired(previous: Option<&UiValue>, next: Option<&UiValue>) -> bool {
    matches!((previous, next), (Some(previous), Some(next)) if *next != Null && previous != next)
}

impl Timeline {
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
            .any(|(_, entry)| matches!(entry.value, PropExpr::Token(_)));
        if !uses_tokens {
            animation.tracks = resolve_tracks(&keyframes.tracks, |entry| -> Result<_> {
                Ok(entry.literal().unwrap_or(Null))
            })?;
        }
        Ok(Self {
            animation: Arc::new(animation),
            tokens: uses_tokens.then(|| keyframes.tracks.clone()),
            markers: keyframes.markers.clone(),
            delay: None,
            restart: None,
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
                .map(|(at, entry)| {
                    let value = read(entry)?;
                    Ok((*at, keyframe_value(track.property, value, entry.span)?))
                })
                .collect::<std::result::Result<_, E>>()?;
            let span = track
                .frames
                .first()
                .map_or(SourceSpan::default(), |(_, entry)| entry.span);
            KeyframeTrack::new(track.property, frames)
                .map_err(|error| invalid(span, error.to_string()).into())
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

pub(crate) fn keyframes(
    source: &UiBlueprint,
    sandbox: Option<&Sandbox>,
    visible: Arc<[FxHashSet<u32>]>,
) -> Checked<Keyframes> {
    let names = ModuleNames::index(source, "keyframes")?;
    let mut definitions = FxHashMap::default();
    let mut declarations = source.declarations("keyframes").peekable();
    if declarations.peek().is_none() {
        return Ok(Keyframes {
            names,
            visible,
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
            for node in &frame.children {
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
                let frames = tracks.entry(prop).or_default();
                let unique = frames.last().is_none_or(|&(at, _)| at != offset);
                node.span.ensure(unique, "duplicate keyframe property")?;
                if !matches!(entry.value, PropExpr::Token(_)) {
                    let value = entry.need(
                        entry.literal(),
                        "expected a literal keyframe value or theme token",
                    )?;
                    keyframe_value(prop, value, entry.span)?;
                }
                frames.push((offset, entry.clone()));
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
                frames.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                AuthoredTrack { property, frames }
            })
            .collect();
        let keyframes = KeyframeDefinition {
            tracks,
            markers: markers.into(),
        };
        definitions.insert(name, keyframes);
    }
    Ok(Keyframes {
        names,
        visible,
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
    restart: Option<UiValue>,
    delay: Option<Delay>,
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
            let TransitionSpec { duration, curve } = timing(node)?;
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
            let restart = node.prop("restart").map(|entry| {
                entry.span.ensure(tag != "exit", "animation restart is forbidden in exit phase")?;
                entry.span.ensure(iterations != AnimationIterations::Infinite, "animation restart requires finite iterations")?;
                Impulse::authored(entry)
            }).transpose()?;
            let mut timeline = Timeline::new(Animation {
                duration, delay: 0.0, curve, fill, iterations, direction,
                essential: flag(node.prop("essential"))?, tracks: Vec::new(), markers: Vec::new(),
            }, tracks)?;
            if let Some(entry) = node.prop("delay") {
                let ceiling = if tag == "exit" { FINITE_EXIT_SECONDS } else { FINITE_MOTION_SECONDS } as f64;
                let playback = match iterations {
                    AnimationIterations::Count(count) => f64::from(duration) * f64::from(count.get()),
                    AnimationIterations::Infinite => 0.0,
                };
                entry.span.ensure(playback <= ceiling, "animation playback exceeds the finite motion limit")?;
                timeline.delay = Some(Delay {
                    entry: Arc::new(entry.clone()), ceiling: ceiling - playback,
                    fault: None, privacy_generation: 0,
                });
            }
            timeline.restart = restart;
            Ok(Some(if tag == "exit" { Self::Exit(Some(timeline)) } else { Self::Animation(track, Some(timeline)) }))
        };
        pub(crate) fn inline(source: &UiBlueprint, node: &Node, name: &str, entry: &Entry) -> Result<Option<Self>> = match name {
            "transition" | "animation" => fail(entry.span, "motion declarations belong in style blocks"),
            FOCUS_REQUEST => {
                Impulse::authored(entry)?;
                Ok(None)
            }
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
        if let Some(delay) = &mut timeline.delay {
            delay.fault = match read(&delay.entry) {
                Ok(F64(milliseconds)) => {
                    let seconds = milliseconds / 1000.0;
                    if (0.0..=delay.ceiling).contains(&seconds) {
                        Arc::make_mut(&mut timeline.animation).delay = seconds as f32;
                        None
                    } else {
                        Some(DelayFault::OutOfRange)
                    }
                }
                Ok(_) => {
                    return Err(invalid(
                        delay.entry.span,
                        "expected an animation delay of type Duration",
                    )
                    .into());
                }
                Err(issue) => {
                    let ValidationKind::Arithmetic(fault) = issue.kind else {
                        return Err(issue);
                    };
                    Some(DelayFault::Arithmetic(fault))
                }
            };
        }
        timeline.restart = timeline
            .restart
            .map(|restart| restart.resolve(&mut read))
            .transpose()?;
        let timeline = Some(timeline);
        Ok(match self {
            Self::Animation(track, _) => Self::Animation(track.clone(), timeline),
            _ => Self::Exit(timeline),
        })
    }

    pub(crate) fn settle_delay(
        &mut self,
        previous: Option<&Effects>,
        privacy_generation: u64,
    ) -> Option<EvalFault> {
        let (timeline, last) = match self {
            Self::Animation(name, Some(timeline)) => (
                timeline,
                previous.and_then(|effects| {
                    let track = effects.track(name.as_ref())?;
                    Some((track.delay.as_ref()?, track.animation.delay))
                }),
            ),
            Self::Exit(Some(timeline)) => (
                timeline,
                previous.and_then(|effects| {
                    Some((effects.exit_delay.as_ref()?, effects.exit.as_ref()?.delay))
                }),
            ),
            _ => return None,
        };
        let delay = timeline.delay.as_mut()?;
        delay.privacy_generation = privacy_generation;
        let fault = delay.fault?;
        let previous = last
            .filter(|(previous, seconds)| {
                previous.privacy_generation == privacy_generation
                    && previous.entry.value == delay.entry.value
                    && f64::from(*seconds) <= delay.ceiling
            })
            .map_or(0.0, |(_, seconds)| seconds);
        if previous != timeline.animation.delay {
            Arc::make_mut(&mut timeline.animation).delay = previous;
        }
        match fault {
            DelayFault::Arithmetic(fault) => Some(fault),
            DelayFault::OutOfRange => None,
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
        _ => return fail(entry.span, "expected none, light, medium, or heavy"),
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
        let mut args = node.args().skip(skip);
        let duration = need(node.prop("duration").or_else(|| args.next()), node.span, "expected a motion duration")?;
        let ms = number(duration).filter(|ms| *ms >= 0.0);
        let duration = duration.need(ms, "expected a finite, non-negative duration")? / 1000.0;
        let curve = node.prop("curve").or_else(|| args.next()).map_or(Ok(Linear), |entry| {
            entry.need(easing(entry, args), "invalid motion curve or parameters")
        })?;
        Ok(TransitionSpec { duration, curve })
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
        animations: Vec<AnimationTrack>, stagger: f32,
        exit_delay: Option<Delay>,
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
                        restart: timeline.restart.as_ref().and_then(Impulse::value).cloned(),
                        delay: timeline.delay.clone(),
                    });
                }
            }
            Effect::Exit(timeline) => {
                self.exit_delay = timeline
                    .as_ref()
                    .and_then(|timeline| timeline.delay.clone());
                self.exit = timeline
                    .as_ref()
                    .map(|timeline| timeline.resolve_markers(intern));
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
            && self.animations.iter().map(|track| (&track.name, &track.animation, &track.restart))
                .eq(old.animations.iter().map(|track| (&track.name, &track.animation, &track.restart)));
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

    pub(crate) fn remove_replaced_animations(
        &self,
        tree: &mut UiTree,
        id: NodeId,
        old: &Self,
        (source, seat): (fret_core::ChangeSource, fret_core::SeatId),
    ) {
        for previous in &old.animations {
            if !self.track(previous.name.as_ref()).is_some_and(|next| {
                if previous.restart.is_some() {
                    next.restart.is_some()
                } else {
                    next.restart.is_none() && next.animation == previous.animation
                }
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

    pub(crate) fn play_animations(
        &self,
        tree: &mut UiTree,
        id: NodeId,
        old: Option<&Self>,
        deferred: bool,
        (source, seat): (fret_core::ChangeSource, fret_core::SeatId),
    ) {
        for track in &self.animations {
            let previous = old.and_then(|old| old.track(track.name.as_ref()));
            let restart = track.restart.is_some();
            let play = if restart {
                impulse_fired(
                    previous.and_then(|track| track.restart.as_ref()),
                    track.restart.as_ref(),
                )
            } else {
                previous.is_none_or(|previous| {
                    previous.restart.is_some() || previous.animation != track.animation
                }) || old.is_some_and(|old| self.stagger != old.stagger)
            };
            if !play {
                continue;
            }
            let mut animation = (*track.animation).clone();
            animation.delay = (f64::from(animation.delay) + f64::from(self.stagger))
                .clamp(f64::from(f32::MIN), f64::from(f32::MAX))
                as f32;
            let track = track.name.as_deref();
            if restart {
                if !tree.reduced_motion() && tree.pause_animation(id, track) {
                    resume_from_pose(tree, id, &mut animation);
                }
                // Clearing an equal timeline also discards its pending markers and playhead.
                tree.set_animation_track_for_seat(id, track, None, source, seat);
            }
            if deferred {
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
fn animates(animations: &[AnimationTrack], property: MotionProperty) -> bool {
    animations.iter().any(|track| {
        track
            .animation
            .tracks
            .iter()
            .any(|track| track.property() == property)
    })
}

fn resume_from_pose(tree: &mut UiTree, id: NodeId, animation: &mut Animation) {
    let reverse = matches!(
        animation.direction,
        AnimationDirection::Reverse | AnimationDirection::AlternateReverse
    );
    let (start, end) = if reverse { (1.0, 0.0) } else { (0.0, 1.0) };
    for track in &mut animation.tracks {
        let property = track.property();
        let Some(s) = tree.motion_sample(id, property) else {
            continue;
        };
        let [x, y, z, w] = s;
        let value = match property {
            Background | BorderColor | TextColor | Tint | ShadowColor | InsetShadowColor => {
                Color(if w > 1e-6 {
                    fret_render::Color::from_linear(x / w, y / w, z / w, w)
                } else {
                    fret_render::Color::TRANSPARENT
                })
            }
            ShadowOffset => UiValue::Vec2([x, y]),
            MaterialParam(param) if param.accepts(&UiValue::Vec4(s)) => UiValue::Vec4(s),
            _ => F64(f64::from(x)),
        };
        let mut frames = track.frames().to_vec();
        let index = frames.partition_point(|(offset, _)| *offset < start);
        if frames
            .get(index)
            .is_some_and(|(offset, _)| *offset == start)
        {
            if frames.len() == 1 {
                frames[index].0 = end;
                frames.insert(usize::from(reverse), (start, value));
            } else {
                frames[index].1 = value;
            }
        } else {
            frames.insert(index, (start, value));
        }
        if let Ok(sampled) = KeyframeTrack::new(property, frames) {
            *track = sampled;
        }
    }
    animation.fill = match animation.fill {
        AnimationFill::None => AnimationFill::Backwards,
        AnimationFill::Forwards => AnimationFill::Both,
        fill => fill,
    };
}

pub(crate) fn animation_delay(value: &UiValue) -> Option<f32> {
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
    let seconds = (ms / 1000.0) as f32;
    seconds.is_finite().then_some(seconds)
}
