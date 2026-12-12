use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    num::NonZeroUsize,
    sync::OnceLock,
    time::Duration,
};

use fret_canvas::{CanvasCmd, Painter2D, Stroke};
use fret_render::Rect;

mod attribution;
mod latency;
pub use attribution::{FastPathAttribution, RendererPrepareFallback};
pub use latency::LatencyHistogram;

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

impl TimingStage {
    const BUILT_IN: [Self; 7] = [
        Self::Input,
        Self::Bindings,
        Self::Layout,
        Self::Paint,
        Self::Upload,
        Self::Render,
        Self::Present,
    ];

    fn index(self) -> Option<usize> {
        match self {
            Self::Input => Some(0),
            Self::Bindings => Some(1),
            Self::Layout => Some(2),
            Self::Paint => Some(3),
            Self::Upload => Some(4),
            Self::Render => Some(5),
            Self::Present => Some(6),
            Self::Custom(_) => None,
        }
    }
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

    fn merge(&mut self, update: Self) {
        self.cpu = update.cpu.or(self.cpu);
        self.gpu = update.gpu.or(self.gpu);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameTiming {
    /// Host frame ordinal. Subsequent samples for the same frame can fill in GPU timings.
    pub frame: u64,
    pub stages: BTreeMap<TimingStage, StageTiming>,
}

const CUSTOM_SLOTS: usize = 4;

#[derive(Debug, Default)]
struct InlineFrame {
    frame: u64,
    present: u8,
    builtin: [StageTiming; TimingStage::BUILT_IN.len()],
    custom: [Option<(u16, StageTiming)>; CUSTOM_SLOTS],
    legacy_extra: BTreeMap<u16, StageTiming>,
    view: OnceLock<FrameTiming>,
}

impl InlineFrame {
    fn update(&mut self, stage: TimingStage, timing: StageTiming, legacy: bool) {
        let target = if let TimingStage::Custom(id) = stage {
            if let Some((_, existing)) =
                self.custom.iter_mut().flatten().find(|(key, _)| *key == id)
            {
                existing
            } else if let Some(empty) = self.custom.iter_mut().find(|slot| slot.is_none()) {
                &mut empty.insert((id, StageTiming::default())).1
            } else if legacy {
                self.legacy_extra.entry(id).or_default()
            } else if let Some(existing) = self.legacy_extra.get_mut(&id) {
                existing
            } else {
                return;
            }
        } else if let Some(index) = stage.index() {
            self.present |= 1 << index;
            &mut self.builtin[index]
        } else {
            return;
        };
        target.merge(timing);
    }

    fn stages(&self) -> impl Iterator<Item = (TimingStage, StageTiming)> + '_ {
        TimingStage::BUILT_IN
            .into_iter()
            .zip(self.builtin)
            .enumerate()
            .filter_map(|(index, stage)| (self.present & (1 << index) != 0).then_some(stage))
            .chain(
                self.custom
                    .iter()
                    .flatten()
                    .copied()
                    .chain(self.legacy_extra.iter().map(|(&id, &timing)| (id, timing)))
                    .map(|(id, timing)| (TimingStage::Custom(id), timing)),
            )
    }

    fn duration(&self, series: TimingSeries) -> Option<Duration> {
        match series.stage {
            TimingStage::Custom(id) => self
                .custom
                .iter()
                .flatten()
                .find_map(|&(key, timing)| (key == id).then_some(timing))
                .or_else(|| self.legacy_extra.get(&id).copied())?,
            stage => self.builtin[stage.index()?],
        }
        .duration(series.device)
    }

    fn view(&self) -> &FrameTiming {
        self.view.get_or_init(|| FrameTiming {
            frame: self.frame,
            stages: self.stages().collect(),
        })
    }
}

/// A bounded history ordered by host frame ordinal.
#[derive(Debug)]
pub struct PerfHistory {
    capacity: NonZeroUsize,
    frames: VecDeque<InlineFrame>,
    attribution: FastPathAttribution,
}

impl PerfHistory {
    /// Reserves the recording ring up front.
    pub fn new(capacity: NonZeroUsize) -> Self {
        Self {
            capacity,
            frames: VecDeque::with_capacity(capacity.get()),
            attribution: FastPathAttribution::default(),
        }
    }

    /// Merges late timings for resident frames. New frames evict the oldest frame ordinal.
    pub fn record(&mut self, frame: FrameTiming) {
        if let Some(slot) = self.frame_slot(frame.frame) {
            for (stage, timing) in frame.stages {
                slot.update(stage, timing, true);
            }
        }
    }

    /// Records a sample without allocating. Each frame has four inline custom stage slots;
    /// additional previously unseen custom stages are ignored. Built-in stages are never dropped
    /// for lack of slots. Use [`Self::record`] to store more custom stages on the cold path.
    pub fn record_stage(
        &mut self,
        frame: u64,
        stage: TimingStage,
        device: TimingDevice,
        duration: Duration,
    ) {
        let mut timing = StageTiming::default();
        match device {
            TimingDevice::Cpu => timing.cpu = Some(duration),
            TimingDevice::Gpu => timing.gpu = Some(duration),
        }
        self.record_stages(frame, &[(stage, timing)]);
    }

    /// Merges a batch without allocating, with the same custom-stage limit as
    /// [`Self::record_stage`]. A missing duration does not overwrite an existing sample.
    pub fn record_stages(&mut self, frame: u64, stages: &[(TimingStage, StageTiming)]) {
        if let Some(slot) = self.frame_slot(frame) {
            for &(stage, timing) in stages {
                slot.update(stage, timing, false);
            }
        }
    }

    fn frame_slot(&mut self, frame: u64) -> Option<&mut InlineFrame> {
        let index = if self.frames.back().is_some_and(|last| last.frame == frame) {
            Ok(self.frames.len() - 1)
        } else if self.frames.back().is_none_or(|last| last.frame < frame) {
            Err(self.frames.len())
        } else {
            self.frames
                .binary_search_by_key(&frame, |sample| sample.frame)
        };
        match index {
            Ok(index) => {
                let slot = &mut self.frames[index];
                slot.view.take();
                Some(slot)
            }
            Err(0) if self.frames.len() == self.capacity.get() => None,
            Err(mut index) => {
                if self.frames.len() == self.capacity.get() {
                    self.frames.pop_front();
                    index -= 1;
                }
                self.frames.insert(
                    index,
                    InlineFrame {
                        frame,
                        ..InlineFrame::default()
                    },
                );
                self.frames.get_mut(index)
            }
        }
    }

    /// Iterates compatibility snapshots, materializing a map only for frames actually read.
    pub fn frames(&self) -> impl ExactSizeIterator<Item = &FrameTiming> + DoubleEndedIterator {
        self.frames.iter().map(InlineFrame::view)
    }

    /// Returns the newest resident frame ordinal without constructing a snapshot.
    pub fn latest_frame(&self) -> Option<u64> {
        self.frames.back().map(|frame| frame.frame)
    }

    /// Returns session-wide fast-path counters, independent of timing sample eviction.
    pub fn attribution(&self) -> &FastPathAttribution {
        &self.attribution
    }

    /// Borrows the tap for recording actual fast-path outcomes alongside timings.
    pub fn attribution_mut(&mut self) -> &mut FastPathAttribution {
        &mut self.attribution
    }

    pub fn is_available(&self) -> bool {
        self.frames
            .iter()
            .flat_map(InlineFrame::stages)
            .any(|(_, stage)| stage.cpu.is_some() || stage.gpu.is_some())
    }

    pub fn series(&self) -> BTreeSet<TimingSeries> {
        self.frames
            .iter()
            .flat_map(InlineFrame::stages)
            .flat_map(|(stage, timing)| {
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
            .find_map(|frame| frame.duration(series))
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
            .filter_map(|frame| frame.duration(series))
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
            let Some(value) = frame.duration(series) else {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_late_gpu_samples_and_keeps_newest_ordinals_without_growing() {
        let mut history = PerfHistory::new(NonZeroUsize::new(3).unwrap());
        let sample = |micros| Some(Duration::from_micros(micros));
        for frame in [5, 6, 8] {
            history.record_stage(
                frame,
                TimingStage::Paint,
                TimingDevice::Cpu,
                sample(frame).unwrap(),
            );
        }
        assert_eq!(
            history.frames().next().unwrap().stages[&TimingStage::Paint].gpu,
            None
        );
        history.record_stage(
            5,
            TimingStage::Paint,
            TimingDevice::Gpu,
            sample(50).unwrap(),
        );
        assert_eq!(
            history.frames().next().unwrap().stages[&TimingStage::Paint],
            StageTiming {
                cpu: sample(5),
                gpu: sample(50)
            }
        );
        let before = history.frames.capacity();
        for frame in [1, 7, 9] {
            history.record_stages(
                frame,
                &[(
                    TimingStage::Render,
                    StageTiming {
                        cpu: sample(7),
                        gpu: None,
                    },
                )],
            );
        }
        assert_eq!(
            history
                .frames()
                .map(|frame| frame.frame)
                .collect::<Vec<_>>(),
            [7, 8, 9]
        );
        assert_eq!(history.latest_frame(), Some(9));
        assert_eq!(history.frames.capacity(), before);
        for frame in 10..5000 {
            history.record_stage(frame, TimingStage::Paint, TimingDevice::Cpu, Duration::ZERO);
            history.record_stage(
                frame - 1,
                TimingStage::Render,
                TimingDevice::Gpu,
                Duration::ZERO,
            );
        }
        assert_eq!(history.frames.capacity(), before);
        assert!(
            history
                .frames
                .iter()
                .all(|slot| slot.view.get().is_none() && slot.legacy_extra.is_empty())
        );
    }

    #[test]
    fn legacy_snapshots_keep_all_custom_stages_but_hot_recording_is_bounded() {
        let mut history = PerfHistory::new(NonZeroUsize::MIN);
        for id in 0..10 {
            history.record_stage(
                1,
                TimingStage::Custom(id),
                TimingDevice::Cpu,
                Duration::ZERO,
            );
        }
        assert_eq!(history.series().len(), CUSTOM_SLOTS);
        let stages = (0..10)
            .map(|id| (TimingStage::Custom(id), StageTiming::default()))
            .collect();
        history.record(FrameTiming { frame: 2, stages });
        assert!(!history.is_available());
        assert_eq!(history.frames().next().unwrap().stages.len(), 10);
        history.record_stage(2, TimingStage::Custom(9), TimingDevice::Gpu, Duration::ZERO);
        assert_eq!(
            history.latest(TimingSeries {
                stage: TimingStage::Custom(9),
                device: TimingDevice::Gpu
            }),
            Some(Duration::ZERO)
        );
        assert_eq!(history.series().len(), 1);
    }
}
