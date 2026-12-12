//! Allocation-free attribution for the last extraction.

/// Why an attempted paint subtree was not reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SubtreeMissReason {
    /// There is no snapshot for this subtree yet.
    FirstExtraction,
    /// The subtree's paint inputs changed.
    DirtyPaint,
    /// Layout or the inherited geometry changed.
    DirtyLayout,
    /// The retained paint order changed.
    DirtyOrder,
    /// Surface mapping or raster scale changed.
    ScaleOrSurfaceChanged,
    /// The text cache namespace or database changed.
    FontScopeChanged,
    /// An overlay, preview, or text inspection hook needs a live traversal.
    OverlayOrPreviewActive,
    /// The subtree contains inputs outside the admitted paint subset.
    UnsupportedFeature,
}

impl SubtreeMissReason {
    /// Reasons in counter order.
    pub const ALL: [Self; 8] = [
        Self::FirstExtraction,
        Self::DirtyPaint,
        Self::DirtyLayout,
        Self::DirtyOrder,
        Self::ScaleOrSurfaceChanged,
        Self::FontScopeChanged,
        Self::OverlayOrPreviewActive,
        Self::UnsupportedFeature,
    ];
}

/// Why scroll extraction did not take the offset-only path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ScrollPaintFallback {
    /// The caller requested a rebuild.
    RebuildRequested,
    /// There is no resident overscanned stream.
    FirstExtraction,
    /// The surface, mapping, or scale changed.
    ScaleOrSurfaceChanged,
    /// The draw list was replaced or edited.
    DrawListChanged,
    /// The retained paint order changed.
    DirtyOrder,
    /// Settled layout changed.
    DirtyLayout,
    /// The text cache namespace or database changed.
    FontScopeChanged,
    /// The offset left the overscan window or its supported axes.
    OffsetOutsideOverscan,
    /// Incremental damage needs a normal visible stream.
    DamageTracking,
    /// The surface mode or extent cannot support overscan.
    UnsupportedSurface,
    /// Sticky positioning needs a fresh projection.
    StickyNodes,
    /// A separately presented layer cannot be overscanned.
    SurfaceLayers,
    /// An active preview needs a fresh traversal.
    OverlayOrPreviewActive,
    /// The scroll subtree contains unsupported paint or geometry.
    UnsupportedFeature,
    /// The stream has no scroll groups.
    NoScrollGroups,
}

impl ScrollPaintFallback {
    /// Reasons in counter order.
    pub const ALL: [Self; 15] = [
        Self::RebuildRequested,
        Self::FirstExtraction,
        Self::ScaleOrSurfaceChanged,
        Self::DrawListChanged,
        Self::DirtyOrder,
        Self::DirtyLayout,
        Self::FontScopeChanged,
        Self::OffsetOutsideOverscan,
        Self::DamageTracking,
        Self::UnsupportedSurface,
        Self::StickyNodes,
        Self::SurfaceLayers,
        Self::OverlayOrPreviewActive,
        Self::UnsupportedFeature,
        Self::NoScrollGroups,
    ];
}

/// Outcome of scroll-aware paint for one extraction.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ScrollPaintPath {
    /// Ordinary extraction was requested.
    #[default]
    NotRequested,
    /// The draw stream stayed unchanged and only offsets were updated.
    Hit,
    /// Rebuilt a reusable overscanned stream.
    Rebuilt(ScrollPaintFallback),
    /// Fell back to an ordinary visible stream.
    Visible(ScrollPaintFallback),
}

/// Why damage could not be bounded to incremental rectangles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FullDamageReason {
    /// No earlier frame was tracked for this surface.
    FirstFrame,
    /// The logical-to-physical scale changed.
    ScaleChanged,
    /// A changed command had unbounded ink, or the command scan could not prove bounds.
    UnboundedOrScanFallback,
    /// The previous surface snapshot was pruned.
    SurfaceForgotten,
}

impl FullDamageReason {
    /// Reasons in counter order.
    pub const ALL: [Self; 4] = [
        Self::FirstFrame,
        Self::ScaleChanged,
        Self::UnboundedOrScanFallback,
        Self::SurfaceForgotten,
    ];
}

/// Outcome of damage tracking for one extraction.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PaintDamagePath {
    /// Damage tracking was not enabled.
    #[default]
    Untracked,
    /// The result is empty or bounded to incremental rectangles.
    Incremental,
    /// The entire surface must be redrawn.
    Full(FullDamageReason),
}

/// Counters for a single call to paint extraction. Counts describe attempted cache units,
/// not individual commands or the number of nodes underneath a reused subtree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PaintExtractionStats {
    /// Number of reused subtree slices.
    pub subtree_hits: u32,
    /// Scroll extraction outcome.
    pub scroll: ScrollPaintPath,
    /// Damage tracking outcome.
    pub damage: PaintDamagePath,
    misses: [u32; SubtreeMissReason::ALL.len()],
    #[cfg(any(test, feature = "test-support"))]
    probed_nodes: u32,
}

impl PaintExtractionStats {
    /// Returns the number of misses for an individual reason.
    pub fn subtree_misses(self, reason: SubtreeMissReason) -> u32 {
        self.misses[reason as usize]
    }

    pub(super) fn miss(&mut self, reason: SubtreeMissReason) {
        let count = &mut self.misses[reason as usize];
        *count = count.saturating_add(1);
    }

    /// Returns the number of nodes examined for subtree cache admission.
    #[cfg(any(test, feature = "test-support"))]
    pub fn subtree_probed_nodes(self) -> u32 {
        self.probed_nodes
    }

    #[inline]
    pub(super) fn probe_node(&mut self) {
        #[cfg(any(test, feature = "test-support"))]
        {
            self.probed_nodes += 1;
        }
    }
}
