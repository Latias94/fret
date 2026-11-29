/// Reason for a boundary between two renderer batches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
#[repr(usize)]
pub enum BatchBreakReason {
    PipelineKind,
    TextureOrAtlasPage,
    OverlapOrder,
    TransformChange,
    Barrier,
    HardwareScissor,
}

/// Host-neutral breakdown of the draw boundaries emitted for one frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BatchBreakCounts([u32; 6]);

impl BatchBreakCounts {
    #[must_use]
    pub fn count(&self, reason: BatchBreakReason) -> u32 {
        self.0[reason as usize]
    }

    pub fn record(&mut self, reason: BatchBreakReason) {
        self.0[reason as usize] += 1;
    }
}
