use fret_base::BaseRuntime;
use fret_core::{NodeId, UiTree, WakeDemand, diagnostics::WakeSourceKind};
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

/// One NumberField sample in the injected frame clock's time domain.
#[derive(Debug, Clone, Copy)]
pub struct NumberFieldRepeatSample {
    pub at_ns: u64,
    pub value: Option<f64>,
    pub demand: WakeDemand,
    pub captures: usize,
}

impl NumberFieldRepeatSample {
    /// Samples Base's controller timers and live pointer captures on the presenting surface.
    pub fn capture(tree: &UiTree, base: &BaseRuntime, surface: NodeId, number: NodeId) -> Self {
        let at_ns = tree.frame_monotonic_ns();
        let value = base
            .control(number)
            .and_then(|id| base.state(id))
            .and_then(|state| state.accepted_value().as_f64());
        let demand = base.surface_timer_wake_demand(tree, surface, at_ns).demand;
        let captures = tree
            .pointer_captures()
            .filter(|(root, _)| *root == surface)
            .count();
        Self {
            at_ns,
            value,
            demand,
            captures,
        }
    }

    fn released(self) -> bool {
        self.demand == WakeDemand::Parked && self.captures == 0
    }
}

/// Checks the samples at 399, 400, and 460 ms after pointer-down. The final
/// expected value is the bound reached by the second repeat.
pub fn inspect_number_field_hold_repeat(
    pressed_at_ns: u64,
    expected_values: [f64; 3],
    samples: [NumberFieldRepeatSample; 3],
) -> OracleFinding {
    let mut guards = Vec::new();
    let [before, repeat, bound] = samples;
    let sample_times = [399_000_000, 400_000_000, 460_000_000];
    for ((sample, offset), value) in samples.into_iter().zip(sample_times).zip(expected_values) {
        if pressed_at_ns.checked_add(offset) != Some(sample.at_ns) {
            guards.push(format!("sample_clock_at_{}ms", offset / 1_000_000));
        }
        if !value.is_finite() || sample.value != Some(value) {
            guards.push(format!("repeat_value_at_{}ms", offset / 1_000_000));
        }
    }
    if before.demand.deadline_ns() != Some(repeat.at_ns)
        || before.captures != 1
        || repeat.demand.deadline_ns() != Some(bound.at_ns)
        || repeat.captures != 1
    {
        guards.push("active_repeat_deadline_or_capture".into());
    }
    if !bound.released() {
        guards.push("bound_retained_wake_or_capture".into());
    }
    super::constraint_finding(
        "number-field-hold-repeat",
        guards,
        "The held step repeats at its deadlines and releases the timer and capture at the bound",
        "The held step missed a repeat deadline or kept working past the bound",
    )
}

/// Checks release or blur before a scheduled repeat, then samples again at or
/// beyond that deadline to detect deferred work from the canceled hold.
pub fn inspect_number_field_repeat_stopped(
    before: NumberFieldRepeatSample,
    stopped: NumberFieldRepeatSample,
    late: NumberFieldRepeatSample,
) -> OracleFinding {
    let mut guards = Vec::new();
    if before.captures != 1
        || !before.demand.deadline_ns().is_some_and(|deadline| {
            before.at_ns <= stopped.at_ns && stopped.at_ns < deadline && deadline <= late.at_ns
        })
    {
        guards.push("active_repeat_was_not_interrupted".into());
    }
    if !stopped.released() || !late.released() {
        guards.push("interrupted_repeat_retained_wake_or_capture".into());
    }
    if !before.value.is_some_and(f64::is_finite)
        || stopped.value != before.value
        || late.value != before.value
    {
        guards.push("interrupted_repeat_changed_value".into());
    }
    super::constraint_finding(
        "number-field-repeat-stopped",
        guards,
        "The interrupted hold stays parked after its former repeat deadline",
        "The interrupted hold kept capture, woke again, or changed the value",
    )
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
