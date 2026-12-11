//! Binds verified choreography records to the shared host-clock player.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Weak},
    time::Duration,
};

use fret_core::{
    ClockDomain, NodeId, OccupantId, PseudoState, TreeId, UiTree,
    behaviors::{MarkerEvent, MotionProperty},
    input::{ActionInterner, CueSpec, HapticKind},
};
use fret_loader::{
    NominalTypeKind, TAINT_PUBLIC, TY_ASSET_CUE_ID, TY_BOOL_ID, TY_DURATION_ID, TY_INT_ID,
    TY_NUMBER_ID, TY_U64_ID, resolve_choreography,
};
use slotmap::Key;
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    DataStore, SourceSpan, UiValue,
    motion::{
        AuthoredMarkerEvent, FINITE_EXIT_SECONDS, FINITE_MOTION_SECONDS,
        choreography::{
            AbiEdge, Candidate, Channel, Event, Generation, Handoff, Marker, Origin, Phase, Pose,
            Program, Runtime, Track, TrackKind,
        },
    },
    sandbox::Checked,
};

use super::{
    BundleError, MountedBundle, motion,
    rom::{self, NO_REF},
    style::{self, Inputs},
    vm,
};

type Site = (u64, SmolStr);

pub(super) struct Declaration {
    site: Site,
    instance: usize,
    observer: u32,
    expression: [u32; 2],
    targets: BTreeMap<SmolStr, usize>,
    program: Arc<Program>,
}

#[derive(Default)]
pub(crate) struct Store(BTreeMap<(TreeId, NodeId), Playback>);

#[derive(Default)]
struct Playback {
    lifetime: Weak<()>,
    players: BTreeMap<Site, Player>,
    nodes: BTreeMap<Generation, OccupantId>,
    exits: BTreeSet<Generation>,
}

struct Player {
    program: Arc<Program>,
    expression: [u32; 2],
    runtime: Runtime,
}

impl Store {
    pub(crate) fn remove_tree(&mut self, tree: TreeId) {
        self.0.retain(|&(owner, _), _| owner != tree);
    }

    pub(crate) fn advance(&mut self, tree: &mut UiTree, actions: &ActionInterner, privacy: u64) {
        let id = tree.id();
        let now = tree.motion_time_in(ClockDomain::Real);
        let reduced = tree.reduced_motion();
        self.0.retain(|&(owner, root), playback| {
            if owner != id {
                return true;
            }
            if playback.lifetime.strong_count() == 0 || tree.kind(root).is_none() {
                return false;
            }
            let mut output = Output {
                tree,
                actions,
                privacy,
                nodes: &playback.nodes,
                exits: &mut playback.exits,
            };
            let mut busy = false;
            for player in playback
                .players
                .values_mut()
                .filter(|player| player.runtime.busy())
            {
                busy |= player
                    .runtime
                    .advance(now, reduced, |event| output.apply(event));
            }
            if busy {
                tree.request_anim_frame(root);
            }
            true
        });
    }
}

impl MountedBundle {
    pub(super) fn link_choreography(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), BundleError> {
        let mut declarations = Vec::new();
        let mut channels = BTreeSet::new();
        for (instance, frame) in self.instances.iter().enumerate() {
            let owner = &self.rom.owners[&frame.owner];
            for (index, record) in owner
                .children(0)
                .filter(|(_, r)| r.tag == rom::COMPONENT_BODY)
                .flat_map(|(index, _)| owner.children(index))
                .filter(|(_, r)| r.tag == rom::CHOREO)
            {
                let &[observer, lo, hi] = owner.payload(record) else {
                    return Err(rom::INVALID.into());
                };
                let dag = self
                    .bundle
                    .dag(observer)
                    .filter(|dag| dag.owner == owner.id && dag.taint == TAINT_PUBLIC)
                    .ok_or(rom::INVALID)?;
                let ty = dag.result_ty;
                let count = if ty == TY_BOOL_ID {
                    2
                } else {
                    let count = self.bundle.child_count(ty).ok_or(rom::INVALID)?;
                    if self.bundle.nominal_kind(ty) != Some(NominalTypeKind::Enum)
                        || ty & fret_loader::NULLABLE_TYPE_BIT != 0
                        || (0..count).any(|slot| self.bundle.child_type(ty, slot).is_some())
                    {
                        return Err(rom::INVALID.into());
                    }
                    usize::from(count)
                };
                let mut edges = Vec::new();
                let mut coverage = Vec::new();
                let mut targets = BTreeMap::new();
                for (edge, item) in owner.children(index) {
                    if item.tag != rom::EDGE || edges.len() >= 16_384 {
                        return Err(rom::INVALID.into());
                    }
                    let mut items = owner.children(edge);
                    let side =
                        |item: &rom::Record| match (item.tag, item.flags, owner.payload(item)) {
                            (rom::EDGE_STATES, 0, slots) => Ok(Some(slots)),
                            (rom::EDGE_STATES, 1, []) => Ok(None),
                            _ => Err(rom::INVALID),
                        };
                    let from = side(items.next().ok_or(rom::INVALID)?.1)?;
                    let to = side(items.next().ok_or(rom::INVALID)?.1)?;
                    coverage.push((from, to));
                    let mut linked = AbiEdge::default();
                    let mut writers = BTreeSet::new();
                    let mut handoff = false;
                    for (record, item) in items {
                        let input = Inputs::app(
                            self,
                            store,
                            Some(instance),
                            frame.theme_parent,
                            Some(tree),
                        );
                        match item.tag {
                            rom::HANDOFF if !handoff => {
                                handoff = true;
                                linked.handoff = match (item.flags, owner.payload(item)) {
                                    (0, []) => Handoff::Immediate,
                                    (1, []) => Handoff::WaitExit,
                                    (2, &[at]) => Handoff::Overlap(
                                        self.choreography_time(at, owner.id, &input, tree)?,
                                    ),
                                    _ => return Err(rom::INVALID.into()),
                                };
                            }
                            rom::MOTION_CUE => {
                                let (0, &[cue, at, haptic, param]) =
                                    (item.flags, owner.payload(item))
                                else {
                                    return Err(rom::INVALID.into());
                                };
                                let cue = self.choreography_cue(
                                    [cue, haptic, param],
                                    owner.id,
                                    &input,
                                    tree,
                                )?;
                                linked.markers.push(Marker::new(
                                    None,
                                    self.choreography_time(at, owner.id, &input, tree)?,
                                    AuthoredMarkerEvent::Cue(cue),
                                    false,
                                ));
                            }
                            rom::MOTION_TARGET => {
                                let name = self.bundle.string(item.handle).ok_or(rom::INVALID)?;
                                let target =
                                    frame.handles.get(name).and_then(|&id| self.node_index(id));
                                if let Some(target) = target {
                                    targets.insert(SmolStr::new(name), target);
                                }
                                let input = Inputs::app(
                                    self,
                                    store,
                                    Some(instance),
                                    target.or(frame.theme_parent),
                                    Some(tree),
                                );
                                for (track, _) in owner
                                    .children(record)
                                    .filter(|(_, record)| record.tag == rom::TRACK)
                                {
                                    let track = owner
                                        .motion
                                        .get(&track)
                                        .filter(|track| track.choreography())
                                        .ok_or(rom::INVALID)?;
                                    let (animation, transitions) =
                                        motion::choreography_animation(track, &input, tree)?;
                                    let at = Duration::from_secs_f32(animation.delay);
                                    let duration = Duration::from_secs_f32(animation.duration);
                                    let phase = if track.exiting() {
                                        Phase::Exit
                                    } else {
                                        Phase::Enter
                                    };
                                    let mut samples = Vec::new();
                                    for track in &animation.tracks {
                                        let property = track.property();
                                        let stops = track
                                            .frames()
                                            .iter()
                                            .map(|(offset, value)| {
                                                Ok((
                                                    *offset,
                                                    property
                                                        .encode_sample(value)
                                                        .and_then(Pose::new)
                                                        .ok_or(rom::INVALID)?,
                                                ))
                                            })
                                            .collect::<Result<Vec<_>, fret_loader::LoadError>>()?;
                                        samples.push((property, stops));
                                    }
                                    for lane in transitions
                                        .iter()
                                        .copied()
                                        .chain(samples.iter().map(|(lane, _)| *lane))
                                    {
                                        if !writers.insert((name, phase, lane)) {
                                            return Err(rom::INVALID.into());
                                        }
                                    }
                                    let properties = if transitions.is_empty() {
                                        vec![TrackKind::Samples(samples)]
                                    } else {
                                        transitions
                                            .iter()
                                            .copied()
                                            .map(TrackKind::Transition)
                                            .collect()
                                    };
                                    for marker in animation.markers {
                                        let MarkerEvent::Emit(action) = marker.event else {
                                            continue;
                                        };
                                        if let Some(name) = store.action_interner().resolve(action)
                                        {
                                            linked.markers.push(Marker::new(
                                                Some(linked.tracks.len()),
                                                duration.mul_f32(marker.offset),
                                                AuthoredMarkerEvent::Emit(Arc::from(name)),
                                                marker.offset == 1.0,
                                            ));
                                        }
                                    }
                                    linked.tracks.extend(properties.into_iter().map(|kind| {
                                        Track {
                                            site: SmolStr::new(name),
                                            phase,
                                            at,
                                            duration,
                                            curve: animation.curve,
                                            kind,
                                        }
                                    }));
                                }
                            }
                            _ => return Err(rom::INVALID.into()),
                        }
                    }
                    edges.push(linked);
                }
                let matrix = resolve_choreography(count, coverage).ok_or(rom::INVALID)?;
                let program = Arc::new(Program::from_verified_edges(count, matrix, edges));
                for (name, property) in program.writers().collect::<BTreeSet<_>>() {
                    if let Some(&target) = targets.get(name)
                        && !channels.insert((target, property))
                    {
                        return Err(rom::INVALID.into());
                    }
                }
                let name = self.bundle.string(record.symbol).ok_or(rom::INVALID)?;
                declarations.push(Declaration {
                    site: (frame.identity, name.into()),
                    instance,
                    observer,
                    expression: [lo, hi],
                    targets,
                    program,
                });
            }
        }
        self.choreography = declarations;
        Ok(())
    }

    fn choreography_cue(
        &self,
        [cue, haptic, param]: [u32; 3],
        owner: u16,
        input: &Inputs<'_>,
        tree: &mut UiTree,
    ) -> Result<CueSpec, BundleError> {
        let verify = |id, accepted: &[u16]| {
            self.bundle.dag(id).is_some_and(|dag| {
                dag.owner == owner && dag.taint == TAINT_PUBLIC && accepted.contains(&dag.result_ty)
            })
        };
        if !verify(cue, &[TY_ASSET_CUE_ID])
            || (haptic != NO_REF && !verify(haptic, &[TY_U64_ID]))
            || (param != NO_REF && !verify(param, &[TY_NUMBER_ID, TY_INT_ID]))
        {
            return Err(rom::INVALID.into());
        }
        let cue = vm::evaluate_with(&self.bundle, cue, input, tree, |result, _| {
            self.bundle.cue_id(result.value().as_asset()?)
        })
        .ok()
        .flatten()
        .ok_or(rom::INVALID)?;
        let haptic = if haptic == NO_REF {
            HapticKind::None
        } else {
            use HapticKind as H;
            vm::evaluate_with(&self.bundle, haptic, input, tree, |value, _| {
                style::enum_value(
                    value.value(),
                    &[
                        ("none", H::None),
                        ("light", H::Light),
                        ("medium", H::Medium),
                        ("heavy", H::Heavy),
                        ("selection", H::Selection),
                        ("success", H::Success),
                        ("warning", H::Warning),
                        ("error", H::Error),
                    ],
                )
            })
            .map_err(|_| rom::INVALID)?
            .ok_or(rom::INVALID)?
        };
        let param = if param == NO_REF {
            None
        } else {
            Some(
                vm::evaluate_with(&self.bundle, param, input, tree, |result, _| {
                    style::number(result.value())
                })
                .ok()
                .flatten()
                .ok_or(rom::INVALID)?,
            )
        };
        Ok(CueSpec { cue, haptic, param })
    }

    fn choreography_time(
        &self,
        dag: u32,
        owner: u16,
        input: &Inputs<'_>,
        tree: &mut UiTree,
    ) -> Result<Duration, BundleError> {
        if dag == NO_REF {
            return Ok(Duration::ZERO);
        }
        self.bundle
            .dag(dag)
            .filter(|dag| {
                dag.owner == owner && dag.result_ty == TY_DURATION_ID && dag.taint == TAINT_PUBLIC
            })
            .ok_or(rom::INVALID)?;
        let ms = vm::evaluate_with(&self.bundle, dag, input, tree, |value, _| {
            value.value().as_f64()
        })
        .ok()
        .flatten()
        .ok_or(rom::INVALID)?;
        Duration::try_from_secs_f64(ms / 1000.0)
            .ok()
            .filter(|duration| duration.as_secs_f64() <= FINITE_MOTION_SECONDS as f64)
            .ok_or_else(|| rom::INVALID.into())
    }

    pub(super) fn update_choreography(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        previous: Option<(&MountedBundle, bool)>,
    ) -> Result<(), BundleError> {
        let key = (tree.id(), self.root);
        if self.choreography.is_empty() && !store.bundle_choreography.0.contains_key(&key) {
            return Ok(());
        }
        let mut playback = std::mem::take(store.bundle_choreography.0.entry(key).or_default());
        playback.lifetime = Arc::downgrade(&self.lifetime);
        let result = playback.update(self, tree, store, previous);
        if playback.players.is_empty() {
            store.bundle_choreography.0.remove(&key);
        } else if let Some(slot) = store.bundle_choreography.0.get_mut(&key) {
            *slot = playback;
        }
        result
    }

    pub(super) fn forget_choreography(&self, store: &mut DataStore) {
        store.bundle_choreography.0.remove(&(self.tree, self.root));
    }

    pub(super) fn holds_choreography_exit(&self, store: &DataStore, node: NodeId) -> bool {
        store
            .bundle_choreography
            .holds_exit(self.tree, self.root, node)
    }

    pub(super) fn choreography_targets(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.choreography.iter().flat_map(|declaration| {
            declaration
                .targets
                .values()
                .map(|&index| self.nodes[index].node)
        })
    }
}

impl Store {
    pub(super) fn holds_exit(&self, tree: TreeId, mount: NodeId, node: NodeId) -> bool {
        self.0
            .get(&(tree, mount))
            .is_some_and(|playback| playback.exits.contains(&generation(node)))
    }
}

fn generation(node: NodeId) -> Generation {
    Generation(node.data().as_ffi())
}

impl Playback {
    fn update(
        &mut self,
        mount: &mut MountedBundle,
        tree: &mut UiTree,
        store: &DataStore,
        previous: Option<(&MountedBundle, bool)>,
    ) -> Result<(), BundleError> {
        let now = tree.motion_time_in(ClockDomain::Real);
        let reduced = tree.reduced_motion();
        let privacy = store.privacy_generation();
        let (source, seat) = tree.motion_origin();
        let origin = Origin {
            node: mount.root,
            source,
            seat,
            privacy_generation: privacy,
        };
        if let Some(occupant) = tree.occupant_id(mount.root) {
            self.nodes.insert(generation(mount.root), occupant);
        }
        let mut targets = SmallVec::<[Generation; 8]>::new();
        for declaration in &mount.choreography {
            for &index in declaration.targets.values() {
                let id = mount.nodes[index].node;
                if let Some(occupant) = tree.occupant_id(id) {
                    let target = generation(id);
                    self.nodes.insert(target, occupant);
                    if !targets.contains(&target) {
                        targets.push(target);
                    }
                }
            }
        }
        if let Some((_, true)) = previous {
            let mut output = Output {
                tree,
                actions: store.action_interner(),
                privacy,
                nodes: &self.nodes,
                exits: &mut self.exits,
            };
            self.players.retain(|site, player| {
                let reuse = mount
                    .choreography
                    .iter()
                    .find(|decl| &decl.site == site)
                    .is_some_and(|decl| {
                        decl.expression == player.expression
                            && player
                                .runtime
                                .matches_reload(&player.program, &decl.program, None)
                            && player.runtime.bound_generations().all(|generation| {
                                targets.contains(&generation) || output.exits.contains(&generation)
                            })
                    });
                if !reuse {
                    player.runtime.cancel(|event| output.apply(event));
                }
                reuse
            });
        }
        for declaration in &mount.choreography {
            let frame = &mount.instances[declaration.instance];
            let input = Inputs::app(
                mount,
                store,
                Some(declaration.instance),
                frame.theme_parent,
                Some(tree),
            );
            let Ok(Some(ordinal)) = vm::evaluate_with(
                &mount.bundle,
                declaration.observer,
                &input,
                tree,
                |value, tree| {
                    let value = value.value();
                    value
                        .as_bool()
                        .map(u64::from)
                        .or_else(|| value.to_owned_value(tree, false).ok()?.as_u64())
                },
            ) else {
                continue;
            };
            let observed = ordinal_value(ordinal);
            if !self.players.contains_key(&declaration.site) {
                self.players.insert(
                    declaration.site.clone(),
                    Player {
                        program: declaration.program.clone(),
                        expression: declaration.expression,
                        runtime: Runtime::default(),
                    },
                );
            }
            let player = self
                .players
                .get_mut(&declaration.site)
                .expect("inserted choreography player");
            let mut candidates = Targets {
                tree,
                nodes: &self.nodes,
                sites: SmallVec::new(),
            };
            if let Some((previous, false)) = previous
                && let Some(prior) = previous
                    .choreography
                    .iter()
                    .find(|prior| prior.site == declaration.site)
            {
                for (name, &index) in &prior.targets {
                    let node = &previous.nodes[index];
                    if !declaration.targets.contains_key(name)
                        && candidates.tree.kind(node.node).is_some()
                    {
                        candidates.insert(name, (node.node, false, node.visible));
                    }
                }
            }
            for (name, &index) in &declaration.targets {
                let retained = &mount.nodes[index];
                let id = retained.node;
                if candidates.tree.kind(id).is_none() {
                    continue;
                }
                let visible =
                    std::iter::successors(Some(index), |&index| mount.nodes[index].parent).all(
                        |index| {
                            style::gates_pass(
                                mount,
                                &mount.nodes[index].gates,
                                store,
                                candidates.tree,
                                index,
                            )
                        },
                    );
                candidates.insert(name.as_str(), (id, visible, retained.visible));
            }
            let next = player
                .runtime
                .prepare(
                    &declaration.program,
                    &observed,
                    Duration::from_secs(FINITE_EXIT_SECONDS),
                    &mut candidates,
                )
                .map_err(|_| super::mount_error("E205", "invalid choreography schedule"))?;
            if next.changes_state() {
                for (generation, phase, property) in next.writers() {
                    if candidates
                        .nodes
                        .get(&generation)
                        .is_some_and(|id| candidates.tree.motion_sample_leased(id.node, property))
                    {
                        return Err(super::mount_error(
                            "E205",
                            "choreography channel already has an exclusive writer",
                        ));
                    }
                    if phase == Phase::Enter
                        && self.exits.remove(&generation)
                        && let Some(id) = candidates.nodes.get(&generation)
                    {
                        candidates.tree.set_pseudo_state(
                            id.node,
                            PseudoState::EXITING | PseudoState::ENDING,
                            false,
                        );
                        candidates.tree.resume_motion_samples(id.node);
                    }
                }
                for generation in next.retiring() {
                    if let Some(id) = candidates.nodes.get(&generation) {
                        self.exits.insert(generation);
                        candidates.tree.freeze_motion_samples(id.node);
                        candidates.tree.set_pseudo_state(
                            id.node,
                            PseudoState::EXITING | PseudoState::ENDING,
                            true,
                        );
                    }
                }
            }
            drop(candidates);
            let mut output = Output {
                tree,
                actions: store.action_interner(),
                privacy,
                nodes: &self.nodes,
                exits: &mut self.exits,
            };
            player
                .runtime
                .commit(next, (now, now), origin, reduced, |event| {
                    output.apply(event)
                });
            player.program = declaration.program.clone();
        }
        self.nodes.retain(|id, _| {
            targets.contains(id)
                || *id == generation(mount.root)
                || self
                    .players
                    .values()
                    .any(|p| p.runtime.generations().any(|target| target == *id))
        });
        if self.players.values().any(|player| player.runtime.busy()) {
            tree.request_anim_frame(mount.root);
        }
        Ok(())
    }
}

fn ordinal_value(mut ordinal: u64) -> UiValue {
    let mut bytes = [0u8; 20];
    let mut start = bytes.len();
    loop {
        start -= 1;
        bytes[start] = b'0' + (ordinal % 10) as u8;
        ordinal /= 10;
        if ordinal == 0 {
            break;
        }
    }
    let text = std::str::from_utf8(&bytes[start..]).expect("ascii digits");
    UiValue::from(text)
}

type TargetSite<'a> = (&'a str, (NodeId, bool, bool));

struct Targets<'a> {
    tree: &'a mut UiTree,
    nodes: &'a BTreeMap<Generation, OccupantId>,
    sites: SmallVec<[TargetSite<'a>; 8]>,
}

impl<'a> Targets<'a> {
    fn insert(&mut self, name: &'a str, state: (NodeId, bool, bool)) {
        if let Some((_, existing)) = self.sites.iter_mut().find(|(site, _)| *site == name) {
            *existing = state;
        } else {
            self.sites.push((name, state));
        }
    }
}

impl Candidate for Targets<'_> {
    fn generation(&mut self, site: &str, phase: Phase) -> Option<Generation> {
        let (_, (node, visible, was_visible)) =
            *self.sites.iter().find(|(name, _)| *name == site)?;
        match phase {
            Phase::Enter if visible => Some(generation(node)),
            Phase::Exit if !visible && was_visible && self.tree.bounds(node).is_some() => {
                Some(generation(node))
            }
            _ => None,
        }
    }

    fn channel(
        &mut self,
        generation: Generation,
        _: Phase,
        property: MotionProperty,
    ) -> Checked<Channel> {
        let current = self
            .nodes
            .get(&generation)
            .and_then(|id| self.tree.motion_sample(id.node, property))
            .and_then(Pose::new)
            .unwrap_or_else(|| {
                Pose::new(property.default_sample()).expect("finite default sample")
            });
        Ok(Channel {
            current,
            resting: current,
        })
    }

    fn theme_value(
        &mut self,
        _: Generation,
        _: Phase,
        entry: &crate::BlueprintEntry,
    ) -> Checked<UiValue> {
        Err(crate::blueprint::invalid(entry.span, "expected a verified keyframe sample").into())
    }

    fn encode(
        &mut self,
        property: MotionProperty,
        value: &UiValue,
        span: SourceSpan,
    ) -> Checked<Pose> {
        property
            .encode_sample(value)
            .and_then(Pose::new)
            .ok_or_else(|| crate::blueprint::invalid(span, "invalid keyframe sample").into())
    }
}

struct Output<'a> {
    tree: &'a mut UiTree,
    actions: &'a ActionInterner,
    privacy: u64,
    nodes: &'a BTreeMap<Generation, OccupantId>,
    exits: &'a mut BTreeSet<Generation>,
}

impl Output<'_> {
    fn live(&self, generation: Generation) -> Option<NodeId> {
        self.nodes
            .get(&generation)
            .filter(|id| id.is_live_in(self.tree))
            .map(|id| id.node)
    }

    fn apply(&mut self, event: Event<'_>) -> bool {
        match event {
            Event::Paint {
                generation,
                property,
                pose,
                ..
            } => {
                if let Some(id) = self.live(generation) {
                    self.tree
                        .set_motion_sample(id, property, Some(pose.lanes()));
                }
            }
            Event::Release {
                phase: Phase::Enter,
                generation,
                property,
                ..
            } => {
                if let Some(id) = self.live(generation) {
                    self.tree.set_motion_sample(id, property, None);
                }
            }
            Event::ReleaseExit { generation, .. } => {
                if self.exits.remove(&generation)
                    && let Some(id) = self.live(generation)
                {
                    let _ = self.tree.remove_subtree(id);
                }
            }
            Event::Marker {
                origin,
                target,
                event,
                crossing,
                ..
            } if origin.privacy_generation == self.privacy => {
                let id = target
                    .and_then(|target| self.nodes.get(&target))
                    .map_or(origin.node, |node| node.node);
                let marker = match event {
                    AuthoredMarkerEvent::Cue(spec) => MarkerEvent::Cue(spec.clone()),
                    AuthoredMarkerEvent::Emit(name) => {
                        let Some(action) = self.actions.lookup(name) else {
                            return true;
                        };
                        MarkerEvent::Emit(action)
                    }
                };
                return self.tree.emit_motion_marker_at(
                    id,
                    (origin.source, origin.seat),
                    &marker,
                    self.tree
                        .motion_subframe_offset_s(ClockDomain::Real, crossing),
                );
            }
            _ => (),
        }
        true
    }
}
