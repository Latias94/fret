use std::{cmp::Reverse, iter::successors, sync::Weak, time::Duration};

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use slotmap::SparseSecondaryMap;
use smallvec::{SmallVec, smallvec};

use super::{
    ActionId, ChangeSource, CommandContext, CommandRegistry, ContextTag, KeyStroke, SeatId,
    ShortcutPlatform,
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
    context: CommandContext,
    strokes: SmallVec<[KeyStroke; 3]>,
    fallback: Option<BindingId>,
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
    pending: Option<PendingChord>,
    host_time: Option<Duration>,
}

#[derive(Debug)]
struct InstalledKeymap {
    revision: u64,
    bindings: Vec<KeyBinding>,
    owner: Option<Weak<()>>,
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
        tag_live.then_some(binding)
    }

    fn chord_is_live(&self, pending: &PendingChord) -> bool {
        pending
            .candidates
            .iter()
            .copied()
            .chain(pending.fallback)
            .any(|id| self.live_binding(id, &pending.context).is_some())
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
    score: (i32, usize, Reverse<usize>, usize),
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
            self.input.keymap.mounts.insert(
                mount_root,
                InstalledKeymap {
                    revision: next_identity(),
                    bindings,
                    owner,
                },
            );
            self.prune_key_chord();
        }
        true
    }

    pub fn uninstall_keymap(&mut self, mount_root: NodeId) -> bool {
        let removed = self.input.keymap.mounts.remove(&mount_root).is_some();
        if removed {
            self.prune_key_chord();
        }
        removed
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
            .filter(|pending| keymap.chord_is_live(pending))?;
        Some(PendingKeyChord {
            surface: pending.context.surface,
            seat: pending.context.seat,
            strokes: &pending.strokes,
            fallback_action: pending
                .fallback
                .and_then(|id| keymap.live_binding(id, &pending.context))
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

    fn prune_key_chord(&mut self) -> bool {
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
        self.input.keymap.commands.entities.remove(node);
    }

    fn keymap_route(&self, context: &CommandContext) -> impl Iterator<Item = NodeId> {
        let surface = context.surface;
        // Authored parents retain mount ownership even when layer routing stops at a popup.
        successors(Some(context.target), |&node| self.parent(node))
            .take_while(move |&node| node != surface)
            .chain(std::iter::once(surface))
    }

    fn key_candidates<'tree, 'context>(
        &'tree self,
        context: &'context CommandContext,
    ) -> impl Iterator<Item = Candidate<'tree>> + use<'tree, 'context> {
        let map = &self.input.keymap;
        let build =
            move |binding: &'tree KeyBinding, id: BindingId, mount_depth, unscoped, registered| {
                let depth = match &binding.context {
                    Some(tag) => context
                        .tags
                        .iter()
                        .position(|candidate| candidate == tag)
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

    fn key_candidate_enabled(&self, candidate: Candidate<'_>, context: &CommandContext) -> bool {
        self.commands()
            .get(candidate.binding.action)
            .is_none_or(|command| command.enabled(self, context, candidate.binding.args.as_ref()))
    }

    /// Returns the highest-priority usable shortcut for this command in the captured route.
    pub fn effective_command_shortcut<'a>(
        &'a self,
        action: ActionId,
        context: &CommandContext,
    ) -> Option<&'a KeyChord> {
        if self.commands().get(action).is_none() || !self.command_context_is_live(context) {
            return None;
        }
        let platform = self.shortcut_platform();
        let context = self.live_command_context(context);
        let context = context.as_ref();
        self.key_candidates(context)
            .filter(|candidate| {
                candidate.binding.action == action
                    && self.key_candidate_enabled(*candidate, context)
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
                        && self.key_candidate_enabled(other, context)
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
    ) -> (ChordCandidates, Option<BindingId>) {
        let platform = self.shortcut_platform();
        let typing = editing && !stroke.modifiers.shortcut();
        let prefix_len = previous.map_or(0, |pending| pending.strokes.len());
        let mut longer = ChordCandidates::new();
        let mut complete: Option<Candidate<'_>> = None;
        for candidate in self.key_candidates(context) {
            let len = candidate.chord.0.len();
            if repeat && (len != 1 || !candidate.binding.repeat)
                || typing && !candidate.binding.allow_in_text_input
                || len <= prefix_len
                || !candidate.chord.0[prefix_len].matches(platform, stroke)
                || previous.is_some_and(|pending| !pending.candidates.contains(&candidate.id))
                || !self.key_candidate_enabled(candidate, context)
            {
                continue;
            }
            if len > prefix_len + 1 {
                longer.push(candidate.id);
            } else if complete.is_none_or(|previous| previous.score <= candidate.score) {
                complete = Some(candidate);
            }
        }
        (longer, complete.map(|candidate| candidate.id))
    }

    pub(super) fn dispatch_keymap(
        &mut self,
        surface: NodeId,
        focus: Option<NodeId>,
        target: NodeId,
        stroke: &KeyStroke,
        repeat: bool,
        editing: bool,
    ) -> bool {
        let map = &self.input.keymap;
        if map.commands.host_bindings.is_empty() && map.mounts.is_empty() {
            return false;
        }
        let follows = |pending: &PendingChord| {
            map.chord_is_live(pending)
                && pending.context.surface == surface
                && pending.context.target == target
                && self.semantics_id(target) == pending.context.target_identity
        };
        if repeat
            && map.pending.as_ref().is_some_and(|pending| {
                follows(pending)
                    && matches!(pending.strokes.last(), Some(last) if last.matches(stroke))
            })
        {
            return true;
        }
        let follows = !repeat && map.pending.as_ref().is_some_and(follows);
        if !repeat {
            let pending = self.input.keymap.pending.take();
            if let Some(pending) = &pending {
                self.request_anim_frame(pending.context.surface);
            }
            if let Some(mut pending) = pending.filter(|_| follows) {
                let context = self.live_command_context(&pending.context);
                let (longer, complete) =
                    self.probe_keymap(&context, Some(&pending), stroke, false, editing);
                if !longer.is_empty() {
                    pending.strokes.push(stroke.clone());
                    pending.fallback = complete.or(pending.fallback);
                    pending.candidates = longer;
                    pending.deadline = self.input.keymap.now().saturating_add(CHORD_TIMEOUT);
                    self.input.keymap.pending = Some(pending);
                    return true;
                }
                if let Some(binding) = complete {
                    return self.fire_shortcut(binding, &pending.context);
                }
            }
        }
        let context = self.command_context_for_route(surface, self.event_seat(), focus, target);
        let (longer, complete) = self.probe_keymap(&context, None, stroke, repeat, editing);
        if !longer.is_empty() {
            self.input.keymap.pending = Some(PendingChord {
                context,
                strokes: smallvec![stroke.clone()],
                fallback: complete,
                deadline: self.input.keymap.now().saturating_add(CHORD_TIMEOUT),
                candidates: longer,
            });
            self.request_anim_frame(surface);
            true
        } else {
            complete.is_some_and(|binding| self.fire_shortcut(binding, &context))
        }
    }

    fn fire_shortcut(&mut self, id: BindingId, context: &CommandContext) -> bool {
        let Some(binding) = self.input.keymap.live_binding(id, context) else {
            return false;
        };
        let _owner = match binding.owner {
            Some(owner) => {
                let Some(owner) = owner.upgrade() else {
                    return false;
                };
                Some(owner)
            }
            None => None,
        };
        let action = binding.spec.action;
        let args = binding.spec.args.clone();
        if binding.registered {
            return self.execute_command(action, context, args, ChangeSource::Keyboard);
        }
        self.with_input_origin(context.surface, context.seat, |tree| {
            tree.emit_trigger(
                context.target,
                action,
                args,
                ChangeSource::Keyboard,
                context.seat,
            );
        });
        true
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
        (map.host_time.is_some() && map.chord_is_live(pending)).then_some(pending.deadline)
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
        if self.window_has_focus(pending.context.surface)
            && self.command_context_is_live(&pending.context)
            && let Some(binding) = pending.fallback
        {
            self.fire_shortcut(binding, &pending.context);
        }
        self.request_anim_frame(pending.context.surface);
        true
    }
}
