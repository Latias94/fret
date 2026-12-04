use std::sync::Arc;

use fret_core::{
    ActionId, AuthoredEvent, EditMode, EditPhase, EventKind, NodeId, UiAction, UiTree,
    input::CompletionStamps,
};
use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use super::CompiledModule;
use crate::blueprint::{Parsed, PropExpr, SpanCheck, invalid};
use crate::expr::{CompiledExpr, PathAccess};
use crate::sandbox::{Checked, SandboxLimit};
use crate::store::{DataStore, MountToken, StagedEvalError, StagedWrites, next_id};
use crate::{BlueprintEntry, BlueprintNode, PathId, PathOrigin, PathPrivacy, SourceSpan};

#[derive(Debug, PartialEq)]
pub(super) struct Handler {
    pub event: EventKind,
    pub blocks: SmallVec<[Vec<Operation>; 1]>,
}

impl Handler {
    pub(super) fn append(handlers: &mut Vec<Self>, event: EventKind, ops: Vec<Operation>) {
        if let Some(handler) = handlers.iter_mut().find(|handler| handler.event == event) {
            handler.blocks.push(ops);
        } else {
            handlers.push(Self {
                event,
                blocks: smallvec::smallvec![ops],
            });
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Operation {
    Set {
        target: PathAccess<PathId>,
        value: CompiledExpr,
        span: SourceSpan,
    },
    Emit {
        action: CompiledExpr,
        arg: Option<Box<CompiledExpr>>,
        span: SourceSpan,
    },
}

pub(super) fn target(node: &BlueprintNode) -> Parsed<BlueprintEntry> {
    let entry = node.require_arg(0)?;
    let name = entry.require_text("expected a writable path")?;
    Ok(BlueprintEntry {
        name: Some("bind:value".into()),
        value: PropExpr::Expression(name.into()),
        annotation: None,
        span: entry.span,
    })
}

#[derive(Debug)]
pub(crate) struct RegisteredEvents {
    pub mount: MountToken,
    program: Arc<CompiledModule>,
    handlers: Vec<(u64, Handler)>,
    retired_epoch: Option<u64>,
}

impl RegisteredEvents {
    pub(super) fn retain_for_completion(&mut self, epoch: u64) {
        self.retired_epoch = Some(epoch);
    }
}

impl Operation {
    fn reads(&self) -> impl Iterator<Item = &CompiledExpr> {
        let (value, arg) = match self {
            Self::Set { value, .. } => (value, None),
            Self::Emit { action, arg, .. } => (action, arg.as_deref()),
        };
        std::iter::once(value).chain(arg)
    }
}

type ActionInterceptor<'a> = dyn FnMut(&UiTree, &DataStore, &UiAction) -> bool + 'a;

impl DataStore {
    pub(super) fn install_events(
        &mut self,
        tree: &mut UiTree,
        node: NodeId,
        (mount, lifetime): (MountToken, &Arc<()>),
        program: &Arc<CompiledModule>,
        handlers: Option<Box<[Handler]>>,
        reset: bool,
    ) {
        let key = (tree.id(), node);
        let Some(handlers) = handlers else {
            self.retire_node_events(tree, node);
            return;
        };
        if !reset
            && self.events.get(&key).is_some_and(|previous| {
                Arc::ptr_eq(&previous.program, program)
                    && previous
                        .handlers
                        .iter()
                        .map(|(_, handler)| handler)
                        .eq(handlers.iter())
            })
        {
            return;
        }
        let handlers: Vec<_> = handlers
            .into_iter()
            .map(|handler| (next_id(), handler))
            .collect();
        let ids: SmallVec<[_; 1]> = handlers
            .iter()
            .map(|(id, handler)| (handler.event.clone(), *id))
            .collect();
        let input = handlers
            .iter()
            .filter_map(|(id, handler)| {
                self.authored_input_route(
                    mount,
                    handler.blocks.iter().flatten().flat_map(Operation::reads),
                )
                .map(|route| (*id, route))
            })
            .collect();
        tree.set_scoped_authored_event_handlers(node, &ids, Arc::downgrade(lifetime), input);
        self.events.insert(
            key,
            RegisteredEvents {
                mount,
                program: program.clone(),
                handlers,
                retired_epoch: None,
            },
        );
    }

    pub(super) fn retire_node_events(&mut self, tree: &mut UiTree, node: NodeId) {
        if self.events.remove(&(tree.id(), node)).is_some() {
            tree.set_authored_event_handlers(node, &[], Default::default());
        }
    }

    pub(super) fn retain_exit_handlers(
        &mut self,
        tree: &mut UiTree,
        node: NodeId,
        lifetime: &Arc<()>,
    ) {
        if let Some(routes) = self.events.get_mut(&(tree.id(), node)) {
            routes
                .handlers
                .retain(|(_, handler)| is_exit_completion(&handler.event));
            let ids: SmallVec<[_; 2]> = routes
                .handlers
                .iter()
                .map(|(id, handler)| (handler.event.clone(), *id))
                .collect();
            let routes = &self.events[&(tree.id(), node)];
            let input = routes
                .handlers
                .iter()
                .filter_map(|(id, handler)| {
                    self.authored_input_route(
                        routes.mount,
                        handler.blocks.iter().flatten().flat_map(Operation::reads),
                    )
                    .map(|route| (*id, route))
                })
                .collect();
            tree.set_scoped_authored_event_handlers(node, &ids, Arc::downgrade(lifetime), input);
        }
    }

    /// Evaluates queued authored event blocks and admits each complete block in order. The caller
    /// decides required confirmations before any of the block's local writes or actions are visible.
    /// UI-local edits queued ahead of a block take effect before it evaluates.
    pub fn resolve_authored_events(
        &mut self,
        tree: &mut UiTree,
        confirm: impl FnMut(&AuthoredEvent, ActionId, &str) -> bool,
    ) {
        self.resolve_action_queue_with(tree, confirm, None);
    }

    /// Drains actions while allowing controllers to claim their edits before local store routing.
    /// Returning `true` consumes an action. A deferred authored block sees any earlier local
    /// writes that the controller leaves for the store.
    pub fn drain_actions_intercepting(
        &mut self,
        tree: &mut UiTree,
        confirm: impl FnMut(&AuthoredEvent, ActionId, &str) -> bool,
        mut intercept: impl FnMut(&UiTree, &Self, &UiAction) -> bool,
    ) -> Vec<UiAction> {
        self.resolve_action_queue_with(tree, confirm, Some(&mut intercept))
    }

    fn resolve_action_queue_with(
        &mut self,
        tree: &mut UiTree,
        mut confirm: impl FnMut(&AuthoredEvent, ActionId, &str) -> bool,
        mut intercept: Option<&mut ActionInterceptor<'_>>,
    ) -> Vec<UiAction> {
        tree.flush_drag_events();
        self.release_delivered_projections(tree);
        let events = tree.take_authored_events();
        let drain = intercept.is_some();
        if events.is_empty() && !drain {
            return Vec::new();
        }
        if !events.is_empty() {
            self.reap_dropped_mounts();
        }
        let mut forwarded = Vec::new();
        tree.resolve_action_queue(|tree, actions, stamps| {
            let mut deliver = |store: &mut Self, action, before_event| {
                if let Some(intercept) = &mut intercept {
                    if intercept(tree, store, &action) {
                        return None;
                    }
                    store.route_action(tree.id(), action)
                } else if before_event
                    && matches!(&action, UiAction::SetPath { path, .. } if store.origin(*path) == Some(PathOrigin::Local))
                {
                    store.route_action(tree.id(), action)
                } else {
                    Some(action)
                }
            };
            let mut output = Vec::with_capacity(actions.len());
            let mut output_stamps = CompletionStamps::new();
            let mut append = |action: UiAction, stamp| {
                if let Some((node, epoch)) = stamp {
                    output_stamps.push((output.len(), node, epoch));
                }
                output.push(action);
            };
            let mut stamps = stamps.into_iter().peekable();
            let mut ordinary = actions.into_iter().enumerate().map(|(index, action)| {
                let stamp = stamps.next_if(|(offset, _, _)| *offset == index)
                    .map(|(_, node, epoch)| (node, epoch));
                (index, action, stamp)
            }).peekable();
            let mut retired = SmallVec::<[_; 2]>::new();
            for (offset, event) in events {
                while let Some((_, action, stamp)) = ordinary.next_if(|(index, _, _)| *index < offset) {
                    if let Some(action) = deliver(self, action, true) {
                        append(action, stamp);
                    }
                }
                let key = (tree.id(), event.source);
                let Some(routes) = self.events.remove(&key) else { continue; };
                let live = tree.kind(event.source).is_some() && tree.semantics_id(event.source) == event.entity;
                let current = match event.transition_epoch {
                    Some(epoch) if routes.retired_epoch == Some(epoch) => {
                        retired.push(key);
                        true
                    }
                    Some(epoch) => live && tree.transition_epoch(event.source) == Some(epoch),
                    None => live,
                };
                if current && event.input_is_current(tree) && let Some((_, handler)) = routes.handlers.iter().find(|(id, _)| *id == event.handler) {
                    for block in &handler.blocks {
                        let checkpoint = self.action_interner().checkpoint();
                        if let Ok(prepared) = Prepared::evaluate(self, tree, &routes.program, block, &event, &mut confirm, routes.mount) {
                            self.publish_staged_writes(prepared.locals);
                            for action in prepared.actions.into_iter().filter_map(|action| deliver(self, action, false)) {
                                append(action, event.transition_epoch.map(|epoch| (event.source, epoch)));
                            }
                        } else {
                            self.action_interner_mut().rollback(checkpoint);
                        }
                    }
                }
                self.events.insert(key, routes);
            }
            for (_, action, stamp) in ordinary {
                if let Some(action) = deliver(self, action, false) {
                    append(action, stamp);
                }
            }
            for key in retired {
                self.events.remove(&key);
            }
            if drain {
                forwarded = output;
                return (Vec::new(), CompletionStamps::new());
            }
            (output, output_stamps)
        });
        forwarded
    }
}

pub(super) fn is_exit_completion(event: &EventKind) -> bool {
    matches!(event, EventKind::AnimationEnd | EventKind::TransitionEnd)
}

struct Prepared {
    locals: StagedWrites,
    actions: SmallVec<[UiAction; 4]>,
}

impl Prepared {
    fn evaluate(
        store: &mut DataStore,
        tree: &UiTree,
        program: &CompiledModule,
        block: &[Operation],
        event: &AuthoredEvent,
        confirm: &mut impl FnMut(&AuthoredEvent, ActionId, &str) -> bool,
        mount: MountToken,
    ) -> Checked<Self> {
        let mut locals = StagedWrites::default();
        let mut hosts = StagedWrites::default();
        let mut actions = SmallVec::new();
        let mut host_writes = FxHashSet::default();
        let mut confirmations = SmallVec::<[_; 2]>::new();
        let max = program
            .sandbox
            .as_ref()
            .map_or(usize::MAX, |sandbox| sandbox.policy.limits.max_string_bytes);

        for op in block {
            let mut evaluate = |expr: &CompiledExpr, span| {
                for path in expr.dependencies() {
                    access(store, program, path, false, span)?;
                }
                let value = store
                    .evaluate_staged(
                        expr,
                        &locals,
                        &host_writes,
                        max,
                        (mount, tree, event.seat, event.surface.root),
                    )
                    .map_err(|error| match error {
                        StagedEvalError::HostReadAfterWrite => {
                            invalid(span, "handler reads a host path after writing it").into()
                        }
                        StagedEvalError::StringLimit(limit) => {
                            SandboxLimit::StringBytes.issue(limit, span)
                        }
                        StagedEvalError::NonFinite => {
                            invalid(span, "computed event value must be finite").into()
                        }
                        StagedEvalError::InexactUnsigned => {
                            invalid(span, crate::expr::EvalError::InexactUnsigned.to_string())
                                .into()
                        }
                    })?;
                span.ensure(value.strings_fit(max), "event value exceeds string limit")?;
                Ok::<_, crate::ValidationIssue>(value)
            };
            match op {
                Operation::Set {
                    target,
                    value,
                    span,
                } => {
                    let span = *span;
                    let value = evaluate(value, span)?;
                    let path = target.base;
                    let (base, origin) = access(store, program, path, true, span)?;
                    let rejected = |_| invalid(span, "event target rejects the value");
                    if origin == PathOrigin::Host {
                        store
                            .stage_event_write(&mut hosts, *target, value.clone())
                            .map_err(rejected)?;
                        host_writes.insert(base);
                        actions.push(UiAction::SetPath {
                            source: event.source,
                            path,
                            mode: EditMode::Absolute(value),
                            phase: EditPhase::Commit,
                            source_kind: event.source_kind,
                            reason: fret_core::ChangeReason::Programmatic,
                            seat: event.seat,
                            surface: event.surface,
                            tx: event.tx,
                            channel: target.channel,
                        });
                    } else {
                        store
                            .stage_event_write(&mut locals, *target, value)
                            .map_err(rejected)?;
                    }
                }
                Operation::Emit { action, arg, span } => {
                    let span = *span;
                    let value = evaluate(action, span)?;
                    let payload = arg.as_ref().map(|arg| evaluate(arg, span)).transpose()?;
                    if let Some((action, required)) = program.resolve_action(store, &value, span)? {
                        if required {
                            let prompt = program
                                .sandbox
                                .as_ref()
                                .and_then(|sandbox| {
                                    sandbox.confirmation(store.action_interner().resolve(action)?)
                                })
                                .ok_or_else(|| {
                                    invalid(span, "action confirmation is unavailable")
                                })?;
                            confirmations.push((action, smol_str::SmolStr::new(prompt), span));
                        }
                        actions.push(UiAction::Trigger {
                            source: event.source,
                            action,
                            payload,
                            source_kind: event.source_kind,
                            seat: event.seat,
                            surface: event.surface,
                            tx: event.tx,
                            point: event.point,
                            command_context: event.command_context.clone(),
                        });
                    }
                }
            }
        }
        block_span(block).ensure(
            actions.iter().all(|action| tree.accepts_action(action)),
            "event output is unavailable",
        )?;
        for (action, prompt, span) in confirmations {
            span.ensure(confirm(event, action, &prompt), "event action was declined")?;
        }
        Ok(Self { locals, actions })
    }
}

fn block_span(block: &[Operation]) -> SourceSpan {
    block.first().map_or(SourceSpan::default(), |op| match op {
        Operation::Set { span, .. } | Operation::Emit { span, .. } => *span,
    })
}

fn access(
    store: &DataStore,
    program: &CompiledModule,
    path: PathId,
    write: bool,
    span: SourceSpan,
) -> Checked<(PathId, PathOrigin)> {
    let base = store.row_source_path(path);
    let origin = store
        .origin(base)
        .ok_or_else(|| invalid(span, "event path no longer exists"))?;
    span.ensure(
        store.privacy(base) != Some(PathPrivacy::Secret)
            && store.privacy(path) != Some(PathPrivacy::Secret),
        "event path is private",
    )?;
    if let Some(sandbox) = &program.sandbox
        && let Some(name) = store.resolve_path(base)
    {
        sandbox.access(store, name, origin, write, span)?;
    }
    Ok((base, origin))
}
