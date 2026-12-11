use std::{borrow::Cow, cmp::Reverse, iter::successors, sync::Weak, time::Duration};

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use slotmap::SparseSecondaryMap;
use smallvec::{SmallVec, smallvec};

use super::commands::InvocationArgs;
use super::{
    ActionId, ChangeSource, CommandAvailability, CommandContext, CommandRegistry, CommandRoute,
    ContextDomain, ContextTag, HitFilter, InputPath, KeyStroke, RoutingReason, SeatId,
    ShortcutPlatform,
};
use crate::{
    NodeId, RoutingVerdict, UiTree, UiValue, behaviors::scope::ScopeKind, tree::next_identity,
};

mod when;
use when::CompiledWhen;
pub use when::{WhenCompileError, WhenExpr, WhenExprId, WhenOperand};

const CHORD_TIMEOUT: Duration = Duration::from_secs(1);

/// A key stroke with an optional runtime primary modifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutStroke {
    /// Stroke and explicit modifiers before applying the platform's primary modifier.
    pub stroke: KeyStroke,
    /// Adds Command on macOS or Control on other platforms when resolving the stroke.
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
    /// Collects ordered strokes, returning `None` for an empty sequence.
    pub fn new(strokes: impl IntoIterator<Item = ShortcutStroke>) -> Option<Self> {
        Self::try_from(strokes.into_iter().collect::<Box<_>>()).ok()
    }

    /// Creates a shortcut that is complete after one stroke.
    pub fn single(stroke: impl Into<ShortcutStroke>) -> Self {
        Self(Box::new([stroke.into()]))
    }

    /// Borrows strokes in the order they must be entered.
    pub fn strokes(&self) -> &[ShortcutStroke] {
        &self.0
    }

    /// Resolves platform modifiers and formats the sequence for display.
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
    /// Ordered input sequence required by this binding.
    pub chord: KeyChord,
    /// Required context tag on the resolved route, or `None` for an unrestricted tag.
    pub context: Option<ContextTag>,
    /// Optional predicate compiled in the owning [`Keymap`].
    #[serde(default)]
    pub when: Option<WhenExprId>,
    /// Action to invoke once the binding matches.
    pub action: ActionId,
    /// Binding-specific arguments that take precedence over command defaults and resolution.
    pub args: Option<UiValue>,
    /// Match priority, with higher layers taking precedence over lower layers.
    pub layer: i32,
    /// Permits this binding while the current target is editing text.
    pub allow_in_text_input: bool,
    /// Accepts repeated key-down events for this single-stroke binding.
    pub repeat: bool,
    /// Determines which input route supplies command context.
    #[serde(default)]
    pub route: KeyRoutePolicy,
}

/// Route lookup policy for a shortcut binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeyRoutePolicy {
    /// Resolves the shortcut against the seat's focus route.
    #[default]
    Focus,
    /// Gives the current hover route the first opportunity to match before focus lookup.
    HoverThenFocus,
}

impl KeyBinding {
    /// Creates a focus-route binding with default priority and no context restrictions.
    pub fn new(chord: KeyChord, action: ActionId) -> Self {
        Self {
            chord,
            action,
            context: None,
            when: None,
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
    /// Surface on which the prefix was captured.
    pub surface: NodeId,
    /// Seat that entered the prefix.
    pub seat: SeatId,
    /// Domain resolved from the prefix's captured command context.
    pub domain: Option<&'a ContextDomain>,
    /// Strokes already entered, with modifiers resolved.
    pub strokes: &'a [KeyStroke],
    /// The latest complete prefix, if one is waiting for its timeout.
    pub fallback_action: Option<ActionId>,
    /// Remaining time before the prefix expires or its shorter command runs.
    pub remaining_seconds: f32,
}

impl PendingKeyChord<'_> {
    /// Formats the entered strokes for platform-specific shortcut prompts.
    pub fn label(self, platform: ShortcutPlatform) -> String {
        super::keys::shortcut_label(self.strokes.iter().cloned(), platform)
    }
}

/// Retained host and mount shortcuts, compiled conditions, and pending chord state.
#[derive(Debug, Default)]
pub struct Keymap {
    pub(super) commands: CommandRegistry,
    mounts: FxHashMap<NodeId, InstalledKeymap>,
    when_exprs: FxHashMap<WhenExprId, CompiledWhen>,
    contexts: SparseSecondaryMap<NodeId, KeyContext>,
    hover_mounts: usize,
    pending: Vec<PendingChord>,
    pub(super) last_routing_verdict: Option<(NodeId, SeatId, RoutingVerdict)>,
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
    /// Compiles a bounded predicate owned by this keymap. IDs from other keymaps fail closed.
    pub fn compile_when(&mut self, expr: &WhenExpr) -> Result<WhenExprId, WhenCompileError> {
        let compiled = CompiledWhen::compile(expr)?;
        let id = WhenExprId::new();
        self.when_exprs.insert(id, compiled);
        Ok(id)
    }

    /// Removes a compiled predicate. Bindings that still reference it cannot match.
    pub fn remove_when(&mut self, id: WhenExprId) -> bool {
        self.when_exprs.remove(&id).is_some()
    }

    fn when_matches(&self, binding: &KeyBinding, context: &CommandContext) -> bool {
        binding.when.is_none_or(|id| {
            self.when_exprs
                .get(&id)
                .is_some_and(|expr| expr.matches(context))
        })
    }

    /// Adds a host binding. If the action is registered, it uses the command descriptor.
    pub fn bind(&mut self, binding: KeyBinding) {
        let registered = self.commands.get(binding.action).is_some();
        self.commands.host_bindings.push(HostBinding {
            binding,
            registered,
        });
        self.pending.clear();
    }

    /// Clears host bindings. Mounts own the lifetime of their installed bindings.
    pub fn clear(&mut self) {
        self.commands.host_bindings.clear();
        self.pending.clear();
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
        (tag_live
            && self.when_matches(binding.spec, context)
            && (!binding.registered || self.commands.get(binding.spec.action).is_some()))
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
    /// Borrows the tree's shortcut map.
    pub fn keymap(&self) -> &Keymap {
        &self.input.keymap
    }
    /// Cancels pending chords before granting mutable access to the shortcut map.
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

    /// Removes a mount's shortcut bindings and prunes their pending chord candidates.
    /// Returns whether the mount had an installed map.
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
        self.sync_key_context_scope(node);
        self.prune_key_chord();
    }

    pub(in crate::input) fn sync_key_context_scope(&mut self, node: NodeId) {
        if self.key_context(node).is_some() || self.command_context_has_domain(node) {
            self.register_retained_scope(
                node,
                ScopeKind::KeyContext,
                Some(self.interaction_root(node)),
                Default::default(),
            );
        } else {
            self.scope_tree.unregister(node, ScopeKind::KeyContext);
        }
    }

    pub(crate) fn key_context_scope_live(&self, node: NodeId) -> bool {
        self.key_context(node).is_some() || self.command_context_has_domain(node)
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

    /// The earliest live prefix in input order.
    pub fn pending_key_chord(&self) -> Option<PendingKeyChord<'_>> {
        self.pending_key_chords().next()
    }

    /// Live prefixes, with at most one per seat and context domain.
    pub fn pending_key_chords(&self) -> impl Iterator<Item = PendingKeyChord<'_>> {
        let keymap = &self.input.keymap;
        keymap
            .pending
            .iter()
            .filter(|pending| self.pending_chord_is_live(pending))
            .map(|pending| PendingKeyChord {
                surface: pending.context.surface,
                seat: pending.context.seat,
                domain: pending.context.domain(),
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
        self.discard_key_chords(|_, _| true);
    }

    /// Cancels pending key prefixes on this surface after the host consumes input.
    pub fn cancel_key_chord(&mut self, surface: NodeId) -> bool {
        self.cancel_key_chords_matching(|_, context| context.surface == surface)
    }

    pub(crate) fn cancel_key_chords_on_seat(&mut self, root: NodeId, seat: SeatId) {
        self.discard_key_chords(|_, pending| {
            (pending.context.surface, pending.context.seat) == (root, seat)
        });
    }

    pub(crate) fn cancel_key_chords_for_seat(&mut self, seat: SeatId) {
        self.discard_key_chords(|_, pending| pending.context.seat == seat);
    }

    pub(super) fn cancel_key_chord_for_mount(
        &mut self,
        surface: NodeId,
        seat: SeatId,
        mount: Option<NodeId>,
    ) -> bool {
        self.cancel_key_chords_matching(|tree, context| {
            context.surface == surface
                && context.seat == seat
                && mount.is_none_or(|mount| tree.mount_scope(context.target) == Some(mount))
        })
    }

    fn cancel_key_chords_matching(
        &mut self,
        matches: impl Fn(&Self, &CommandContext) -> bool,
    ) -> bool {
        let mut live = false;
        self.retain_key_chords(|tree, pending| {
            let remove = matches(tree, &pending.context);
            live |= remove && tree.pending_chord_is_live(pending);
            !remove
        });
        live
    }

    pub(super) fn prune_key_chord(&mut self) -> bool {
        self.retain_key_chords(Self::pending_chord_is_live)
    }

    pub(crate) fn cancel_key_chord_in_route(&mut self, node: NodeId) {
        self.discard_key_chords(|tree, pending| {
            let context = &pending.context;
            context.focus() == Some(node) || tree.keymap_route(context).any(|routed| node == routed)
        });
    }

    fn discard_key_chords(&mut self, remove: impl Fn(&Self, &PendingChord) -> bool) {
        self.retain_key_chords(|tree, pending| !remove(tree, pending));
    }

    fn retain_key_chords(&mut self, mut retain: impl FnMut(&Self, &PendingChord) -> bool) -> bool {
        let mut changed = false;
        for index in (0..self.input.keymap.pending.len()).rev() {
            if !retain(self, &self.input.keymap.pending[index]) {
                let removed = self.input.keymap.pending.remove(index);
                self.request_anim_frame(removed.context.surface);
                changed = true;
            }
        }
        changed
    }

    pub(super) fn retire_keymap_node(&mut self, node: NodeId) {
        self.input.keymap.contexts.remove(node);
        self.uninstall_keymap(node);
        self.input.keymap.commands.retire_context_node(node);
        self.scope_tree.unregister(node, ScopeKind::KeyContext);
        self.cancel_key_chord_in_route(node);
        self.prune_key_chord();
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
                if !map.when_matches(binding, context)
                    || binding.when.is_some() && !context.is_valid_in(self)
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
                                        .is_some_and(|layer| self.scope_contains(layer, source.0)))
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
                        .is_some_and(|layer| self.scope_contains(layer, node));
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
                let availability = match self.validate_command_context(context) {
                    Err(reason) => CommandAvailability::Disabled { reason },
                    Ok(()) if self.accepts_trigger_payload(context.target, explicit_args) => {
                        CommandAvailability::Enabled
                    }
                    Ok(()) => CommandAvailability::Disabled { reason: None },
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

    pub(super) fn dispatch_keymap<const TRACE: bool>(
        &mut self,
        surface: NodeId,
        focus: Option<NodeId>,
        target: NodeId,
        stroke: &KeyStroke,
        repeat: bool,
        hit_filter: Option<&HitFilter<'_>>,
    ) -> Option<RoutingVerdict> {
        let seat = self.event_seat();
        if !self.shortcuts_accept_input(surface, seat) {
            self.cancel_key_chord_for_mount(surface, seat, None);
            return None;
        }
        let hover_compatible =
            !stroke.key.is_gamepad() && self.command_pointer_position(surface, seat).is_some();
        if !hover_compatible {
            self.discard_key_chords(|_, pending| {
                pending.context.surface == surface
                    && pending.context.seat == seat
                    && pending.context.route() == CommandRoute::Hover
            });
        }
        let map = &self.input.keymap;
        if map.commands.host_bindings.is_empty() && map.mounts.is_empty() {
            return None;
        }
        let editing = self.shortcut_is_editing(surface, seat);
        let hover = (map.has_hover_bindings()
            && hover_compatible
            && self.global_shortcuts_allowed(surface, focus))
        .then(|| self.command_pointer_target(surface, seat, hit_filter))
        .flatten()
        .map(|hover| {
            self.command_context_for_route(surface, seat, focus, hover, CommandRoute::Hover)
        });
        // Resolve the current domain before selecting a prefix, then continue that prefix
        // against its first-stroke snapshot even if the focus or pointer moved within the domain.
        let mut focus_context = None;
        if !map.pending.is_empty() {
            let index_for = |context: &CommandContext, hover_only: bool| {
                self.input.keymap.pending.iter().position(|pending| {
                    pending.context.surface == surface
                        && pending.context.seat == seat
                        && pending.context.domain() == context.domain()
                        && (!hover_only || pending.context.route() == CommandRoute::Hover)
                })
            };
            let index = hover
                .as_ref()
                .and_then(|context| index_for(context, true))
                .or_else(|| {
                    let context = focus_context.insert(self.command_context_for_route(
                        surface,
                        seat,
                        focus,
                        target,
                        CommandRoute::Focus,
                    ));
                    index_for(context, false)
                });
            if let Some(index) = index {
                let pending = &self.input.keymap.pending[index];
                let target = (pending.context.target(), pending.context.route());
                if !self.pending_chord_is_live(pending) {
                    self.input.keymap.pending.remove(index);
                    self.request_anim_frame(surface);
                    self.input.shortcut_availability =
                        Some(CommandAvailability::Disabled { reason: None });
                    return Some(self.trace_keymap_route::<TRACE>(
                        surface,
                        target,
                        RoutingVerdict::Command,
                    ));
                }
                if repeat {
                    let matched = pending
                        .strokes
                        .last()
                        .is_some_and(|last| last.matches(stroke));
                    return matched.then(|| {
                        self.trace_keymap_route::<TRACE>(
                            surface,
                            target,
                            RoutingVerdict::ChordPrefix,
                        )
                    });
                }
                let mut pending = self.input.keymap.pending.remove(index);
                self.request_anim_frame(surface);
                let probe =
                    self.probe_keymap(&pending.context, Some(&pending), stroke, false, editing);
                if !probe.longer.is_empty() {
                    pending.strokes.push(stroke.clone());
                    pending.fallback = probe.complete.or(pending.fallback);
                    pending.candidates = probe.longer;
                    pending.deadline = self.input.keymap.now().saturating_add(CHORD_TIMEOUT);
                    self.input.keymap.pending.insert(index, pending);
                    return Some(self.trace_keymap_route::<TRACE>(
                        surface,
                        target,
                        RoutingVerdict::ChordPrefix,
                    ));
                }
                if probe.matched() {
                    let verdict = self.finish_shortcut(probe, &pending.context, stroke);
                    return Some(self.trace_keymap_route::<TRACE>(surface, target, verdict));
                }
            }
        }
        if let Some(context) = hover {
            let probe = self.probe_keymap(&context, None, stroke, repeat, editing);
            if probe.matched() {
                return Some(self.claim_shortcut::<TRACE>(probe, context, stroke));
            }
        }
        let context = focus_context.unwrap_or_else(|| {
            self.command_context_for_route(surface, seat, focus, target, CommandRoute::Focus)
        });
        let probe = self.probe_keymap(&context, None, stroke, repeat, editing);
        probe
            .matched()
            .then(|| self.claim_shortcut::<TRACE>(probe, context, stroke))
    }

    fn trace_keymap_route<const TRACE: bool>(
        &mut self,
        surface: NodeId,
        (target, route): (NodeId, CommandRoute),
        verdict: RoutingVerdict,
    ) -> RoutingVerdict {
        if TRACE {
            if route == CommandRoute::Hover {
                self.trace_hit_path(surface, Some(target));
            }
            if self
                .input
                .shortcut_availability
                .as_ref()
                .is_some_and(|state| *state != CommandAvailability::Enabled)
            {
                self.trace_decision(RoutingReason::Ineligible, Some(target), Some(target));
            } else {
                self.trace_decision(RoutingReason::Routed, None, Some(target));
            }
        }
        verdict
    }

    fn claim_shortcut<const TRACE: bool>(
        &mut self,
        probe: ShortcutProbe,
        context: CommandContext,
        stroke: &KeyStroke,
    ) -> RoutingVerdict {
        let surface = context.surface;
        let target = (context.target(), context.route());
        if probe.longer.is_empty() {
            let verdict = self.finish_shortcut(probe, &context, stroke);
            return self.trace_keymap_route::<TRACE>(surface, target, verdict);
        }
        let Ok(timer) = self.reserve_mount_timer(context.target) else {
            let verdict = self.finish_shortcut(probe, &context, stroke);
            return self.trace_keymap_route::<TRACE>(surface, target, verdict);
        };
        self.discard_key_chords(|_, pending| {
            pending.context.seat == context.seat && pending.context.domain() == context.domain()
        });
        self.request_anim_frame(context.surface);
        self.input.keymap.pending.push(PendingChord {
            context: Box::new(context),
            _timer: timer,
            strokes: smallvec![stroke.clone()],
            fallback: probe.complete,
            deadline: self.input.keymap.now().saturating_add(CHORD_TIMEOUT),
            candidates: probe.longer,
        });
        self.trace_keymap_route::<TRACE>(surface, target, RoutingVerdict::ChordPrefix)
    }

    fn finish_shortcut(
        &mut self,
        probe: ShortcutProbe,
        context: &CommandContext,
        stroke: &KeyStroke,
    ) -> RoutingVerdict {
        self.input.shortcut_availability = Some(if let Some(matched) = probe.complete {
            self.fire_shortcut(&matched, context, stroke)
        } else {
            probe
                .blocked_prefix
                .unwrap_or(CommandAvailability::Disabled { reason: None })
        });
        RoutingVerdict::Command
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
        if let Err(reason) = self.validate_command_context(context) {
            return CommandAvailability::Disabled { reason };
        }
        if !self.can_restore_command_target(context.surface, context.target, &[])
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
        self.sample_keymap_clock(elapsed);
        self.resolve_keymap_deadlines()
    }

    /// Samples the frame clock's time domain without resolving queued prefixes.
    pub fn sample_keymap_time(&mut self, monotonic_ns: u64) {
        self.sample_keymap_clock(Duration::from_nanos(monotonic_ns));
    }

    /// Resolves prefixes due at the sampled time before frame publication.
    #[must_use]
    pub fn resolve_keymap_deadlines(&mut self) -> bool {
        self.prune_key_chord() | self.expire_key_chords()
    }

    fn sample_keymap_clock(&mut self, elapsed: Duration) {
        let map = &mut self.input.keymap;
        if map.host_time.is_none() {
            for pending in &mut map.pending {
                pending.deadline = elapsed.saturating_add(pending.deadline);
            }
        }
        map.host_time = Some(map.now().max(elapsed));
    }

    /// The next timeout in units of the host clock supplied to `advance_keymap_clock`.
    pub fn key_chord_deadline(&self) -> Option<Duration> {
        let map = &self.input.keymap;
        map.host_time?;
        map.pending
            .iter()
            .filter(|pending| self.pending_chord_is_live(pending))
            .map(|pending| pending.deadline)
            .min()
    }

    pub(crate) fn shortcut_wake_deadline(&self, root: NodeId, monotonic_ns: u64) -> Option<u64> {
        let map = &self.input.keymap;
        let deadline = map
            .pending
            .iter()
            .filter(|pending| {
                pending.context.surface == root && self.pending_chord_is_live(pending)
            })
            .map(|pending| pending.deadline)
            .min()?;
        let deadline = if map.host_time.is_some() {
            deadline
        } else {
            Duration::from_nanos(monotonic_ns).saturating_add(deadline)
        };
        Some(u64::try_from(deadline.as_nanos()).unwrap_or(u64::MAX))
    }

    pub(crate) fn keymap_needs_frame(&self) -> bool {
        self.input.keymap.host_time.is_none() && self.pending_key_chord().is_some()
    }

    pub(crate) fn tick_keymap(&mut self, dt: f32) -> bool {
        let map = &mut self.input.keymap;
        if map.host_time.is_some() {
            return self.resolve_keymap_deadlines();
        }
        let dt = Duration::try_from_secs_f32(dt).unwrap_or(Duration::MAX);
        for pending in &mut map.pending {
            pending.deadline = pending.deadline.saturating_sub(dt);
        }
        self.prune_key_chord();
        self.expire_key_chords() || self.keymap_needs_frame()
    }

    fn expire_key_chords(&mut self) -> bool {
        let mut changed = false;
        let now = self.input.keymap.now();
        while let Some(index) = self
            .input
            .keymap
            .pending
            .iter()
            .position(|pending| pending.deadline <= now)
        {
            let pending = self.input.keymap.pending.remove(index);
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
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FocusMode, KeyCode, NodeKind, NodeStyle, UiAction};

    #[test]
    fn pending_chords_are_independent_by_seat_and_domain() {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let [a, another_a, b] = std::array::from_fn(|_| {
            tree.spawn_child(
                surface,
                NodeKind::Box,
                NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
            )
            .unwrap()
        });
        let domain_a = ContextDomain("a".into());
        let domain_b = ContextDomain("b".into());
        for (node, domain) in [(a, &domain_a), (another_a, &domain_a), (b, &domain_b)] {
            tree.set_command_context_domain(node, Some(domain.clone()));
        }
        let action = ActionId(1);
        let stroke = |code| KeyStroke::logical(KeyCode::Function(code), Default::default());
        let chord = KeyChord::new([stroke(2).into(), stroke(3).into()]).unwrap();
        tree.keymap_mut().bind(KeyBinding::new(chord, action));
        let send = |tree: &mut UiTree, seat, target, code| {
            assert!(
                tree.set_focus_for_seat(surface, seat, target)
                    || tree.focused_for_seat(seat) == Some(target)
            );
            tree.with_input_origin(surface, seat, |tree| {
                tree.dispatch_keymap::<false>(
                    surface,
                    Some(target),
                    target,
                    &stroke(code),
                    false,
                    None,
                )
            })
        };
        let first = SeatId::PRIMARY;
        let second = SeatId(1);
        for (seat, target) in [(first, a), (first, b), (second, another_a)] {
            assert_eq!(
                send(&mut tree, seat, target, 2),
                Some(RoutingVerdict::ChordPrefix)
            );
        }
        let pending: Vec<_> = tree
            .pending_key_chords()
            .map(|p| (p.seat, p.domain))
            .collect();
        assert_eq!(
            pending,
            [
                (first, Some(&domain_a)),
                (first, Some(&domain_b)),
                (second, Some(&domain_a))
            ]
        );

        // Complete a prefix from a different focused item in its original domain.
        assert_eq!(
            send(&mut tree, first, another_a, 3),
            Some(RoutingVerdict::Command)
        );
        assert_eq!(tree.pending_key_chords().count(), 2);
        assert_eq!(send(&mut tree, second, a, 3), Some(RoutingVerdict::Command));
        assert_eq!(tree.pending_key_chords().count(), 1);
        assert_eq!(send(&mut tree, first, b, 3), Some(RoutingVerdict::Command));
        assert!(tree.pending_key_chord().is_none());
        let actions: Vec<_> = tree
            .drain_actions()
            .map(|event| match event {
                UiAction::Trigger {
                    action,
                    seat,
                    source,
                    ..
                } => (action, seat, source),
                event => panic!("unexpected action {event:?}"),
            })
            .collect();
        assert_eq!(
            actions,
            [
                (action, first, a),
                (action, second, another_a),
                (action, first, b)
            ]
        );
    }
}
