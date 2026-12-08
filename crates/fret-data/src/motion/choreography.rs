//! Linked template choreography and the commit-time visual clock.

use std::{collections::BTreeSet, num::NonZeroU32, ops::Range, sync::Arc, time::Duration};

use fret_core::behaviors::MaterialParam as MaterialChannel;

use crate::expr::{CompiledExpr, EvalScratch, MatchDomain, PathAccessError};
use crate::value::ValueSlots;

use super::*;

mod runtime;
#[path = "../lowering/choreography.rs"]
pub(crate) mod syntax;
pub(crate) use runtime::{Candidate, Channel, Event, Generation, Origin, Pose, Prepared, Runtime};

const MAX_AUTHORED_TIME: Duration = Duration::from_secs(FINITE_MOTION_SECONDS);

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

/// Case names index the resolved transition matrix, with the diagonal omitted.
/// An edge ID indexes parallel columns and slices of shared track/marker storage.
#[derive(Debug)]
pub(crate) struct Program {
    cases: FxHashMap<SmolStr, usize>,
    edges: Box<[Option<NonZeroU32>]>,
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
            edge_slots: limits.edge_slots - self.edges.len() - 2 * self.cases.len(),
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
        domain: &MatchDomain,
        source: &UiBlueprint,
        keyframes: &Keyframes,
        sandbox: Option<&Sandbox>,
        limits: Limits,
        mut target_site: impl FnMut(&str) -> Option<SmolStr>,
    ) -> Checked<Self> {
        let span = declaration.span;
        let MatchDomain::Enum {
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
        let edge_slots = count
            .checked_mul(count - 1)
            .filter(|slots| {
                count
                    .checked_mul(2)
                    .and_then(|wildcards| slots.checked_add(wildcards))
                    .is_some_and(|slots| slots <= limits.edge_slots)
            })
            .ok_or_else(|| invalid(span, "choreography edge table limit exceeded"))?;
        let case_indices: FxHashMap<_, _> = cases
            .iter()
            .enumerate()
            .map(|(index, case)| (case.name.clone(), index))
            .collect();
        span.ensure(
            case_indices.len() == count,
            "duplicate choreography enum case",
        )?;
        let mut program = Self {
            cases: case_indices,
            edges: vec![None; edge_slots].into(),
            handoffs: Vec::new(),
            edge_tracks: Vec::new(),
            edge_markers: Vec::new(),
            tracks: Vec::new(),
            markers: Vec::new(),
            span,
        };
        let mut exits = vec![None; count];
        let mut entries = vec![None; count];
        for edge in &declaration.children {
            let from = program.edge_states(source, edge, name, "from")?;
            let to = program.edge_states(source, edge, name, "to")?;
            let id = u32::try_from(program.handoffs.len())
                .ok()
                .and_then(|index| index.checked_add(1))
                .and_then(NonZeroU32::new)
                .ok_or_else(|| invalid(edge.span, "choreography edge ID limit exceeded"))?;
            match (from, to) {
                (None, None) => {
                    return Err(invalid(edge.span, "`from * -> *` is not allowed").into());
                }
                (Some(from), None) => {
                    for index in from {
                        edge.span.ensure(
                            exits[index].replace(id).is_none(),
                            "duplicate choreography exit edge",
                        )?;
                    }
                }
                (None, Some(to)) => {
                    for index in to {
                        edge.span.ensure(
                            entries[index].replace(id).is_none(),
                            "duplicate choreography entry edge",
                        )?;
                    }
                }
                (Some(from), Some(to)) => {
                    let mut covered = false;
                    for from in from {
                        for &to in &to {
                            if let Some(slot) = edge_slot(count, from, to) {
                                edge.span.ensure(
                                    program.edges[slot].replace(id).is_none(),
                                    "duplicate choreography edge",
                                )?;
                                covered = true;
                            }
                        }
                    }
                    edge.span
                        .ensure(covered, "edge has no non-self transitions")?;
                }
            }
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
                        let frames = keyframes.resolve(source, item.require_arg(0)?)?;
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
        for (from, exit) in exits.into_iter().enumerate() {
            for (to, &entry) in entries.iter().enumerate() {
                let Some(slot) = edge_slot(count, from, to) else {
                    continue;
                };
                if program.edges[slot].is_some() {
                    continue;
                }
                if exit.is_some() && entry.is_some() {
                    let from = &cases[from].name;
                    let to = &cases[to].name;
                    return Err(invalid(
                        span,
                        format!("ambiguous choreography edge for {from} -> {to}. Add an explicit `from {from} -> {to}` edge"),
                    ).into());
                }
                program.edges[slot] = exit.or(entry);
            }
        }
        Ok(program)
    }

    fn edge_states(
        &self,
        source: &UiBlueprint,
        edge: &Node,
        enum_name: &str,
        side: &str,
    ) -> Result<Option<SmallVec<[usize; 4]>>> {
        let mut entries = edge.entries.iter().filter(|entry| entry.field() == side);
        let first = need(
            entries.next(),
            edge.span,
            "missing choreography edge states",
        )?;
        if first.as_str() == Some("*") {
            first.span.ensure(
                entries.next().is_none(),
                "wildcard must be the only edge state",
            )?;
            return Ok(None);
        }
        let mut states = SmallVec::new();
        let mut seen = FxHashSet::default();
        for entry in std::iter::once(first).chain(entries) {
            for label in entry.require_text("expected enum case")?.split('|') {
                let label = if let Some((qualifier, label)) = label.rsplit_once("::") {
                    entry.span.ensure(
                        qualifier == enum_name
                            || source.canonical_name(entry.span.file_id, qualifier) == enum_name,
                        "edge case belongs to a different enum",
                    )?;
                    label
                } else {
                    label
                };
                let index = entry.need(
                    self.cases.get(label).copied(),
                    "unknown choreography enum case",
                )?;
                entry
                    .span
                    .ensure(seen.insert(index), "duplicate state in choreography edge")?;
                states.push(index);
            }
        }
        Ok(Some(states))
    }

    fn edge(&self, from: usize, to: usize) -> Option<usize> {
        let slot = edge_slot(self.cases.len(), from, to)?;
        self.edges[slot].map(|id| (id.get() - 1) as usize)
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

fn edge_slot(count: usize, from: usize, to: usize) -> Option<usize> {
    (from != to).then(|| from * (count - 1) + to - usize::from(to > from))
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
        PropExpr::Expression(text) => {
            let expression =
                CompiledExpr::compile_expr_with_access(text, |_| Err(PathAccessError::InvalidPath))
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

#[cfg(test)]
mod tests {
    use fret_core::input::{ChangeSource, SeatId};

    use super::*;
    use crate::expr::{EnumCase, ExprType};
    use crate::{ValueKind, parse_blueprint};

    const LIMITS: Limits = Limits {
        edge_slots: 20,
        tracks: 10,
        markers: 16,
    };
    fn origin() -> Origin {
        Origin {
            privacy_generation: 0,
            node: NodeId::default(),
            source: ChangeSource::Gamepad,
            seat: SeatId(3),
        }
    }

    fn domain() -> MatchDomain {
        MatchDomain::Enum {
            name: "Mode".into(),
            nullable: false,
            cases: ["A", "B", "C", "D"]
                .into_iter()
                .map(|name| EnumCase {
                    name: name.into(),
                    payload: None,
                })
                .collect(),
        }
    }

    fn linked(edges: &str, frames: &str, domain: &MatchDomain, limits: Limits) -> Checked<Program> {
        let source = format!(
            "@fret(1)\n{frames}\ntemplate App {{ choreography flow(mode) {{\n{edges}\n}} }}"
        );
        let parse = fret_syntax::parse(&source);
        assert!(parse.diagnostics().is_empty(), "{:?}", parse.diagnostics());
        let node = parse
            .root()
            .descendants()
            .find(|node| node.kind() == fret_syntax::SyntaxKind::Choreo)
            .unwrap();
        let declaration = syntax::lower(&node, 0, |node, name| {
            let literal = crate::expr::leaf_literal(node).unwrap();
            Ok(Entry {
                name: name.map(Into::into),
                span: SourceSpan::default(),
                annotation: None,
                value: literal.map_or_else(|| PropExpr::Expression(node.text().into()), Literal),
            })
        })?;
        assert_eq!(declaration.name()?, "flow");
        assert!(matches!(
            declaration.prop("observe").unwrap().value,
            PropExpr::Expression(_)
        ));
        let source = parse_blueprint(&format!("@fret(1)\n{frames}"))?;
        let frames = keyframes(&source, None, Arc::default())?;
        Program::link(
            &declaration,
            domain,
            &source,
            &frames,
            None,
            limits,
            |handle| match handle {
                "live" | "alias" => Some("presence/panel/live".into()),
                "outgoing" => Some("presence/old/outgoing".into()),
                "absent" => Some("presence/optional/absent".into()),
                _ => None,
            },
        )
    }

    fn ms(time: u64) -> Duration {
        Duration::from_millis(time)
    }
    fn pose(value: f32) -> Pose {
        Pose::new([value, 0.0, 0.0, 0.0]).unwrap()
    }

    #[derive(Default)]
    struct Visuals {
        outgoing: Option<Generation>,
        fail: bool,
    }

    impl Candidate for Visuals {
        fn generation(&mut self, site: &str, phase: Phase) -> Option<Generation> {
            match (site, phase) {
                ("presence/panel/live", Phase::Enter) => Some(Generation(1)),
                ("presence/panel/live", Phase::Exit) | ("presence/old/outgoing", Phase::Exit) => {
                    self.outgoing
                }
                _ => None,
            }
        }

        fn channel(&mut self, _: Generation, _: Phase, _: MotionProperty) -> Checked<Channel> {
            if self.fail {
                return Err(invalid(SourceSpan::default(), "candidate failed").into());
            }
            Ok(Channel {
                current: pose(0.0),
                resting: pose(1.0),
            })
        }

        fn theme_value(&mut self, _: Generation, _: Phase, _: &Entry) -> Checked<UiValue> {
            Ok(F64(0.25))
        }

        fn encode(&mut self, _: MotionProperty, value: &UiValue, _: SourceSpan) -> Checked<Pose> {
            let F64(value) = value else {
                panic!("expected scalar test value")
            };
            Ok(pose(*value as f32))
        }
    }

    #[derive(Default)]
    struct Observed {
        paint: Vec<(u64, Phase, Generation, f32)>,
        markers: Vec<(u64, MarkerId, Origin, Option<Generation>, SmolStr)>,
        released: Vec<(u64, Phase, Generation)>,
        settled: Vec<u64>,
        exits: Vec<(u64, Generation)>,
    }

    impl Observed {
        fn receive(&mut self, event: Event<'_>) -> bool {
            match event {
                Event::Paint {
                    epoch,
                    phase,
                    generation,
                    pose,
                    ..
                } => self.paint.push((epoch, phase, generation, pose.lanes()[0])),
                Event::Marker {
                    epoch,
                    id,
                    origin,
                    target,
                    event,
                } => {
                    let name = match event {
                        AuthoredMarkerEvent::Cue(cue) => cue.cue.0.clone(),
                        AuthoredMarkerEvent::Emit(name) => SmolStr::new(name),
                    };
                    self.markers.push((epoch, id, origin, target, name));
                }
                Event::Release {
                    epoch,
                    phase,
                    generation,
                    ..
                } => self.released.push((epoch, phase, generation)),
                Event::ReleaseExit { epoch, generation } => self.exits.push((epoch, generation)),
                Event::Settled { epoch } => self.settled.push(epoch),
            }
            true
        }

        fn names(&self) -> Vec<&str> {
            self.markers
                .iter()
                .map(|(_, _, _, _, name)| name.as_str())
                .collect()
        }
    }

    fn commit(
        runtime: &mut Runtime,
        program: &Program,
        candidate: &mut Visuals,
        observed: &mut Observed,
        (state, time, cap, reduced): (&str, u64, u64, bool),
    ) {
        let plan = runtime
            .prepare(program, &state.into(), ms(cap), candidate)
            .unwrap();
        assert!(runtime.commit(plan, ms(time), origin(), reduced, |event| {
            observed.receive(event)
        }));
    }

    #[test]
    fn exact_edges_preempt_wildcards_and_ids_dedup_within_an_epoch() {
        let program = linked(
            r#"
            from * -> B { cue("audio/wild") at 0ms }
            from Mode::A -> Mode::B {
                cue("audio/late") at 20ms
                cue("audio/first", param: 0.75, haptic: "light") at 0ms
                cue("audio/tie") at 0ms
            }
        "#,
            "",
            &domain(),
            LIMITS,
        )
        .unwrap();
        let (mut runtime, mut candidate, mut observed) =
            (Runtime::default(), Visuals::default(), Observed::default());
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("A", 100, 100, false),
        );
        assert!(observed.markers.is_empty());
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("B", 110, 100, false),
        );
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("B", 112, 100, false),
        );
        assert_eq!(observed.names(), ["audio/first", "audio/tie"]);
        assert!(!runtime.advance(ms(150), false, |event| observed.receive(event)));
        assert!(!runtime.advance(ms(150), false, |event| observed.receive(event)));
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("C", 150, 100, false),
        );
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("B", 150, 100, false),
        );
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("A", 150, 100, false),
        );
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("B", 150, 100, false),
        );
        assert_eq!(
            observed.names(),
            [
                "audio/first",
                "audio/tie",
                "audio/late",
                "audio/wild",
                "audio/first",
                "audio/tie"
            ]
        );
        assert_eq!(observed.markers[0].1, observed.markers[4].1);
        assert_ne!(observed.markers[0].0, observed.markers[4].0);
        assert!(
            observed
                .markers
                .iter()
                .all(|(_, _, origin, target, _)| (*origin, *target) == (self::origin(), None))
        );
    }

    #[test]
    fn wait_exit_uses_only_admitted_retiring_generations_and_caps_the_barrier() {
        let program = linked(
            r#"
            from A -> B {
                handoff: wait-exit
                &absent { transition opacity duration: 1000ms curve: "linear" phase: exit }
                &outgoing { transition opacity duration: 100ms curve: "linear" phase: exit at 10ms }
                &live { play "fade" duration: 100ms curve: "linear" at 20ms }
                cue("audio/edge") at 0ms
            }
        "#,
            "keyframes fade { from { opacity: $(alpha) }; to { opacity: 1 } }",
            &domain(),
            LIMITS,
        )
        .unwrap();
        let (mut runtime, mut candidate, mut observed) = (
            Runtime::default(),
            Visuals {
                outgoing: Some(Generation(2)),
                fail: false,
            },
            Observed::default(),
        );
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("A", 0, 60, false),
        );
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("B", 100, 60, false),
        );
        assert_eq!(
            observed.paint,
            [
                (1, Phase::Exit, Generation(2), 0.0),
                (1, Phase::Enter, Generation(1), 0.25)
            ]
        );
        assert!(runtime.advance(ms(159), false, |event| observed.receive(event)));
        assert!(observed.markers.is_empty());
        assert!(runtime.advance(ms(160), false, |event| observed.receive(event)));
        assert_eq!(observed.names(), ["audio/edge"]);
        assert_eq!(observed.released, [(1, Phase::Exit, Generation(2))]);
        assert_eq!(observed.exits, [(1, Generation(2))]);
        assert!(runtime.advance(ms(179), false, |event| observed.receive(event)));
        assert_eq!(observed.paint.last().unwrap().3, 0.25);
        assert!(runtime.advance(ms(230), false, |event| observed.receive(event)));
        assert_eq!(observed.paint.last().unwrap().3, 0.625);
    }

    #[test]
    fn empty_barrier_and_overlap_keep_distinct_clocks() {
        let program = linked(
            r#"
            from A -> B {
                handoff: wait-exit
                &absent { transition opacity duration: 1000ms curve: "linear" phase: exit }
                cue("audio/empty") at 0ms
            }
            from B -> C {
                handoff: overlap(75ms)
                &outgoing { transition opacity duration: 20ms curve: "linear" phase: exit }
                &live { transition opacity duration: 100ms curve: "linear" }
                cue("audio/overlap") at 0ms
            }
        "#,
            "",
            &domain(),
            LIMITS,
        )
        .unwrap();
        let (mut runtime, mut candidate, mut observed) = (
            Runtime::default(),
            Visuals {
                outgoing: Some(Generation(2)),
                fail: false,
            },
            Observed::default(),
        );
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("A", 0, 60, false),
        );
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("B", 0, 60, false),
        );
        assert_eq!(observed.names(), ["audio/empty"]);
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("C", 100, 60, false),
        );
        assert_eq!(observed.names(), ["audio/empty", "audio/overlap"]);
        assert!(runtime.advance(ms(150), false, |event| observed.receive(event)));
        assert!(observed.released.is_empty());
        assert_eq!(
            &observed.paint[2..],
            &[
                (2, Phase::Exit, Generation(2), 1.0),
                (2, Phase::Enter, Generation(1), 0.5)
            ]
        );
        assert!(runtime.advance(ms(160), false, |event| observed.receive(event)));
        assert_eq!(observed.released, [(2, Phase::Exit, Generation(2))]);
    }

    #[test]
    fn failed_candidates_and_interruption_preserve_the_sampled_clock_pose() {
        let program = linked(
            r#"
            from A -> B {
                &live { transition opacity duration: 100ms curve: "linear" }
                cue("audio/cancelled") at 90ms
            }
            from B -> C {
                &live { transition opacity duration: 100ms curve: "linear" }
                cue("audio/replacement") at 0ms
            }
        "#,
            "",
            &domain(),
            LIMITS,
        )
        .unwrap();
        let (mut runtime, mut candidate, mut observed) =
            (Runtime::default(), Visuals::default(), Observed::default());
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("A", 0, 100, false),
        );
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("B", 100, 100, false),
        );
        candidate.fail = true;
        assert!(
            runtime
                .prepare(&program, &"C".into(), ms(100), &mut candidate)
                .is_err()
        );
        assert!(runtime.advance(ms(125), false, |event| observed.receive(event)));
        assert_eq!(observed.paint.last().unwrap().3, 0.25);
        candidate.fail = false;
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("C", 150, 100, false),
        );
        assert_eq!(observed.paint.last().unwrap().3, 0.5);
        assert!(runtime.advance(ms(120), false, |event| observed.receive(event)));
        assert_eq!(observed.paint.last().unwrap().3, 0.5);
        assert!(runtime.advance(ms(200), false, |event| observed.receive(event)));
        assert_eq!(observed.paint.last().unwrap().3, 0.75);
        assert_eq!(observed.names(), ["audio/replacement"]);
        assert_eq!(observed.released, [(1, Phase::Enter, Generation(1))]);
        assert!(observed.settled.is_empty());
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("D", 200, 100, false),
        );
        assert_eq!(observed.settled, [3]);
        assert!(!runtime.advance(ms(250), false, |event| observed.receive(event)));
    }

    #[test]
    fn reduced_motion_releases_leases_and_skips_decorative_markers() {
        let frames = r#"
            action finished() = "finished"
            keyframes fade {
                from { opacity: 0; @cue(marker, "audio/decorative") }
                50% { @cue(marker, "audio/intermediate") }
                to { opacity: 1; emit finished() }
            }
        "#;
        let program = linked(
            r#"
            from A -> B {
                handoff: wait-exit
                &outgoing { transition opacity duration: 500ms curve: "linear" phase: exit }
                &live { play "fade" duration: 100ms curve: "linear" }
                cue("audio/edge") at 0ms
            }
        "#,
            frames,
            &domain(),
            LIMITS,
        )
        .unwrap();
        let (mut runtime, mut candidate, mut observed) = (
            Runtime::default(),
            Visuals {
                outgoing: Some(Generation(2)),
                fail: false,
            },
            Observed::default(),
        );
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("A", 0, 1000, false),
        );
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("B", 10, 1000, false),
        );
        assert!(!runtime.advance(ms(20), true, |event| observed.receive(event)));
        assert_eq!(observed.names(), ["finished"]);
        assert_eq!(observed.markers[0].3, Some(Generation(1)));
        assert_eq!(
            observed.released,
            [
                (1, Phase::Exit, Generation(2)),
                (1, Phase::Enter, Generation(1))
            ]
        );
        assert_eq!(observed.settled, [1]);
    }

    #[test]
    fn invalid_domains_edges_and_writers_are_rejected_before_playback() {
        let mut payload = domain();
        let MatchDomain::Enum { cases, .. } = &mut payload else {
            unreachable!()
        };
        cases[0].payload = Some(ExprType::new(ValueKind::I64, false));
        assert!(linked("", "", &payload, LIMITS).is_err());
        assert!(
            linked(
                "",
                "",
                &domain(),
                Limits {
                    edge_slots: 19,
                    ..LIMITS
                }
            )
            .is_err()
        );
        for invalid in [
            "from A -> Missing {}",
            "from Different::A -> B {}",
            "from A -> B {}\nfrom A -> B {}",
            "from * -> B {}\nfrom * -> B {}",
            r#"from A -> B { &recurring { transition opacity duration: 1ms curve: "linear" } }"#,
            r#"from A -> B { &live { transition opacity duration: 1ms curve: "invented" } }"#,
            r#"from A -> B { &live { transition opacity duration: dynamic curve: "linear" } }"#,
            r#"from A -> B { &live { transition opacity duration: 1ms curve: "linear" }; &alias { transition opacity duration: 1ms curve: "linear" } }"#,
            r#"from A -> B { &live { transition bg duration: 1ms curve: "linear"; transition background duration: 1ms curve: "linear" } }"#,
            r#"from A -> B { &live { transition shadow-offset duration: 1ms curve: "linear"; transition shadow-offset-y duration: 1ms curve: "linear" } }"#,
        ] {
            assert!(linked(invalid, "", &domain(), LIMITS).is_err(), "{invalid}");
        }
    }

    #[test]
    fn compiler_sites_admit_forward_handles_only_in_proved_singleton_scopes() {
        let source = parse_blueprint(
            r#"@fret(1)
        template App {
            box &always
            if (show) @key("panel") {
                box {
                    box &optional
                }
            }
            if (other) {
                box &unproved
            }
            for item in (rows) key(item.id) {
                box &recurring
            }
            box &duplicate
            box &duplicate
        }"#,
        )
        .unwrap();
        let body = &source.declarations("template").next().unwrap().children;
        let targets = Targets::index(body, |node| match node.tag.as_str() {
            "if" => node.key().map(Into::into),
            _ => node.text("@handle").map(Into::into),
        });
        assert_eq!(targets.get("always").as_deref(), Some("always"));
        assert_eq!(targets.get("optional").as_deref(), Some("optional"));
        for unavailable in ["unproved", "recurring", "duplicate", "foreign"] {
            assert_eq!(targets.get(unavailable), None);
        }
    }

    #[test]
    fn zero_time_play_snaps_and_orders_collapsed_markers_by_source() {
        let frames = r#"
            keyframes fade {
                to { opacity: 1; @cue(marker, "audio/authored-first") }
                from { opacity: 0; @cue(marker, "audio/authored-second") }
            }
        "#;
        let program = linked(
            r#"
            from A -> B {
                &live { play "fade" duration: (1ms - 1ms) curve: "ease-out" at 5ms }
                cue("audio/edge") at 5ms
            }
        "#,
            frames,
            &domain(),
            LIMITS,
        )
        .unwrap();
        let (mut runtime, mut candidate, mut observed) =
            (Runtime::default(), Visuals::default(), Observed::default());
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("A", 0, 100, false),
        );
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("B", 10, 100, false),
        );
        assert_eq!(observed.paint.last().unwrap().3, 0.0);
        assert!(!runtime.advance(ms(15), false, |event| observed.receive(event)));
        assert_eq!(observed.paint.last().unwrap().3, 1.0);
        assert_eq!(
            observed.names(),
            [
                "audio/authored-first",
                "audio/authored-second",
                "audio/edge"
            ]
        );
        assert_eq!(observed.markers[0].3, Some(Generation(1)));
        assert_eq!(observed.markers[2].3, None);
    }

    #[test]
    fn infinite_style_animation_cannot_join_the_wait_exit_barrier() {
        let program = linked(
            r#"
            from A -> B { handoff: wait-exit; cue("audio/start") at 0ms }
        "#,
            "",
            &domain(),
            LIMITS,
        )
        .unwrap();
        let mut tree = UiTree::new();
        let node = tree.spawn(fret_core::NodeKind::Box, Default::default());
        tree.set_animation(
            node,
            Some(Animation {
                duration: 0.1,
                delay: 0.0,
                curve: Linear,
                fill: AnimationFill::Both,
                iterations: AnimationIterations::Infinite,
                direction: AnimationDirection::Normal,
                essential: false,
                tracks: vec![
                    KeyframeTrack::new(Opacity, vec![(0.0, F64(0.0)), (1.0, F64(1.0))]).unwrap(),
                ],
                markers: vec![],
            }),
        );
        let (mut runtime, mut candidate, mut observed) =
            (Runtime::default(), Visuals::default(), Observed::default());
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("A", 0, 100, false),
        );
        assert!(tree.tick_animations_for_frame(1, 0.05));
        commit(
            &mut runtime,
            &program,
            &mut candidate,
            &mut observed,
            ("B", 50, 100, false),
        );
        assert_eq!(observed.names(), ["audio/start"]);
        assert_eq!(observed.settled, [1]);
        assert!(tree.animation_running(node));
    }
}
