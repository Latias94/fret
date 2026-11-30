use std::collections::BTreeSet;

use fret_render::Color;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use thiserror::Error;

use super::finite;
use crate::{
    DirtyFlags, NodeId, NodeStyle, Transform2d, UiTree, UiValue,
    tree::{accessors, records, style::StyleColumns},
    value::update,
};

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
        pub duration: f32, pub curve: Curve, pub looping: bool, pub essential: bool, pub tracks: Vec<KeyframeTrack>,
    }
    #[derive()]
    struct TransitionTrack { property: MotionProperty, spec: TransitionSpec, running: Option<([Sample; 2], f32)> }
    #[derive()]
    struct AnimationPlayer { animation: Animation, elapsed: f32, sampled: Option<(f32, bool)> }
    #[derive(Default)]
    struct NodeMotion { transitions: SmallVec<[TransitionTrack; 2]>, player: Option<AnimationPlayer> }
    #[derive(Default)]
    pub(crate) struct MotionState { reduced: bool, preference_revision: u64, nodes: FxHashMap<NodeId, NodeMotion>, active: BTreeSet<NodeId> }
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
            Self::Spring { response, damping } => SpringSolver::solve(p, response, damping),
            Self::Steps(count, jump_start) => {
                let steps = f32::from(count.max(1));
                ((p * steps).floor() + if jump_start { 1.0 } else { 0.0 }) / steps
            }
        };
        if sample.is_finite() { sample } else { p }
    }
}

#[derive(Debug)]
pub struct SpringSolver;
impl SpringSolver {
    /// Unit step response with zero initial velocity. `response` is the undamped period.
    pub fn solve(time: f32, response: f32, damping: f32) -> f32 {
        let t = time.max(0.0) * std::f32::consts::TAU / response.max(0.0001);
        let z = damping.max(0.0);
        if (z - 1.0).abs() <= 0.0001 {
            return 1.0 - (-t).exp() * (1.0 + t);
        }
        let w = (1.0 - z * z).abs().sqrt();
        if z < 1.0 {
            let (sin, cos) = (w * t).sin_cos();
            return 1.0 - (-z * t).exp() * (cos + z * sin / w);
        }
        let fast = z + w;
        let slow = fast.recip();
        1.0 - (fast * (-slow * t).exp() - slow * (-fast * t).exp()) / (2.0 * w)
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
            Self::Color(c) => [c.r, c.g, c.b, c.a],
            Self::Number(n) => scalar(**n),
        }
    }
    fn write(self, [r, g, b, a]: Sample) -> bool {
        match self {
            Self::Color(slot) => update(slot, Color::from_linear(r, g, b, a.clamp(0.0, 1.0))),
            Self::Number(slot) => update(slot, r),
        }
    }
}

accessors! {
    fn scalar(number: f32) -> Sample = [number, 0.0, 0.0, 0.0];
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
                    ($(Self::$color)|*, UiValue::Color(c)) => Some([c.r, c.g, c.b, c.a]),
                    ($(Self::$color)|*, _) => None,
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
        if self.running.is_some_and(|(values, _)| values[1] == to) {
            return true;
        }
        let enabled = from != to && self.duration(reduced) > 0.0;
        self.running = enabled.then_some(([from, to], 0.0));
        enabled
    }
    fn tick(&mut self, dt: f32, reduced: bool) -> Option<Sample> {
        let ([from, to], elapsed) = self.running?;
        let elapsed = elapsed + dt;
        let duration = self.duration(reduced);
        self.running = (elapsed < duration).then_some(([from, to], elapsed));
        Some(self.running.map_or(to, |_| {
            mix(from, to, self.spec.curve.sample(elapsed / duration))
        }))
    }
}

impl AnimationPlayer {
    accessors! {
        fn running(&self, reduced: bool) -> bool = if self.animation.looping {
            !reduced || self.animation.essential
        } else { self.elapsed < self.animation.duration };
    }
    fn tick(&mut self, tree: &mut UiTree, id: NodeId, dt: f32) -> bool {
        let a = &self.animation;
        let reduced = tree.motion.reduced && !a.essential;
        let held = reduced && a.looping;
        self.elapsed = match (held, a.looping) {
            (true, _) => self.elapsed,
            (_, true) => (self.elapsed + dt.rem_euclid(a.duration)).rem_euclid(a.duration),
            _ => (self.elapsed + dt).min(a.duration),
        };
        let at = if held { 0.0 } else { self.elapsed / a.duration };
        let mut busy = self.running(tree.motion.reduced);
        if self.sampled.replace((at, reduced)) != Some((at, reduced)) {
            for track in &a.tracks {
                let t = if reduced && !a.looping && track.property.spatial() {
                    1.0
                } else {
                    at
                };
                if let Some(value) = track.sample(t, a.curve) {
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
            if node.transitions.is_empty() {
                self.nodes.remove(&id);
            }
        }
    }

    fn retarget(&mut self, id: NodeId, prop: MotionProperty, from: Sample, to: Sample) -> bool {
        let transition = self
            .nodes
            .get_mut(&id)
            .and_then(|n| n.transitions.iter_mut().find(|t| t.property == prop));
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
        let transitions = self
            .nodes
            .get_mut(&id)
            .into_iter()
            .flat_map(|node| &mut node.transitions);
        for transition in transitions {
            let prop = transition.property;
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
        pub(crate) fn remove(&mut self, id: NodeId) -> () = { self.nodes.remove(&id); self.active.remove(&id); };
    }
}

impl UiTree {
    accessors! {
        pub fn reduced_motion(&self) -> bool = self.motion.reduced;
        pub fn motion_preference_revision(&self) -> u64 = self.motion.preference_revision;
        /// Reports motion that still needs frame ticks under the current motion preference.
        pub fn has_active_animations(&self) -> bool = self.scroll_motion.running() || self.has_tooltip_work() || self.motion.active.iter().any(|id| {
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
            if let Some((values, _)) = track.running {
                self.apply_motion(id, track.property, values[1], false);
            }
        }
        self.motion.prune_idle(id);
    }
    pub fn set_animation(&mut self, id: NodeId, animation: Option<Animation>) {
        if self.kind(id).is_none() {
            return;
        }
        let animation = animation.filter(|a| valid_duration(a.duration));
        let current = self.motion.nodes.get(&id).and_then(|n| n.player.as_ref());
        if current.map(|p| &p.animation) == animation.as_ref() {
            return;
        }
        let player = animation.map(|animation| {
            let mut player = AnimationPlayer {
                animation,
                elapsed: 0.0,
                sampled: None,
            };
            player.tick(self, id, 0.0);
            player
        });
        self.motion.nodes.entry(id).or_default().player = player;
        self.motion.prune_idle(id);
    }
    /// Advances running motion and reports whether the frame changed or motion remains active.
    #[must_use]
    pub fn tick_animations(&mut self, delta_seconds: f32) -> bool {
        let mut nodes = std::mem::take(&mut self.motion.nodes);
        let mut active = std::mem::take(&mut self.motion.active);
        let (dt, reduced) = (finite(delta_seconds).max(0.0), self.reduced_motion());
        let mut busy = self.tick_scroll_motion(dt);
        active.retain(|&id| {
            let node = nodes.get_mut(&id).expect("active motion");
            let mut running = false;
            for transition in &mut node.transitions {
                if let Some(value) = transition.tick(dt, reduced) {
                    busy |= self.apply_motion(id, transition.property, value, false);
                    running |= transition.running.is_some();
                }
            }
            // Timelines win over transitions on the same node.
            if let Some(player) = &mut node.player {
                busy |= player.tick(self, id, dt);
                if !player.animation.looping && !player.running(reduced) {
                    node.player = None;
                }
            }
            busy |= running;
            let keep_active = node.player.is_some() || running;
            if !keep_active && node.transitions.is_empty() {
                nodes.remove(&id);
            }
            keep_active
        });
        self.motion.nodes = nodes;
        self.motion.active = active;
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
        let animation = Animation {
            duration: 1.0,
            curve: Curve::Linear,
            looping: false,
            essential: false,
            tracks: Vec::new(),
        };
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
