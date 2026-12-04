use std::sync::Arc;

use fret_core::{
    ActionId, AuthoredEvent, EditMode, EditPhase, EventKind, NodeId, UiAction, UiTree, UiValue,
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

/// The route selected for an event on a live mounted node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventRoute {
    Authored(u64),
    Legacy(ActionId),
}

impl EventRoute {
    pub fn dispatch(
        self,
        tree: &mut UiTree,
        owner: NodeId,
        origin: NodeId,
        kind: &EventKind,
        input: fret_core::input::AuthoredEventInput,
    ) -> bool {
        match self {
            Self::Authored(generation) => {
                tree.queue_scoped_authored_event(owner, origin, kind, generation, input)
            }
            Self::Legacy(action) => tree.try_emit_action(UiAction::Trigger {
                source: origin,
                action,
                payload: input.payload,
                source_kind: input.source_kind,
                seat: input.seat,
                surface: input.surface,
                tx: input.tx,
                point: input.point,
                command_context: input.command_context,
            }),
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct Handler {
    pub event: EventKind,
    pub blocks: SmallVec<[Vec<Operation>; 1]>,
    pub action_target: Option<UiValue>,
}

impl Handler {
    pub(super) fn validate_public_effects(&self, store: &DataStore) -> Checked<()> {
        let mut captures = FxHashSet::default();
        for block in &self.blocks {
            validate_public_effects(store, block, false, &mut captures)?;
        }
        Ok(())
    }

    fn reads(&self) -> SmallVec<[&CompiledExpr; 8]> {
        let mut reads = SmallVec::new();
        for operation in self.blocks.iter().flatten() {
            operation.visit_reads(&mut reads);
        }
        reads
    }

    pub(super) fn append(handlers: &mut Vec<Self>, event: EventKind, ops: Vec<Operation>) {
        if let Some(handler) = handlers.iter_mut().find(|handler| handler.event == event) {
            handler.blocks.push(ops);
        } else {
            handlers.push(Self {
                event,
                blocks: smallvec::smallvec![ops],
                action_target: None,
            });
        }
    }

    pub(super) fn append_native(
        handlers: &mut Vec<Self>,
        event: EventKind,
        ops: Vec<Operation>,
        observer: bool,
        span: SourceSpan,
    ) -> Checked<()> {
        if let Some(previous) = handlers.iter().find(|handler| handler.event == event) {
            span.ensure(observer, "duplicate event writer")?;
            span.ensure(
                !ops.iter().any(Operation::writes)
                    || !previous.blocks.iter().flatten().any(Operation::writes),
                "duplicate event writer",
            )?;
        }
        Self::append(handlers, event, ops);
        Ok(())
    }
}

fn validate_public_effects(
    store: &DataStore,
    operations: &[Operation],
    private_control: bool,
    captures: &mut FxHashSet<PathId>,
) -> Checked<()> {
    for op in operations {
        let private = |expr: &CompiledExpr| {
            expr.dependencies()
                .any(|path| captures.contains(&path) || store.is_diagnostic_redacted(path))
        };
        match op {
            Operation::Let { path, value, .. }
            | Operation::ForwardPayload {
                path: Some(path),
                value,
                ..
            } => {
                if private_control || private(value) {
                    captures.insert(*path);
                }
            }
            Operation::If { test, yes, no, .. } => {
                let private_control = private_control || private(test);
                validate_public_effects(store, yes, private_control, captures)?;
                validate_public_effects(store, no, private_control, captures)?;
            }
            Operation::Set {
                target,
                value,
                span,
                ..
            } => span.ensure(
                !private_control && !private(value) && !store.is_diagnostic_redacted(target.base),
                "secret expression cannot control a public state write",
            )?,
            Operation::Emit {
                action, arg, span, ..
            } => span.ensure(
                !private_control && !private(action) && !arg.as_deref().is_some_and(private),
                "secret expression cannot control a public action",
            )?,
            Operation::Payload { .. } | Operation::ForwardPayload { path: None, .. } => {}
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
pub(super) enum Operation {
    Payload {
        path: PathId,
        ty: crate::native::types::LinkedType,
        codec: Option<crate::action_wire::NativeCodec>,
        span: SourceSpan,
    },
    ForwardPayload {
        path: Option<PathId>,
        ty: crate::native::types::LinkedType,
        value: CompiledExpr,
        span: SourceSpan,
    },
    Let {
        path: PathId,
        value: CompiledExpr,
        span: SourceSpan,
    },
    Set {
        target: PathAccess<PathId>,
        value: CompiledExpr,
        span: SourceSpan,
        host_intent: Option<bool>,
    },
    Emit {
        action: CompiledExpr,
        arg: Option<Box<CompiledExpr>>,
        payload_type: Option<crate::native::types::LinkedType>,
        span: SourceSpan,
    },
    If {
        test: CompiledExpr,
        yes: Vec<Self>,
        no: Vec<Self>,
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
    accepted_submit: Option<AcceptedSubmit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AcceptedSubmit {
    pub generation: u64,
    pub tx: fret_core::TransactionId,
    pub value_revision: u64,
    pub privacy_generation: u64,
}

impl RegisteredEvents {
    pub(super) fn retain_for_completion(&mut self, epoch: u64) {
        self.retired_epoch = Some(epoch);
    }
}

impl Operation {
    fn writes(&self) -> bool {
        match self {
            Self::Set { .. } => true,
            Self::Emit { .. }
            | Self::Let { .. }
            | Self::Payload { .. }
            | Self::ForwardPayload { .. } => false,
            Self::If { yes, no, .. } => yes.iter().chain(no).any(Self::writes),
        }
    }

    fn span(&self) -> SourceSpan {
        match self {
            Self::Payload { span, .. }
            | Self::ForwardPayload { span, .. }
            | Self::Let { span, .. }
            | Self::Set { span, .. }
            | Self::Emit { span, .. }
            | Self::If { span, .. } => *span,
        }
    }

    fn visit_reads<'a>(&'a self, reads: &mut SmallVec<[&'a CompiledExpr; 8]>) {
        match self {
            Self::Payload { .. } => (),
            Self::Set { value, .. }
            | Self::Let { value, .. }
            | Self::ForwardPayload { value, .. } => reads.push(value),
            Self::Emit { action, arg, .. } => {
                reads.push(action);
                reads.extend(arg.as_deref());
            }
            Self::If { test, yes, no, .. } => {
                reads.push(test);
                for op in yes.iter().chain(no) {
                    op.visit_reads(reads);
                }
            }
        }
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
    ) -> bool {
        let key = (tree.id(), node);
        let Some(handlers) = handlers else {
            return self.retire_node_events(tree, node);
        };
        if !reset
            && let Some(previous) = self.events.get_mut(&key)
            && Arc::ptr_eq(&previous.program, program)
            && previous
                .handlers
                .iter()
                .map(|(_, handler)| handler)
                .eq(handlers.iter())
        {
            return false;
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
                self.authored_input_route(mount, handler.reads())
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
                accepted_submit: None,
            },
        );
        true
    }

    pub(super) fn retire_node_events(&mut self, tree: &mut UiTree, node: NodeId) -> bool {
        if self.events.remove(&(tree.id(), node)).is_none() {
            return false;
        }
        tree.set_authored_event_handlers(node, &[], Default::default());
        true
    }

    pub(super) fn retain_exit_handlers(
        &mut self,
        tree: &mut UiTree,
        node: NodeId,
        lifetime: &Arc<()>,
    ) {
        if let Some(routes) = self.events.get_mut(&(tree.id(), node)) {
            routes.accepted_submit = None;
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
                    self.authored_input_route(routes.mount, handler.reads())
                        .map(|route| (*id, route))
                })
                .collect();
            tree.set_scoped_authored_event_handlers(node, &ids, Arc::downgrade(lifetime), input);
        }
    }

    /// Evaluates queued authored handlers in order. The caller decides required confirmations
    /// before any local write or action from the whole handler chain is visible. UI-local edits
    /// queued ahead of an event take effect before its handler evaluates.
    pub fn resolve_authored_events(
        &mut self,
        tree: &mut UiTree,
        confirm: impl FnMut(&AuthoredEvent, ActionId, &str) -> bool,
    ) {
        self.resolve_action_queue_with(tree, confirm, None);
    }

    /// Drains actions while allowing controllers to claim their edits before local store routing.
    /// Returning `true` consumes an action. A deferred authored handler sees any earlier local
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
                let Some(mut routes) = self.events.remove(&key) else { continue; };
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
                    let batch_size = if routes.program.source.native { handler.blocks.len().max(1) } else { 1 };
                    for blocks in handler.blocks.chunks(batch_size) {
                        let prepared = self.with_event_action_checkpoint(|store| {
                            Prepared::evaluate(store, tree, &routes.program, (blocks, handler.action_target.as_ref()), &event, &mut confirm, routes.mount)
                        });
                        if let Ok(prepared) = prepared {
                            self.publish_staged_writes(prepared.locals);
                            for action in prepared.actions {
                                let Some(action) = deliver(self, action, false) else { continue; };
                                if routes.program.source.native && live && event.transition_epoch.is_none()
                                    && matches!(&action, UiAction::Trigger { .. }) {
                                    routes.accepted_submit = Some(AcceptedSubmit {
                                        generation: event.handler,
                                        tx: event.tx,
                                        value_revision: self.value_revision(),
                                        privacy_generation: self.privacy_generation(),
                                    });
                                }
                                append(action, event.transition_epoch.map(|epoch| (event.source, epoch)));
                            }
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

    pub(super) fn claim_submit(
        &mut self,
        tree: &UiTree,
        node: NodeId,
        expected: AcceptedSubmit,
    ) -> bool {
        let Some(routes) = self.events.get_mut(&(tree.id(), node)) else {
            return false;
        };
        if routes.accepted_submit != Some(expected) {
            return false;
        }
        routes.accepted_submit = None;
        true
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
        (blocks, action_target): (&[Vec<Operation>], Option<&UiValue>),
        event: &AuthoredEvent,
        confirm: &mut impl FnMut(&AuthoredEvent, ActionId, &str) -> bool,
        mount: MountToken,
    ) -> Checked<Self> {
        if program.source.native {
            let mut captures = FxHashSet::default();
            for block in blocks {
                validate_public_effects(store, block, false, &mut captures)?;
            }
        }
        let mut locals = StagedWrites::default();
        let mut captures = SmallVec::<[_; 4]>::new();
        let mut hosts = StagedWrites::default();
        let mut actions = SmallVec::new();
        let mut host_writes = FxHashSet::default();
        let mut confirmations = SmallVec::<[_; 2]>::new();
        let max = program
            .sandbox
            .as_ref()
            .map_or(usize::MAX, |sandbox| sandbox.policy.limits.max_string_bytes);
        let limits = program
            .sandbox
            .as_ref()
            .map(|sandbox| sandbox.policy.limits);
        let mut count = 0;

        let mut top_level = blocks.iter().flatten();
        let mut branches = SmallVec::<[std::slice::Iter<'_, Operation>; 4]>::new();
        loop {
            let op = if let Some(branch) = branches.last_mut() {
                let Some(op) = branch.next() else {
                    branches.pop();
                    continue;
                };
                op
            } else if let Some(op) = top_level.next() {
                op
            } else {
                break;
            };
            count += 1;
            if let Some(limits) = limits {
                limits.check(SandboxLimit::EventOps, count, op.span())?;
            }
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
                        StagedEvalError::InvalidNativeOperand => invalid(
                            span,
                            crate::expr::EvalError::InvalidNativeOperand.to_string(),
                        )
                        .into(),
                        StagedEvalError::ListScanLimit => {
                            invalid(span, crate::expr::EvalError::ListScanLimit.to_string()).into()
                        }
                        StagedEvalError::Arithmetic(fault) => crate::store::eval_issue(
                            crate::expr::EvalError::Arithmetic(fault),
                            max,
                            span,
                        ),
                    })?;
                span.ensure(value.strings_fit(max), "event value exceeds string limit")?;
                Ok::<_, crate::ValidationIssue>(value)
            };
            match op {
                Operation::Payload {
                    path,
                    ty,
                    codec,
                    span,
                } => {
                    let value = event
                        .payload
                        .as_ref()
                        .and_then(|value| match codec {
                            Some(codec) if *value != UiValue::Null => codec.decode(value),
                            _ => Some(value.clone()),
                        })
                        .filter(|value| ty.accepts(value))
                        .ok_or_else(|| {
                            invalid(*span, "snapshot payload does not match its event type")
                        })?;
                    span.ensure(value.strings_fit(max), "event payload exceeds string limit")?;
                    locals.capture(*path, value);
                    captures.push(*path);
                }
                Operation::ForwardPayload {
                    path,
                    ty,
                    value,
                    span,
                } => {
                    let value = evaluate(value, *span)?;
                    span.ensure(
                        ty.accepts(&value),
                        "forwarded payload does not match its event type",
                    )?;
                    if let Some(path) = *path {
                        locals.capture(path, value);
                        captures.push(path);
                    }
                }
                Operation::Let { path, value, span } => {
                    let value = evaluate(value, *span)?;
                    locals.capture(*path, value);
                    captures.push(*path);
                }
                Operation::Set {
                    target,
                    value,
                    span,
                    host_intent,
                } => {
                    let span = *span;
                    let value = evaluate(value, span)?;
                    let path = target.base;
                    let (base, origin) = access(store, program, path, true, span)?;
                    if let Some(host_intent) = host_intent {
                        span.ensure(
                            if *host_intent {
                                origin == PathOrigin::Host
                            } else {
                                origin == PathOrigin::Local
                            },
                            "set requires a UI-local route and write_intent requires a host route",
                        )?;
                    }
                    let rejected = |_| invalid(span, "event target rejects the value");
                    if origin == PathOrigin::Host {
                        store
                            .stage_event_write(&mut hosts, *target, value.clone())
                            .map_err(rejected)?;
                        host_writes.insert(base);
                        actions.push(UiAction::SetPath {
                            source: event.origin,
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
                Operation::Emit {
                    action,
                    arg,
                    payload_type,
                    span,
                } => {
                    let span = *span;
                    let value = evaluate(action, span)?;
                    span.ensure(
                        action_target.is_none_or(|target| *target == value),
                        "event action route changed after arming",
                    )?;
                    if value == UiValue::Null || value.as_str() == Some("") {
                        continue;
                    }
                    let payload = arg.as_ref().map(|arg| evaluate(arg, span)).transpose()?;
                    if let Some(ty) = payload_type {
                        span.ensure(
                            payload.as_ref().is_some_and(|payload| ty.accepts(payload)),
                            "action payload does not match its linked type",
                        )?;
                    }
                    if let Some(signature) = value
                        .as_str()
                        .and_then(|name| program.native_action_signatures.get(name))
                    {
                        span.ensure(
                            signature.accepts(payload.as_ref()),
                            "action payload does not match its signature",
                        )?;
                    }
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
                            source: event.origin,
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
                Operation::If {
                    test,
                    yes,
                    no,
                    span,
                } => {
                    let UiValue::Bool(condition) = evaluate(test, *span)? else {
                        return Err(invalid(*span, "event condition must be a boolean").into());
                    };
                    branches.push(if condition { yes.iter() } else { no.iter() });
                }
            }
        }
        locals.discard_captures(&captures);
        blocks
            .iter()
            .flatten()
            .next()
            .map_or_else(SourceSpan::default, Operation::span)
            .ensure(
                actions.iter().all(|action| tree.accepts_action(action)),
                "event output is unavailable",
            )?;
        for (action, prompt, span) in confirmations {
            span.ensure(confirm(event, action, &prompt), "event action was declined")?;
        }
        Ok(Self { locals, actions })
    }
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
            && store.privacy(path) != Some(PathPrivacy::Secret)
            && (!program.source.native || !store.is_diagnostic_redacted(path)),
        "event path is private",
    )?;
    if let Some(sandbox) = &program.sandbox
        && let Some(name) = store.resolve_path(base)
    {
        sandbox.access(store, name, origin, write, span)?;
    }
    Ok((base, origin))
}
