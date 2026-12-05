use fret_core::{NodeId, UiTree, diagnostics::WakeSourceKind};
use serde::{Deserialize, Serialize};

use super::{
    CoverageLimit, Measurements, OracleFinding, OracleReport, OracleStatus, OracleVerdict,
    public_key,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeAttribution {
    pub source: WakeSourceKind,
    pub node_id: Option<NodeId>,
    pub node_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeObservation {
    pub sources: Vec<WakeAttribution>,
    pub repainted: bool,
    /// Includes caller-owned controller and choreography work.
    pub motion_busy: bool,
}

impl WakeObservation {
    /// Sample after presentation and before consuming the next-frame request.
    pub fn capture(tree: &UiTree, root: NodeId, repainted: bool, motion_busy: bool) -> Self {
        let sources = tree
            .active_wake_sources(root)
            .into_iter()
            .map(|entry| WakeAttribution {
                source: entry.kind,
                node_id: entry.node,
                node_key: entry
                    .node
                    .and_then(|node| public_key(tree, node))
                    .map(str::to_owned),
            })
            .collect();
        Self {
            sources,
            repainted,
            motion_busy,
        }
    }

    fn has(&self, source: WakeSourceKind) -> bool {
        self.sources.iter().any(|entry| entry.source == source)
    }
}

pub fn inspect_idle(previous: &WakeObservation, idle: WakeObservation) -> OracleFinding {
    use OracleVerdict::*;
    let (verdict, message) = if previous.has(WakeSourceKind::ExternalFrameRequest)
        && idle.has(WakeSourceKind::ExternalFrameRequest)
    {
        (
            Fail,
            "Consecutive frames requested another redraw after warmup",
        )
    } else if idle.motion_busy
        || idle
            .sources
            .iter()
            .any(|entry| entry.source != WakeSourceKind::CaretBlink)
    {
        (
            NeedsReview,
            "The surface still has scheduled work after the settling budget",
        )
    } else if previous.repainted && idle.repainted && !idle.has(WakeSourceKind::CaretBlink) {
        (
            Fail,
            "Consecutive idle frames rebuilt paint without a scheduled wake source",
        )
    } else if idle.repainted {
        (
            NeedsReview,
            "The final probe repainted before a quiet frame could be observed",
        )
    } else {
        (Pass, "The settled surface leaves continuous redraw idle")
    };
    let mut finding = OracleFinding::new(
        "FRT-RT-008",
        verdict,
        OracleStatus::Enforced,
        message,
        Measurements::Wake { active: None, idle },
    );
    if verdict == NeedsReview {
        finding.coverage_limit = Some(CoverageLimit::UnsettledMotion);
    }
    finding
}

/// Require an active sample that proves useful work, followed by a quiet idle sample.
/// Unsettled idle probes retain their coverage limit.
pub fn inspect_wake_pair(
    report: &mut OracleReport,
    active: WakeObservation,
    previous_idle: &WakeObservation,
    idle: WakeObservation,
) {
    let mut finding = inspect_idle(previous_idle, idle);
    let active_works = active.repainted && (active.motion_busy || !active.sources.is_empty());
    let failed = finding.verdict == OracleVerdict::Fail;
    if let Measurements::Wake { active: sample, .. } = &mut finding.measurements {
        *sample = Some(active);
    }
    report.push(finding);
    if failed || !active_works {
        report.cannot_satisfy(
            vec!["active_redraw".into(), "idle_quiescence".into()],
            "The fixture must redraw while active and settle when idle",
        );
    }
}
