use std::{borrow::Cow, cmp::Reverse, iter::successors, sync::Weak, time::Duration};

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use slotmap::SparseSecondaryMap;
use smallvec::{SmallVec, smallvec};

use super::commands::InvocationArgs;
use super::{
    ActionId, ChangeSource, CommandAvailability, CommandContext, CommandRegistry, CommandRoute,
    ContextTag, HitFilter, InputPath, KeyStroke, SeatId, ShortcutPlatform,
};
use crate::{NodeId, UiTree, UiValue, tree::next_identity};

const CHORD_TIMEOUT: Duration = Duration::from_secs(1);

/// A key stroke with an optional runtime primary modifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutStroke {
    pub stroke: KeyStroke,
    pub primary: bool,
}

impl From<KeyStroke> for ShortcutStroke {
    fn from(stroke: KeyStroke) -> Self {
        Self {
            stroke,
            primary: false,
        }
    }
}

/// A nonempty sequence of shortcut strokes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Box<[ShortcutStroke]>")]
pub struct KeyChord(Box<[ShortcutStroke]>);

impl KeyChord {
    pub fn new(strokes: impl IntoIterator<Item = ShortcutStroke>) -> Option<Self> {
        Self::try_from(strokes.into_iter().collect::<Box<_>>()).ok()
    }

    pub fn single(stroke: impl Into<ShortcutStroke>) -> Self {
        Self(Box::new([stroke.into()]))
    }

    pub fn strokes(&self) -> &[ShortcutStroke] {
        &self.0
    }

    pub fn label(&self, platform: ShortcutPlatform) -> String {
        super::keys::shortcut_label(
            self.0.iter().map(|stroke| stroke.resolved(platform)),
            platform,
        )
    }
}

impl TryFrom<Box<[ShortcutStroke]>> for KeyChord {
    type Error = &'static str;

    fn try_from(strokes: Box<[ShortcutStroke]>) -> Result<Self, Self::Error> {
        (!strokes.is_empty())
            .then_some(Self(strokes))
            .ok_or("a chord requires at least one stroke")
    }
}

/// A context-sensitive shortcut with optional binding-specific arguments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyBinding {
    pub chord: KeyChord,
    pub context: Option<ContextTag>,
    pub action: ActionId,
    pub args: Option<UiValue>,
    pub layer: i32,
    pub allow_in_text_input: bool,
    pub repeat: bool,
    #[serde(default)]
    pub route: KeyRoutePolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeyRoutePolicy {
    #[default]
    Focus,
    HoverThenFocus,
}

impl KeyBinding {
    pub fn new(chord: KeyChord, action: ActionId) -> Self {
        Self {
            chord,
            action,
            context: None,
            args: None,
            layer: 0,
            allow_in_text_input: false,
            repeat: false,
            route: KeyRoutePolicy::Focus,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BindingId {
    Host(usize),
    Mount {
        root: NodeId,
        revision: u64,
        position: usize,
    },
}

impl BindingId {
    fn position(self) -> usize {
        match self {
            Self::Host(position) | Self::Mount { position, .. } => position,
        }
    }
}

#[derive(Debug)]
struct PendingChord {
    context: Box<CommandContext>,
    _timer: Option<crate::behaviors::MountTimer>,
    strokes: SmallVec<[KeyStroke; 3]>,
    fallback: Option<ShortcutMatch>,
    // Absolute with a host clock, remaining time for caller-driven animation steps.
    deadline: Duration,
    candidates: ChordCandidates,
}

type ChordCandidates = SmallVec<[BindingId; 2]>;

/// A prefix waiting for another stroke or for its shorter command to time out.
#[derive(Debug, Clone, Copy)]
pub struct PendingKeyChord<'a> {
    pub surface: NodeId,
    pub seat: SeatId,
    pub strokes: &'a [KeyStroke],
    /// The latest complete prefix, if one is waiting for its timeout.
    pub fallback_action: Option<ActionId>,
    pub remaining_seconds: f32,
}

impl PendingKeyChord<'_> {
    pub fn label(self, platform: ShortcutPlatform) -> String {
        super::keys::shortcut_label(self.strokes.iter().cloned(), platform)
    }
}

#[derive(Debug, Default)]
pub struct Keymap {
    pub(super) commands: CommandRegistry,
    mounts: FxHashMap<NodeId, InstalledKeymap>,
    contexts: SparseSecondaryMap<NodeId, KeyContext>,
    hover_mounts: usize,
    pending: Option<PendingChord>,
    host_time: Option<Duration>,
}

#[derive(Debug)]
struct InstalledKeymap {
    revision: u64,
    bindings: Vec<KeyBinding>,
    owner: Option<Weak<()>>,
    hover_first: bool,
}

impl InstalledKeymap {
    fn is_live(&self) -> bool {
        self.owner
            .as_ref()
            .is_none_or(|owner| owner.strong_count() != 0)
    }
}

#[derive(Debug)]
pub(super) struct HostBinding {
    pub(super) binding: KeyBinding,
    pub(super) registered: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct KeyContextId(NodeId, u64);

#[derive(Debug)]
struct KeyContext {
    tag: ContextTag,
    revision: u64,
    owner: Option<Weak<()>>,
}

impl KeyContext {
    fn is_live(&self) -> bool {
        self.owner
            .as_ref()
            .is_none_or(|owner| owner.strong_count() != 0)
    }
}

fn same_owner(left: Option<&Weak<()>>, right: Option<&Weak<()>>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left.ptr_eq(right),
        (None, None) => true,
        _ => false,
    }
}

impl Keymap {
    /// Adds a host binding. If the action is registered, it uses the command descriptor.
    pub fn bind(&mut self, binding: KeyBinding) {
        let registered = self.commands.get(binding.action).is_some();
        self.commands.host_bindings.push(HostBinding {
            binding,
            registered,
        });
        self.pending = None;
    }

    /// Clears host bindings. Mounts own the lifetime of their installed bindings.
    pub fn clear(&mut self) {
        self.commands.host_bindings.clear();
        self.pending = None;
    }

    fn has_hover_bindings(&self) -> bool {
        self.hover_mounts != 0
            || self
                .commands
                .host_bindings
                .iter()
                .any(|host| host.binding.route == KeyRoutePolicy::HoverThenFocus)
    }

    pub(super) fn context_is_live(&self, id: KeyContextId, tag: &ContextTag) -> bool {
        self.contexts.get(id.0).is_some_and(|context| {
            context.revision == id.1 && context.tag == *tag && context.is_live()
        })
    }

    fn live_binding(&self, id: BindingId, context: &CommandContext) -> Option<Binding<'_>> {
        // A mount revision makes an in-progress stroke refer to the installation that matched it.
        let binding = match id {
            BindingId::Host(position) => {
                let host = self.commands.host_bindings.get(position)?;
                Binding {
                    spec: &host.binding,
                    registered: host.registered,
                    owner: None,
                }
            }
            BindingId::Mount {
                root,
                revision,
                position,
            } => {
                let map = self.mounts.get(&root)?;
                if map.revision != revision || !map.is_live() {
                    return None;
                }
                Binding {
                    spec: map.bindings.get(position)?,
                    registered: true,
                    owner: map.owner.as_ref(),
                }
            }
        };
        let tag_live = binding.spec.context.as_ref().is_none_or(|tag| {
            context
                .tags
                .iter()
                .zip(&context.tag_sources)
                .any(|(matched, &source)| matched == tag && self.context_is_live(source, tag))
        });
        (tag_live && (!binding.registered || self.commands.get(binding.spec.action).is_some()))
            .then_some(binding)
    }

    fn now(&self) -> Duration {
        self.host_time.unwrap_or_default()
    }
}

struct Binding<'a> {
    spec: &'a KeyBinding,
    registered: bool,
    owner: Option<&'a Weak<()>>,
}

#[derive(Clone, Copy)]
struct Candidate<'a> {
    id: BindingId,
    binding: &'a KeyBinding,
    chord: &'a KeyChord,
    score: BindingScore,
}

type BindingScore = (i32, usize, Reverse<usize>, usize);

#[derive(Debug)]
struct ShortcutMatch {
    id: BindingId,
    availability: CommandAvailability,
    args: Option<UiValue>,
}

#[derive(Default)]
struct ShortcutProbe {
    longer: ChordCandidates,
    complete: Option<ShortcutMatch>,
    blocked_prefix: Option<CommandAvailability>,
}

impl ShortcutProbe {
    fn matched(&self) -> bool {
        !self.longer.is_empty() || self.complete.is_some() || self.blocked_prefix.is_some()
    }
}

impl UiTree {
    pub fn keymap(&self) -> &Keymap {
        &self.input.keymap
    }
    pub fn keymap_mut(&mut self) -> &mut Keymap {
        self.reset_key_chord();
        &mut self.input.keymap
    }

    /// Installs all bindings for a live mount root, replacing any previous set in one operation.
    /// They require registered commands and input routes through that mount.
    pub fn install_keymap(&mut self, mount_root: NodeId, bindings: Vec<KeyBinding>) -> bool {
        self.install_keymap_for(mount_root, bindings, None)
    }

    /// Installs bindings for a mount handle. Dropping the owner also retires its chord candidates.
    pub fn install_owned_keymap(
        &mut self,
        mount_root: NodeId,
        bindings: Vec<KeyBinding>,
        owner: Weak<()>,
    ) -> bool {
        self.install_keymap_for(mount_root, bindings, Some(owner))
    }

    fn install_keymap_for(
        &mut self,
        mount_root: NodeId,
        bindings: Vec<KeyBinding>,
        owner: Option<Weak<()>>,
    ) -> bool {
        if self.kind(mount_root).is_none()
            || owner
                .as_ref()
                .is_some_and(|owner| owner.strong_count() == 0)
        {
            return false;
        }
        if bindings.is_empty() {
            self.uninstall_keymap(mount_root);
        } else {
            if let Some(installed) = self.input.keymap.mounts.get(&mount_root)
                && installed.bindings == bindings
                && same_owner(installed.owner.as_ref(), owner.as_ref())
            {
                return true;
            }
            let hover_first = bindings
                .iter()
                .any(|binding| binding.route == KeyRoutePolicy::HoverThenFocus);
            let keymap = &mut self.input.keymap;
            let previous = keymap.mounts.insert(
                mount_root,
                InstalledKeymap {
                    revision: next_identity(),
                    bindings,
                    owner,
                    hover_first,
                },
            );
            keymap.hover_mounts += usize::from(hover_first);
            keymap.hover_mounts -=
                usize::from(previous.is_some_and(|installed| installed.hover_first));
            self.prune_key_chord();
        }
        true
    }

    pub fn uninstall_keymap(&mut self, mount_root: NodeId) -> bool {
        let keymap = &mut self.input.keymap;
        let Some(removed) = keymap.mounts.remove(&mount_root) else {
            return false;
        };
        keymap.hover_mounts -= usize::from(removed.hover_first);
        self.prune_key_chord();
        true
    }

    /// Assigns a host-managed key context tag to a retained node.
    pub fn set_key_context(&mut self, node: NodeId, tag: Option<ContextTag>) {
        self.set_key_context_for(node, tag, None);
    }

    /// Associates an authored tag with the same owner as its mount's installed bindings.
    /// Clearing an owned tag only affects the mount that supplied it.
    pub fn set_owned_key_context(
        &mut self,
        node: NodeId,
        tag: Option<ContextTag>,
        owner: Weak<()>,
    ) {
        self.set_key_context_for(node, tag, Some(owner));
    }

    fn set_key_context_for(
        &mut self,
        node: NodeId,
        tag: Option<ContextTag>,
        owner: Option<Weak<()>>,
    ) {
        let contexts = &self.input.keymap.contexts;
        match tag {
            Some(tag) => {
                if self.kind(node).is_none()
                    || owner
                        .as_ref()
                        .is_some_and(|owner| owner.strong_count() == 0)
                    || contexts.get(node).is_some_and(|current| {
                        current.tag == tag && same_owner(current.owner.as_ref(), owner.as_ref())
                    })
                {
                    return;
                }
                self.input.keymap.contexts.insert(
                    node,
                    KeyContext {
                        tag,
                        revision: next_identity(),
                        owner,
                    },
                );
            }
            None => {
                if !contexts.get(node).is_some_and(|context| {
                    owner.is_none() || same_owner(context.owner.as_ref(), owner.as_ref())
                }) {
                    return;
                }
                self.input.keymap.contexts.remove(node);
            }
        }
        self.prune_key_chord();
    }

    pub(super) fn key_context(&self, node: NodeId) -> Option<(&ContextTag, KeyContextId)> {
        let context = self
            .input
            .keymap
            .contexts
            .get(node)
            .filter(|context| context.is_live())?;
        Some((&context.tag, KeyContextId(node, context.revision)))
    }

    pub fn pending_key_chord(&self) -> Option<PendingKeyChord<'_>> {
        let keymap = &self.input.keymap;
        let pending = keymap
            .pending
            .as_ref()
            .filter(|pending| self.pending_chord_is_live(pending))?;
        Some(PendingKeyChord {
            surface: pending.context.surface,
            seat: pending.context.seat,
            strokes: &pending.strokes,
            fallback_action: pending
                .fallback
                .as_ref()
                .and_then(|matched| self.pending_binding(matched.id, pending))
                .map(|binding| binding.spec.action),
            remaining_seconds: pending.deadline.saturating_sub(keymap.now()).as_secs_f32(),
        })
    }

    pub(crate) fn reset_key_chord(&mut self) {
        if let Some(pending) = self.input.keymap.pending.take() {
            self.request_anim_frame(pending.context.surface);
        }
    }

    /// Cancels a pending key prefix on this surface after the host consumes input.
    pub fn cancel_key_chord(&mut self, surface: NodeId) -> bool {
        if self
            .input
            .keymap
            .pending
            .as_ref()
            .is_some_and(|pending| pending.context.surface == surface)
        {
            let live = self.pending_key_chord().is_some();
            self.reset_key_chord();
            live
        } else {
            false
        }
    }

    pub(super) fn cancel_key_chord_for_mount(
        &mut self,
        surface: NodeId,
        mount: Option<NodeId>,
    ) -> bool {
        if mount.is_none_or(|mount| {
            self.input
                .keymap
                .pending
                .as_ref()
                .is_some_and(|pending| self.mount_scope(pending.context.target) == Some(mount))
        }) {
            self.cancel_key_chord(surface)
        } else {
            false
        }
    }

    pub(super) fn prune_key_chord(&mut self) -> bool {
        if self.input.keymap.pending.is_some() && self.pending_key_chord().is_none() {
            self.reset_key_chord();
            true
        } else {
            false
        }
    }

    pub(crate) fn cancel_key_chord_in_route(&mut self, node: NodeId) {
        if self.input.keymap.pending.as_ref().is_some_and(|pending| {
            self.keymap_route(&pending.context)
                .any(|routed| node == routed)
        }) {
            self.reset_key_chord();
        }
    }

    pub(super) fn retire_keymap_node(&mut self, node: NodeId) {
        self.input.keymap.contexts.remove(node);
        self.uninstall_keymap(node);
        self.prune_key_chord();
        if self.input.keymap.pending.as_ref().is_some_and(|pending| {
            pending.context.target == node || pending.context.surface == node
        }) {
            self.reset_key_chord();
        }
        self.input.keymap.commands.retire_context_node(node);
    }

    fn keymap_route(&self, context: &CommandContext) -> impl Iterator<Item = NodeId> {
        let surface = context.surface;
        let mut visited = InputPath::new();
        successors(Some(context), |context| context.opener())
            .flat_map(move |context| {
                self.routed_ancestors(surface, context.target)
                    .take_while(move |&node| node != surface)
            })
            .filter(move |&node| {
                if visited.contains(&node) {
                    return false;
                }
                visited.push(node);
                true
            })
            .chain(std::iter::once(surface))
    }

    fn key_candidates<'tree, 'context>(
        &'tree self,
        context: &'context CommandContext,
    ) -> impl Iterator<Item = Candidate<'tree>> + use<'tree, 'context> {
        let map = &self.input.keymap;
        let build =
            move |binding: &'tree KeyBinding, id: BindingId, mount_depth, unscoped, registered| {
                if context.route() == CommandRoute::Hover
                    && binding.route != KeyRoutePolicy::HoverThenFocus
                {
                    return None;
                }
                let depth = match &binding.context {
                    Some(tag) => context
                        .tags
                        .iter()
                        .zip(&context.tag_sources)
                        .position(|(candidate, source)| {
                            candidate == tag
                                && (context.global_shortcuts
                                    || context
                                        .layer
                                        .is_some_and(|layer| self.is_within(source.0, layer)))
                        })
                        .map(|index| context.tags.len() - index)?,
                    None if unscoped => 0,
                    None => return None,
                };
                if registered && self.commands().get(binding.action).is_none() {
                    return None;
                }
                Some(Candidate {
                    id,
                    binding,
                    chord: self
                        .commands()
                        .shortcut(binding.action)
                        .unwrap_or(&binding.chord),
                    score: (binding.layer, depth, Reverse(mount_depth), id.position()),
                })
            };
        let host =
            map.commands
                .host_bindings
                .iter()
                .enumerate()
                .filter_map(move |(position, host)| {
                    build(
                        &host.binding,
                        BindingId::Host(position),
                        usize::MAX,
                        context.global_shortcuts,
                        host.registered,
                    )
                });
        let mounted = self
            .keymap_route(context)
            .enumerate()
            .filter_map(move |(depth, node)| {
                let installed = map
                    .mounts
                    .get(&node)
                    .filter(|installed| installed.is_live())?;
                let unscoped = context.global_shortcuts
                    || context
                        .layer
                        .is_some_and(|layer| self.is_within(node, layer));
                Some((depth, node, installed, unscoped))
            })
            .flat_map(move |(depth, node, installed, unscoped)| {
                installed
                    .bindings
                    .iter()
                    .enumerate()
                    .filter_map(move |(position, binding)| {
                        build(
                            binding,
                            BindingId::Mount {
                                root: node,
                                revision: installed.revision,
                                position,
                            },
                            depth,
                            unscoped,
                            true,
                        )
                    })
            });
        host.chain(mounted)
    }

    fn key_candidate_availability(
        &self,
        candidate: Candidate<'_>,
        context: &CommandContext,
    ) -> CommandAvailability {
        let binding = candidate.binding;
        if self.commands().get(binding.action).is_none() {
            CommandAvailability::Enabled
        } else {
            self.evaluate_invocation(
                binding.action,
                context,
                InvocationArgs::Explicit(binding.args.as_ref()),
            )
            .0
        }
    }

    /// Returns the highest-priority usable shortcut for this command in the captured route.
    pub fn effective_command_shortcut<'a>(
        &'a self,
        action: ActionId,
        context: &CommandContext,
    ) -> Option<&'a KeyChord> {
        if self.commands().get(action).is_none() || !context.is_valid_in(self) {
            return None;
        }
        let platform = self.shortcut_platform();
        self.key_candidates(context)
            .filter(|candidate| {
                candidate.binding.action == action
                    && self.key_candidate_availability(*candidate, context)
                        == CommandAvailability::Enabled
            })
            .filter(|candidate| {
                !self.key_candidates(context).any(|other| {
                    other.binding.action != action
                        && other.score > candidate.score
                        && other.chord.0.len() == candidate.chord.0.len()
                        && other
                            .chord
                            .0
                            .iter()
                            .zip(&candidate.chord.0)
                            .all(|(other, current)| {
                                other.matches(platform, &current.resolved(platform))
                            })
                        && self.key_candidate_availability(other, context)
                            != CommandAvailability::Hidden
                })
            })
            .max_by_key(|candidate| candidate.score)
            .map(|candidate| candidate.chord)
    }

    fn probe_keymap(
        &self,
        context: &CommandContext,
        previous: Option<&PendingChord>,
        stroke: &KeyStroke,
        repeat: bool,
        editing: bool,
    ) -> ShortcutProbe {
        let platform = self.shortcut_platform();
        let prefix_len = previous.map_or(0, |pending| pending.strokes.len());
        let mut probe = ShortcutProbe::default();
        let mut complete_score = None;
        let mut blocked_score = None;
        for candidate in self.key_candidates(context) {
            let len = candidate.chord.0.len();
            if repeat && (len != 1 || !candidate.binding.repeat)
                || editing && !candidate.binding.allow_in_text_input
                || len <= prefix_len
                || !candidate.chord.0[prefix_len].matches(platform, stroke)
                || previous.is_some_and(|pending| !pending.candidates.contains(&candidate.id))
            {
                continue;
            }
            let action = candidate.binding.action;
            let explicit_args = candidate.binding.args.as_ref();
            let (availability, args) = if self.commands().get(action).is_some() {
                self.evaluate_shortcut_command(action, context, explicit_args)
            } else {
                let availability = if context.is_valid_in(self)
                    && self.accepts_trigger_payload(context.target, explicit_args)
                {
                    CommandAvailability::Enabled
                } else {
                    CommandAvailability::Disabled { reason: None }
                };
                (availability, explicit_args.map(Cow::Borrowed))
            };
            if previous.is_none() && availability == CommandAvailability::Hidden {
                continue;
            }
            if len > prefix_len + 1 {
                if availability == CommandAvailability::Enabled {
                    probe.longer.push(candidate.id);
                } else if blocked_score.is_none_or(|score| score <= candidate.score) {
                    blocked_score = Some(candidate.score);
                    probe.blocked_prefix = Some(availability);
                }
            } else if complete_score.is_none_or(|score| score <= candidate.score) {
                complete_score = Some(candidate.score);
                probe.complete = Some(ShortcutMatch {
                    id: candidate.id,
                    availability,
                    args: args
                        .or(explicit_args.map(Cow::Borrowed))
                        .map(Cow::into_owned),
                });
            }
        }
        probe
    }

    pub(super) fn dispatch_keymap(
        &mut self,
        surface: NodeId,
        focus: Option<NodeId>,
        target: NodeId,
        stroke: &KeyStroke,
        repeat: bool,
        hit_filter: Option<&HitFilter<'_>>,
    ) -> bool {
        let seat = self.event_seat();
        if !self.shortcuts_accept_input(surface, seat) {
            self.cancel_key_chord(surface);
            return false;
        }
        let hover_compatible =
            !stroke.key.is_gamepad() && self.command_pointer_position(surface, seat).is_some();
        if !hover_compatible
            && self.input.keymap.pending.as_ref().is_some_and(|pending| {
                pending.context.surface == surface
                    && pending.context.seat == seat
                    && pending.context.route() == CommandRoute::Hover
            })
        {
            self.reset_key_chord();
        }
        let map = &self.input.keymap;
        if map.commands.host_bindings.is_empty() && map.mounts.is_empty() {
            return false;
        }
        let editing = self.shortcut_is_editing(surface, seat);
        if let Some(pending) = map.pending.as_ref()
            && pending.context.surface == surface
            && pending.context.seat == seat
        {
            if !self.pending_chord_is_live(pending) {
                self.reset_key_chord();
                return true;
            }
            if repeat {
                return pending
                    .strokes
                    .last()
                    .is_some_and(|last| last.matches(stroke));
            }
            let mut pending = self.input.keymap.pending.take().expect("pending chord");
            self.request_anim_frame(surface);
            let probe = self.probe_keymap(&pending.context, Some(&pending), stroke, false, editing);
            if !probe.longer.is_empty() {
                pending.strokes.push(stroke.clone());
                pending.fallback = probe.complete.or(pending.fallback);
                pending.candidates = probe.longer;
                pending.deadline = self.input.keymap.now().saturating_add(CHORD_TIMEOUT);
                self.input.keymap.pending = Some(pending);
                return true;
            }
            if probe.matched() {
                return self.finish_shortcut(probe, &pending.context, stroke);
            }
        }
        if self.input.keymap.has_hover_bindings()
            && hover_compatible
            && self.global_shortcuts_allowed(surface, focus)
            && let Some(hover) = self.command_pointer_target(surface, seat, hit_filter)
        {
            let context =
                self.command_context_for_route(surface, seat, focus, hover, CommandRoute::Hover);
            let probe = self.probe_keymap(&context, None, stroke, repeat, editing);
            if probe.matched() {
                return self.claim_shortcut(probe, context, stroke);
            }
        }
        let context =
            self.command_context_for_route(surface, seat, focus, target, CommandRoute::Focus);
        let probe = self.probe_keymap(&context, None, stroke, repeat, editing);
        self.claim_shortcut(probe, context, stroke)
    }

    fn claim_shortcut(
        &mut self,
        probe: ShortcutProbe,
        context: CommandContext,
        stroke: &KeyStroke,
    ) -> bool {
        if probe.longer.is_empty() {
            return self.finish_shortcut(probe, &context, stroke);
        }
        let Ok(timer) = self.reserve_mount_timer(context.target) else {
            return self.finish_shortcut(probe, &context, stroke);
        };
        self.request_anim_frame(context.surface);
        self.input.keymap.pending = Some(PendingChord {
            context: Box::new(context),
            _timer: timer,
            strokes: smallvec![stroke.clone()],
            fallback: probe.complete,
            deadline: self.input.keymap.now().saturating_add(CHORD_TIMEOUT),
            candidates: probe.longer,
        });
        true
    }

    fn finish_shortcut(
        &mut self,
        probe: ShortcutProbe,
        context: &CommandContext,
        stroke: &KeyStroke,
    ) -> bool {
        let Some(matched) = probe.complete else {
            self.input.shortcut_availability = probe.blocked_prefix;
            return self.input.shortcut_availability.is_some();
        };
        self.input.shortcut_availability = Some(self.fire_shortcut(&matched, context, stroke));
        true
    }

    fn pending_binding<'tree>(
        &'tree self,
        id: BindingId,
        pending: &PendingChord,
    ) -> Option<Binding<'tree>> {
        let binding = self.input.keymap.live_binding(id, &pending.context)?;
        (binding.spec.allow_in_text_input
            || !self.shortcut_is_editing(pending.context.surface, pending.context.seat))
        .then_some(binding)
    }

    fn pending_chord_is_live(&self, pending: &PendingChord) -> bool {
        let context = &pending.context;
        self.shortcuts_accept_input(context.surface, context.seat)
            && self.can_restore_command_target(context.surface, context.target, &[])
            && context.is_valid_in(self)
            && pending
                .candidates
                .iter()
                .copied()
                .chain(pending.fallback.as_ref().map(|matched| matched.id))
                .any(|id| self.pending_binding(id, pending).is_some())
    }

    fn fire_shortcut(
        &mut self,
        matched: &ShortcutMatch,
        context: &CommandContext,
        stroke: &KeyStroke,
    ) -> CommandAvailability {
        if matched.availability != CommandAvailability::Enabled {
            return matched.availability.clone();
        }
        let Some(binding) = self.input.keymap.live_binding(matched.id, context) else {
            return CommandAvailability::Disabled { reason: None };
        };
        let _owner = match binding.owner {
            Some(owner) => {
                let Some(owner) = owner.upgrade() else {
                    return CommandAvailability::Disabled { reason: None };
                };
                Some(owner)
            }
            None => None,
        };
        let action = binding.spec.action;
        let args = matched.args.as_ref();
        let source = if stroke.key.is_gamepad() {
            ChangeSource::Gamepad
        } else {
            ChangeSource::Keyboard
        };
        if binding.registered {
            return self.execute_shortcut_command(
                action,
                context,
                InvocationArgs::Resolved(args),
                source,
            );
        }
        if !context.is_valid_in(self)
            || !self.can_restore_command_target(context.surface, context.target, &[])
            || !self.accepts_trigger_payload(context.target, args)
        {
            return CommandAvailability::Disabled { reason: None };
        }
        self.with_input_origin(context.surface, context.seat, |tree| {
            tree.emit_trigger(context.target, action, args.cloned(), source, context.seat);
        });
        CommandAvailability::Enabled
    }

    /// Supplies monotonic time since a fixed host epoch and resolves expired prefixes.
    /// Once the host supplies this clock, animation steps no longer advance shortcut time.
    #[must_use]
    pub fn advance_keymap_clock(&mut self, elapsed: Duration) -> bool {
        let map = &mut self.input.keymap;
        if map.host_time.is_none()
            && let Some(pending) = &mut map.pending
        {
            pending.deadline = elapsed.saturating_add(pending.deadline);
        }
        map.host_time = Some(map.now().max(elapsed));
        self.prune_key_chord() || self.expire_key_chord()
    }

    /// The next timeout in units of the host clock supplied to `advance_keymap_clock`.
    pub fn key_chord_deadline(&self) -> Option<Duration> {
        let map = &self.input.keymap;
        let pending = map.pending.as_ref()?;
        (map.host_time.is_some() && self.pending_chord_is_live(pending)).then_some(pending.deadline)
    }

    pub(crate) fn keymap_needs_frame(&self) -> bool {
        self.input.keymap.host_time.is_none() && self.pending_key_chord().is_some()
    }

    pub(crate) fn tick_keymap(&mut self, dt: f32) -> bool {
        let map = &mut self.input.keymap;
        if map.host_time.is_some() {
            return false;
        }
        if let Some(pending) = &mut map.pending {
            let dt = Duration::try_from_secs_f32(dt).unwrap_or(Duration::MAX);
            pending.deadline = pending.deadline.saturating_sub(dt);
        }
        self.prune_key_chord();
        self.expire_key_chord() || self.keymap_needs_frame()
    }

    fn expire_key_chord(&mut self) -> bool {
        let map = &mut self.input.keymap;
        if map
            .pending
            .as_ref()
            .is_none_or(|pending| pending.deadline > map.now())
        {
            return false;
        }
        let Some(pending) = map.pending.take() else {
            return false;
        };
        if self.pending_chord_is_live(&pending)
            && let Some(matched) = pending
                .fallback
                .as_ref()
                .filter(|matched| self.pending_binding(matched.id, &pending).is_some())
            && let Some(stroke) = pending.strokes.last()
        {
            self.input.shortcut_availability =
                Some(self.fire_shortcut(matched, &pending.context, stroke));
        }
        self.request_anim_frame(pending.context.surface);
        true
    }
}
