use std::{
    collections::BTreeSet,
    num::NonZeroU32,
    ops::Bound::{Excluded, Unbounded},
    sync::Arc,
    time::Duration,
};

use fret_render::{BoxShadow, Color, QuadDecoration};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use thiserror::Error;

use super::finite;
use crate::{
    ChangeSource, DirtyFlags, EventKind, NodeId, NodeStyle, SeatId, Transform2d, UiTree, UiValue,
    tree::{
        accessors, records,
        style::{
            ShadowField, ShadowProperty, ShadowValue, StyleColumns, edit_decoration, edit_shadow,
            has_primary_shadow, primary_shadow, remove_primary_shadow,
        },
    },
    value::update,
};

mod flip;
mod marker;
mod material;
mod spring;
pub use marker::{AnimationMarker, MarkerEvent};
use marker::{MarkerBudget, MarkerCursor};
pub use material::MaterialParam;
use material::MaterialPlayback;
pub use spring::SpringState;

records! {
    #[derive(Clone, Copy, PartialEq)]
    pub enum Curve { Linear, CubicBezier(f32, f32, f32, f32), Spring { response: f32, damping: f32 }, Steps(u16, bool), }
    #[derive(Clone, Copy, PartialEq)]
    pub struct TransitionSpec {
        /// Duration in seconds.
        pub duration: f32, pub curve: Curve,
    }
    #[derive(Clone, PartialEq)]
    pub struct KeyframeTrack {
        property: MotionProperty,
        /// Ordered offsets in `0..=1`, with paint-only values.
        frames: Vec<(f32, UiValue)>,
    }
    #[derive(Clone, PartialEq)]
    pub struct Animation {
        pub duration: f32, pub delay: f32, pub curve: Curve, pub fill: AnimationFill,
        pub iterations: AnimationIterations, pub direction: AnimationDirection,
        pub essential: bool, pub tracks: Vec<KeyframeTrack>,
        /// Markers ordered by offset, with source order preserved at equal offsets.
        pub markers: Vec<AnimationMarker>,
    }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    pub enum AnimationFill { #[default] None, Forwards, Backwards, Both }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    pub enum AnimationDirection { #[default] Normal, Alternate }
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum AnimationIterations { Count(NonZeroU32), Infinite }
    #[derive()]
    struct TransitionTrack {
        property: MotionProperty,
        spec: TransitionSpec,
        running: Option<RunningTransition>,
        remove_shadow_on_end: bool,
    }
    #[derive()]
    struct AnimationPlayer {
        animation: Arc<Animation>, elapsed: f64, sampled: Option<f32>, markers: MarkerCursor,
        base: SmallVec<[(MotionProperty, Sample); 4]>, base_shadow_absent: [bool; 2],
        material: Option<Box<MaterialPlayback>>,
        resume_from: Option<ResumeSamples>,
        origin: (ChangeSource, SeatId), started: bool,
    }
    #[derive()]
    struct EntranceAnimation {
        animation: Arc<Animation>, pending_origin: Option<(ChangeSource, SeatId)>,
        resume_from: Option<ResumeSamples>,
    }
    #[derive(Default)]
    struct NodeMotion {
        transitions: SmallVec<[TransitionTrack; 2]>, player: Option<AnimationPlayer>,
        entrance: Option<EntranceAnimation>, exit: Option<Arc<Animation>>,
        transitions_suspended: bool,
    }
    #[derive(Default)]
    pub(crate) struct MotionState {
        reduced: bool, preference_revision: u64, nodes: FxHashMap<NodeId, NodeMotion>, active: BTreeSet<NodeId>,
        marker_after: Option<NodeId>,
        pub(crate) text_effect_time: Duration,
        pub(crate) flips: flip::LayoutTransitions,
    }
}

impl Default for Animation {
    fn default() -> Self {
        Self {
            duration: 1.0,
            delay: 0.0,
            curve: Curve::Linear,
            fill: AnimationFill::None,
            iterations: AnimationIterations::Count(NonZeroU32::MIN),
            direction: AnimationDirection::Normal,
            essential: false,
            tracks: Vec::new(),
            markers: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum KeyframeError {
    #[error("keyframes require finite, strictly increasing offsets in 0..=1")]
    InvalidOffsets,
    #[error("keyframe value does not match the material parameter type")]
    InvalidMaterialValue,
}

impl Curve {
    pub fn sample(self, progress: f32) -> f32 {
        let p = progress.max(0.0);
        if p >= 1.0 {
            return 1.0;
        }
        let sample = match self {
            Self::Linear => p,
            Self::CubicBezier(..) if p == 0.0 => 0.0,
            Self::CubicBezier(x1, y1, x2, y2) => {
                let bezier = |t: f32, a, b| {
                    let u = 1.0 - t;
                    3.0 * u * t * (u * a + t * b) + t * t * t
                };
                let [x1, x2] = [x1, x2].map(|x| x.clamp(0.0, 1.0));
                let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
                for _ in 0..16 {
                    let t = lo.midpoint(hi);
                    if bezier(t, x1, x2) < p {
                        lo = t;
                    } else {
                        hi = t;
                    }
                }
                bezier(lo.midpoint(hi), y1, y2)
            }
            Self::Spring { response, damping } => {
                let mut spring = SpringState::new(0.0, 1.0);
                spring.advance(p, response, damping);
                spring.pos
            }
            Self::Steps(count, jump_start) => {
                let steps = f32::from(count.max(1));
                ((p * steps).floor() + if jump_start { 1.0 } else { 0.0 }) / steps
            }
        };
        if sample.is_finite() { sample } else { p }
    }
}

type Sample = [f32; 4];
type ResumeSamples = Box<[(MotionProperty, Sample)]>;

enum Channel<'a> {
    Color(&'a mut Color),
    Number(&'a mut f32),
    Vector(&'a mut [f32; 2]),
    Shadow(ShadowStorage<'a>, ShadowProperty),
}

enum ShadowStorage<'a> {
    Authored(&'a mut Option<QuadDecoration>),
    Retained(&'a mut StyleColumns, NodeId),
}

fn shadow_channel(shadow: &mut BoxShadow, field: ShadowField) -> Channel<'_> {
    match field {
        ShadowField::Offset => Channel::Vector(&mut shadow.offset),
        ShadowField::OffsetX => Channel::Number(&mut shadow.offset[0]),
        ShadowField::OffsetY => Channel::Number(&mut shadow.offset[1]),
        ShadowField::Blur => Channel::Number(&mut shadow.blur),
        ShadowField::Spread => Channel::Number(&mut shadow.spread),
        ShadowField::Color => Channel::Color(&mut shadow.color),
    }
}

impl Channel<'_> {
    fn read(&self) -> Sample {
        match self {
            Self::Color(color) => premultiplied(**color),
            Self::Number(n) => scalar(**n),
            Self::Vector(offset) => [offset[0], offset[1], 0.0, 0.0],
            Self::Shadow(storage, property) => {
                let decoration = match storage {
                    ShadowStorage::Authored(slot) => slot.as_ref(),
                    ShadowStorage::Retained(styles, id) => styles.decorations.get(*id),
                };
                let mut shadow = primary_shadow(decoration, property.inset);
                shadow_channel(&mut shadow, property.field).read()
            }
        }
    }
    fn write(self, [r, g, b, a]: Sample) -> bool {
        match self {
            Self::Color(slot) => update(
                slot,
                if a > 1e-6 {
                    Color::from_linear(r / a, g / a, b / a, a.clamp(0.0, 1.0))
                } else {
                    Color::TRANSPARENT
                },
            ),
            Self::Number(slot) => update(slot, r),
            Self::Vector(slot) => update(slot, [r, g]),
            Self::Shadow(storage, property) => {
                let edit = |decoration: &mut QuadDecoration| {
                    edit_shadow(decoration, property.inset, |shadow| {
                        shadow_channel(shadow, property.field).write([r, g, b, a])
                    })
                };
                match storage {
                    ShadowStorage::Authored(slot) => edit_decoration(slot, edit),
                    ShadowStorage::Retained(styles, id) => styles.edit_decoration(id, edit),
                }
                .unwrap_or(false)
            }
        }
    }
}

accessors! {
    fn scalar(number: f32) -> Sample = [number, 0.0, 0.0, 0.0];
    fn premultiplied(color: Color) -> Sample = [color.r * color.a, color.g * color.a, color.b * color.a, color.a];
    fn mix(from: Sample, to: Sample, t: f32) -> Sample = std::array::from_fn(|i| {
        let delta = to[i] - from[i];
        if delta.is_finite() {
            from[i] + delta * t
        } else {
            let from = f64::from(from[i]);
            (from + (f64::from(to[i]) - from) * f64::from(t)) as f32
        }
    });
    fn valid_duration(duration: f32) -> bool = duration.is_finite() && duration > 0.0;
}

macro_rules! motion_properties {
    (colors { $($color:ident : $rgb:ident => $names:pat,)* }
     spatial { $($spatial:ident : $axis:ident $([$index:literal])? => $name:literal,)* }
     shadows { $($shadow:ident : $field:ident, $inset:literal => $shadow_name:literal,)* }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        pub enum MotionProperty { $($color,)* Opacity, $($spatial,)* $($shadow,)* MaterialParam(MaterialParam) }

        impl MotionProperty {
            pub fn from_name(name: &str) -> Option<Self> {
                Some(match name {
                    $($names => Self::$color,)*
                    "opacity" => Self::Opacity,
                    $($name => Self::$spatial,)*
                    $($shadow_name => Self::$shadow,)*
                    _ => Self::MaterialParam(MaterialParam::from_name(name)?),
                })
            }
            pub(crate) fn spatial(self) -> bool { matches!(self, $(Self::$spatial)|*) }
            fn shadow(self) -> Option<ShadowProperty> {
                match self {
                    $(Self::$shadow => Some(ShadowProperty { inset: $inset, field: ShadowField::$field }),)*
                    _ => None,
                }
            }
            fn style(self, s: &mut NodeStyle) -> Option<Channel<'_>> {
                match self {
                    $(Self::$color => Some(Channel::Color(&mut s.$rgb)),)*
                    Self::Opacity => Some(Channel::Number(&mut s.opacity)),
                    _ => Some(Channel::Shadow(ShadowStorage::Authored(&mut s.decoration), self.shadow()?)),
                }
            }
            fn retained(self, styles: &mut StyleColumns, id: NodeId) -> Option<Channel<'_>> {
                match self {
                    $(Self::$color => Some(Channel::Color(&mut styles.visual.get_mut(id)?.$rgb)),)*
                    Self::Opacity => Some(Channel::Number(&mut styles.flags.get_mut(id)?.opacity)),
                    _ => Some(Channel::Shadow(ShadowStorage::Retained(styles, id), self.shadow()?)),
                }
            }
            fn transform(self, t: &mut Transform2d) -> Option<Channel<'_>> {
                match self {
                    $(Self::$spatial => Some(Channel::Number(&mut t.$axis $([$index])?)),)*
                    _ => None,
                }
            }
            fn value(self, value: &UiValue) -> Option<Sample> {
                if let Some(property) = self.shadow() {
                    return Some(match property.parse(value)? {
                        ShadowValue::Offset([x, y]) => [x, y, 0.0, 0.0],
                        ShadowValue::Scalar(value) => scalar(value),
                        ShadowValue::Color(color) => premultiplied(color),
                    });
                }
                match (self, value) {
                    (Self::MaterialParam(param), _) => param.sample(value),
                    ($(Self::$color)|*, UiValue::Color(color)) => Some(premultiplied(*color)),
                    ($(Self::$color)|*, UiValue::Null) => Some(self.style(&mut NodeStyle::default())?.read()),
                    ($(Self::$color)|*, _) => None,
                    (Self::Opacity, UiValue::Null) => Some(scalar(1.0)),
                    (_, UiValue::Null) if self.spatial() => Some(self.transform(&mut Transform2d::default())?.read()),
                    (Self::Rotation | Self::SkewX | Self::SkewY | Self::RotateX | Self::RotateY, UiValue::Str(angle)) =>
                        angle_radians(angle).map(scalar),
                    _ => value.pixel_scalar().map(scalar),
                }
            }
        }
    };
}

motion_properties! {
    colors {
        Background: background => "background" | "bg",
        BorderColor: border_color => "border-color",
        TextColor: text_color => "color" | "text-color",
        Tint: tint => "tint",
    }
    spatial {
        TranslateX: translate[0] => "translate-x",
        TranslateY: translate[1] => "translate-y",
        TranslateZ: translate_z => "translate-z",
        ScaleX: scale[0] => "scale-x",
        ScaleY: scale[1] => "scale-y",
        Rotation: rotation => "rotation",
        SkewX: skew[0] => "skew-x",
        SkewY: skew[1] => "skew-y",
        RotateX: rotate_x => "rotate-x",
        RotateY: rotate_y => "rotate-y",
        Perspective: perspective => "perspective",
        OriginX: origin[0] => "origin-x",
        OriginY: origin[1] => "origin-y",
    }
    shadows {
        ShadowOffset: Offset, false => "shadow-offset",
        ShadowOffsetX: OffsetX, false => "shadow-offset-x",
        ShadowOffsetY: OffsetY, false => "shadow-offset-y",
        ShadowBlur: Blur, false => "shadow-blur",
        ShadowSpread: Spread, false => "shadow-spread",
        ShadowColor: Color, false => "shadow-color",
        InsetShadowOffsetX: OffsetX, true => "inset-shadow-offset-x",
        InsetShadowOffsetY: OffsetY, true => "inset-shadow-offset-y",
        InsetShadowBlur: Blur, true => "inset-shadow-blur",
        InsetShadowSpread: Spread, true => "inset-shadow-spread",
        InsetShadowColor: Color, true => "inset-shadow-color",
    }
}

fn angle_radians(text: &str) -> Option<f32> {
    let radians = if let Some(degrees) = text.strip_suffix("deg") {
        degrees.parse::<f32>().ok()?.to_radians()
    } else {
        text.strip_suffix("rad")?.parse().ok()?
    };
    radians.is_finite().then_some(radians)
}

impl MotionProperty {
    fn clamp(self, mut value: Sample) -> Sample {
        if self == Self::Opacity {
            value[0] = finite(value[0]).clamp(0.0, 1.0);
        } else if matches!(self, Self::ShadowBlur | Self::InsetShadowBlur) {
            value[0] = finite(value[0]).max(0.0);
        }
        value
    }
}

#[derive(Debug, Clone, Copy)]
enum RunningTransition {
    Timed {
        from: Sample,
        to: Sample,
        elapsed: f32,
    },
    Spring([SpringState; 4]),
}

impl RunningTransition {
    fn target(self) -> Sample {
        match self {
            Self::Timed { to, .. } => to,
            Self::Spring(states) => states.map(|state| state.target),
        }
    }
}

impl TransitionTrack {
    fn retarget(&mut self, from: Sample, to: Sample, reduced: bool) -> bool {
        if reduced {
            self.running = None;
            return false;
        }
        let to = self.property.clamp(to);
        if self.running.is_some_and(|track| track.target() == to) {
            return true;
        }
        let spring = matches!(self.spec.curve, Curve::Spring { .. });
        self.running = if spring {
            match self.running {
                Some(RunningTransition::Spring(mut states)) => {
                    for (state, target) in states.iter_mut().zip(to) {
                        state.target = target;
                    }
                    (!states.into_iter().all(SpringState::settled))
                        .then_some(RunningTransition::Spring(states))
                }
                _ if from != to => Some(RunningTransition::Spring(std::array::from_fn(|index| {
                    SpringState::new(from[index], to[index])
                }))),
                _ => None,
            }
        } else {
            (from != to).then_some(RunningTransition::Timed {
                from,
                to,
                elapsed: 0.0,
            })
        };
        self.running.is_some()
    }
    fn tick(&mut self, dt: f32, reduced: bool) -> Option<Sample> {
        if reduced {
            return self.running.take().map(RunningTransition::target);
        }
        match self.running? {
            RunningTransition::Spring(mut states) => {
                let Curve::Spring { response, damping } = self.spec.curve else {
                    return self.running.take().map(RunningTransition::target);
                };
                for state in &mut states {
                    state.advance(dt, response, damping);
                }
                if states.into_iter().all(SpringState::settled) {
                    self.running = None;
                    Some(states.map(|state| state.target))
                } else {
                    self.running = Some(RunningTransition::Spring(states));
                    Some(states.map(|state| state.pos))
                }
            }
            RunningTransition::Timed { from, to, elapsed } => {
                let elapsed = elapsed + dt;
                let duration = self.spec.duration;
                self.running =
                    (elapsed < duration).then_some(RunningTransition::Timed { from, to, elapsed });
                Some(self.running.map_or(to, |_| {
                    mix(from, to, self.spec.curve.sample(elapsed / duration))
                }))
            }
        }
    }
}

impl Animation {
    fn valid(&self) -> bool {
        valid_duration(self.duration) && self.delay.is_finite() && self.valid_markers()
    }

    fn total(&self) -> f64 {
        match self.iterations {
            AnimationIterations::Infinite => f64::INFINITY,
            AnimationIterations::Count(count) => f64::from(count.get()) * f64::from(self.duration),
        }
    }
}

impl AnimationPlayer {
    fn snaps(&self, reduced: bool) -> bool {
        reduced && !self.animation.essential && self.animation.total().is_finite()
    }

    fn finished(&self, reduced: bool) -> bool {
        self.elapsed >= self.animation.total() && (self.snaps(reduced) || !self.markers.pending())
    }

    fn held(&self, reduced: bool) -> bool {
        self.animation.iterations == AnimationIterations::Infinite
            && reduced
            && !self.animation.essential
    }

    fn needs_tick(&self, reduced: bool) -> bool {
        !self.held(reduced) || self.markers.pending()
    }

    fn activate(&mut self, tree: &mut UiTree, id: NodeId) {
        self.capture_material_base(tree, id);
        let decoration = tree.styles.decorations.get(id);
        self.base_shadow_absent = [
            !has_primary_shadow(decoration, false),
            !has_primary_shadow(decoration, true),
        ];
        self.base
            .extend(self.animation.tracks.iter().filter_map(|track| {
                let property = track.property;
                let mut transform = tree.transform(id).unwrap_or_default();
                let value = property
                    .transform(&mut transform)
                    .or_else(|| property.retained(&mut tree.styles, id))?
                    .read();
                Some((property, value))
            }));
        self.tick(tree, id, 0.0, &mut MarkerBudget::default());
    }

    fn event(&self, tree: &mut UiTree, id: NodeId, event: EventKind) {
        let (source_kind, seat) = self.origin;
        let _ = tree.trigger_for_seat(id, &event, source_kind, seat);
        let cue = match event {
            EventKind::AnimationStart => crate::CueTrigger::AnimationStart,
            EventKind::AnimationCancel => crate::CueTrigger::AnimationCancel,
            _ => return,
        };
        let _ = tree.emit_cue(id, cue, source_kind, seat, tree.center(id));
    }

    fn owns_sample(&mut self, property: MotionProperty, value: Sample) -> bool {
        if let Some((_, base)) = self.base.iter_mut().find(|(target, _)| *target == property) {
            *base = value;
            if let Some(shadow) = property.shadow() {
                self.base_shadow_absent[usize::from(shadow.inset)] = false;
            }
            return self.sampled.is_some();
        }
        false
    }

    fn restore(&mut self, tree: &mut UiTree, id: NodeId) -> bool {
        if self.sampled.take().is_none() {
            return false;
        }
        let material_changed = self
            .material
            .as_deref()
            .is_some_and(|state| tree.restore_material_payload(id, state));
        let mut changed = self
            .base
            .iter()
            .fold(material_changed, |changed, &(prop, value)| {
                tree.apply_motion(id, prop, value, false) | changed
            });
        for inset in [false, true] {
            if self.base_shadow_absent[usize::from(inset)]
                && self
                    .base
                    .iter()
                    .any(|(prop, _)| prop.shadow().is_some_and(|shadow| shadow.inset == inset))
            {
                changed |= tree.remove_shadow_entry(id, inset);
            }
        }
        changed
    }

    fn tick(&mut self, tree: &mut UiTree, id: NodeId, dt: f32, budget: &mut MarkerBudget) -> bool {
        let held = self.held(tree.motion.reduced);
        let total = self.animation.total();
        let snap = self.snaps(tree.motion.reduced);
        if snap {
            self.elapsed = total;
        } else if !held {
            self.elapsed = (self.elapsed + f64::from(dt)).min(total);
        }
        let changed = self.sample(tree, id, held, self.elapsed >= total);
        if !self.started && !held && self.elapsed >= 0.0 {
            self.started = true;
            self.event(tree, id, EventKind::AnimationStart);
        }
        if self.started && !snap {
            self.animation.queue_markers(
                tree,
                id,
                self.origin,
                self.elapsed,
                &mut self.markers,
                budget,
            );
        }
        changed
    }

    fn sample(&mut self, tree: &mut UiTree, id: NodeId, held: bool, finished: bool) -> bool {
        let animation = &self.animation;
        let duration = f64::from(animation.duration);
        if finished
            && matches!(
                animation.fill,
                AnimationFill::None | AnimationFill::Backwards
            )
        {
            return self.restore(tree, id);
        }
        let at = if finished {
            let AnimationIterations::Count(count) = animation.iterations else {
                unreachable!()
            };
            if animation.direction == AnimationDirection::Alternate && count.get() % 2 == 0 {
                0.0
            } else {
                1.0
            }
        } else if held || self.elapsed < 0.0 {
            if !held
                && !matches!(
                    animation.fill,
                    AnimationFill::Backwards | AnimationFill::Both
                )
            {
                return false;
            }
            0.0
        } else {
            let iteration = (self.elapsed / duration).floor();
            let fraction = (self.elapsed / duration - iteration) as f32;
            if animation.direction == AnimationDirection::Alternate && iteration % 2.0 >= 1.0 {
                1.0 - fraction
            } else {
                fraction
            }
        };
        let mut busy = false;
        let reset_resume = (held || self.elapsed >= duration) && self.resume_from.take().is_some();
        if self.sampled.replace(at) != Some(at) || reset_resume {
            for track in &animation.tracks {
                let initial = self.resume_from.as_deref().and_then(|values| {
                    values.iter().find_map(|&(property, sample)| {
                        (property == track.property).then_some(sample)
                    })
                });
                if let Some(value) = track.sample(at, animation.curve, initial) {
                    busy |= tree.apply_motion(id, track.property, value, false);
                }
            }
        }
        busy
    }
}

impl MotionState {
    fn prune_idle(&mut self, id: NodeId) {
        let node = &self.nodes[&id];
        if node.running() {
            self.active.insert(id);
        } else {
            self.active.remove(&id);
            if node.is_empty() {
                self.nodes.remove(&id);
            }
        }
    }

    fn retarget(&mut self, id: NodeId, prop: MotionProperty, from: Sample, to: Sample) -> bool {
        let Some(node) = self.nodes.get_mut(&id) else {
            return false;
        };
        let transition = node
            .transitions
            .iter_mut()
            .find(|track| track.property == prop);
        let snap = self.reduced || node.transitions_suspended;
        let active = transition.is_some_and(|t| t.retarget(from, to, snap));
        if active {
            self.active.insert(id);
        }
        active
    }
    pub(crate) fn retarget_style(
        &mut self,
        id: NodeId,
        styles: &mut StyleColumns,
        new: &mut NodeStyle,
        replace: bool,
    ) {
        new.opacity = finite(new.opacity).clamp(0.0, 1.0);
        let old_shadows = styles
            .decorations
            .get(id)
            .map(|decoration| decoration.shadows.as_slice())
            .unwrap_or(&[]);
        let new_shadows = new
            .decoration
            .as_ref()
            .map(|decoration| decoration.shadows.as_slice())
            .unwrap_or(&[]);
        let shadows_changed = old_shadows != new_shadows;
        let new_shadow_absent = [
            !has_primary_shadow(new.decoration.as_ref(), false),
            !has_primary_shadow(new.decoration.as_ref(), true),
        ];
        self.retarget_all(
            id,
            |property| Some(property.retained(styles, id)?.read()),
            new,
            MotionProperty::style,
            replace,
            Some((shadows_changed, new_shadow_absent)),
        );
    }

    fn retarget_all<T>(
        &mut self,
        id: NodeId,
        mut old: impl FnMut(MotionProperty) -> Option<Sample>,
        new: &mut T,
        get: for<'a> fn(MotionProperty, &'a mut T) -> Option<Channel<'a>>,
        replace: bool,
        shadow_info: Option<(bool, [bool; 2])>,
    ) {
        let Some(node) = self.nodes.get_mut(&id) else {
            return;
        };
        let shadows_changed = shadow_info.is_some_and(|(changed, _)| changed);
        if let Some(player) = &mut node.player {
            for (property, base) in &mut player.base {
                if let (Some(previous), Some(next)) = (old(*property), get(*property, new)) {
                    let target = next.read();
                    let force_shadow = shadows_changed && property.shadow().is_some();
                    if replace || force_shadow || target != previous {
                        *base = target;
                    }
                    if let (Some(shadow), Some((_, absent))) = (property.shadow(), shadow_info)
                        && (replace || shadows_changed)
                    {
                        player.base_shadow_absent[usize::from(shadow.inset)] =
                            absent[usize::from(shadow.inset)];
                    }
                    if player.sampled.is_some() {
                        next.write(previous);
                    }
                }
            }
        }
        let snap = self.reduced || node.transitions_suspended;
        for transition in &mut node.transitions {
            let prop = transition.property;
            if node.player.as_ref().is_some_and(|player| {
                player.sampled.is_some() && player.base.iter().any(|(target, _)| *target == prop)
            }) {
                continue;
            }
            if let (Some(previous), Some(next)) = (old(prop), get(prop, new)) {
                // Partial edits carry the current sample for untouched channels.
                let target = next.read();
                let force_shadow = shadows_changed && prop.shadow().is_some();
                if (replace || force_shadow || target != previous)
                    && transition.retarget(previous, target, snap)
                {
                    transition.remove_shadow_on_end = prop
                        .shadow()
                        .zip(shadow_info)
                        .is_some_and(|(shadow, (_, absent))| absent[usize::from(shadow.inset)]);
                    next.write(previous);
                } else if let (Some(shadow), Some((_, absent))) = (prop.shadow(), shadow_info)
                    && !absent[usize::from(shadow.inset)]
                {
                    transition.remove_shadow_on_end = false;
                }
            }
        }
        self.prune_idle(id);
    }
    accessors! {
        pub(crate) fn has_node(&self, id: NodeId) -> bool = self.nodes.contains_key(&id);
        pub(crate) fn retarget_transform(&mut self, id: NodeId, mut old: Transform2d, new: &mut Transform2d) -> () =
            self.retarget_all(id, |property| Some(property.transform(&mut old)?.read()), new, MotionProperty::transform, false, None);
        pub(crate) fn remove(&mut self, id: NodeId) -> () = {
            self.nodes.remove(&id); self.active.remove(&id); self.flips.remove(id);
        };
    }
}

impl NodeMotion {
    fn running(&self) -> bool {
        self.player.is_some() || self.transitions.iter().any(|track| track.running.is_some())
    }

    fn is_empty(&self) -> bool {
        self.player.is_none()
            && self.transitions.is_empty()
            && self.entrance.is_none()
            && self.exit.is_none()
            && !self.transitions_suspended
    }
}

impl UiTree {
    accessors! {
        pub fn reduced_motion(&self) -> bool = self.motion.reduced;
        /// Elapsed seconds sampled by text effects. Time advances while visible effects are active.
        pub fn text_effect_time(&self) -> f32 = self.motion.text_effect_time.as_secs_f32();
        pub fn motion_preference_revision(&self) -> u64 = self.motion.preference_revision;
        /// Reports retained work that needs frame ticks, including caller-driven shortcut timeouts.
        pub fn has_active_animations(&self) -> bool = self.scroll_motion.running() || self.has_tooltip_work()
            || self.has_safe_corridor_work()
            || self.has_edge_scroll_work()
            || self.has_gamepad_work()
            || self.keymap_needs_frame()
            || self.has_text_effect_work()
            || self.focus_surface(SeatId::PRIMARY).is_some_and(|root| self.text_selection_scroll_active(root))
            || self.motion.flips.running() || self.motion.active.iter().any(|id| {
            let node = &self.motion.nodes[id];
            node.transitions.iter().any(|track| track.running.is_some())
                || node.player.as_ref().is_some_and(|player| player.needs_tick(self.motion.reduced))
        });
        pub fn set_reduced_motion(&mut self, reduced: bool) -> () = {
            if update(&mut self.motion.reduced, reduced) {
                self.motion.preference_revision = crate::tree::next_identity();
                if let Some(id) = self.focused() { self.reset_caret_blink(id); }
                self.invalidate_visible_text_effects(false);
                let _ = self.tick_animations(0.0);
            }
        };
        pub(crate) fn animate_property(&mut self, id: NodeId, prop: MotionProperty, value: &UiValue) -> bool =
            prop.value(value).is_some_and(|value| self.apply_motion(id, prop, value, true));
        pub(crate) fn update_animation_base(&mut self, id: NodeId, prop: MotionProperty, value: &UiValue) -> bool =
            prop.value(value).is_some_and(|value| self.motion.nodes.get_mut(&id).and_then(|node| node.player.as_mut())
                .is_some_and(|player| player.owns_sample(prop, prop.clamp(value))));
    }
    pub fn set_transitions(&mut self, id: NodeId, specs: &[(MotionProperty, TransitionSpec)]) {
        if self.kind(id).is_none() || specs.is_empty() && !self.motion.nodes.contains_key(&id) {
            return;
        }
        let node = self.motion.nodes.entry(id).or_default();
        let mut old = std::mem::take(&mut node.transitions);
        for &(property, spec) in specs
            .iter()
            .filter(|(_, spec)| valid_duration(spec.duration))
        {
            let index = old.iter().position(|t| t.property == property);
            let (running, remove_shadow_on_end) = index
                .map(|i| {
                    let old_track = old.swap_remove(i);
                    (old_track.running, old_track.remove_shadow_on_end)
                })
                .unwrap_or((None, false));
            node.transitions.push(TransitionTrack {
                property,
                spec,
                running,
                remove_shadow_on_end,
            });
        }
        for track in old {
            if let Some(running) = track.running {
                self.write_transition_target(
                    id,
                    track.property,
                    running.target(),
                    track.remove_shadow_on_end,
                );
            }
        }
        self.motion.prune_idle(id);
    }

    /// Settles style transitions and applies subsequent targets immediately while suspended.
    /// A widget can use this while its retained part is invisible.
    pub fn set_transitions_suspended(&mut self, id: NodeId, suspended: bool) {
        if self.kind(id).is_none() || !suspended && !self.motion.nodes.contains_key(&id) {
            return;
        }
        let node = self.motion.nodes.entry(id).or_default();
        if !update(&mut node.transitions_suspended, suspended) {
            return;
        }
        let targets: SmallVec<[_; 2]> = node
            .transitions
            .iter_mut()
            .filter_map(|track| {
                let remove = std::mem::take(&mut track.remove_shadow_on_end);
                Some((track.property, track.running.take()?.target(), remove))
            })
            .collect();
        for (property, target, remove) in targets {
            self.write_transition_target(id, property, target, remove);
        }
        self.motion.prune_idle(id);
    }

    fn write_transition_target(
        &mut self,
        id: NodeId,
        property: MotionProperty,
        target: Sample,
        remove_shadow_on_end: bool,
    ) {
        if let MotionProperty::MaterialParam(param) = property {
            self.write_underlying_material_sample(id, param, target);
        } else if !self
            .motion
            .nodes
            .get_mut(&id)
            .and_then(|node| node.player.as_mut())
            .is_some_and(|player| player.owns_sample(property, target))
        {
            if remove_shadow_on_end && let Some(shadow) = property.shadow() {
                self.remove_shadow_entry(id, shadow.inset);
            } else {
                self.apply_motion(id, property, target, false);
            }
        }
    }

    fn remove_shadow_entry(&mut self, id: NodeId, inset: bool) -> bool {
        let mut slot = self.styles.decorations.remove(id);
        let removed = remove_primary_shadow(&mut slot, inset);
        if let Some(decoration) = slot {
            self.styles.decorations.insert(id, decoration);
        }
        if removed {
            self.mark_dirty(id, DirtyFlags::PAINT);
        }
        removed
    }

    pub fn set_animation(&mut self, id: NodeId, animation: Option<Animation>) {
        let (source_kind, seat) = self.cue_origin();
        self.set_animation_for_seat(id, animation, source_kind, seat);
    }

    /// Starts or replaces a timeline, retaining the origin for its lifecycle and markers.
    pub fn set_animation_for_seat(
        &mut self,
        id: NodeId,
        animation: Option<Animation>,
        source_kind: ChangeSource,
        seat: SeatId,
    ) {
        self.replace_animation(id, animation, (source_kind, seat), false);
    }

    /// Queues an entrance timeline until the overlay's first placement is ready.
    pub fn defer_animation(
        &mut self,
        id: NodeId,
        animation: Animation,
        source_kind: ChangeSource,
        seat: SeatId,
    ) {
        self.replace_animation(id, Some(animation), (source_kind, seat), true);
    }

    /// Captures the input that opened a layer with an already queued entrance timeline.
    pub fn set_deferred_animation_origin(
        &mut self,
        id: NodeId,
        source_kind: ChangeSource,
        seat: SeatId,
    ) {
        if let Some(pending) = self
            .motion
            .nodes
            .get_mut(&id)
            .and_then(|node| node.entrance.as_mut())
            .and_then(|entrance| entrance.pending_origin.as_mut())
        {
            *pending = (source_kind, seat);
        }
    }

    /// Starts the queued entrance timeline at the settled layer position.
    pub fn start_deferred_animation(&mut self, id: NodeId) {
        if self.pseudo_state(id).contains(crate::PseudoState::EXITING) {
            return;
        }
        let pending = self
            .motion
            .nodes
            .get_mut(&id)
            .and_then(|node| node.entrance.as_mut())
            .and_then(|entrance| {
                let origin = entrance.pending_origin.take()?;
                Some((
                    Arc::clone(&entrance.animation),
                    origin,
                    entrance.resume_from.take(),
                ))
            });
        if let Some((animation, origin, resume_from)) = pending {
            self.play_animation(id, animation, origin, resume_from);
        }
    }

    fn replace_animation(
        &mut self,
        id: NodeId,
        animation: Option<Animation>,
        origin: (ChangeSource, SeatId),
        deferred: bool,
    ) {
        if self.kind(id).is_none() {
            return;
        }
        let animation = animation.filter(Animation::valid);
        let current = self.motion.nodes.get(&id);
        let entrance = current.and_then(|node| node.entrance.as_ref());
        if let Some(animation) = animation.as_ref() {
            if current
                .and_then(|node| node.player.as_ref())
                .is_some_and(|player| {
                    player.animation.as_ref() == animation && (!deferred || entrance.is_some())
                })
            {
                return;
            }
            if entrance.is_some_and(|entrance| {
                entrance.pending_origin.is_some() && entrance.animation.as_ref() == animation
            }) {
                if !deferred {
                    self.set_deferred_animation_origin(id, origin.0, origin.1);
                    self.start_deferred_animation(id);
                }
                return;
            }
        } else if current.is_none() {
            return;
        }

        let remember = deferred || entrance.is_some() || self.layers.is_layer_root(id);
        self.cancel_animation_player(id);
        let animation = animation.map(Arc::new);
        let node = self.motion.nodes.entry(id).or_default();
        node.entrance =
            animation
                .as_ref()
                .filter(|_| remember)
                .map(|animation| EntranceAnimation {
                    animation: Arc::clone(animation),
                    pending_origin: deferred.then_some(origin),
                    resume_from: None,
                });
        if let Some(animation) = animation.filter(|_| !deferred) {
            self.play_animation(id, animation, origin, None);
        } else {
            self.motion.prune_idle(id);
        }
    }

    fn play_animation(
        &mut self,
        id: NodeId,
        animation: Arc<Animation>,
        origin: (ChangeSource, SeatId),
        resume_from: Option<ResumeSamples>,
    ) -> bool {
        let elapsed = -f64::from(animation.delay);
        let mut player = AnimationPlayer {
            markers: MarkerCursor::new(elapsed, animation.duration),
            animation,
            elapsed,
            sampled: None,
            base: SmallVec::new(),
            base_shadow_absent: [false; 2],
            material: None,
            resume_from,
            origin,
            started: false,
        };
        player.activate(self, id);
        let running = !player.finished(self.motion.reduced);
        if running {
            self.motion
                .nodes
                .get_mut(&id)
                .expect("registered animation")
                .player = Some(player);
        } else {
            if self.pseudo_state(id).contains(crate::PseudoState::EXITING) {
                player.restore(self, id);
            }
            player.event(self, id, EventKind::AnimationEnd);
        }
        self.motion.prune_idle(id);
        running
    }

    fn cancel_animation_player(&mut self, id: NodeId) {
        if let Some(mut player) = self
            .motion
            .nodes
            .get_mut(&id)
            .and_then(|node| node.player.take())
        {
            player.restore(self, id);
            player.event(self, id, EventKind::AnimationCancel);
        }
    }

    fn live_animation_samples(&mut self, id: NodeId) -> Option<ResumeSamples> {
        let player = self.motion.nodes.get(&id)?.player.as_ref()?;
        player.sampled?;
        let mut transform = self.transform(id).unwrap_or_default();
        let samples: ResumeSamples = player
            .animation
            .tracks
            .iter()
            .filter_map(|track| {
                let property = track.property;
                let value = if let MotionProperty::MaterialParam(param) = property {
                    param.read(self.material_parameters.get(id)?)
                } else {
                    property
                        .transform(&mut transform)
                        .or_else(|| property.retained(&mut self.styles, id))?
                        .read()
                };
                Some((property, value))
            })
            .collect();
        (!samples.is_empty()).then_some(samples)
    }

    pub(crate) fn close_layer_animation(&mut self, id: NodeId, surface: NodeId) {
        let Some(node) = self.motion.nodes.get_mut(&id) else {
            return;
        };
        if let Some(entrance) = &mut node.entrance {
            entrance.pending_origin = Some((ChangeSource::Programmatic, SeatId::PRIMARY));
            entrance.resume_from = None;
        }
        if let Some(seat) = node.player.as_ref().map(|player| player.origin.1) {
            self.with_input_origin(surface, seat, |tree| {
                tree.cancel_animation_player(id);
            });
        }
        self.motion.prune_idle(id);
    }

    pub(super) fn close_exiting_layer_for_reopen(&mut self, id: NodeId) {
        self.cancel_exit(id);
        // Reconfigure placement and focus through the usual close/open path while
        // carrying the interrupted entrance into this opening.
        let entrance = self
            .motion
            .nodes
            .get_mut(&id)
            .and_then(|node| node.entrance.take());
        self.layers.open_layer_mut(id).unwrap().layer.hide_on_close = false;
        let _ = self.close_layer(id);
        if let Some(entrance) = entrance {
            self.motion.nodes.entry(id).or_default().entrance = Some(entrance);
        }
    }

    pub fn animation_running(&self, id: NodeId) -> bool {
        self.motion
            .nodes
            .get(&id)
            .is_some_and(|node| node.player.is_some())
    }

    /// Registers the finite exit timeline without starting it.
    pub fn set_exit_animation(&mut self, id: NodeId, animation: Option<Arc<Animation>>) {
        if self.kind(id).is_none() || animation.is_none() && !self.motion.nodes.contains_key(&id) {
            return;
        }
        self.motion.nodes.entry(id).or_default().exit = animation.filter(|animation| {
            animation.valid() && animation.iterations != AnimationIterations::Infinite
        });
        self.motion.prune_idle(id);
    }

    /// Runs the configured exit, returning true while the node must be retained for paint.
    #[must_use]
    pub fn start_exit(&mut self, id: NodeId) -> bool {
        let (source_kind, seat) = self.cue_origin();
        self.start_exit_for_seat(id, source_kind, seat)
    }

    #[must_use]
    pub fn start_exit_for_seat(
        &mut self,
        id: NodeId,
        source_kind: ChangeSource,
        seat: SeatId,
    ) -> bool {
        if self.pseudo_state(id).contains(crate::PseudoState::EXITING) {
            return self.animation_running(id);
        }
        let Some(exit) = self
            .motion
            .nodes
            .get(&id)
            .and_then(|node| node.exit.as_ref())
        else {
            return false;
        };
        let mut animation = (**exit).clone();
        animation.fill = AnimationFill::Forwards;
        let live = self.live_animation_samples(id);
        let pending = self
            .motion
            .nodes
            .get_mut(&id)
            .and_then(|node| node.entrance.as_mut()?.resume_from.take());
        self.cancel_animation_player(id);
        self.set_pseudo_state(id, crate::PseudoState::EXITING, true);
        let running = self.play_animation(
            id,
            Arc::new(animation),
            (source_kind, seat),
            live.or(pending),
        );
        if !running {
            self.set_pseudo_state(id, crate::PseudoState::EXITING, false);
        }
        running
    }

    pub fn cancel_exit(&mut self, id: NodeId) {
        if !self.pseudo_state(id).contains(crate::PseudoState::EXITING) {
            return;
        }
        if self.layers.contains(id) {
            let resume = self
                .motion
                .nodes
                .get(&id)
                .and_then(|node| node.entrance.as_ref())
                .is_some_and(|entrance| entrance.animation.delay == 0.0);
            let samples = if resume {
                self.live_animation_samples(id)
            } else {
                None
            };
            let origin = self.cue_origin();
            if let Some(entrance) = self
                .motion
                .nodes
                .get_mut(&id)
                .and_then(|node| node.entrance.as_mut())
            {
                entrance.resume_from = samples;
                entrance.pending_origin.get_or_insert(origin);
            }
        }
        self.cancel_animation_player(id);
        if self.motion.nodes.contains_key(&id) {
            self.motion.prune_idle(id);
        }
        self.set_pseudo_state(id, crate::PseudoState::EXITING, false);
    }
    /// Advances motion and input, and reports ongoing work or frame changes.
    #[must_use]
    pub fn tick_animations(&mut self, delta_seconds: f32) -> bool {
        let (dt, reduced) = (finite(delta_seconds).max(0.0), self.reduced_motion());
        let mut busy = self.tick_gamepad_navigation()
            | self.tick_scroll_motion(dt)
            | self.tick_layout_transitions(dt)
            | self.tick_text_selection_scroll(dt)
            | self.tick_edge_scroll(dt)
            | self.tick_safe_corridors(dt);
        let mut nodes = std::mem::take(&mut self.motion.nodes);
        let mut active = std::mem::take(&mut self.motion.active);
        let marker_after = self.motion.marker_after;
        let mut finished_layers = SmallVec::<[_; 2]>::new();
        let mut budget = MarkerBudget::default();
        let mut tick_node = |id| {
            let node = nodes.get_mut(&id).expect("active motion");
            let mut running = false;
            let mut remove_shadow = [false; 2];
            for transition in &mut node.transitions {
                if let Some(value) = transition.tick(dt, reduced) {
                    busy |= self.apply_transition_sample(
                        id,
                        transition.property,
                        value,
                        node.player.as_mut(),
                    );
                    running |= transition.running.is_some();
                    if transition.running.is_none() {
                        if std::mem::take(&mut transition.remove_shadow_on_end)
                            && let Some(shadow) = transition.property.shadow()
                        {
                            remove_shadow[usize::from(shadow.inset)] = true;
                        }
                        let _ =
                            self.trigger(id, &EventKind::TransitionEnd, ChangeSource::Programmatic);
                    }
                }
            }
            for inset in [false, true] {
                let still_running = node.transitions.iter().any(|track| {
                    track.running.is_some()
                        && track
                            .property
                            .shadow()
                            .is_some_and(|shadow| shadow.inset == inset)
                });
                let owned_by_player = node.player.as_ref().is_some_and(|player| {
                    player.sampled.is_some()
                        && player.base.iter().any(|(prop, _)| {
                            prop.shadow().is_some_and(|shadow| shadow.inset == inset)
                        })
                });
                if remove_shadow[usize::from(inset)] && !still_running && !owned_by_player {
                    busy |= self.remove_shadow_entry(id, inset);
                }
            }
            if let Some(player) = &mut node.player {
                busy |= player.tick(self, id, dt, &mut budget);
                if player.finished(reduced) {
                    if self.pseudo_state(id).contains(crate::PseudoState::EXITING)
                        && self.layers().contains(id)
                    {
                        player.restore(self, id);
                        finished_layers.push(id);
                    }
                    player.event(self, id, EventKind::AnimationEnd);
                    node.player = None;
                } else {
                    busy |= player.needs_tick(reduced);
                }
            }
            busy |= running;
            let keep_active = running || node.player.is_some();
            if node.is_empty() {
                nodes.remove(&id);
            }
            keep_active
        };
        if let Some(after) = marker_after {
            let mut prune = false;
            for &id in active
                .range((Excluded(after), Unbounded))
                .chain(active.range(..=after))
            {
                prune |= !tick_node(id);
            }
            if prune {
                active.retain(|id| nodes.get(id).is_some_and(NodeMotion::running));
            }
        } else {
            active.retain(|&id| tick_node(id));
        }
        self.motion.nodes = nodes;
        self.motion.active = active;
        self.motion.marker_after = budget.rotate_after();
        for id in finished_layers {
            let _ = self.close_layer(id);
            self.set_pseudo_state(id, crate::PseudoState::EXITING, false);
        }
        self.reconcile_active_pointer_hover();
        busy | self.tick_all_tooltips(dt) | self.tick_keymap(dt) | self.tick_text_effects(dt)
    }

    fn tick_text_effects(&mut self, delta_seconds: f32) -> bool {
        if self.reduced_motion() || self.text_effect_nodes.is_empty() {
            return false;
        }
        let Ok(delta) = Duration::try_from_secs_f32(delta_seconds) else {
            return self.has_text_effect_work();
        };
        if delta.is_zero() {
            return self.has_text_effect_work();
        }
        if !self.invalidate_visible_text_effects(true) {
            return false;
        }
        self.motion.text_effect_time = self.motion.text_effect_time.saturating_add(delta);
        true
    }
    fn apply_motion(
        &mut self,
        id: NodeId,
        prop: MotionProperty,
        value: Sample,
        retarget: bool,
    ) -> bool {
        if let MotionProperty::MaterialParam(param) = prop {
            return self.write_material_sample(id, param, value);
        }
        let mut transform = self.transform(id).unwrap_or_default();
        let channel = prop
            .transform(&mut transform)
            .or_else(|| prop.retained(&mut self.styles, id));
        let Some(channel) = channel else { return false };
        if retarget && self.motion.retarget(id, prop, channel.read(), value) {
            return true;
        }
        if retarget && !prop.spatial() || !channel.write(prop.clamp(value)) {
            return false;
        }
        if prop.spatial() {
            return self.write_transform(id, transform);
        }
        self.mark_dirty(id, DirtyFlags::PAINT);
        true
    }
}

impl KeyframeTrack {
    pub fn new(
        property: MotionProperty,
        frames: Vec<(f32, UiValue)>,
    ) -> Result<Self, KeyframeError> {
        if frames.is_empty()
            || frames
                .iter()
                .any(|(offset, _)| !(0.0..=1.0).contains(offset))
            || frames.windows(2).any(|pair| pair[0].0 >= pair[1].0)
        {
            return Err(KeyframeError::InvalidOffsets);
        }
        if let MotionProperty::MaterialParam(param) = property
            && frames.iter().any(|(_, value)| !param.accepts(value))
        {
            return Err(KeyframeError::InvalidMaterialValue);
        }
        Ok(Self { property, frames })
    }

    pub fn property(&self) -> MotionProperty {
        self.property
    }

    pub fn frames(&self) -> &[(f32, UiValue)] {
        &self.frames
    }

    fn sample(&self, at: f32, curve: Curve, initial: Option<Sample>) -> Option<Sample> {
        let i = self.frames.partition_point(|(time, _)| *time <= at);
        let (start, from) = self.frames.get(i.saturating_sub(1))?;
        let from = self.property.value(from)?;
        let from = if i == 1 && *start == 0.0 && self.frames.len() > 1 {
            initial.unwrap_or(from)
        } else {
            from
        };
        if let Some((end, to)) = self.frames.get(i)
            && at > *start
            && end > start
        {
            let t = curve.sample((at - start) / (end - start));
            return Some(mix(from, self.property.value(to)?, t));
        }
        Some(from)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        ActionId, ChangeSource, EventKind, NodeKind, NodeStyle, SeatId, UiAction, UiTree,
        behaviors::{AnimationMarker, Layer, LayerKind, MarkerEvent, PlacementTarget},
        input::{CueId, CueSpec, CueTrigger, HapticKind},
        layout::{LayoutPass, ViewportMetrics},
    };

    use super::{Animation, Curve, MotionProperty, TransitionSpec};

    #[test]
    fn closing_a_placed_menu_cancels_its_entrance_and_rearms_it_for_reopen() {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let popup = tree
            .spawn_child(surface, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let layer = Layer::new(popup, LayerKind::Menu).with(|layer| {
            layer.placement_target = Some(PlacementTarget::ViewportCenter);
        });
        let (start, cancel, marker, end) = (ActionId(1), ActionId(2), ActionId(3), ActionId(4));
        tree.set_event_actions(
            popup,
            &[
                (EventKind::AnimationStart, start),
                (EventKind::AnimationCancel, cancel),
                (EventKind::AnimationEnd, end),
            ],
        );
        tree.set_cue_capacity(4);
        tree.set_cue(
            popup,
            CueTrigger::AnimationCancel,
            Some(CueSpec {
                cue: CueId("menu/cancel".into()),
                haptic: HapticKind::Light,
                param: None,
            }),
        );
        tree.park_layer(popup).unwrap();
        tree.defer_animation(
            popup,
            Animation {
                markers: vec![AnimationMarker {
                    offset: 0.75,
                    event: MarkerEvent::Emit(marker),
                }],
                ..Animation::default()
            },
            ChangeSource::Gamepad,
            SeatId(1),
        );
        let actions = |tree: &mut UiTree| {
            let surface = tree.surface_origin(surface);
            tree.drain_actions()
                .map(|action| match action {
                    UiAction::Trigger {
                        action,
                        source,
                        source_kind: ChangeSource::Gamepad,
                        seat,
                        surface: owner,
                        ..
                    } if source == popup && owner == surface => (action, seat),
                    _ => panic!("unexpected action {action:?}"),
                })
                .collect::<Vec<_>>()
        };
        let viewport = ViewportMetrics::new([240.0, 100.0]);
        tree.open_layer(surface, layer).unwrap();
        assert!(tree.close_layer(popup));
        assert!(actions(&mut tree).is_empty());
        assert_eq!(tree.drain_cues().len(), 0);

        tree.set_deferred_animation_origin(popup, ChangeSource::Gamepad, SeatId(1));
        tree.open_layer(surface, layer).unwrap();
        assert!(actions(&mut tree).is_empty());
        tree.layout(LayoutPass::new(viewport));
        assert_eq!(actions(&mut tree), [(start, SeatId(1))]);
        assert!(tree.tick_animations(0.25));
        assert!(tree.close_layer(popup));
        assert!(!tree.animation_running(popup));
        assert_eq!(actions(&mut tree), [(cancel, SeatId(1))]);
        let [cue] = tree.drain_cues().collect::<Vec<_>>().try_into().unwrap();
        assert_eq!(cue.source, popup);
        assert_eq!(cue.trigger, CueTrigger::AnimationCancel);
        assert_eq!(cue.source_kind, ChangeSource::Gamepad);
        assert_eq!(cue.seat, SeatId(1));
        let _ = tree.tick_animations(1.0);
        assert!(actions(&mut tree).is_empty());

        for seat in [SeatId(2), SeatId(3)] {
            tree.set_deferred_animation_origin(popup, ChangeSource::Gamepad, seat);
            tree.open_layer(surface, layer).unwrap();
            assert!(actions(&mut tree).is_empty());
            tree.layout(LayoutPass::new(viewport));
            assert_eq!(actions(&mut tree), [(start, seat)]);
            let _ = tree.tick_animations(1.0);
            assert_eq!(actions(&mut tree), [(marker, seat), (end, seat)]);
            assert!(tree.close_layer(popup));
            assert!(actions(&mut tree).is_empty());
        }
    }

    #[test]
    fn finished_or_cleared_motion_does_not_retain_empty_node_records() {
        let mut tree = UiTree::new();
        let finished = tree.spawn(NodeKind::Box, NodeStyle::default());
        let cleared = tree.spawn(NodeKind::Box, NodeStyle::default());
        let animation = Animation::default();
        tree.set_animation(finished, Some(animation.clone()));
        tree.set_animation(cleared, Some(animation));
        tree.set_animation(cleared, None);
        tree.set_transitions(
            cleared,
            &[(
                MotionProperty::Opacity,
                TransitionSpec {
                    duration: 0.0,
                    curve: Curve::Linear,
                },
            )],
        );
        assert!(!tree.motion.nodes.contains_key(&cleared));
        assert!(!tree.motion.active.contains(&cleared));
        assert!(tree.has_active_animations());
        let _ = tree.tick_animations(1.0);
        assert!(tree.motion.nodes.is_empty());
        assert!(tree.motion.active.is_empty());
    }
}
