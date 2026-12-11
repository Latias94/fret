//! Projects ABI v1 motion tracks onto the tree's caller-ticked playheads.

use std::{collections::BTreeMap, num::NonZeroU32, sync::Arc};

use fret_core::{
    NodeStyle, Transform2d, UiTree,
    behaviors::{
        Animation, AnimationDirection, AnimationFill, AnimationIterations, AnimationMarker, Curve,
        KeyframeTrack, MarkerEvent, MotionProperty, TransitionSpec,
    },
};
use fret_loader::{BundleRole, LoadError, OP_LOAD_TOKEN, TAINT_PUBLIC, blake3_64};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    UiValue,
    motion::{Effects, FINITE_EXIT_SECONDS, FINITE_MOTION_SECONDS},
};

use super::{
    BundleError, FretBundle, Retained, mount_error,
    rom::{self, MotionTrack, NO_REF, Owner},
    style::{self, Inputs},
    vm,
};

const PAINT: u8 = 1 << 1;
const TYPOGRAPHY: u8 = 1 << 3;
const TRANSFORM: u8 = 1 << 4;
const MOTION: u8 = 1 << 5;
const EASE_OUT: Curve = Curve::CubicBezier(0.0, 0.0, 0.58, 1.0);

struct Slot {
    name: &'static str,
    key: &'static [u8],
    caps: u8,
    lanes: &'static [MotionProperty],
}

macro_rules! slots {
    ($($name:literal: $cap:ident => $($lane:ident),+;)*) => {
        const SLOTS: &[Slot] = &[$(Slot {
            name: $name, key: concat!(".", $name).as_bytes(), caps: $cap,
            lanes: &[$(MotionProperty::$lane),+],
        }),*];
    };
}

slots! {
    "opacity": PAINT => Opacity;
    "bg": PAINT => Background;
    "border_color": PAINT => BorderColor;
    "color": TYPOGRAPHY => TextColor;
    "x": TRANSFORM => TranslateX;
    "y": TRANSFORM => TranslateY;
    "rotate": TRANSFORM => Rotation;
    "scale": TRANSFORM => ScaleX, ScaleY;
    "scale_x": TRANSFORM => ScaleX;
    "scale_y": TRANSFORM => ScaleY;
    "pivot": TRANSFORM => OriginX, OriginY;
}

#[derive(Debug, Default)]
pub(super) struct Projection {
    pub(super) effects: Effects,
    cache: SmallVec<[Cached; 4]>,
    mod_claims: SmallVec<[(bool, u64); 4]>,
    pub(super) delay_faults: SmallVec<[DelayFault; 2]>,
    reduced_motion: bool,
    exit_base: SmallVec<[(MotionProperty, UiValue); 4]>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum DelayFault {
    Range(f64),
    ZeroDivisor,
}

#[derive(Debug)]
struct Cached {
    key: CacheKey,
    animation: Arc<Animation>,
    endpoints: Arc<[ImplicitEndpoints]>,
    name: Option<SmolStr>,
    restart: Option<Option<UiValue>>,
    exiting: bool,
    delay_fault: Option<DelayFault>,
}

#[derive(Debug, Clone, Copy)]
struct ImplicitEndpoints {
    track: usize,
    start: bool,
    end: bool,
}

#[derive(Debug, PartialEq)]
struct CacheKey {
    bundle: [u8; 16],
    owner: u16,
    record: usize,
    generation: u64,
    density: f32,
    font: f32,
    timing: Timing,
}

#[derive(Debug, PartialEq)]
struct Timing {
    duration: f32,
    delay_ms: f64,
    iterations: AnimationIterations,
    curve: Curve,
}

impl Projection {
    pub(super) fn collect(
        &mut self,
        owner: &Owner,
        index: usize,
        input: &Inputs<'_>,
        node: &Retained,
        tree: &mut vm::Scratch<'_>,
    ) -> Result<(), BundleError> {
        let Some(track) = owner.motion.get(&index) else {
            return Ok(());
        };
        let (bundle, rom) = input.image();
        let prior = node.motion.as_ref().and_then(|old| {
            old.cache.iter().find(|cached| match &track.name {
                Some(name) => {
                    cached.name.as_ref() == Some(name) && cached.exiting == track.exiting()
                }
                None => false,
            })
        });
        let Some((timing, delay_fault)) = timing(bundle, track, input, tree, prior) else {
            return Ok(());
        };
        if let Some(fault) = delay_fault
            && prior.and_then(|cached| cached.delay_fault) != delay_fault
        {
            self.delay_faults.push(fault);
        }
        if input.layer.is_some() {
            let claim = (track.transition(), track.key);
            if !self.mod_claims.contains(&claim) {
                self.mod_claims.push(claim);
            }
        }
        if track.transition() {
            if let Some(slot) = transition_slot(track) {
                for &lane in slot.lanes {
                    self.effects.transition(
                        lane,
                        TransitionSpec {
                            duration: timing.duration,
                            curve: timing.curve,
                        },
                    );
                }
            }
            return Ok(());
        }

        let restart = if track.restart_dag != NO_REF {
            let Some(value) =
                vm::evaluate_in_with(bundle, track.restart_dag, input, tree, |result, tree| {
                    result.value().to_owned_value(tree, true).ok()
                })
                .ok()
                .flatten()
            else {
                return Ok(());
            };
            Some(Some(value))
        } else {
            None
        };
        let frames = rom.owners.get(&track.frames).ok_or(rom::INVALID)?;
        let (density, font) = input.motion_units();
        let key = CacheKey {
            bundle: bundle.header().content_blake3_128,
            owner: owner.id,
            record: index,
            generation: input.mount.motion_generation,
            density,
            font,
            timing,
        };
        let previous = node
            .motion
            .as_ref()
            .and_then(|old| old.cache.iter().find(|cached| cached.key == key));
        let (animation, endpoints) = if let Some(cached) = previous {
            (Arc::clone(&cached.animation), Arc::clone(&cached.endpoints))
        } else {
            let animation = animation(bundle, frames, track, &key, input, tree)?;
            let endpoints = animation
                .tracks
                .iter()
                .enumerate()
                .filter_map(|(track, frames)| {
                    let start = frames.frames().first()?.0 > 0.0;
                    let end = frames.frames().last()?.0 < 1.0;
                    (start || end).then_some(ImplicitEndpoints { track, start, end })
                })
                .collect();
            (Arc::new(animation), endpoints)
        };
        if track.exiting() {
            self.reduced_motion = tree.tree().reduced_motion()
                || input
                    .mount
                    .environment
                    .is_some_and(|env| env.reduced_motion == Some(true));
        }
        // Track names are cascade keys. A higher-priority declaration can change phase.
        self.cache.retain(|cached| cached.name != track.name);
        self.cache.push(Cached {
            key,
            animation,
            endpoints,
            name: track.name.clone(),
            restart,
            exiting: track.exiting(),
            delay_fault,
        });
        Ok(())
    }

    // Complete omitted stops from the final computed value, after skin and Mod
    // properties have been applied. Unchanged endpoint samples reuse their track.
    pub(super) fn complete(
        &mut self,
        style: &NodeStyle,
        transform: Transform2d,
    ) -> Result<(), BundleError> {
        let mut exits = SmallVec::<[&Cached; 4]>::new();
        for cached in &mut self.cache {
            // Release the retained borrow before collecting this cache entry.
            for endpoint in cached.endpoints.iter() {
                let track = &cached.animation.tracks[endpoint.track];
                let base = underlying(track.property(), style, transform);
                let matches_base = |stop: Option<&(f32, UiValue)>, offset| {
                    stop.is_some_and(|(at, value)| *at == offset && *value == base)
                };
                if (!endpoint.start || matches_base(track.frames().first(), 0.0))
                    && (!endpoint.end || matches_base(track.frames().last(), 1.0))
                {
                    continue;
                }
                let mut stops = track.frames().to_vec();
                if endpoint.start {
                    if stops[0].0 == 0.0 {
                        stops[0].1 = base.clone();
                    } else {
                        stops.insert(0, (0.0, base.clone()));
                    }
                }
                if endpoint.end {
                    if let Some(last) = stops.last_mut().filter(|stop| stop.0 == 1.0) {
                        last.1 = base;
                    } else {
                        stops.push((1.0, base));
                    }
                }
                let property = track.property();
                Arc::make_mut(&mut cached.animation).tracks[endpoint.track] =
                    KeyframeTrack::new(property, stops).map_err(|_| rom::INVALID)?;
            }
            if cached.exiting {
                exits.push(cached);
            } else {
                self.effects.animation(
                    cached.name.clone().ok_or(rom::INVALID)?,
                    Arc::clone(&cached.animation),
                    cached.restart.take(),
                );
            }
        }
        self.effects.exit = match exits.as_slice() {
            [] => None,
            [only] => Some(Arc::clone(&only.animation)),
            _ => {
                let reduced_motion = self.reduced_motion;
                let sample = |property| underlying(property, style, transform);
                for cached in &exits {
                    let animation = &cached.animation;
                    if animation.delay == 0.0
                        && matches!(
                            animation.fill,
                            AnimationFill::Forwards | AnimationFill::Both
                        )
                    {
                        continue;
                    }
                    for track in &animation.tracks {
                        let property = track.property();
                        if !self
                            .exit_base
                            .iter()
                            .any(|(existing, _)| *existing == property)
                        {
                            self.exit_base.push((property, sample(property)));
                        }
                    }
                }
                Some(compose_exits(&exits, sample, reduced_motion)?)
            }
        };
        Ok(())
    }

    pub(super) fn take_mod_claims(&mut self) -> u32 {
        let count = self.mod_claims.len() as u32;
        self.mod_claims.clear();
        count
    }

    pub(super) fn is_empty(&self) -> bool {
        self.effects == Effects::default() && self.cache.is_empty()
    }
}

fn compose_exits(
    exits: &[&Cached],
    underlying: impl Fn(MotionProperty) -> UiValue,
    reduced_motion: bool,
) -> Result<Arc<Animation>, LoadError> {
    let mut exits = exits.iter().map(|cached| cached.animation.as_ref());
    let first = exits.next().ok_or(rom::INVALID)?;
    let same_clock = exits.clone().all(|other| {
        first.duration == other.duration
            && first.delay == other.delay
            && first.iterations == other.iterations
            && first.direction == other.direction
            && first.fill == other.fill
            && first.essential == other.essential
    });
    // The later declaration owns each shared channel. Markers and retention
    // include every surviving track name.
    let mut markers = Vec::new();
    let mut composed = if same_clock {
        let mut lanes = BTreeMap::new();
        for animation in std::iter::once(first).chain(exits) {
            markers.extend(animation.markers.iter().cloned());
            for track in &animation.tracks {
                lanes.insert(track.property(), (track, animation.curve));
            }
        }
        let tracks = lanes
            .into_values()
            .map(|(track, curve)| {
                let mut projected = track.clone();
                if curve != first.curve {
                    for (offset, _) in track.frames().iter().take(track.frames().len() - 1) {
                        projected = projected
                            .with_stop_curve(*offset, curve)
                            .map_err(|_| rom::INVALID)?;
                    }
                }
                Ok(projected)
            })
            .collect::<Result<_, LoadError>>()?;
        Animation {
            duration: first.duration,
            delay: first.delay,
            iterations: first.iterations,
            direction: first.direction,
            fill: first.fill,
            curve: first.curve,
            essential: first.essential,
            tracks,
            markers,
        }
    } else {
        let playbacks = std::iter::once(first)
            .chain(exits)
            .map(|animation| ExitPlayback::new(animation, reduced_motion))
            .collect::<Result<SmallVec<[_; 4]>, _>>()?;
        let duration = playbacks.iter().map(|clip| clip.end()).fold(0.0, f64::max);
        // Core applies this flag to the whole playhead. Only opt out when all
        // decorative playback has already collapsed or has zero elapsed time.
        let essential = playbacks.iter().any(|clip| clip.animation.essential)
            && playbacks
                .iter()
                .all(|clip| clip.animation.essential || clip.end() == 0.0);
        let mut lanes = BTreeMap::new();
        for playback in &playbacks {
            markers.extend(playback.markers(duration));
            for track in &playback.animation.tracks {
                lanes.insert(track.property(), (playback, track));
            }
        }
        let mut tracks = Vec::with_capacity(lanes.len());
        for (property, (playback, track)) in lanes {
            tracks.push(playback.track(track, &underlying(property), duration, first.curve)?);
        }
        Animation {
            duration: duration as f32,
            fill: AnimationFill::Forwards,
            curve: first.curve,
            essential,
            tracks,
            markers,
            ..Animation::default()
        }
    };
    composed
        .markers
        .sort_by(|a, b| a.offset.total_cmp(&b.offset));
    Ok(Arc::new(composed))
}

struct ExitPlayback<'a> {
    animation: &'a Animation,
    delay: f64,
    duration: f64,
    count: NonZeroU32,
    snapped: bool,
}

impl<'a> ExitPlayback<'a> {
    fn new(animation: &'a Animation, reduced_motion: bool) -> Result<Self, LoadError> {
        let AnimationIterations::Count(count) = animation.iterations else {
            return Err(rom::INVALID);
        };
        let snapped = reduced_motion && !animation.essential;
        Ok(Self {
            animation,
            delay: if snapped {
                0.0
            } else {
                f64::from(animation.delay)
            },
            duration: if snapped {
                0.0
            } else {
                f64::from(animation.duration)
            },
            count,
            snapped,
        })
    }

    fn end(&self) -> f64 {
        self.delay + self.duration * f64::from(self.count.get())
    }

    fn offset(&self, iteration: u32, fraction: f64, total: f64) -> f32 {
        if total == 0.0 {
            return 1.0;
        }
        ((self.delay + (f64::from(iteration) + fraction) * self.duration) / total) as f32
    }

    fn iterations(&self) -> impl Iterator<Item = u32> {
        // Heterogeneous clocks require explicit stops. Bound their expansion even
        // for tiny first-party durations, retaining the final iteration on time.
        // All admitted Mod iterations fit within this limit.
        const MAX_ITERATIONS: u32 = 16;
        let last = self.count.get() - 1;
        let earlier = if self.snapped {
            0
        } else {
            last.min(MAX_ITERATIONS - 1)
        };
        (0..earlier).chain(std::iter::once(last))
    }

    fn alternating(&self) -> bool {
        matches!(
            self.animation.direction,
            AnimationDirection::Alternate | AnimationDirection::AlternateReverse
        )
    }

    fn reversed(&self, iteration: u32) -> bool {
        matches!(
            self.animation.direction,
            AnimationDirection::Reverse | AnimationDirection::AlternateReverse
        ) ^ (self.alternating() && !iteration.is_multiple_of(2))
    }

    fn markers(&self, total: f64) -> impl Iterator<Item = AnimationMarker> + '_ {
        self.iterations().flat_map(move |iteration| {
            self.animation.markers.iter().filter_map(move |marker| {
                let fraction = f64::from(marker.offset);
                let at = if self.reversed(iteration) {
                    1.0 - fraction
                } else {
                    fraction
                };
                if self.snapped {
                    // An alternating reverse turn has already crossed the authored `to`.
                    if fraction != 1.0
                        || self.count.get() > 1 && self.alternating() && self.reversed(iteration)
                    {
                        return None;
                    }
                } else if self.alternating() && iteration != 0 && at == 0.0 {
                    return None;
                }
                Some(AnimationMarker {
                    offset: self.offset(iteration, at, total),
                    event: marker.event.clone(),
                })
            })
        })
    }

    fn track(
        &self,
        track: &KeyframeTrack,
        base: &UiValue,
        total: f64,
        default_curve: Curve,
    ) -> Result<KeyframeTrack, LoadError> {
        let mut stops = Vec::<(f32, UiValue, Curve)>::new();
        let mut push = |at, value: &UiValue, curve| {
            // A very short segment can collapse to a single representable stop.
            let stop = (at, value.clone(), curve);
            if let Some(last) = stops.last_mut().filter(|(offset, _, _)| *offset == at) {
                *last = stop;
            } else {
                stops.push(stop);
            }
        };
        let frames = track.frames();
        let hold = Curve::Steps(1, false);
        if self.delay > 0.0 {
            let backwards = matches!(
                self.animation.fill,
                AnimationFill::Backwards | AnimationFill::Both
            );
            let first = if self.reversed(0) {
                frames.last()
            } else {
                frames.first()
            };
            push(
                0.0,
                if backwards {
                    &first.ok_or(rom::INVALID)?.1
                } else {
                    base
                },
                hold,
            );
        }
        let last_iteration = self.count.get() - 1;
        let end = self.offset(last_iteration, 1.0, total);
        if self.duration == 0.0 {
            let last = if self.reversed(last_iteration) {
                frames.first()
            } else {
                frames.last()
            };
            let value = &last.ok_or(rom::INVALID)?.1;
            push(end, value, hold);
            if end == 0.0 && self.delay == 0.0 {
                // Core eases from a live sample across the full playhead for a
                // lone stop at zero. Give an instantaneous track its own edge.
                push(end.next_up(), value, hold);
            }
        } else {
            for iteration in self.iterations() {
                let start = self.offset(iteration, 0.0, total);
                let end = self.offset(iteration, 1.0, total);
                let last_stop = if iteration < last_iteration && !self.alternating() {
                    end.next_down().max(start)
                } else {
                    end
                };
                let reversed = self.reversed(iteration);
                let curve = if reversed {
                    reverse_curve(self.animation.curve)
                } else {
                    self.animation.curve
                };
                for (index, (forward, backward)) in
                    frames.iter().zip(frames.iter().rev()).enumerate()
                {
                    let (at, value) = if reversed {
                        (1.0 - f64::from(backward.0), &backward.1)
                    } else {
                        (f64::from(forward.0), &forward.1)
                    };
                    let curve = if index + 1 == frames.len() {
                        hold
                    } else {
                        curve
                    };
                    push(
                        self.offset(iteration, at, total).min(last_stop),
                        value,
                        curve,
                    );
                }
            }
        }
        if !self.snapped
            && end < 1.0
            && matches!(
                self.animation.fill,
                AnimationFill::None | AnimationFill::Backwards
            )
        {
            push(end.next_up(), base, hold);
        }
        let mut curves = SmallVec::<[_; 4]>::new();
        let last = stops.last().map(|(at, _, _)| *at);
        let frames = stops
            .into_iter()
            .map(|(at, value, curve)| {
                if Some(at) != last && curve != default_curve {
                    curves.push((at, curve));
                }
                (at, value)
            })
            .collect();
        let mut track = KeyframeTrack::new(track.property(), frames).map_err(|_| rom::INVALID)?;
        for (at, curve) in curves {
            track = track.with_stop_curve(at, curve).map_err(|_| rom::INVALID)?;
        }
        Ok(track)
    }
}

fn reverse_curve(curve: Curve) -> Curve {
    match curve {
        Curve::CubicBezier(x1, y1, x2, y2) => {
            Curve::CubicBezier(1.0 - x2, 1.0 - y2, 1.0 - x1, 1.0 - y1)
        }
        Curve::Steps(count, jump_start) => Curve::Steps(count, !jump_start),
        // Core's spring curve starts at rest. The shared forward playhead cannot
        // express the time reversal of that oscillator as another spring segment.
        Curve::Spring { .. } | Curve::Linear => curve,
    }
}

fn transition_slot(track: &MotionTrack) -> Option<&'static Slot> {
    SLOTS.iter().find(|slot| blake3_64(slot.key) == track.key)
}

pub(super) fn choreography_animation(
    track: &MotionTrack,
    input: &Inputs<'_>,
    tree: &mut UiTree,
) -> Result<(Animation, &'static [MotionProperty]), BundleError> {
    let (bundle, rom) = input.image();
    let tree = &mut vm::Scratch::Live(tree);
    let (timing, fault) = timing(bundle, track, input, tree, None).ok_or(rom::INVALID)?;
    if fault.is_some() {
        return Err(rom::INVALID.into());
    }
    if track.transition() {
        let lanes = transition_slot(track).ok_or(rom::INVALID)?.lanes;
        return Ok((
            Animation {
                duration: timing.duration,
                delay: (timing.delay_ms / 1000.0) as f32,
                curve: timing.curve,
                ..Default::default()
            },
            lanes,
        ));
    }
    let frames = rom
        .owners
        .get(&track.frames)
        .filter(|owner| owner.records[0].tag == rom::KEYFRAMES)
        .ok_or(rom::INVALID)?;
    let (density, font) = input.motion_units();
    let key = CacheKey {
        bundle: bundle.header().presentation_hash,
        owner: frames.id,
        record: track.record,
        generation: 0,
        density,
        font,
        timing,
    };
    Ok((animation(bundle, frames, track, &key, input, tree)?, &[]))
}

fn timing(
    bundle: &FretBundle,
    track: &MotionTrack,
    input: &Inputs<'_>,
    tree: &mut vm::Scratch<'_>,
    prior: Option<&Cached>,
) -> Option<(Timing, Option<DelayFault>)> {
    let number = |dag, fallback, tree: &mut vm::Scratch<'_>| {
        if dag == NO_REF || bundle.header().role == BundleRole::Mod {
            return Ok(f64::from(fallback));
        }
        vm::evaluate_in_with(bundle, dag, input, tree, |result, _| {
            let value = result.value();
            value
                .as_f64()
                .or_else(|| value.as_i64().map(|n| n as f64))
                .ok_or(vm::VmFault::Type)
        })?
    };
    let duration_ms = number(track.duration_dag, track.duration_ms, tree).ok()?;
    let count = if track.flags & rom::MOTION_INFINITE != 0 {
        1.0
    } else {
        number(track.iterations_dag, track.iterations, tree).ok()?
    };
    if duration_ms < 0.0 || count.fract() != 0.0 || !(1.0..f64::from(u32::MAX)).contains(&count) {
        return None;
    }
    let infinite = track.flags & rom::MOTION_INFINITE != 0;
    if infinite && (track.exiting() || duration_ms == 0.0 || track.restart_dag != NO_REF) {
        return None;
    }
    let limit = if track.exiting() {
        FINITE_EXIT_SECONDS
    } else {
        FINITE_MOTION_SECONDS
    } as f64
        * 1000.0;
    let max_delay = limit - if infinite { 0.0 } else { duration_ms * count };
    if max_delay < 0.0 {
        return None;
    }
    let fallback = || {
        prior
            .map_or(0.0, |previous| previous.key.timing.delay_ms)
            .min(max_delay)
    };
    let (delay_ms, fault) = match number(track.delay_dag, track.delay_ms, tree) {
        Ok(delay) if (0.0..=max_delay).contains(&delay) => (delay, None),
        Ok(delay) => (fallback(), Some(DelayFault::Range(delay))),
        Err(vm::VmFault::ZeroDivisor) => (fallback(), Some(DelayFault::ZeroDivisor)),
        Err(_) => (fallback(), None),
    };
    let curve = if track.curve_dag == NO_REF {
        EASE_OUT
    } else {
        vm::evaluate_in_with(bundle, track.curve_dag, input, tree, |value, _| {
            curve(value.value(), bundle.header().role == BundleRole::Mod)
        })
        .ok()
        .flatten()?
    };
    let iterations = if infinite {
        AnimationIterations::Infinite
    } else {
        AnimationIterations::Count(NonZeroU32::new(count as u32)?)
    };
    if input
        .mount
        .environment
        .is_some_and(|env| env.reduced_motion == Some(true))
        && track.flags & rom::MOTION_KEEP == 0
    {
        return Some((
            Timing {
                duration: 0.0,
                delay_ms: 0.0,
                curve,
                iterations: AnimationIterations::Count(NonZeroU32::MIN),
            },
            fault,
        ));
    }
    Some((
        Timing {
            duration: (duration_ms / 1000.0) as f32,
            delay_ms,
            iterations,
            curve,
        },
        fault,
    ))
}

fn curve(value: vm::ValueRef<'_>, is_mod: bool) -> Option<Curve> {
    if let Some(curve) = [
        ("linear", Curve::Linear),
        ("ease", Curve::CubicBezier(0.25, 0.1, 0.25, 1.0)),
        ("ease_in", Curve::CubicBezier(0.42, 0.0, 1.0, 1.0)),
        ("ease_out", EASE_OUT),
        ("ease_in_out", Curve::CubicBezier(0.42, 0.0, 0.58, 1.0)),
    ]
    .into_iter()
    .find_map(|(name, curve)| style::variant(value, name).then_some(curve))
    {
        return Some(curve);
    }
    let kind = value.field(0)?;
    let number = |index| style::number(value.field(index)?);
    let curve = if style::variant(kind, "cubic_bezier") && value.len() == Some(5) {
        let bound = |n: f32| if is_mod { n.clamp(0.0, 1.0) } else { n };
        Curve::CubicBezier(number(1)?, bound(number(2)?), number(3)?, bound(number(4)?))
    } else if style::variant(kind, "spring") && value.len() == Some(3) {
        let response = number(1)?;
        let response = if value.field(1)?.ty() == fret_loader::TY_DURATION_ID {
            response / 1000.0
        } else {
            response
        };
        let damping = number(2)?;
        if damping < 0.0 {
            return None;
        }
        Curve::Spring {
            response,
            damping: if is_mod { damping.max(1.0) } else { damping },
        }
    } else if style::variant(kind, "steps") && value.len() == Some(3) {
        let count = u16::try_from(value.field(1)?.as_i64()?).ok()?;
        let edge = value.field(2)?;
        if !style::variant(edge, "start") && !style::variant(edge, "end") {
            return None;
        }
        Curve::Steps(count, style::variant(edge, "start"))
    } else {
        return None;
    };
    curve.is_valid().then_some(curve)
}

fn animation(
    bundle: &FretBundle,
    frames: &Owner,
    track: &MotionTrack,
    key: &CacheKey,
    input: &Inputs<'_>,
    tree: &mut vm::Scratch<'_>,
) -> Result<Animation, BundleError> {
    let mut lanes = BTreeMap::<MotionProperty, Vec<(f32, UiValue)>>::new();
    let mut markers = Vec::new();
    let is_mod = bundle.header().role == BundleRole::Mod;
    for point in &frames.frames {
        for (_, record) in frames.children(point.record) {
            if record.tag == rom::EMIT
                && !is_mod
                && let Some(id) = bundle
                    .string(record.symbol)
                    .and_then(|name| input.mount.bus.marker_action(name))
            {
                markers.push(AnimationMarker {
                    offset: point.position,
                    event: MarkerEvent::Emit(id),
                });
            }
            if record.tag != rom::PROPERTY {
                continue;
            }
            for binding in frames.refs(record) {
                let name = bundle.string(binding.name).ok_or(rom::INVALID)?;
                let Some(slot) = SLOTS.iter().find(|slot| slot.name == name) else {
                    continue;
                };
                verify_frame_value(bundle, binding)?;
                vm::evaluate_in_with(bundle, binding.dag, input, tree, |value, _| {
                    let value = value.value();
                    for &lane in slot.lanes {
                        let Some(value) = sample(lane, value, key.density, key.font, is_mod) else {
                            continue;
                        };
                        let stops = lanes.entry(lane).or_default();
                        if let Some((_, old)) =
                            stops.last_mut().filter(|(at, _)| *at == point.position)
                        {
                            *old = value;
                        } else {
                            stops.push((point.position, value));
                        }
                    }
                })
                .map_err(|_| rom::INVALID)?;
            }
        }
    }
    let tracks = lanes
        .into_iter()
        .map(|(lane, stops)| KeyframeTrack::new(lane, stops).map_err(|_| rom::INVALID))
        .collect::<Result<_, _>>()?;
    let fill = match (track.flags >> 4) & 3 {
        1 => AnimationFill::Forwards,
        2 => AnimationFill::Backwards,
        3 => AnimationFill::Both,
        _ => AnimationFill::None,
    };
    let direction = match (track.flags >> 6) & 3 {
        1 => AnimationDirection::Reverse,
        2 => AnimationDirection::Alternate,
        3 => AnimationDirection::AlternateReverse,
        _ => AnimationDirection::Normal,
    };
    let Timing {
        duration,
        delay_ms,
        iterations,
        curve,
    } = key.timing;
    Ok(Animation {
        duration,
        delay: (delay_ms / 1000.0) as f32,
        iterations,
        curve,
        fill,
        direction,
        essential: track.flags & rom::MOTION_KEEP != 0,
        tracks,
        markers,
    })
}

fn verify_frame_value(bundle: &FretBundle, binding: rom::Binding) -> Result<(), LoadError> {
    if binding.taint != TAINT_PUBLIC
        || bundle.dag(binding.dag).is_none_or(|dag| {
            dag.sources()
                .any(|source| source.opcode != OP_LOAD_TOKEN || source.a < 2)
        })
    {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }
    Ok(())
}

fn underlying(lane: MotionProperty, style: &NodeStyle, transform: Transform2d) -> UiValue {
    use MotionProperty as P;
    let scalar = match lane {
        P::Background => return UiValue::Color(style.background),
        P::TextColor => return UiValue::Color(style.text_color),
        P::BorderColor => return UiValue::Color(style.border_color),
        P::Opacity => style.opacity,
        P::TranslateX => transform.translate[0],
        P::TranslateY => transform.translate[1],
        P::Rotation => transform.rotation,
        P::ScaleX => transform.scale[0],
        P::ScaleY => transform.scale[1],
        P::OriginX => transform.origin[0],
        P::OriginY => transform.origin[1],
        _ => return UiValue::Null,
    };
    UiValue::F64(f64::from(scalar))
}

fn sample(
    lane: MotionProperty,
    value: vm::ValueRef<'_>,
    density: f32,
    font: f32,
    is_mod: bool,
) -> Option<UiValue> {
    use MotionProperty as P;
    if matches!(lane, P::Background | P::TextColor | P::BorderColor) {
        return value.as_color().map(UiValue::Color);
    }
    let n = match lane {
        P::TranslateX | P::TranslateY => match value.as_length()?.to_core(density)? {
            fret_core::layout::Length::Px(n) => n,
            fret_core::layout::Length::Rem(n) if !is_mod => n * font,
            _ => return None,
        },
        P::OriginX => style::number(value.field(0)?)?,
        P::OriginY => style::number(value.field(1)?)?,
        _ => style::number(value)?,
    };
    if !n.is_finite() {
        return None;
    }
    let n = match lane {
        P::TranslateX | P::TranslateY if is_mod => n.clamp(-16.0 * density, 16.0 * density),
        P::Rotation if is_mod => n.clamp(-15.0f32.to_radians(), 15.0f32.to_radians()),
        P::ScaleX | P::ScaleY if is_mod => n.clamp(0.5, 1.5),
        P::OriginX | P::OriginY | P::Opacity => n.clamp(0.0, 1.0),
        _ => n,
    };
    Some(UiValue::F64(f64::from(n)))
}

pub(super) fn project_transform(
    transform: &mut Option<Transform2d>,
    name: &str,
    value: vm::ValueRef<'_>,
    units: (f32, f32),
    is_mod: bool,
) {
    use MotionProperty as P;
    let Some(slot) = SLOTS
        .iter()
        .find(|slot| slot.caps == TRANSFORM && slot.name == name)
    else {
        return;
    };
    for &lane in slot.lanes {
        let Some(n) = sample(lane, value, units.0, units.1, is_mod).and_then(|v| v.as_f64()) else {
            continue;
        };
        let next = transform.get_or_insert_with(Transform2d::default);
        let target = match lane {
            P::TranslateX => &mut next.translate[0],
            P::TranslateY => &mut next.translate[1],
            P::Rotation => &mut next.rotation,
            P::ScaleX => &mut next.scale[0],
            P::ScaleY => &mut next.scale[1],
            P::OriginX => &mut next.origin[0],
            P::OriginY => &mut next.origin[1],
            _ => continue,
        };
        *target = n as f32;
    }
}

pub(super) fn validate_mod(
    bundle: &FretBundle,
    rom: &rom::Templates,
    entry: &rom::Override,
) -> Result<(), BundleError> {
    for track in entry.owner.motion.values() {
        let required = if track.transition() {
            transition_slot(track)
                .ok_or(LoadError::ModPolicyOrBoundsViolation)?
                .caps
        } else {
            let frames = rom
                .owners
                .get(&track.frames)
                .filter(|owner| {
                    owner
                        .records
                        .first()
                        .is_some_and(|record| record.tag == rom::KEYFRAMES)
                })
                .ok_or(rom::INVALID)?;
            let mut caps = 0;
            for binding in frames
                .frames
                .iter()
                .flat_map(|point| frames.children(point.record))
                .filter(|(_, record)| record.tag == rom::PROPERTY)
                .flat_map(|(_, record)| frames.refs(record))
            {
                verify_frame_value(bundle, binding)?;
                let name = bundle.string(binding.name).ok_or(rom::INVALID)?;
                caps |= SLOTS
                    .iter()
                    .find(|slot| slot.name == name)
                    .ok_or(LoadError::ModPolicyOrBoundsViolation)?
                    .caps;
            }
            caps
        };
        if (required | MOTION) & !entry.caps != 0 {
            return Err(mount_error(
                "W602",
                "override motion lacks its required capability",
            ));
        }
    }
    Ok(())
}
