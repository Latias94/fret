//! Bridges a linked choreography to retained mount occupants and the tree clock.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use fret_core::{
    ClockDomain, NodeId, OccupantId, PseudoState, TreeId, UiTree,
    behaviors::{MarkerEvent, MotionProperty},
};
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::SparseSecondaryMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::blueprint::{SpanCheck, invalid, need};
use crate::motion::choreography::{
    Candidate, Channel, Event, Generation, Limits, Origin, Phase, Pose, Prepared, Program, Runtime,
    Targets,
};
use crate::motion::{AuthoredMarkerEvent, FINITE_EXIT_SECONDS, Keyframes, keyframe_value};
use crate::sandbox::{Checked, SandboxLimit};
use crate::store::{MountToken, next_id};
use crate::{
    BlueprintEntry as Entry, BlueprintNode as Node, DataStore, PropExpr, SourceSpan as Span,
    UiValue,
};

use super::{
    CompiledModule, Desired, InstanceId, MountedBlueprint, MountedNode, Property, PropertyValue,
    expand::{Expansion, Scope},
    theme_scope::ThemeScope,
};

const EXIT_LIMIT: Duration = Duration::from_secs(FINITE_EXIT_SECONDS);
const EDGE_SLOTS: usize = 16_384;
const TRACKS: usize = 4_096;
const MARKERS: usize = 4_096;

#[derive(Debug, Default)]
pub(super) struct Compiled {
    programs: FxHashMap<Span, Arc<Declaration>>,
    sites: FxHashSet<SmolStr>,
}

#[derive(Debug)]
struct Declaration {
    name: SmolStr,
    template: SmolStr,
    template_file: u32,
    enum_name: SmolStr,
    observe: PropExpr,
    program: Program,
    // Shared provenance for declaration owners and keyframe token references.
    source: Arc<crate::UiBlueprint>,
}

impl Declaration {
    fn same_observation(&self, next: &Self) -> bool {
        self.template == next.template
            && self.template_uri() == next.template_uri()
            && self.enum_name == next.enum_name
            && self.observe == next.observe
    }

    fn template_uri(&self) -> Option<&crate::asset::AssetUri> {
        self.source
            .dependencies
            .get(self.template_file as usize)
            .map(|file| &file.uri)
    }
}

impl Compiled {
    pub(super) fn is_empty(&self) -> bool {
        self.programs.is_empty()
    }

    pub(super) fn link(module: &CompiledModule, keyframes: &Keyframes) -> Checked<Self> {
        let mut result = Self::default();
        let Some(sites) = &module.sites else {
            return Ok(result);
        };
        let mut limits = Limits {
            edge_slots: EDGE_SLOTS,
            tracks: TRACKS,
            markers: MARKERS,
        };
        for template in module.source.declarations("template") {
            let declarations = template
                .children
                .iter()
                .filter(|node| node.tag == "@choreography");
            if declarations.clone().next().is_none() {
                continue;
            }
            let owner = SmolStr::new(module.source.qualified(template)?);
            let targets = Targets::index(&template.children, |node| {
                let proved = match node.tag.as_str() {
                    "if" | "else-if" | "else" | "match" => sites.is_structurally_keyed(node),
                    "match-arm" => module.type_tables.pattern(node.span).is_some(),
                    _ => node.prop("when").is_none() || node.key().is_some(),
                };
                proved.then(|| sites.key(node)).flatten().cloned()
            });
            let mut names = FxHashSet::default();
            let mut writers = BTreeSet::new();
            for declaration in declarations {
                let name = declaration.name()?;
                declaration
                    .span
                    .ensure(names.insert(name), "duplicate choreography name")?;
                let domain = need(
                    module.type_tables.choreography_domain(declaration.span),
                    declaration.span,
                    "choreography requires a non-null unit-only enum",
                )?;
                let program = Program::link(
                    declaration,
                    &domain,
                    &module.source,
                    keyframes,
                    module.sandbox.as_ref(),
                    limits,
                    |handle| targets.get(handle),
                )?;
                let crate::expr::MatchDomain::Enum {
                    name: enum_name, ..
                } = domain
                else {
                    unreachable!("linked choreography enum");
                };
                limits = program.remaining(limits);
                for (site, property) in program.writers().collect::<BTreeSet<_>>() {
                    declaration.span.ensure(
                        writers.insert((site.clone(), property)),
                        "choreographies can write the same target property simultaneously",
                    )?;
                }
                result.sites.extend(program.targets().cloned());
                result.programs.insert(
                    declaration.span,
                    Arc::new(Declaration {
                        name: name.into(),
                        template: owner.clone(),
                        template_file: template.span.file_id,
                        enum_name,
                        observe: declaration
                            .prop("observe")
                            .expect("linked observation")
                            .value
                            .clone(),
                        program,
                        source: Arc::clone(&module.source),
                    }),
                );
            }
        }
        Ok(result)
    }

    pub(super) fn site(
        &self,
        module: &CompiledModule,
        node: &Node,
        instance: Option<InstanceId>,
    ) -> Option<Site> {
        if self.sites.is_empty() || node.text("@handle").is_none() {
            return None;
        }
        let path = module.sites.as_ref()?.key(node)?;
        self.sites.contains(path).then(|| Site {
            instance: instance.expect("compiled target instance"),
            path: path.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Site {
    instance: InstanceId,
    path: SmolStr,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Observer(InstanceId, SmolStr);

pub(super) struct Observation {
    pub instance: InstanceId,
    pub declaration: Span,
    pub value: UiValue,
}

#[derive(Clone, Copy, Debug)]
struct Occupant {
    generation: Generation,
    node: NodeId,
}

#[derive(Default)]
pub(crate) struct Mount {
    players: FxHashMap<Observer, Player>,
    active: Vec<Observer>,
    live: FxHashMap<Site, Occupant>,
    outgoing: FxHashMap<Site, Generation>,
    nodes: FxHashMap<Generation, OccupantId>,
    exits: FxHashMap<(Observer, Generation), NodeId>,
    roots: FxHashMap<NodeId, usize>,
    released: Vec<NodeId>,
}

struct Player {
    declaration: Arc<Declaration>,
    runtime: Runtime,
    clock: ClockDomain,
    playback_clock: ClockDomain,
}

impl MountedBlueprint {
    /// Selects the clock for future edges of a choreography in a mounted template instance.
    /// An already committed edge keeps its clock through completion or interruption.
    #[must_use]
    pub fn set_choreography_clock_domain(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        instance: InstanceId,
        name: &str,
        clock: ClockDomain,
    ) -> bool {
        let token = MountToken(self.root_instance().0);
        if tree.kind(self.root()).is_none() {
            return false;
        }
        let Some(player) = store
            .choreography
            .mounts
            .get_mut(&(tree.id(), token))
            .and_then(|mount| mount.players.get_mut(&Observer(instance, name.into())))
        else {
            return false;
        };
        player.clock = clock;
        true
    }
}

#[derive(Default)]
pub(crate) struct Store {
    mounts: FxHashMap<(TreeId, MountToken), Mount>,
    active: FxHashMap<TreeId, BTreeMap<u64, MountToken>>,
}

impl Store {
    pub(crate) fn take(&mut self, tree: TreeId, token: MountToken) -> Mount {
        self.mounts.remove(&(tree, token)).unwrap_or_default()
    }

    pub(crate) fn put(&mut self, tree: TreeId, token: MountToken, mount: Mount) {
        if mount.active.is_empty() {
            self.remove_active(tree, token);
        } else {
            self.active.entry(tree).or_default().insert(token.0, token);
        }
        if !mount.players.is_empty() || !mount.released.is_empty() {
            self.mounts.insert((tree, token), mount);
        }
    }

    pub(crate) fn remove(&mut self, tree: TreeId, token: MountToken) {
        self.take(tree, token);
        self.remove_active(tree, token);
    }

    fn remove_active(&mut self, tree: TreeId, token: MountToken) {
        if let Some(active) = self.active.get_mut(&tree) {
            active.remove(&token.0);
            if active.is_empty() {
                self.active.remove(&tree);
            }
        }
    }

    pub(super) fn holds(&self, tree: TreeId, token: MountToken, id: NodeId) -> bool {
        self.mounts
            .get(&(tree, token))
            .is_some_and(|mount| mount.roots.contains_key(&id))
    }

    pub(super) fn contains(&self, tree: TreeId, token: MountToken) -> bool {
        self.mounts.contains_key(&(tree, token))
    }

    pub(crate) fn advance(
        &mut self,
        tree: &mut UiTree,
        actions: &mut fret_core::input::ActionInterner,
        privacy_generation: u64,
    ) -> bool {
        let id = tree.id();
        let mut busy = false;
        let Some(active) = self.active.get_mut(&id) else {
            return false;
        };
        active.retain(|_, token| {
            let mount = self
                .mounts
                .get_mut(&(id, *token))
                .expect("active choreography mount");
            busy |= mount.advance(tree, actions, privacy_generation);
            !mount.active.is_empty()
        });
        if active.is_empty() {
            self.active.remove(&id);
        }
        busy
    }
}

#[derive(Debug)]
pub(super) struct Plan {
    prepared: Vec<PreparedPlayer>,
    live: FxHashMap<Site, Occupant>,
    exits: FxHashMap<(Observer, Generation), NodeId>,
    outgoing: FxHashMap<Site, Generation>,
    pub retiring_roots: FxHashSet<NodeId>,
    reuse_on_reload: Option<FxHashSet<Observer>>,
}

#[derive(Debug)]
struct PreparedPlayer {
    key: Observer,
    declaration: Arc<Declaration>,
    observation: Prepared,
}

impl Plan {
    pub fn bind(&mut self, site: &Site, node: NodeId) {
        if let Some(target) = self.live.get_mut(site) {
            target.node = node;
        }
    }
}

impl Mount {
    pub(super) fn prepare(
        &self,
        tree: &mut UiTree,
        expansion: &mut Expansion<'_>,
        root: NodeId,
        mounted: &SparseSecondaryMap<NodeId, MountedNode>,
        desired: &[Desired],
        reloading: bool,
    ) -> Checked<Option<Plan>> {
        if expansion.choreography.is_empty() && self.players.is_empty() {
            return Ok(None);
        }
        let program = expansion.program;
        let mut candidate = MountCandidate {
            tree,
            expansion,
            desired: FxHashMap::default(),
            live: FxHashMap::default(),
            old: FxHashMap::default(),
            outgoing: FxHashMap::default(),
            instance: None,
            interrupted: &self.outgoing,
        };
        let mut retained = FxHashSet::default();
        candidate.index(
            Some(root),
            mounted,
            desired,
            &self.live,
            &self.roots,
            &mut retained,
        );
        for (site, &target) in &self.live {
            if retained.contains(&target.node) || candidate.tree.kind(target.node).is_none() {
                continue;
            }
            let Some(old) = mounted.get(target.node) else {
                continue;
            };
            let branch = std::iter::successors(Some(target.node), |&id| candidate.tree.parent(id))
                .take_while(|id| *id != root && !retained.contains(id))
                .last()
                .expect("retiring target");
            candidate
                .old
                .insert(target.generation, (target.node, &old.style.theme, branch));
            candidate.outgoing.insert(site.clone(), target.generation);
        }
        let empty = Runtime::default();
        let mut prepared = Vec::new();
        let mut exits = FxHashMap::default();
        let mut retiring_roots = FxHashSet::default();
        let mut reuse_on_reload = reloading.then(FxHashSet::default);
        let mut carried_exits = 0;
        for observation in std::mem::take(&mut candidate.expansion.choreography) {
            let declaration = Arc::clone(&program.choreography.programs[&observation.declaration]);
            let key = Observer(observation.instance, declaration.name.clone());
            let previous = self.players.get(&key).filter(|player| {
                !reloading
                    || player.declaration.same_observation(&declaration)
                        && player.runtime.survives_reload(
                            (&player.declaration.program, &player.declaration.source),
                            (&declaration.program, &declaration.source),
                        )
            });
            let runtime = previous.map_or(&empty, |player| &player.runtime);
            candidate.instance = Some(observation.instance);
            let next = runtime.prepare(
                &declaration.program,
                &observation.value,
                EXIT_LIMIT,
                &mut candidate,
            )?;
            for (generation, phase, property) in next.writers() {
                let node = match phase {
                    Phase::Exit => Some(candidate.old[&generation].0),
                    Phase::Enter => candidate.desired[&generation].1,
                };
                declaration.program.span.ensure(
                    node.is_none_or(|node| !candidate.tree.motion_sample_leased(node, property)),
                    "choreography channel already has an exclusive writer",
                )?;
            }
            if let Some(reuse) = &mut reuse_on_reload
                && previous.is_some()
            {
                reuse.insert(key.clone());
                if !next.changes_state() {
                    carried_exits += runtime.exit_count();
                }
            }
            for generation in next.retiring() {
                let root = candidate.old[&generation].2;
                exits.insert((key.clone(), generation), root);
                retiring_roots.insert(root);
            }
            prepared.push(PreparedPlayer {
                key,
                declaration,
                observation: next,
            });
        }
        program.check_limit(
            SandboxLimit::Timers,
            exits.len() + carried_exits,
            Span::default(),
        )?;
        let leased: FxHashSet<_> = exits.keys().map(|(_, generation)| *generation).collect();
        candidate
            .outgoing
            .retain(|_, generation| leased.contains(generation));
        Ok(Some(Plan {
            prepared,
            live: candidate.live,
            exits,
            outgoing: candidate.outgoing,
            retiring_roots,
            reuse_on_reload,
        }))
    }

    pub(super) fn commit(
        &mut self,
        tree: &mut UiTree,
        actions: &mut fret_core::input::ActionInterner,
        (root, privacy_generation): (NodeId, u64),
        plan: Plan,
    ) {
        let reduced = tree.reduced_motion();
        let (source, seat) = tree.motion_origin();
        let origin = Origin {
            node: root,
            source,
            seat,
            privacy_generation,
        };
        for (lease, branch) in plan.exits {
            if self.exits.insert(lease, branch).is_none() {
                *self.roots.entry(branch).or_default() += 1;
            }
        }
        self.outgoing.extend(plan.outgoing);
        let mut players = std::mem::take(&mut self.players);
        let mut output = Output {
            tree,
            actions,
            privacy_generation,
            nodes: &mut self.nodes,
            exits: &mut self.exits,
            roots: &mut self.roots,
            released: &mut self.released,
        };
        if let Some(reuse) = plan.reuse_on_reload {
            // Release obsolete writers before the accepted plans can claim their channels.
            for (key, mut player) in players.extract_if(|key, _| !reuse.contains(key)) {
                player
                    .runtime
                    .cancel(|event| output.apply(&key, event, None));
            }
            let retained: FxHashSet<_> = plan
                .live
                .values()
                .filter_map(|target| {
                    let previous = output.nodes.get(&target.generation)?;
                    (previous.node == target.node && previous.is_live_in(output.tree))
                        .then_some(target.generation)
                })
                .collect();
            for (key, player) in &mut players {
                // Check the reconciled occupant before reusing a generation's old schedule.
                let valid = player.runtime.bound_generations().all(|generation| {
                    retained.contains(&generation)
                        || output.exits.contains_key(&(key.clone(), generation))
                            && output
                                .nodes
                                .get(&generation)
                                .is_some_and(|target| target.is_live_in(output.tree))
                });
                if !valid {
                    player
                        .runtime
                        .cancel(|event| output.apply(key, event, None));
                }
            }
        }
        self.live = plan.live;
        for target in self.live.values() {
            if let Some(node) = output.tree.occupant_id(target.node) {
                output.nodes.insert(target.generation, node);
            }
        }
        self.active.clear();
        for PreparedPlayer {
            key,
            declaration,
            observation,
        } in plan.prepared
        {
            let mut player = players.remove(&key).unwrap_or_else(|| Player {
                declaration: Arc::clone(&declaration),
                runtime: Runtime::default(),
                clock: ClockDomain::Real,
                playback_clock: ClockDomain::Real,
            });
            player.declaration = declaration;
            let now = output.tree.motion_time_in(player.clock);
            let previous_now = output.tree.motion_time_in(player.playback_clock);
            let changes_state = observation.changes_state();
            let accepted =
                player
                    .runtime
                    .commit(observation, (now, previous_now), origin, reduced, |event| {
                        output.apply(&key, event, None)
                    });
            debug_assert!(accepted, "prepared against the published observation");
            if accepted && changes_state {
                player.playback_clock = player.clock;
            }
            if player.runtime.busy() {
                self.active.push(key.clone());
            }
            self.players.insert(key, player);
        }
        for (key, mut player) in players {
            player
                .runtime
                .cancel(|event| output.apply(&key, event, None));
        }
        self.prune_generations();
        if !self.active.is_empty() {
            tree.request_anim_frame(root);
        }
    }

    pub(crate) fn advance(
        &mut self,
        tree: &mut UiTree,
        actions: &mut fret_core::input::ActionInterner,
        privacy_generation: u64,
    ) -> bool {
        let reduced = tree.reduced_motion();
        let mut output = Output {
            tree,
            actions,
            privacy_generation,
            nodes: &mut self.nodes,
            exits: &mut self.exits,
            roots: &mut self.roots,
            released: &mut self.released,
        };
        let was_active = self.active.len();
        let exits = output.exits.len();
        self.active.retain(|key| {
            let player = self.players.get_mut(key).expect("active choreography");
            let clock = player.playback_clock;
            let now = output.tree.motion_time_in(clock);
            player
                .runtime
                .advance(now, reduced, |event| output.apply(key, event, Some(clock)))
        });
        if self.active.len() != was_active || output.exits.len() != exits {
            self.prune_generations();
        }
        was_active != 0
    }

    fn prune_generations(&mut self) {
        let occupied: FxHashSet<_> = self
            .live
            .values()
            .map(|target| target.generation)
            .chain(
                self.active
                    .iter()
                    .flat_map(|key| self.players[key].runtime.generations()),
            )
            .collect();
        self.nodes
            .retain(|generation, _| occupied.contains(generation));
        self.outgoing
            .retain(|_, generation| self.nodes.contains_key(generation));
    }

    pub(super) fn take_released(&mut self) -> Vec<NodeId> {
        std::mem::take(&mut self.released)
    }
}

struct MountCandidate<'a, 'b> {
    tree: &'a mut UiTree,
    expansion: &'a mut Expansion<'b>,
    desired: FxHashMap<Generation, (&'a Desired, Option<NodeId>)>,
    live: FxHashMap<Site, Occupant>,
    old: FxHashMap<Generation, (NodeId, &'a ThemeScope, NodeId)>,
    outgoing: FxHashMap<Site, Generation>,
    interrupted: &'a FxHashMap<Site, Generation>,
    instance: Option<InstanceId>,
}

impl<'a> MountCandidate<'a, '_> {
    fn index(
        &mut self,
        parent: Option<NodeId>,
        mounted: &SparseSecondaryMap<NodeId, MountedNode>,
        desired: &'a [Desired],
        previous: &FxHashMap<Site, Occupant>,
        held: &FxHashMap<NodeId, usize>,
        retained: &mut FxHashSet<NodeId>,
    ) {
        let existing: FxHashMap<_, _> = parent
            .into_iter()
            .flat_map(|parent| self.tree.children(parent))
            .filter(|id| !held.contains_key(id))
            .filter_map(|&id| Some((&mounted.get(id)?.identity, id)))
            .collect();
        for node in desired {
            let old = existing
                .get(&node.node.identity)
                .copied()
                .filter(|&id| mounted[id].tag != "host_slot" || node.node.tag == "host_slot");
            retained.extend(old);
            if let Some(site) = &node.choreography_site {
                let generation = previous
                    .get(site)
                    .filter(|target| Some(target.node) == old)
                    .map_or_else(|| Generation(next_id()), |target| target.generation);
                self.live.insert(
                    site.clone(),
                    Occupant {
                        generation,
                        node: NodeId::default(),
                    },
                );
                self.desired.insert(generation, (node, old));
            }
            self.index(old, mounted, &node.children, previous, held, retained);
        }
    }

    fn resting(&mut self, desired: &Desired, property: MotionProperty) -> Checked<Pose> {
        let matched = desired
            .node
            .properties()
            .rev()
            .find(|(_, Property(name, value, _))| {
                MotionProperty::from_name(name) == Some(property)
                    && !matches!(value, PropertyValue::Declaration(..))
            });
        if let Some((index, Property(_, value, span))) = matched {
            let value = match value {
                PropertyValue::Literal(value) => value.clone(),
                PropertyValue::Bound(expr) => {
                    match desired.seeds.get(index).and_then(Option::as_ref) {
                        Some(value) => value.clone(),
                        None => self
                            .expansion
                            .store
                            .evaluate_binding(
                                expr,
                                self.expansion.program.string_limit().unwrap_or(usize::MAX),
                            )
                            .map_err(|error| {
                                invalid(span.unwrap_or_default(), error.to_string())
                            })?,
                    }
                }
                PropertyValue::Declaration(..) => unreachable!("filtered declaration"),
            };
            return self.encode(
                property,
                &keyframe_value(property, value, span.unwrap_or_default())?,
                span.unwrap_or_default(),
            );
        }
        Ok(default_pose(property))
    }

    fn sampled(&mut self, node: NodeId, property: MotionProperty) -> Option<Pose> {
        self.tree.motion_sample(node, property).and_then(Pose::new)
    }
}

impl Candidate for MountCandidate<'_, '_> {
    fn generation(&mut self, site: &str, phase: Phase) -> Option<Generation> {
        let key = Site {
            instance: self.instance?,
            path: site.into(),
        };
        match phase {
            Phase::Enter => self.live.get(&key).map(|target| target.generation),
            Phase::Exit => self.outgoing.get(&key).copied(),
        }
    }

    fn interrupted_generation(&self, site: &str) -> Option<Generation> {
        let key = Site {
            instance: self.instance?,
            path: site.into(),
        };
        self.interrupted.get(&key).copied()
    }

    fn channel(
        &mut self,
        generation: Generation,
        phase: Phase,
        property: MotionProperty,
    ) -> Checked<Channel> {
        if phase == Phase::Exit {
            let current = self
                .sampled(self.old[&generation].0, property)
                .ok_or_else(|| invalid(Span::default(), "unavailable retiring paint sample"))?;
            return Ok(Channel {
                current,
                resting: default_pose(property),
            });
        }
        let (desired, old) = self.desired[&generation];
        let resting = self.resting(desired, property)?;
        let current = old
            .and_then(|old| self.sampled(old, property))
            .unwrap_or(resting);
        Ok(Channel { current, resting })
    }

    fn theme_value(
        &mut self,
        generation: Generation,
        phase: Phase,
        entry: &Entry,
    ) -> Checked<UiValue> {
        let theme = match phase {
            Phase::Enter => &self.desired[&generation].0.node.style.theme,
            Phase::Exit => self.old[&generation].1,
        };
        self.expansion.read(&Scope::for_theme(theme.clone()), entry)
    }

    fn encode(&mut self, property: MotionProperty, value: &UiValue, span: Span) -> Checked<Pose> {
        property
            .encode_sample(value)
            .and_then(Pose::new)
            .ok_or_else(|| invalid(span, "expected a finite choreography paint sample").into())
    }
}

struct Output<'a> {
    tree: &'a mut UiTree,
    actions: &'a mut fret_core::input::ActionInterner,
    privacy_generation: u64,
    nodes: &'a mut FxHashMap<Generation, OccupantId>,
    exits: &'a mut FxHashMap<(Observer, Generation), NodeId>,
    roots: &'a mut FxHashMap<NodeId, usize>,
    released: &'a mut Vec<NodeId>,
}

fn default_pose(property: MotionProperty) -> Pose {
    Pose::new(property.default_sample()).expect("finite default motion sample")
}

impl Output<'_> {
    fn apply(&mut self, observer: &Observer, event: Event<'_>, clock: Option<ClockDomain>) -> bool {
        match event {
            Event::Paint {
                generation,
                property,
                pose,
                ..
            } => {
                if let Some(node) = self.nodes.get(&generation) {
                    self.tree
                        .set_motion_sample(node.node, property, Some(pose.lanes()));
                }
            }
            Event::Release {
                generation,
                property,
                phase: Phase::Enter,
                ..
            } => {
                if let Some(node) = self
                    .nodes
                    .get(&generation)
                    .filter(|node| node.is_live_in(self.tree))
                {
                    self.tree.set_motion_sample(node.node, property, None);
                }
            }
            Event::Marker {
                origin,
                target,
                event,
                crossing,
                ..
            } => {
                if origin.privacy_generation != self.privacy_generation {
                    return true;
                }
                let node = target
                    .and_then(|target| self.nodes.get(&target).map(|node| node.node))
                    .unwrap_or(origin.node);
                let marker = match event {
                    AuthoredMarkerEvent::Cue(cue) => MarkerEvent::Cue(cue.clone()),
                    AuthoredMarkerEvent::Emit(name) => MarkerEvent::Emit(self.actions.intern(name)),
                };
                let offset = clock.map_or(0.0, |clock| {
                    self.tree.motion_subframe_offset_s(clock, crossing)
                });
                return self.tree.emit_motion_marker_at(
                    node,
                    (origin.source, origin.seat),
                    &marker,
                    offset,
                );
            }
            Event::ReleaseExit { generation, .. } => {
                let Some(root) = self.exits.remove(&(observer.clone(), generation)) else {
                    return true;
                };
                let count = self.roots.get_mut(&root).expect("retiring root");
                *count -= 1;
                if *count == 0 {
                    self.roots.remove(&root);
                    let mut pending: SmallVec<[_; 8]> = SmallVec::from_slice(&[root]);
                    while let Some(node) = pending.pop() {
                        self.released.push(node);
                        pending.extend_from_slice(self.tree.children(node));
                    }
                    let _ = self.tree.remove_subtree(root);
                }
            }
            _ => {}
        }
        true
    }
}

pub(super) fn freeze(tree: &mut UiTree, root: NodeId) {
    use fret_core::layout::{EdgeInsets, Length::Px, Position};

    tree.set_pseudo_state(root, PseudoState::EXITING, true);
    let mut pending = SmallVec::<[_; 8]>::from_slice(&[root]);
    while let Some(id) = pending.pop() {
        pending.extend_from_slice(tree.children(id));
        tree.freeze_motion_samples(id);
        if let Some(bounds) = tree.local_bounds(id)
            && let Ok(mut node) = tree.node_mut(id)
        {
            let _ = node.edit_style(|style| {
                style.position = Position::Absolute;
                style.inset = EdgeInsets {
                    left: Some(Px(bounds.x)),
                    top: Px(bounds.y),
                    ..EdgeInsets::default()
                };
                style.width = Px(bounds.width);
                style.height = Px(bounds.height);
                style.margin = EdgeInsets::ZERO;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        UiBlueprint,
        expr::tests::equal,
        frame::{SurfaceFrame, SurfaceFrameInput},
        patch::test_support::{BlueprintFixture, arg, node, prop, px, state, template},
    };
    use fret_core::{
        behaviors::{Curve, TransitionSpec},
        layout::ViewportMetrics,
    };

    use super::*;

    fn blueprint() -> UiBlueprint {
        let fixture = BlueprintFixture::default();
        let play = |sequence, handle, duration, exit| {
            let mut entries = vec![
                arg(sequence),
                prop("target", handle),
                prop("duration", duration),
                prop("curve", "linear"),
            ];
            if exit {
                entries.push(prop("phase", "exit"));
            }
            node("play", entries, [])
        };
        let choreography = |name, wait, events| {
            let mut edge = vec![prop("from", "First"), prop("to", "Second")];
            if wait {
                edge.push(prop("handoff", "wait-exit"));
            }
            fixture.typed(
                node(
                    "@choreography",
                    [arg(name), fixture.read("observe", "mode")],
                    [node("@edge", edge, events)],
                ),
                "Mode",
            )
        };
        let game = choreography(
            "gameplay",
            true,
            vec![
                play("outgoing", "old", 250.0, true),
                play("incoming", "new", 250.0, false),
                node("cue", [arg("audio/sim"), prop("at", 0.0)], []),
            ],
        );
        let ui = choreography(
            "interface",
            false,
            vec![
                play("ui_slide", "steady", 500.0, false),
                node("cue", [arg("audio/real"), prop("at", 62.5)], []),
            ],
        );
        let frame = |offset: f64, property, value: UiValue, easing| {
            let mut properties = vec![node(property, [arg(value)], [])];
            if let Some(easing) = easing {
                properties.push(node("curve", [arg(easing)], []));
            }
            node("at", [arg(offset)], properties)
        };
        let fade = |name, start: f64, end: f64| {
            node(
                "keyframes",
                [arg(name)],
                [
                    frame(0.0, "opacity", start.into(), None),
                    frame(1.0, "opacity", end.into(), None),
                ],
            )
        };
        let slide = node(
            "keyframes",
            [arg("ui_slide")],
            [
                frame(0.0, "translate-x", px(0.0), Some("ease-in")),
                frame(0.5, "translate-x", px(16.0), None),
                frame(1.0, "translate-x", px(32.0), None),
            ],
        );
        let panel = node(
            "box",
            [
                prop("@handle", "panel"),
                prop("@portal-host-space", "local"),
                prop("@portal-host-clip", "panel"),
                prop("@portal-host-modal", "local"),
                prop("width", px(160.0)),
                prop("height", px(80.0)),
            ],
            [],
        );
        let steady = node(
            "box",
            [
                prop("@handle", "steady"),
                prop("key", "steady"),
                fixture.read("opacity", "alpha"),
                prop("width", px(40.0)),
                prop("height", px(20.0)),
            ],
            [],
        );
        let focus = node(
            "button",
            [
                prop("key", "focus"),
                prop("width", px(30.0)),
                prop("height", px(20.0)),
                prop("focusable", true),
                fixture.read("@focus-request", "focus_sequence"),
            ],
            [],
        );
        let overlay = node(
            "box",
            [
                prop("@handle", "overlay"),
                prop("@portal-target", "panel"),
                prop("key", "overlay"),
                prop("width", px(80.0)),
                prop("height", px(40.0)),
            ],
            [focus],
        );
        let branch = |name, key, mode, mut siblings: Vec<Node>| {
            let content = node(
                "box",
                [
                    prop("@handle", name),
                    prop("key", name),
                    prop("width", px(30.0)),
                    prop("height", px(15.0)),
                ],
                [],
            );
            siblings.insert(0, content);
            node(
                "if",
                [
                    fixture.expression(None, equal(fixture.path("mode"), mode)),
                    prop("@site-key", key),
                ],
                siblings,
            )
        };
        let main = template(
            "Main",
            [
                game,
                ui,
                panel,
                steady,
                branch("old", "old-branch", "First", vec![]),
                branch("new", "new-branch", "Second", vec![overlay]),
            ],
        );
        let mode = fixture.typed(state("mode", "string", "First"), "Mode");
        fixture.finish([
            node(
                "@enum",
                [arg("Mode")],
                [
                    node("@member", [arg("First")], []),
                    node("@member", [arg("Second")], []),
                ],
            ),
            mode,
            state("focus_sequence", "int", 0_i64),
            state("alpha", "float", 1.0),
            fade("outgoing", 1.0, 0.0),
            fade("incoming", 0.0, 1.0),
            slide,
            main,
        ])
    }

    #[test]
    fn frozen_sim_wait_exit_allows_real_choreography_transitions_portal_and_focus() {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        tree.set_cue_capacity(8);
        let mut mount = blueprint()
            .compile(&[])
            .unwrap()
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let root = mount.root();
        let instance = mount.root_instance();
        let mode = store.find_path(&mount.namespace().qualify("mode")).unwrap();
        let alpha = store
            .find_path(&mount.namespace().qualify("alpha"))
            .unwrap();
        let sequence = store
            .find_path(&mount.namespace().qualify("focus_sequence"))
            .unwrap();
        assert!(mount.set_choreography_clock_domain(
            &tree,
            &mut store,
            instance,
            "gameplay",
            ClockDomain::Sim
        ));
        let mut text = Default::default();
        let mut paint = Default::default();
        let mut draw = Default::default();
        let mut frame = |tree: &mut UiTree,
                         store: &mut DataStore,
                         mount: &mut MountedBlueprint,
                         epoch,
                         real_dt,
                         sim_dt| {
            let input =
                SurfaceFrameInput::new(root, ViewportMetrics::new([240.0, 180.0]), 1.0, real_dt)
                    .with_frame_epoch(epoch);
            SurfaceFrame {
                tree,
                store,
                text: &mut text,
                paint_cache: &mut paint,
                draw_list: &mut draw,
            }
            .step(input, [mount], |tree| {
                let _ = tree.tick_animations_domains_for_frame(epoch, real_dt, sim_dt);
            })
            .unwrap();
        };
        let old = tree.find_by_key(root, "old").unwrap();
        let steady = tree.find_by_key(root, "steady").unwrap();
        tree.set_transitions(
            steady,
            &[(
                MotionProperty::Opacity,
                TransitionSpec {
                    duration: 0.25,
                    curve: Curve::Linear,
                },
            )],
        );
        frame(&mut tree, &mut store, &mut mount, 1, 0.0, 0.0);
        assert!(store.set(mode, "Second".into()));
        assert!(store.set(alpha, 0.0.into()));
        frame(&mut tree, &mut store, &mut mount, 2, 0.125, 0.0);

        let new = tree.find_by_key(root, "new").unwrap();
        let overlay = tree.find_by_key(root, "overlay").unwrap();
        let focus = tree.find_by_key(root, "focus").unwrap();
        assert_eq!(tree.layer_surface(overlay), Some(root));
        assert!(tree.layer_placement(overlay).is_some());
        assert!(!mount.is_live_node(old));
        assert_eq!(tree.style(old).unwrap().opacity, 1.0);
        assert_eq!(tree.style(new).unwrap().opacity, 0.0);
        assert_eq!(tree.style(steady).unwrap().opacity, 0.5);
        let eased = Curve::CubicBezier(0.42, 0.0, 1.0, 1.0).sample(0.5) * 16.0;
        assert_eq!(tree.transform(steady).unwrap().translate[0], eased);
        let cues: Vec<_> = tree.drain_cues().collect();
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].cue.0.as_str(), "audio/real");
        assert_eq!(cues[0].subframe_offset_s, 0.0625);

        assert!(store.set(sequence, 1.into()));
        frame(&mut tree, &mut store, &mut mount, 3, 0.125, 0.0);
        assert_eq!(tree.focused(), Some(focus));
        assert_eq!(tree.style(steady).unwrap().opacity, 0.0);
        assert_eq!(tree.transform(steady).unwrap().translate[0], 16.0);
        assert_eq!(tree.style(old).unwrap().opacity, 1.0);
        assert_eq!(tree.style(new).unwrap().opacity, 0.0);
        assert!(tree.drain_cues().next().is_none());

        frame(&mut tree, &mut store, &mut mount, 4, 0.125, 0.375);
        assert!(tree.kind(old).is_none());
        assert_eq!(tree.style(new).unwrap().opacity, 0.5);
        assert_eq!(tree.focused(), Some(focus));
        let cues: Vec<_> = tree.drain_cues().collect();
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].cue.0.as_str(), "audio/sim");
        assert!((cues[0].subframe_offset_s - 1.0 / 12.0).abs() < 1e-6);
        assert_eq!(tree.animation_tick_count(), 4);
    }

    #[test]
    fn scrub_writer_conflict_rejects_choreography_before_publication() {
        use crate::motion::scrub::ScrubTrackError;
        use fret_core::behaviors::KeyframeTrack;

        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mount = blueprint()
            .compile(&[])
            .unwrap()
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let root = mount.root();
        let mode = store.find_path(&mount.namespace().qualify("mode")).unwrap();
        let alpha = store
            .find_path(&mount.namespace().qualify("alpha"))
            .unwrap();
        let steady = tree.find_by_key(root, "steady").unwrap();
        let old = tree.find_by_key(root, "old").unwrap();
        let track =
            KeyframeTrack::new(MotionProperty::TranslateX, vec![(0.0, 5.0.into())]).unwrap();
        let timing = TransitionSpec {
            duration: 1.0,
            curve: Curve::Linear,
        };
        let scrub = store
            .bind_scrubbed_keyframes(&mut tree, steady, alpha, track.clone(), timing)
            .unwrap();
        assert!(store.set(mode, "Second".into()));
        assert!(mount.flush(&mut tree, &mut store).is_err());
        assert!(mount.is_live_node(old));
        assert!(tree.find_by_key(root, "new").is_none());
        assert_eq!(tree.transform(steady).unwrap().translate[0], 5.0);

        assert!(scrub.detach(&mut tree));
        mount.flush(&mut tree, &mut store).unwrap();
        assert!(tree.find_by_key(root, "new").is_some());
        assert!(matches!(
            store.bind_scrubbed_keyframes(&mut tree, steady, alpha, track, timing),
            Err(ScrubTrackError::WriterConflict)
        ));
    }
}
