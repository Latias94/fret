//! Projects ABI v1 motion tracks onto the tree's caller-ticked playheads.

use std::{collections::BTreeMap, num::NonZeroU32, sync::Arc};

use fret_core::{
    NodeStyle, Transform2d, UiTree,
    behaviors::{
        Animation, AnimationDirection, AnimationFill, AnimationIterations, AnimationMarker, Curve,
        KeyframeTrack, MarkerEvent, MotionProperty, TransitionSpec,
    },
};
use fret_loader::{
    BundleRole, LoadError, OP_LOAD_TOKEN, TAINT_PUBLIC,
    schema::{AnimProp, CAP_MOTION},
};
use fret_render::BoxShadow;
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    UiValue,
    motion::{Effects, FINITE_EXIT_SECONDS, FINITE_MOTION_SECONDS},
};

use super::{
    BundleError, FretBundle, Retained, mount_error, paint,
    rom::{self, MotionTrack, NO_REF, Owner},
    style::{self, Inputs, PixelUnits},
    vm,
};

const EASE_OUT: Curve = Curve::CubicBezier(0.0, 0.0, 0.58, 1.0);

const fn lanes(prop: AnimProp) -> &'static [MotionProperty] {
    use MotionProperty as P;
    match prop {
        AnimProp::Opacity => &[P::Opacity],
        AnimProp::Bg => &[P::Background],
        AnimProp::BorderColor => &[P::BorderColor],
        AnimProp::Tint => &[P::Tint],
        AnimProp::BoxShadow => &[
            P::ShadowOffsetX,
            P::ShadowOffsetY,
            P::ShadowBlur,
            P::ShadowSpread,
            P::ShadowColor,
            P::InsetShadowOffsetX,
            P::InsetShadowOffsetY,
            P::InsetShadowBlur,
            P::InsetShadowSpread,
            P::InsetShadowColor,
        ],
        AnimProp::Color => &[P::TextColor],
        AnimProp::Transform => &[
            P::TranslateX,
            P::TranslateY,
            P::TranslateZ,
            P::ScaleX,
            P::ScaleY,
            P::Rotation,
            P::SkewX,
            P::SkewY,
            P::RotateX,
            P::RotateY,
            P::Perspective,
            P::OriginX,
            P::OriginY,
        ],
        AnimProp::X => &[P::TranslateX],
        AnimProp::Y => &[P::TranslateY],
        AnimProp::Rotate => &[P::Rotation],
        AnimProp::Scale => &[P::ScaleX, P::ScaleY],
        AnimProp::ScaleX => &[P::ScaleX],
        AnimProp::ScaleY => &[P::ScaleY],
        AnimProp::Pivot => &[P::OriginX, P::OriginY],
        AnimProp::OriginX => &[P::OriginX],
        AnimProp::OriginY => &[P::OriginY],
    }
}

#[derive(Debug, Default)]
pub(super) struct Projection {
    pub(super) effects: Effects,
    cache: SmallVec<[Cached; 4]>,
    mod_claims: SmallVec<[(bool, u64); 4]>,
    pub(super) delay_faults: SmallVec<[DelayFault; 2]>,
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
    playback: Option<Arc<Animation>>,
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
    iterations: f64,
    snap: bool,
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
            if let Some(prop) = AnimProp::from_dot_hash(track.key) {
                for &lane in lanes(prop) {
                    self.effects.transition(
                        lane,
                        TransitionSpec {
                            duration: if timing.snap { 0.0 } else { timing.duration },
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
        let (animation, endpoints, playback) = if let Some(cached) = previous {
            (
                Arc::clone(&cached.animation),
                Arc::clone(&cached.endpoints),
                cached.playback.clone(),
            )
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
            (Arc::new(animation), endpoints, None)
        };
        // Track names are cascade keys. A higher-priority declaration can change phase.
        self.cache.retain(|cached| cached.name != track.name);
        self.cache.push(Cached {
            key,
            animation,
            playback,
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
        for cached in &mut self.cache {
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
                cached.playback = None;
                Arc::make_mut(&mut cached.animation).tracks[endpoint.track] =
                    KeyframeTrack::new(property, stops).map_err(|_| rom::INVALID)?;
            }
            if cached.playback.is_none()
                && cached.key.timing.iterations.is_finite()
                && (cached.key.timing.iterations < 1.0
                    || cached.key.timing.iterations.fract() != 0.0)
            {
                cached.playback = Some(Arc::new(fractional_animation(
                    &cached.animation,
                    &cached.key.timing,
                )?));
            }
            let animation = cached.playback.as_ref().unwrap_or(&cached.animation);
            if cached.exiting {
                self.effects
                    .exit_animation(cached.name.clone(), Arc::clone(animation));
            } else {
                self.effects.animation(
                    cached.name.clone().ok_or(rom::INVALID)?,
                    Arc::clone(animation),
                    cached.restart.take(),
                );
            }
        }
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
        let lanes = lanes(AnimProp::from_dot_hash(track.key).ok_or(rom::INVALID)?);
        return Ok((
            Animation {
                duration: if timing.snap { 0.0 } else { timing.duration },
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
    let mut animation = animation(bundle, frames, track, &key, input, tree)?;
    let iterations = key.timing.iterations;
    if iterations.is_finite() && (iterations < 1.0 || iterations.fract() != 0.0) {
        animation = fractional_animation(&animation, &key.timing)?;
    }
    Ok((animation, &[]))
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
    if duration_ms < 0.0 || !(0.0..=16.0).contains(&count) || duration_ms == 0.0 && count > 1.0 {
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
    // Core applies the tree preference to live playheads and transitions.
    let snap = input.environment_reduces_motion() && track.flags & rom::MOTION_KEEP == 0;
    Some((
        Timing {
            duration: (duration_ms / 1000.0) as f32,
            delay_ms: if snap { 0.0 } else { delay_ms },
            iterations: if infinite { f64::INFINITY } else { count },
            snap,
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
    let mut samples = BTreeMap::<MotionProperty, Vec<(f32, UiValue)>>::new();
    let mut markers = Vec::new();
    let is_mod = bundle.header().role == BundleRole::Mod;
    let mut view = vm::VmInputs::viewport(input)
        .unwrap_or_else(|| fret_core::layout::ViewportMetrics::new([0.0; 2]));
    view.root_font_size = key.font;
    let units = PixelUnits {
        density: key.density,
        view,
        percent_basis: 0.0,
    };
    let mod_blur_limit = input.layer.map(|layer| layer.summary.max_blur_radius_dp);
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
                let Some(prop) = AnimProp::from_name(name) else {
                    continue;
                };
                verify_frame_value(bundle, binding)?;
                vm::evaluate_in_with(bundle, binding.dag, input, tree, |value, _| {
                    let value = value.value();
                    for &lane in lanes(prop) {
                        let Some(value) = sample(prop, lane, value, input, units, mod_blur_limit)
                        else {
                            continue;
                        };
                        let stops = samples.entry(lane).or_default();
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
    let tracks = samples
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
        snap,
    } = key.timing;
    Ok(Animation {
        duration: if snap
            && (iterations >= 1.0 && iterations.fract() == 0.0 || iterations.is_infinite())
        {
            0.0
        } else {
            duration
        },
        delay: (delay_ms / 1000.0) as f32,
        iterations: if iterations.is_infinite() && !snap {
            AnimationIterations::Infinite
        } else {
            let count = if snap { 1 } else { iterations.max(1.0) as u32 };
            AnimationIterations::Count(NonZeroU32::new(count).ok_or(rom::INVALID)?)
        },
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

// Core playheads repeat whole iterations. Lay out the complete cycles and the
// final partial cycle on one normalized track, keeping the caller's clock.
fn fractional_animation(base: &Animation, timing: &Timing) -> Result<Animation, BundleError> {
    let Timing {
        iterations, snap, ..
    } = *timing;
    let cycles = iterations.ceil() as u32;
    let mut markers = Vec::new();
    for cycle in 0..cycles {
        let reverse = reversed(base.direction, cycle);
        for index in 0..base.markers.len() {
            let index = if reverse {
                base.markers.len() - index - 1
            } else {
                index
            };
            let marker = &base.markers[index];
            let at = if reverse {
                1.0 - marker.offset
            } else {
                marker.offset
            };
            if at == 0.0
                && cycle > 0
                && matches!(
                    base.direction,
                    AnimationDirection::Alternate | AnimationDirection::AlternateReverse
                )
            {
                continue;
            }
            let time = f64::from(cycle) + f64::from(at);
            if time <= iterations {
                markers.push(AnimationMarker {
                    offset: (time / iterations) as f32,
                    event: marker.event.clone(),
                });
            }
        }
    }
    let tracks = base
        .tracks
        .iter()
        .map(|track| fractional_track(track, base, iterations))
        .collect::<Result<_, _>>()?;
    Ok(Animation {
        duration: if snap {
            0.0
        } else {
            (f64::from(base.duration) * iterations) as f32
        },
        delay: base.delay,
        curve: Curve::Linear,
        fill: base.fill,
        essential: base.essential,
        tracks,
        markers,
        ..Animation::default()
    })
}

fn reversed(direction: AnimationDirection, cycle: u32) -> bool {
    match direction {
        AnimationDirection::Normal => false,
        AnimationDirection::Reverse => true,
        AnimationDirection::Alternate => !cycle.is_multiple_of(2),
        AnimationDirection::AlternateReverse => cycle.is_multiple_of(2),
    }
}

fn fractional_track(
    track: &KeyframeTrack,
    base: &Animation,
    iterations: f64,
) -> Result<KeyframeTrack, BundleError> {
    let timing = TransitionSpec {
        duration: base.duration,
        curve: base.curve,
    };
    let property = track.property();
    let sample = |at| {
        let [x, y, z, a] = track.sample_at(at, timing).ok_or(rom::INVALID)?;
        use MotionProperty as P;
        Ok::<_, LoadError>(
            if matches!(
                property,
                P::Background
                    | P::TextColor
                    | P::BorderColor
                    | P::Tint
                    | P::ShadowColor
                    | P::InsetShadowColor
            ) {
                let color = if a > 0.0 {
                    fret_render::Color::from_linear(x / a, y / a, z / a, a)
                } else {
                    fret_render::Color::TRANSPARENT
                };
                UiValue::Color(color)
            } else {
                UiValue::F64(f64::from(x))
            },
        )
    };
    if iterations == 0.0 {
        let at = if reversed(base.direction, 0) {
            1.0
        } else {
            0.0
        };
        return KeyframeTrack::new(property, vec![(0.0, sample(at)?)])
            .map_err(|_| rom::INVALID.into());
    }
    let frames = track.frames();
    let value = |at: f32| -> Result<_, LoadError> {
        frames
            .binary_search_by(|(time, _)| time.total_cmp(&at))
            .map_or_else(|_| sample(at), |index| Ok(frames[index].1.clone()))
    };
    let mut stops = Vec::<(f32, UiValue)>::new();
    let mut curves = Vec::new();
    for cycle in 0..iterations.ceil() as u32 {
        let backwards = reversed(base.direction, cycle);
        let progress = |at: f32| if backwards { 1.0 - at } else { at };
        let remaining = (iterations - f64::from(cycle)).min(1.0) as f32;
        let position = |at: f32| ((f64::from(cycle) + f64::from(at)) / iterations).min(1.0) as f32;
        let start = position(0.0);
        let initial = value(progress(0.0))?;
        if let Some((old, previous)) = stops.last_mut().filter(|(old, _)| *old == start) {
            if *previous != initial {
                // A non-alternating repeat jumps at its cycle boundary.
                *old = start.next_down();
                stops.push((start, initial));
            }
        } else {
            stops.push((start, initial));
        }
        let points = (0..frames.len())
            .map(|index| {
                let index = if backwards {
                    frames.len() - 1 - index
                } else {
                    index
                };
                progress(frames[index].0)
            })
            .filter(|at| *at > 0.0 && *at < 1.0)
            .chain(std::iter::once(1.0));
        let mut from = 0.0;
        for end in points {
            let to = end.min(remaining);
            let complete = to == end;
            let easing = match base.curve {
                Curve::Linear => Some(Curve::Linear),
                Curve::CubicBezier(x1, y1, x2, y2) if complete && backwards => {
                    Some(Curve::CubicBezier(1.0 - x2, 1.0 - y2, 1.0 - x1, 1.0 - y1))
                }
                Curve::Steps(count, start) if complete && backwards => {
                    Some(Curve::Steps(count, !start))
                }
                Curve::Spring { response, damping } if complete && !backwards => {
                    Some(Curve::Spring {
                        response: response / iterations as f32,
                        damping,
                    })
                }
                curve if complete && !matches!(curve, Curve::Spring { .. }) => Some(curve),
                _ => None,
            };
            if let Some(curve) = easing {
                curves.push((position(from), curve));
            } else {
                // The core curve types cannot encode a partial spring or arbitrary
                // subrange of an easing function. Sample the original segment.
                for part in 1..32 {
                    let at = from + (to - from) * (part as f32 / 32.0);
                    let time = position(at);
                    if stops.last().is_none_or(|(last, _)| *last < time) && time < position(to) {
                        stops.push((time, sample(progress(at))?));
                    }
                }
            }
            let time = position(to);
            let next = if complete {
                value(progress(to))?
            } else {
                sample(progress(to))?
            };
            if let Some((_, old)) = stops.last_mut().filter(|(at, _)| *at == time) {
                *old = next;
            } else {
                stops.push((time, next));
            }
            if to == remaining {
                break;
            }
            from = to;
        }
    }
    let mut track = KeyframeTrack::new(property, stops).map_err(|_| rom::INVALID)?;
    for (offset, curve) in curves
        .into_iter()
        .filter(|(_, curve)| *curve != Curve::Linear)
    {
        track = track
            .with_stop_curve(offset, curve)
            .map_err(|_| rom::INVALID)?;
    }
    Ok(track)
}

fn underlying(lane: MotionProperty, style: &NodeStyle, transform: Transform2d) -> UiValue {
    use MotionProperty as P;
    if let Some(inset) = shadow_inset(lane) {
        let shadow = style
            .decoration
            .as_ref()
            .and_then(|paint| paint.shadows.iter().find(|shadow| shadow.inset == inset))
            .copied()
            .unwrap_or_default();
        return shadow_sample(lane, shadow);
    }
    if let Some(value) = transform_lane(&mut { transform }, lane) {
        return UiValue::F64(f64::from(*value));
    }
    let scalar = match lane {
        P::Background => return UiValue::Color(style.background),
        P::TextColor => return UiValue::Color(style.text_color),
        P::BorderColor => return UiValue::Color(style.border_color),
        P::Tint => return UiValue::Color(style.tint),
        P::Opacity => style.opacity,
        _ => return UiValue::Null,
    };
    UiValue::F64(f64::from(scalar))
}

fn sample(
    prop: AnimProp,
    lane: MotionProperty,
    value: vm::ValueRef<'_>,
    input: &Inputs<'_>,
    units: PixelUnits,
    mod_blur_limit: Option<f32>,
) -> Option<UiValue> {
    use MotionProperty as P;
    let is_mod = mod_blur_limit.is_some();
    if let Some(inset) = shadow_inset(lane) {
        let shadow = paint::box_shadow(
            value,
            units.density,
            units.view.root_font_size,
            mod_blur_limit,
        )
        .filter(|shadow| shadow.inset == inset)
        .unwrap_or_default();
        return Some(shadow_sample(lane, shadow));
    }
    if value.is_null() == Ok(true) {
        return Some(underlying(
            lane,
            &NodeStyle::default(),
            Transform2d::default(),
        ));
    }
    if matches!(
        lane,
        P::Background | P::TextColor | P::BorderColor | P::Tint
    ) {
        return value.as_color().map(UiValue::Color);
    }
    let value = if prop == AnimProp::Transform {
        transform_field(value, lane, input)?
    } else {
        value
    };
    if value.is_null() == Ok(true) {
        return transform_lane(&mut Transform2d::default(), lane)
            .map(|value| UiValue::F64(f64::from(*value)));
    }
    let n = match lane {
        P::TranslateX | P::TranslateY if is_mod => {
            match value.as_length()?.to_core(units.density)? {
                fret_core::layout::Length::Px(n) => n,
                _ => return None,
            }
        }
        P::TranslateX | P::TranslateY | P::TranslateZ | P::Perspective => {
            units.pixels(value.as_length()?)?
        }
        P::OriginX => style::number(value.field(0).unwrap_or(value))?,
        P::OriginY => style::number(value.field(1).unwrap_or(value))?,
        _ => style::number(value)?,
    };
    if !n.is_finite() {
        return None;
    }
    let n = match lane {
        P::TranslateX | P::TranslateY if is_mod => {
            n.clamp(-16.0 * units.density, 16.0 * units.density)
        }
        P::Rotation if is_mod => n.clamp(-15.0f32.to_radians(), 15.0f32.to_radians()),
        P::ScaleX | P::ScaleY if is_mod => n.clamp(0.5, 1.5),
        P::OriginX | P::OriginY | P::Opacity => n.clamp(0.0, 1.0),
        _ => n,
    };
    Some(UiValue::F64(f64::from(n)))
}

fn transform_field<'a>(
    value: vm::ValueRef<'a>,
    lane: MotionProperty,
    input: &Inputs<'_>,
) -> Option<vm::ValueRef<'a>> {
    use MotionProperty as P;
    let fields = input
        .layer
        .is_none()
        .then(|| {
            input
                .mount
                .record_fields
                .get(&(value.ty() & !fret_loader::NULLABLE_TYPE_BIT))
        })
        .flatten();
    if fields.is_none() {
        // A Mod's ROM omits App field metadata. Two lengths in this record are x and y.
        return match lane {
            P::TranslateX | P::TranslateY
                if value.len() == Some(2)
                    && value.field(0)?.as_length().is_some()
                    && value.field(1)?.as_length().is_some() =>
            {
                value.field(usize::from(lane == P::TranslateY))
            }
            _ => None,
        };
    }
    let fields = fields?;
    let field = |name: &str| value.field(fields.iter().position(|field| field.as_str() == name)?);
    match lane {
        P::TranslateX => field("x"),
        P::TranslateY => field("y"),
        P::TranslateZ => field("translate_z"),
        P::Rotation => field("rotate"),
        P::SkewX => field("skew_x"),
        P::SkewY => field("skew_y"),
        P::RotateX => field("rotate_x"),
        P::RotateY => field("rotate_y"),
        P::Perspective => field("perspective"),
        P::ScaleX => field("scale_x").or_else(|| field("scale")),
        P::ScaleY => field("scale_y").or_else(|| field("scale")),
        P::OriginX => field("origin_x").or_else(|| field("pivot")),
        P::OriginY => field("origin_y").or_else(|| field("pivot")),
        _ => None,
    }
}

fn transform_lane(transform: &mut Transform2d, lane: MotionProperty) -> Option<&mut f32> {
    use MotionProperty as P;
    Some(match lane {
        P::TranslateX => &mut transform.translate[0],
        P::TranslateY => &mut transform.translate[1],
        P::TranslateZ => &mut transform.translate_z,
        P::Rotation => &mut transform.rotation,
        P::SkewX => &mut transform.skew[0],
        P::SkewY => &mut transform.skew[1],
        P::RotateX => &mut transform.rotate_x,
        P::RotateY => &mut transform.rotate_y,
        P::Perspective => &mut transform.perspective,
        P::ScaleX => &mut transform.scale[0],
        P::ScaleY => &mut transform.scale[1],
        P::OriginX => &mut transform.origin[0],
        P::OriginY => &mut transform.origin[1],
        _ => return None,
    })
}

fn shadow_inset(lane: MotionProperty) -> Option<bool> {
    use MotionProperty as P;
    match lane {
        P::ShadowOffsetX | P::ShadowOffsetY | P::ShadowBlur | P::ShadowSpread | P::ShadowColor => {
            Some(false)
        }
        P::InsetShadowOffsetX
        | P::InsetShadowOffsetY
        | P::InsetShadowBlur
        | P::InsetShadowSpread
        | P::InsetShadowColor => Some(true),
        _ => None,
    }
}

fn shadow_sample(lane: MotionProperty, shadow: BoxShadow) -> UiValue {
    use MotionProperty as P;
    let value = match lane {
        P::ShadowOffsetX | P::InsetShadowOffsetX => shadow.offset[0],
        P::ShadowOffsetY | P::InsetShadowOffsetY => shadow.offset[1],
        P::ShadowBlur | P::InsetShadowBlur => shadow.blur,
        P::ShadowSpread | P::InsetShadowSpread => shadow.spread,
        P::ShadowColor | P::InsetShadowColor => return UiValue::Color(shadow.color),
        _ => return UiValue::Null,
    };
    UiValue::F64(f64::from(value))
}

pub(super) fn project_transform(
    transform: &mut Option<Transform2d>,
    prop: AnimProp,
    value: vm::ValueRef<'_>,
    input: &Inputs<'_>,
    units: PixelUnits,
) {
    let null = value.is_null() == Ok(true);
    if null && prop == AnimProp::Transform {
        *transform = None;
    }
    if null && transform.is_none() {
        return;
    }
    let mod_blur_limit = input.layer.map(|layer| layer.summary.max_blur_radius_dp);
    for &lane in lanes(prop) {
        let Some(n) =
            sample(prop, lane, value, input, units, mod_blur_limit).and_then(|v| v.as_f64())
        else {
            continue;
        };
        if let Some(target) =
            transform_lane(transform.get_or_insert_with(Transform2d::default), lane)
        {
            *target = n as f32;
        }
    }
}

pub(super) fn validate_mod(
    bundle: &FretBundle,
    rom: &rom::Templates,
    entry: &rom::Override,
) -> Result<(), BundleError> {
    for track in entry.owner.motion.values() {
        let required = if track.transition() {
            AnimProp::from_dot_hash(track.key)
                .ok_or(LoadError::ModPolicyOrBoundsViolation)?
                .mod_cap()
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
                caps |= AnimProp::from_name(name)
                    .ok_or(LoadError::ModPolicyOrBoundsViolation)?
                    .mod_cap();
            }
            caps
        };
        if (required | CAP_MOTION) & !entry.caps != 0 {
            return Err(mount_error(
                "W602",
                "override motion lacks its required capability",
            ));
        }
    }
    Ok(())
}
