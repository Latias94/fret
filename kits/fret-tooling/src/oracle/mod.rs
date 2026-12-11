//! Read-only QA for settled headless surfaces. Callers supply their own frame clock and assets.

mod annotate;
pub mod baseline;
mod contrast;
mod descenders;
mod geometry;
mod interactive;
mod layout;
mod renderer;
mod text_scale;
mod visual;
mod wake;

pub use annotate::{OverlayMark, append_overlay, overlay_marks};
pub use contrast::{TextContrastInput, TextContrastPaint, inspect_text_contrast};
pub use descenders::{DescenderCheck, inspect_glyph_descenders};
pub use geometry::inspect_geometry;
pub use interactive::{
    FormResetFrame, FormResetReplay, InteractiveOverlayReplay, MixedChannelScrubObservation,
    ModalExitProbe, OverlayOutsidePressReplay, PreferenceKind, PreferenceSnapshot,
    ProportionalLockObservation, SeatModalProbe, ValidationCue, ValidationFrame,
    find_overlay_vertical_scroller, inspect_drawlist_focus, inspect_dual_seat_modal_geometry,
    inspect_dual_seat_modals, inspect_form_initial_reset, inspect_high_contrast_disabled,
    inspect_interactive_preference_replay, inspect_long_overlay_scrollability,
    inspect_mixed_channel_scrub, inspect_mixed_channel_step, inspect_overlay_outside_press,
    inspect_overlay_tail_reachability, inspect_proportional_lock, inspect_stale_modal_backdrop,
    inspect_text_scale_overlay_focus, inspect_validation_persistence,
};
pub use layout::{
    LayoutInput, LayoutInspection, LayoutIssue, LayoutIssueKind, LayoutNode, LayoutPolicy,
    LayoutPosition, LayoutSource, inspect_layout, inspect_layout_in_viewport,
    inspect_layout_with_file_uris,
};
pub use renderer::{RestingQuads, inspect_resting_quads, inspect_zero_ink, warmed_upload_finding};
pub use text_scale::{
    TextScaleSample, inspect_text_scale, inspect_text_scale_glyph_coverage,
    inspect_text_scale_overlay_tail_glyphs,
};
pub use visual::{FocusBaseline, inspect_focus, inspect_resting_border};
pub use wake::{
    NumberFieldRepeatSample, WakeAttribution, WakeObservation, inspect_idle,
    inspect_number_field_hold_repeat, inspect_number_field_repeat_stopped, inspect_wake_pair,
    wake_finding,
};

use fret_core::{NodeId, UiTree, semantics::SemanticsFlags};
use fret_render::Rect;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use self::baseline::{AuditBaseline, AuditBaselineMatch, AuditDate};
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
    #[serde(default = "one")]
    pub text_scale: f32,
    #[serde(default)]
    pub warmup_frames: u32,
    #[serde(default)]
    pub sampled_frames: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
}

fn one() -> f32 {
    1.0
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
    TextScalePair {
        physical_ppem: Vec<[f32; 2]>,
        expected_sizes: usize,
        new_overlap: Option<Rect>,
        layout_failures: usize,
    },
    GlyphCoverage {
        sampled_glyphs: usize,
        clipped_glyphs: usize,
        baseline_clipped_glyphs: Option<usize>,
    },
    QuadFastPath {
        eligible_quads: usize,
        total_quads: usize,
        ratio: f64,
        min: f64,
    },
    GlyphDescender {
        ink: Rect,
        own_clip: Rect,
        baseline: f32,
    },
    RendererUpload {
        instance_bytes: u64,
        atlas_bytes: u64,
    },
    PaintCoverage {
        laid_out_nodes: usize,
        emitted_primitives: usize,
        paint_hidden_nodes: usize,
    },
    Constraints {
        guards: Vec<String>,
    },
}

fn constraint_finding(rule: &str, guards: Vec<String>, pass: &str, fail: &str) -> OracleFinding {
    let (verdict, message) = if guards.is_empty() {
        (OracleVerdict::Pass, pass)
    } else {
        (OracleVerdict::Fail, fail)
    };
    OracleFinding::new(
        rule,
        verdict,
        OracleStatus::Enforced,
        message,
        Measurements::Constraints { guards },
    )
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visual_bounds: Option<Rect>,
    /// Logical pixels beyond the left, top, right, and bottom clip edges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overflow_px: Option<[f32; 4]>,
    pub related_spans: Vec<RelatedSpan>,
    pub applicability: Applicability,
    pub measurements: Measurements,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repro: Option<OracleRepro>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage_limit: Option<CoverageLimit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<BaselineEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineEvidence {
    pub owner: String,
    pub rationale: String,
    pub expires: String,
    pub expired: bool,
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
            visual_bounds: None,
            overflow_px: None,
            related_spans: Vec::new(),
            applicability: Applicability::Unspecified,
            measurements,
            repro: None,
            coverage_limit: None,
            baseline: None,
        }
    }

    fn at(mut self, tree: &UiTree, node: NodeId) -> Self {
        self.node_key = public_key(tree, node).map(str::to_owned);
        self.node_id = Some(node);
        self.visual_bounds = tree
            .visual_bounds(node)
            .filter(|bounds| valid_bounds(*bounds));
        self
    }

    fn limited(mut self, limit: CoverageLimit) -> Self {
        self.coverage_limit = Some(limit);
        self
    }

    pub fn accessibility_failure(
        rule: &str,
        message: &str,
        tree: &UiTree,
        node: Option<NodeId>,
    ) -> Self {
        let mut finding = Self::new(
            rule,
            OracleVerdict::Fail,
            OracleStatus::Enforced,
            message,
            Measurements::Constraints {
                guards: vec!["accessibility_projection".into()],
            },
        );
        if let Some(node) = node {
            finding = finding.at(tree, node);
        }
        finding
    }
}

fn valid_bounds(rect: Rect) -> bool {
    [
        rect.x,
        rect.y,
        rect.width,
        rect.height,
        rect.x + rect.width,
        rect.y + rect.height,
    ]
    .into_iter()
    .all(f32::is_finite)
        && rect.width >= 0.0
        && rect.height >= 0.0
}

pub fn public_key(tree: &UiTree, node: NodeId) -> Option<&str> {
    presents_public_text(tree, node)
        .then(|| tree.key(node))
        .flatten()
}

/// Whether public observations can include the node's text and editing affordances.
pub fn presents_public_text(tree: &UiTree, node: NodeId) -> bool {
    !tree.semantic_flags(node).intersects(
        SemanticsFlags::SECRET | SemanticsFlags::AGENT_HIDDEN | SemanticsFlags::DEBUG_OVERLAY,
    )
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
        self.verdict = combined_verdict(self.verdict, &finding);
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

    /// Applies exact file/story waivers while retaining raw failures as evidence.
    pub fn apply_baseline(
        &mut self,
        baseline: &AuditBaseline,
        file: &str,
        story: Option<&str>,
        today: AuditDate,
    ) -> BTreeSet<String> {
        let mut waived = BTreeSet::new();
        self.verdict = OracleVerdict::Pass;
        for finding in &mut self.findings {
            finding.baseline = None;
            if finding.verdict == OracleVerdict::Fail
                && finding.status == OracleStatus::Enforced
                && finding.rule_id != "cannot_satisfy_constraints"
                && let Some(entry) = baseline.lookup(&finding.rule_id, file, story, today)
            {
                let (entry, expired) = match entry {
                    AuditBaselineMatch::Active(entry) => (entry, false),
                    AuditBaselineMatch::Expired(entry) => (entry, true),
                };
                finding.baseline = Some(BaselineEvidence {
                    owner: entry.owner.clone(),
                    rationale: entry.rationale.clone(),
                    expires: entry.expires.to_string(),
                    expired,
                });
                if !expired {
                    waived.insert(finding.rule_id.clone());
                    continue;
                }
            }
            self.verdict = combined_verdict(self.verdict, finding);
        }
        waived
    }
}

fn combined_verdict(verdict: OracleVerdict, finding: &OracleFinding) -> OracleVerdict {
    use OracleVerdict::*;
    match (verdict, finding.verdict, finding.status) {
        (Fail, _, _) | (_, Fail, OracleStatus::Enforced) => Fail,
        (NeedsReview, _, _) | (_, NeedsReview | Fail, _) => NeedsReview,
        _ => Pass,
    }
}
