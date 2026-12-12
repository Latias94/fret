const WINDOW: usize = 1_000;

/// Rolling latency in integer microseconds for the last 1,000 recorded frames.
///
/// Records and budget checks take constant time. Percentiles use nearest rank
/// on an exact stack copy of the active window, without allocating or sorting the ring.
#[derive(Debug, Clone)]
pub struct LatencyHistogram {
    samples: [u32; WINDOW],
    breached: [u64; 16],
    next: u16,
    len: u16,
    breaches: u16,
}

const _: () = assert!(size_of::<LatencyHistogram>() <= 4_736);

impl Default for LatencyHistogram {
    fn default() -> Self {
        Self::new()
    }
}

impl LatencyHistogram {
    /// Creates an empty window.
    pub const fn new() -> Self {
        Self {
            samples: [0; WINDOW],
            breached: [0; 16],
            next: 0,
            len: 0,
            breaches: 0,
        }
    }

    /// Records a duration and whether it strictly exceeded this frame's budget.
    pub fn record(&mut self, duration_us: u32, budget_us: u32) {
        let index = usize::from(self.next);
        self.samples[index] = duration_us;
        let word = &mut self.breached[index / 64];
        let bit = 1 << (index % 64);
        self.breaches -= u16::from(*word & bit != 0);
        if duration_us > budget_us {
            *word |= bit;
            self.breaches += 1;
        } else {
            *word &= !bit;
        }
        self.len = (self.len + 1).min(WINDOW as u16);
        self.next = if index + 1 == WINDOW {
            0
        } else {
            self.next + 1
        };
    }

    /// Number of samples retained in the window.
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Whether the window has no samples.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Number of samples that exceeded their respective budgets.
    pub const fn breached_count(&self) -> usize {
        self.breaches as usize
    }

    /// Median using nearest rank.
    pub fn p50(&self) -> Option<u32> {
        self.percentile(500)
    }

    /// 95th percentile using nearest rank.
    pub fn p95(&self) -> Option<u32> {
        self.percentile(950)
    }

    /// 99th percentile using nearest rank.
    pub fn p99(&self) -> Option<u32> {
        self.percentile(990)
    }

    /// 99.9th percentile using nearest rank.
    pub fn p999(&self) -> Option<u32> {
        self.percentile(999)
    }

    /// Maximum duration in the current window.
    pub fn max(&self) -> Option<u32> {
        self.samples[..self.len()].iter().copied().max()
    }

    fn percentile(&self, per_mille: usize) -> Option<u32> {
        let len = self.len();
        let rank = (len * per_mille).div_ceil(1000).checked_sub(1)?;
        let mut scratch = [0; WINDOW];
        let active = &mut scratch[..len];
        active.copy_from_slice(&self.samples[..len]);
        Some(*active.select_nth_unstable(rank).1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn quantiles_and_budget_bits_match_the_exact_rolling_window() {
        let mut histogram = LatencyHistogram::new();
        assert!(histogram.is_empty());
        assert_eq!(histogram.p50(), None);
        assert_eq!(histogram.max(), None);
        assert!(std::hint::black_box(size_of::<LatencyHistogram>()) <= 4_736);
        let mut window = VecDeque::new();
        for frame in 0..2_500 {
            let duration = if frame == 0 {
                u32::MAX
            } else {
                (frame * 431) % 709
            };
            let budget = if frame % 2 == 0 { duration } else { 350 };
            histogram.record(duration, budget);
            window.push_back((duration, duration > budget));
            if window.len() > WINDOW {
                window.pop_front();
            }
            assert_eq!(histogram.len(), window.len());
            assert_eq!(
                histogram.breached_count(),
                window.iter().filter(|&&(_, breach)| breach).count()
            );
            if matches!(frame, 0 | 1 | 63 | 64 | 998..=1002 | 1998..=2002 | 2499) {
                let mut sorted = window
                    .iter()
                    .map(|&(duration, _)| duration)
                    .collect::<Vec<_>>();
                sorted.sort_unstable();
                let quantile = |per_mille| {
                    Some(sorted[(sorted.len() * per_mille as usize).div_ceil(1000) - 1])
                };
                assert_eq!(histogram.p50(), quantile(500));
                assert_eq!(histogram.p95(), quantile(950));
                assert_eq!(histogram.p99(), quantile(990));
                assert_eq!(histogram.p999(), quantile(999));
                assert_eq!(histogram.max(), sorted.last().copied());
            }
        }
    }
}
