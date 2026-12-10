use std::collections::{BTreeMap, VecDeque};

use fret_core::input::{ChangeSource, SeatId};

use super::*;

/// A channel in the paint player's sample space (premultiplied for colors).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Pose([f32; 4]);

impl Pose {
    pub(crate) fn new(lanes: [f32; 4]) -> Option<Self> {
        lanes.into_iter().all(f32::is_finite).then_some(Self(lanes))
    }

    pub(crate) fn lanes(self) -> [f32; 4] {
        self.0
    }

    fn mix(self, to: Self, progress: f32) -> Self {
        Self(std::array::from_fn(|index| {
            let from = f64::from(self.0[index]);
            let to = f64::from(to.0[index]);
            (from + (to - from) * f64::from(progress))
                .clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32
        }))
    }
}

/// Candidate-side inputs for a property transition or an outgoing keyframe track.
#[derive(Clone, Copy)]
pub(crate) struct Channel {
    pub current: Pose,
    pub resting: Pose,
}

/// The mount assigns a never-reused occupant ID before a candidate's node allocation.
/// At publication the mount binds this ID to its live node or frozen paint sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Generation(pub u64);

/// Resolves only preflighted generations and paint values in the enclosing instance.
pub(crate) trait Candidate {
    /// Entrances bind candidate live generations. Exits bind retiring old generations.
    fn generation(&mut self, site: &str, phase: Phase) -> Option<Generation>;

    fn interrupted_generation(&self, _site: &str) -> Option<Generation> {
        None
    }

    fn channel(
        &mut self,
        generation: Generation,
        phase: Phase,
        property: MotionProperty,
    ) -> Checked<Channel>;

    fn theme_value(
        &mut self,
        generation: Generation,
        phase: Phase,
        entry: &Entry,
    ) -> Checked<UiValue>;

    fn encode(
        &mut self,
        property: MotionProperty,
        value: &UiValue,
        span: SourceSpan,
    ) -> Checked<Pose>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Origin {
    pub node: NodeId,
    pub source: ChangeSource,
    pub seat: SeatId,
    pub privacy_generation: u64,
}

/// These effects belong to the paint/observation side of a single accepted commit.
/// Outgoing channels drive a frozen sample for their generation until its final release.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Event<'a> {
    Paint {
        epoch: u64,
        phase: Phase,
        generation: Generation,
        property: MotionProperty,
        pose: Pose,
    },
    Release {
        epoch: u64,
        phase: Phase,
        generation: Generation,
        property: MotionProperty,
    },
    Marker {
        epoch: u64,
        id: MarkerId,
        origin: Origin,
        target: Option<Generation>,
        crossing: Duration,
        event: &'a AuthoredMarkerEvent,
    },
    ReleaseExit {
        epoch: u64,
        generation: Generation,
    },
    Settled {
        epoch: u64,
    },
}

#[derive(Default)]
pub(crate) struct Runtime {
    previous: Option<SmolStr>,
    epoch: u64,
    now: Duration,
    active: Option<Playback>,
}

/// Owned preflight result. Dropping it leaves the live clock and epoch untouched.
#[derive(Debug)]
pub(crate) struct Prepared {
    expected: Option<SmolStr>,
    epoch: u64,
    next: SmolStr,
    transition: Option<Scheduled>,
}

impl Prepared {
    pub(crate) fn changes_state(&self) -> bool {
        self.transition.is_some()
    }

    /// Old generations whose frozen paint can be reserved during preflight.
    pub(crate) fn retiring(&self) -> impl Iterator<Item = Generation> + '_ {
        self.transition
            .iter()
            .flat_map(|schedule| schedule.exits.iter().map(|&(generation, _)| generation))
    }

    pub(crate) fn writers(&self) -> impl Iterator<Item = (Generation, Phase, MotionProperty)> + '_ {
        self.transition.iter().flat_map(|schedule| {
            schedule
                .tracks
                .iter()
                .map(|track| (track.generation, track.phase, track.property))
        })
    }
}

#[derive(Debug, Default)]
struct Scheduled {
    tracks: Vec<Running>,
    markers: VecDeque<PendingMarker>,
    exits: Vec<(Generation, Duration)>,
    enters: Vec<Generation>,
}

struct Playback {
    from: SmolStr,
    start: Duration,
    origin: Origin,
    schedule: Scheduled,
}

#[derive(Debug)]
struct PendingMarker {
    id: MarkerId,
    target: Option<Generation>,
    at: Duration,
    event: AuthoredMarkerEvent,
    terminal: bool,
}

struct BoundTrack {
    generation: Generation,
    interrupted: Option<Generation>,
    channels: Vec<BoundChannel>,
}

struct BoundChannel {
    property: MotionProperty,
    initial: Option<Pose>,
    frames: Box<[PoseStop]>,
}

#[derive(Debug, Clone, Copy)]
struct PoseStop {
    offset: f32,
    pose: Pose,
    curve: Option<Curve>,
}

#[derive(Debug)]
struct Running {
    phase: Phase,
    generation: Generation,
    interrupted: Option<Generation>,
    property: MotionProperty,
    at: Duration,
    duration: Duration,
    until: Duration,
    curve: Curve,
    initial: Option<Pose>,
    frames: Box<[PoseStop]>,
}

impl Runtime {
    pub(crate) fn busy(&self) -> bool {
        self.active.is_some()
    }

    pub(crate) fn bound_generations(&self) -> impl Iterator<Item = Generation> + '_ {
        self.active.iter().flat_map(|active| {
            let schedule = &active.schedule;
            schedule
                .enters
                .iter()
                .copied()
                .chain(schedule.exits.iter().map(|&(generation, _)| generation))
        })
    }

    pub(crate) fn generations(&self) -> impl Iterator<Item = Generation> + '_ {
        // A cue waiting for queue capacity can outlive its exit's paint lease.
        self.bound_generations()
            .chain(self.active.iter().flat_map(|active| {
                active
                    .schedule
                    .markers
                    .iter()
                    .filter_map(|marker| marker.target)
            }))
    }

    pub(crate) fn exit_count(&self) -> usize {
        self.active
            .as_ref()
            .map_or(0, |active| active.schedule.exits.len())
    }

    pub(crate) fn survives_reload(
        &self,
        (previous, previous_source): (&Program, &UiBlueprint),
        (next, next_source): (&Program, &UiBlueprint),
    ) -> bool {
        self.matches_reload(previous, next, Some((previous_source, next_source)))
    }

    pub(crate) fn matches_reload(
        &self,
        previous: &Program,
        next: &Program,
        sources: Option<(&UiBlueprint, &UiBlueprint)>,
    ) -> bool {
        let Some(to) = self.previous.as_deref() else {
            return true;
        };
        if !next.cases.contains_key(to) {
            return false;
        }
        self.active.as_ref().is_none_or(|active| {
            let from = &active.from;
            previous
                .edge_for_cases(from, to)
                .zip(next.edge_for_cases(from, to))
                .is_some_and(|(old, new)| previous.same_edge(old, next, new, sources))
        })
    }

    pub(crate) fn prepare(
        &self,
        program: &Program,
        value: &UiValue,
        exit_limit: Duration,
        candidate: &mut impl Candidate,
    ) -> Checked<Prepared> {
        let next = need(
            value
                .as_str()
                .and_then(|name| program.cases.get_key_value(name)),
            program.span,
            "choreography observation is not a case of its linked enum",
        )?;
        let transition = self
            .previous
            .as_ref()
            .filter(|previous| *previous != next.0)
            .map(|previous| {
                program
                    .span
                    .ensure(self.epoch < u64::MAX, "choreography epoch limit exceeded")?;
                let edge = program
                    .cases
                    .get(previous)
                    .and_then(|&from| program.edge(from, *next.1));
                edge.map_or_else(
                    || Ok(Scheduled::default()),
                    |edge| program.schedule(edge, exit_limit, candidate),
                )
            })
            .transpose()?;
        Ok(Prepared {
            expected: self.previous.clone(),
            epoch: self.epoch,
            next: next.0.clone(),
            transition,
        })
    }

    /// Publishes an accepted observation at the shared monotonic timestamp. Stale plans yield `false`.
    pub(crate) fn commit(
        &mut self,
        prepared: Prepared,
        (now, previous_now): (Duration, Duration),
        origin: Origin,
        reduced: bool,
        mut emit: impl FnMut(Event<'_>) -> bool,
    ) -> bool {
        if self.previous != prepared.expected || self.epoch != prepared.epoch {
            return false;
        }
        let previous = self.previous.replace(prepared.next);
        let Some(mut schedule) = prepared.transition else {
            return true;
        };
        if let Some(active) = self.active.take() {
            let elapsed = self.now.max(previous_now).saturating_sub(active.start);
            let mut sampled = BTreeMap::new();
            for track in active.schedule.tracks {
                if !reduced {
                    for (lane, pose) in sample_channels(track.property, track.pose(elapsed)) {
                        sampled.insert((track.generation, lane), pose);
                    }
                }
                track.release(self.epoch, &mut emit);
            }
            for (generation, _) in active.schedule.exits {
                // A successor can take over the same frozen sample.
                if schedule
                    .exits
                    .binary_search_by_key(&generation, |&(next, _)| next)
                    .is_err()
                {
                    emit(Event::ReleaseExit {
                        epoch: self.epoch,
                        generation,
                    });
                }
            }
            for track in &mut schedule.tracks {
                let sample = |lane| {
                    sampled
                        .get(&(track.generation, lane))
                        .or_else(|| sampled.get(&(track.interrupted?, lane)))
                };
                let lanes = track.property.writer_channels();
                if lanes.len() == 1 {
                    if let Some(pose) = sample(track.property) {
                        track.initial = Some(*pose);
                    }
                } else {
                    let mut initial = track.initial.unwrap_or(track.frames[0].pose);
                    let mut interrupted = false;
                    for (index, lane) in lanes.into_iter().enumerate() {
                        if let Some(pose) = sample(lane) {
                            initial.0[index] = pose.0[0];
                            interrupted = true;
                        }
                    }
                    if interrupted {
                        track.initial = Some(initial);
                    }
                }
            }
        }
        self.now = now;
        self.epoch += 1;
        self.active = Some(Playback {
            from: previous.expect("a transition has a previous observation"),
            start: now,
            origin,
            schedule,
        });
        self.advance(now, reduced, emit);
        true
    }

    /// Advances visual effects with the same frame clock as commits. Reports remaining work.
    pub(crate) fn advance(
        &mut self,
        now: Duration,
        reduced: bool,
        mut emit: impl FnMut(Event<'_>) -> bool,
    ) -> bool {
        let now = self.monotonic(now);
        let Some(active) = &mut self.active else {
            return false;
        };
        let elapsed = now.saturating_sub(active.start);
        let epoch = self.epoch;
        active.schedule.tracks.retain(|track| {
            if !reduced {
                emit(Event::Paint {
                    epoch,
                    phase: track.phase,
                    generation: track.generation,
                    property: track.property,
                    pose: track.pose(elapsed),
                });
            }
            let keep = !reduced && elapsed < track.until;
            if !keep {
                track.release(epoch, &mut emit);
            }
            keep
        });
        let markers = &mut active.schedule.markers;
        while let Some(marker) = markers
            .front()
            .filter(|marker| reduced || marker.at <= elapsed)
        {
            if (!reduced || marker.terminal && matches!(marker.event, AuthoredMarkerEvent::Emit(_)))
                && !emit(Event::Marker {
                    epoch,
                    id: marker.id,
                    origin: active.origin,
                    target: marker.target,
                    crossing: active.start.saturating_add(marker.at),
                    event: &marker.event,
                })
            {
                break;
            }
            markers.pop_front();
        }
        active.schedule.exits.retain(|&(generation, until)| {
            if !reduced && elapsed < until {
                return true;
            }
            emit(Event::ReleaseExit { epoch, generation });
            false
        });
        let pending = !active.schedule.tracks.is_empty()
            || !markers.is_empty()
            || !active.schedule.exits.is_empty();
        if !pending {
            self.active = None;
            emit(Event::Settled { epoch });
        }
        pending
    }

    /// Releases the active epoch's visual leases and discards its unpublished outputs.
    pub(crate) fn cancel(&mut self, mut emit: impl FnMut(Event<'_>) -> bool) {
        if let Some(active) = self.active.take() {
            for track in active.schedule.tracks {
                track.release(self.epoch, &mut emit);
            }
            for (generation, _) in active.schedule.exits {
                emit(Event::ReleaseExit {
                    epoch: self.epoch,
                    generation,
                });
            }
        }
    }

    fn monotonic(&mut self, now: Duration) -> Duration {
        self.now = self.now.max(now);
        self.now
    }
}

impl Program {
    fn edge_for_cases(&self, from: &str, to: &str) -> Option<usize> {
        self.edge(*self.cases.get(from)?, *self.cases.get(to)?)
    }

    fn same_edge(
        &self,
        edge: usize,
        next: &Self,
        next_edge: usize,
        sources: Option<(&UiBlueprint, &UiBlueprint)>,
    ) -> bool {
        match (self.handoffs[edge], next.handoffs[next_edge]) {
            (Handoff::Immediate, Handoff::Immediate) | (Handoff::WaitExit, Handoff::WaitExit) => {}
            (Handoff::Overlap(old), Handoff::Overlap(new)) if old == new => {}
            _ => return false,
        }
        let old_tracks = &self.edge_tracks[edge];
        let new_tracks = &next.edge_tracks[next_edge];
        let tracks = &self.tracks[old_tracks.clone()];
        let next_tracks = &next.tracks[new_tracks.clone()];
        if tracks.len() != next_tracks.len()
            || !tracks
                .iter()
                .zip(next_tracks)
                .all(|(old, new)| old.same_definition(new, sources))
        {
            return false;
        }
        // Track indices and marker IDs are program-wide. Compare links and order within the edge.
        let markers = &self.markers[self.edge_markers[edge].clone()];
        let next_markers = &next.markers[next.edge_markers[next_edge].clone()];
        markers.len() == next_markers.len()
            && markers.iter().zip(next_markers).all(|(old, new)| {
                old.track.map(|index| index - old_tracks.start)
                    == new.track.map(|index| index - new_tracks.start)
                    && old.at == new.at
                    && old.event == new.event
                    && old.terminal == new.terminal
            })
    }

    fn schedule(
        &self,
        edge: usize,
        exit_limit: Duration,
        candidate: &mut impl Candidate,
    ) -> Checked<Scheduled> {
        let indices = self.edge_tracks[edge].clone();
        let handoff = self.handoffs[edge];
        let exit_cap = match handoff {
            Handoff::Overlap(overlap) => exit_limit.min(overlap),
            _ => exit_limit,
        };
        let mut bound = Vec::with_capacity(indices.len());
        let mut exits = BTreeMap::<Generation, Duration>::new();
        let mut generations = BTreeMap::new();
        let mut writers = BTreeSet::new();
        let mut exit_end = Duration::ZERO;
        for track in &self.tracks[indices.clone()] {
            let admitted = track.phase == Phase::Enter || track.at <= exit_cap;
            let target = admitted
                .then(|| candidate.generation(&track.site, track.phase))
                .flatten();
            let Some(generation) = target else {
                bound.push(None);
                continue;
            };
            self.span.ensure(
                *generations.entry(generation).or_insert(track.phase) == track.phase,
                "a choreography generation cannot both enter and retire",
            )?;
            let mut channels = Vec::new();
            for property in track.kind.properties() {
                for lane in property.writer_channels() {
                    self.span.ensure(
                        writers.insert((generation, track.phase, lane)),
                        "candidate choreography targets alias one channel",
                    )?;
                }
            }
            match &track.kind {
                TrackKind::Transition(property) => {
                    let values = candidate.channel(generation, track.phase, *property)?;
                    channels.push(BoundChannel {
                        property: *property,
                        initial: Some(values.current),
                        frames: Box::new([PoseStop {
                            offset: 1.0,
                            pose: values.resting,
                            curve: None,
                        }]),
                    });
                }
                TrackKind::Samples(tracks) => {
                    for (property, stops) in tracks {
                        let initial = if track.phase == Phase::Exit {
                            Some(
                                candidate
                                    .channel(generation, track.phase, *property)?
                                    .current,
                            )
                        } else {
                            None
                        };
                        channels.push(BoundChannel {
                            property: *property,
                            initial,
                            frames: stops
                                .iter()
                                .map(|&(offset, pose)| PoseStop {
                                    offset,
                                    pose,
                                    curve: None,
                                })
                                .collect(),
                        });
                    }
                }
                TrackKind::Play(tracks) => {
                    for authored in tracks.iter() {
                        let property = authored.property;
                        let mut frames = Vec::with_capacity(authored.frames.len());
                        for stop in &authored.frames {
                            let entry = &stop.entry;
                            let value = match &entry.value {
                                PropExpr::Token(_) => {
                                    candidate.theme_value(generation, track.phase, entry)?
                                }
                                Literal(value) => value.clone(),
                                _ => {
                                    return Err(
                                        invalid(entry.span, "expected a keyframe value").into()
                                    );
                                }
                            };
                            let value = keyframe_value(property, value, entry.span)?;
                            frames.push(PoseStop {
                                offset: stop.offset,
                                pose: candidate.encode(property, &value, entry.span)?,
                                curve: stop.curve,
                            });
                        }
                        let initial = if track.phase == Phase::Exit {
                            Some(
                                candidate
                                    .channel(generation, track.phase, property)?
                                    .current,
                            )
                        } else {
                            None
                        };
                        channels.push(BoundChannel {
                            property,
                            initial,
                            frames: frames.into_boxed_slice(),
                        });
                    }
                }
            }
            if track.phase == Phase::Exit {
                let end = exit_cap.min(track.at.saturating_add(track.duration));
                exit_end = exit_end.max(end);
                let until = if matches!(handoff, Handoff::Overlap(_)) {
                    exit_cap
                } else {
                    end
                };
                let retained = exits.entry(generation).or_default();
                *retained = (*retained).max(until);
            }
            bound.push(Some(BoundTrack {
                generation,
                interrupted: (track.phase == Phase::Enter)
                    .then(|| candidate.interrupted_generation(&track.site))
                    .flatten(),
                channels,
            }));
        }
        let enter_origin = match handoff {
            Handoff::WaitExit => exit_end,
            _ => Duration::ZERO,
        };
        let mut markers = Vec::new();
        for marker in &self.markers[self.edge_markers[edge].clone()] {
            let (target, at) = if let Some(index) = marker.track {
                let Some(target) = &bound[index - indices.start] else {
                    continue;
                };
                let track = &self.tracks[index];
                let offset = track.at.saturating_add(marker.at);
                if track.phase == Phase::Exit && offset > exit_cap {
                    continue;
                }
                let origin = if track.phase == Phase::Enter {
                    enter_origin
                } else {
                    Duration::ZERO
                };
                (Some(target.generation), self.add_time(origin, offset)?)
            } else {
                (None, self.add_time(enter_origin, marker.at)?)
            };
            markers.push(PendingMarker {
                id: marker.id,
                target,
                at,
                event: marker.event.clone(),
                terminal: marker.terminal,
            });
        }
        markers.sort_unstable_by_key(|marker| (marker.at, marker.id));
        let mut tracks = Vec::new();
        for (track, target) in self.tracks[indices].iter().zip(bound) {
            let Some(target) = target else { continue };
            let origin = if track.phase == Phase::Enter {
                enter_origin
            } else {
                Duration::ZERO
            };
            let at = self.add_time(origin, track.at)?;
            let end = self.add_time(at, track.duration)?;
            let until = match (track.phase, handoff) {
                (Phase::Enter, _) => end,
                (Phase::Exit, Handoff::Overlap(_)) => exit_cap,
                (Phase::Exit, _) => end.min(exit_cap),
            };
            tracks.extend(target.channels.into_iter().map(
                |BoundChannel {
                     property,
                     initial,
                     frames,
                 }| Running {
                    phase: track.phase,
                    generation: target.generation,
                    interrupted: target.interrupted,
                    property,
                    at,
                    duration: track.duration,
                    until,
                    curve: track.curve,
                    initial,
                    frames,
                },
            ));
        }
        Ok(Scheduled {
            tracks,
            markers: markers.into(),
            exits: exits.into_iter().collect(),
            enters: generations
                .into_iter()
                .filter_map(|(generation, phase)| (phase == Phase::Enter).then_some(generation))
                .collect(),
        })
    }

    fn add_time(&self, start: Duration, offset: Duration) -> Checked<Duration> {
        Ok(need(
            start.checked_add(offset),
            self.span,
            "choreography time exceeds the supported range",
        )?)
    }
}

impl Track {
    fn same_definition(&self, next: &Self, sources: Option<(&UiBlueprint, &UiBlueprint)>) -> bool {
        self.site == next.site
            && self.phase == next.phase
            && self.at == next.at
            && self.duration == next.duration
            && self.curve == next.curve
            && match (&self.kind, &next.kind) {
                (TrackKind::Play(old), TrackKind::Play(new)) => {
                    old == new
                        && old.iter().zip(new.iter()).all(|(old, new)| {
                            old.frames.iter().zip(&new.frames).all(|(old, new)| {
                                let PropExpr::Token(path) = &old.entry.value else {
                                    return true;
                                };
                                let Some((source, next_source)) = sources else {
                                    return false;
                                };
                                source.canonical_token(old.entry.span.file_id, path)
                                    == next_source.canonical_token(new.entry.span.file_id, path)
                            })
                        })
                }
                (TrackKind::Transition(old), TrackKind::Transition(new)) => old == new,
                (TrackKind::Samples(old), TrackKind::Samples(new)) => old == new,
                _ => false,
            }
    }
}

fn sample_channels(property: MotionProperty, pose: Pose) -> SmallVec<[(MotionProperty, Pose); 4]> {
    let lanes = property.writer_channels();
    if lanes.len() == 1 {
        return smallvec::smallvec![(property, pose)];
    }
    lanes
        .into_iter()
        .zip(pose.0)
        .map(|(lane, value)| (lane, Pose([value, 0.0, 0.0, 0.0])))
        .collect()
}

impl Running {
    fn pose(&self, elapsed: Duration) -> Pose {
        let first = self.frames[0];
        let initial = self.initial.unwrap_or(first.pose);
        let elapsed = elapsed.min(self.until);
        if elapsed < self.at {
            return initial;
        }
        let elapsed = elapsed.saturating_sub(self.at);
        if elapsed >= self.duration {
            return self.frames[self.frames.len() - 1].pose;
        }
        if elapsed.is_zero() {
            return initial;
        }
        let progress = (elapsed.as_secs_f64() / self.duration.as_secs_f64()) as f32;
        let index = self.frames.partition_point(|stop| stop.offset <= progress);
        let mut from = index.checked_sub(1).map_or(
            PoseStop {
                offset: 0.0,
                pose: initial,
                curve: None,
            },
            |index| self.frames[index],
        );
        if index == 1 && from.offset == 0.0 {
            from.pose = initial;
        }
        let curve = from.curve.unwrap_or(self.curve);
        let seconds = self.duration.as_secs_f32();
        if let Some(to) = self.frames.get(index) {
            let span = to.offset - from.offset;
            return from.pose.mix(
                to.pose,
                curve.sample_with_duration((progress - from.offset) / span, seconds * span),
            );
        }
        if self.frames.len() == 1 && from.offset == 0.0 {
            return initial.mix(first.pose, curve.sample_with_duration(progress, seconds));
        }
        from.pose
    }

    fn release(&self, epoch: u64, emit: &mut impl FnMut(Event<'_>) -> bool) {
        emit(Event::Release {
            epoch,
            phase: self.phase,
            generation: self.generation,
            property: self.property,
        });
    }
}
