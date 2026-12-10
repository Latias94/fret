mod fixture;
mod inspect;
mod interaction;
mod metrics;
mod pixels;
mod probe;

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use fret_a11y::{Accessibility, GraftTarget, accesskit::TreeId};
use fret_base::BaseRuntime;
use fret_core::{UiTree, layout::ViewportMetrics, paint::PaintCache};
use fret_data::{
    BlueprintError, DataStore, MountId, UiBlueprint,
    asset::{AssetProvider, AssetUri, LoadOutcome, load_blueprint},
    blueprint::BlueprintManifest,
    frame::{SurfaceFrame, SurfaceFrameInput},
    patch::{CompiledModule, CustomTagSpec, EnvironmentScope, MountOptions},
    sandbox::{BlueprintDraft, SandboxPolicy},
};
use fret_render::{Color, DrawList, Rect, UiSurface};
use fret_tooling::oracle::baseline::{AUDIT_BASELINE_FILE_NAME, AuditBaseline, AuditDate};
use fret_tooling::oracle::{self, OracleFinding, OracleReport, OracleRepro, OracleVerdict};
use fret_tooling::patch::PatchPreview;
use fret_tooling::stress::{self, StressLimit, StressVariant};
use fret_tooling::{Diagnostic, Severity, check_error, standard_tags};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{CliResult, files::Sources, next, set_once, source_option, utf8};

use self::{
    fixture::Fixture,
    inspect::NodeLocation,
    metrics::{FrameWork, Metrics, WorkStage},
    pixels::CpuReport,
};

pub(super) const USAGE: &str = "Usage: fret preview <source.fret> [--entry <template>] [--check] \
[-o|--output|--out <preview.png>] [--format human|json] [--theme light|dark|high-contrast] \
[--size <width>x<height>] [--scale <dpi-scale>] [--rtl] [--pseudo-l10n] [--data <mock.json>] \
[--text-scale <factor>] [--focus <key>] [--resting-border <key>] \
[--oracle] [--trace] [--overlay <annotated.png>] \
[--backend cpu|gpu] [--root <dir>] [--package @org/pkg=<dir>]... [--builtin]";

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum PreviewTheme {
    Light,
    #[default]
    Dark,
    HighContrast,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum PreviewBackend {
    #[default]
    Cpu,
    Gpu,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct PreviewOptions {
    pub entry: Option<String>,
    /// Logical viewport dimensions before DPI scaling.
    pub size: [u32; 2],
    pub scale: f32,
    pub theme: PreviewTheme,
    pub rtl: bool,
    pub pseudo_l10n: bool,
    pub data: Option<Value>,
    pub backend: PreviewBackend,
    pub png: bool,
    pub audit: bool,
    #[serde(skip)]
    pub overlay: bool,
    #[serde(skip)]
    pub stress_variant: Option<StressVariant>,
    pub text_scale: f32,
    pub focus: Option<String>,
    pub resting_border: Option<String>,
    #[serde(skip)]
    pub probe_first_focus: bool,
    #[serde(skip)]
    pub check_interactive: bool,
    /// Emit the same per-step work counts in human output as in the check report.
    #[serde(skip)]
    pub trace: bool,
}

impl Default for PreviewOptions {
    fn default() -> Self {
        Self {
            entry: None,
            size: [800, 600],
            scale: 1.0,
            theme: PreviewTheme::default(),
            rtl: false,
            pseudo_l10n: false,
            data: None,
            backend: PreviewBackend::default(),
            png: false,
            audit: false,
            overlay: false,
            stress_variant: None,
            text_scale: 1.0,
            focus: None,
            resting_border: None,
            probe_first_focus: false,
            check_interactive: false,
            trace: false,
        }
    }
}

#[derive(Debug)]
pub(super) struct PreviewResult {
    pub report: PreviewReport,
    pub png: Option<Vec<u8>>,
}

#[derive(Debug, Serialize)]
pub(super) struct PreviewReport {
    uri: String,
    entry: Option<String>,
    backend: PreviewBackend,
    fixture: Fixture,
    oracle: OracleReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    metrics: Option<Metrics>,
    #[serde(skip)]
    trace: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    overlay: Option<Vec<oracle::OverlayMark>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    synthesis: Option<Synthesis>,
    phases: Phases,
    diagnostics: Vec<Diagnostic>,
    issues: Vec<Issue>,
    coverage: Vec<CoverageLimit>,
    layout: BTreeMap<String, inspect::LayoutNode>,
    semantics: BTreeMap<String, inspect::SemanticNode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    interaction: Option<interaction::Report>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cpu: Option<CpuReport>,
    #[serde(skip)]
    text_sample: Option<oracle::TextScaleSample>,
    #[serde(skip)]
    story: Option<String>,
}

#[derive(Debug, Serialize)]
struct Synthesis {
    host_paths: usize,
    limits: Vec<StressLimit>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Passed,
    Failed,
    #[default]
    Limited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Static,
    Mount,
    Layout,
    Semantics,
    Interaction,
    Pixels,
}

impl Phase {
    const ALL: [Self; 5] = [
        Self::Static,
        Self::Mount,
        Self::Layout,
        Self::Semantics,
        Self::Pixels,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::Mount => "mount",
            Self::Layout => "layout",
            Self::Semantics => "semantics",
            Self::Interaction => "interaction",
            Self::Pixels => "pixels",
        }
    }
}

#[derive(Debug, Default, Serialize)]
struct Phases {
    #[serde(rename = "static")]
    static_check: Status,
    mount: Status,
    layout: Status,
    semantics: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    interaction: Option<Status>,
    pixels: Status,
}

impl Phases {
    fn status(&mut self, phase: Phase) -> &mut Status {
        match phase {
            Phase::Static => &mut self.static_check,
            Phase::Mount => &mut self.mount,
            Phase::Layout => &mut self.layout,
            Phase::Semantics => &mut self.semantics,
            Phase::Interaction => self.interaction.get_or_insert(Status::Limited),
            Phase::Pixels => &mut self.pixels,
        }
    }

    fn cannot_preview(&self) -> bool {
        [self.static_check, self.mount, self.pixels].contains(&Status::Failed)
    }
}

#[derive(Debug, Serialize)]
struct Issue {
    phase: Phase,
    kind: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    node: Option<NodeLocation>,
    #[serde(skip)]
    oracle: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    waived: bool,
}

#[derive(Debug, Serialize)]
struct CoverageLimit {
    phases: &'static [Phase],
    kind: &'static str,
    resource: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    node: Option<NodeLocation>,
}

const RUNTIME_PHASES: &[Phase] = &[Phase::Layout, Phase::Semantics, Phase::Pixels];
const PIXEL_PHASE: &[Phase] = &[Phase::Pixels];

impl PreviewReport {
    fn new(uri: &AssetUri, options: &PreviewOptions) -> CliResult<Self> {
        Ok(Self {
            uri: uri.to_string(),
            entry: options.entry.clone(),
            backend: options.backend,
            fixture: Fixture::new(options)?,
            oracle: OracleReport::default(),
            metrics: (options.check_interactive || options.audit || options.trace)
                .then(Metrics::default),
            trace: options.trace,
            overlay: None,
            synthesis: None,
            phases: Phases::default(),
            diagnostics: Vec::new(),
            issues: Vec::new(),
            coverage: Vec::new(),
            layout: BTreeMap::new(),
            semantics: BTreeMap::new(),
            interaction: None,
            cpu: None,
            text_sample: None,
            story: None,
        })
    }

    pub(super) fn has_failures(&self) -> bool {
        self.oracle.failed()
            || self.phases.cannot_preview()
            || [self.phases.layout, self.phases.semantics].contains(&Status::Failed)
            || self.phases.interaction == Some(Status::Failed)
    }

    pub(super) fn has_runtime_limits(&self) -> bool {
        [self.phases.mount, self.phases.layout, self.phases.semantics].contains(&Status::Limited)
            || self.phases.interaction == Some(Status::Limited)
            || self
                .synthesis
                .as_ref()
                .is_some_and(|report| !report.limits.is_empty())
    }

    pub(super) fn pixels_limited(&self) -> bool {
        self.phases.pixels == Status::Limited
    }

    pub(super) fn verified(&self) -> bool {
        !self.has_failures()
            && !self.has_runtime_limits()
            && self.phases.pixels == Status::Passed
            && self.diagnostics.is_empty()
    }

    pub(super) fn unprovided_parameters(
        uri: &AssetUri,
        entry: &str,
        options: &PreviewOptions,
        parameters: &[&str],
    ) -> CliResult<Self> {
        let mut report = Self::new(uri, options)?;
        report.entry = Some(entry.into());
        report.phases.static_check = Status::Passed;
        report.phases.interaction = Some(Status::Limited);
        for &param in parameters {
            report.limit(&[Phase::Mount], "required_parameter", param, None);
        }
        report.finish_runtime();
        Ok(report)
    }

    fn record_oracle(&mut self, mut finding: OracleFinding) {
        finding
            .repro
            .get_or_insert_with(|| self.fixture.oracle_repro());
        self.oracle.push(finding);
    }

    fn record_work(&mut self, probe: &mut probe::PreviewProbe<'_>, stage: WorkStage) {
        if let Some(metrics) = &mut self.metrics
            && let Some(work) = &mut probe.work
        {
            work.flush(metrics, stage);
        }
    }

    fn inspect_resting(&mut self, probe: &mut probe::PreviewProbe<'_>, public_draw: &DrawList) {
        let Some(metrics) = &mut self.metrics else {
            return;
        };
        let quads = oracle::inspect_resting_quads(public_draw, probe.input.scale_factor());
        let glyphs = oracle::inspect_glyph_descenders(
            probe.runtime.tree,
            probe.input.root,
            probe.runtime.text,
            probe.runtime.draw_list,
            probe.input.scale_factor(),
        );
        let zero_ink = oracle::inspect_zero_ink(probe.runtime.tree, probe.input.root, public_draw);
        metrics.fs_simple_ratio = quads.ratio();
        metrics.glyph_descender_self_clip =
            (glyphs.sampled_glyphs > 0).then_some(if glyphs.findings.is_empty() {
                OracleVerdict::Pass
            } else {
                OracleVerdict::Fail
            });
        for finding in quads
            .finding()
            .into_iter()
            .chain(glyphs.findings)
            .chain(zero_ink)
        {
            self.record_oracle(finding);
        }
    }

    fn fail(
        &mut self,
        phase: Phase,
        kind: &'static str,
        message: impl Into<String>,
        node: Option<NodeLocation>,
    ) {
        *self.phases.status(phase) = Status::Failed;
        self.issues.push(Issue {
            phase,
            kind,
            message: message.into(),
            node,
            oracle: false,
            waived: false,
        });
    }

    fn fail_oracle(
        &mut self,
        phase: Phase,
        rule: &'static str,
        message: impl Into<String>,
        node: Option<NodeLocation>,
        finding: OracleFinding,
    ) {
        debug_assert_eq!(finding.rule_id, rule);
        self.fail(phase, rule, message, node);
        self.issues
            .last_mut()
            .expect("issue was just recorded")
            .oracle = true;
        self.record_oracle(finding);
    }

    fn apply_baseline(&mut self, baseline: &AuditBaseline, file: &str, today: AuditDate) {
        let waived = self
            .oracle
            .apply_baseline(baseline, file, self.story.as_deref(), today);
        for issue in &mut self.issues {
            issue.waived = issue.oracle && waived.contains(issue.kind);
        }
        for phase in [Phase::Layout, Phase::Semantics] {
            if self
                .issues
                .iter()
                .any(|issue| issue.phase == phase && issue.waived)
                && !self
                    .issues
                    .iter()
                    .any(|issue| issue.phase == phase && !issue.waived)
            {
                *self.phases.status(phase) = Status::Passed;
            }
        }
        self.apply_coverage();
    }

    fn limit(
        &mut self,
        phases: &'static [Phase],
        kind: &'static str,
        resource: impl Into<String>,
        node: Option<NodeLocation>,
    ) {
        self.coverage.push(CoverageLimit {
            phases,
            kind,
            resource: resource.into(),
            node,
        });
    }

    fn apply_coverage(&mut self) {
        for limit in &self.coverage {
            for &phase in limit.phases {
                let status = self.phases.status(phase);
                if *status == Status::Passed {
                    *status = Status::Limited;
                }
            }
        }
    }

    fn finish_runtime(&mut self) {
        self.apply_coverage();
        if self.phases.mount != Status::Passed {
            self.oracle.limit(
                oracle::CoverageLimit::SurfaceUnavailable,
                "Static checks or mounting prevented a runtime inspection",
            );
        } else if self.coverage.iter().any(|limit| {
            limit
                .phases
                .iter()
                .any(|phase| matches!(phase, Phase::Layout | Phase::Semantics))
        }) {
            self.oracle.limit(
                oracle::CoverageLimit::HostFixtureIncomplete,
                "Host data, localization, or controllers limit the inspected fixture",
            );
        }
        for finding in &mut self.oracle.findings {
            finding
                .repro
                .get_or_insert_with(|| self.fixture.oracle_repro());
        }
    }

    fn blueprint_error(&mut self, phase: Phase, error: &BlueprintError, tags: &[CustomTagSpec]) {
        *self.phases.status(phase) = Status::Failed;
        self.diagnostics.extend(check_error(error, &self.uri, tags));
    }

    pub(super) fn write_text(&mut self, out: &mut impl Write) -> io::Result<()> {
        let phases = Phase::ALL
            .into_iter()
            .chain(self.phases.interaction.map(|_| Phase::Interaction));
        for phase in phases {
            let status = match self.phases.status(phase) {
                Status::Passed => "passed",
                Status::Failed => "failed",
                Status::Limited => "limited",
            };
            writeln!(out, "{} {status}", phase.name())?;
        }
        if let Some(interaction) = &self.interaction {
            interaction.write_text(out)?;
        }
        for diagnostic in &self.diagnostics {
            writeln!(out, "{diagnostic}")?;
        }
        for issue in &self.issues {
            if issue.waived {
                continue;
            }
            write!(out, "{} {}", issue.phase.name(), issue.kind)?;
            if let Some(node) = &issue.node {
                write!(out, " {node}")?;
            }
            writeln!(out, " — {}", issue.message)?;
        }
        for limit in &self.coverage {
            write!(out, "coverage {} {:?}", limit.kind, limit.resource)?;
            if let Some(node) = &limit.node {
                write!(out, " {node}")?;
            }
            writeln!(out)?;
        }
        for finding in &self.oracle.findings {
            if finding.verdict != OracleVerdict::Pass {
                writeln!(
                    out,
                    "oracle {} {:?} — {}",
                    finding.rule_id, finding.verdict, finding.message
                )?;
                if let Some(baseline) = &finding.baseline {
                    let label = if baseline.expired {
                        "expired waiver"
                    } else {
                        "waived"
                    };
                    writeln!(
                        out,
                        "  {label} ({}, {}) — {}",
                        baseline.owner, baseline.expires, baseline.rationale
                    )?;
                }
            }
        }
        if let Some(cpu) = &self.cpu {
            cpu.write_text(out)?;
        }
        if self.trace
            && let Some(metrics) = &self.metrics
        {
            metrics.write_trace(out)?;
        }
        if let Some(overlay) = &self.overlay {
            for mark in overlay {
                writeln!(out, "{} {} {:?}", mark.id, mark.rule_id, mark.pixel_box)?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub(super) struct PreviewDiff<'a> {
    layout: Vec<Change<'a, inspect::LayoutNode>>,
    semantics: Vec<Change<'a, inspect::SemanticNode>>,
}

#[derive(Debug, Serialize)]
struct Change<'a, T> {
    node: &'a str,
    before: Option<&'a T>,
    after: Option<&'a T>,
}

/// Compares two independent mounts using authored keys scoped to their tree position.
pub(super) fn diff<'a>(before: &'a PreviewReport, after: &'a PreviewReport) -> PreviewDiff<'a> {
    fn changed<'a, T: PartialEq>(
        before: &'a BTreeMap<String, T>,
        after: &'a BTreeMap<String, T>,
    ) -> Vec<Change<'a, T>> {
        let keys: BTreeSet<_> = before.keys().chain(after.keys()).collect();
        keys.into_iter()
            .filter_map(|key| {
                let (before, after) = (before.get(key), after.get(key));
                (before != after).then_some(Change {
                    node: key,
                    before,
                    after,
                })
            })
            .collect()
    }

    PreviewDiff {
        layout: changed(&before.layout, &after.layout),
        semantics: changed(&before.semantics, &after.semantics),
    }
}

/// Loads the entry and its imports through the caller's provider, including any overlay.
pub(super) fn preview_uri(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    options: &PreviewOptions,
) -> CliResult<PreviewResult> {
    let tags = standard_tags();
    match load_blueprint(provider, uri) {
        Ok(LoadOutcome::Ready(blueprint)) => {
            if options.stress_variant.is_some()
                && let Ok(entry) = entry_name(
                    &blueprint,
                    options.entry.as_deref().or_else(|| {
                        story_header(&blueprint).map(|_| fret_tooling::stories::STORY_ENTRY)
                    }),
                )
                && let Some((fixture, source)) = stress::parameter_fixture(&blueprint, entry)
            {
                let mut overlay = fret_tooling::SourceOverlay {
                    provider,
                    sources: &[(source.uri().to_owned(), source)].into(),
                };
                let mut result = preview_uri(
                    &mut overlay,
                    uri,
                    &PreviewOptions {
                        entry: Some(fixture),
                        ..options.clone()
                    },
                )?;
                result.report.entry = Some(entry.to_owned());
                return Ok(result);
            }
            preview_blueprint(provider, uri, &blueprint, options)
        }
        Ok(LoadOutcome::Pending { uris, .. }) => {
            let mut report = PreviewReport::new(uri, options)?;
            report.fail(
                Phase::Static,
                "pending_source",
                "waiting for source bytes",
                None,
            );
            for uri in uris {
                report.limit(&Phase::ALL, "pending_source", uri.to_string(), None);
            }
            report.oracle.limit(
                oracle::CoverageLimit::SurfaceUnavailable,
                "The source could not be loaded for runtime inspection",
            );
            Ok(PreviewResult { report, png: None })
        }
        Err(error) => {
            let mut report = PreviewReport::new(uri, options)?;
            report.diagnostics = crate::check::load_diagnostics(&error, uri, &tags);
            report.phases.static_check = Status::Failed;
            report.oracle.limit(
                oracle::CoverageLimit::SurfaceUnavailable,
                "The source could not be loaded for runtime inspection",
            );
            Ok(PreviewResult { report, png: None })
        }
    }
}

/// Checks a loaded candidate and mounts it in a fresh, reproducible preview fixture.
pub(super) fn preview_blueprint(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    blueprint: &UiBlueprint,
    options: &PreviewOptions,
) -> CliResult<PreviewResult> {
    preview_candidate(provider, uri, Candidate::Source(blueprint), options, None)
}

pub(super) fn preview_patch_baseline(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    blueprint: &UiBlueprint,
    options: &PreviewOptions,
) -> CliResult<(PreviewReport, Option<PatchPreview>)> {
    let mut mount = None;
    let result = preview_candidate(
        provider,
        uri,
        Candidate::Source(blueprint),
        options,
        Some(&mut mount),
    )?;
    Ok((result.report, mount))
}

/// Mounts a loaded in-memory draft under the caller's policy. PNG bytes are returned in memory.
/// Use a workspace-scoped provider for the shared checker and authorize source loads separately.
pub(super) fn preview_draft(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    draft: &BlueprintDraft,
    options: &PreviewOptions,
    policy: &SandboxPolicy,
    namespace: Option<MountId>,
) -> CliResult<PreviewResult> {
    preview_candidate(
        provider,
        uri,
        Candidate::Draft {
            draft,
            policy,
            namespace,
        },
        options,
        None,
    )
}

enum Candidate<'a> {
    Source(&'a UiBlueprint),
    Draft {
        draft: &'a BlueprintDraft,
        policy: &'a SandboxPolicy,
        namespace: Option<MountId>,
    },
}

impl<'a> Candidate<'a> {
    fn source(&self) -> &'a UiBlueprint {
        match self {
            Self::Source(source) => source,
            Self::Draft { draft, .. } => draft.source(),
        }
    }
}

fn preview_candidate(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    candidate: Candidate<'_>,
    options: &PreviewOptions,
    patch_mount: Option<&mut Option<PatchPreview>>,
) -> CliResult<PreviewResult> {
    let mut report = PreviewReport::new(uri, options)?;
    let tags = standard_tags();
    let blueprint = candidate.source();
    report.story = story_header(blueprint).map(|header| header.id);
    let (compiled, diagnostics) = crate::check::inspect_blueprint(blueprint, provider, &tags);
    let has_errors = diagnostics
        .iter()
        .any(|item| item.severity == Severity::Error);
    report.diagnostics = diagnostics;
    let png = if let Some(compiled) = compiled.filter(|_| !has_errors) {
        let entry = options.entry.as_deref().or_else(|| {
            report
                .story
                .is_some()
                .then_some(fret_tooling::stories::STORY_ENTRY)
        });
        match entry_name(blueprint, entry) {
            Ok(entry) => match compiled.manifest(entry) {
                Ok(manifest) => {
                    report.entry = Some(entry.to_owned());
                    report.phases.static_check = Status::Passed;
                    let check_text_scale = options.text_scale == 2.0;
                    let mut unscaled = None;
                    if check_text_scale {
                        let control_options = PreviewOptions {
                            text_scale: 1.0,
                            png: false,
                            overlay: false,
                            ..options.clone()
                        };
                        let mut control = PreviewReport::new(uri, &control_options)?;
                        control.metrics = None;
                        control.entry.clone_from(&report.entry);
                        render_entry(
                            &mut control,
                            &candidate,
                            &compiled,
                            &manifest,
                            &control_options,
                            None,
                            RenderMode::Preview {
                                text_scale: true,
                                unscaled: None,
                            },
                        )?;
                        unscaled = control.text_sample;
                    }
                    render_entry(
                        &mut report,
                        &candidate,
                        &compiled,
                        &manifest,
                        options,
                        patch_mount,
                        RenderMode::Preview {
                            text_scale: check_text_scale,
                            unscaled: unscaled.as_ref(),
                        },
                    )?
                }
                Err(error) => {
                    report.blueprint_error(Phase::Static, &error, &tags);
                    None
                }
            },
            Err(message) => {
                report.fail(Phase::Static, "entry", message, None);
                None
            }
        }
    } else {
        report.phases.static_check = Status::Failed;
        None
    };
    report.finish_runtime();
    Ok(PreviewResult { report, png })
}

fn story_header(blueprint: &UiBlueprint) -> Option<fret_tooling::stories::StoryHeader> {
    let source = blueprint.source_snapshot(0)?;
    fret_tooling::stories::parse_story_header(std::str::from_utf8(source.bytes()).ok()?).ok()
}

pub(super) fn skin_entry(
    uri: &AssetUri,
    compiled: &Arc<CompiledModule>,
    entry: &str,
    mount_entry: &str,
    options: &PreviewOptions,
) -> CliResult<PreviewReport> {
    let mut report = PreviewReport::new(uri, options)?;
    report.entry = Some(entry.into());
    report.phases.static_check = Status::Passed;
    report.phases.interaction = Some(Status::Limited);
    let manifest = compiled.manifest(mount_entry)?;
    render_entry(
        &mut report,
        &Candidate::Source(compiled.documents()),
        compiled,
        &manifest,
        options,
        None,
        RenderMode::SkinSuite { mount_entry },
    )?;
    report.finish_runtime();
    Ok(report)
}

fn entry_name<'a>(
    blueprint: &'a UiBlueprint,
    explicit: Option<&'a str>,
) -> Result<&'a str, String> {
    if let Some(entry) = explicit {
        return Ok(entry);
    }
    let entries: Vec<_> = blueprint
        .declarations("template")
        .filter(|entry| entry.span.file_id == 0)
        .filter_map(|entry| entry.arg(0)?.as_str())
        .collect();
    match entries.as_slice() {
        [entry] => Ok(entry),
        [] => {
            Err("no template declared in the entry source; pass --entry to select an import".into())
        }
        _ => Err(format!(
            "select a template with --entry ({})",
            entries.join(", ")
        )),
    }
}

enum RenderMode<'a> {
    Preview {
        text_scale: bool,
        unscaled: Option<&'a oracle::TextScaleSample>,
    },
    SkinSuite {
        mount_entry: &'a str,
    },
}

fn render_entry(
    report: &mut PreviewReport,
    candidate: &Candidate<'_>,
    compiled: &Arc<CompiledModule>,
    manifest: &BlueprintManifest,
    options: &PreviewOptions,
    patch_mount: Option<&mut Option<PatchPreview>>,
    mode: RenderMode<'_>,
) -> CliResult<Option<Vec<u8>>> {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let fixture = &report.fixture;
    let warmup = fixture.frames;
    let blueprint = candidate.source();
    let locale = fixture.install_locale(&mut tree, &mut store);
    let entry = match mode {
        RenderMode::Preview { .. } => report
            .entry
            .as_deref()
            .expect("the entry has been validated"),
        RenderMode::SkinSuite { mount_entry } => mount_entry,
    };
    let tags = compiled.custom_tags();
    let stress = match options.stress_variant {
        Some(variant) => match stress::synthesize(compiled, entry, variant) {
            Ok(fixture) => Some(fixture),
            Err(error) => {
                report.blueprint_error(Phase::Mount, &error, tags);
                return Ok(None);
            }
        },
        None => None,
    };
    let mut mock = stress
        .as_ref()
        .map_or_else(BTreeSet::new, |stress| stress.install_host_data(&mut store));
    report.synthesis = stress.as_ref().map(|stress| Synthesis {
        host_paths: mock.len(),
        limits: stress.limits.clone(),
    });
    mock.extend(fixture::install_data(
        &mut store,
        blueprint,
        manifest,
        options.data.as_ref(),
    )?);
    let mut viewport = ViewportMetrics::new(options.size.map(|n| n as f32));
    viewport.root_font_size *= options.text_scale;
    let mut mount = MountOptions {
        track_changes: true,
        environment: EnvironmentScope::Initial(fixture.environment(viewport)),
        ..MountOptions::default()
    };
    let mut base = BaseRuntime::default();
    let mounted = match candidate {
        Candidate::Source(_) => compiled.mount(&mut tree, &mut store, entry, mount),
        Candidate::Draft {
            draft,
            policy,
            namespace,
        } => {
            mount.namespace.clone_from(namespace);
            match draft.mount_with_tags(&mut tree, &mut store, entry, mount, policy, tags) {
                Ok(mounted) => Ok(mounted),
                Err(issues) => {
                    for issue in issues {
                        report.fail(Phase::Mount, "draft_validation", issue.to_string(), None);
                    }
                    return Ok(None);
                }
            }
        }
    };
    let mut mounted = match mounted.and_then(|mut mounted| {
        if let Some(stress) = &stress
            && let Some(synthesis) = &mut report.synthesis
        {
            synthesis
                .limits
                .extend(stress.install_local_state(&mounted, &mut store));
        }
        fixture.apply_named_themes(blueprint, &mut mounted, &mut tree, &mut store)?;
        base.attach(&mut tree, &mut store, &mounted)?;
        Ok(mounted)
    }) {
        Ok(mounted) => mounted,
        Err(error) => {
            report.blueprint_error(Phase::Mount, &error, tags);
            return Ok(None);
        }
    };

    let mut text = fixture::text_cache();
    let work = report
        .metrics
        .as_ref()
        .map(|_| FrameWork::start(&mut tree, &mut text));
    let mut paint_cache = PaintCache::new();
    let skin_suite = matches!(mode, RenderMode::SkinSuite { .. });
    let mut draw_list = DrawList::new();
    let [width, height] = viewport.size;
    let surface = UiSurface::Offscreen {
        width,
        height,
        scale_factor: options.scale,
    };
    let root = mounted.root();
    let _ = tree.node_mut(root).map(|mut node| {
        node.edit_style(|style| {
            style.width = fret_core::layout::Length::Percent(100.0);
            style.height = fret_core::layout::Length::Percent(100.0);
            style.flex_direction = fret_core::layout::FlexDirection::Column;
            style.align_items = fret_core::layout::AlignItems::START;
        })
    });
    let input = SurfaceFrameInput::new(root, viewport, options.scale, fixture.step_seconds())
        .for_surface(surface);
    let mut probe = probe::PreviewProbe {
        runtime: SurfaceFrame {
            tree: &mut tree,
            store: &mut store,
            text: &mut text,
            paint_cache: &mut paint_cache,
            draw_list: &mut draw_list,
        },
        base: &mut base,
        mounted: &mut mounted,
        input,
        work,
    };
    let settled = probe.settle(warmup);
    report.record_work(&mut probe, WorkStage::Resting);
    let settled = match settled {
        Ok(samples) => samples,
        Err(error) => {
            report.blueprint_error(Phase::Mount, &error, tags);
            return Ok(None);
        }
    };
    let mut renderer_warm = settled.idle.is_quiet();
    report.fixture.sampled_frames = settled.sampled_frames;
    report.record_oracle(settled.wake);
    if let Some(key) = &options.resting_border {
        if let Some(finding) = probe.runtime.tree.find_by_key(root, key).and_then(|node| {
            oracle::inspect_resting_border(probe.runtime.tree, node, Color::TRANSPARENT)
        }) {
            report.record_oracle(finding);
        } else {
            report.oracle.cannot_satisfy(
                vec!["resting_border".into()],
                "The requested node must have a painted resting border",
            );
        }
    }
    let probes_focus = options.focus.is_some() || options.probe_first_focus;
    let mut public_paint = PaintCache::new();
    let mut public_draw = DrawList::new();
    let mut public_extracted = probes_focus || (report.metrics.is_some() && renderer_warm);
    if public_extracted {
        probe.extract_public(&mut public_paint, &mut public_draw);
    }
    if renderer_warm {
        report.inspect_resting(&mut probe, &public_draw);
    }
    let mut focus_sample = None;
    if probes_focus {
        let baseline = oracle::FocusBaseline::capture_with_dpi(
            probe.runtime.tree,
            probe.runtime.tree.node_ids(),
            options.scale,
        );
        public_extracted = false;
        let focused = match probe.focus(options.focus.as_deref()) {
            Ok(focused) => focused,
            Err(error) => {
                report.blueprint_error(Phase::Mount, &error, tags);
                return Ok(None);
            }
        };
        let focus_settlement = if focused || report.metrics.is_some() {
            let settled = probe.settle(warmup);
            report.record_work(&mut probe, WorkStage::Focus);
            let settled = match settled {
                Ok(samples) => samples,
                Err(error) => {
                    report.blueprint_error(Phase::Mount, &error, tags);
                    return Ok(None);
                }
            };
            renderer_warm = settled.idle.is_quiet();
            Some(settled)
        } else {
            None
        };
        if let Some(settled) = focus_settlement.filter(|_| focused) {
            report.fixture.sampled_frames = settled.sampled_frames;
            let tree = &*probe.runtime.tree;
            let key = tree
                .focused()
                .and_then(|node| oracle::public_key(tree, node))
                .filter(|&key| options.focus.as_deref() == Some(key));
            let repro = OracleRepro {
                steps: vec![
                    key.map_or_else(
                        || "Move keyboard focus using Tab".into(),
                        |key| format!("Move keyboard focus to {key:?} using Tab"),
                    ),
                    "Advance the surface to settlement".into(),
                ],
                ..report.fixture.oracle_repro()
            };
            let mut finding = settled.wake;
            finding.repro = Some(repro.clone());
            report.record_oracle(finding);
            focus_sample = Some((baseline, std::mem::take(&mut public_draw), repro));
        } else if options.focus.is_some() {
            report.oracle.cannot_satisfy(
                vec!["keyboard_focus".into(), "focus_indicator".into()],
                "The requested focus target could not receive keyboard focus",
            );
        }
    }
    if focus_sample.is_some() {
        public_paint.enable_damage_tracking();
    }
    if !public_extracted && (!skin_suite || focus_sample.is_some()) {
        probe.extract_public(&mut public_paint, &mut public_draw);
    }
    if let Some((baseline, resting_draw, repro)) = focus_sample {
        if let Some(mut finding) = oracle::inspect_focus(
            probe.runtime.tree,
            root,
            Rect::new(0.0, 0.0, width, height),
            &baseline,
            &public_paint,
            Color::TRANSPARENT,
        ) {
            finding.repro = Some(repro.clone());
            report.record_oracle(finding);
        }
        if let Some(mut finding) = oracle::inspect_drawlist_focus(
            probe.runtime.tree,
            root,
            Rect::new(0.0, 0.0, width, height),
            &resting_draw,
            &public_draw,
            &public_paint,
            Color::TRANSPARENT,
        ) {
            finding.repro = Some(repro);
            report.record_oracle(finding);
        }
    }
    report.phases.mount = Status::Passed;
    if matches!(
        mode,
        RenderMode::Preview {
            text_scale: true,
            ..
        }
    ) {
        report.text_sample = Some(oracle::TextScaleSample::capture_with_authored_font_sizes(
            probe.runtime.tree,
            root,
            probe.runtime.text,
            probe.runtime.draw_list,
            viewport.root_font_size,
            options.scale,
            |node| {
                probe
                    .mounted
                    .active_prop(probe.runtime.store, node, "font-size")
                    .is_some()
            },
        ));
    }
    let missing = fixture::missing_host_data(manifest, probe.runtime.store, &mock);
    fixture::report_limits(report, &missing, &locale);
    let locations = inspect::collect_layout(
        report,
        probe.runtime.tree,
        probe.runtime.store,
        probe.mounted,
        probe.base,
        probe.runtime.text,
        inspect::LayoutFixture {
            blueprint,
            root_font_size: viewport.root_font_size,
            text_scale: options.text_scale,
            audit_bounds: options.audit.then(|| Rect::new(0.0, 0.0, width, height)),
            high_contrast: matches!(options.theme, PreviewTheme::HighContrast),
        },
    );
    for finding in oracle::inspect_geometry(probe.runtime.tree, root, probe.base) {
        report.record_oracle(finding);
    }
    for finding in oracle::inspect_long_overlay_scrollability(
        probe.runtime.tree,
        root,
        probe.base,
        Rect::new(0.0, 0.0, width, height),
        2,
    ) {
        report.record_oracle(finding);
    }
    if let RenderMode::Preview { unscaled, .. } = mode
        && options.text_scale == 2.0
    {
        if let (Some(unscaled), Some(scaled)) = (unscaled, report.text_sample.take()) {
            let layout_failures = report
                .issues
                .iter()
                .filter(|issue| issue.phase == Phase::Layout)
                .count();
            let mut finding = oracle::inspect_text_scale(unscaled, &scaled, layout_failures);
            let mut repro = report.fixture.oracle_repro();
            repro
                .steps
                .push("Present a separate 1× control fixture before checking 2×".into());
            finding.repro = Some(repro);
            report.record_oracle(finding);
        } else {
            report.oracle.limit(
                oracle::CoverageLimit::SurfaceUnavailable,
                "The 1× control fixture could not be presented for comparison",
            );
        }
    }
    let mut accessibility = Accessibility::default();
    accessibility.set_active(true);
    let target = GraftTarget {
        tree_id: TreeId::ROOT,
        scale: f64::from(options.scale),
    };
    let updates = accessibility.update(probe.runtime.tree, root, probe.runtime.text, target);
    inspect::collect_accessibility(
        report,
        probe.runtime.tree,
        &locations,
        inspect::NameBindings {
            store: probe.runtime.store,
            mounted: probe.mounted,
            missing: &missing,
        },
        &accessibility,
        &updates,
    );
    if skin_suite {
        interaction::inspect(
            report,
            &mut probe,
            &locations,
            accessibility,
            target,
            updates,
        );
        report.record_work(&mut probe, WorkStage::Interaction);
        report.limit(PIXEL_PHASE, "headless_suite", "rasterization", None);
        return Ok(None);
    }
    if options.overlay {
        let marks = oracle::overlay_marks(
            &report.oracle.findings,
            report.fixture.pixel_size,
            options.scale,
        );
        oracle::append_overlay(&mut public_draw, &marks, options.scale);
        report.overlay = Some(marks);
    }
    let png = pixels::capture(
        report,
        surface,
        &mut public_draw,
        probe.runtime.text,
        options.png,
        renderer_warm,
    );
    if patch_mount.is_none() && (options.check_interactive || options.audit) {
        interaction::inspect_preview_oracles(report, &mut probe);
        report.record_work(&mut probe, WorkStage::Interaction);
    }
    if let Some(patch_mount) = patch_mount {
        if probe.work.is_some() {
            tree.set_observer(None);
        }
        *patch_mount = Some(PatchPreview {
            tree,
            store,
            mount: mounted,
        });
    }
    Ok(png)
}

pub(super) fn run(args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    run_with_defaults(args, false)
}

pub(super) fn run_with_defaults(
    mut args: impl Iterator<Item = OsString>,
    skin_check: bool,
) -> CliResult<bool> {
    let mut options = PreviewOptions {
        probe_first_focus: skin_check,
        ..PreviewOptions::default()
    };
    let mut sources = Sources::default();
    let mut input = None;
    let mut output = None;
    let mut data = None;
    let mut check = skin_check;
    let mut json = false;
    let mut suite = None;
    while let Some(arg) = args.next() {
        let mut value = || next(&mut args, &arg);
        match arg.to_str() {
            Some("-h" | "--help") => {
                if skin_check {
                    println!("{}", crate::skin::USAGE);
                }
                println!("{USAGE}");
                return Ok(true);
            }
            Some("--root" | "--package" | "--builtin") => {
                source_option(&mut sources, &arg, &mut args)?;
            }
            Some("--entry") => set_once(&mut options.entry, utf8(value()?)?, "--entry")?,
            Some("-o" | "--output" | "--out") => {
                set_once(&mut output, PathBuf::from(value()?), "--output")?;
            }
            Some("--overlay") => {
                set_once(&mut output, PathBuf::from(value()?), "--overlay/--output")?;
                options.overlay = true;
                options.audit = true;
            }
            Some("--oracle") => options.audit = true,
            Some("--trace") => options.trace = true,
            Some("--data") => set_once(&mut data, PathBuf::from(value()?), "--data")?,
            Some("--check") => check = true,
            Some("--suite") if skin_check => {
                let name = utf8(value()?)?;
                if name != "l1-l2" {
                    return Err("expected --suite l1-l2".into());
                }
                set_once(&mut suite, name, "--suite")?;
            }
            Some("--json") if skin_check => json = true,
            Some("--rtl") => options.rtl = true,
            Some("--pseudo-l10n") => options.pseudo_l10n = true,
            Some("--size") => options.size = logical_size(&utf8(value()?)?)?,
            Some("--scale") => options.scale = utf8(value()?)?.parse()?,
            Some("--text-scale") => options.text_scale = utf8(value()?)?.parse()?,
            Some("--focus") => set_once(&mut options.focus, utf8(value()?)?, "--focus")?,
            Some("--resting-border") => set_once(
                &mut options.resting_border,
                utf8(value()?)?,
                "--resting-border",
            )?,
            Some("--theme") => {
                options.theme = match utf8(value()?)?.as_str() {
                    "light" => PreviewTheme::Light,
                    "dark" => PreviewTheme::Dark,
                    "high-contrast" | "high_contrast" => PreviewTheme::HighContrast,
                    _ => return Err("expected --theme light, dark, or high-contrast".into()),
                };
            }
            Some("--backend") => {
                options.backend = match utf8(value()?)?.as_str() {
                    "cpu" => PreviewBackend::Cpu,
                    "gpu" => PreviewBackend::Gpu,
                    _ => return Err("expected --backend cpu or gpu".into()),
                };
            }
            Some("--format") => {
                json = match utf8(value()?)?.as_str() {
                    "human" => false,
                    "json" => true,
                    _ => return Err("expected --format human or json".into()),
                };
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {arg:?}").into());
            }
            _ => set_once(&mut input, PathBuf::from(arg), "input")?,
        }
    }

    let input = input.ok_or(USAGE)?;
    options.data = data.as_deref().map(read_mock).transpose()?;
    options.png = output.is_some();
    options.check_interactive = check;
    if options.overlay && matches!(options.backend, PreviewBackend::Gpu) {
        return Err("--overlay requires --backend cpu".into());
    }
    let (files, input) = sources.resolve(&input)?;
    let uri = files.project_uri(&input)?;
    if suite.is_some() {
        if options.png || matches!(options.backend, PreviewBackend::Gpu) {
            return Err(
                "--suite l1-l2 requires headless checking without --output or --backend gpu".into(),
            );
        }
        options.probe_first_focus = false;
        let mut provider = files.into_provider()?;
        return crate::skin::check_suite(&mut *provider, &uri, &options, json);
    }
    let baseline = if check {
        load_audit_baseline(&files, &uri)?
    } else {
        None
    };
    let mut provider = files.into_provider()?;
    let PreviewResult { mut report, png } = preview_uri(&mut *provider, &uri, &options)?;
    if let Some((baseline, file, today)) = baseline {
        report.apply_baseline(&baseline, &file, today);
    }
    if let (Some(path), Some(bytes)) = (output, png) {
        fs::write(path, bytes)?;
    }
    let mut stdout = io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut stdout, &report)?;
        writeln!(stdout)?;
    } else {
        report.write_text(&mut stdout)?;
    }
    Ok(if check {
        !report.has_failures()
    } else {
        !report.phases.cannot_preview()
    })
}

fn load_audit_baseline(
    files: &crate::files::Files,
    uri: &AssetUri,
) -> CliResult<Option<(AuditBaseline, String, AuditDate)>> {
    let Some(path) = files.disk_path(uri) else {
        return Ok(None);
    };
    let Ok(relative) = path.strip_prefix(files.root()) else {
        return Ok(None);
    };
    let Some(file) = relative.to_str() else {
        return Ok(None);
    };
    let path = files.root().join(AUDIT_BASELINE_FILE_NAME);
    let bytes = match crate::files::read_source(files.root(), &path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{AUDIT_BASELINE_FILE_NAME}: {error}").into()),
    };
    let baseline = AuditBaseline::parse(std::str::from_utf8(&bytes)?)
        .map_err(|error| format!("{AUDIT_BASELINE_FILE_NAME}: {error}"))?;
    let today = AuditDate::from_unix_days(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() / 86_400,
    )?;
    Ok(Some((
        baseline,
        file.replace(std::path::MAIN_SEPARATOR, "/"),
        today,
    )))
}

pub(super) fn read_mock(path: &Path) -> CliResult<Value> {
    let file = fs::File::open(path)?;
    serde_json::from_reader(io::BufReader::new(file))
        .map_err(|error| format!("{}: {error}", path.display()).into())
}

pub(super) fn logical_size(input: &str) -> CliResult<[u32; 2]> {
    let (width, height) = input
        .split_once('x')
        .ok_or("expected --size WIDTHxHEIGHT")?;
    Ok([width.parse()?, height.parse()?])
}

#[cfg(test)]
mod tests {
    use fret_core::NodeKind;
    use fret_data::{
        asset::{AssetBytes, MemoryAssetProvider},
        parse_blueprint,
    };
    use fret_tooling::{Source, SourceOverlay};
    use serde_json::json;

    use super::*;

    #[test]
    fn overlay_story_switches_imported_background_and_text_tokens() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let sources = Sources {
            root: Some(root),
            builtin: true,
            ..Sources::default()
        };
        let (files, input) = sources
            .resolve(Path::new("registries/stories/app/overlays.fret"))
            .unwrap();
        let uri = files.project_uri(&input).unwrap();
        let mut assets = files.into_provider().unwrap();
        let LoadOutcome::Ready(blueprint) = load_blueprint(&mut *assets, &uri).unwrap() else {
            panic!("official story should load");
        };
        let compiled = blueprint.clone().compile(&standard_tags()).unwrap();
        let viewport = ViewportMetrics::new([720.0, 760.0]);
        for (theme, background, text) in [
            (PreviewTheme::Light, "#FAFAFA", "#1F1F1F"),
            (PreviewTheme::Dark, "#121212", "#F5F5F5"),
            (PreviewTheme::HighContrast, "#000000", "#FFFFFF"),
        ] {
            let options = PreviewOptions {
                theme,
                size: [720, 760],
                ..PreviewOptions::default()
            };
            let fixture = Fixture::new(&options).unwrap();
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let mut mounted = compiled
                .mount(
                    &mut tree,
                    &mut store,
                    "Story",
                    MountOptions {
                        environment: EnvironmentScope::Initial(fixture.environment(viewport)),
                        ..Default::default()
                    },
                )
                .unwrap();
            fixture
                .apply_named_themes(&blueprint, &mut mounted, &mut tree, &mut store)
                .unwrap();
            let caption = tree.node_ids().find(|&node| {
                matches!(tree.kind(node), Some(NodeKind::Text(label)) if label.starts_with("Last action:"))
            }).unwrap();
            let stage = tree.parent(caption).unwrap();
            assert_eq!(
                tree.style(stage).unwrap().background,
                Color::from_hex(background).unwrap(),
                "{theme:?}"
            );
            assert_eq!(
                tree.style(caption).unwrap().text_color,
                Color::from_hex(text).unwrap(),
                "{theme:?}"
            );
        }
    }

    #[test]
    fn preview_diff_tracks_overlay_geometry_and_names_without_publishing() {
        let mut assets = MemoryAssetProvider::default();
        let uri = AssetUri::new("main.fret").unwrap();
        assets
            .insert(
                uri.as_str(),
                AssetBytes::Static(
                    br#"@fret(1)
            import "caption.fret" as parts
            template Main { parts::Caption(); }
        "#,
                ),
            )
            .unwrap();
        let caption = "caption.fret";
        let original = assets
            .insert(
                caption,
                AssetBytes::Static(
                    br#"@fret(1)
            export template Caption { text &caption("Before") { key: "caption"; width: 72px; height: 24px; } }
        "#,
                ),
            )
            .unwrap();
        let options = PreviewOptions {
            size: [128, 64],
            ..PreviewOptions::default()
        };
        let before = preview_uri(&mut assets, &uri, &options).unwrap().report;
        let sources = BTreeMap::from([(
            caption.into(),
            Source::new(
                caption,
                r#"@fret(1)

export template Caption {
    text &caption {
        key: "caption"
        value: "After"
        width: 96px
        height: 24px
    }
}
"#,
            ),
        )]);
        let after = preview_uri(
            &mut SourceOverlay {
                provider: &mut assets,
                sources: &sources,
            },
            &uri,
            &options,
        )
        .unwrap()
        .report;
        assert!(!before.has_failures(), "{before:#?}");
        assert!(!after.has_failures(), "{after:#?}");
        let changes = serde_json::to_value(diff(&before, &after)).unwrap();
        let geometry = changes["layout"].as_array().unwrap();
        let caption_change = geometry
            .iter()
            .find(|change| change["before"]["key"] == "caption")
            .unwrap();
        assert_eq!(caption_change["before"]["rect"]["width"], 72.0);
        assert_eq!(caption_change["after"]["rect"]["width"], 96.0);
        let semantics = changes["semantics"].as_array().unwrap();
        assert_eq!(semantics.len(), 1, "{changes}");
        assert_eq!(semantics[0]["node"], caption_change["node"]);
        assert_eq!(semantics[0]["before"]["name"], "Before");
        assert_eq!(semantics[0]["after"]["name"], "After");
        assert_eq!(assets.revision(caption), Some(original));
        let fresh = preview_uri(&mut assets, &uri, &options).unwrap().report;
        assert_eq!(
            serde_json::to_value(diff(&before, &fresh)).unwrap(),
            json!({"layout": [], "semantics": []})
        );
    }

    #[test]
    fn preview_draft_enforces_the_callers_namespace_and_host_read_policy() {
        let mut assets = MemoryAssetProvider::default();
        let uri = AssetUri::new("draft.fret").unwrap();
        let draft = BlueprintDraft::new(
            parse_blueprint(
                r#"@fret(1)

extern host_caption: String = "host.caption"
template Main {
    text &caption {
        value: host_caption
        width: 96px
        height: 24px
    }
}
"#,
            )
            .unwrap(),
        );
        let options = PreviewOptions {
            size: [128, 64],
            data: Some(json!({"host.caption": "Draft"})),
            png: true,
            ..PreviewOptions::default()
        };
        let namespace = MountId("ai.preview".into());
        let mut policy = SandboxPolicy::for_mount(namespace.clone());
        let denied = preview_draft(
            &mut assets,
            &uri,
            &draft,
            &options,
            &policy,
            Some(namespace.clone()),
        )
        .unwrap();
        assert_eq!(
            denied.report.phases.static_check,
            Status::Passed,
            "{denied:#?}"
        );
        assert_eq!(denied.report.phases.mount, Status::Failed, "{denied:#?}");
        assert!(denied.report.issues.iter().any(
            |issue| issue.kind == "draft_validation" && issue.message.contains("host.caption")
        ));
        assert!(denied.png.is_none());
        policy.allow_read("host.caption");
        let allowed = preview_draft(
            &mut assets,
            &uri,
            &draft,
            &options,
            &policy,
            Some(namespace),
        )
        .unwrap();
        assert!(!allowed.report.has_failures(), "{allowed:#?}");
        assert!(allowed.png.is_some());
        assert_eq!(assets.revision(uri.as_str()), None);
    }
}
