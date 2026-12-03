//! Stable-stop color ramps with straight linear RGBA storage.

use fret_render::Color;

use crate::{EditTransaction, begin_edit, commit_edit};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GradientStopId(u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GradientInterpolation {
    #[default]
    LinearRgb,
    Oklab,
    Step,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientStop {
    pub id: GradientStopId,
    pub offset: f32,
    pub color: Color,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GradientSnapshot {
    stops: Vec<GradientStop>,
    interpolation: GradientInterpolation,
}

pub type GradientTransaction = EditTransaction<GradientSnapshot>;

#[derive(Debug)]
pub struct GradientRamp {
    current: GradientSnapshot,
    before: Option<GradientSnapshot>,
    next_id: u64,
}

impl GradientRamp {
    pub fn new(start: Color, end: Color) -> Option<Self> {
        Some(Self {
            current: GradientSnapshot {
                stops: vec![
                    GradientStop {
                        id: GradientStopId(0),
                        offset: 0.0,
                        color: valid_color(start)?,
                    },
                    GradientStop {
                        id: GradientStopId(1),
                        offset: 1.0,
                        color: valid_color(end)?,
                    },
                ],
                interpolation: GradientInterpolation::default(),
            },
            before: None,
            next_id: 2,
        })
    }

    /// Sorted by offset, then by ID at coincident stops.
    pub fn stops(&self) -> &[GradientStop] {
        &self.current.stops
    }

    pub fn interpolation(&self) -> GradientInterpolation {
        self.current.interpolation
    }

    pub fn set_interpolation(&mut self, interpolation: GradientInterpolation) {
        self.current.interpolation = interpolation;
    }

    pub fn add_stop(&mut self, offset: f32) -> Option<GradientStopId> {
        if !offset.is_finite() {
            return None;
        }
        let offset = offset.clamp(0.0, 1.0);
        let color = self.sample(offset);
        let id = GradientStopId(self.next_id);
        self.next_id = self.next_id.checked_add(1)?;
        let index = self.stops().partition_point(|stop| stop.offset <= offset);
        self.current
            .stops
            .insert(index, GradientStop { id, offset, color });
        Some(id)
    }

    pub fn delete_stop(&mut self, id: GradientStopId) -> bool {
        if self.stops().len() <= 2 {
            return false;
        }
        let Some(index) = self.index(id) else {
            return false;
        };
        self.current.stops.remove(index);
        true
    }

    pub fn set_offset(&mut self, id: GradientStopId, offset: f32) -> bool {
        let Some(index) = self.index(id).filter(|_| offset.is_finite()) else {
            return false;
        };
        let mut stop = self.current.stops.remove(index);
        stop.offset = offset.clamp(0.0, 1.0);
        let insertion = self
            .stops()
            .partition_point(|other| (other.offset, other.id) < (stop.offset, stop.id));
        self.current.stops.insert(insertion, stop);
        true
    }

    /// Sets a drag position quantized to a caller-selected step aligned to zero.
    pub fn set_offset_snapped(&mut self, id: GradientStopId, offset: f32, step: f32) -> bool {
        if !offset.is_finite() || !step.is_finite() || step <= 0.0 || step > 1.0 {
            return false;
        }
        let offset = offset.clamp(0.0, 1.0);
        let step = f64::from(step);
        let snapped = if offset == 1.0 {
            offset
        } else {
            ((f64::from(offset) / step).round() * step) as f32
        };
        self.set_offset(id, snapped)
    }

    pub fn set_color(&mut self, id: GradientStopId, color: Color) -> bool {
        let Some((index, color)) = self.index(id).zip(valid_color(color)) else {
            return false;
        };
        self.current.stops[index].color = color;
        true
    }

    /// At an exact offset, the last coincident stop wins. Between stops, colors and alpha
    /// interpolate in premultiplied space for both smooth modes, then return to straight RGBA.
    pub fn sample(&self, t: f32) -> Color {
        let stops = self.stops();
        let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
        let right = stops.partition_point(|stop| stop.offset <= t);
        if right == 0 {
            return stops[0].color;
        }
        let left = stops[right - 1];
        let Some(right) = stops.get(right) else {
            return left.color;
        };
        let mode = self.interpolation();
        if left.offset == t || mode == GradientInterpolation::Step {
            return left.color;
        }
        let amount = (f64::from(t) - f64::from(left.offset))
            / (f64::from(right.offset) - f64::from(left.offset));
        interpolate(left.color, right.color, amount, mode)
    }

    pub fn snapshot(&self) -> GradientSnapshot {
        self.current.clone()
    }

    /// Replays a snapshot from this editor and retires any in-flight gesture.
    pub fn restore(&mut self, snapshot: &GradientSnapshot) {
        self.next_id = snapshot
            .stops
            .iter()
            .fold(self.next_id, |next, stop| next.max(stop.id.0 + 1));
        self.current.clone_from(snapshot);
        self.before = None;
    }

    pub fn begin_gesture(&mut self) -> bool {
        begin_edit(&mut self.before, &self.current)
    }

    pub fn commit_gesture(&mut self) -> Option<GradientTransaction> {
        commit_edit(&mut self.before, &self.current)
    }

    /// Use on Escape or pointer-capture loss.
    pub fn cancel_gesture(&mut self) -> bool {
        let Some(before) = self.before.take() else {
            return false;
        };
        self.current = before;
        true
    }

    fn index(&self, id: GradientStopId) -> Option<usize> {
        self.stops().iter().position(|stop| stop.id == id)
    }
}

fn valid_color(color: Color) -> Option<Color> {
    color
        .to_array()
        .into_iter()
        .all(f32::is_finite)
        .then(|| Color {
            a: color.a.clamp(0.0, 1.0),
            ..color
        })
}

fn interpolate(left: Color, right: Color, amount: f64, mode: GradientInterpolation) -> Color {
    let left_weight = f64::from(left.a) * (1.0 - amount);
    let right_weight = f64::from(right.a) * amount;
    let alpha = (left_weight + right_weight) as f32;
    if alpha == 0.0 {
        return Color::TRANSPARENT;
    }
    if left_weight == 0.0 {
        return Color { a: alpha, ..right };
    }
    if right_weight == 0.0 || left == right {
        return Color { a: alpha, ..left };
    }
    let coordinates = |color: Color| {
        let rgb = [color.r, color.g, color.b].map(f64::from);
        if mode == GradientInterpolation::Oklab {
            to_oklab(rgb)
        } else {
            rgb
        }
    };
    let left = coordinates(left);
    let right = coordinates(right);
    let weight = right_weight / (left_weight + right_weight);
    let mixed =
        std::array::from_fn(|channel| left[channel] * (1.0 - weight) + right[channel] * weight);
    let rgb = if mode == GradientInterpolation::Oklab {
        from_oklab(mixed)
    } else {
        mixed
    };
    let [red, green, blue] =
        rgb.map(|channel| channel.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32);
    Color::from_linear(red, green, blue, alpha)
}

fn to_oklab([red, green, blue]: [f64; 3]) -> [f64; 3] {
    let long = (0.4122214708 * red + 0.5363325363 * green + 0.0514459929 * blue).cbrt();
    let medium = (0.2119034982 * red + 0.6806995451 * green + 0.1073969566 * blue).cbrt();
    let short = (0.0883024619 * red + 0.2817188376 * green + 0.6299787005 * blue).cbrt();
    [
        0.2104542553 * long + 0.7936177850 * medium - 0.0040720468 * short,
        1.9779984951 * long - 2.4285922050 * medium + 0.4505937099 * short,
        0.0259040371 * long + 0.7827717662 * medium - 0.8086757660 * short,
    ]
}

fn from_oklab([lightness, green_red, blue_yellow]: [f64; 3]) -> [f64; 3] {
    let long = (lightness + 0.3963377774 * green_red + 0.2158037573 * blue_yellow).powi(3);
    let medium = (lightness - 0.1055613458 * green_red - 0.0638541728 * blue_yellow).powi(3);
    let short = (lightness - 0.0894841775 * green_red - 1.2914855480 * blue_yellow).powi(3);
    [
        4.0767416621 * long - 3.3077115913 * medium + 0.2309699292 * short,
        -1.2684380046 * long + 2.6097574011 * medium - 0.3413193965 * short,
        -0.0041960863 * long - 0.7034186147 * medium + 1.7076147010 * short,
    ]
}
