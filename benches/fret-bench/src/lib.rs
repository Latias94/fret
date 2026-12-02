//! Sampling common to each isolated benchmark executable.

use serde::Serialize;
use std::{env, time::Instant};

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
    ms: f64,
    gpu: Option<Gpu>,
}

#[derive(Debug, Serialize)]
pub struct Report {
    id: &'static str,
    scope: &'static str,
    #[serde(flatten)]
    result: Outcome,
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
    Skipped { reason: &'static str },
}

#[derive(Debug, Serialize)]
struct Statistics {
    samples: usize,
    median_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    median_allocations: u64,
    max_allocations: u64,
    gpu_max: Option<Gpu>,
    rss_bytes: Option<usize>,
}

impl Report {
    pub fn skip(id: &'static str, reason: &'static str) -> Self {
        Self {
            id,
            scope: "skipped",
            result: Outcome::Skipped { reason },
            #[cfg(feature = "fret")]
            resize_probes: None,
        }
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
    }
}

pub fn sample<F>(id: &'static str, scope: &'static str, mut frame: F) -> Report
where
    F: FnMut(usize) -> Measurement,
{
    let warmup = warmup();
    let samples = count("FRET_BENCH_SAMPLES", 128);
    assert!(samples > 0, "at least one sample is required");
    for index in 0..warmup {
        frame(index);
    }
    let mut ms = Vec::with_capacity(samples);
    let mut allocations = Vec::with_capacity(samples);
    let mut gpu_max: Option<Gpu> = None;
    for index in warmup..warmup + samples {
        let measurement = frame(index);
        ms.push(measurement.ms);
        allocations.push(measurement.allocations);
        if let Some(gpu) = measurement.gpu {
            let max = gpu_max.get_or_insert(gpu);
            max.draw_calls = max.draw_calls.max(gpu.draw_calls);
            max.instance_upload_bytes = max.instance_upload_bytes.max(gpu.instance_upload_bytes);
            max.uploaded_bytes = max.uploaded_bytes.max(gpu.uploaded_bytes);
        }
    }
    ms.sort_unstable_by(f64::total_cmp);
    allocations.sort_unstable();
    let rank = |percent: usize| (samples * percent).div_ceil(100) - 1;
    Report {
        id,
        scope,
        result: Outcome::Measured(Statistics {
            samples,
            median_ms: ms[rank(50)],
            p95_ms: ms[rank(95)],
            p99_ms: ms[rank(99)],
            median_allocations: allocations[rank(50)],
            max_allocations: allocations[samples - 1],
            gpu_max,
            rss_bytes: memory_stats::memory_stats().map(|stats| stats.physical_mem),
        }),
        #[cfg(feature = "fret")]
        resize_probes: None,
    }
}

pub fn print_reports(framework: &str, reports: &[Report]) {
    println!(
        "{}",
        serde_json::json!({"framework": framework, "build_revision": BUILD_REVISION, "workloads": reports})
    );
}
