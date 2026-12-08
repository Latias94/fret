use std::{
    io::{self, Write},
    sync::{Arc, Mutex, PoisonError},
};

use fret_core::{
    UiTree,
    observe::{CoreFrameStats, UiObserver},
    text::TextLayoutCache,
};
use fret_tooling::oracle::{OracleVerdict, presents_public_text};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub(super) struct Metrics {
    pub(super) fs_simple_ratio: Option<f64>,
    pub(super) glyph_descender_self_clip: Option<OracleVerdict>,
    warmed_frame_allocs: Option<u64>,
    warmed_frame_allocs_status: &'static str,
    /// Instance storage and public atlas uploads reported by a repeated GPU prepare.
    pub(super) warmed_upload_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) gpu_adapter: Option<GpuAdapter>,
    work_counts: Vec<WorkStep>,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            fs_simple_ratio: None,
            glyph_descender_self_clip: None,
            // An allocation count requires an instrumented global allocator.
            warmed_frame_allocs: None,
            warmed_frame_allocs_status: "unsupported",
            warmed_upload_bytes: None,
            gpu_adapter: None,
            work_counts: Vec::new(),
        }
    }
}

impl Metrics {
    pub(super) fn push_work(&mut self, stage: WorkStage, counts: WorkCounts) {
        self.work_counts.push(WorkStep {
            step: self.work_counts.len() + 1,
            stage,
            counts,
        });
    }

    pub(super) fn write_trace(&self, out: &mut impl Write) -> io::Result<()> {
        for step in &self.work_counts {
            write!(out, "work ")?;
            serde_json::to_writer(&mut *out, step)?;
            writeln!(out)?;
        }
        writeln!(
            out,
            "warmed_frame_allocs={} warmed_upload_bytes={}",
            self.warmed_frame_allocs
                .map_or_else(|| self.warmed_frame_allocs_status.into(), |v| v.to_string(),),
            self.warmed_upload_bytes
                .map_or_else(|| "unmeasured".into(), |v| v.to_string()),
        )
    }
}

#[derive(Debug, Serialize)]
pub(super) struct GpuAdapter {
    pub(super) name: String,
    pub(super) backend: String,
    pub(super) device_type: String,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum WorkStage {
    Resting,
    Focus,
    Interaction,
    Rasterize,
    #[cfg(feature = "gpu")]
    WarmedRasterize,
}

#[derive(Debug, Serialize)]
struct WorkStep {
    step: usize,
    stage: WorkStage,
    counts: WorkCounts,
}

/// Deltas of one presented runtime frame or one raster step. `None` means a
/// counter is unavailable for that stage, backend, or privacy scope.
#[derive(Debug, Default, Serialize)]
pub(super) struct WorkCounts {
    // The public mount-group/surface API does not return these counts.
    pub(super) bindings_evaluated: Option<usize>,
    pub(super) style_recomputes: Option<usize>,
    pub(super) layout_passes: Option<usize>,
    pub(super) text_shapes: Option<usize>,
    pub(super) paint_extractions: Option<usize>,
    pub(super) draw_cmds: Option<usize>,
    pub(super) draw_calls: Option<u32>,
    pub(super) cpu_draw_commands: Option<usize>,
    pub(super) uploaded_bytes: Option<u64>,
    pub(super) warm_heap_allocs: Option<u64>,
}

#[derive(Default)]
struct FrameObserver(Mutex<Option<CoreFrameStats>>);

impl UiObserver for FrameObserver {
    fn on_frame(&self, stats: CoreFrameStats) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(stats);
    }
}

pub(super) struct FrameWork {
    observer: Arc<FrameObserver>,
    frames: Vec<WorkCounts>,
}

impl FrameWork {
    pub(super) fn start(tree: &mut UiTree, text: &mut TextLayoutCache) -> Self {
        let observer = Arc::new(FrameObserver::default());
        tree.set_observer(Some(observer.clone()));
        text.track_reshapes(4096);
        Self {
            observer,
            frames: Vec::new(),
        }
    }

    pub(super) fn begin_frame(&self, text: &mut TextLayoutCache) {
        // QA extraction and accessibility can touch the text cache between runtime steps.
        let _ = text.drain_reshapes();
    }

    pub(super) fn end_frame(&mut self, tree: &UiTree, text: &mut TextLayoutCache, repainted: bool) {
        let frame = self
            .observer
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let (shapes, overflowed) = text.drain_reshapes();
        // Core zeros the draw fingerprint after private paint has been possible, including
        // when a secret node was removed while the old draw list can still be reused.
        let public = frame.filter(|stats| stats.draw_list_fingerprint != 0);
        let text_shapes = (public.is_some() && !overflowed).then(|| {
            shapes
                .filter(|&(surface, node)| surface == tree.id() && presents_public_text(tree, node))
                .count()
        });
        self.frames.push(WorkCounts {
            layout_passes: frame.map(|stats| stats.layout_passes),
            text_shapes,
            paint_extractions: public.map(|_| usize::from(repainted)),
            draw_cmds: public.map(|stats| if repainted { stats.draw_commands } else { 0 }),
            ..WorkCounts::default()
        });
    }

    pub(super) fn flush(&mut self, metrics: &mut Metrics, stage: WorkStage) {
        for counts in self.frames.drain(..) {
            metrics.push_work(stage, counts);
        }
    }
}
