use std::{collections::BTreeSet, num::NonZeroU32, sync::Arc};

use fret_render::Color;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use thiserror::Error;

use super::finite;
use crate::{
    ChangeSource, DirtyFlags, EventKind, NodeId, NodeStyle, Transform2d, UiTree, UiValue,
    tree::{accessors, records, style::StyleColumns},
    value::update,
};

mod flip;
mod spring;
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
    }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    pub enum AnimationFill { #[default] None, Forwards, Backwards, Both }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    pub enum AnimationDirection { #[default] Normal, Alternate }
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum AnimationIterations { Count(NonZeroU32), Infinite }
    #[derive()]
    struct TransitionTrack { property: MotionProperty, spec: TransitionSpec, running: Option<RunningTransition> }
    #[derive()]
    struct AnimationPlayer {
        animation: Animation, elapsed: f64, sampled: Option<(f32, bool)>,
        base: SmallVec<[(MotionProperty, Sample); 4]>,
    }
    #[derive(Default)]
    struct NodeMotion {
        transitions: SmallVec<[TransitionTrack; 2]>, player: Option<AnimationPlayer>, exit: Option<Arc<Animation>>,
    }
    #[derive(Default)]
    pub(crate) struct MotionState {
        reduced: bool, preference_revision: u64, nodes: FxHashMap<NodeId, NodeMotion>, active: BTreeSet<NodeId>,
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
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum KeyframeError {
    #[error("keyframes require finite, strictly increasing offsets in 0..=1")]
    InvalidOffsets,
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

enum Channel<'a> {
    Color(&'a mut Color),
    Number(&'a mut f32),
}

impl Channel<'_> {
    fn read(&self) -> Sample {
        match self {
            Self::Color(color) => premultiplied(**color),
            Self::Number(n) => scalar(**n),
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
        }
    }
}

accessors! {
    fn scalar(number: f32) -> Sample = [number, 0.0, 0.0, 0.0];
    fn premultiplied(color: Color) -> Sample = [color.r * color.a, color.g * color.a, color.b * color.a, color.a];
    fn mix(from: Sample, to: Sample, t: f32) -> Sample = std::array::from_fn(|i| from[i] + (to[i] - from[i]) * t);
    fn valid_duration(duration: f32) -> bool = duration.is_finite() && duration > 0.0;
}

macro_rules! motion_properties {
    (colors { $($color:ident : $rgb:ident => $names:pat,)* }
     spatial { $($spatial:ident : $axis:ident $([$index:literal])? => $name:literal,)* }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum MotionProperty { $($color,)* Opacity, $($spatial,)* }

        impl MotionProperty {
            pub fn from_name(name: &str) -> Option<Self> {
                Some(match name {
                    $($names => Self::$color,)*
                    "opacity" => Self::Opacity,
                    $($name => Self::$spatial,)*
                    _ => return None,
                })
            }
            pub(crate) fn spatial(self) -> bool { matches!(self, $(Self::$spatial)|*) }
            fn style(self, s: &mut NodeStyle) -> Option<Channel<'_>> {
                match self {
                    $(Self::$color => Some(Channel::Color(&mut s.$rgb)),)*
                    Self::Opacity => Some(Channel::Number(&mut s.opacity)),
                    _ => None,
                }
            }
            fn retained(self, styles: &mut StyleColumns, id: NodeId) -> Option<Channel<'_>> {
                match self {
                    $(Self::$color => Some(Channel::Color(&mut styles.visual.get_mut(id)?.$rgb)),)*
                    Self::Opacity => Some(Channel::Number(&mut styles.flags.get_mut(id)?.opacity)),
                    _ => None,
                }
            }
            fn transform(self, t: &mut Transform2d) -> Option<Channel<'_>> {
                match self {
                    $(Self::$spatial => Some(Channel::Number(&mut t.$axis $([$index])?)),)*
                    _ => None,
                }
            }
            fn value(self, value: &UiValue) -> Option<Sample> {
                match (self, value) {
                    ($(Self::$color)|*, UiValue::Color(color)) => Some(premultiplied(*color)),
                    ($(Self::$color)|*, UiValue::Null) => Some(self.style(&mut NodeStyle::default())?.read()),
                    ($(Self::$color)|*, _) => None,
                    (Self::Opacity, UiValue::Null) => Some(scalar(1.0)),
                    (_, UiValue::Null) if self.spatial() => Some(self.transform(&mut Transform2d::default())?.read()),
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
        ScaleX: scale[0] => "scale-x",
        ScaleY: scale[1] => "scale-y",
        Rotation: rotation => "rotation",
        OriginX: origin[0] => "origin-x",
        OriginY: origin[1] => "origin-y",
    }
}

impl MotionProperty {
    fn clamp(self, mut value: Sample) -> Sample {
        if self == Self::Opacity {
            value[0] = finite(value[0]).clamp(0.0, 1.0);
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
    accessors! {
        fn duration(&self, reduced: bool) -> f32 = match reduced {
            false => self.spec.duration,
            true if self.property.spatial() => 0.0,
            true => self.spec.duration.min(0.1),
        };
    }
    fn retarget(&mut self, from: Sample, to: Sample, reduced: bool) -> bool {
        let to = self.property.clamp(to);
        if self.running.is_some_and(|track| track.target() == to) {
            return true;
        }
        let spring = !reduced && matches!(self.spec.curve, Curve::Spring { .. });
        self.running = if spring {
            match self.running {
                Some(RunningTransition::Spring(mut states)) => {
                    for (state, target) in states.iter_mut().zip(to) {
                        state.target = target;
                    }
                    Some(RunningTransition::Spring(states))
                }
                _ if from != to => Some(RunningTransition::Spring(std::array::from_fn(|index| {
                    SpringState::new(from[index], to[index])
                }))),
                _ => None,
            }
        } else {
            (from != to && self.duration(reduced) > 0.0).then_some(RunningTransition::Timed {
                from,
                to,
                elapsed: 0.0,
            })
        };
        self.running.is_some()
    }
    fn tick(&mut self, dt: f32, reduced: bool) -> Option<Sample> {
        match self.running? {
            RunningTransition::Spring(mut states) => {
                let Curve::Spring { response, damping } = self.spec.curve else {
                    return self.running.take().map(RunningTransition::target);
                };
                if reduced && self.property.spatial() {
                    self.running = None;
                    return Some(states.map(|state| state.target));
                }
                let response = if reduced {
                    response.min(0.03)
                } else {
                    response
                };
                let damping = if reduced { 1.0 } else { damping };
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
                let duration = self.duration(reduced);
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
    fn total(&self) -> f64 {
        match self.iterations {
            AnimationIterations::Infinite => f64::INFINITY,
            AnimationIterations::Count(count) => f64::from(count.get()) * f64::from(self.duration),
        }
    }
}

impl AnimationPlayer {
    fn running(&self, reduced: bool) -> bool {
        self.elapsed < self.animation.total()
            && !(self.animation.iterations == AnimationIterations::Infinite
                && reduced
                && !self.animation.essential)
    }

    fn owns_sample(&mut self, property: MotionProperty, value: Sample) -> bool {
        if let Some((_, base)) = self.base.iter_mut().find(|(target, _)| *target == property) {
            *base = value;
            return self.sampled.is_some();
        }
        false
    }

    fn restore(&mut self, tree: &mut UiTree, id: NodeId) -> bool {
        self.sampled.take().is_some()
            && self.base.iter().fold(false, |changed, &(prop, value)| {
                tree.apply_motion(id, prop, value, false) | changed
            })
    }

    fn tick(&mut self, tree: &mut UiTree, id: NodeId, dt: f32) -> bool {
        let animation = &self.animation;
        let reduced = tree.motion.reduced && !animation.essential;
        let looping = animation.iterations == AnimationIterations::Infinite;
        let held = reduced && looping;
        let duration = f64::from(animation.duration);
        let total = animation.total();
        if !held {
            self.elapsed = (self.elapsed + f64::from(dt)).min(total);
        }
        let finished = self.elapsed >= total;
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
        if self.sampled.replace((at, reduced)) != Some((at, reduced)) {
            for track in &animation.tracks {
                let progress = if reduced && !looping && track.property.spatial() {
                    1.0
                } else {
                    at
                };
                if let Some(value) = track.sample(progress, animation.curve) {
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
        if node.player.is_some() || node.transitions.iter().any(|track| track.running.is_some()) {
            self.active.insert(id);
        } else {
            self.active.remove(&id);
            if node.transitions.is_empty() && node.exit.is_none() {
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
        let active = transition.is_some_and(|t| t.retarget(from, to, self.reduced));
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
    ) {
        new.opacity = finite(new.opacity).clamp(0.0, 1.0);
        self.retarget_all(
            id,
            |property| Some(property.retained(styles, id)?.read()),
            new,
            MotionProperty::style,
        );
    }

    fn retarget_all<T>(
        &mut self,
        id: NodeId,
        mut old: impl FnMut(MotionProperty) -> Option<Sample>,
        new: &mut T,
        get: for<'a> fn(MotionProperty, &'a mut T) -> Option<Channel<'a>>,
    ) {
        let Some(node) = self.nodes.get_mut(&id) else {
            return;
        };
        if let Some(player) = &mut node.player {
            for (property, base) in &mut player.base {
                if let (Some(previous), Some(next)) = (old(*property), get(*property, new)) {
                    *base = next.read();
                    if player.sampled.is_some() {
                        next.write(previous);
                    }
                }
            }
        }
        for transition in &mut node.transitions {
            let prop = transition.property;
            if node.player.as_ref().is_some_and(|player| {
                player.sampled.is_some() && player.base.iter().any(|(target, _)| *target == prop)
            }) {
                continue;
            }
            if let (Some(old), Some(new)) = (old(prop), get(prop, new))
                && transition.retarget(old, new.read(), self.reduced)
            {
                new.write(old);
                self.active.insert(id);
            }
        }
    }
    accessors! {
        pub(crate) fn retarget_transform(&mut self, id: NodeId, mut old: Transform2d, new: &mut Transform2d) -> () =
            self.retarget_all(id, |property| Some(property.transform(&mut old)?.read()), new, MotionProperty::transform);
        pub(crate) fn remove(&mut self, id: NodeId) -> () = {
            self.nodes.remove(&id); self.active.remove(&id); self.flips.remove(id);
        };
    }
}

impl UiTree {
    accessors! {
        pub fn reduced_motion(&self) -> bool = self.motion.reduced;
        pub fn motion_preference_revision(&self) -> u64 = self.motion.preference_revision;
        /// Reports motion that still needs frame ticks under the current motion preference.
        pub fn has_active_animations(&self) -> bool = self.scroll_motion.running() || self.has_tooltip_work() || self.motion.flips.running() || self.motion.active.iter().any(|id| {
            let node = &self.motion.nodes[id];
            node.transitions.iter().any(|track| track.running.is_some())
                || node.player.as_ref().is_some_and(|player| player.running(self.motion.reduced))
        });
        pub fn set_reduced_motion(&mut self, reduced: bool) -> () = {
            if update(&mut self.motion.reduced, reduced) {
                self.motion.preference_revision = crate::tree::next_identity();
                if let Some(id) = self.focused() { self.reset_caret_blink(id); }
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
            let running = index.and_then(|i| old.swap_remove(i).running);
            node.transitions.push(TransitionTrack {
                property,
                spec,
                running,
            });
        }
        for track in old {
            if let Some(running) = track.running {
                self.apply_motion(id, track.property, running.target(), false);
            }
        }
        self.motion.prune_idle(id);
    }
    pub fn set_animation(&mut self, id: NodeId, animation: Option<Animation>) {
        if self.kind(id).is_none() {
            return;
        }
        let animation = animation
            .filter(|animation| valid_duration(animation.duration) && animation.delay.is_finite());
        let current = self.motion.nodes.get(&id).and_then(|n| n.player.as_ref());
        if current.map(|p| &p.animation) == animation.as_ref() {
            return;
        }
        if let Some(mut old) = self
            .motion
            .nodes
            .get_mut(&id)
            .and_then(|node| node.player.take())
        {
            old.restore(self, id);
        }
        let player = animation.map(|animation| {
            let base = animation
                .tracks
                .iter()
                .filter_map(|track| {
                    let property = track.property;
                    let mut transform = self.transform(id).unwrap_or_default();
                    Some((
                        property,
                        property
                            .transform(&mut transform)
                            .or_else(|| property.retained(&mut self.styles, id))?
                            .read(),
                    ))
                })
                .collect();
            let mut player = AnimationPlayer {
                elapsed: -f64::from(animation.delay),
                animation,
                sampled: None,
                base,
            };
            player.tick(self, id, 0.0);
            player
        });
        self.motion.nodes.entry(id).or_default().player = player;
        self.motion.prune_idle(id);
    }

    pub fn animation_running(&self, id: NodeId) -> bool {
        self.motion
            .nodes
            .get(&id)
            .and_then(|node| node.player.as_ref())
            .is_some()
    }

    /// Registers the finite exit timeline without starting it.
    pub fn set_exit_animation(&mut self, id: NodeId, animation: Option<Arc<Animation>>) {
        if self.kind(id).is_none() || animation.is_none() && !self.motion.nodes.contains_key(&id) {
            return;
        }
        self.motion.nodes.entry(id).or_default().exit = animation.filter(|animation| {
            valid_duration(animation.duration)
                && animation.delay.is_finite()
                && animation.iterations != AnimationIterations::Infinite
        });
        self.motion.prune_idle(id);
    }

    /// Retires input and starts the configured exit while retaining the node for paint.
    #[must_use]
    pub fn start_exit(&mut self, id: NodeId) -> bool {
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
        if !exit.essential && self.reduced_motion() {
            return false;
        }
        let mut animation = (**exit).clone();
        animation.fill = AnimationFill::Forwards;
        self.set_animation(id, None);
        self.set_pseudo_state(id, crate::PseudoState::EXITING, true);
        self.set_animation(id, Some(animation));
        true
    }

    pub fn cancel_exit(&mut self, id: NodeId) {
        if self.pseudo_state(id).contains(crate::PseudoState::EXITING) {
            self.set_animation(id, None);
            self.set_pseudo_state(id, crate::PseudoState::EXITING, false);
        }
    }
    /// Advances running motion and reports whether the frame changed or motion remains active.
    #[must_use]
    pub fn tick_animations(&mut self, delta_seconds: f32) -> bool {
        let mut nodes = std::mem::take(&mut self.motion.nodes);
        let mut active = std::mem::take(&mut self.motion.active);
        let (dt, reduced) = (finite(delta_seconds).max(0.0), self.reduced_motion());
        let mut busy = self.tick_scroll_motion(dt) | self.tick_layout_transitions(dt);
        let mut finished_layers = SmallVec::<[_; 2]>::new();
        active.retain(|&id| {
            let node = nodes.get_mut(&id).expect("active motion");
            let mut running = false;
            for transition in &mut node.transitions {
                if let Some(value) = transition.tick(dt, reduced) {
                    busy |= self.apply_motion(id, transition.property, value, false);
                    running |= transition.running.is_some();
                    if transition.running.is_none() {
                        let _ =
                            self.trigger(id, &EventKind::TransitionEnd, ChangeSource::Programmatic);
                    }
                }
            }
            if let Some(player) = &mut node.player {
                busy |= player.tick(self, id, dt);
                busy |= player.running(reduced);
                if player.elapsed >= player.animation.total() {
                    if self.pseudo_state(id).contains(crate::PseudoState::EXITING)
                        && self.layers().contains(id)
                    {
                        player.restore(self, id);
                        finished_layers.push(id);
                    }
                    node.player = None;
                    let _ = self.trigger(id, &EventKind::AnimationEnd, ChangeSource::Programmatic);
                }
            }
            busy |= running;
            let keep_active = node.player.is_some() || running;
            if !keep_active && node.transitions.is_empty() && node.exit.is_none() {
                nodes.remove(&id);
            }
            keep_active
        });
        self.motion.nodes = nodes;
        self.motion.active = active;
        for id in finished_layers {
            let _ = self.close_layer(id);
            self.set_pseudo_state(id, crate::PseudoState::EXITING, false);
        }
        self.reconcile_active_pointer_hover();
        busy | self.tick_all_tooltips(dt)
    }
    fn apply_motion(
        &mut self,
        id: NodeId,
        prop: MotionProperty,
        value: Sample,
        retarget: bool,
    ) -> bool {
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
        Ok(Self { property, frames })
    }

    pub fn property(&self) -> MotionProperty {
        self.property
    }

    pub fn frames(&self) -> &[(f32, UiValue)] {
        &self.frames
    }

    fn sample(&self, at: f32, curve: Curve) -> Option<Sample> {
        let i = self.frames.partition_point(|(time, _)| *time <= at);
        let (start, from) = self.frames.get(i.saturating_sub(1))?;
        let from = self.property.value(from)?;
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
    use crate::{NodeKind, NodeStyle, UiTree};

    use super::{Animation, Curve, MotionProperty, TransitionSpec};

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
