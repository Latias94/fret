use fret_core::{NodeId, UiTree, diagnostics::WakeSourceKind};
use serde::{Deserialize, Serialize};

use super::{
    CoverageLimit, Measurements, OracleFinding, OracleReport, OracleStatus, OracleVerdict,
    presents_public_text, public_key,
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
    #[serde(default)]
    pub pending_layout_feedback: bool,
}

impl WakeObservation {
    /// Sample public wake attribution after presentation and before consuming the next-frame request.
    pub fn capture(tree: &UiTree, root: NodeId, repainted: bool, motion_busy: bool) -> Self {
        let sources = tree
            .active_wake_sources(root)
            .into_iter()
            .filter(|entry| {
                !matches!(
                    entry.kind,
                    WakeSourceKind::CaretBlink | WakeSourceKind::TextSelectionScroll
                ) || entry
                    .node
                    .is_none_or(|node| presents_public_text(tree, node))
            })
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
            pending_layout_feedback: false,
        }
    }

    #[must_use]
    pub fn with_layout_feedback(mut self, pending: bool) -> Self {
        self.pending_layout_feedback = pending;
        self
    }

    pub fn is_quiet(&self) -> bool {
        !self.repainted && !self.has_work()
    }

    pub fn active_redraw(&self) -> bool {
        self.repainted && self.has_work()
    }

    fn has_work(&self) -> bool {
        self.motion_busy
            || self.pending_layout_feedback
            || self
                .sources
                .iter()
                .any(|entry| entry.source != WakeSourceKind::CaretBlink)
    }

    fn has(&self, source: WakeSourceKind) -> bool {
        self.sources.iter().any(|entry| entry.source == source)
    }

    fn has_only_bounded_motion(&self) -> bool {
        use WakeSourceKind::*;
        let mut bounded = false;
        for source in &self.sources {
            match source.source {
                Animation | Transition | LayoutTransition | Entrance | Exit | TooltipTimer
                | ShortcutTimer | SafeCorridorTimer | ScrollMotion => bounded = true,
                CaretBlink | ExternalFrameRequest => {}
                _ => return false,
            }
        }
        bounded
    }
}

pub fn inspect_idle(previous: &WakeObservation, idle: WakeObservation) -> OracleFinding {
    use OracleVerdict::*;
    let bounded_motion = previous.has_only_bounded_motion() && idle.has_only_bounded_motion();
    let (verdict, message) = if previous.pending_layout_feedback && idle.pending_layout_feedback {
        (
            Fail,
            "Layout feedback continued to schedule work past the settling budget",
        )
    } else if !bounded_motion
        && previous.has(WakeSourceKind::ExternalFrameRequest)
        && idle.has(WakeSourceKind::ExternalFrameRequest)
    {
        (
            Fail,
            "Consecutive frames requested another redraw after warmup",
        )
    } else if !bounded_motion && previous.motion_busy && idle.motion_busy {
        (
            Fail,
            "Motion continued to schedule redraw past the settling budget",
        )
    } else if idle.has_work() {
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
    let active_works = active.active_redraw();
    let finding = wake_finding(Some(active), previous_idle, idle);
    let failed = finding.verdict == OracleVerdict::Fail;
    report.push(finding);
    if failed || !active_works {
        report.cannot_satisfy(
            vec!["active_redraw".into(), "idle_quiescence".into()],
            "The fixture must redraw while active and settle when idle",
        );
    }
}

pub fn wake_finding(
    active: Option<WakeObservation>,
    previous_idle: &WakeObservation,
    idle: WakeObservation,
) -> OracleFinding {
    let mut finding = inspect_idle(previous_idle, idle);
    if let Measurements::Wake { active: sample, .. } = &mut finding.measurements {
        *sample = active;
    }
    finding
}
