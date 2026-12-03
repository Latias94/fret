use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    num::NonZeroUsize,
    time::Duration,
};

use fret_canvas::{CanvasCmd, Painter2D, Stroke};
use fret_render::Rect;

/// Stages use fixed identifiers so they can be shared across CPU and GPU samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TimingStage {
    Input,
    Bindings,
    Layout,
    Paint,
    Upload,
    Render,
    Present,
    Custom(u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TimingDevice {
    Cpu,
    Gpu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimingSeries {
    pub stage: TimingStage,
    pub device: TimingDevice,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StageTiming {
    pub cpu: Option<Duration>,
    pub gpu: Option<Duration>,
}

impl StageTiming {
    fn duration(self, device: TimingDevice) -> Option<Duration> {
        match device {
            TimingDevice::Cpu => self.cpu,
            TimingDevice::Gpu => self.gpu,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameTiming {
    /// Host frame ordinal. Subsequent samples for the same frame can fill in GPU timings.
    pub frame: u64,
    pub stages: BTreeMap<TimingStage, StageTiming>,
}

#[derive(Debug)]
pub struct PerfHistory {
    capacity: NonZeroUsize,
    frames: VecDeque<FrameTiming>,
}

impl PerfHistory {
    pub(crate) fn new(capacity: NonZeroUsize) -> Self {
        Self {
            capacity,
            frames: VecDeque::new(),
        }
    }

    /// Merges late timings for resident frames. New frames evict the oldest frame ordinal.
    pub fn record(&mut self, frame: FrameTiming) {
        match self
            .frames
            .binary_search_by_key(&frame.frame, |sample| sample.frame)
        {
            Ok(index) => {
                let stages = &mut self.frames[index].stages;
                for (stage, update) in frame.stages {
                    let previous = stages.entry(stage).or_default();
                    previous.cpu = update.cpu.or(previous.cpu);
                    previous.gpu = update.gpu.or(previous.gpu);
                }
            }
            Err(0) if self.frames.len() == self.capacity.get() => {}
            Err(index) => {
                self.frames.insert(index, frame);
                if self.frames.len() > self.capacity.get() {
                    self.frames.pop_front();
                }
            }
        }
    }

    pub fn frames(&self) -> impl ExactSizeIterator<Item = &FrameTiming> + DoubleEndedIterator {
        self.frames.iter()
    }

    pub fn is_available(&self) -> bool {
        self.frames.iter().any(|frame| {
            frame
                .stages
                .values()
                .any(|stage| stage.cpu.is_some() || stage.gpu.is_some())
        })
    }

    pub fn series(&self) -> BTreeSet<TimingSeries> {
        self.frames
            .iter()
            .flat_map(|frame| frame.stages.iter())
            .flat_map(|(&stage, timing)| {
                [TimingDevice::Cpu, TimingDevice::Gpu]
                    .into_iter()
                    .filter_map(move |device| {
                        timing
                            .duration(device)
                            .map(|_| TimingSeries { stage, device })
                    })
            })
            .collect()
    }

    pub fn latest(&self, series: TimingSeries) -> Option<Duration> {
        self.frames
            .iter()
            .rev()
            .find_map(|frame| duration(frame, series))
    }

    /// Appends one series in logical pixels. A missing sample breaks the line.
    pub fn paint_sparkline(
        &self,
        series: TimingSeries,
        rect: Rect,
        stroke: Stroke,
        painter: &mut Painter2D,
    ) -> bool {
        if !super::valid_rect(rect)
            || !stroke.width.is_finite()
            || stroke.width <= 0.0
            || stroke.color.a <= 0.0
        {
            return false;
        }
        let Some(max) = self
            .frames
            .iter()
            .filter_map(|frame| duration(frame, series))
            .max()
        else {
            return false;
        };
        let scale = max.as_secs_f64().max(f64::MIN_POSITIVE);
        let [Some(first), Some(last)] = [self.frames.front(), self.frames.back()] else {
            return false;
        };
        let interval = last.frame - first.frame;
        let mut points = Vec::new();
        let mut previous = None;
        for frame in &self.frames {
            if previous.is_some_and(|previous| frame.frame != previous + 1) {
                paint_run(&mut points, stroke, painter);
            }
            previous = Some(frame.frame);
            let Some(value) = duration(frame, series) else {
                paint_run(&mut points, stroke, painter);
                continue;
            };
            let x = if interval == 0 {
                0.5
            } else {
                (frame.frame - first.frame) as f64 / interval as f64
            };
            let y = value.as_secs_f64() / scale;
            let inset = (stroke.width * 0.5).min(rect.width.min(rect.height) * 0.5);
            points.push([
                rect.x + inset + (rect.width - 2.0 * inset) * x as f32,
                rect.y + inset + (rect.height - 2.0 * inset) * (1.0 - y as f32),
            ]);
        }
        paint_run(&mut points, stroke, painter);
        true
    }
}

fn duration(frame: &FrameTiming, series: TimingSeries) -> Option<Duration> {
    frame.stages.get(&series.stage)?.duration(series.device)
}

fn paint_run(points: &mut Vec<[f32; 2]>, stroke: Stroke, painter: &mut Painter2D) {
    match points.as_slice() {
        [] => return,
        &[center] => painter.push(CanvasCmd::Circle {
            center,
            radius: stroke.width * 0.5,
            fill_color: stroke.color,
            stroke: None,
        }),
        _ => painter.push(CanvasCmd::Polyline {
            points: std::mem::take(points),
            stroke_width: stroke.width,
            color: stroke.color,
            closed: false,
        }),
    }
    points.clear();
}
