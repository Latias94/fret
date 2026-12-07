//! Shared affine time projection and a frame-aligned ruler.

use std::ops::Range;

use smol_str::SmolStr;

pub const MAX_RULER_TICKS: usize = 512;
const MIN_ZOOM: f64 = 1e-6;
pub(crate) const MAX_ZOOM: f64 = 1e9;
const ORIGIN_PIXEL_LIMIT: f64 = 281_474_976_710_656.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeRange {
    start: f64,
    end: f64,
}

impl TimeRange {
    pub fn new(start: f64, end: f64) -> Option<Self> {
        (start <= end && (end - start).is_finite()).then_some(Self { start, end })
    }

    pub fn start(self) -> f64 {
        self.start
    }

    pub fn end(self) -> f64 {
        self.end
    }

    pub fn duration(self) -> f64 {
        self.end - self.start
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub enum FrameRate {
    Fps24,
    #[default]
    Fps30,
    Fps60,
    Custom(f64),
}

impl FrameRate {
    /// An invalid custom rate uses 30 frames per second.
    pub fn fps(self) -> f64 {
        match self {
            Self::Fps24 => 24.0,
            Self::Fps60 => 60.0,
            Self::Custom(rate) if rate.is_finite() && rate > 0.0 => rate,
            Self::Fps30 | Self::Custom(_) => 30.0,
        }
    }

    /// Non-drop-frame timecode uses the nearest integral nominal rate for counting.
    pub fn label(self, frame: i64, format: RulerLabel) -> SmolStr {
        match format {
            RulerLabel::Frames => smol_str::format_smolstr!("{frame}"),
            RulerLabel::Timecode => {
                let nominal = self.fps().round().max(1.0) as u64;
                let sign = if frame < 0 { "-" } else { "" };
                let seconds = frame.unsigned_abs() / nominal;
                let frames = frame.unsigned_abs() % nominal;
                smol_str::format_smolstr!(
                    "{sign}{:02}:{:02}:{frames:02}",
                    seconds / 60,
                    seconds % 60
                )
            }
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub enum TimeSnapMode {
    #[default]
    None,
    WholeFrames,
    SubFrame(u32),
    Seconds(f64),
}

impl TimeSnapMode {
    /// Zero subdivisions and invalid intervals leave the supplied time unchanged.
    pub fn snap(self, time_secs: f64, rate: FrameRate) -> f64 {
        let step = match self {
            Self::None | Self::SubFrame(0) => return time_secs,
            Self::WholeFrames => rate.fps().recip(),
            Self::SubFrame(parts) => rate.fps().recip() / f64::from(parts),
            Self::Seconds(step) => step,
        };
        snap_interval(time_secs, step)
    }
}

pub(crate) fn snap_interval(value: f64, step: f64) -> f64 {
    if !step.is_finite() || step <= 0.0 {
        return value;
    }
    let snapped = (value / step).round() * step;
    if snapped.is_finite() {
        snapped + 0.0
    } else {
        value
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum RulerLabel {
    #[default]
    Timecode,
    Frames,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RulerTick {
    pub time_secs: f64,
    pub screen_x: f64,
    pub frame: i64,
    pub major: bool,
    /// Only major ticks carry labels.
    pub label: SmolStr,
}

pub(crate) struct RulerMark {
    pub time_secs: f64,
    pub screen_x: f64,
    pub frame: i64,
    pub major: bool,
}

impl RulerMark {
    pub fn label(&self, rate: FrameRate, format: RulerLabel) -> SmolStr {
        if self.major {
            rate.label(self.frame, format)
        } else {
            SmolStr::default()
        }
    }
}

/// Both panes use surface-local logical pixels and the same horizontal origin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeAxisTransform {
    time_at_zero: f64,
    pixels_per_second: f64,
}

impl Default for TimeAxisTransform {
    fn default() -> Self {
        Self::new(0.0, 100.0)
    }
}

impl TimeAxisTransform {
    pub fn new(time_at_zero: f64, pixels_per_second: f64) -> Self {
        let zoom = if pixels_per_second.is_nan() {
            100.0
        } else {
            pixels_per_second
        };
        let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let origin = if time_at_zero.is_nan() {
            0.0
        } else {
            time_at_zero
        };
        Self {
            time_at_zero: clamp_origin(origin, zoom),
            pixels_per_second: zoom,
        }
    }

    pub fn pixels_per_second(self) -> f64 {
        self.pixels_per_second
    }

    pub fn time_to_screen(self, time_secs: f64) -> f64 {
        (time_secs - self.time_at_zero) * self.pixels_per_second
    }

    pub fn screen_to_time(self, screen_x: f64) -> f64 {
        self.time_at_zero + screen_x / self.pixels_per_second
    }

    /// Moves content by `pixels`, with positive values moving it to the right.
    pub fn pan_by(&mut self, pixels: f64) -> bool {
        if !pixels.is_finite() {
            return false;
        }
        let origin = self.time_at_zero - pixels / self.pixels_per_second;
        self.time_at_zero = clamp_origin(origin, self.pixels_per_second);
        true
    }

    /// Keeps the time under `pointer_x` fixed up to the numeric pan limit.
    pub fn zoom_at(&mut self, pointer_x: f64, factor: f64) -> bool {
        if !pointer_x.is_finite() || !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        let zoom = (self.pixels_per_second * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if zoom != self.pixels_per_second {
            let origin =
                self.time_at_zero + pointer_x * (self.pixels_per_second.recip() - zoom.recip());
            *self = Self::new(origin, zoom);
        }
        true
    }

    /// Fits into the supplied screen interval, respecting the zoom and numeric pan limits.
    /// A zero-duration range prefers the current zoom. Failure leaves the transform unchanged.
    pub fn fit(&mut self, time: TimeRange, screen: Range<f64>) -> bool {
        let Some(candidate) = fit_candidate(time, &screen, self.pixels_per_second) else {
            return false;
        };
        let fits = |axis: Self| {
            axis.time_to_screen(time.start) >= screen.start
                && axis.time_to_screen(time.end) <= screen.end
        };
        if fits(candidate) {
            *self = candidate;
            return true;
        }
        let rounding = (4.0
            * f64::EPSILON
            * candidate.pixels_per_second
            * time.start.abs().max(time.end.abs()))
        .max(4.0 * f64::EPSILON * screen.start.abs().max(screen.end.abs()));
        let padded = (screen.start + rounding)..(screen.end - rounding);
        let Some(candidate) =
            fit_candidate(time, &padded, self.pixels_per_second).filter(|&axis| fits(axis))
        else {
            return false;
        };
        *self = candidate;
        true
    }

    pub fn visible_time(self, screen: Range<f64>) -> Option<TimeRange> {
        TimeRange::new(
            self.screen_to_time(screen.start),
            self.screen_to_time(screen.end),
        )
    }

    pub fn ruler_ticks(
        self,
        screen: Range<f64>,
        rate: FrameRate,
        labels: RulerLabel,
    ) -> Vec<RulerTick> {
        self.ruler_marks(screen, rate)
            .map(|mark| RulerTick {
                time_secs: mark.time_secs,
                screen_x: mark.screen_x,
                frame: mark.frame,
                major: mark.major,
                label: mark.label(rate, labels),
            })
            .collect()
    }

    pub(crate) fn ruler_marks(
        self,
        screen: Range<f64>,
        rate: FrameRate,
    ) -> impl Iterator<Item = RulerMark> {
        let (left, right) = (screen.start, screen.end);
        let fps = rate.fps();
        self.visible_time(screen)
            .filter(|time| time.start < time.end)
            .and_then(|time| {
                let desired_pixels = 18.0_f64.max((right - left) / (MAX_RULER_TICKS - 2) as f64);
                let desired_frames = (desired_pixels / self.pixels_per_second * fps).max(1.0);
                let decade = 10.0_f64.powi(desired_frames.log10().floor() as i32);
                let frames_per_tick = [1.0, 2.0, 5.0, 10.0]
                    .map(|factor| factor * decade)
                    .into_iter()
                    .find(|&step| step.is_finite() && step >= desired_frames)?;
                let first = (time.start / (frames_per_tick / fps)).floor();
                Some((time.end, first, frames_per_tick))
            })
            .into_iter()
            .flat_map(move |(end, first, step)| {
                (0..MAX_RULER_TICKS)
                    .map(move |offset| {
                        let index = first + offset as f64;
                        let frame = index * step;
                        (index, frame, frame / fps + 0.0)
                    })
                    .take_while(move |&(index, _, time)| {
                        time.is_finite() && time <= end && index + 1.0 != index
                    })
                    .filter_map(move |(index, frame, time_secs)| {
                        let screen_x = self.time_to_screen(time_secs);
                        (frame >= i64::MIN as f64
                            && frame < i64::MAX as f64
                            && screen_x >= left
                            && screen_x <= right)
                            .then(|| RulerMark {
                                time_secs,
                                screen_x,
                                frame: frame as i64,
                                major: index.rem_euclid(5.0) == 0.0,
                            })
                    })
            })
    }
}

fn fit_candidate(
    time: TimeRange,
    screen: &Range<f64>,
    current_zoom: f64,
) -> Option<TimeAxisTransform> {
    let width = screen.end - screen.start;
    if !width.is_finite() || width <= 0.0 {
        return None;
    }
    let length = time.end - time.start;
    let mut min = MIN_ZOOM;
    let mut max = MAX_ZOOM.min(width / length);
    // Fitting both endpoints requires end - screen.end / zoom <= origin <= start - screen.start / zoom.
    // Intersect that interval with the allowed origins to bound the zoom.
    for (time, limit) in [
        (time.end, ORIGIN_PIXEL_LIMIT + screen.end),
        (-time.start, ORIGIN_PIXEL_LIMIT - screen.start),
    ] {
        if time > 0.0 {
            max = max.min(limit / time);
        } else if time < 0.0 {
            min = min.max(limit / time);
        } else if limit < 0.0 {
            return None;
        }
    }
    if min > max {
        return None;
    }
    let preferred = if length == 0.0 { current_zoom } else { max };
    let zoom = preferred.clamp(min, max);
    let origin = time.start.midpoint(time.end) - screen.start.midpoint(screen.end) / zoom;
    Some(TimeAxisTransform::new(origin, zoom))
}

fn clamp_origin(origin: f64, zoom: f64) -> f64 {
    // Retain subpixel resolution at the horizontal origin even at maximum zoom.
    let limit = ORIGIN_PIXEL_LIMIT / zoom;
    origin.clamp(-limit, limit)
}
