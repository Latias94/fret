//! Semantic detail based on logical pixels per world unit.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphLodTier {
    /// Port targets and port labels are projected.
    Full,
    /// Port targets use markers without labels.
    Compact,
    /// Schematic cards and wires remain. Text and pointer port targets are hidden.
    Overview,
}

impl GraphLodTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Compact => "compact",
            Self::Overview => "overview",
        }
    }

    pub fn shows_ports(self) -> bool {
        self != Self::Overview
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraphLodConfig {
    full_zoom: f64,
    compact_zoom: f64,
}

impl Default for GraphLodConfig {
    fn default() -> Self {
        Self {
            full_zoom: 0.55,
            compact_zoom: 0.35,
        }
    }
}

impl GraphLodConfig {
    pub fn new(full_zoom: f64, compact_zoom: f64) -> Option<Self> {
        (full_zoom.is_finite()
            && compact_zoom.is_finite()
            && 0.0 < compact_zoom
            && compact_zoom < full_zoom)
            .then_some(Self {
                full_zoom,
                compact_zoom,
            })
    }

    pub fn tier(self, zoom: f64) -> GraphLodTier {
        if zoom >= self.full_zoom {
            GraphLodTier::Full
        } else if zoom >= self.compact_zoom {
            GraphLodTier::Compact
        } else {
            GraphLodTier::Overview
        }
    }

    /// Fade retained details out before dropping their layout and text work.
    pub fn detail_opacity(self, zoom: f64) -> f32 {
        let band = (self.full_zoom - self.compact_zoom).min(0.1);
        let fraction = ((zoom - self.compact_zoom) / band).clamp(0.0, 1.0) as f32;
        fraction * fraction * (3.0 - 2.0 * fraction)
    }
}
