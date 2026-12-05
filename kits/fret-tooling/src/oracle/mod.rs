//! Read-only QA for settled headless surfaces. Callers supply their own frame clock and assets.

mod layout;
mod visual;
mod wake;

pub use layout::{
    LayoutInput, LayoutInspection, LayoutIssue, LayoutIssueKind, LayoutNode, LayoutPolicy,
    LayoutPosition, LayoutSource, inspect_layout,
};
pub use visual::{FocusBaseline, inspect_focus, inspect_resting_border};
pub use wake::{WakeAttribution, WakeObservation, inspect_idle, inspect_wake_pair};

use fret_core::{NodeId, UiTree, semantics::SemanticsFlags};
use fret_render::Rect;
use serde::{Deserialize, Serialize};

use crate::{Applicability, RelatedSpan};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OracleVerdict {
    Pass,
    Fail,
    NeedsReview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OracleSeverity {
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OracleStatus {
    Measured,
    Enforced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageLimit {
    NonScalablePxFonts,
    UnsettledMotion,
    UnknownPaintBackdrop,
    SurfaceUnavailable,
    HostFixtureIncomplete,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OracleRepro {
    pub viewport: [u32; 2],
    pub theme: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Measurements {
    Geometry {
        bounds: Option<Rect>,
        clip: Option<Rect>,
    },
    Text {
        available: [f32; 2],
        measured: [f32; 2],
        lines: Option<[usize; 2]>,
    },
    ConcentricRadius {
        outer: f32,
        inner: f32,
        inset: f32,
        corner: usize,
    },
    Focus {
        indicator_node_id: Option<NodeId>,
        visible_bounds: Option<Rect>,
        contrast: Option<f32>,
    },
    Contrast {
        ratio: Option<f32>,
        min: f32,
        max: Option<f32>,
    },
    Wake {
        #[serde(skip_serializing_if = "Option::is_none")]
        active: Option<WakeObservation>,
        idle: WakeObservation,
    },
    TextScale {
        factor: f32,
        scalable: usize,
        fixed: usize,
    },
    Constraints {
        guards: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OracleFinding {
    pub rule_id: String,
    pub verdict: OracleVerdict,
    pub severity: OracleSeverity,
    pub status: OracleStatus,
    pub message: String,
    pub node_key: Option<String>,
    pub node_id: Option<NodeId>,
    pub related_spans: Vec<RelatedSpan>,
    pub applicability: Applicability,
    pub measurements: Measurements,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repro: Option<OracleRepro>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage_limit: Option<CoverageLimit>,
}

impl OracleFinding {
    fn new(
        rule: &str,
        verdict: OracleVerdict,
        status: OracleStatus,
        message: impl Into<String>,
        measurements: Measurements,
    ) -> Self {
        Self {
            rule_id: rule.into(),
            verdict,
            severity: match (verdict, status) {
                (OracleVerdict::Fail, OracleStatus::Enforced) => OracleSeverity::Error,
                (OracleVerdict::Pass, _) => OracleSeverity::Info,
                _ => OracleSeverity::Warning,
            },
            status,
            message: message.into(),
            node_key: None,
            node_id: None,
            related_spans: Vec::new(),
            applicability: Applicability::Unspecified,
            measurements,
            repro: None,
            coverage_limit: None,
        }
    }

    fn at(mut self, tree: &UiTree, node: NodeId) -> Self {
        self.node_key = public_key(tree, node).map(str::to_owned);
        self.node_id = Some(node);
        self
    }

    fn limited(mut self, limit: CoverageLimit) -> Self {
        self.coverage_limit = Some(limit);
        self
    }
}

pub fn public_key(tree: &UiTree, node: NodeId) -> Option<&str> {
    (!tree
        .semantic_flags(node)
        .intersects(SemanticsFlags::SECRET | SemanticsFlags::AGENT_HIDDEN))
    .then(|| tree.key(node))
    .flatten()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OracleReport {
    pub schema_version: u32,
    pub verdict: OracleVerdict,
    pub cannot_satisfy_constraints: bool,
    pub findings: Vec<OracleFinding>,
}

impl Default for OracleReport {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            verdict: OracleVerdict::Pass,
            cannot_satisfy_constraints: false,
            findings: Vec::new(),
        }
    }
}

impl OracleReport {
    pub fn push(&mut self, finding: OracleFinding) {
        use OracleVerdict::*;
        self.verdict = match (self.verdict, finding.verdict, finding.status) {
            (Fail, _, _) | (_, Fail, OracleStatus::Enforced) => Fail,
            (NeedsReview, _, _) | (_, NeedsReview | Fail, _) => NeedsReview,
            _ => Pass,
        };
        self.findings.push(finding);
    }

    /// Record a scenario whose paired requirements could only be met individually.
    pub fn cannot_satisfy(&mut self, guards: Vec<String>, message: impl Into<String>) {
        self.cannot_satisfy_constraints = true;
        self.push(OracleFinding::new(
            "cannot_satisfy_constraints",
            OracleVerdict::Fail,
            OracleStatus::Enforced,
            message,
            Measurements::Constraints { guards },
        ));
    }

    pub fn limit(&mut self, limit: CoverageLimit, message: impl Into<String>) {
        self.push(
            OracleFinding::new(
                "coverage",
                OracleVerdict::NeedsReview,
                OracleStatus::Measured,
                message,
                Measurements::Constraints { guards: Vec::new() },
            )
            .limited(limit),
        );
    }

    pub fn failed(&self) -> bool {
        self.verdict == OracleVerdict::Fail
    }
}
