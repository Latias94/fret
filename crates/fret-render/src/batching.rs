/// Reason for a boundary between two renderer batches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
#[repr(usize)]
pub enum BatchBreakReason {
    /// The next draw uses a different kind of pipeline.
    PipelineKind,
    /// The next draw uses a different texture or glyph atlas page.
    TextureOrAtlasPage,
    /// Overlapping geometry requires a separate draw to preserve paint order.
    OverlapOrder,
    /// The next draw uses a different transform.
    TransformChange,
    /// A paint-order barrier separates draws.
    Barrier,
    /// The next draw requires a different hardware scissor rectangle.
    HardwareScissor,
}

/// Host-neutral breakdown of the draw boundaries emitted for one frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BatchBreakCounts([u32; 6]);

impl BatchBreakCounts {
    /// Returns the number of boundaries attributed to `reason`.
    #[must_use]
    pub fn count(&self, reason: BatchBreakReason) -> u32 {
        self.0[reason as usize]
    }

    /// Adds one boundary attributed to `reason`.
    pub fn record(&mut self, reason: BatchBreakReason) {
        self.0[reason as usize] += 1;
    }
}
