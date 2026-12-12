use std::time::Duration;

use fret_tooling::{
    Applicability,
    oracle::{Measurements, OracleFinding, OracleSeverity, OracleStatus, OracleVerdict},
};

use crate::{FretTester, TestError};

impl FretTester {
    /// Checks `FRT-RT-014` after the caller has settled the preview's input and motion.
    /// Two zero-time frames must skip both layout and paint extraction.
    pub fn inspect_preview_stability(&mut self) -> Result<OracleFinding, TestError> {
        let frames = [self.pump(Duration::ZERO)?, self.pump(Duration::ZERO)?];
        let guards: Vec<_> = frames
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.stats.layout_passes != 0 || frame.repainted)
            .map(|(index, frame)| {
                format!(
                    "Frame {} ran {} layout passes and {} dirty repaints",
                    index + 1,
                    frame.stats.layout_passes,
                    usize::from(frame.repainted),
                )
            })
            .collect();
        let (verdict, severity, message) = if guards.is_empty() {
            (
                OracleVerdict::Pass,
                OracleSeverity::Info,
                "The settled preview skipped layout and paint across two frames",
            )
        } else {
            (
                OracleVerdict::Fail,
                OracleSeverity::Error,
                "The settled preview performed layout or repaint at zero elapsed time",
            )
        };
        Ok(OracleFinding {
            rule_id: "FRT-RT-014".into(),
            verdict,
            severity,
            status: OracleStatus::Enforced,
            message: message.into(),
            node_key: None,
            node_id: Some(self.root()),
            visual_bounds: None,
            overflow_px: None,
            related_spans: Vec::new(),
            applicability: Applicability::Unspecified,
            measurements: Measurements::Constraints { guards },
            repro: None,
            coverage_limit: None,
            baseline: None,
        })
    }
}
