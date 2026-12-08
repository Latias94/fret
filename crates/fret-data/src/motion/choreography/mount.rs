//! Bridges a linked choreography to retained mount occupants and the tree clock.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use fret_core::{
    NodeId, PseudoState, TreeId, UiTree,
    behaviors::{MarkerEvent, MotionProperty},
};
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::SparseSecondaryMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::blueprint::{SpanCheck, invalid};
use crate::expr::ActionResult;
use crate::lowering::types::{Members, Type, TypeId};
use crate::motion::choreography::{
    Candidate, Channel, Event, Generation, Limits, Origin, Phase, Pose, Prepared, Program, Runtime,
    Targets,
};
use crate::motion::{AuthoredMarkerEvent, FINITE_EXIT_SECONDS, Keyframes, keyframe_value};
use crate::sandbox::{Checked, SandboxLimit};
use crate::store::{MountToken, next_id};
use crate::{BlueprintEntry as Entry, BlueprintNode as Node, SourceSpan as Span, UiValue};

use super::{
    CompiledModule, Desired, InstanceId, MountedNode, Property, PropertyValue,
    expand::{Expansion, Scope},
    theme_scope::ThemeScope,
};

const EXIT_LIMIT: Duration = Duration::from_secs(FINITE_EXIT_SECONDS);
const EDGE_SLOTS: usize = 16_384;
const TRACKS: usize = 4_096;
const MARKERS: usize = 4_096;

#[derive(Debug, Default)]
pub(super) struct Compiled {
    programs: FxHashMap<Span, Program>,
    sites: FxHashSet<SmolStr>,
    focus_requests: bool,
}

impl Compiled {
    pub(super) fn is_empty(&self) -> bool {
        self.programs.is_empty()
    }

    pub(super) fn uses_focus_requests(&self) -> bool {
        self.focus_requests
    }

    pub(super) fn link(module: &CompiledModule, keyframes: &Keyframes) -> Checked<Self> {
        let mut result = Self {
            focus_requests: validate_motion_values(module)?,
            ..Default::default()
        };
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
                declaration.span.ensure(
                    names.insert(declaration.name()?),
                    "duplicate choreography name",
                )?;
                let domain = module
                    .type_tables
                    .choreography_domain(declaration.span)
                    .ok_or_else(|| {
                        invalid(
                            declaration.span,
                            "choreography requires a non-null unit-only enum",
                        )
                    })?;
                let program = Program::link(
                    declaration,
                    &domain,
                    &module.source,
                    keyframes,
                    module.sandbox.as_ref(),
                    limits,
                    |handle| targets.get(handle),
                )?;
                limits = program.remaining(limits);
                for (site, property) in program.writers().collect::<BTreeSet<_>>() {
                    declaration.span.ensure(
                        writers.insert((site.clone(), property)),
                        "choreographies can write the same target property simultaneously",
                    )?;
                }
                result.sites.extend(program.targets().cloned());
                result.programs.insert(declaration.span, program);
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

/// Checks declared types that share storage with ordinary values, such as
/// `Action` and `String`, using the declarations and already compiled expressions.
fn validate_motion_values(module: &CompiledModule) -> crate::blueprint::Parsed<bool> {
    use crate::motion::{FOCUS_REQUEST, validate_impulse};
    use crate::{ValueKind, blueprint::path_head};

    type Locals<'a> = SmallVec<[(&'a str, Option<TypeId>); 8]>;

    fn path_type(
        module: &CompiledModule,
        file: u32,
        path: &str,
        locals: &Locals<'_>,
    ) -> Option<TypeId> {
        let types = &module.type_tables;
        let head = path_head(path);
        let mut ty = if let Some((_, ty)) = locals.iter().rfind(|(name, _)| *name == head) {
            (*ty)?
        } else if let Some(name) = module
            .source
            .local_name(file, head, |name| module.local.contains(name))
        {
            module
                .definitions
                .iter()
                .find(|decl| decl.name == name.as_ref())?
                .linked
                .as_ref()?
                .id
        } else {
            if let Some((declared, _)) = module.externs.get(path) {
                return Some(declared.linked.as_ref()?.id);
            }
            module.externs.get(head)?.0.linked.as_ref()?.id
        };
        for field in path.split('.').skip(1) {
            let base = types.nonnull(ty);
            ty = if let Some(Type::Map(item)) = types.get_type(base) {
                *item
            } else {
                let (_, Members::Struct(fields)) = types.nominal_type(base)? else {
                    return None;
                };
                fields.iter().find(|(name, ..)| name == field)?.1
            };
        }
        Some(ty)
    }

    fn visit<'a>(
        module: &CompiledModule,
        node: &'a Node,
        locals: &mut Locals<'a>,
        focus_requests: &mut bool,
    ) -> crate::blueprint::Parsed<()> {
        let types = &module.type_tables;
        for (entry, delay) in [
            (node.prop(FOCUS_REQUEST), false),
            (
                node.prop("restart").filter(|_| node.tag == "animation"),
                false,
            ),
            (
                node.prop("delay")
                    .filter(|_| matches!(node.tag.as_str(), "animation" | "exit")),
                true,
            ),
        ] {
            let Some(entry) = entry else { continue };
            *focus_requests |= entry.field() == FOCUS_REQUEST;
            let message = if delay {
                "expected an animation delay of type Duration"
            } else {
                "expected a discrete impulse value"
            };
            let file = entry.span.file_id;
            let ty_of = |path| path_type(module, file, path, locals);
            let is_supported = |id| {
                let id = types.nonnull(id);
                match types.get_type(id) {
                    Some(Type::Value) | None => true,
                    Some(Type::Scalar(name, _)) if delay => name == "Duration",
                    Some(Type::Scalar(name, _)) => matches!(
                        name.as_str(),
                        "Int" | "I64" | "u64" | "U64" | "String" | "Bool" | "Null"
                    ),
                    Some(Type::RowKey | Type::Union(_)) if !delay => true,
                    Some(Type::Nominal(_)) if !delay => {
                        matches!(types.nominal_type(id), Some((_, Members::Enum(_))))
                    }
                    _ => false,
                }
            };
            if let Some(value) = entry
                .literal()
                .as_ref()
                .or_else(|| module.expression(entry)?.constant())
            {
                if delay {
                    entry
                        .span
                        .ensure(matches!(value, UiValue::F64(_)), message)?;
                } else {
                    validate_impulse(entry.span, value)?;
                }
                continue;
            }
            let Some(expr) = module.expression(entry) else {
                continue;
            };
            for result in expr.action_results() {
                let ActionResult::Path(path) = result else {
                    continue;
                };
                let Some(path) = module.symbols.resolve(path) else {
                    continue;
                };
                entry.span.ensure(
                    (path.contains('.') || !path.starts_with('&'))
                        && ty_of(path).is_none_or(is_supported),
                    message,
                )?;
            }
            let kind = expr.static_kind(|path| {
                let id = ty_of(module.symbols.resolve(path)?)?;
                match types.get_type(types.nonnull(id))? {
                    Type::Scalar(_, kind) => Some(*kind),
                    _ => None,
                }
            });
            entry.span.ensure(
                kind.is_none_or(|kind| {
                    if delay {
                        kind == ValueKind::F64
                    } else {
                        matches!(
                            kind,
                            ValueKind::I64
                                | ValueKind::U64
                                | ValueKind::Bool
                                | ValueKind::Str
                                | ValueKind::Null
                                | ValueKind::Object
                        )
                    }
                }),
                message,
            )?;
        }

        let start = locals.len();
        let declared = |node: &'a Node| -> crate::blueprint::Parsed<_> {
            Ok((node.name()?, types.declaration_type(node.span)))
        };
        if node.tag == "template" {
            for child in &node.children {
                if matches!(child.tag.as_str(), "param" | "state" | "computed" | "out") {
                    locals.push(declared(child)?);
                }
            }
        } else if matches!(node.tag.as_str(), "for" | "virtual-for") {
            if let Some(name) = node.text("item") {
                let item = if node.tag == "for" {
                    node.prop("in")
                        .and_then(|entry| module.expression(entry)?.direct_path())
                        .and_then(|path| module.symbols.resolve(path))
                        .and_then(|path| path_type(module, node.span.file_id, path, locals))
                        .and_then(|id| match types.get_type(types.nonnull(id))? {
                            Type::List(item) => Some(*item),
                            _ => None,
                        })
                } else {
                    types.declaration_type(node.span)
                };
                locals.push((name, item));
            }
            if let Some(index) = node.text("@index") {
                locals.push((index, None));
            }
        } else if let Some(binder) = node.text("@pattern-binder") {
            locals.push((binder, None));
        }
        for child in &node.children {
            visit(module, child, locals, focus_requests)?;
            if matches!(child.tag.as_str(), "let" | "consume") {
                locals.push(declared(child)?);
            }
        }
        locals.truncate(start);
        Ok(())
    }

    let mut focus_requests = false;
    let mut locals = Locals::new();
    for decl in &module.source.declarations {
        visit(module, decl, &mut locals, &mut focus_requests)?;
    }
    Ok(focus_requests)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Site {
    instance: InstanceId,
    path: SmolStr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Observer(InstanceId, Span);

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
    players: FxHashMap<Observer, Runtime>,
    active: Vec<Observer>,
    live: FxHashMap<Site, Occupant>,
    outgoing: FxHashMap<Site, Generation>,
    nodes: FxHashMap<Generation, NodeId>,
    exits: FxHashMap<(Observer, Generation), NodeId>,
    roots: FxHashMap<NodeId, usize>,
    released: Vec<NodeId>,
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
    prepared: Vec<(Observer, Prepared)>,
    live: FxHashMap<Site, Occupant>,
    exits: FxHashMap<(Observer, Generation), NodeId>,
    outgoing: FxHashMap<Site, Generation>,
    pub retiring_roots: FxHashSet<NodeId>,
    reset: bool,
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
        reset: bool,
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
        for observation in std::mem::take(&mut candidate.expansion.choreography) {
            let key = Observer(observation.instance, observation.declaration);
            let player = if reset {
                &empty
            } else {
                self.players.get(&key).unwrap_or(&empty)
            };
            candidate.instance = Some(observation.instance);
            let next = player.prepare(
                &program.choreography.programs[&observation.declaration],
                &observation.value,
                EXIT_LIMIT,
                &mut candidate,
            )?;
            for generation in next.retiring() {
                let root = candidate.old[&generation].2;
                exits.insert((key, generation), root);
                retiring_roots.insert(root);
            }
            prepared.push((key, next));
        }
        program.check_limit(SandboxLimit::Timers, exits.len(), Span::default())?;
        let leased: FxHashSet<_> = exits.keys().map(|&(_, generation)| generation).collect();
        candidate
            .outgoing
            .retain(|_, generation| leased.contains(generation));
        Ok(Some(Plan {
            prepared,
            live: candidate.live,
            exits,
            outgoing: candidate.outgoing,
            retiring_roots,
            reset,
        }))
    }

    pub(super) fn commit(
        &mut self,
        tree: &mut UiTree,
        actions: &mut fret_core::input::ActionInterner,
        (root, privacy_generation): (NodeId, u64),
        plan: Plan,
    ) {
        let now = tree.motion_time();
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
        self.live = plan.live;
        for target in self.live.values() {
            self.nodes.insert(target.generation, target.node);
        }
        let mut players = std::mem::take(&mut self.players);
        let mut output = Output {
            tree,
            actions,
            privacy_generation,
            nodes: &self.nodes,
            exits: &mut self.exits,
            roots: &mut self.roots,
            released: &mut self.released,
        };
        if plan.reset {
            // Retire every old writer before any new playback takes the same channel.
            for (key, player) in players.drain() {
                player.retire(|event| output.apply(key, event));
            }
        }
        self.active.clear();
        for (key, prepared) in plan.prepared {
            let mut player = players.remove(&key).unwrap_or_default();
            let accepted = player.commit(prepared, now, origin, reduced, |event| {
                output.apply(key, event)
            });
            debug_assert!(accepted, "prepared against the published observation");
            if player.busy() {
                self.active.push(key);
            }
            self.players.insert(key, player);
        }
        for (key, player) in players {
            player.retire(|event| output.apply(key, event));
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
        let now = tree.motion_time();
        let reduced = tree.reduced_motion();
        let mut output = Output {
            tree,
            actions,
            privacy_generation,
            nodes: &self.nodes,
            exits: &mut self.exits,
            roots: &mut self.roots,
            released: &mut self.released,
        };
        let was_active = self.active.len();
        let exits = output.exits.len();
        self.active.retain(|key| {
            self.players
                .get_mut(key)
                .expect("active choreography")
                .advance(now, reduced, |event| output.apply(*key, event))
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
                    .flat_map(|key| self.players[key].generations()),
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
    nodes: &'a FxHashMap<Generation, NodeId>,
    exits: &'a mut FxHashMap<(Observer, Generation), NodeId>,
    roots: &'a mut FxHashMap<NodeId, usize>,
    released: &'a mut Vec<NodeId>,
}

fn default_pose(property: MotionProperty) -> Pose {
    Pose::new(property.default_sample()).expect("finite default motion sample")
}

impl Output<'_> {
    fn apply(&mut self, observer: Observer, event: Event<'_>) -> bool {
        match event {
            Event::Paint {
                generation,
                property,
                pose,
                ..
            } => {
                if let Some(&node) = self.nodes.get(&generation) {
                    self.tree
                        .set_motion_sample(node, property, Some(pose.lanes()));
                }
            }
            Event::Release {
                generation,
                property,
                phase: Phase::Enter,
                ..
            } => {
                if let Some(&node) = self.nodes.get(&generation) {
                    self.tree.set_motion_sample(node, property, None);
                }
            }
            Event::Marker {
                origin,
                target,
                event,
                ..
            } => {
                if origin.privacy_generation != self.privacy_generation {
                    return true;
                }
                let node = target
                    .and_then(|target| self.nodes.get(&target).copied())
                    .unwrap_or(origin.node);
                let marker = match event {
                    AuthoredMarkerEvent::Cue(cue) => MarkerEvent::Cue(cue.clone()),
                    AuthoredMarkerEvent::Emit(name) => MarkerEvent::Emit(self.actions.intern(name)),
                };
                return self
                    .tree
                    .emit_motion_marker(node, (origin.source, origin.seat), &marker);
            }
            Event::ReleaseExit { generation, .. } => {
                let Some(root) = self.exits.remove(&(observer, generation)) else {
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
