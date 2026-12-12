use fret_core::paint::{
    FullDamageReason, PaintDamagePath, PaintExtractionStats, ScrollPaintFallback, ScrollPaintPath,
    SubtreeMissReason,
};

/// A renderer's reported reason for not reusing its prepared frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RendererPrepareFallback {
    /// There is no previously prepared frame.
    FirstFrame,
    /// The draw list or the indexed paint rows changed.
    DrawListChanged,
    /// The font namespace or database changed.
    FontScopeChanged,
    /// A target, surface, or submission queue changed.
    TargetChanged,
    /// The atlas or another referenced renderer resource changed.
    ResourceChanged,
    /// Glyphs could not be resolved or made resident in the previous prepare.
    GlyphsPending,
    /// The overscanned command slots did not match.
    ScrollStreamChanged,
    /// A previous staging or layer submission was not acknowledged.
    SubmissionUnconfirmed,
    /// The backend does not support reuse for this draw stream or configuration.
    UnsupportedFeature,
}

impl RendererPrepareFallback {
    /// Reasons in counter order.
    pub const ALL: [Self; 9] = [
        Self::FirstFrame,
        Self::DrawListChanged,
        Self::FontScopeChanged,
        Self::TargetChanged,
        Self::ResourceChanged,
        Self::GlyphsPending,
        Self::ScrollStreamChanged,
        Self::SubmissionUnconfirmed,
        Self::UnsupportedFeature,
    ];
}

/// Allocation-free session counters for successful fast paths and their degradation reasons.
/// Backend outcomes are reported by the caller, not inferred from upload sizes or timings.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FastPathAttribution {
    /// Number of reused subtree slices.
    pub subtree_hits: u64,
    /// Frames reusing an overscanned draw stream.
    pub scroll_hits: u64,
    /// Frames building a new overscanned draw stream.
    pub scroll_rebuilds: u64,
    /// Frames falling back to ordinary visible extraction after requesting scroll paint.
    pub scroll_visible: u64,
    /// Frames with bounded or empty incremental damage.
    pub damage_incremental: u64,
    /// Frames whose renderer reused prepared content.
    pub renderer_prepare_hits: u64,
    paint_sampled: bool,
    renderer_prepare_sampled: bool,
    subtree_misses: [u64; SubtreeMissReason::ALL.len()],
    scroll_fallbacks: [u64; ScrollPaintFallback::ALL.len()],
    damage_full: [u64; FullDamageReason::ALL.len()],
    renderer_prepare_fallbacks: [u64; RendererPrepareFallback::ALL.len()],
}

impl FastPathAttribution {
    /// Accumulates the outcomes from one extraction.
    pub fn record_paint(&mut self, stats: PaintExtractionStats) {
        self.paint_sampled = true;
        self.subtree_hits = self
            .subtree_hits
            .saturating_add(u64::from(stats.subtree_hits));
        for reason in SubtreeMissReason::ALL {
            let count = &mut self.subtree_misses[reason as usize];
            *count = count.saturating_add(u64::from(stats.subtree_misses(reason)));
        }
        match stats.scroll {
            ScrollPaintPath::NotRequested => {}
            ScrollPaintPath::Hit => increment(&mut self.scroll_hits),
            ScrollPaintPath::Rebuilt(reason) => {
                increment(&mut self.scroll_rebuilds);
                increment(&mut self.scroll_fallbacks[reason as usize]);
            }
            ScrollPaintPath::Visible(reason) => {
                increment(&mut self.scroll_visible);
                increment(&mut self.scroll_fallbacks[reason as usize]);
            }
        }
        match stats.damage {
            PaintDamagePath::Untracked => {}
            PaintDamagePath::Incremental => increment(&mut self.damage_incremental),
            PaintDamagePath::Full(reason) => increment(&mut self.damage_full[reason as usize]),
        }
    }

    /// Records a renderer prepare outcome. `Ok(())` denotes reuse, not simply success.
    pub fn record_renderer_prepare(&mut self, outcome: Result<(), RendererPrepareFallback>) {
        self.renderer_prepare_sampled = true;
        match outcome {
            Ok(()) => increment(&mut self.renderer_prepare_hits),
            Err(reason) => increment(&mut self.renderer_prepare_fallbacks[reason as usize]),
        }
    }

    /// Whether the caller has reported any paint extraction outcomes.
    pub fn paint_sampled(&self) -> bool {
        self.paint_sampled
    }

    /// Whether the caller has reported any renderer prepare outcomes.
    pub fn renderer_prepare_sampled(&self) -> bool {
        self.renderer_prepare_sampled
    }

    /// Number of subtree misses with this reason.
    pub fn subtree_misses(&self, reason: SubtreeMissReason) -> u64 {
        self.subtree_misses[reason as usize]
    }

    /// Number of scroll rebuilds or visible fallbacks with this reason.
    pub fn scroll_fallbacks(&self, reason: ScrollPaintFallback) -> u64 {
        self.scroll_fallbacks[reason as usize]
    }

    /// Number of full-damage frames with this reason.
    pub fn damage_full(&self, reason: FullDamageReason) -> u64 {
        self.damage_full[reason as usize]
    }

    /// Number of renderer prepare misses with this reason.
    pub fn renderer_prepare_fallbacks(&self, reason: RendererPrepareFallback) -> u64 {
        self.renderer_prepare_fallbacks[reason as usize]
    }
}

fn increment(count: &mut u64) {
    *count = count.saturating_add(1);
}
