use std::{
    collections::BTreeSet,
    num::{NonZeroU32, NonZeroU64},
    ops::Bound::{Excluded, Unbounded},
    sync::Arc,
    time::Duration,
};

use fret_render::{BoxShadow, Color, QuadDecoration};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;
use thiserror::Error;

use super::finite;
use crate::{
    ChangeSource, ClockDomain, DirtyFlags, EventKind, NodeId, NodeStyle, OccupantId, PseudoState,
    SeatId, Transform2d, UiTree, UiValue, WakeDemand,
    motion_api::MotionSampleLease,
    tree::{
        accessors, records,
        style::{
            ShadowField, ShadowProperty, ShadowValue, StyleColumns, edit_decoration, edit_shadow,
            has_primary_shadow, primary_shadow,
        },
    },
    value::update,
};

mod curve;
use curve::CurveTrack;
mod flip;
pub use flip::FlipState;
mod marker;
mod material {
    include!("motion/material.rs");

    impl AnimationPlayer {
        pub(super) fn compose_material(
            &mut self,
            tree: &mut UiTree,
            id: NodeId,
            fills: &[(MotionProperty, Sample)],
        ) -> bool {
            if self.material.is_none() {
                self.capture_material_base(tree, id);
                if self.material.is_none()
                    && (self.manual.iter().any(|entry| {
                        entry.sample.is_some()
                            && matches!(entry.property, MotionProperty::MaterialParam(_))
                    }) || self
                        .timelines
                        .iter()
                        .filter_map(super::AnimationSlot::playing)
                        .chain(&self.exits)
                        .any(|timeline| {
                            timeline.animation.tracks.iter().any(|track| {
                                matches!(track.property, MotionProperty::MaterialParam(_))
                            })
                        }))
                {
                    tree.prepare_material_payload(id);
                    self.material = Some(Box::new(MaterialPlayback {
                        base: tree.material_parameters[id],
                        channels: 0,
                    }));
                }
            }
            let Some(state) = &mut self.material else {
                let mut changed = false;
                for &(property, value) in fills {
                    if let MotionProperty::MaterialParam(param) = property {
                        changed |= tree.write_material_sample(id, param, value);
                    }
                }
                return changed;
            };
            for &(property, value) in fills {
                if let MotionProperty::MaterialParam(param) = property {
                    param.write(&mut state.base, value);
                }
            }
            let mut payload = state.base;
            state.channels = 0;
            for channel in &self.animation.tracks {
                if let (MotionProperty::MaterialParam(param), Some(sample)) =
                    (channel.property, channel.next)
                {
                    state.channels |= param.channel_mask();
                    param.write(&mut payload, sample);
                }
            }
            self.sampled = (state.channels != 0).then_some(());
            if state.channels == 0 {
                return tree.restore_material_payload(id, state);
            }
            let changed = update(&mut tree.material_parameters[id], payload);
            tree.mark_material_payload_changed(id, changed)
        }
    }
}
mod spring;
pub use marker::{AnimationMarker, MarkerEvent};
use marker::{MarkerBudget, MarkerCursor, MarkerWindow};
pub use material::MaterialParam;
use material::MaterialPlayback;
use spring::Epsilon;
pub use spring::SpringState;

records! {
    #[derive(Clone, Copy, PartialEq)]
    /// Maps normalized segment time to interpolation progress.
    pub enum Curve {
        /// Interpolates at a constant rate.
        Linear,
        /// Cubic Bézier control points `(x1, y1, x2, y2)` between `(0, 0)` and `(1, 1)`.
        CubicBezier(f32, f32, f32, f32),
        /// Samples a damped oscillator over the segment duration.
        Spring {
            /// Undamped period in seconds.
            response: f32,
            /// Ratio to critical damping, where `1` is critically damped.
            damping: f32,
        },
        /// A nonzero step count and whether the first jump occurs at the start.
        Steps(u16, bool),
    }
    #[derive(Clone, Copy, PartialEq)]
    /// Timing for an implicit property transition or one sampled segment.
    pub struct TransitionSpec {
        /// Duration in seconds.
        pub duration: f32,
        /// Easing applied between the old and new values.
        pub curve: Curve,
    }
    #[derive(Clone, PartialEq)]
    /// Validated keyframes for one paint property, with optional per-stop easing.
    pub struct KeyframeTrack {
        property: MotionProperty,
        /// Ordered offsets in `0..=1`, with paint-only values.
        frames: Vec<(f32, UiValue)>,
        stop_curves: Option<Box<[Option<Curve>]>>,
    }
    #[derive(Clone, PartialEq)]
    /// Playback configuration for a set of paint-only keyframes.
    pub struct Animation {
        /// Duration of one iteration in seconds.
        pub duration: f32,
        /// Delay before playback in seconds. A negative value starts partway through playback.
        pub delay: f32,
        /// Default easing for segments without a per-stop override.
        pub curve: Curve,
        /// Whether to apply endpoint samples during the delay or after playback.
        pub fill: AnimationFill,
        /// Number of times to play the keyframes.
        pub iterations: AnimationIterations,
        /// Direction of playback for each iteration.
        pub direction: AnimationDirection,
        /// Allows playback when reduced motion is enabled.
        pub essential: bool,
        /// Property tracks sampled by the shared playhead.
        pub tracks: Vec<KeyframeTrack>,
        /// Markers ordered by offset, with source order preserved at equal offsets.
        pub markers: Vec<AnimationMarker>,
    }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    /// Controls when a timeline contributes an endpoint sample outside active playback.
    pub enum AnimationFill {
        /// Applies the animation sample only during playback.
        #[default]
        None,
        /// Retains the last sampled endpoint after playback finishes.
        Forwards,
        /// Applies the first sampled endpoint during the delay.
        Backwards,
        /// Applies the first endpoint during the delay and retains the last one after playback.
        Both,
    }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    /// Direction of progress through keyframes over successive iterations.
    pub enum AnimationDirection {
        /// Plays from offset zero to one on every iteration.
        #[default]
        Normal,
        /// Alternates directions, starting at offset zero.
        Alternate,
        /// Plays from offset one to zero on every iteration.
        Reverse,
        /// Alternates directions, starting at offset one.
        AlternateReverse,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    /// Finite or indefinite repeat count of a timeline.
    pub enum AnimationIterations {
        /// Plays the specified nonzero number of iterations.
        Count(NonZeroU32),
        /// Repeats until replaced or stopped by the runtime.
        Infinite,
    }
    #[derive()]
    struct TransitionTrack {
        occupant: OccupantId,
        property: MotionProperty,
        spec: TransitionSpec,
        running: Option<CurveTrack>,
        remove_shadow_on_end: bool,
        retained_for_reopen: bool,
        temporary: bool,
    }
    #[derive()]
    struct Timeline {
        animation: Arc<Animation>, elapsed: f64, sampled: Option<(f32, bool)>, markers: MarkerCursor,
        occupant: Option<OccupantId>,
        resume_from: Option<ResumeSamples>,
        origin: MotionOrigin, started: bool, settled: bool, rate: f32, paused: bool,
        hold_delay: bool, awaiting_placement: bool, delay_deadline: Option<u64>,
    }
    #[derive(Clone, Copy)]
    struct MotionOrigin {
        source: ChangeSource, seat: SeatId, seat_generation: u64,
    }
    #[derive()]
    struct EntranceAnimation {
        animation: Arc<Animation>, pending_origin: Option<MotionOrigin>,
        resume: bool,
    }
    #[derive()]
    enum AnimationRegistration {
        Ordinary,
        Entrance(EntranceAnimation),
        Restart,
    }
    #[derive()]
    struct AnimationSlot {
        name: Option<SmolStr>, timeline: Option<Timeline>, registration: AnimationRegistration,
    }
    #[derive()]
    struct AnimatedChannel {
        property: MotionProperty, base: Sample, next: Option<Sample>,
    }
    #[derive(Default)]
    struct ComposedAnimation {
        tracks: SmallVec<[AnimatedChannel; 4]>,
    }
    #[derive()]
    struct MotionOverride {
        property: MotionProperty, sample: Option<Sample>, lease: Option<NonZeroU64>,
    }
    #[derive(Default)]
    struct AnimationPlayer {
        timelines: SmallVec<[AnimationSlot; 1]>, exits: Vec<Timeline>, marker_next: usize,
        manual: SmallVec<[MotionOverride; 4]>,
        animation: ComposedAnimation, sampled: Option<()>,
        base_shadow_absent: [bool; 2], material: Option<Box<MaterialPlayback>>,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ExitPhase {
        AwaitingStyles,
        Animating,
    }
    #[derive()]
    struct ExitRegistration {
        name: Option<SmolStr>, animation: Arc<Animation>,
    }
    #[derive(Default)]
    struct NodeMotion {
        transitions: SmallVec<[TransitionTrack; 2]>, player: Option<Box<AnimationPlayer>>,
        exit: Option<Box<SmallVec<[ExitRegistration; 1]>>>, exit_phase: Option<ExitPhase>,
        exit_transition: bool, transitions_suspended: bool,
        frozen: bool, clock: ClockDomain,
    }
    #[derive(Default)]
    pub(crate) struct MotionState {
        reduced: bool, preference_revision: u64, nodes: FxHashMap<NodeId, NodeMotion>, active: BTreeSet<NodeId>,
        frame_epoch: Option<u64>, catch_up_epoch: Option<u64>, frame_ns: Option<u64>,
        catching_up: bool, marker_budget: Option<MarkerBudget>, tick_count: u64,
        elapsed: [Duration; 2], frame_start: [Duration; 2], real_dt: f32,
        invisible_exits: Vec<NodeId>,
        exit_ancestors: FxHashMap<NodeId, ExitAncestor>,
        exit_blockers: FxHashSet<NodeId>, exit_walk: Vec<NodeId>,
        pub(crate) transition_epochs: FxHashMap<NodeId, u64>,
        marker_after: Option<NodeId>, starting: BTreeSet<NodeId>,
        pub(crate) text_effect_time: Duration,
        pub(crate) flips: flip::LayoutTransitions,
        pub(crate) glide_starts: FxHashMap<NodeId, crate::spatial::GlideStart>,
    }
}

#[derive(Debug, Clone, Copy)]
struct ExitAncestor {
    opacity: Option<f32>,
    active: bool,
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

/// Validation failure when constructing a track or assigning per-stop easing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum KeyframeError {
    /// The track is empty or its offsets are unordered, non-finite, or out of range.
    #[error("keyframes require finite, strictly increasing offsets in 0..=1")]
    InvalidOffsets,
    /// A custom material value is incompatible with its parameter's type.
    #[error("keyframe value does not match the material parameter type")]
    InvalidMaterialValue,
    /// The offset supplied for a curve override has no stop.
    #[error("no keyframe exists at the given offset")]
    MissingStop,
    /// A curve has invalid control points, spring coefficients, or step count.
    #[error("invalid keyframe curve")]
    InvalidCurve,
}

impl Curve {
    /// Checks that easing parameters are valid for an authored keyframe segment.
    pub fn is_valid(self) -> bool {
        match self {
            Self::Linear => true,
            Self::CubicBezier(x1, y1, x2, y2) => {
                [x1, x2].into_iter().all(|x| (0.0..=1.0).contains(&x))
                    && y1.is_finite()
                    && y2.is_finite()
            }
            Self::Spring { response, damping } => {
                response.is_finite() && response > 0.0 && damping.is_finite() && damping >= 0.0
            }
            Self::Steps(count, _) => count != 0,
        }
    }

    /// Samples normalized progress using a one-second segment.
    pub fn sample(self, progress: f32) -> f32 {
        self.sample_with_duration(progress, 1.0)
    }

    /// Samples a segment. Springs use elapsed seconds and settle exactly at the end.
    pub fn sample_with_duration(self, progress: f32, duration: f32) -> f32 {
        let p = progress.max(0.0);
        if p >= 1.0 {
            return 1.0;
        }
        let sample = match self {
            Self::Linear => p,
            Self::CubicBezier(..) if p == 0.0 => 0.0,
            Self::CubicBezier(x1, y1, x2, y2) => cubic_value(cubic_parameter(p, x1, x2), y1, y2),
            Self::Spring { response, damping } => {
                let mut spring = SpringState::new(0.0, 1.0);
                spring.advance(p * duration, response, damping);
                spring.pos
            }
            Self::Steps(count, jump_start) => {
                let steps = f32::from(count.max(1));
                ((p * steps).floor() + if jump_start { 1.0 } else { 0.0 }) / steps
            }
        };
        if sample.is_finite() { sample } else { p }
    }

    fn slope_at(self, progress: f32) -> f32 {
        match self {
            Self::Linear => 1.0,
            Self::CubicBezier(x1, y1, x2, y2) => {
                let [x1, x2] = [x1, x2].map(|x| x.clamp(0.0, 1.0));
                if progress == 0.0 {
                    return if x1 != 0.0 {
                        y1 / x1
                    } else if y1 != 0.0 {
                        f32::INFINITY.copysign(y1)
                    } else if x2 != 0.0 {
                        y2 / x2
                    } else if y2 != 0.0 {
                        f32::INFINITY.copysign(y2)
                    } else {
                        1.0
                    };
                }
                let t = cubic_parameter(progress, x1, x2);
                let slope = |a, b| {
                    let u = 1.0 - t;
                    u * u * a + 2.0 * u * t * (b - a) + t * t * (1.0 - b)
                };
                finite(slope(y1, y2) / slope(x1, x2))
            }
            _ => 0.0,
        }
    }

    fn monotone(self) -> bool {
        match self {
            Self::Linear | Self::Steps(..) => true,
            Self::CubicBezier(_, y1, _, y2) => 0.0 <= y1 && y1 <= y2 && y2 <= 1.0,
            Self::Spring { damping, .. } => damping >= 1.0,
        }
    }
}

fn cubic_value(t: f32, a: f32, b: f32) -> f32 {
    let u = 1.0 - t;
    3.0 * u * t * (u * a + t * b) + t * t * t
}

fn cubic_parameter(progress: f32, x1: f32, x2: f32) -> f32 {
    if progress == 0.0 {
        return 0.0;
    }
    let [x1, x2] = [x1, x2].map(|x| x.clamp(0.0, 1.0));
    const CELL: f32 = 1.0 / 65536.0;
    let estimate = || {
        let mut t = progress;
        for _ in 0..4 {
            let u = 1.0 - t;
            let slope = 3.0 * (u * u * x1 + 2.0 * u * t * (x2 - x1) + t * t * (1.0 - x2));
            // In nearly flat regions, float rounding can span several cells of the search grid.
            if slope <= 0.03 {
                return None;
            }
            let step = (cubic_value(t, x1, x2) - progress) / slope;
            t -= step;
            if !(0.0..1.0).contains(&t) {
                return None;
            }
            if step.abs() < CELL * 0.25 {
                break;
            }
        }
        // Check the original dyadic bracket to retain the exact legacy sample, including ties.
        let edge = (t / CELL).round() * CELL;
        let (lo, hi) = if cubic_value(edge, x1, x2) < progress {
            (edge, edge + CELL)
        } else {
            (edge - CELL, edge)
        };
        (lo >= 0.0
            && hi <= 1.0
            && if hi == edge {
                cubic_value(lo, x1, x2) < progress
            } else {
                cubic_value(hi, x1, x2) >= progress
            })
        .then_some(lo.midpoint(hi))
    };
    if let Some(t) = estimate() {
        return t;
    }
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for _ in 0..16 {
        let t = lo.midpoint(hi);
        if cubic_value(t, x1, x2) < progress {
            lo = t;
        } else {
            hi = t;
        }
    }
    lo.midpoint(hi)
}

type Sample = [f32; 4];
type ResumeSamples = Box<[(MotionProperty, Sample)]>;

struct KeyframeSegment {
    start: f32,
    end: f32,
    from: Sample,
    to: Sample,
    curve: Curve,
}

impl KeyframeSegment {
    fn sample(&self, at: f32, duration: f32) -> Sample {
        if at <= self.start || self.start == self.end {
            return self.from;
        }
        let span = self.end - self.start;
        mix(
            self.from,
            self.to,
            self.curve
                .sample_with_duration((at - self.start) / span, duration * span),
        )
    }
}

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
        .map(finite)
    }
    fn write(self, [r, g, b, a]: Sample) -> bool {
        match self {
            Self::Color(slot) => update(
                slot,
                if a > 1e-6 {
                    Color::from_linear(
                        finite(r / a),
                        finite(g / a),
                        finite(b / a),
                        a.clamp(0.0, 1.0),
                    )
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

fn finite_color(color: Color) -> Color {
    let [r, g, b, a] = color.to_array().map(finite);
    Color::from_linear(r, g, b, a)
}

accessors! {
    fn scalar(number: f32) -> Sample = [number, 0.0, 0.0, 0.0];
    fn premultiplied(color: Color) -> Sample = {
        let Color { r, g, b, a } = finite_color(color);
        let a = a.clamp(0.0, 1.0);
        [r * a, g * a, b * a, a]
    };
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
    (colors { $($(#[$color_doc:meta])* $color:ident : $rgb:ident => $names:pat,)* }
     spatial { $($(#[$spatial_doc:meta])* $spatial:ident : $axis:ident $([$index:literal])? => $name:literal,)* }
     shadows { $($(#[$shadow_doc:meta])* $shadow:ident : $field:ident, $inset:literal => $shadow_name:literal,)* }) => {
        /// Paint or transform channel supported by transitions and keyframes.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        pub enum MotionProperty {
            $($(#[$color_doc])* $color,)*
            /// Overall node opacity as a fraction.
            Opacity,
            $($(#[$spatial_doc])* $spatial,)*
            $($(#[$shadow_doc])* $shadow,)*
            /// Typed field of a custom material's parameter payload.
            MaterialParam(MaterialParam),
        }

        impl MotionProperty {
            /// Resolves an authored property name, including typed custom material parameters.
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
                    $(Self::$color => {
                        styles.flags.get(id)?;
                        Some(Channel::Color(&mut styles.visual[id].$rgb))
                    },)*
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
        /// Background fill color.
        Background: background => "background" | "bg",
        /// Border stroke color.
        BorderColor: border_color => "border-color",
        /// Default text foreground color.
        TextColor: text_color => "color" | "text-color",
        /// Tint color applied to content such as images.
        Tint: tint => "tint",
    }
    spatial {
        /// Horizontal paint translation in logical pixels.
        TranslateX: translate[0] => "translate-x",
        /// Vertical paint translation in logical pixels.
        TranslateY: translate[1] => "translate-y",
        /// Depth translation for projected transforms.
        TranslateZ: translate_z => "translate-z",
        /// Horizontal scale about the transform origin.
        ScaleX: scale[0] => "scale-x",
        /// Vertical scale about the transform origin.
        ScaleY: scale[1] => "scale-y",
        /// In-plane rotation in radians.
        Rotation: rotation => "rotation",
        /// Horizontal shear angle in radians.
        SkewX: skew[0] => "skew-x",
        /// Vertical shear angle in radians.
        SkewY: skew[1] => "skew-y",
        /// Projected rotation about the horizontal axis, in radians.
        RotateX: rotate_x => "rotate-x",
        /// Projected rotation about the vertical axis, in radians.
        RotateY: rotate_y => "rotate-y",
        /// Perspective distance in logical pixels.
        Perspective: perspective => "perspective",
        /// Horizontal fraction of the border box used as the transform origin.
        OriginX: origin[0] => "origin-x",
        /// Vertical fraction of the border box used as the transform origin.
        OriginY: origin[1] => "origin-y",
    }
    shadows {
        /// Both offset components of the primary outer shadow.
        ShadowOffset: Offset, false => "shadow-offset",
        /// Horizontal offset of the primary outer shadow.
        ShadowOffsetX: OffsetX, false => "shadow-offset-x",
        /// Vertical offset of the primary outer shadow.
        ShadowOffsetY: OffsetY, false => "shadow-offset-y",
        /// Blur radius of the primary outer shadow.
        ShadowBlur: Blur, false => "shadow-blur",
        /// Spread of the primary outer shadow.
        ShadowSpread: Spread, false => "shadow-spread",
        /// Color of the primary outer shadow.
        ShadowColor: Color, false => "shadow-color",
        /// Horizontal offset of the primary inset shadow.
        InsetShadowOffsetX: OffsetX, true => "inset-shadow-offset-x",
        /// Vertical offset of the primary inset shadow.
        InsetShadowOffsetY: OffsetY, true => "inset-shadow-offset-y",
        /// Blur radius of the primary inset shadow.
        InsetShadowBlur: Blur, true => "inset-shadow-blur",
        /// Spread of the primary inset shadow.
        InsetShadowSpread: Spread, true => "inset-shadow-spread",
        /// Color of the primary inset shadow.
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
    /// Encodes an authored value in the same sample space as retained motion.
    pub fn encode_sample(self, value: &UiValue) -> Option<[f32; 4]> {
        self.value(value)
    }

    /// Returns the neutral retained sample for an unset channel.
    pub fn default_sample(self) -> [f32; 4] {
        self.transform(&mut Transform2d::default())
            .map(|channel| channel.read())
            .or_else(|| {
                self.style(&mut NodeStyle::default())
                    .map(|channel| channel.read())
            })
            .unwrap_or_default()
    }

    fn clamp(self, mut value: Sample) -> Sample {
        if self == Self::Opacity {
            value[0] = finite(value[0]).clamp(0.0, 1.0);
        } else if matches!(self, Self::ShadowBlur | Self::InsetShadowBlur) {
            value[0] = finite(value[0]).max(0.0);
        }
        value
    }

    fn channels(self, value: Sample, mut visit: impl FnMut(Self, Sample)) {
        match self {
            Self::ShadowOffset => {
                visit(Self::ShadowOffsetX, scalar(value[0]));
                visit(Self::ShadowOffsetY, scalar(value[1]));
            }
            Self::MaterialParam(param)
                if MaterialParam::vec4(param.byte_offset()) == Some(param) =>
            {
                for (index, value) in value.into_iter().enumerate() {
                    if let Some(lane) = MaterialParam::float(param.byte_offset() + index as u8 * 4)
                    {
                        visit(Self::MaterialParam(lane), scalar(value));
                    }
                }
            }
            _ => visit(self, value),
        }
    }

    /// Returns the independent writer channels covered by this property.
    pub fn writer_channels(self) -> SmallVec<[Self; 4]> {
        let mut channels = SmallVec::new();
        self.channels([0.0; 4], |channel, _| channels.push(channel));
        channels
    }

    fn overlaps(self, other: Self) -> bool {
        self == other
            || match (self, other) {
                (Self::ShadowOffset, Self::ShadowOffsetX | Self::ShadowOffsetY)
                | (Self::ShadowOffsetX | Self::ShadowOffsetY, Self::ShadowOffset) => true,
                (Self::MaterialParam(left), Self::MaterialParam(right)) => {
                    left.channel_mask() & right.channel_mask() != 0
                }
                _ => false,
            }
    }
}

impl MotionProperty {
    fn convergence(self) -> Epsilon {
        match self {
            Self::TranslateX
            | Self::TranslateY
            | Self::TranslateZ
            | Self::Perspective
            | Self::ShadowOffset
            | Self::ShadowOffsetX
            | Self::ShadowOffsetY
            | Self::ShadowBlur
            | Self::ShadowSpread
            | Self::InsetShadowOffsetX
            | Self::InsetShadowOffsetY
            | Self::InsetShadowBlur
            | Self::InsetShadowSpread => Epsilon::PIXELS,
            Self::ScaleX
            | Self::ScaleY
            | Self::RotateX
            | Self::RotateY
            | Self::Rotation
            | Self::SkewX
            | Self::SkewY
            | Self::OriginX
            | Self::OriginY => Epsilon::TRANSFORM,
            Self::Opacity
            | Self::Background
            | Self::BorderColor
            | Self::TextColor
            | Self::Tint
            | Self::ShadowColor
            | Self::InsetShadowColor => Epsilon::COLOR,
            Self::MaterialParam(_) => Epsilon::VALUE,
        }
    }
}

impl TransitionTrack {
    fn retire(&mut self, occupant: OccupantId) -> Option<(MotionProperty, Sample, bool)> {
        self.occupant = occupant;
        self.retained_for_reopen = false;
        let remove_shadow = std::mem::take(&mut self.remove_shadow_on_end);
        Some((self.property, self.running.take()?.target(), remove_shadow))
    }

    fn retarget(&mut self, from: Sample, to: Sample, reduced: bool) -> bool {
        if reduced {
            self.running = None;
            return false;
        }
        let to = self.property.clamp(to.map(finite));
        if self.running.is_some_and(|track| track.target() == to) {
            return true;
        }
        let mut previous = self.running;
        if self.temporary
            && std::mem::take(&mut self.retained_for_reopen)
            && !matches!(self.spec.curve, Curve::Spring { .. })
        {
            // An ending-only declaration supplies the timing for a fresh reopen.
            previous = None;
        }
        self.running = CurveTrack::new(self.spec, from, to, previous, self.property.convergence());
        self.running.is_some()
    }

    fn tick(&mut self, dt: f32, reduced: bool) -> Option<Sample> {
        let mut track = self.running?;
        if reduced || !track.advance(dt) {
            self.running = None;
            Some(track.target())
        } else {
            self.running = Some(track);
            Some(track.sample().position)
        }
    }
}

impl NodeMotion {
    fn exit_opacity_transition(&self) -> Option<CurveTrack> {
        if self.player.as_ref().is_some_and(|player| {
            player.timelines.iter().any(AnimationSlot::has_playback)
                || !player.exits.is_empty()
                || !player.manual.is_empty()
        }) {
            return None;
        }
        let mut running = self
            .transitions
            .iter()
            .filter(|track| track.running.is_some());
        let track = running.next()?;
        if track.property == MotionProperty::Opacity && running.next().is_none() {
            track.running
        } else {
            None
        }
    }
}

impl Animation {
    fn valid(&self) -> bool {
        self.duration.is_finite()
            && (self.duration > 0.0
                || self.duration == 0.0 && self.iterations != AnimationIterations::Infinite)
            && self.delay.is_finite()
            && self.valid_markers()
    }

    fn iteration_count(&self) -> f64 {
        match self.iterations {
            AnimationIterations::Infinite => f64::INFINITY,
            AnimationIterations::Count(count) => f64::from(count.get()),
        }
    }

    fn total(&self) -> f64 {
        self.iteration_count() * f64::from(self.duration)
    }

    fn snaps(&self, reduced: bool) -> bool {
        reduced && !self.essential && self.total().is_finite()
    }

    fn normalized_time(&self, elapsed: f64) -> f64 {
        if elapsed >= self.total() {
            self.iteration_count()
        } else if self.duration == 0.0 {
            -1.0
        } else {
            elapsed / f64::from(self.duration)
        }
    }
}

impl AnimationDirection {
    fn alternates(self) -> bool {
        matches!(self, Self::Alternate | Self::AlternateReverse)
    }

    fn reversed(self, iteration: f64) -> bool {
        matches!(self, Self::Reverse | Self::AlternateReverse)
            ^ (self.alternates() && iteration % 2.0 >= 1.0)
    }

    fn progress(self, iteration: f64, fraction: f32) -> f32 {
        if self.reversed(iteration) {
            1.0 - fraction
        } else {
            fraction
        }
    }
}

impl MotionOrigin {
    fn new(tree: &UiTree, source: ChangeSource, seat: SeatId) -> Self {
        Self {
            source,
            seat,
            seat_generation: tree.input_seat_generation(seat),
        }
    }

    fn is_current(self, tree: &UiTree) -> bool {
        tree.input_seat_generation(self.seat) == self.seat_generation
    }
}

impl Timeline {
    fn new(
        animation: Arc<Animation>,
        origin: MotionOrigin,
        resume_from: Option<ResumeSamples>,
        occupant: Option<OccupantId>,
    ) -> Self {
        let elapsed = -f64::from(animation.delay);
        Self {
            markers: MarkerCursor::new(elapsed, &animation),
            animation,
            elapsed,
            origin,
            occupant,
            resume_from,
            sampled: None,
            started: false,
            settled: false,
            rate: 1.0,
            paused: false,
            hold_delay: false,
            awaiting_placement: false,
            delay_deadline: None,
        }
    }

    fn snaps(&self, reduced: bool) -> bool {
        self.animation.snaps(reduced)
    }

    fn repeats_forever(&self) -> bool {
        self.animation.iterations == AnimationIterations::Infinite
    }

    fn held(&self, reduced: bool) -> bool {
        self.repeats_forever() && reduced && !self.animation.essential
    }

    fn paint_eligible(&self, tree: &UiTree, id: NodeId, painted: &mut Option<bool>) -> bool {
        !self.repeats_forever() || *painted.get_or_insert_with(|| tree.is_painted(id))
    }

    fn needs_tick(&self, reduced: bool) -> bool {
        !self.settled
            && (self.snaps(reduced)
                || self.markers.pending()
                || !self.held(reduced) && !self.paused && self.rate != 0.0)
    }

    fn delay_ns(&self) -> Option<u64> {
        (self.elapsed < 0.0 && self.rate > 0.0)
            .then(|| (-self.elapsed / f64::from(self.rate) * 1e9).ceil() as u64)
    }

    fn anchor_delay(&mut self, now: Option<u64>) {
        self.delay_deadline = now
            .filter(|_| !self.paused && !self.awaiting_placement && !self.settled)
            .zip(self.delay_ns())
            .map(|(now, delay)| now.saturating_add(delay));
    }

    fn wake(&self, tree: &UiTree, clock: ClockDomain, now: u64) -> WakeDemand {
        if !self.needs_tick(tree.motion.reduced) {
            return WakeDemand::Parked;
        }
        // Simulation can pause and run at any speed. It has no wall-clock deadline.
        if clock == ClockDomain::Real
            && !self.snaps(tree.motion.reduced)
            && !self.markers.pending()
            && let Some(delay) = self.delay_ns()
        {
            let deadline_ns = self
                .delay_deadline
                .unwrap_or_else(|| now.saturating_add(delay));
            if now < deadline_ns {
                return WakeDemand::OneShotDeadline { deadline_ns };
            }
        }
        WakeDemand::ContinuousFrame
    }

    fn has_interruption_sample(&self, reduced: bool) -> bool {
        !self.settled
            && self.sampled.is_some()
            && (0.0..self.animation.total()).contains(&self.elapsed)
            && !self.held(reduced)
            && !self.animation.tracks.is_empty()
    }

    fn event(&self, tree: &mut UiTree, id: NodeId, event: EventKind) {
        let MotionOrigin { source, seat, .. } = self.origin;
        let _ = tree.trigger_for_seat(id, &event, source, seat);
        let cue = match event {
            EventKind::AnimationStart if !self.snaps(tree.motion.reduced) => {
                crate::CueTrigger::AnimationStart
            }
            EventKind::AnimationCancel => crate::CueTrigger::AnimationCancel,
            _ => return,
        };
        let _ = tree.emit_cue(id, cue, source, seat, tree.center(id));
    }

    fn cancel(&self, tree: &mut UiTree, id: NodeId, surface: Option<NodeId>) {
        if self.awaiting_placement
            || !self.origin.is_current(tree)
            || self.occupant.is_some_and(|owner| !owner.is_live_in(tree))
        {
            return;
        }
        if let Some(surface) = surface {
            tree.with_input_origin(surface, self.origin.seat, |tree| {
                self.event(tree, id, EventKind::AnimationCancel);
            });
        } else {
            self.event(tree, id, EventKind::AnimationCancel);
        }
    }

    fn tick(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        dt: f32,
        exit: bool,
        budget: &mut MarkerBudget,
    ) -> bool {
        if self.occupant.is_some_and(|owner| !owner.is_live_in(tree)) {
            self.sampled = None;
            self.settled = true;
            return true;
        }
        if !self.needs_tick(tree.motion.reduced) {
            return self.update_sample(tree.motion.reduced, exit, false);
        }
        let reverse = self.rate < 0.0;
        let reopening = exit && reverse;
        let total = self.animation.total();
        let held = self.held(tree.motion.reduced);
        let snap = self.snaps(tree.motion.reduced) || self.markers.snapping();
        let advance = !held && !self.paused && self.rate != 0.0;
        let before = self.elapsed;
        let playhead_delta = f64::from(dt) * f64::from(self.rate);
        let had_pending_markers = self.markers.pending();
        let origin_current = self.origin.is_current(tree);
        if snap {
            self.elapsed = if reopening { 0.0 } else { total };
        } else if advance {
            let elapsed = self.elapsed + playhead_delta;
            self.elapsed = if reverse {
                elapsed.max(self.elapsed.min(0.0))
            } else {
                elapsed.min(total)
            };
        }
        if held || self.elapsed >= 0.0 {
            self.delay_deadline = None;
        } else if self.delay_deadline.is_none() {
            self.anchor_delay(Some(tree.frame_monotonic_ns()));
        }
        if !self.started && !held && (advance || snap) && self.elapsed >= 0.0 {
            self.started = true;
            if origin_current {
                self.event(tree, id, EventKind::AnimationStart);
            }
        }
        if !origin_current && had_pending_markers {
            // A retired seat can no longer consume blocked markers.
            self.markers
                .reposition(self.elapsed, &self.animation, reverse);
        }
        if origin_current && self.started && !reopening {
            let origin = (self.origin.source, self.origin.seat);
            if !snap {
                self.animation.queue_markers(
                    tree,
                    id,
                    origin,
                    MarkerWindow::new(
                        self.elapsed,
                        before,
                        if advance { playhead_delta } else { 0.0 },
                    ),
                    &mut self.markers,
                    budget,
                );
            } else {
                self.animation
                    .queue_snap_emits(tree, id, origin, &mut self.markers, budget);
            }
        }
        let reached_edge = snap
            || (advance || had_pending_markers)
                && if reverse {
                    self.elapsed <= 0.0 && (dt > 0.0 || had_pending_markers)
                } else {
                    self.elapsed >= total
                };
        self.settled = reached_edge && !self.markers.pending();
        let changed = self.update_sample(tree.motion.reduced, exit, reached_edge);
        if self.settled && !exit && origin_current {
            self.event(tree, id, EventKind::AnimationEnd);
        }
        changed || self.settled
    }

    fn update_sample(&mut self, reduced: bool, exit: bool, ending: bool) -> bool {
        if self.settled && !ending {
            return false;
        }
        let animation = &self.animation;
        let duration = f64::from(animation.duration);
        let held = self.held(reduced);
        let direction = animation.direction;
        let at = if ending && (exit && self.rate < 0.0 || !exit && !self.fills_forwards()) {
            None
        } else if held {
            Some(direction.progress(0.0, 0.0))
        } else if self.elapsed < 0.0 {
            (self.hold_delay
                || exit && self.resume_from.is_some()
                || matches!(
                    animation.fill,
                    AnimationFill::Backwards | AnimationFill::Both
                ))
            .then(|| direction.progress(0.0, 0.0))
        } else if self.elapsed >= animation.total() {
            Some(direction.progress(animation.iteration_count() - 1.0, 1.0))
        } else {
            let time = animation.normalized_time(self.elapsed);
            let iteration = time.floor();
            Some(direction.progress(iteration, (time - iteration) as f32))
        };
        update(
            &mut self.sampled,
            at.map(|at| (at, !held && self.elapsed < duration)),
        )
    }

    fn fills_forwards(&self) -> bool {
        matches!(
            self.animation.fill,
            AnimationFill::Forwards | AnimationFill::Both
        )
    }

    fn samples(&self, mut visit: impl FnMut(MotionProperty, Sample)) {
        let Some((at, blend)) = self.sampled else {
            return;
        };
        for track in &self.animation.tracks {
            if let Some(value) = self.sample_track(track, at, blend, self.elapsed < 0.0) {
                track.property.channels(value, &mut visit);
            }
        }
    }

    fn sample_track(
        &self,
        track: &KeyframeTrack,
        at: f32,
        blend: bool,
        delayed: bool,
    ) -> Option<Sample> {
        let initial = self.resume_sample(track.property, blend);
        let timing = TransitionSpec {
            duration: self.animation.duration,
            curve: self.animation.curve,
        };
        match initial {
            Some(initial) if delayed => Some(initial),
            Some(initial) if self.animation.direction.reversed(0.0) => {
                track.sample_from_end(at, timing, initial)
            }
            _ => track.sample(at, timing, initial),
        }
    }

    fn resume_sample(&self, property: MotionProperty, blend: bool) -> Option<Sample> {
        self.resume_from
            .as_deref()
            .filter(|_| blend)?
            .iter()
            .find_map(|&(channel, sample)| (channel == property).then_some(sample))
    }

    fn translation_endpoints(&self, track: &KeyframeTrack) -> Option<[f32; 2]> {
        if !self.started || self.settled {
            return None;
        }
        let iteration = self
            .animation
            .normalized_time(self.elapsed)
            .floor()
            .min(self.animation.iteration_count() - 1.0);
        let direction = self.animation.direction;
        let start = self.sample_track(
            track,
            direction.progress(iteration, 0.0),
            iteration == 0.0,
            false,
        )?;
        let rest = self.sample_track(track, direction.progress(iteration, 1.0), false, false)?;
        Some(if self.rate < 0.0 {
            [rest[0], start[0]]
        } else {
            [start[0], rest[0]]
        })
    }

    fn can_retire_exit(&self) -> bool {
        self.rate > 0.0
            && !self.paused
            && self.started
            && !self.animation.has_remaining_exit_markers(&self.markers)
    }

    fn opacity_stays_below(&self, track: &KeyframeTrack, ancestor_opacity: f32) -> bool {
        let Some((at, blending)) = self.sampled else {
            return false;
        };
        let elapsed = self.animation.normalized_time(self.elapsed);
        let iteration = elapsed.floor();
        if iteration + 1.0 < self.animation.iteration_count() {
            return false;
        }
        let backwards = self.animation.direction.reversed(iteration);
        if backwards && blending && self.resume_from.is_some() {
            // An interrupted reverse exit can have a synthetic segment near its start.
            return false;
        }
        let within = |sample: Sample| {
            track.property.clamp(sample)[0] * ancestor_opacity < UiTree::EXIT_ALPHA_FLOOR
        };
        let fallback = self.animation.curve;
        if backwards {
            return track
                .frames
                .iter()
                .enumerate()
                .all(|(index, (offset, sample))| {
                    *offset >= at
                        || track.property.value(sample).is_some_and(within)
                            && track.stop_curve(index, fallback).monotone()
                });
        }
        let initial = self.resume_sample(track.property, blending);
        let mut at = at;
        loop {
            let Some(segment) = track.segment(at, fallback, initial) else {
                return false;
            };
            if !within(segment.to) || segment.end > at && !segment.curve.monotone() {
                return false;
            }
            if segment.end <= at || segment.end == 1.0 {
                return true;
            }
            at = segment.end;
        }
    }
}

impl AnimationSlot {
    fn has_playback(&self) -> bool {
        self.timeline
            .as_ref()
            .is_some_and(|timeline| !timeline.settled)
            || self.awaiting_placement()
    }

    fn playing(&self) -> Option<&Timeline> {
        self.timeline
            .as_ref()
            .filter(|timeline| !timeline.awaiting_placement)
    }

    fn playing_mut(&mut self) -> Option<&mut Timeline> {
        self.timeline
            .as_mut()
            .filter(|timeline| !timeline.awaiting_placement)
    }

    fn awaiting_placement(&self) -> bool {
        self.timeline
            .as_ref()
            .is_some_and(|timeline| timeline.awaiting_placement)
            || matches!(&self.registration, AnimationRegistration::Entrance(entrance)
                if entrance.pending_origin.is_some())
    }
}

impl AnimationPlayer {
    fn index(&self, name: Option<&str>) -> Option<usize> {
        self.timelines
            .iter()
            .position(|slot| slot.name.as_deref() == name)
    }

    fn anchor_delays(&mut self, now: Option<u64>) {
        for timeline in self
            .timelines
            .iter_mut()
            .filter_map(AnimationSlot::playing_mut)
            .chain(&mut self.exits)
        {
            timeline.anchor_delay(now);
        }
    }

    fn waking_timelines<'a>(
        &'a self,
        tree: &'a UiTree,
        id: NodeId,
    ) -> impl Iterator<Item = (&'a Timeline, bool)> {
        let mut painted = None;
        self.timelines
            .iter()
            .filter_map(AnimationSlot::playing)
            .map(|timeline| (timeline, false))
            .chain(self.exits.iter().map(|timeline| (timeline, true)))
            .filter(move |(timeline, _)| {
                timeline.needs_tick(tree.motion.reduced)
                    && timeline.paint_eligible(tree, id, &mut painted)
            })
    }

    fn has_timeline(&self) -> bool {
        self.timelines.iter().any(|slot| slot.playing().is_some())
            || self.exits.iter().any(|exit| !exit.settled)
    }

    fn owns(&self, property: MotionProperty) -> bool {
        self.animation
            .tracks
            .iter()
            .any(|track| track.property == property)
    }

    fn translation_endpoints(&self, property: MotionProperty) -> Option<[f32; 2]> {
        if self
            .manual
            .iter()
            .any(|entry| entry.property == property && entry.sample.is_some())
        {
            return None;
        }
        // Follow the same write priority as compose(), from the last writer back.
        let exits = self.exits.iter().rev();
        let (timeline, track) = exits
            .clone()
            .filter(|exit| exit.rate >= 0.0)
            .chain(
                self.timelines
                    .iter()
                    .rev()
                    .filter_map(AnimationSlot::playing),
            )
            .chain(exits.filter(|exit| exit.rate < 0.0))
            .filter(|timeline| timeline.sampled.is_some())
            .find_map(|timeline| {
                let track = timeline
                    .animation
                    .tracks
                    .iter()
                    .rev()
                    .find(|track| track.property == property)?;
                Some((timeline, track))
            })?;
        timeline.translation_endpoints(track)
    }

    fn record_base(&mut self, property: MotionProperty, value: Sample) -> bool {
        let Some(track) = self
            .animation
            .tracks
            .iter_mut()
            .find(|track| track.property == property)
        else {
            return false;
        };
        track.base = value;
        if let Some(shadow) = property.shadow() {
            self.base_shadow_absent[usize::from(shadow.inset)] = false;
        }
        true
    }

    fn tick(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        dt: f32,
        budget: &mut MarkerBudget,
    ) -> (bool, bool) {
        let mut changed = false;
        let mut busy = false;
        let mut painted = None;
        let count = self.timelines.len();
        let first = self.marker_next;
        for offset in 0..count {
            let index = (first + offset) % count;
            if let Some(timeline) = self.timelines[index].playing_mut() {
                if !timeline.paint_eligible(tree, id, &mut painted) {
                    timeline.anchor_delay(None);
                    continue;
                }
                let saturated = budget.saturated();
                changed |= timeline.tick(tree, id, dt, false, budget);
                busy |= timeline.needs_tick(tree.motion.reduced);
                if !saturated && budget.saturated() {
                    self.marker_next = (index + 1) % count;
                }
            }
        }
        let (exits_changed, exits_busy) = self.tick_exits(tree, id, dt, budget);
        (changed || exits_changed, busy || exits_busy)
    }

    fn exit_running(&self) -> bool {
        self.exits
            .iter()
            .any(|exit| !exit.settled && exit.rate >= 0.0)
    }

    fn tick_exits(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        dt: f32,
        budget: &mut MarkerBudget,
    ) -> (bool, bool) {
        let origin = self
            .exits
            .iter()
            .find(|exit| !exit.settled && exit.rate >= 0.0)
            .map(|exit| exit.origin);
        let mut changed = false;
        let mut busy = false;
        for exit in &mut self.exits {
            changed |= exit.tick(tree, id, dt, true, budget);
            busy |= exit.needs_tick(tree.motion.reduced);
        }
        self.exits.retain(|exit| !exit.settled || exit.rate >= 0.0);
        if !self.exit_running()
            && let Some(origin) = origin
        {
            tree.complete_exit_animation(id, origin);
        }
        (changed, busy)
    }

    fn exit_can_retire(&self) -> bool {
        !self.timelines.iter().any(AnimationSlot::has_playback)
            && self.manual.is_empty()
            && self
                .exits
                .iter()
                .filter(|exit| !exit.settled)
                .all(Timeline::can_retire_exit)
    }

    fn invisible_exit_origin(&self, ancestor_opacity: f32) -> Option<MotionOrigin> {
        let active = || self.exits.iter().filter(|exit| !exit.settled);
        let origin = active().next()?.origin;
        let (exit, track) = self.exits.iter().rev().find_map(|exit| {
            let track = exit
                .animation
                .tracks
                .iter()
                .rev()
                .find(|t| t.property == MotionProperty::Opacity)?;
            Some((exit, track))
        })?;
        // The fading writer must still own this tail. Other named exit tracks keep
        // their authored lifetime when the fade has already completed.
        if exit.settled || !exit.opacity_stays_below(track, ancestor_opacity) {
            return None;
        }
        Some(origin)
    }

    fn compose(&mut self, tree: &mut UiTree, id: NodeId, transitions: &[TransitionTrack]) -> bool {
        let mut fills = SmallVec::<[(MotionProperty, Sample); 4]>::new();
        let mut has_playback = false;
        for slot in &mut self.timelines {
            if slot
                .timeline
                .as_ref()
                .is_some_and(|timeline| timeline.settled)
                && let Some(timeline) = slot.timeline.take()
            {
                timeline.samples(|property, sample| fills.push((property, sample)));
            }
            has_playback |= slot.has_playback();
        }
        // A restart keeps its priority while another slot on the node can still play.
        self.timelines.retain(|slot| {
            slot.has_playback()
                || matches!(slot.registration, AnimationRegistration::Entrance(_))
                || has_playback && matches!(slot.registration, AnimationRegistration::Restart)
        });
        let channels = &mut self.animation.tracks;
        for channel in channels.iter_mut() {
            channel.next = None;
        }
        let absent = &mut self.base_shadow_absent;
        let mut compose = |property: MotionProperty, value| {
            if let Some(channel) = channels.iter_mut().find(|track| track.property == property) {
                channel.next = Some(value);
                return;
            }
            if let Some(shadow) = property.shadow()
                && !channels.iter().any(|track| {
                    track
                        .property
                        .shadow()
                        .is_some_and(|other| other.inset == shadow.inset)
                })
            {
                absent[usize::from(shadow.inset)] =
                    !has_primary_shadow(tree.styles.decorations.get(id), shadow.inset);
            }
            let base = if matches!(property, MotionProperty::MaterialParam(_)) {
                [0.0; 4]
            } else if let Some(base) = tree.read_motion(id, property) {
                base
            } else {
                return;
            };
            channels.push(AnimatedChannel {
                property,
                base,
                next: Some(value),
            });
        };
        for exit in self.exits.iter().filter(|exit| exit.rate < 0.0) {
            exit.samples(&mut compose);
        }
        for slot in &self.timelines {
            if let Some(timeline) = slot.playing() {
                timeline.samples(&mut compose);
            } else if let AnimationRegistration::Entrance(entrance) = &slot.registration
                && entrance.pending_origin.is_some()
                && !entrance.resume
                && matches!(
                    entrance.animation.fill,
                    AnimationFill::Backwards | AnimationFill::Both
                )
            {
                let animation = &entrance.animation;
                let at = animation.direction.progress(0.0, 0.0);
                let timing = TransitionSpec {
                    duration: animation.duration,
                    curve: animation.curve,
                };
                for track in &animation.tracks {
                    if let Some(value) = track.sample(at, timing, None) {
                        track.property.channels(value, &mut compose);
                    }
                }
            }
        }
        for exit in self.exits.iter().filter(|exit| exit.rate >= 0.0) {
            exit.samples(&mut compose);
        }
        for entry in &self.manual {
            if let Some(value) = entry.sample {
                compose(entry.property, value);
            }
        }

        let mut changed = false;
        for &(property, value) in &fills {
            if !matches!(property, MotionProperty::MaterialParam(_))
                && !self.record_base(property, value)
            {
                changed |= tree.apply_motion(id, property, value, false);
            }
        }
        let mut remove_shadow = [false; 2];
        self.animation.tracks.retain(|channel| {
            let property = channel.property;
            if channel.next.is_some() {
                return true;
            }
            if !matches!(property, MotionProperty::MaterialParam(_)) {
                changed |= tree.apply_motion(id, property, channel.base, false);
                if let Some(shadow) = property.shadow() {
                    remove_shadow[usize::from(shadow.inset)] = true;
                }
            }
            false
        });
        changed |= self.compose_material(tree, id, &fills);
        for channel in &self.animation.tracks {
            if !matches!(channel.property, MotionProperty::MaterialParam(_))
                && let Some(value) = channel.next
            {
                changed |= tree.apply_motion(id, channel.property, value, false);
            }
        }
        for inset in [false, true] {
            if remove_shadow[usize::from(inset)]
                && self.base_shadow_absent[usize::from(inset)]
                && !self.owns_shadow(inset)
                && !transitions.iter().any(|track| {
                    track.running.is_some()
                        && track
                            .property
                            .shadow()
                            .is_some_and(|shadow| shadow.inset == inset)
                })
            {
                changed |= tree.remove_shadow_entry(id, inset);
            }
        }
        changed
    }

    fn owns_shadow(&self, inset: bool) -> bool {
        self.animation.tracks.iter().any(|track| {
            track
                .property
                .shadow()
                .is_some_and(|shadow| shadow.inset == inset)
        })
    }

    fn apply_underlying(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        property: MotionProperty,
        value: Sample,
    ) -> bool {
        let mut changed = false;
        property.channels(value, |channel, sample| {
            if !self.record_base(channel, sample) {
                changed |= tree.apply_motion(id, channel, sample, false);
            }
        });
        changed
    }

    fn empty(&self) -> bool {
        self.timelines.is_empty() && self.exits.is_empty() && self.manual.is_empty()
    }
}

impl MotionState {
    fn prune_idle(&mut self, id: NodeId) {
        let Some(node) = self.nodes.get_mut(&id) else {
            return;
        };
        if node.player.as_ref().is_some_and(|player| player.empty()) {
            node.player = None;
        }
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
        let exiting = node.exit_phase.is_some();
        let transition = node
            .transitions
            .iter_mut()
            .find(|track| track.property == prop);
        let snap = self.reduced || node.transitions_suspended;
        let active = transition.is_some_and(|track| {
            let running = track.retarget(from, to, snap);
            track.retained_for_reopen |= running && exiting;
            running
        });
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
        new.background = finite_color(new.background);
        new.text_color = finite_color(new.text_color);
        new.border_color = finite_color(new.border_color);
        new.tint = finite_color(new.tint);
        if let Some(decoration) = &mut new.decoration {
            for shadow in &mut decoration.shadows {
                shadow.color = finite_color(shadow.color);
            }
        }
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
            for channel in &mut player.animation.tracks {
                let property = channel.property;
                if let (Some(previous), Some(next)) = (old(property), get(property, new)) {
                    let target = next.read();
                    let force_shadow = shadows_changed && property.shadow().is_some();
                    if replace || force_shadow || target != previous {
                        channel.base = target;
                    }
                    if let (Some(shadow), Some((_, absent))) = (property.shadow(), shadow_info)
                        && (replace || shadows_changed)
                    {
                        player.base_shadow_absent[usize::from(shadow.inset)] =
                            absent[usize::from(shadow.inset)];
                    }
                    next.write(previous);
                }
            }
        }
        let snap = self.reduced || node.transitions_suspended;
        for transition in &mut node.transitions {
            let prop = transition.property;
            if node.player.as_ref().is_some_and(|player| player.owns(prop)) {
                continue;
            }
            if let (Some(previous), Some(next)) = (old(prop), get(prop, new)) {
                // Partial edits carry the current sample for untouched channels.
                let target = next.read();
                let force_shadow = shadows_changed && prop.shadow().is_some();
                if (replace || force_shadow || target != previous)
                    && transition.retarget(previous, target, snap)
                {
                    transition.retained_for_reopen |= node.exit_phase.is_some();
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
            self.nodes.remove(&id); self.active.remove(&id); self.starting.remove(&id); self.flips.remove(id);
            self.glide_starts.remove(&id);
        };
    }
}

impl NodeMotion {
    fn has_lease(&self, property: MotionProperty) -> bool {
        self.player.as_ref().is_some_and(|player| {
            player
                .manual
                .iter()
                .any(|entry| entry.lease.is_some() && entry.property.overlaps(property))
        })
    }

    fn has_writer(&self, property: MotionProperty) -> bool {
        let writes = |animation: &Animation| {
            animation
                .tracks
                .iter()
                .any(|track| track.property.overlaps(property))
        };
        self.transitions.iter().any(|track| track.property.overlaps(property))
            || self.exit.as_deref().is_some_and(|slots| slots.iter().any(|slot| writes(&slot.animation)))
            || self.player.as_ref().is_some_and(|player| {
                player.manual.iter().any(|entry| entry.property.overlaps(property))
                    || player.exits.iter().any(|exit| writes(&exit.animation))
                    || player.timelines.iter().any(|slot| {
                        slot.timeline.as_ref().is_some_and(|timeline| writes(&timeline.animation))
                            || matches!(&slot.registration, AnimationRegistration::Entrance(entrance)
                                if writes(&entrance.animation))
                    })
            })
    }

    fn running(&self) -> bool {
        self.exit_phase.is_some()
            || self.transitions_need_tick()
            || self
                .player
                .as_ref()
                .is_some_and(|player| player.has_timeline())
    }

    fn exit_needs_frame(&self) -> bool {
        self.exit_phase == Some(ExitPhase::AwaitingStyles)
            || self.exit_phase.is_some()
                && !self.transitions_running()
                && self
                    .player
                    .as_ref()
                    .is_none_or(|player| !player.exit_running())
    }

    fn transitions_need_frame(&self) -> bool {
        self.transitions_running() || self.exit_phase.is_none() && self.transitions_need_tick()
    }

    fn transitions_running(&self) -> bool {
        self.transitions.iter().any(|track| track.running.is_some())
    }

    fn transitions_need_tick(&self) -> bool {
        self.transitions
            .iter()
            .any(|track| track.running.is_some() || track.retained_for_reopen)
    }

    fn is_empty(&self) -> bool {
        self.player.is_none()
            && self.transitions.is_empty()
            && self.exit.is_none()
            && self.exit_phase.is_none()
            && !self.exit_transition
            && !self.transitions_suspended
            && !self.frozen
            && self.clock == ClockDomain::Real
    }

    fn update_player(&mut self, tree: &mut UiTree, id: NodeId) -> bool {
        let changed = self
            .player
            .as_mut()
            .is_some_and(|player| player.compose(tree, id, &self.transitions));
        if self.player.as_ref().is_some_and(|player| player.empty()) {
            self.player = None;
        }
        changed
    }

    fn settle_exit(&mut self, occupant: Option<OccupantId>) {
        self.exit_phase = None;
        for track in &mut self.transitions {
            track.retained_for_reopen = false;
            if let Some(occupant) = occupant {
                track.occupant = occupant;
            }
        }
    }
}

impl UiTree {
    /// Inspects scheduler state without consuming requests or advancing time.
    /// This opt-in diagnostic can traverse retained nodes. Tree-wide signals
    /// with no public per-surface attribution are returned with no node ID.
    pub fn active_wake_sources(&self, root: NodeId) -> Vec<crate::diagnostics::WakeSource> {
        use crate::diagnostics::WakeSourceKind::*;

        let mut sources = Vec::new();
        if self.kind(root).is_none() {
            return sources;
        }
        let mut add = |kind, node| sources.push(crate::diagnostics::WakeSource { kind, node });
        let on_surface = |id| self.interaction_root(id) == root || self.is_within(id, root);
        for &id in self.motion.active.iter().filter(|&&id| on_surface(id)) {
            let node = &self.motion.nodes[&id];
            if node.frozen {
                continue;
            }
            for _ in node
                .transitions
                .iter()
                .filter(|track| track.running.is_some() || track.retained_for_reopen)
            {
                add(Transition, Some(id));
            }
            if node.exit_phase.is_some() {
                add(Exit, Some(id));
            }
            if let Some(player) = &node.player {
                for (timeline, _) in player.waking_timelines(self, id) {
                    let kind = if timeline.repeats_forever() {
                        RepeatingAnimation
                    } else {
                        Animation
                    };
                    add(kind, Some(id));
                }
            }
        }
        for &id in self.motion.starting.iter().filter(|&&id| on_surface(id)) {
            add(Entrance, Some(id));
        }
        if self.motion.flips.running() {
            for id in self.node_ids().filter(|&id| on_surface(id)) {
                if self
                    .bounds(id)
                    .is_some_and(|bounds| self.motion.flips.projection(id, bounds).is_some())
                {
                    add(LayoutTransition, Some(id));
                }
            }
        }
        for &id in self.dirty_nodes().iter().filter(|&&id| on_surface(id)) {
            if self.dirty_flags(id).contains(crate::DirtyFlags::LAYOUT) {
                add(PendingLayout, Some(id));
            }
        }
        if self.caret_redraw_after(root).is_some() {
            add(CaretBlink, self.focused());
        }
        if self.text_selection_scroll_active(root) {
            add(TextSelectionScroll, self.focused());
        }
        if self.keymap_needs_frame()
            && self
                .pending_key_chord()
                .is_some_and(|chord| chord.surface == root)
        {
            add(ShortcutTimer, Some(root));
        }
        for (active, kind) in [
            (self.has_tooltip_work(), TooltipTimer),
            (self.has_safe_corridor_work(), SafeCorridorTimer),
            (self.has_edge_scroll_work(), EdgeScroll),
            (self.scroll_motion.running(), ScrollMotion),
            (self.has_gamepad_work(), Gamepad),
            (self.has_text_effect_work(), TextEffect),
            (self.has_anim_frame_request(), ExternalFrameRequest),
        ] {
            if active {
                add(kind, None);
            }
        }
        sources.sort_unstable();
        sources
    }
}

impl UiTree {
    accessors! {
        /// Returns the runtime's current reduced-motion preference.
        pub fn reduced_motion(&self) -> bool = self.motion.reduced;
        /// Monotonic real time accumulated from the caller's accepted animation ticks.
        pub fn motion_time(&self) -> Duration = self.motion_time_in(ClockDomain::Real);
        /// Elapsed seconds sampled by text effects. Time advances while visible effects are active.
        pub fn text_effect_time(&self) -> f32 = self.motion.text_effect_time.as_secs_f32();
        /// Changes when the runtime's reduced-motion preference changes.
        pub fn motion_preference_revision(&self) -> u64 = self.motion.preference_revision;
        /// Reports retained work that needs continuous frame ticks or caller-driven input timeouts.
        /// Use [`Self::surface_wake_demand`] to include delayed real-time timelines.
        pub fn has_active_animations(&self) -> bool = self.has_motion_work(|timeline, clock| {
            timeline.wake(self, clock, self.frame_monotonic_ns()) == WakeDemand::ContinuousFrame
        });
        /// Applies the host's reduced-motion preference and resamples motion at the current clock time.
        pub fn set_reduced_motion(&mut self, reduced: bool) -> () = {
            if update(&mut self.motion.reduced, reduced) {
                self.motion.preference_revision = crate::tree::next_identity();
                let mut after = None;
                while let Some((seat, id)) = self.next_focused_seat(after) {
                    after = Some(seat);
                    self.reset_caret_blink(id);
                }
                self.invalidate_visible_text_effects(false);
                let _ = self.tick_scroll_motion(0.0);
                let _ = self.tick_retained_motion([0.0; 2]);
                let _ = self.tick_text_effects(0.0);
            }
        };
        pub(crate) fn animate_property(&mut self, id: NodeId, prop: MotionProperty, value: &UiValue) -> bool =
            prop.value(value).is_some_and(|value| self.apply_motion(id, prop, value, true));
    }

    fn has_motion_work(&self, timeline_is_active: impl Fn(&Timeline, ClockDomain) -> bool) -> bool {
        self.scroll_motion.running()
            || self.has_edge_scroll_work()
            || self.has_gamepad_work()
            || self.keymap_needs_frame()
            || self.has_text_effect_work()
            || self
                .focus_surface(SeatId::PRIMARY)
                .is_some_and(|root| self.text_selection_scroll_active(root))
            || self.motion.flips.running()
            || !self.motion.starting.is_empty()
            || self.motion.active.iter().any(|&id| {
                let node = &self.motion.nodes[&id];
                !node.frozen
                    && (node.exit_needs_frame()
                        || node.transitions_need_frame()
                        || node.player.as_ref().is_some_and(|player| {
                            player
                                .waking_timelines(self, id)
                                .any(|(timeline, _)| timeline_is_active(timeline, node.clock))
                        }))
            })
    }

    /// Returns the accumulated caller-supplied time for a motion domain.
    pub fn motion_time_in(&self, clock: ClockDomain) -> Duration {
        self.motion.elapsed[clock.index()]
    }

    /// Maps a crossing on the selected clock to real seconds from the latest tick's start.
    pub fn motion_subframe_offset_s(&self, clock: ClockDomain, crossing: Duration) -> f32 {
        let before = self.motion.frame_start[clock.index()];
        let elapsed = self.motion_time_in(clock).saturating_sub(before);
        if elapsed.is_zero() {
            return 0.0;
        }
        let fraction = crossing.saturating_sub(before).div_duration_f64(elapsed);
        fraction.min(1.0) as f32 * self.motion.real_dt
    }

    /// Returns the domain of the node's paint transitions, timelines and layout transitions.
    pub fn motion_clock_domain(&self, id: NodeId) -> ClockDomain {
        self.motion
            .nodes
            .get(&id)
            .map_or(ClockDomain::Real, |node| node.clock)
    }

    pub(crate) fn has_translation_motion(&self) -> bool {
        self.motion
            .active
            .iter()
            .any(|&id| self.translation_motion_endpoints(id).is_some())
    }

    pub(crate) fn interrupts_translation(&self, id: NodeId, target: [Option<f32>; 2]) -> bool {
        let Some(node) = self.motion.nodes.get(&id) else {
            return false;
        };
        [MotionProperty::TranslateX, MotionProperty::TranslateY]
            .into_iter()
            .zip(target)
            .any(|(property, target)| {
                target.is_some_and(|target| {
                    node.player
                        .as_ref()
                        .is_none_or(|player| !player.owns(property))
                        && node.transitions.iter().any(|transition| {
                            transition.property == property
                                && transition
                                    .running
                                    .is_some_and(|track| track.target()[0] != target)
                        })
                })
            })
    }

    pub(crate) fn translation_motion_endpoints(&self, id: NodeId) -> Option<[[f32; 2]; 2]> {
        let node = self.motion.nodes.get(&id)?;
        let mut endpoints = [[0.0; 2]; 2];
        let mut moving = false;
        let current = self.transform(id).unwrap_or_default().translate;
        for (axis, property) in [MotionProperty::TranslateX, MotionProperty::TranslateY]
            .into_iter()
            .enumerate()
        {
            let poses =
                if let Some(player) = node.player.as_ref().filter(|player| player.owns(property)) {
                    player.translation_endpoints(property)
                } else {
                    node.transitions
                        .iter()
                        .find(|track| track.property == property)
                        .and_then(|track| track.running)
                        .map(|track| [track.start().position[0], track.target()[0]])
                };
            if let Some([start, rest]) = poses {
                endpoints[0][axis] = start - current[axis];
                endpoints[1][axis] = rest - current[axis];
                moving = true;
            }
        }
        moving.then_some(endpoints)
    }

    /// Selects the delta applied to this node on future ticks. Children own their own domain.
    pub fn set_motion_clock_domain(&mut self, id: NodeId, clock: ClockDomain) {
        if self.kind(id).is_none() || clock == self.motion_clock_domain(id) {
            return;
        }
        let now = self.frame_monotonic_ns();
        let node = self.motion.nodes.entry(id).or_default();
        node.clock = clock;
        if clock == ClockDomain::Real
            && let Some(player) = &mut node.player
        {
            player.anchor_delays((!node.frozen).then_some(now));
        }
        self.motion.prune_idle(id);
    }

    pub(crate) fn update_animation_base(
        &mut self,
        id: NodeId,
        prop: MotionProperty,
        value: &UiValue,
    ) -> bool {
        let Some(value) = prop.value(value).map(|value| prop.clamp(value)) else {
            return false;
        };
        let Some(player) = self
            .motion
            .nodes
            .get_mut(&id)
            .and_then(|node| node.player.as_mut())
        else {
            return false;
        };
        let mut unowned = SmallVec::<[_; 2]>::new();
        let mut owned = false;
        prop.channels(value, |channel, sample| {
            if player.record_base(channel, sample) {
                owned = true;
            } else {
                unowned.push((channel, sample));
            }
        });
        if owned {
            for (channel, sample) in unowned {
                if let Some(from) = self.read_motion(id, channel)
                    && !self.motion.retarget(id, channel, from, sample)
                {
                    self.apply_motion(id, channel, sample, false);
                }
            }
        }
        owned
    }

    /// Marks a participating node's initial style until the next animation tick.
    pub fn mark_starting(&mut self, id: NodeId) {
        if self.kind(id).is_some() && !self.pseudo_state(id).contains(PseudoState::EXITING) {
            self.motion.starting.insert(id);
            self.set_pseudo_state(id, PseudoState::STARTING, true);
        }
    }
    /// Replaces implicit transitions on a live node, ignoring invalid durations and leased channels.
    pub fn set_transitions(&mut self, id: NodeId, specs: &[(MotionProperty, TransitionSpec)]) {
        let Some(occupant) = self.occupant_id(id) else {
            return;
        };
        if specs.is_empty() && !self.motion.nodes.contains_key(&id) {
            return;
        }
        let node = self.motion.nodes.entry(id).or_default();
        let mut old = std::mem::take(&mut node.transitions);
        for &(property, spec) in specs.iter() {
            if !valid_duration(spec.duration) || node.has_lease(property) {
                continue;
            }
            let index = old.iter().position(|t| t.property == property);
            let mut track = index
                .map(|i| old.swap_remove(i))
                .unwrap_or(TransitionTrack {
                    occupant,
                    property,
                    spec,
                    running: None,
                    remove_shadow_on_end: false,
                    retained_for_reopen: false,
                    temporary: false,
                });
            track.spec = spec;
            track.temporary = false;
            node.transitions.push(track);
        }
        let mut targets = SmallVec::<[_; 2]>::new();
        for mut track in old {
            if track.retained_for_reopen && node.exit_phase.is_none() {
                track.temporary = true;
                node.transitions.push(track);
            } else if let Some(running) = track.running {
                targets.push((track.property, running.target(), track.remove_shadow_on_end));
            }
        }
        for (property, target, remove) in targets {
            self.write_transition_target(id, property, target, remove);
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
                track.retained_for_reopen = false;
                let remove = std::mem::take(&mut track.remove_shadow_on_end);
                Some((track.property, track.running.take()?.target(), remove))
            })
            .collect();
        node.transitions.retain(|track| !track.temporary);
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
        } else {
            let mut player = self
                .motion
                .nodes
                .get_mut(&id)
                .and_then(|node| node.player.take());
            if let Some(player) = &mut player {
                player.apply_underlying(self, id, property, target);
            } else {
                self.apply_motion(id, property, target, false);
            }
            if remove_shadow_on_end
                && let Some(shadow) = property.shadow()
                && player
                    .as_ref()
                    .is_none_or(|player| !player.owns_shadow(shadow.inset))
            {
                self.remove_shadow_entry(id, shadow.inset);
            }
            if let Some(node) = self.motion.nodes.get_mut(&id) {
                node.player = player;
            }
        }
    }

    fn remove_shadow_entry(&mut self, id: NodeId, inset: bool) -> bool {
        let removed = self.styles.remove_primary_shadow(id, inset);
        if removed {
            self.mark_dirty(id, DirtyFlags::PAINT);
        }
        removed
    }

    /// Sets the default timeline with the current input origin, or clears it with `None`.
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
        self.set_animation_track_for_seat(id, None, animation, source_kind, seat);
    }

    /// Sets or clears one timeline. `None` names the default track.
    /// Later registered tracks win shared channels while they provide a sample.
    /// Replacing an existing track preserves its priority.
    pub fn set_animation_track_for_seat(
        &mut self,
        id: NodeId,
        track: Option<&str>,
        animation: Option<Animation>,
        source_kind: ChangeSource,
        seat: SeatId,
    ) {
        let origin = MotionOrigin::new(self, source_kind, seat);
        self.replace_animation(id, track, animation, origin, false, false);
    }

    /// Starts a one-shot playback in the existing track slot, even for identical keyframes.
    /// With `deferred`, playback waits for placement with the supplied seat and its generation.
    pub fn restart_animation_track(
        &mut self,
        id: NodeId,
        name: Option<&str>,
        animation: Animation,
        source: ChangeSource,
        seat: SeatId,
        deferred: bool,
    ) {
        let origin = MotionOrigin::new(self, source, seat);
        self.replace_animation(id, name, Some(animation), origin, deferred, true);
    }

    /// Queues an entrance timeline until the overlay's first placement is ready.
    pub fn defer_animation(
        &mut self,
        id: NodeId,
        animation: Animation,
        source_kind: ChangeSource,
        seat: SeatId,
    ) {
        self.defer_animation_track(id, None, animation, source_kind, seat);
    }

    /// Queues one named or default track until the overlay's first placement is ready.
    pub fn defer_animation_track(
        &mut self,
        id: NodeId,
        track: Option<&str>,
        animation: Animation,
        source_kind: ChangeSource,
        seat: SeatId,
    ) {
        let origin = MotionOrigin::new(self, source_kind, seat);
        self.replace_animation(id, track, Some(animation), origin, true, false);
    }

    /// Captures the input that opened a layer with an already queued entrance timeline.
    pub fn set_deferred_animation_origin(
        &mut self,
        id: NodeId,
        source_kind: ChangeSource,
        seat: SeatId,
    ) {
        let origin = MotionOrigin::new(self, source_kind, seat);
        if let Some(player) = self
            .motion
            .nodes
            .get_mut(&id)
            .and_then(|node| node.player.as_mut())
        {
            for slot in &mut player.timelines {
                if let AnimationRegistration::Entrance(entrance) = &mut slot.registration
                    && let Some(pending) = &mut entrance.pending_origin
                {
                    *pending = origin;
                }
            }
        }
    }

    /// Starts the queued entrance and restart timelines at the settled layer position.
    pub fn start_deferred_animation(&mut self, id: NodeId) {
        let Some(occupant) = self.occupant_id(id) else {
            return;
        };
        if self.pseudo_state(id).contains(PseudoState::EXITING)
            || !self
                .motion
                .nodes
                .get(&id)
                .and_then(|node| node.player.as_ref())
                .is_some_and(|player| {
                    player
                        .timelines
                        .iter()
                        .any(AnimationSlot::awaiting_placement)
                })
        {
            return;
        }
        self.with_node_motion(id, |tree, node| {
            let Some(player) = node.player.as_mut() else {
                return;
            };
            let mut budget = tree.frame_marker_budget();
            for slot in &mut player.timelines {
                if let Some(timeline) = &mut slot.timeline
                    && timeline.awaiting_placement
                {
                    timeline.awaiting_placement = false;
                    timeline.tick(tree, id, 0.0, false, &mut budget);
                    continue;
                }
                let AnimationRegistration::Entrance(entrance) = &mut slot.registration else {
                    continue;
                };
                let Some(origin) = entrance.pending_origin.take() else {
                    continue;
                };
                let resume_from = std::mem::take(&mut entrance.resume)
                    .then(|| tree.live_animation_samples(id, &entrance.animation));
                let mut timeline = Timeline::new(
                    Arc::clone(&entrance.animation),
                    origin,
                    resume_from,
                    Some(occupant),
                );
                timeline.hold_delay = true;
                timeline.tick(tree, id, 0.0, false, &mut budget);
                slot.timeline = Some(timeline);
            }
            tree.restore_frame_marker_budget(budget);
            node.update_player(tree, id);
        });
    }

    fn replace_animation(
        &mut self,
        id: NodeId,
        name: Option<&str>,
        animation: Option<Animation>,
        origin: MotionOrigin,
        deferred: bool,
        restarting: bool,
    ) {
        let Some(occupant) = self.occupant_id(id) else {
            return;
        };
        if self.pseudo_state(id).contains(PseudoState::EXITING) {
            return;
        }
        let animation = animation.filter(Animation::valid);
        if restarting && animation.is_none() {
            return;
        }
        if animation.as_ref().is_some_and(|animation| {
            animation
                .tracks
                .iter()
                .any(|track| self.motion_sample_leased(id, track.property))
        }) {
            return;
        }
        let player = self
            .motion
            .nodes
            .get(&id)
            .and_then(|node| node.player.as_ref());
        let index = player.and_then(|player| player.index(name));
        if index.is_none() && animation.is_none() {
            return;
        }
        self.with_node_motion(id, |tree, node| {
            let player = node.player.get_or_insert_with(Box::default);
            let index = index.unwrap_or_else(|| {
                player.timelines.push(AnimationSlot {
                    name: name.map(SmolStr::new),
                    timeline: None,
                    registration: AnimationRegistration::Ordinary,
                });
                player.timelines.len() - 1
            });
            let slot = &mut player.timelines[index];
            let entrance = match &slot.registration {
                AnimationRegistration::Entrance(entrance) => Some(entrance),
                _ => None,
            };
            if !restarting
                && !matches!(slot.registration, AnimationRegistration::Restart)
                && let Some(animation) = &animation
            {
                if slot
                    .timeline
                    .as_ref()
                    .is_some_and(|timeline| timeline.animation.as_ref() == animation)
                    && (!deferred || entrance.is_some())
                {
                    return;
                }
                if deferred
                    && entrance.is_some_and(|entrance| {
                        entrance.pending_origin.is_some()
                            && entrance.animation.as_ref() == animation
                    })
                {
                    return;
                }
            }
            let pending_resume = entrance.is_some_and(|entrance| entrance.resume);
            let remember = deferred || entrance.is_some() || tree.layers.is_layer_root(id);
            let interrupted = slot.playing().filter(|timeline| {
                restarting && timeline.has_interruption_sample(tree.reduced_motion())
            });
            let resume_from = animation.as_ref().and_then(|animation| {
                if let Some(previous) = interrupted
                    && !animation.snaps(tree.reduced_motion())
                {
                    let samples = tree.live_animation_samples(id, &previous.animation);
                    return (!samples.is_empty()).then_some(samples);
                }
                (!restarting && pending_resume && !deferred)
                    .then(|| tree.live_animation_samples(id, animation))
            });
            if let Some(timeline) = slot.timeline.take() {
                timeline.cancel(tree, id, None);
            }
            let animation = animation.map(Arc::new);
            slot.registration = match &animation {
                Some(_) if restarting => AnimationRegistration::Restart,
                Some(animation) if remember => AnimationRegistration::Entrance(EntranceAnimation {
                    animation: Arc::clone(animation),
                    pending_origin: deferred.then_some(origin),
                    resume: pending_resume,
                }),
                _ => AnimationRegistration::Ordinary,
            };
            if let Some(animation) = animation.filter(|_| restarting || !deferred) {
                let hold_delay = restarting && (deferred || resume_from.is_some());
                let mut timeline = Timeline::new(animation, origin, resume_from, Some(occupant));
                timeline.awaiting_placement = deferred;
                timeline.hold_delay = hold_delay;
                if !deferred {
                    let mut budget = tree.frame_marker_budget();
                    timeline.tick(tree, id, 0.0, false, &mut budget);
                    tree.restore_frame_marker_budget(budget);
                }
                slot.timeline = Some(timeline);
            }
            node.update_player(tree, id);
        });
    }

    fn live_animation_samples(&mut self, id: NodeId, animation: &Animation) -> ResumeSamples {
        animation
            .tracks
            .iter()
            .filter_map(|track| Some((track.property, self.read_motion(id, track.property)?)))
            .collect()
    }

    fn read_motion(&mut self, id: NodeId, property: MotionProperty) -> Option<Sample> {
        if let MotionProperty::MaterialParam(param) = property {
            return Some(self.read_material_sample(id, param));
        }
        let mut transform = self.transform(id).unwrap_or_default();
        Some(
            property
                .transform(&mut transform)
                .or_else(|| property.retained(&mut self.styles, id))?
                .read(),
        )
    }

    /// Samples the currently composed channel, including ordinary authored motion.
    pub fn motion_sample(&mut self, id: NodeId, property: MotionProperty) -> Option<[f32; 4]> {
        self.kind(id)?;
        self.read_motion(id, property)
    }

    /// Checks for an exclusive writer on any channel covered by this property.
    pub fn motion_sample_leased(&self, id: NodeId, property: MotionProperty) -> bool {
        self.motion
            .nodes
            .get(&id)
            .is_some_and(|node| node.has_lease(property))
    }

    /// Reserves every channel of a caller-sampled property for the current occupant.
    /// Existing transitions, animations and sampled overrides can prevent acquisition.
    pub fn lease_motion_sample(
        &mut self,
        id: NodeId,
        property: MotionProperty,
    ) -> Option<MotionSampleLease> {
        let owner = self.occupant_id(id)?;
        if self.pseudo_state(id).contains(PseudoState::EXITING)
            || matches!(property, MotionProperty::MaterialParam(_))
                && !matches!(self.kind(id), Some(crate::NodeKind::Custom { .. }))
            || self
                .motion
                .nodes
                .get(&id)
                .is_some_and(|node| node.frozen || node.has_writer(property))
        {
            return None;
        }
        let serial = NonZeroU64::new(crate::tree::next_identity())?;
        let player = self
            .motion
            .nodes
            .entry(id)
            .or_default()
            .player
            .get_or_insert_with(Box::default);
        property.channels([0.0; 4], |property, _| {
            player.manual.push(MotionOverride {
                property,
                sample: None,
                lease: Some(serial),
            });
        });
        Some(MotionSampleLease {
            owner,
            property,
            serial,
        })
    }

    /// Checks that the occupant and its exclusive sample lease are still current.
    pub fn motion_sample_lease_live(&self, lease: MotionSampleLease) -> bool {
        lease.owner.is_live_in(self)
            && self
                .motion
                .nodes
                .get(&lease.owner.node)
                .and_then(|node| node.player.as_ref())
                .is_some_and(|player| {
                    player
                        .manual
                        .iter()
                        .any(|entry| entry.lease == Some(lease.serial))
                })
    }

    /// Updates the exclusive sample. `None` presents the underlying value while retaining ownership.
    #[must_use]
    pub fn write_leased_motion_sample(
        &mut self,
        lease: MotionSampleLease,
        sample: Option<[f32; 4]>,
    ) -> bool {
        if !self.motion_sample_lease_live(lease)
            || sample.is_some_and(|sample| !sample.into_iter().all(f32::is_finite))
        {
            return false;
        }
        self.write_motion_override(lease.owner.node, lease.property, sample, Some(lease.serial));
        true
    }

    /// Releases the channels and restores their underlying presentation.
    pub fn release_motion_sample(&mut self, lease: MotionSampleLease) -> bool {
        if !self.motion_sample_lease_live(lease) {
            return false;
        }
        self.with_node_motion(lease.owner.node, |tree, node| {
            let Some(player) = node.player.as_mut() else {
                return;
            };
            player
                .manual
                .retain(|entry| entry.lease != Some(lease.serial));
            node.update_player(tree, lease.owner.node);
        });
        true
    }

    /// Writes or releases a caller-sampled override of one canonical motion channel.
    /// Exclusive samples take precedence over legacy overrides on their channels.
    pub fn set_motion_sample(
        &mut self,
        id: NodeId,
        property: MotionProperty,
        sample: Option<[f32; 4]>,
    ) {
        if self.kind(id).is_none()
            || sample.is_some_and(|sample| sample.iter().any(|x| !x.is_finite()))
            || self.motion_sample_leased(id, property)
        {
            return;
        }
        self.write_motion_override(id, property, sample, None);
    }

    fn write_motion_override(
        &mut self,
        id: NodeId,
        property: MotionProperty,
        sample: Option<Sample>,
        lease: Option<NonZeroU64>,
    ) {
        self.with_node_motion(id, |tree, node| {
            let mut changed = false;
            if sample.is_some() || lease.is_some() {
                let player = node.player.get_or_insert_with(Box::default);
                property.channels(sample.unwrap_or_default(), |property, value| {
                    let sample = sample.map(|_| value);
                    if let Some(previous) = player
                        .manual
                        .iter_mut()
                        .find(|entry| entry.property == property)
                    {
                        changed |= update(&mut previous.sample, sample);
                    } else {
                        player.manual.push(MotionOverride {
                            property,
                            sample,
                            lease,
                        });
                        changed = true;
                    }
                });
            } else if let Some(player) = &mut node.player {
                let channels = property.writer_channels();
                let before = player.manual.len();
                player
                    .manual
                    .retain(|entry| !channels.contains(&entry.property));
                changed = before != player.manual.len();
            }
            if changed {
                node.update_player(tree, id);
            }
        });
    }

    /// Leaves the current native animation samples in place for a visually retiring node.
    pub fn freeze_motion_samples(&mut self, id: NodeId) {
        self.with_node_motion(id, |_, node| {
            node.frozen = true;
            if let Some(player) = &mut node.player {
                player.anchor_delays(None);
            }
        });
    }

    /// Resumes native animation sampling when a retained exit reopens.
    pub fn resume_motion_samples(&mut self, id: NodeId) {
        self.with_node_motion(id, |tree, node| {
            node.frozen = false;
            if let Some(player) = &mut node.player {
                player.anchor_delays(Some(tree.frame_monotonic_ns()));
            }
            node.update_player(tree, id);
        });
    }

    /// Drops recycled motion samples and completion routes. Presence keeps its own exit state.
    pub(crate) fn retire_motion_occupant(&mut self, occupant: OccupantId) {
        let id = occupant.node;
        if self.motion.starting.remove(&id) {
            self.set_pseudo_state(id, PseudoState::STARTING, false);
        }
        if !self.motion.nodes.contains_key(&id) {
            return;
        }
        let mut targets = SmallVec::<[_; 2]>::new();
        self.with_node_motion(id, |tree, node| {
            if node.exit_phase.is_none() {
                for track in &mut node.transitions {
                    targets.extend(track.retire(occupant));
                }
                node.transitions.retain(|track| !track.temporary);
            }
            if let Some(player) = &mut node.player {
                player.timelines.clear();
                player.manual.clear();
                player.marker_next = 0;
            }
            if node.frozen {
                targets.clear();
            } else {
                node.update_player(tree, id);
            }
        });
        for (property, target, remove) in targets {
            self.write_transition_target(id, property, target, remove);
        }
    }

    /// Captures the input or programmatic origin at a motion commit.
    pub fn motion_origin(&self) -> (ChangeSource, SeatId) {
        self.cue_origin()
    }

    /// Queues a sampled timeline marker in the usual cue or action channel.
    pub fn emit_motion_marker(
        &mut self,
        id: NodeId,
        origin: (ChangeSource, SeatId),
        marker: &MarkerEvent,
    ) -> bool {
        self.emit_motion_marker_at(id, origin, marker, 0.0)
    }

    /// Queues a marker at a real-time offset from the start of the current host frame.
    pub fn emit_motion_marker_at(
        &mut self,
        id: NodeId,
        origin: (ChangeSource, SeatId),
        marker: &MarkerEvent,
        subframe_offset_s: f32,
    ) -> bool {
        if self
            .motion
            .marker_budget
            .as_ref()
            .is_some_and(MarkerBudget::saturated)
        {
            return false;
        }
        let emitted = match marker {
            MarkerEvent::Cue(cue) => self.try_emit_cue_spec(
                id,
                crate::input::CueTrigger::AnimationMarker,
                origin,
                self.center(id),
                cue,
                subframe_offset_s,
            ),
            MarkerEvent::Emit(action) => {
                self.emit_trigger(id, *action, None, origin.0, origin.1);
                true
            }
        };
        if let Some(budget) = &mut self.motion.marker_budget {
            budget.record_external(emitted);
        }
        emitted
    }

    pub(crate) fn resume_motion_cues(&mut self) {
        if let Some(budget) = &mut self.motion.marker_budget {
            budget.resume_cues();
        }
    }

    fn translation_glide_state(&self, id: NodeId) -> TranslationGlideState {
        TranslationGlideState {
            endpoints: self
                .translation_motion_endpoints(id)
                .map(|[start, rest]| [start.map(f32::to_bits), rest.map(f32::to_bits)]),
            glide: self
                .motion
                .glide_starts
                .get(&id)
                .copied()
                .map(crate::spatial::GlideStart::bits),
        }
    }

    fn with_node_motion<T>(
        &mut self,
        id: NodeId,
        run: impl FnOnce(&mut Self, &mut NodeMotion) -> T,
    ) -> T {
        let before = self.translation_glide_state(id);
        let mut node = self.motion.nodes.remove(&id).unwrap_or_default();
        self.motion.active.remove(&id);
        let result = run(self, &mut node);
        if !node.is_empty() {
            if node.running() {
                self.motion.active.insert(id);
            }
            self.motion.nodes.insert(id, node);
        }
        if self.translation_glide_state(id) != before {
            self.mark_dirty(id, DirtyFlags::PAINT);
        }
        result
    }

    fn control_timeline(
        &mut self,
        id: NodeId,
        track: Option<&str>,
        control: impl FnOnce(&mut Timeline),
    ) -> bool {
        let before = self.translation_glide_state(id);
        let now = self.frame_monotonic_ns();
        let painted = self.is_painted(id);
        let Some(node) = self.motion.nodes.get_mut(&id) else {
            return false;
        };
        let Some(player) = &mut node.player else {
            return false;
        };
        let Some(index) = player.index(track) else {
            return false;
        };
        let Some(timeline) = player.timelines[index].playing_mut() else {
            return false;
        };
        control(timeline);
        timeline.anchor_delay(
            (!node.frozen && (!timeline.repeats_forever() || painted)).then_some(now),
        );
        if self.translation_glide_state(id) != before {
            self.mark_dirty(id, DirtyFlags::PAINT);
        }
        true
    }

    /// Holds the current playhead of a running timeline. `None` selects the default track.
    pub fn pause_animation(&mut self, id: NodeId, track: Option<&str>) -> bool {
        self.control_timeline(id, track, |timeline| timeline.paused = true)
    }

    /// Resumes a paused timeline at its current playback rate.
    pub fn resume_animation(&mut self, id: NodeId, track: Option<&str>) -> bool {
        self.control_timeline(id, track, |timeline| timeline.paused = false)
    }

    /// Changes a timeline's rate. Zero holds the playhead and negative rates play backwards.
    pub fn set_animation_playback_rate(
        &mut self,
        id: NodeId,
        track: Option<&str>,
        rate: f32,
    ) -> bool {
        rate.is_finite()
            && self.control_timeline(id, track, |timeline| {
                if rate != 0.0 {
                    timeline.markers.set_direction(
                        timeline.elapsed,
                        &timeline.animation,
                        rate < 0.0,
                    );
                }
                timeline.rate = rate;
            })
    }

    /// Samples a playhead in seconds after its delay, without emitting skipped markers.
    pub fn seek_animation(&mut self, id: NodeId, track: Option<&str>, seconds: f32) -> bool {
        if !seconds.is_finite()
            || !self.control_timeline(id, track, |timeline| {
                timeline.elapsed = f64::from(seconds).clamp(0.0, timeline.animation.total());
                timeline.markers.reposition(
                    timeline.elapsed,
                    &timeline.animation,
                    timeline.rate < 0.0,
                );
            })
        {
            return false;
        }
        self.with_node_motion(id, |tree, node| {
            let Some(player) = node.player.as_mut() else {
                return;
            };
            let Some(index) = player.index(track) else {
                return;
            };
            if let Some(timeline) = &mut player.timelines[index].timeline {
                timeline.update_sample(tree.motion.reduced, false, false);
            }
            node.update_player(tree, id);
        });
        true
    }

    pub(crate) fn close_layer_animation(&mut self, id: NodeId, surface: NodeId) {
        if !self.motion.nodes.contains_key(&id) {
            return;
        }
        let origin = MotionOrigin::new(self, ChangeSource::Programmatic, SeatId::PRIMARY);
        self.with_node_motion(id, |tree, node| {
            if let Some(player) = &mut node.player {
                for slot in &mut player.timelines {
                    if let AnimationRegistration::Entrance(entrance) = &mut slot.registration {
                        entrance.pending_origin = Some(origin);
                        entrance.resume = false;
                    }
                    if let Some(timeline) = slot.timeline.take() {
                        timeline.cancel(tree, id, Some(surface));
                    }
                }
                for exit in player.exits.drain(..) {
                    if !exit.settled && exit.rate >= 0.0 {
                        exit.cancel(tree, id, Some(surface));
                    }
                }
            }
            node.exit_phase = None;
            node.update_player(tree, id);
        });
        self.set_pseudo_state(id, PseudoState::ENDING | PseudoState::EXITING, false);
    }

    /// Returns the stamp used to correlate this node's exit with its completion.
    pub fn transition_epoch(&self, id: NodeId) -> Option<u64> {
        self.motion.transition_epochs.get(&id).copied()
    }

    pub(crate) fn invalidate_exit(&mut self, id: NodeId) {
        if let Some(epoch) = self.motion.transition_epochs.remove(&id) {
            self.invalidate_transition_completions(id, epoch);
        }
    }

    fn complete_exit_animation(&mut self, id: NodeId, origin: MotionOrigin) {
        if origin.is_current(self)
            && let Some(epoch) = self.transition_epoch(id)
        {
            self.trigger_transition_completion(
                id,
                &EventKind::AnimationEnd,
                origin.source,
                origin.seat,
                epoch,
            );
        }
    }

    /// Reports whether an exit or timeline remains active, including paused or delayed playback.
    pub fn animation_running(&self, id: NodeId) -> bool {
        self.motion.nodes.get(&id).is_some_and(|node| {
            node.exit_phase.is_some()
                || node
                    .player
                    .as_ref()
                    .is_some_and(|player| player.has_timeline())
        })
    }

    /// Whether a structural removal can retain this branch for paint.
    #[doc(hidden)]
    pub fn can_retain_exit(&self, id: NodeId) -> bool {
        self.motion
            .nodes
            .get(&id)
            .is_some_and(|node| node.exit.is_some() || node.exit_transition)
    }

    /// Registers the default finite exit timeline without starting it.
    pub fn set_exit_animation(&mut self, id: NodeId, animation: Option<Arc<Animation>>) {
        self.set_exit_animation_slot(id, None, animation);
    }

    /// Sets or clears a named finite timeline for future exits. Later registered
    /// slots have priority on shared properties. Replacing a slot preserves its priority.
    pub fn set_named_exit_animation(
        &mut self,
        id: NodeId,
        name: &str,
        animation: Option<Arc<Animation>>,
    ) {
        self.set_exit_animation_slot(id, Some(name), animation);
    }

    /// Clears all registered exit timelines. An exit already in progress can finish.
    pub fn clear_exit_animations(&mut self, id: NodeId) {
        if let Some(node) = self.motion.nodes.get_mut(&id) {
            node.exit = None;
            self.motion.prune_idle(id);
        }
    }

    fn set_exit_animation_slot(
        &mut self,
        id: NodeId,
        name: Option<&str>,
        animation: Option<Arc<Animation>>,
    ) {
        if self.kind(id).is_none()
            || animation.as_ref().is_some_and(|animation| {
                animation
                    .tracks
                    .iter()
                    .any(|track| self.motion_sample_leased(id, track.property))
            })
        {
            return;
        }
        let valid = animation.filter(|animation| {
            animation.valid() && animation.iterations != AnimationIterations::Infinite
        });
        if let Some(animation) = valid {
            let slots = self
                .motion
                .nodes
                .entry(id)
                .or_default()
                .exit
                .get_or_insert_with(Box::default);
            if let Some(slot) = slots.iter_mut().find(|slot| slot.name.as_deref() == name) {
                slot.animation = animation;
            } else {
                slots.push(ExitRegistration {
                    name: name.map(SmolStr::new),
                    animation,
                });
            }
        } else if let Some(node) = self.motion.nodes.get_mut(&id)
            && let Some(slots) = &mut node.exit
        {
            slots.retain(|slot| slot.name.as_deref() != name);
            if slots.is_empty() {
                node.exit = None;
            }
            self.motion.prune_idle(id);
        }
    }

    /// Registers a node that can retain itself while `:ending` styles start paint transitions.
    /// Call [`Self::finish_exit_transition`] after resolving those styles.
    pub fn set_exit_transition(&mut self, id: NodeId, enabled: bool) {
        if self.kind(id).is_none() || !enabled && !self.motion.nodes.contains_key(&id) {
            return;
        }
        self.motion.nodes.entry(id).or_default().exit_transition = enabled;
        self.motion.prune_idle(id);
    }

    /// Releases the initial exit hold after resolving `:ending` styles.
    /// Running transitions and exit timelines continue to retain the node until they settle.
    pub fn finish_exit_transition(&mut self, id: NodeId) {
        if let Some(node) = self.motion.nodes.get_mut(&id)
            && node.exit_phase == Some(ExitPhase::AwaitingStyles)
        {
            node.exit_phase = Some(ExitPhase::Animating);
        }
    }

    /// Runs the configured exit, returning true while the node must be retained for paint.
    #[must_use]
    pub fn start_exit(&mut self, id: NodeId) -> bool {
        let (source_kind, seat) = self.cue_origin();
        self.start_exit_for_seat(id, source_kind, seat)
    }

    /// Starts the configured exit with explicit input provenance. Returns `true` while
    /// the node must remain mounted for exit paint.
    #[must_use]
    pub fn start_exit_for_seat(
        &mut self,
        id: NodeId,
        source_kind: ChangeSource,
        seat: SeatId,
    ) -> bool {
        self.start_exit_with(id, source_kind, seat, false)
    }

    /// Starts a branch exit. Even synchronous completion stays stamped until the owner removes it.
    #[must_use]
    pub fn start_branch_exit(&mut self, id: NodeId) -> bool {
        let (source, seat) = self.cue_origin();
        self.start_exit_with(id, source, seat, true)
    }

    fn start_exit_with(
        &mut self,
        id: NodeId,
        source_kind: ChangeSource,
        seat: SeatId,
        branch: bool,
    ) -> bool {
        if self.pseudo_state(id).contains(PseudoState::EXITING) {
            return self.animation_running(id);
        }
        if !self.can_start_exit_motion(id) {
            return false;
        }
        self.settle_layer_exit_edits(id);
        let flags = PseudoState::ENDING | PseudoState::EXITING;
        self.with_cue_origin((source_kind, seat), |tree| {
            tree.set_pseudo_state(id, flags, true)
        });
        let running = self.start_exit_motion(id, source_kind, seat);
        if !running && !branch {
            self.set_pseudo_state(id, flags, false);
        }
        running
    }

    pub(super) fn can_start_exit_motion(&self, id: NodeId) -> bool {
        self.motion
            .nodes
            .get(&id)
            .is_some_and(|node| node.exit.is_some() || self.waits_for_exit_styles(node))
    }

    fn waits_for_exit_styles(&self, node: &NodeMotion) -> bool {
        node.exit_transition && !self.motion.reduced && !node.transitions_suspended
    }

    pub(super) fn start_exit_motion(
        &mut self,
        id: NodeId,
        source_kind: ChangeSource,
        seat: SeatId,
    ) -> bool {
        self.invalidate_exit(id);
        self.motion
            .transition_epochs
            .insert(id, crate::tree::next_identity());
        if self.motion.starting.remove(&id) {
            self.set_pseudo_state(id, PseudoState::STARTING, false);
        }
        let origin = MotionOrigin::new(self, source_kind, seat);
        self.with_node_motion(id, |tree, node| {
            let waits_for_styles = tree.waits_for_exit_styles(node);
            for track in &mut node.transitions {
                track.retained_for_reopen = track.running.is_some();
            }
            if let Some(slots) = &node.exit {
                let from_live = tree.layers.contains(id)
                    || node
                        .player
                        .as_ref()
                        .is_some_and(|player| !player.animation.tracks.is_empty());
                let player = node.player.get_or_insert_with(Box::default);
                player.exits.clear();
                player.exits.extend(slots.iter().map(|slot| {
                    let resume_from =
                        from_live.then(|| tree.live_animation_samples(id, &slot.animation));
                    Timeline::new(Arc::clone(&slot.animation), origin, resume_from, None)
                }));
                let mut budget = tree.frame_marker_budget();
                player.tick_exits(tree, id, 0.0, &mut budget);
                tree.restore_frame_marker_budget(budget);
                if !waits_for_styles && !player.exit_running() {
                    player.exits.clear();
                }
            } else if let Some(player) = &mut node.player {
                player.exits.clear();
            }
            if let Some(player) = &mut node.player {
                for slot in &mut player.timelines {
                    if let Some(timeline) = slot.timeline.take() {
                        timeline.cancel(tree, id, None);
                    }
                }
            }
            node.exit_phase = if waits_for_styles {
                Some(ExitPhase::AwaitingStyles)
            } else if node
                .player
                .as_ref()
                .is_some_and(|player| player.exit_running())
            {
                Some(ExitPhase::Animating)
            } else {
                None
            };
            node.update_player(tree, id);
            node.exit_phase.is_some()
        })
    }

    /// Cancels an exit and attempts to reopen a retiring layer. Closes a layer whose
    /// presentation can no longer be reopened.
    pub fn cancel_exit(&mut self, id: NodeId) {
        self.retire_explicit_exit_ticket(id);
        if self.pseudo_state(id).contains(PseudoState::EXITING)
            && let Some(surface) = self.layer_surface(id)
            && let Some(layer) = self.layers.layer(id)
        {
            if self.reopen_exiting_layer(surface, layer).is_err() {
                let _ = self.close_layer(id);
            }
        } else {
            self.reverse_exit(id);
        }
    }

    /// Clears a settled branch exit before an in-tree slot is recycled.
    pub fn clear_completed_exit(&mut self, id: NodeId) {
        if self.finish_branch_exit(id).is_none() {
            return;
        }
        self.with_node_motion(id, |tree, node| {
            if let Some(player) = &mut node.player {
                player.exits.clear();
            }
            node.update_player(tree, id);
        });
        self.set_pseudo_state(id, PseudoState::ENDING | PseudoState::EXITING, false);
    }

    pub(super) fn reverse_exit(&mut self, id: NodeId) {
        self.invalidate_exit(id);
        if !self.pseudo_state(id).contains(PseudoState::EXITING) {
            return;
        }
        let retained_layer = self.layers.contains(id);
        let (source, seat) = self.cue_origin();
        let origin = MotionOrigin::new(self, source, seat);
        self.with_node_motion(id, |tree, node| {
            node.exit_phase = None;
            if let Some(occupant) = tree.occupant_id(id) {
                for track in &mut node.transitions {
                    if track.occupant != occupant {
                        track.retire(occupant);
                    }
                }
                node.transitions
                    .retain(|track| !track.temporary || track.running.is_some());
            }
            if let Some(player) = &mut node.player {
                let resume = player.exits.iter().any(|exit| exit.sampled.is_some());
                if !player.exits.is_empty() && retained_layer {
                    for slot in &mut player.timelines {
                        if let AnimationRegistration::Entrance(entrance) = &mut slot.registration {
                            entrance.pending_origin.get_or_insert(origin);
                            entrance.resume = resume && entrance.animation.delay == 0.0;
                        }
                    }
                }
                player.exits.retain_mut(|exit| {
                    if !exit.settled {
                        exit.cancel(tree, id, None);
                    }
                    if exit.sampled.is_none() {
                        return false;
                    }
                    exit.settled = false;
                    exit.rate = -1.0;
                    exit.markers.reposition(exit.elapsed, &exit.animation, true);
                    true
                });
            }
            node.update_player(tree, id);
        });
        self.set_pseudo_state(id, PseudoState::ENDING | PseudoState::EXITING, false);
    }
    /// Advances motion on the first presentation of a caller-supplied frame epoch.
    /// Epochs increase independently for each tree. Repeated or older epochs leave time unchanged.
    #[must_use]
    pub fn tick_animations_for_frame(&mut self, epoch: u64, delta_seconds: f32) -> bool {
        self.tick_animations_domains_for_frame(epoch, delta_seconds, delta_seconds)
    }

    /// Advances both domains once for a shared frame epoch.
    #[must_use]
    pub fn tick_animations_domains_for_frame(
        &mut self,
        epoch: u64,
        real_dt: f32,
        sim_dt: f32,
    ) -> bool {
        if self.motion.frame_epoch.is_some_and(|last| epoch <= last) {
            return self.has_motion_work(|_, _| true);
        }
        if self
            .motion
            .catch_up_epoch
            .is_some_and(|pending| pending != epoch)
        {
            self.motion.catching_up = false;
        }
        self.motion.frame_epoch = Some(epoch);
        self.motion.catch_up_epoch = None;
        self.tick_motion_frame(real_dt, sim_dt)
    }

    /// Samples an injected frame clock and advances existing tracks before publication.
    /// The first sample uses the provided step. Subsequent samples advance Real by
    /// the monotonic difference and Sim by the provided step. Finish this epoch
    /// with [`Self::tick_animations_domains_for_frame`] and zero additional deltas.
    pub fn catch_up_frame_clock(&mut self, clock: crate::FrameClockSample) {
        self.catch_up_frame(clock, true);
    }

    /// Advances both domains by the supplied step and samples absolute wake deadlines.
    /// Finish this epoch with [`Self::tick_animations_domains_for_frame`] and zero deltas.
    pub fn catch_up_frame_step(&mut self, clock: crate::FrameClockSample) {
        self.catch_up_frame(clock, false);
    }

    fn catch_up_frame(&mut self, clock: crate::FrameClockSample, wall_clock: bool) {
        let crate::FrameClockSample {
            frame_epoch,
            monotonic_ns,
            dt_seconds,
        } = clock;
        if self
            .motion
            .frame_epoch
            .is_some_and(|last| frame_epoch <= last)
            || self
                .motion
                .catch_up_epoch
                .is_some_and(|last| frame_epoch <= last)
        {
            return;
        }
        let now = self
            .motion
            .frame_ns
            .map_or(monotonic_ns, |last| last.max(monotonic_ns));
        let real_dt = self
            .motion
            .frame_ns
            .replace(now)
            .filter(|_| wall_clock)
            .map_or(dt_seconds, |last| {
                Duration::from_nanos(now - last).as_secs_f32()
            });
        if self.motion.catch_up_epoch.is_some() {
            self.motion.catching_up = false;
        }
        self.motion.catch_up_epoch = Some(frame_epoch);
        self.sample_frame_time(now);
        if !self.motion.catching_up {
            let _ = self.catch_up_animations(real_dt, dt_seconds);
        }
    }

    /// Advances motion and input, and reports pending work or frame changes.
    /// Sample [`Self::surface_wake_demand`] for the presenting surface's schedule.
    #[must_use]
    pub fn tick_animations(&mut self, delta_seconds: f32) -> bool {
        self.tick_animations_domains(delta_seconds, delta_seconds)
    }

    /// Advances each motion domain by its caller-supplied delta. Input always uses real time.
    #[must_use]
    pub fn tick_animations_domains(&mut self, real_dt: f32, sim_dt: f32) -> bool {
        let busy = self.tick_motion_frame(real_dt, sim_dt);
        if let Some(budget) = self.motion.marker_budget.take() {
            self.motion.marker_after = budget.rotate_after();
        }
        busy
    }

    fn tick_motion_frame(&mut self, real_dt: f32, sim_dt: f32) -> bool {
        self.end_input_frame();
        if !std::mem::take(&mut self.motion.catching_up) {
            self.begin_motion_frame();
        }
        let deltas = self.advance_motion_clock(real_dt, sim_dt);
        let dt = self.motion.real_dt;
        let mut busy = self.reap_mount_interaction_scopes()
            | self.reconcile_revoked_transfer_drags()
            | self.tick_frame_caret(dt)
            | self.tick_gamepad_navigation()
            | self.tick_scroll_motion(dt);
        busy |= self.tick_text_selection_scroll(dt)
            | self.tick_edge_scroll(dt)
            | self.tick_safe_corridors()
            | self.tick_spring_loads()
            | self.tick_retained_motion(deltas);
        self.reconcile_active_pointer_hover();
        busy | self.tick_all_tooltips(dt)
            | self.tick_keymap(dt)
            | self.tick_text_effects(deltas[ClockDomain::Real.index()])
    }

    /// Advances existing motion to the input boundary on separate real and simulation clocks.
    /// Call before applying new input or style targets, then pass zero additional
    /// deltas to the normal tick. The normal tick still advances input by the full
    /// real interval and shares this frame's remaining marker budget.
    #[must_use]
    pub fn catch_up_animations(&mut self, real_dt: f32, sim_dt: f32) -> bool {
        if !self.motion.catching_up {
            self.begin_motion_frame();
            self.motion.catching_up = true;
        }
        let deltas = self.advance_motion_clock(real_dt, sim_dt);
        self.tick_retained_motion(deltas)
            | self.tick_text_effects(deltas[ClockDomain::Real.index()])
    }

    fn begin_motion_frame(&mut self) {
        self.motion.tick_count = self.motion.tick_count.wrapping_add(1);
        self.motion.frame_start = self.motion.elapsed;
        self.motion.real_dt = 0.0;
        if let Some(budget) = self.motion.marker_budget {
            self.motion.marker_after = budget.rotate_after();
        }
        self.motion.marker_budget = Some(MarkerBudget::default());
    }

    fn frame_marker_budget(&self) -> MarkerBudget {
        self.motion.marker_budget.unwrap_or_default()
    }

    fn restore_frame_marker_budget(&mut self, budget: MarkerBudget) {
        if self.motion.marker_budget.is_some() {
            self.motion.marker_budget = Some(budget);
        }
    }

    fn advance_motion_clock(&mut self, real_dt: f32, sim_dt: f32) -> [f32; 2] {
        let deltas = [real_dt, sim_dt].map(|delta| finite(delta).max(0.0));
        let real = deltas[ClockDomain::Real.index()];
        if let Some(budget) = &mut self.motion.marker_budget {
            budget.sample_interval(self.motion.real_dt, real);
        }
        self.motion.real_dt += real;
        for (elapsed, seconds) in self.motion.elapsed.iter_mut().zip(deltas) {
            if let Ok(delta) = Duration::try_from_secs_f32(seconds) {
                *elapsed = elapsed.saturating_add(delta);
            }
        }
        deltas
    }

    pub(crate) fn anchor_motion_delays(&mut self, now: u64) {
        for node in self.motion.nodes.values_mut() {
            if let Some(player) = node.player.as_mut() {
                player.anchor_delays((!node.frozen).then_some(now));
            }
        }
    }

    pub(crate) fn refresh_motion_visibility(&mut self, root: NodeId) {
        if self.motion.active.is_empty() {
            return;
        }
        let now = self.frame_monotonic_ns();
        let mut nodes = std::mem::take(&mut self.motion.nodes);
        for &id in &self.motion.active {
            let Some(node) = nodes.get_mut(&id) else {
                continue;
            };
            if node.frozen || !self.surface_ancestors(id).any(|ancestor| ancestor == root) {
                continue;
            }
            let Some(player) = &mut node.player else {
                continue;
            };
            let mut painted = None;
            for timeline in player
                .timelines
                .iter_mut()
                .filter_map(AnimationSlot::playing_mut)
            {
                if timeline.repeats_forever() && timeline.elapsed < 0.0 {
                    let eligible = timeline.paint_eligible(self, id, &mut painted);
                    timeline.anchor_delay(eligible.then_some(now));
                }
            }
        }
        self.motion.nodes = nodes;
    }

    fn tick_retained_motion(&mut self, deltas: [f32; 2]) -> bool {
        let reduced = self.reduced_motion();
        let mut busy = self.tick_layout_transitions(deltas);
        while let Some(id) = self.motion.starting.pop_first() {
            self.set_pseudo_state(id, PseudoState::STARTING, false);
            busy = true;
        }
        let mut nodes = std::mem::take(&mut self.motion.nodes);
        let mut active = std::mem::take(&mut self.motion.active);
        let marker_after = self.motion.marker_after;
        let mut finished_layers = SmallVec::<[_; 2]>::new();
        let mut invisible_exits = std::mem::take(&mut self.motion.invisible_exits);
        let mut budget = self.frame_marker_budget();
        let mut tick_node = |id| {
            let Some(node) = nodes.get_mut(&id) else {
                return false;
            };
            if node.frozen {
                return true;
            }
            let dt = deltas[node.clock.index()];
            let waiting_for_styles = node.exit_phase == Some(ExitPhase::AwaitingStyles)
                && !reduced
                && !node.transitions_suspended;
            let mut remove_shadow = [false; 2];
            let occupant = self.occupant_id(id);
            for transition in &mut node.transitions {
                if node.exit_phase.is_none() && occupant != Some(transition.occupant) {
                    transition.running = None;
                    transition.retained_for_reopen = false;
                    transition.remove_shadow_on_end = false;
                    continue;
                }
                if let Some(value) = transition.tick(dt, reduced) {
                    let property = transition.property;
                    busy |= if !matches!(property, MotionProperty::MaterialParam(_))
                        && let Some(player) = node.player.as_mut()
                    {
                        player.apply_underlying(self, id, property, value)
                    } else {
                        self.apply_transition_sample(
                            id,
                            property,
                            value,
                            node.player.as_deref_mut(),
                        )
                    };
                    if transition.running.is_none() {
                        if std::mem::take(&mut transition.remove_shadow_on_end)
                            && let Some(shadow) = transition.property.shadow()
                        {
                            remove_shadow[usize::from(shadow.inset)] = true;
                        }
                        if node.exit_phase.is_some()
                            && let Some(epoch) = self.transition_epoch(id)
                        {
                            self.trigger_transition_completion(
                                id,
                                &EventKind::TransitionEnd,
                                ChangeSource::Programmatic,
                                self.event_seat(),
                                epoch,
                            );
                        } else {
                            let _ = self.trigger(
                                id,
                                &EventKind::TransitionEnd,
                                ChangeSource::Programmatic,
                            );
                        }
                    }
                }
                if transition.running.is_none() && node.exit_phase.is_none() {
                    transition.retained_for_reopen = false;
                }
            }
            node.transitions
                .retain(|track| !track.temporary || track.running.is_some());
            for inset in [false, true] {
                if !remove_shadow[usize::from(inset)]
                    || node.transitions.iter().any(|track| {
                        track.running.is_some()
                            && track
                                .property
                                .shadow()
                                .is_some_and(|shadow| shadow.inset == inset)
                    })
                {
                    continue;
                }
                if let Some(player) = node
                    .player
                    .as_mut()
                    .filter(|player| player.owns_shadow(inset))
                {
                    player.base_shadow_absent[usize::from(inset)] = true;
                } else {
                    busy |= self.remove_shadow_entry(id, inset);
                }
            }
            let (mut changed, timelines_running) =
                node.player.as_mut().map_or((false, false), |player| {
                    player.tick(self, id, dt, &mut budget)
                });
            let exit_running = node
                .player
                .as_ref()
                .is_some_and(|player| player.exit_running());
            let transitions_running = node.transitions_running();
            if node.exit_phase.is_some()
                && !waiting_for_styles
                && !transitions_running
                && !exit_running
            {
                node.settle_exit(occupant);
                if self.layers.contains(id) {
                    if let Some(player) = &mut node.player {
                        player.exits.clear();
                        changed = true;
                    }
                    finished_layers.push(id);
                }
            }
            if changed {
                busy |= node.update_player(self, id);
            }
            if node.exit_phase == Some(ExitPhase::Animating)
                && transitions_running != exit_running
                && if transitions_running {
                    node.exit_opacity_transition().is_some()
                } else {
                    node.player
                        .as_deref()
                        .is_some_and(AnimationPlayer::exit_can_retire)
                }
            {
                invisible_exits.push(id);
            }
            busy |= transitions_running || node.exit_needs_frame() || timelines_running;
            let keep_active = node.running();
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
        if self.motion.marker_budget.is_some() {
            self.restore_frame_marker_budget(budget);
        } else {
            self.motion.marker_after = budget.rotate_after();
        }
        busy |= self.retire_invisible_exits(&mut invisible_exits, &mut finished_layers);
        self.motion.invisible_exits = invisible_exits;
        for id in finished_layers {
            let _ = self.finish_layer_exit(id);
            self.set_pseudo_state(id, PseudoState::ENDING | PseudoState::EXITING, false);
            busy = true;
        }
        busy
    }

    fn retire_invisible_exits(
        &mut self,
        candidates: &mut Vec<NodeId>,
        finished_layers: &mut SmallVec<[NodeId; 2]>,
    ) -> bool {
        if candidates.is_empty() {
            return false;
        }
        let mut ancestors = std::mem::take(&mut self.motion.exit_ancestors);
        let mut walk = std::mem::take(&mut self.motion.exit_walk);
        candidates.retain(|&id| {
            let context = self.exit_ancestor_context(id, &mut ancestors, &mut walk);
            let Some(opacity) = context.opacity else {
                return false;
            };
            if context.active || self.styles.flags[id].opacity * opacity >= Self::EXIT_ALPHA_FLOOR {
                return false;
            }
            let node = &self.motion.nodes[&id];
            if let Some(track) = node.exit_opacity_transition() {
                let ceiling = f64::from(Self::EXIT_ALPHA_FLOOR) / f64::from(opacity);
                track.scalar_tail_below(ceiling)
            } else {
                node.player
                    .as_ref()
                    .and_then(|player| player.invisible_exit_origin(opacity))
                    .is_some()
            }
        });

        let mut blocked = std::mem::take(&mut self.motion.exit_blockers);
        let mut changed = false;
        if !candidates.is_empty() {
            // A lexical ancestor needs to be marked once, regardless of how many
            // active tracks or separately presented layers it contains.
            let independent = self
                .motion
                .active
                .iter()
                .copied()
                .chain(self.layers.paint_order().map(|layer| layer.root));
            for node in self
                .motion
                .flips
                .active_nodes()
                .map(Some)
                .chain(independent.map(|node| self.parent(node)))
            {
                for ancestor in std::iter::successors(node, |&node| self.parent(node)) {
                    if !blocked.insert(ancestor) {
                        break;
                    }
                }
            }
            for id in candidates.drain(..) {
                if blocked.contains(&id) || !self.exit_subtree_respects_alpha(id, &mut walk) {
                    continue;
                }
                let opacity = self
                    .route_parent(id)
                    .and_then(|parent| ancestors.get(&parent)?.opacity)
                    .unwrap_or(1.0);
                if self.retire_invisible_exit(id, opacity) {
                    if self.layers.contains(id) {
                        finished_layers.push(id);
                    }
                    changed = true;
                }
            }
        }
        blocked.clear();
        ancestors.clear();
        self.motion.exit_blockers = blocked;
        self.motion.exit_ancestors = ancestors;
        self.motion.exit_walk = walk;
        changed
    }

    fn exit_ancestor_context(
        &self,
        id: NodeId,
        cache: &mut FxHashMap<NodeId, ExitAncestor>,
        walk: &mut Vec<NodeId>,
    ) -> ExitAncestor {
        let mut context = ExitAncestor {
            opacity: Some(1.0),
            active: false,
        };
        for ancestor in self.ancestors(id).skip(1) {
            if let Some(&known) = cache.get(&ancestor) {
                context = known;
                break;
            }
            walk.push(ancestor);
        }
        for ancestor in walk.drain(..).rev() {
            context.opacity = context
                .opacity
                .zip(self.exit_alpha_factor(ancestor))
                .map(|(a, b)| a * b);
            context.active |= self
                .motion
                .nodes
                .get(&ancestor)
                .is_some_and(NodeMotion::running);
            cache.insert(ancestor, context);
        }
        context
    }

    fn retire_invisible_exit(&mut self, id: NodeId, ancestor_opacity: f32) -> bool {
        self.with_node_motion(id, |tree, node| {
            if let Some(target) = node
                .transitions
                .iter_mut()
                .find_map(|track| track.running.take())
                .map(CurveTrack::target)
            {
                tree.apply_motion(id, MotionProperty::Opacity, target, false);
                if let Some(epoch) = tree.transition_epoch(id) {
                    tree.trigger_transition_completion(
                        id,
                        &EventKind::TransitionEnd,
                        ChangeSource::Programmatic,
                        tree.event_seat(),
                        epoch,
                    );
                }
            } else {
                let Some(player) = node.player.as_mut() else {
                    return false;
                };
                let Some(origin) = player.invisible_exit_origin(ancestor_opacity) else {
                    return false;
                };
                for exit in &mut player.exits {
                    exit.settled = true;
                }
                tree.complete_exit_animation(id, origin);
                if tree.layers.contains(id) {
                    player.exits.clear();
                    node.update_player(tree, id);
                }
            }
            node.settle_exit(tree.occupant_id(id));
            true
        })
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
        let target = match prop {
            MotionProperty::TranslateX => [Some(value[0]), None],
            MotionProperty::TranslateY => [None, Some(value[0])],
            _ => [None; 2],
        };
        let glide_before =
            (retarget && target != [None; 2]).then(|| self.translation_glide_state(id));
        if retarget && target != [None; 2] {
            let moving = self.translation_motion_endpoints(id).is_some();
            if self.interrupts_translation(id, target) {
                self.retain_glide_start(id);
            } else if !moving && !self.motion.flips.contains(id) {
                self.motion.glide_starts.remove(&id);
            }
        }
        let mut transform = self.transform(id).unwrap_or_default();
        let channel = prop
            .transform(&mut transform)
            .or_else(|| prop.retained(&mut self.styles, id));
        let Some(channel) = channel else { return false };
        if retarget && self.motion.retarget(id, prop, channel.read(), value) {
            if glide_before.is_some_and(|before| self.translation_glide_state(id) != before) {
                self.mark_dirty(id, DirtyFlags::PAINT);
            }
            return true;
        }
        if retarget && !prop.spatial() || !channel.write(prop.clamp(value)) {
            if glide_before.is_some_and(|before| self.translation_glide_state(id) != before) {
                self.mark_dirty(id, DirtyFlags::PAINT);
            }
            return false;
        }
        if prop.spatial() {
            return self.write_transform(id, transform);
        }
        if prop == MotionProperty::TextColor {
            self.invalidate_projected_foreground(id);
        }
        self.mark_dirty(id, DirtyFlags::PAINT);
        true
    }
}

#[derive(PartialEq, Eq)]
struct TranslationGlideState {
    endpoints: Option<[[u32; 2]; 2]>,
    glide: Option<([u32; 3], [u32; 4])>,
}

impl KeyframeTrack {
    /// Builds a track from one or more strictly increasing offsets in `0..=1`.
    ///
    /// # Errors
    ///
    /// Returns [`KeyframeError::InvalidOffsets`] for malformed stops or
    /// [`KeyframeError::InvalidMaterialValue`] for an incompatible material value.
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
        Ok(Self {
            property,
            frames,
            stop_curves: None,
        })
    }

    /// Returns the channel affected by these keyframes.
    pub fn property(&self) -> MotionProperty {
        self.property
    }

    /// Borrows the normalized stops and authored values in playback order.
    pub fn frames(&self) -> &[(f32, UiValue)] {
        &self.frames
    }

    /// Overrides the curve of the segment leaving the given stop.
    pub fn with_stop_curve(mut self, offset: f32, curve: Curve) -> Result<Self, KeyframeError> {
        if !curve.is_valid() {
            return Err(KeyframeError::InvalidCurve);
        }
        let index = self
            .frames
            .iter()
            .position(|(at, _)| *at == offset)
            .ok_or(KeyframeError::MissingStop)?;
        self.stop_curves
            .get_or_insert_with(|| vec![None; self.frames.len()].into_boxed_slice())[index] =
            Some(curve);
        Ok(self)
    }

    /// Samples the authored track without a playhead, fill, or lifecycle events.
    pub fn sample_at(&self, progress: f32, timing: TransitionSpec) -> Option<[f32; 4]> {
        progress.is_finite().then_some(())?;
        self.sample(progress.clamp(0.0, 1.0), timing, None)
    }

    fn stop_curve(&self, index: usize, fallback: Curve) -> Curve {
        self.stop_curves
            .as_ref()
            .and_then(|curves| curves[index])
            .unwrap_or(fallback)
    }

    fn sample(&self, at: f32, timing: TransitionSpec, initial: Option<Sample>) -> Option<Sample> {
        Some(
            self.segment(at, timing.curve, initial)?
                .sample(at, timing.duration),
        )
    }

    fn segment(
        &self,
        at: f32,
        fallback: Curve,
        initial: Option<Sample>,
    ) -> Option<KeyframeSegment> {
        let next = self.frames.partition_point(|(time, _)| *time <= at);
        let index = next.saturating_sub(1);
        let (start, from) = self.frames.get(index)?;
        let from = self.property.value(from)?;
        if let Some(initial) = initial {
            if next == 0 {
                return Some(KeyframeSegment {
                    start: 0.0,
                    end: *start,
                    from: initial,
                    to: from,
                    curve: fallback,
                });
            }
            if *start == 0.0 && self.frames.len() == 1 {
                return Some(KeyframeSegment {
                    start: 0.0,
                    end: 1.0,
                    from: initial,
                    to: from,
                    curve: self.stop_curve(index, fallback),
                });
            }
        }
        if next == 0 {
            return Some(KeyframeSegment {
                start: 0.0,
                end: *start,
                from,
                to: from,
                curve: Curve::Linear,
            });
        }
        let from = if next == 1 && *start == 0.0 && self.frames.len() > 1 {
            initial.unwrap_or(from)
        } else {
            from
        };
        let (end, to, curve) = if let Some((end, to)) = self.frames.get(next) {
            (
                *end,
                self.property.value(to)?,
                self.stop_curve(index, fallback),
            )
        } else {
            (1.0, from, Curve::Linear)
        };
        Some(KeyframeSegment {
            start: *start,
            end,
            from,
            to,
            curve,
        })
    }

    fn sample_from_end(&self, at: f32, timing: TransitionSpec, initial: Sample) -> Option<Sample> {
        let ((end, last), previous) = self.frames.split_last()?;
        if *end < 1.0 && at > *end {
            let span = 1.0 - end;
            let curve = self.stop_curve(previous.len(), timing.curve);
            return Some(mix(
                self.property.value(last)?,
                initial,
                curve.sample_with_duration((at - end) / span, timing.duration * span),
            ));
        }
        if *end == 1.0 {
            if at == 1.0 {
                return Some(initial);
            }
            let (start, from) = previous
                .last()
                .map_or((0.0, last), |(start, from)| (*start, from));
            if at > start {
                let curve = previous
                    .len()
                    .checked_sub(1)
                    .map_or(timing.curve, |index| self.stop_curve(index, timing.curve));
                let span = end - start;
                return Some(mix(
                    self.property.value(from)?,
                    initial,
                    curve.sample_with_duration((at - start) / span, timing.duration * span),
                ));
            }
        }
        self.sample(at, timing, None)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        ActionId, ChangeSource, ClockDomain, EventKind, NodeId, NodeKind, NodeStyle, SeatId,
        UiAction, UiTree, UiValue,
        behaviors::{AnimationMarker, Layer, LayerKind, MarkerEvent, PlacementTarget},
        input::{CueId, CueSpec, CueTrigger, HapticKind},
        layout::{LayoutPass, ViewportMetrics},
    };

    use super::{Animation, Curve, KeyframeTrack, MotionProperty, TransitionSpec};

    #[test]
    fn transparent_exits_with_own_markers_skip_the_active_ancestor_pass() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, Default::default());
        let animation = std::sync::Arc::new(Animation {
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::Opacity,
                    vec![(0.0, 1.0.into()), (0.1, 0.0.into())],
                )
                .unwrap(),
            ],
            markers: vec![AnimationMarker {
                offset: 0.9,
                event: MarkerEvent::Emit(ActionId(51)),
            }],
            ..Animation::default()
        });
        let nodes: Vec<_> = (0..256)
            .map(|_| {
                let node = tree
                    .spawn_child(root, NodeKind::Box, Default::default())
                    .unwrap();
                tree.set_exit_animation(node, Some(animation.clone()));
                assert!(tree.start_exit(node));
                node
            })
            .collect();
        assert!(tree.tick_animations(0.25));
        assert_eq!(tree.motion.exit_ancestors.capacity(), 0);
        assert_eq!(tree.motion.exit_blockers.capacity(), 0);
        assert!(
            nodes
                .into_iter()
                .all(|id| tree.styles.flags[id].opacity == 0.0 && tree.animation_running(id))
        );
        let _ = tree.tick_animations(0.75);
        assert_eq!(tree.drain_actions().count(), 256);
    }

    fn slide() -> Animation {
        Animation {
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::TranslateX,
                    vec![(0.0, UiValue::F64(0.0)), (1.0, UiValue::F64(16.0))],
                )
                .unwrap(),
            ],
            ..Animation::default()
        }
    }

    fn transition_opacity(tree: &mut UiTree, id: NodeId, opacity: f32) {
        tree.set_transitions(
            id,
            &[(
                MotionProperty::Opacity,
                TransitionSpec {
                    duration: 1.0,
                    curve: Curve::Linear,
                },
            )],
        );
        tree.node_mut(id).unwrap().set_opacity(opacity).unwrap();
    }

    fn triggers(tree: &mut UiTree) -> Vec<ActionId> {
        tree.drain_actions()
            .map(|action| match action {
                UiAction::Trigger { action, .. } => action,
                _ => panic!("unexpected action {action:?}"),
            })
            .collect()
    }

    #[test]
    fn keyframe_spring_uses_elapsed_seconds() {
        for duration in [0.25, 2.0] {
            let mut tree = UiTree::new();
            let id = tree.spawn(NodeKind::Box, NodeStyle::default());
            tree.set_animation(
                id,
                Some(Animation {
                    duration,
                    curve: Curve::Spring {
                        response: 0.5,
                        damping: 0.65,
                    },
                    ..slide()
                }),
            );
            assert!(tree.tick_animations(duration * 0.25));
            let mut expected = super::SpringState::new(0.0, 1.0);
            expected.advance(duration * 0.25, 0.5, 0.65);
            let actual = tree.motion_sample(id, MotionProperty::TranslateX).unwrap()[0];
            assert_eq!(actual, expected.pos * 16.0, "duration={duration}");
        }
    }

    #[test]
    fn stops_override_only_their_outgoing_segment_and_use_its_seconds() {
        let curve = Curve::Spring {
            response: 0.5,
            damping: 0.65,
        };
        let timing = TransitionSpec {
            duration: 0.5,
            curve: Curve::Linear,
        };
        let track = KeyframeTrack::new(
            MotionProperty::TranslateX,
            vec![(0.0, 0.0.into()), (0.5, 8.0.into()), (1.0, 16.0.into())],
        )
        .unwrap()
        .with_stop_curve(0.0, curve)
        .unwrap();
        let mut spring = super::SpringState::new(0.0, 1.0);
        spring.advance(0.125, 0.5, 0.65);
        assert_eq!(track.sample_at(0.25, timing).unwrap()[0], spring.pos * 8.0);
        assert_eq!(track.sample_at(0.5, timing).unwrap()[0], 8.0);
        assert_eq!(track.sample_at(0.75, timing).unwrap()[0], 12.0);
    }

    #[test]
    fn frame_epochs_deduplicate_both_clocks_and_legacy_ticks_step_both() {
        let mut tree = UiTree::new();
        let real = tree.spawn(NodeKind::Box, NodeStyle::default());
        let sim = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.set_motion_clock_domain(sim, ClockDomain::Sim);
        for id in [real, sim] {
            assert_eq!(
                tree.motion_sample(id, MotionProperty::Opacity).unwrap()[0],
                1.0
            );
            transition_opacity(&mut tree, id, 0.0);
        }
        assert!(tree.tick_animations_domains_for_frame(4, 0.25, 0.0));
        assert!(tree.tick_animations_domains_for_frame(4, 0.5, 0.5));
        assert!(tree.tick_animations_domains_for_frame(3, 0.5, 0.5));
        assert_eq!(
            tree.motion_sample(real, MotionProperty::Opacity).unwrap()[0],
            0.75
        );
        assert_eq!(
            tree.motion_sample(sim, MotionProperty::Opacity).unwrap()[0],
            1.0
        );
        assert!(tree.tick_animations(0.25));
        assert_eq!(
            tree.motion_sample(real, MotionProperty::Opacity).unwrap()[0],
            0.5
        );
        assert_eq!(
            tree.motion_sample(sim, MotionProperty::Opacity).unwrap()[0],
            0.75
        );
    }

    #[test]
    fn newton_and_bisection_select_the_same_dyadic_samples() {
        use super::{cubic_parameter, cubic_value};

        for x1 in [-1.0_f32, 0.0, 0.0001, 0.25, 0.42, 0.9, 0.9999, 1.0, 2.0] {
            for x2 in [-1.0_f32, 0.0, 0.0001, 0.25, 0.58, 0.9, 0.9999, 1.0, 2.0] {
                let [a, b] = [x1, x2].map(|x| x.clamp(0.0, 1.0));
                for sample in 1..4096 {
                    let progress = sample as f32 / 4096.0;
                    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
                    for _ in 0..16 {
                        let t = lo.midpoint(hi);
                        if cubic_value(t, a, b) < progress {
                            lo = t;
                        } else {
                            hi = t;
                        }
                    }
                    assert_eq!(cubic_parameter(progress, x1, x2), lo.midpoint(hi));
                }
            }
        }
    }

    #[test]
    fn large_steps_settle_finite_timelines_and_springs_at_the_exact_target() {
        for dt in [5.0, 60.0] {
            let mut tree = UiTree::new();
            let finite = tree.spawn(NodeKind::Box, NodeStyle::default());
            let spring = tree.spawn(NodeKind::Box, NodeStyle::default());
            let (terminal, animation_end, transition_end) = (ActionId(1), ActionId(2), ActionId(3));
            tree.set_event_actions(finite, &[(EventKind::AnimationEnd, animation_end)]);
            tree.set_event_actions(spring, &[(EventKind::TransitionEnd, transition_end)]);
            tree.set_animation(
                finite,
                Some(Animation {
                    fill: super::AnimationFill::Forwards,
                    markers: vec![AnimationMarker {
                        offset: 1.0,
                        event: MarkerEvent::Emit(terminal),
                    }],
                    ..slide()
                }),
            );
            tree.set_transitions(
                spring,
                &[(
                    MotionProperty::Opacity,
                    TransitionSpec {
                        duration: 0.25,
                        curve: Curve::Spring {
                            response: 0.25,
                            damping: 0.7,
                        },
                    },
                )],
            );
            tree.node_mut(spring).unwrap().set_opacity(0.25).unwrap();

            let _ = tree.tick_animations(dt);
            let actions = triggers(&mut tree);
            assert_eq!(actions.len(), 3, "dt={dt}");
            assert!(actions.contains(&transition_end));
            assert!(
                actions
                    .iter()
                    .copied()
                    .filter(|&a| a != transition_end)
                    .eq([terminal, animation_end])
            );
            assert_eq!(
                tree.motion_sample(finite, MotionProperty::TranslateX)
                    .unwrap()[0],
                16.0
            );
            assert_eq!(tree.style(spring).unwrap().opacity, 0.25);
            assert!(!tree.has_active_animations());
            let _ = tree.tick_animations(dt);
            assert!(triggers(&mut tree).is_empty());
        }
    }

    #[test]
    fn recycling_retires_ordinary_timelines_markers_and_transitions() {
        let mut tree = UiTree::new();
        let id = tree.spawn(NodeKind::Box, NodeStyle::default());
        let mut animation = slide();
        let marker = ActionId(3);
        animation.markers.push(AnimationMarker {
            offset: 0.75,
            event: MarkerEvent::Emit(marker),
        });
        tree.set_event_actions(
            id,
            &[
                (EventKind::AnimationEnd, ActionId(1)),
                (EventKind::TransitionEnd, ActionId(2)),
            ],
        );
        tree.set_animation(id, Some(animation.clone()));
        transition_opacity(&mut tree, id, 0.5);
        assert!(tree.tick_animations(0.25));
        assert_eq!(tree.style(id).unwrap().opacity, 0.875);
        assert_eq!(
            tree.motion_sample(id, MotionProperty::TranslateX).unwrap()[0],
            4.0
        );
        assert!(triggers(&mut tree).is_empty());

        let old = tree.occupant_id(id).unwrap();
        assert!(tree.retire_occupant(id).is_some());
        assert!(!old.is_live_in(&tree));
        let (animation_end, transition_end) = (ActionId(4), ActionId(5));
        tree.set_event_actions(
            id,
            &[
                (EventKind::AnimationEnd, animation_end),
                (EventKind::TransitionEnd, transition_end),
            ],
        );
        assert!(!tree.animation_running(id));
        assert_eq!(tree.style(id).unwrap().opacity, 0.5);
        assert_eq!(
            tree.motion_sample(id, MotionProperty::TranslateX).unwrap()[0],
            0.0
        );
        let _ = tree.tick_animations(1.0);
        assert!(triggers(&mut tree).is_empty());

        tree.set_animation(id, Some(animation));
        tree.node_mut(id).unwrap().set_opacity(1.0).unwrap();
        assert!(tree.tick_animations(1.0));
        assert_eq!(triggers(&mut tree), [transition_end, marker, animation_end]);
    }

    #[test]
    fn presence_exit_retains_its_epoch_and_samples_across_retirement() {
        let mut tree = UiTree::new();
        let id = tree.spawn(NodeKind::Box, NodeStyle::default());
        let (animation_end, transition_end) = (ActionId(1), ActionId(2));
        tree.set_event_actions(
            id,
            &[
                (EventKind::AnimationEnd, animation_end),
                (EventKind::TransitionEnd, transition_end),
            ],
        );
        tree.set_exit_transition(id, true);
        tree.set_exit_animation(id, Some(slide().into()));
        assert!(tree.start_branch_exit(id));
        let exit = tree.transition_epoch(id).unwrap();
        transition_opacity(&mut tree, id, 0.0);
        tree.finish_exit_transition(id);
        assert!(tree.tick_animations(0.25));
        let opacity = tree.style(id).unwrap().opacity;
        assert_eq!(opacity, 0.75);
        assert!(tree.retire_occupant(id).is_some());
        assert_eq!(tree.transition_epoch(id), Some(exit));
        assert_eq!(tree.style(id).unwrap().opacity, opacity);
        assert!(tree.animation_running(id));
        assert!(triggers(&mut tree).is_empty());

        assert!(tree.tick_animations(0.75));
        assert_eq!(tree.finish_branch_exit(id), Some(exit));
        assert_eq!(triggers(&mut tree), [transition_end, animation_end]);
    }

    #[test]
    fn reduced_motion_does_not_emit_terminal_markers_when_rewinding() {
        let end = ActionId(2);
        for (exit, expected) in [(false, Some(end)), (true, None)] {
            let mut tree = UiTree::new();
            let id = tree.spawn(NodeKind::Box, NodeStyle::default());
            let mut animation = slide();
            animation.markers.push(AnimationMarker {
                offset: 1.0,
                event: MarkerEvent::Emit(ActionId(1)),
            });
            tree.set_event_actions(id, &[(EventKind::AnimationEnd, end)]);
            if exit {
                tree.set_exit_animation(id, Some(animation.into()));
                assert!(tree.start_exit(id));
            } else {
                tree.set_animation(id, Some(animation));
            }
            assert!(tree.tick_animations(0.5));
            assert!(triggers(&mut tree).is_empty());
            if exit {
                tree.cancel_exit(id);
            } else {
                assert!(tree.set_animation_playback_rate(id, None, -1.0));
            }

            tree.set_reduced_motion(true);
            assert!(triggers(&mut tree).into_iter().eq(expected));
            assert!(!tree.animation_running(id));
        }
    }

    #[test]
    fn retirement_leaves_frozen_presence_paint_in_place() {
        let mut tree = UiTree::new();
        let id = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.set_animation(id, Some(slide()));
        transition_opacity(&mut tree, id, 0.0);
        assert!(tree.tick_animations(0.25));
        tree.freeze_motion_samples(id);
        assert!(tree.retire_occupant(id).is_some());
        let _ = tree.tick_animations(1.0);
        assert_eq!(tree.style(id).unwrap().opacity, 0.75);
        assert_eq!(
            tree.motion_sample(id, MotionProperty::TranslateX).unwrap()[0],
            4.0
        );
        assert!(!tree.animation_running(id));
    }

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

    #[test]
    fn backwards_fill_entrance_does_not_clobber_mid_exit_reversal_before_placement() {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let popup = tree
            .spawn_child(surface, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let layer = Layer::new(popup, LayerKind::Menu).with(|layer| {
            layer.placement_target = Some(PlacementTarget::ViewportCenter);
        });
        let enter = Animation {
            duration: 0.4,
            fill: super::AnimationFill::Backwards,
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::Opacity,
                    vec![(0.0, UiValue::F64(0.0)), (1.0, UiValue::F64(1.0))],
                )
                .unwrap(),
            ],
            ..Animation::default()
        };
        let exit = Animation {
            duration: 0.4,
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::Opacity,
                    vec![(0.0, UiValue::F64(1.0)), (1.0, UiValue::F64(0.0))],
                )
                .unwrap(),
            ],
            ..Animation::default()
        };
        tree.park_layer(popup).unwrap();
        tree.defer_animation(popup, enter, ChangeSource::Programmatic, SeatId(0));
        tree.set_exit_animation(popup, Some(exit.into()));

        let viewport = ViewportMetrics::new([240.0, 120.0]);
        tree.open_layer(surface, layer).unwrap();
        tree.layout(LayoutPass::new(viewport));
        let _ = tree.tick_animations(0.4);
        assert!((tree.style(popup).unwrap().opacity - 1.0).abs() < 1e-4);

        assert!(tree.start_exit(popup));
        assert!(tree.tick_animations(0.2));
        let mid_exit = tree.style(popup).unwrap().opacity;
        assert!(
            (mid_exit - 0.5).abs() < 0.05,
            "expected mid-exit opacity ~0.5, got {mid_exit}"
        );

        // Cancelling the exit arms deferred entrance with resume=true.
        // Backwards fill must not snap opacity back to 0.0 before placement starts the entrance.
        tree.cancel_exit(popup);
        let pre_placement = tree.style(popup).unwrap().opacity;
        assert!(
            (pre_placement - mid_exit).abs() < 1e-3,
            "backwards fill clobbered mid-exit opacity: {mid_exit} -> {pre_placement}"
        );

        tree.start_deferred_animation(popup);
        let after_start = tree.style(popup).unwrap().opacity;
        assert!(
            after_start >= mid_exit - 1e-3,
            "resumed entrance dipped below mid-exit opacity: {mid_exit} -> {after_start}"
        );
        assert!(tree.tick_animations(0.2));
        let resumed = tree.style(popup).unwrap().opacity;
        assert!(
            resumed > mid_exit && resumed <= 1.0,
            "resumed entrance failed to advance toward 1.0: mid={mid_exit}, resumed={resumed}"
        );
    }
}
