use std::{
    borrow::Cow,
    collections::{BTreeMap, btree_map::Entry},
    fmt,
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use slotmap::SparseSecondaryMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::keymap::{HostBinding, KeyContextId};
use super::{ActionId, ChangeSource, ContextTag, KeyChord, SeatId, SurfaceOrigin, UiAction};
use crate::{
    NodeId, TreeId, UiTree, UiValue,
    behaviors::{FocusCause, Interaction, LayerKind},
};

/// Captures the command route before a palette or context menu takes focus.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandContext {
    tree: TreeId,
    pub(super) surface: NodeId,
    pub(super) seat: SeatId,
    focus: Option<(NodeId, u64)>,
    pub(super) target: NodeId,
    pub(super) target_identity: u64,
    entity: Option<UiValue>,
    pub(super) tags: SmallVec<[ContextTag; 4]>,
    pub(super) tag_sources: SmallVec<[KeyContextId; 4]>,
    pub(super) layer: Option<NodeId>,
    pub(super) global_shortcuts: bool,
}

impl CommandContext {
    pub fn surface(&self) -> NodeId {
        self.surface
    }
    pub fn surface_origin(&self) -> SurfaceOrigin {
        SurfaceOrigin {
            tree: self.tree,
            root: self.surface,
        }
    }
    pub fn seat(&self) -> SeatId {
        self.seat
    }
    pub fn focus(&self) -> Option<NodeId> {
        self.focus.map(|(node, _)| node)
    }
    pub fn target(&self) -> NodeId {
        self.target
    }
    pub fn entity(&self) -> Option<&UiValue> {
        self.entity.as_ref()
    }
    /// Tags of the original target's routed ancestors, nearest first.
    pub fn tags(&self) -> &[ContextTag] {
        &self.tags
    }
}

type Enablement = dyn Fn(&UiTree, &CommandContext, Option<&UiValue>) -> bool + Send + Sync;
type Arguments = dyn Fn(&UiTree, &CommandContext) -> Option<UiValue> + Send + Sync;

/// A host command identified by the same action ID used in the UI action queue.
#[derive(Clone)]
pub struct CommandDescriptor {
    pub action: ActionId,
    pub label: SmolStr,
    pub default_args: Option<UiValue>,
    enabled: Option<Arc<Enablement>>,
    resolve_args: Option<Arc<Arguments>>,
}

impl fmt::Debug for CommandDescriptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandDescriptor")
            .field("action", &self.action)
            .field("label", &self.label)
            .field("default_args", &self.default_args)
            .finish_non_exhaustive()
    }
}

impl CommandDescriptor {
    pub fn new(action: ActionId, label: impl Into<SmolStr>) -> Self {
        Self {
            action,
            label: label.into(),
            default_args: None,
            enabled: None,
            resolve_args: None,
        }
    }

    /// Evaluates the command against its opening context and the arguments it will receive.
    pub fn with_enablement(
        mut self,
        enabled: impl Fn(&UiTree, &CommandContext, Option<&UiValue>) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.enabled = Some(Arc::new(enabled));
        self
    }

    /// Supplies context-dependent arguments when the caller or shortcut has no explicit value.
    pub fn with_argument_resolver(
        mut self,
        resolve: impl Fn(&UiTree, &CommandContext) -> Option<UiValue> + Send + Sync + 'static,
    ) -> Self {
        self.resolve_args = Some(Arc::new(resolve));
        self
    }

    fn arguments<'a>(
        &'a self,
        tree: &UiTree,
        context: &CommandContext,
        explicit: Option<&'a UiValue>,
    ) -> Option<Cow<'a, UiValue>> {
        explicit
            .map(Cow::Borrowed)
            .or_else(|| {
                self.resolve_args
                    .as_ref()
                    .and_then(|resolve| resolve(tree, context))
                    .map(Cow::Owned)
            })
            .or_else(|| self.default_args.as_ref().map(Cow::Borrowed))
    }

    pub(super) fn enabled(
        &self,
        tree: &UiTree,
        context: &CommandContext,
        args: Option<&UiValue>,
    ) -> bool {
        self.enabled.as_ref().is_none_or(|enabled| {
            enabled(
                tree,
                context,
                self.arguments(tree, context, args).as_deref(),
            )
        })
    }
}

#[derive(Debug)]
struct RegisteredCommand {
    descriptor: CommandDescriptor,
    shortcut: Option<KeyChord>,
}

/// Shared descriptors and user shortcut overrides for a tree's input and command surfaces.
#[derive(Debug, Default)]
pub struct CommandRegistry {
    commands: BTreeMap<u32, RegisteredCommand>,
    pub(super) host_bindings: Vec<HostBinding>,
    pub(super) entities: SparseSecondaryMap<NodeId, UiValue>,
}

impl CommandRegistry {
    pub fn register(&mut self, descriptor: CommandDescriptor) {
        match self.commands.entry(descriptor.action.0) {
            Entry::Occupied(mut entry) => entry.get_mut().descriptor = descriptor,
            Entry::Vacant(entry) => {
                // Once routed through a descriptor, a binding requires that descriptor to fire.
                for shortcut in &mut self.host_bindings {
                    if shortcut.binding.action == descriptor.action {
                        shortcut.registered = true;
                    }
                }
                entry.insert(RegisteredCommand {
                    descriptor,
                    shortcut: None,
                });
            }
        }
    }

    pub fn remove(&mut self, action: ActionId) -> Option<CommandDescriptor> {
        self.commands
            .remove(&action.0)
            .map(|entry| entry.descriptor)
    }

    pub fn get(&self, action: ActionId) -> Option<&CommandDescriptor> {
        self.commands.get(&action.0).map(|entry| &entry.descriptor)
    }

    pub fn iter(&self) -> impl Iterator<Item = &CommandDescriptor> {
        self.commands.values().map(|entry| &entry.descriptor)
    }

    /// Replaces this command's shortcut in all its bindings, retaining their scope and arguments.
    /// Pass `None` to restore the authored shortcuts.
    pub fn remap(&mut self, action: ActionId, shortcut: Option<KeyChord>) -> bool {
        let Some(entry) = self.commands.get_mut(&action.0) else {
            return false;
        };
        entry.shortcut = shortcut;
        true
    }

    pub(super) fn shortcut(&self, action: ActionId) -> Option<&KeyChord> {
        self.commands.get(&action.0)?.shortcut.as_ref()
    }
}

impl UiTree {
    pub fn commands(&self) -> &CommandRegistry {
        &self.input.keymap.commands
    }

    pub fn commands_mut(&mut self) -> &mut CommandRegistry {
        self.reset_key_chord();
        &mut self.input.keymap.commands
    }

    /// Associates a host entity with this node and command targets within its routed subtree.
    pub fn set_command_entity(&mut self, node: NodeId, entity: Option<UiValue>) {
        if let Some(entity) = entity.filter(|_| self.kind(node).is_some()) {
            self.input.keymap.commands.entities.insert(node, entity);
        } else {
            self.input.keymap.commands.entities.remove(node);
        }
    }

    /// Snapshots the current focus, an optional explicit target, and its closest entity and tags.
    /// Call before opening a palette or moving focus into a menu.
    pub fn capture_command_context(
        &self,
        surface: NodeId,
        seat: SeatId,
        target: Option<NodeId>,
    ) -> Option<CommandContext> {
        let focus = self
            .focused_for_seat(seat)
            .filter(|&node| self.can_interact_for_seat(surface, seat, node, Interaction::Restore));
        let target = target
            .or(focus)
            .or_else(|| self.layer_input_scope(surface))
            .unwrap_or(surface);
        if !self.can_interact_for_seat(surface, seat, target, Interaction::Restore) {
            return None;
        }
        Some(self.command_context_for_route(surface, seat, focus, target))
    }

    pub(super) fn command_context_for_route(
        &self,
        surface: NodeId,
        seat: SeatId,
        focus: Option<NodeId>,
        target: NodeId,
    ) -> CommandContext {
        let mut tags = SmallVec::new();
        let mut tag_sources = SmallVec::new();
        let mut entity = None;
        let mut layer = None;
        for node in self.routed_ancestors(surface, target) {
            if let Some((tag, source)) = self.key_context(node) {
                tags.push(tag.clone());
                tag_sources.push(source);
            }
            if entity.is_none() {
                entity = self.commands().entities.get(node).cloned();
            }
            if self.layer_surface(node) == Some(surface) {
                layer = Some(node);
            }
        }
        CommandContext {
            tree: self.id(),
            surface,
            seat,
            target,
            entity,
            tags,
            tag_sources,
            layer,
            focus: focus.map(|focus| (focus, self.semantics_id(focus))),
            target_identity: self.semantics_id(target),
            global_shortcuts: !self
                .interactive_layers(surface)
                .any(|layer| layer.block_shortcuts || layer.kind == LayerKind::Modal),
        }
    }

    pub(super) fn live_command_context<'a>(
        &self,
        context: &'a CommandContext,
    ) -> Cow<'a, CommandContext> {
        let is_live = |tag: &ContextTag, source| self.keymap().context_is_live(source, tag);
        let tags = context.tags.iter().zip(context.tag_sources.iter().copied());
        if context.tags.len() == context.tag_sources.len()
            && tags.clone().all(|(tag, source)| is_live(tag, source))
        {
            return Cow::Borrowed(context);
        }
        let mut current = context.clone();
        (current.tags, current.tag_sources) = tags
            .filter(|&(tag, source)| is_live(tag, source))
            .map(|(tag, source)| (tag.clone(), source))
            .unzip();
        Cow::Owned(current)
    }

    pub(super) fn command_context_is_live(&self, context: &CommandContext) -> bool {
        context.tree == self.id()
            && self.is_available(context.surface)
            && self.is_available(context.target)
            && self.semantics_id(context.target) == context.target_identity
            && self
                .routed_ancestors(context.surface, context.target)
                .any(|node| {
                    node == context.surface || self.layer_surface(node) == Some(context.surface)
                })
    }

    pub fn command_enabled(
        &self,
        action: ActionId,
        context: &CommandContext,
        args: Option<&UiValue>,
    ) -> bool {
        self.command_context_is_live(context)
            && self.commands().get(action).is_some_and(|command| {
                command.enabled(self, &self.live_command_context(context), args)
            })
    }

    /// Executes a registered command and restores the captured focus before queueing its action.
    #[must_use]
    pub fn execute_command(
        &mut self,
        action: ActionId,
        context: &CommandContext,
        args: Option<UiValue>,
        source: ChangeSource,
    ) -> bool {
        self.execute_command_inner(None, action, context, args, source)
    }

    /// Executes a selection from an in-tree menu or palette. A disabled command leaves it open.
    #[must_use]
    pub fn execute_overlay_command(
        &mut self,
        overlay: NodeId,
        action: ActionId,
        context: &CommandContext,
        args: Option<UiValue>,
        source: ChangeSource,
    ) -> bool {
        self.execute_command_inner(Some(overlay), action, context, args, source)
    }

    fn execute_command_inner(
        &mut self,
        overlay: Option<NodeId>,
        action: ActionId,
        context: &CommandContext,
        args: Option<UiValue>,
        source: ChangeSource,
    ) -> bool {
        let Some(command) = self
            .commands()
            .get(action)
            .filter(|_| self.command_context_is_live(context))
        else {
            return false;
        };
        let context = self.live_command_context(context);
        let context = context.as_ref();
        let args = args.or_else(|| command.arguments(self, context, None).map(Cow::into_owned));
        if command
            .enabled
            .as_ref()
            .is_some_and(|enabled| !enabled(self, context, args.as_ref()))
        {
            return false;
        }
        self.with_input_origin(context.surface, context.seat, |tree| {
            let (surface, tx) = tree.trigger_origin(context.target);
            let action = UiAction::Trigger {
                source: context.target,
                action,
                payload: args,
                source_kind: source,
                seat: context.seat,
                surface,
                tx,
                point: None,
                command_context: Some(Arc::new(context.clone())),
            };
            if !tree.accepts_action(&action) {
                return false;
            }
            if let Some(overlay) = overlay
                && (tree
                    .top_interactive_overlay(context.surface)
                    .is_none_or(|layer| layer.root != overlay)
                    || !tree.close_layer(tree.layers().menu_group(overlay).unwrap_or(overlay)))
            {
                return false;
            }
            if !tree.can_interact_for_seat(
                context.surface,
                context.seat,
                context.target,
                Interaction::Restore,
            ) {
                return false;
            }
            let focus = context.focus();
            if tree.focused_for_seat(context.seat) != focus
                && context
                    .focus
                    .is_none_or(|(node, identity)| tree.semantics_id(node) == identity)
            {
                tree.focus_in(context.surface, context.seat, focus, FocusCause::Restored);
            }
            tree.emit_action(action);
            true
        })
    }
}
