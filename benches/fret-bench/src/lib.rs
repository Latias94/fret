//! Sampling common to each isolated benchmark executable.

#![forbid(unsafe_code)]

use serde::Serialize;
use std::{
    env, thread,
    time::{Duration, Instant},
};

#[cfg(any(feature = "fret", feature = "egui"))]
pub mod accessibility;
pub mod fixtures;
#[cfg(feature = "fret")]
pub mod fret_support;

pub const BUILD_REVISION: u32 = 0;
pub const WORKLOADS: [&str; 7] = ["B1", "B2", "B3", "B4", "B5", "B6", "B7"];
pub const B4_X_STEP: f64 = 37.0;
pub const B4_Y_STEP: f64 = 29.0;
pub const B5_WIDTHS: [u32; 2] = [960, 992];
pub const B6_DIAMONDS: usize = 333;
pub const B6_SEEDS: [i32; 2] = [1, 0];

/// Starts one step from the origin and reverses direction at each end.
pub fn scroll_offset(frame: usize, step: f64, limit: f64) -> f64 {
    let phase = ((frame + 1) as f64 * step) % (2.0 * limit);
    limit - (phase - limit).abs()
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Gpu {
    pub draw_calls: u32,
    pub instance_upload_bytes: u64,
    /// Sum of instance and atlas upload bytes reported by the renderer.
    pub uploaded_bytes: u64,
}

#[derive(Debug)]
pub struct Measurement {
    pub allocations: u64,
    bytes: u64,
    ms: f64,
    gpu: Option<Gpu>,
}

impl Measurement {
    pub fn elapsed_ms(&self) -> f64 {
        self.ms
    }
}

#[derive(Debug, Serialize)]
pub struct Report {
    id: &'static str,
    scope: &'static str,
    #[serde(flatten)]
    result: Outcome,
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    details: serde_json::Value,
    #[cfg(feature = "fret")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resize_probes: Option<[ResizeProbe; 2]>,
}

#[cfg(feature = "fret")]
#[derive(Debug, Default, Serialize)]
pub struct ResizeProbe {
    pub phase: &'static str,
    pub leaf_measurements: usize,
    pub glyph_cache_hits: usize,
    pub glyph_cache_queries: usize,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum Outcome {
    Measured(Statistics),
    Skipped { reason: String },
}

#[derive(Debug, Serialize)]
struct Statistics {
    samples: usize,
    median_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    p999_ms: f64,
    max_ms: f64,
    window_seconds: f64,
    median_allocations: u64,
    max_allocations: u64,
    median_allocated_bytes: u64,
    max_allocated_bytes: u64,
    gpu_max: Option<Gpu>,
    rss_bytes: Option<usize>,
}

impl Report {
    pub fn skip(id: &'static str, reason: impl Into<String>) -> Self {
        Self {
            id,
            scope: "skipped",
            result: Outcome::Skipped {
                reason: reason.into(),
            },
            details: serde_json::Value::Null,
            #[cfg(feature = "fret")]
            resize_probes: None,
        }
    }

    pub fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = details;
        self
    }
}

pub fn wanted(id: &str) -> bool {
    env::var("FRET_BENCH_WORKLOAD")
        .ok()
        .is_none_or(|wanted| wanted == id)
}

fn count(name: &str, default: usize) -> usize {
    env::var(name).map_or(default, |value| value.parse().expect("valid frame count"))
}

pub fn warmup() -> usize {
    count("FRET_BENCH_WARMUP", 16)
}

pub fn samples() -> usize {
    samples_or(128)
}

pub fn samples_or(default: usize) -> usize {
    count("FRET_BENCH_SAMPLES", default)
}

pub fn quantile(values: &mut [f64], per_thousand: usize) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable_by(f64::total_cmp);
    Some(values[(values.len() * per_thousand).div_ceil(1000) - 1])
}

pub fn measure(frame: impl FnOnce() -> Option<Gpu>) -> Measurement {
    let mut gpu = None;
    let mut ms = 0.0;
    let allocation = allocation_counter::measure(|| {
        let start = Instant::now();
        gpu = frame();
        ms = start.elapsed().as_secs_f64() * 1_000.0;
    });
    Measurement {
        ms,
        gpu,
        allocations: allocation.count_total,
        bytes: allocation.bytes_total,
    }
}

pub fn sample<F>(id: &'static str, scope: &'static str, frame: F) -> Report
where
    F: FnMut(usize) -> Measurement,
{
    sample_with(id, scope, warmup(), samples(), frame)
}

pub fn sample_with(
    id: &'static str,
    scope: &'static str,
    warmup: usize,
    samples: usize,
    mut frame: impl FnMut(usize) -> Measurement,
) -> Report {
    assert!(samples > 0, "at least one sample is required");
    for index in 0..warmup {
        frame(index);
    }
    let mut ms = Vec::with_capacity(samples);
    let mut allocations = Vec::with_capacity(samples);
    let mut bytes = Vec::with_capacity(samples);
    let mut gpu_max: Option<Gpu> = None;
    let start = Instant::now();
    for index in warmup..warmup + samples {
        let measurement = frame(index);
        ms.push(measurement.ms);
        allocations.push(measurement.allocations);
        bytes.push(measurement.bytes);
        if let Some(gpu) = measurement.gpu {
            let max = gpu_max.get_or_insert(gpu);
            max.draw_calls = max.draw_calls.max(gpu.draw_calls);
            max.instance_upload_bytes = max.instance_upload_bytes.max(gpu.instance_upload_bytes);
            max.uploaded_bytes = max.uploaded_bytes.max(gpu.uploaded_bytes);
        }
    }
    let window_seconds = start.elapsed().as_secs_f64();
    ms.sort_unstable_by(f64::total_cmp);
    allocations.sort_unstable();
    bytes.sort_unstable();
    let rank = |per_thousand: usize| (samples * per_thousand).div_ceil(1000) - 1;
    Report {
        id,
        scope,
        result: Outcome::Measured(Statistics {
            samples,
            median_ms: ms[rank(500)],
            p95_ms: ms[rank(950)],
            p99_ms: ms[rank(990)],
            p999_ms: ms[rank(999)],
            max_ms: ms[samples - 1],
            window_seconds,
            median_allocations: allocations[rank(500)],
            max_allocations: allocations[samples - 1],
            median_allocated_bytes: bytes[rank(500)],
            max_allocated_bytes: bytes[samples - 1],
            gpu_max,
            rss_bytes: memory_stats::memory_stats().map(|stats| stats.physical_mem),
        }),
        details: serde_json::Value::Null,
        #[cfg(feature = "fret")]
        resize_probes: None,
    }
}

#[derive(Debug)]
pub struct FramePacer {
    hz: u32,
    start: Option<Instant>,
    missed: usize,
    worst_lateness: Duration,
}

impl FramePacer {
    pub fn new(hz: u32) -> Self {
        Self {
            hz,
            start: None,
            missed: 0,
            worst_lateness: Duration::ZERO,
        }
    }

    pub fn dt(&self) -> Duration {
        self.offset(1)
    }

    fn offset(&self, frame: usize) -> Duration {
        Duration::from_secs_f64(frame as f64 / f64::from(self.hz))
    }

    pub fn start_frame(&mut self, index: usize) -> Option<Instant> {
        let frame = index.checked_sub(warmup())?;
        let start = *self.start.get_or_insert_with(Instant::now);
        thread::sleep((start + self.offset(frame)).saturating_duration_since(Instant::now()));
        Some(start + self.offset(frame + 1))
    }

    pub fn finish_frame(&mut self, deadline: Option<Instant>) {
        if let Some(deadline) = deadline
            && let Some(lateness) = Instant::now().checked_duration_since(deadline)
        {
            self.missed += 1;
            self.worst_lateness = self.worst_lateness.max(lateness);
        }
    }

    pub fn receipt(&self) -> serde_json::Value {
        serde_json::json!({
            "target_hz": self.hz,
            "missed_deadlines": self.missed,
            "worst_lateness_ms": self.worst_lateness.as_secs_f64() * 1000.0,
        })
    }
}

pub fn print_reports(framework: &str, reports: &[Report]) {
    println!(
        "{}",
        serde_json::json!({"framework": framework, "build_revision": BUILD_REVISION, "debug_assertions": cfg!(debug_assertions), "workloads": reports})
    );
}
