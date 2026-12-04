//! Linked template choreography and the commit-time visual clock.

use std::{collections::BTreeSet, num::NonZeroU32, ops::Range, sync::Arc, time::Duration};

use fret_core::behaviors::MaterialParam as MaterialChannel;

use crate::expr::{CompiledExpr, EvalScratch, NativeMatchDomain, PathAccessError};
use crate::value::ValueSlots;

use super::*;

mod runtime;
#[path = "../native/choreography.rs"]
pub(crate) mod syntax;
pub(crate) use runtime::{Candidate, Channel, Event, Generation, Origin, Pose, Prepared, Runtime};

const MAX_AUTHORED_TIME: Duration = Duration::from_secs(60);

pub(crate) fn cue_dependencies<'a>(
    source: &'a UiBlueprint,
    declaration: &'a Node,
) -> impl Iterator<Item = Result<ManifestEntry>> + 'a {
    declaration
        .children
        .iter()
        .flat_map(|edge| &edge.children)
        .filter(|item| item.tag == "cue")
        .map(|item| {
            let entry = item.require_arg(0)?;
            let cue = entry.need(cue_spec(source, entry, item, true)?, "expected a cue asset")?;
            Ok(ManifestEntry {
                name: cue.cue.0,
                span: entry.span,
                channel: None,
                instance_local: false,
                local_declaration: None,
            })
        })
}

#[cfg(test)]
mod tests;

/// Limits charged before allocating the corresponding compiled columns.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub edge_slots: usize,
    pub tracks: usize,
    pub markers: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Phase {
    Enter,
    Exit,
}

#[derive(Clone, Copy, Debug, Default)]
enum Handoff {
    #[default]
    Immediate,
    WaitExit,
    Overlap(Duration),
}

#[derive(Debug)]
struct Track {
    site: SmolStr,
    phase: Phase,
    at: Duration,
    duration: Duration,
    curve: Curve,
    kind: TrackKind,
}

#[derive(Debug)]
enum TrackKind {
    Play(Arc<[AuthoredTrack]>),
    Transition(MotionProperty),
}

/// Static within a linked choreography, including repeated uses of keyframes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct MarkerId(usize);

#[derive(Debug)]
struct Marker {
    id: MarkerId,
    track: Option<usize>,
    at: Duration,
    event: AuthoredMarkerEvent,
    terminal: bool,
}

/// Handle index built from the complete template body, before any edge is linked.
#[derive(Default)]
pub(crate) struct Targets(FxHashMap<SmolStr, Option<SmolStr>>);

impl Targets {
    /// `proved_site` supplies the compiler's retained identity for a node or a
    /// keyed Presence boundary. The full authored path must stay in one instance.
    pub(crate) fn index(
        body: &[Node],
        mut proved_site: impl FnMut(&Node) -> Option<SmolStr>,
    ) -> Self {
        let mut targets = Self::default();
        let mut scopes = vec![(body, true)];
        while let Some((nodes, eligible)) = scopes.pop() {
            for node in nodes {
                let within_instance = eligible
                    && !matches!(
                        node.tag.as_str(),
                        "for" | "virtual-for" | "slot" | "render-slot" | "use"
                    );
                let boundary = matches!(
                    node.tag.as_str(),
                    "if" | "else-if" | "else" | "match" | "match-arm"
                ) || node.prop("when").is_some();
                let handle = node.text("@handle");
                let site = if within_instance && (boundary || handle.is_some()) {
                    proved_site(node)
                } else {
                    None
                };
                let child_scope = within_instance && (!boundary || site.is_some());
                if let Some(handle) = handle {
                    targets
                        .0
                        .entry(handle.into())
                        .and_modify(|site| *site = None)
                        .or_insert(site);
                }
                if !node.children.is_empty() && node.tag != "@choreography" {
                    scopes.push((&node.children, child_scope));
                }
            }
        }
        targets
    }

    pub(crate) fn get(&self, handle: &str) -> Option<SmolStr> {
        self.0.get(handle)?.clone()
    }
}

/// Case names index a dense matrix of exact edges and one wildcard column.
/// An edge ID indexes parallel columns and slices of shared track/marker storage.
#[derive(Debug)]
pub(crate) struct Program {
    cases: FxHashMap<SmolStr, usize>,
    exact: Box<[Option<NonZeroU32>]>,
    wildcard: Box<[Option<NonZeroU32>]>,
    handoffs: Vec<Handoff>,
    edge_tracks: Vec<Range<usize>>,
    edge_markers: Vec<Range<usize>>,
    tracks: Vec<Track>,
    markers: Vec<Marker>,
    span: SourceSpan,
}

impl Program {
    pub(crate) fn remaining(&self, limits: Limits) -> Limits {
        Limits {
            edge_slots: limits.edge_slots - self.exact.len() - self.wildcard.len(),
            tracks: limits.tracks - self.tracks.len(),
            markers: limits.markers - self.markers.len(),
        }
    }

    pub(crate) fn targets(&self) -> impl Iterator<Item = &SmolStr> {
        self.tracks.iter().map(|track| &track.site)
    }

    pub(crate) fn writers(&self) -> impl Iterator<Item = (&SmolStr, MotionProperty)> {
        self.tracks.iter().flat_map(|track| {
            track.kind.properties().flat_map(move |property| {
                writer_channels(property)
                    .into_iter()
                    .map(|lane| (&track.site, lane))
            })
        })
    }

    /// `target_site` resolves a same-instance singleton handle, with its enclosing keyed
    /// Presence identities already proved. Return `None` for foreign or recurring handles.
    pub(crate) fn link(
        declaration: &Node,
        domain: &NativeMatchDomain,
        source: &UiBlueprint,
        keyframes: &Keyframes,
        sandbox: Option<&Sandbox>,
        limits: Limits,
        mut target_site: impl FnMut(&str) -> Option<SmolStr>,
    ) -> Checked<Self> {
        let span = declaration.span;
        let NativeMatchDomain::Enum {
            name,
            cases,
            nullable: false,
        } = domain
        else {
            return fail(span, "choreography requires a non-null enum").map_err(Into::into);
        };
        span.ensure(
            !cases.is_empty() && cases.iter().all(|case| case.payload.is_none()),
            "choreography requires a unit-only enum",
        )?;
        let count = cases.len();
        let exact_slots = count
            .checked_mul(count)
            .filter(|slots| {
                slots
                    .checked_add(count)
                    .is_some_and(|slots| slots <= limits.edge_slots)
            })
            .ok_or_else(|| invalid(span, "choreography edge table limit exceeded"))?;
        let cases: FxHashMap<_, _> = cases
            .iter()
            .enumerate()
            .map(|(index, case)| (case.name.clone(), index))
            .collect();
        span.ensure(cases.len() == count, "duplicate choreography enum case")?;
        let mut program = Self {
            cases,
            exact: vec![None; exact_slots].into(),
            wildcard: vec![None; count].into(),
            handoffs: Vec::new(),
            edge_tracks: Vec::new(),
            edge_markers: Vec::new(),
            tracks: Vec::new(),
            markers: Vec::new(),
            span,
        };
        for edge in &declaration.children {
            let from = edge
                .prop("from")
                .ok_or_else(|| invalid(edge.span, "missing edge source"))?;
            let to = edge
                .prop("to")
                .ok_or_else(|| invalid(edge.span, "missing edge destination"))?;
            let index = |entry: &Entry| {
                let label = entry.require_text("expected enum case")?;
                let label = if let Some((qualifier, label)) = label.rsplit_once("::") {
                    entry.span.ensure(
                        qualifier == name
                            || source.canonical_name(entry.span.file_id, qualifier)
                                == name.as_str(),
                        "edge case belongs to a different enum",
                    )?;
                    label
                } else {
                    label
                };
                entry.need(
                    program.cases.get(label).copied(),
                    "unknown choreography enum case",
                )
            };
            let to = index(to)?;
            let slot = if from.as_str() == Some("*") {
                &mut program.wildcard[to]
            } else {
                let from = index(from)?;
                &mut program.exact[from * count + to]
            };
            edge.span
                .ensure(slot.is_none(), "duplicate choreography edge")?;
            let id = u32::try_from(program.handoffs.len())
                .ok()
                .and_then(|index| index.checked_add(1))
                .and_then(NonZeroU32::new)
                .ok_or_else(|| invalid(edge.span, "choreography edge ID limit exceeded"))?;
            *slot = Some(id);
            let handoff = match edge.text("handoff") {
                None => Handoff::Immediate,
                Some("wait-exit") => Handoff::WaitExit,
                Some("overlap") => Handoff::Overlap(time(edge, "overlap", None, sandbox)?),
                _ => return Err(invalid(edge.span, "unknown choreography handoff").into()),
            };
            let tracks = program.tracks.len();
            let markers = program.markers.len();
            let mut writers = BTreeSet::new();
            for item in &edge.children {
                if item.tag == "cue" {
                    let entry = item.require_arg(0)?;
                    let cue =
                        entry.need(cue_spec(source, entry, item, true)?, "expected a cue asset")?;
                    program.marker(
                        Marker {
                            id: MarkerId(0),
                            track: None,
                            at: time(item, "at", None, sandbox)?,
                            event: AuthoredMarkerEvent::Cue(cue),
                            terminal: false,
                        },
                        entry.span,
                        sandbox,
                        limits.markers,
                    )?;
                    continue;
                }
                let handle = item
                    .prop("target")
                    .ok_or_else(|| invalid(item.span, "missing choreography target"))?;
                let site = handle.need(
                    target_site(handle.require_text("expected a target handle")?),
                    "choreography target must resolve to a unique same-instance site",
                )?;
                let phase = match item.text("phase") {
                    None | Some("enter") => Phase::Enter,
                    Some("exit") => Phase::Exit,
                    _ => return Err(invalid(item.span, "expected enter or exit phase").into()),
                };
                let name = item.name()?;
                let duration = time(item, "duration", None, sandbox)?;
                let curve = item
                    .prop("curve")
                    .ok_or_else(|| invalid(item.span, "missing choreography curve"))?;
                let curve = curve.need(
                    easing(curve, std::iter::empty()),
                    "unknown choreography curve",
                )?;
                let at = time(item, "at", Some(Duration::ZERO), sandbox)?;
                item.span.ensure(
                    at.checked_add(duration).is_some(),
                    "choreography track time exceeds the supported range",
                )?;
                let kind = match item.tag.as_str() {
                    "transition" => TrackKind::Transition(property(name, item.span)?),
                    "play" => {
                        let name = source.canonical_name(item.span.file_id, name);
                        let frames = keyframes.get(name.as_ref()).ok_or_else(|| {
                            invalid(item.span, format!("unknown keyframes `{name}`"))
                        })?;
                        let mut markers: Vec<_> = frames.markers.iter().collect();
                        // Keyframes store markers by time. A zero-duration play can collapse
                        // different offsets, so allocate IDs in authored order.
                        markers.sort_by_key(|marker| marker.span.start);
                        for marker in markers {
                            let at = Duration::try_from_secs_f64(
                                duration.as_secs_f64() * f64::from(marker.offset),
                            )
                            .unwrap_or(duration)
                            .min(duration);
                            program.marker(
                                Marker {
                                    id: MarkerId(0),
                                    track: Some(program.tracks.len()),
                                    at,
                                    event: marker.event.clone(),
                                    terminal: marker.offset == 1.0,
                                },
                                marker.span,
                                sandbox,
                                limits.markers,
                            )?;
                        }
                        TrackKind::Play(Arc::clone(&frames.tracks))
                    }
                    _ => return Err(invalid(item.span, "expected play or transition").into()),
                };
                for property in kind.properties() {
                    for lane in writer_channels(property) {
                        item.span.ensure(
                            writers.insert((site.clone(), phase, lane)),
                            "simultaneous choreography writers for one target property",
                        )?;
                    }
                }
                item.span.ensure(
                    program.tracks.len() < limits.tracks,
                    "choreography track limit exceeded",
                )?;
                program.tracks.push(Track {
                    site,
                    phase,
                    at,
                    duration,
                    curve,
                    kind,
                });
            }
            program.handoffs.push(handoff);
            program.edge_tracks.push(tracks..program.tracks.len());
            program.edge_markers.push(markers..program.markers.len());
        }
        Ok(program)
    }

    fn edge(&self, from: usize, to: usize) -> Option<usize> {
        self.exact[from * self.wildcard.len() + to]
            .or(self.wildcard[to])
            .map(|id| (id.get() - 1) as usize)
    }

    /// Checks ownership of this declaration's cue assets and assigns their source order.
    fn marker(
        &mut self,
        mut marker: Marker,
        span: SourceSpan,
        sandbox: Option<&Sandbox>,
        limit: usize,
    ) -> Checked<()> {
        span.ensure(
            self.markers.len() < limit,
            "choreography marker limit exceeded",
        )?;
        if let (AuthoredMarkerEvent::Cue(cue), Some(sandbox)) = (&marker.event, sandbox) {
            sandbox.policy.check_asset(&cue.cue.0, span)?;
        }
        marker.id = MarkerId(self.markers.len());
        self.markers.push(marker);
        Ok(())
    }
}

impl TrackKind {
    fn properties(&self) -> impl Iterator<Item = MotionProperty> + '_ {
        let (transition, frames) = match self {
            Self::Transition(property) => (Some(*property), &[][..]),
            Self::Play(frames) => (None, frames.as_ref()),
        };
        transition
            .into_iter()
            .chain(frames.iter().map(|track| track.property))
    }
}

/// Shadow offsets and material vectors overlap their individual component writers.
fn writer_channels(property: MotionProperty) -> SmallVec<[MotionProperty; 4]> {
    match property {
        ShadowOffset => smallvec::smallvec![ShadowOffsetX, ShadowOffsetY],
        MaterialParam(param) if MaterialChannel::vec4(param.byte_offset()) == Some(param) => (0..4)
            .filter_map(|lane| MaterialChannel::float(param.byte_offset() + lane * 4))
            .map(MotionProperty::MaterialParam)
            .collect(),
        _ => smallvec::smallvec![property],
    }
}

fn time(
    node: &Node,
    name: &str,
    default: Option<Duration>,
    sandbox: Option<&Sandbox>,
) -> Result<Duration> {
    let Some(entry) = node.prop(name) else {
        return default.ok_or_else(|| invalid(node.span, format!("missing choreography {name}")));
    };
    let value = match &entry.value {
        Literal(value) => value.clone(),
        PropExpr::NativeExpression(text) => {
            let expression = CompiledExpr::compile_native_expr_with_access(text, |_| {
                Err(PathAccessError::InvalidPath)
            })
            .map_err(|_| invalid(entry.span, "expected a static choreography time"))?;
            entry.span.ensure(
                expression.dependencies().next().is_none() && expression.self_metrics() == 0,
                "expected a static choreography time",
            )?;
            let limits = sandbox.map_or_else(crate::sandbox::SandboxLimits::default, |sandbox| {
                sandbox.policy.limits
            });
            limits
                .check(
                    crate::sandbox::SandboxLimit::ExprOps,
                    expression.op_count(&mut |_| 1),
                    entry.span,
                )
                .map_err(|error| invalid(entry.span, error.to_string()))?;
            expression
                .evaluate_limited(
                    ValueSlots::dense(&[]),
                    None,
                    &mut EvalScratch::default(),
                    None,
                    limits.max_string_bytes,
                )
                .map_err(|error| invalid(entry.span, error.to_string()))?
        }
        _ => Null,
    };
    let millis = match value {
        I64(value) => Some(value as f64),
        UiValue::U64(value) => Some(value as f64),
        F64(value) => Some(value),
        _ => None,
    };
    entry.need(
        millis
            .and_then(|ms| Duration::try_from_secs_f64(ms / 1000.0).ok())
            .filter(|duration| *duration <= MAX_AUTHORED_TIME),
        "expected a static, non-negative choreography time of at most 60s",
    )
}
