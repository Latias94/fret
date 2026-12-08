//! Frame-driven capacity hysteresis shared by draw-list and renderer storage.

/// Records high-water marks over consecutive windows of 300 frames.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct CapacityWindow<const N: usize> {
    frames: u16,
    peaks: [usize; N],
}

impl<const N: usize> Default for CapacityWindow<N> {
    fn default() -> Self {
        Self {
            frames: 0,
            peaks: [0; N],
        }
    }
}

impl<const N: usize> CapacityWindow<N> {
    /// Returns the completed window's peak usage on its last frame.
    pub fn observe(&mut self, usage: [usize; N]) -> Option<[usize; N]> {
        for (peak, used) in self.peaks.iter_mut().zip(usage) {
            *peak = (*peak).max(used);
        }
        self.frames += 1;
        if self.frames < 300 {
            return None;
        }
        self.frames = 0;
        Some(std::mem::replace(&mut self.peaks, [0; N]))
    }
}

/// Leaves 25% headroom when capacity exceeds the window's peak by more than 50%.
#[doc(hidden)]
pub fn trim_target(capacity: usize, peak: usize) -> Option<usize> {
    (capacity > peak.saturating_add(peak / 2)).then(|| peak.saturating_add(peak.div_ceil(4)))
}
