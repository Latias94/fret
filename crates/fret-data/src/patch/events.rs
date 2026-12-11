use std::sync::{Arc, Weak};

use fret_core::{
    ActionId, AuthoredEvent, EditMode, EditPhase, EventKind, NodeId, TransactionId, TreeId,
    UiAction, UiTree, UiValue,
    input::{AuthoredActionStamp, AuthoredEventInput, AuthoredInputRoute, EditReceiptDependency},
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{
    CompiledModule,
    submit::{SubmitPermit, SubmitReceiptError, SubmitStamp},
};
use crate::expr::{CompiledExpr, PathAccess, TypedPattern};
use crate::frame::{
    AuthoredEdit, ConfirmationRequest, EditSettlement, PublishedAction, SettlementOutcome,
};
use crate::lowering::types::LinkedType;
use crate::runtime::mount::events::BundleEventRoute;
use crate::sandbox::{Checked, SandboxLimit};
use crate::store::{DataStore, MountToken, StagedEvalError, StagedWrites, next_id};
use crate::{BlueprintEntry, BlueprintNode, PathId, PathOrigin, PathPrivacy, SourceSpan};
use crate::{
    action_wire::PayloadKind,
    blueprint::{Parsed, PropExpr, SpanCheck, invalid},
};

/// The route selected for an event on a live mounted node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventRoute {
    /// A named authored event route identified by its linked handle.
    Authored(u64),
}

impl EventRoute {
    /// Submits the event to the matching authored routes for this mounted node.
    pub fn dispatch(
        self,
        tree: &mut UiTree,
        owner: NodeId,
        origin: NodeId,
        kind: &EventKind,
        input: AuthoredEventInput,
    ) -> bool {
        match self {
            Self::Authored(generation) => {
                tree.queue_scoped_authored_event(owner, origin, kind, generation, input)
            }
        }
    }

    /// Queues an authored route whose handler reads the settled result of an editor commit.
    #[doc(hidden)]
    pub fn dispatch_after_edit(
        self,
        tree: &mut UiTree,
        owner: NodeId,
        origin: NodeId,
        kind: &EventKind,
        input: AuthoredEventInput,
        receipt: EditReceiptDependency,
    ) -> bool {
        match self {
            Self::Authored(generation) => tree.queue_scoped_authored_event_after_edit(
                owner, origin, kind, generation, input, receipt,
            ),
        }
    }

    /// Queues an authored edit with the controller transaction and the original skin payload.
    pub fn dispatch_edit(
        self,
        tree: &mut UiTree,
        owner: NodeId,
        origin: NodeId,
        kind: &EventKind,
        input: AuthoredEventInput,
        edit: AuthoredEdit,
    ) -> bool {
        if input.tx != edit.tx {
            return false;
        }
        let proposal = input.edit_proposal(edit.phase, edit.mode, edit.reason);
        self.dispatch_proposal(tree, owner, origin, kind, input, proposal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::patch::{
        CustomTagSpec, MountOptions,
        test_support::{BlueprintFixture, annotation, arg, node, prop, template},
    };
    use fret_core::{ChangeReason, ChangeSource, SeatId};

    #[test]
    fn authored_edits_keep_the_skin_record_and_share_the_intent_transaction() {
        let tag = CustomTagSpec::new("axis_edit", &[]).with_value_events(&[("change", "Sample")]);
        let fixture = BlueprintFixture::default();
        let sample = node(
            "@struct",
            [arg("Sample")],
            [
                node("@member", [arg("channel"), prop("@type", "Int")], []),
                node("@member", [arg("value"), prop("@type", "Number")], []),
            ],
        );
        let emit = fixture.typed(
            node(
                "emit",
                [
                    annotation(arg("changed"), "@emit-bare"),
                    fixture.read("arg", "sample"),
                ],
                [],
            ),
            "Sample",
        );
        let write = node(
            "write-intent",
            [
                fixture.target("host_value"),
                fixture.expression(None, fixture.path("sample").project("value")),
            ],
            [],
        );
        let handler = fixture.typed(
            node(
                "on",
                [arg("change"), prop("@event-binder", "sample")],
                [write, emit],
            ),
            "Sample",
        );
        let action = fixture.typed(node("action", [arg("changed")], []), "Sample");
        let program = fixture
            .finish([
                sample,
                node("extern", [arg("host_value"), arg("float")], []),
                action,
                template(
                    "Main",
                    [node("axis_edit", [prop("key", "editor")], [handler])],
                ),
            ])
            .compile(&[tag])
            .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let path = store.path("host_value");
        assert!(store.set(path, UiValue::F64(10.0)));
        let mut mount = program
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let node = tree.find_by_key(mount.root(), "editor").unwrap();
        let event = EventKind::named("change");
        let route = mount.event_route(&tree, node, &event).unwrap();
        let payload = UiValue::from(std::collections::BTreeMap::from([
            ("channel".into(), UiValue::I64(2)),
            ("value".into(), UiValue::F64(13.5)),
        ]));
        let tx = TransactionId::allocate();
        let surface = tree.surface_origin(mount.root());
        for phase in [
            EditPhase::Begin,
            EditPhase::Live,
            EditPhase::Commit,
            EditPhase::Cancel,
        ] {
            let edit = AuthoredEdit {
                mode: EditMode::RelativeDelta(3.5),
                phase,
                reason: ChangeReason::Drag,
                tx,
            };
            assert!(route.dispatch_edit(
                &mut tree,
                node,
                node,
                &event,
                AuthoredEventInput {
                    source_kind: ChangeSource::Mouse,
                    seat: SeatId::PRIMARY,
                    surface,
                    tx,
                    point: None,
                    command_context: None,
                    payload: Some(payload.clone()),
                },
                edit.clone()
            ));
            let actions = store
                .publish_frame(&mut tree, [&mut mount])
                .unwrap()
                .actions;
            let [intent, trigger] = actions.as_slice() else {
                panic!("expected an intent and trigger, got {actions:?}")
            };
            assert_eq!(intent.edit.as_ref(), Some(&edit));
            assert_eq!(trigger.edit.as_ref(), Some(&edit));
            assert!(matches!(intent.action, UiAction::SetPath {
                path: target, mode: EditMode::RelativeDelta(3.5), phase: actual, reason: ChangeReason::Drag, tx: id, ..
            } if target == path && actual == phase && id == tx));
            assert!(
                matches!(&trigger.action, UiAction::Trigger { payload: Some(value), tx: id, .. } if value == &payload && *id == tx)
            );
            assert_eq!(store.get(path), Some(&UiValue::F64(10.0)));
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

    pub(super) fn append_checked(
        handlers: &mut Vec<Self>,
        event: EventKind,
        ops: Vec<Operation>,
        span: SourceSpan,
    ) -> Checked<()> {
        span.ensure(
            !handlers.iter().any(|handler| handler.event == event),
            "duplicate event writer",
        )?;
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
            Operation::Let {
                path: Some(path),
                value,
                ..
            }
            | Operation::ForwardPayload {
                bindings: Some(PayloadBindings::Positional(path)),
                value,
                ..
            } => {
                if private_control || private(value) {
                    captures.insert(*path);
                }
            }
            Operation::ForwardPayload {
                bindings: Some(PayloadBindings::Fields(fields)),
                value,
                ..
            } => {
                if private_control || private(value) {
                    captures.extend(fields.iter().map(|(_, path)| *path));
                }
            }
            Operation::If { test, yes, no, .. } => {
                let private_control = private_control || private(test);
                validate_public_effects(store, yes, private_control, captures)?;
                validate_public_effects(store, no, private_control, captures)?;
            }
            Operation::Match { tests, arms, .. } => {
                let private_control = private_control || tests.iter().any(private);
                for arm in arms {
                    if private_control {
                        captures.extend(arm.captures.iter().copied());
                    }
                    validate_public_effects(store, &arm.operations, private_control, captures)?;
                }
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
                action,
                payload,
                span,
                ..
            } => span.ensure(
                !private_control && !private(action) && !payload.expression().is_some_and(private),
                "secret expression cannot control a public action",
            )?,
            Operation::Payload { .. }
            | Operation::ForwardPayload { bindings: None, .. }
            | Operation::Let { path: None, .. } => {}
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
pub(super) enum Operation {
    Payload {
        bindings: Option<PayloadBindings>,
        ty: LinkedType,
        codec: Option<crate::action_wire::WireCodec>,
        span: SourceSpan,
    },
    ForwardPayload {
        bindings: Option<PayloadBindings>,
        ty: LinkedType,
        value: CompiledExpr,
        span: SourceSpan,
    },
    Let {
        path: Option<PathId>,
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
        dynamic: bool,
        payload: EmitPayload,
        payload_type: Option<LinkedType>,
        span: SourceSpan,
    },
    If {
        test: CompiledExpr,
        yes: Vec<Self>,
        no: Vec<Self>,
        span: SourceSpan,
    },
    Match {
        tests: Box<[CompiledExpr]>,
        arms: Box<[MatchArm]>,
        span: SourceSpan,
    },
}

#[derive(Debug, PartialEq)]
pub(super) enum EmitPayload {
    Absent,
    Positional(Box<CompiledExpr>),
    NamedFields(Box<CompiledExpr>),
}

impl EmitPayload {
    pub(super) fn into_expression(self) -> Option<CompiledExpr> {
        match self {
            Self::Absent => None,
            Self::Positional(value) | Self::NamedFields(value) => Some(*value),
        }
    }

    fn expression(&self) -> Option<&CompiledExpr> {
        match self {
            Self::Absent => None,
            Self::Positional(value) | Self::NamedFields(value) => Some(value),
        }
    }

    fn kind(&self) -> PayloadKind {
        match self {
            Self::Absent => PayloadKind::Absent,
            Self::Positional(_) => PayloadKind::Value,
            Self::NamedFields(_) => PayloadKind::Fields,
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum PayloadBindings {
    Positional(PathId),
    Fields(Box<[(SmolStr, PathId)]>),
}

impl PayloadBindings {
    pub(super) fn contains(&self, path: PathId) -> bool {
        match self {
            Self::Positional(binding) => *binding == path,
            Self::Fields(fields) => fields.iter().any(|(_, binding)| *binding == path),
        }
    }

    fn capture(
        &self,
        value: &UiValue,
        locals: &mut StagedWrites,
        captures: &mut SmallVec<[PathId; 4]>,
        span: SourceSpan,
    ) -> Checked<()> {
        match self {
            Self::Positional(path) => {
                locals.capture(*path, value.clone());
                captures.push(*path);
            }
            Self::Fields(fields) => {
                let object = value
                    .as_object()
                    .ok_or_else(|| invalid(span, "expected a named event payload"))?;
                for (field, path) in fields {
                    let value = object.get(field.as_str()).ok_or_else(|| {
                        invalid(span, format!("event payload is missing field `{field}`"))
                    })?;
                    locals.capture(*path, value.clone());
                    captures.push(*path);
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct MatchArm {
    pub pattern: TypedPattern,
    pub captures: Box<[PathId]>,
    pub operations: Vec<Operation>,
}

pub(super) fn target(node: &BlueprintNode) -> Parsed<BlueprintEntry> {
    let entry = node.require_arg(0)?;
    let name = entry.require_text("expected a writable path")?;
    Ok(BlueprintEntry {
        name: Some("bind:value".into()),
        value: PropExpr::WriteTarget(name.into()),
        annotation: None,
        span: entry.span,
    })
}

#[derive(Debug)]
pub(crate) struct RegisteredEvents {
    pub mount: MountToken,
    program: Option<Arc<CompiledModule>>,
    handlers: Vec<(u64, Arc<Handler>)>,
    bundle_routes: Vec<(u64, Arc<BundleEventRoute>)>,
    retired_epoch: Option<u64>,
    submit_permits: Vec<Weak<SubmitPermit>>,
}

fn publish_bundle_event_handlers(
    tree: &mut UiTree,
    node: NodeId,
    lifetime: &Arc<()>,
    routes: &[(u64, Arc<BundleEventRoute>)],
    input: Option<AuthoredInputRoute>,
) {
    let ids: SmallVec<[_; 1]> = routes
        .iter()
        .map(|(generation, route)| (route.kind().clone(), *generation))
        .collect();
    let input = input
        .into_iter()
        .flat_map(|route| {
            ids.iter()
                .map(move |(_, generation)| (*generation, route.clone()))
        })
        .collect();
    tree.set_scoped_authored_event_handlers(node, &ids, Arc::downgrade(lifetime), input);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RouteInstall {
    Update,
    Restyle,
    Reset,
}

impl RegisteredEvents {
    pub(super) fn retain_for_completion(&mut self, epoch: u64) {
        self.retired_epoch = Some(epoch);
    }
}

impl Operation {
    fn delivers(&self) -> bool {
        match self {
            Self::Set { .. } => true,
            Self::Emit { action, .. } => action
                .constant()
                .is_none_or(|value| *value != UiValue::Null && value.as_str() != Some("")),
            Self::If { test, yes, no, .. } => match test.constant().and_then(UiValue::as_bool) {
                Some(true) => yes.iter().any(Self::delivers),
                Some(false) => no.iter().any(Self::delivers),
                None => yes.iter().chain(no).any(Self::delivers),
            },
            Self::Match { tests, arms, .. } => {
                let constants = tests
                    .iter()
                    .map(|test| test.constant().cloned())
                    .collect::<Option<SmallVec<[UiValue; 8]>>>();
                let delivers = |arm: &MatchArm| arm.operations.iter().any(Self::delivers);
                if let Some(values) = constants {
                    arms.iter()
                        .find(|arm| arm.pattern.select_product(&values).is_some())
                        .is_some_and(delivers)
                } else {
                    arms.iter().any(delivers)
                }
            }
            _ => false,
        }
    }

    fn span(&self) -> SourceSpan {
        match self {
            Self::Payload { span, .. }
            | Self::ForwardPayload { span, .. }
            | Self::Let { span, .. }
            | Self::Set { span, .. }
            | Self::Emit { span, .. }
            | Self::If { span, .. }
            | Self::Match { span, .. } => *span,
        }
    }

    fn visit_reads<'a>(&'a self, reads: &mut SmallVec<[&'a CompiledExpr; 8]>) {
        match self {
            Self::Payload { .. } => (),
            Self::Set { value, .. }
            | Self::Let { value, .. }
            | Self::ForwardPayload { value, .. } => reads.push(value),
            Self::Emit {
                action, payload, ..
            } => {
                reads.push(action);
                reads.extend(payload.expression());
            }
            Self::If { test, yes, no, .. } => {
                reads.push(test);
                for op in yes.iter().chain(no) {
                    op.visit_reads(reads);
                }
            }
            Self::Match { tests, arms, .. } => {
                reads.extend(tests.iter());
                for op in arms.iter().flat_map(|arm| &arm.operations) {
                    op.visit_reads(reads);
                }
            }
        }
    }
}

impl PublishedAction {
    fn new(tree: &UiTree, action: UiAction, stamp: Option<AuthoredActionStamp>) -> Self {
        let edit = stamp.as_ref().and_then(|stamp| stamp.edit.as_ref());
        let source = match action {
            UiAction::SetPath { source, .. }
            | UiAction::Trigger { source, .. }
            | UiAction::DragEnd { source, .. } => Some(source),
            UiAction::DragDrop { source, .. } => source,
            _ => None,
        };
        let target_node = match action {
            UiAction::DragDrop { target, .. } | UiAction::ExternalFileDrop { target, .. } => {
                Some(target)
            }
            _ => None,
        };
        let surface_node = match action {
            UiAction::SetPath { surface, .. }
            | UiAction::Trigger { surface, .. }
            | UiAction::DragDrop { surface, .. }
            | UiAction::DragEnd { surface, .. }
            | UiAction::ExternalFileDrop { surface, .. }
                if surface.tree == tree.id() =>
            {
                Some(surface.root)
            }
            _ => None,
        };
        let target = target_node.and_then(|id| tree.occupant_id(id));
        let surface = stamp
            .as_ref()
            .and_then(|stamp| stamp.surface_occupant)
            .or_else(|| surface_node.and_then(|id| tree.occupant_id(id)));
        let occupant = stamp
            .as_ref()
            .and_then(|stamp| stamp.occupant)
            .or_else(|| source.and_then(|id| tree.occupant_id(id)));
        let missing_occupant = source.is_some() && occupant.is_none()
            || target_node.is_some() && target.is_none()
            || surface_node.is_some() && surface.is_none();
        Self {
            action,
            edit: edit.map(AuthoredEdit::from),
            writer: edit.and_then(|edit| edit.writer),
            occupant,
            stamp,
            target,
            surface,
            missing_occupant,
        }
    }

    fn tx(&self) -> Option<TransactionId> {
        match self.action {
            UiAction::SetPath { tx, .. } | UiAction::Trigger { tx, .. } => Some(tx),
            _ => None,
        }
    }

    pub(crate) fn is_live(&self, tree: &UiTree) -> bool {
        !self.missing_occupant
            && self.stamp.as_ref().is_none_or(|stamp| {
                stamp.occupants_are_current(tree)
                    && stamp.transition_epoch.is_none_or(|epoch| {
                        tree.kind(stamp.node).is_none()
                            || tree.transition_epoch(stamp.node) == Some(epoch)
                    })
            })
            && self.occupant.is_none_or(|occupant| {
                occupant.is_live_in(tree)
                    || self
                        .stamp
                        .as_ref()
                        .is_some_and(|stamp| stamp.transition_epoch.is_some())
            })
            && self.target.is_none_or(|occupant| occupant.is_live_in(tree))
            && self
                .surface
                .is_none_or(|occupant| occupant.is_live_in(tree))
            && match self.action {
                UiAction::DragEnd { destination, .. } if destination.surface.tree == tree.id() => {
                    destination.is_valid_in(tree)
                }
                _ => true,
            }
    }

    fn cancel(mut self) -> Self {
        let action_mode = match &self.action {
            UiAction::SetPath { mode, .. } => Some(mode),
            _ => None,
        };
        let mode = match self.edit.as_ref().map(|edit| &edit.mode).or(action_mode) {
            Some(EditMode::RelativeDelta(_)) => EditMode::RelativeDelta(0.0),
            Some(EditMode::ScaleRatio(_)) => EditMode::ScaleRatio(1.0),
            _ => EditMode::Absolute(UiValue::Null),
        };
        if let UiAction::SetPath {
            phase,
            mode: action_mode,
            reason,
            ..
        } = &mut self.action
        {
            *phase = EditPhase::Cancel;
            *action_mode = mode.clone();
            *reason = fret_core::ChangeReason::CaptureLost;
        }
        if let Some(edit) = &mut self.edit {
            edit.phase = EditPhase::Cancel;
            edit.mode = mode;
            edit.reason = fret_core::ChangeReason::CaptureLost;
        }
        self.stamp = None;
        self
    }

    fn cancel_with(self, terminal: Option<&Self>) -> Self {
        let mut cancel = self.cancel();
        if let Some(terminal) = terminal {
            cancel.action = terminal.action.clone();
            if let Some(edit) = &terminal.edit {
                cancel.edit = Some(edit.clone());
            } else if let (Some(edit), UiAction::SetPath { mode, reason, .. }) =
                (&mut cancel.edit, &cancel.action)
            {
                edit.mode = mode.clone();
                edit.reason = *reason;
            }
        }
        cancel
    }

    fn cancels(&self, begin: &Self) -> bool {
        match (&self.action, &begin.action) {
            (
                UiAction::SetPath {
                    source,
                    path,
                    channel,
                    tx,
                    phase: EditPhase::Cancel,
                    ..
                },
                UiAction::SetPath {
                    source: owner,
                    path: address,
                    channel: axis,
                    tx: transaction,
                    ..
                },
            ) => (source, path, channel, tx) == (owner, address, axis, transaction),
            (
                UiAction::Trigger {
                    source, action, tx, ..
                },
                UiAction::Trigger {
                    source: owner,
                    action: route,
                    tx: transaction,
                    ..
                },
            ) => {
                self.edit_phase() == Some(EditPhase::Cancel)
                    && (source, action, tx) == (owner, route, transaction)
            }
            _ => false,
        }
    }
}

#[derive(Default)]
pub(crate) struct StagedActions {
    pub(crate) actions: Vec<PublishedAction>,
    pub(crate) confirmations: Vec<ConfirmationRequest>,
    pub(crate) settlements: Vec<EditSettlement>,
    settlement_stamps: SmallVec<[(usize, AuthoredActionStamp); 4]>,
    submits: Vec<(
        Arc<SubmitPermit>,
        TransactionId,
        SubmitStamp,
        AuthoredActionStamp,
    )>,
    retired: SmallVec<[((TreeId, NodeId), u64); 2]>,
    pub(crate) consumed: (usize, usize),
}

impl StagedActions {
    pub(crate) fn append(&mut self, mut next: Self) {
        let settlement_offset = self.settlements.len();
        self.settlement_stamps.extend(
            next.settlement_stamps
                .into_iter()
                .map(|(index, stamp)| (index + settlement_offset, stamp)),
        );
        self.actions.append(&mut next.actions);
        self.confirmations.append(&mut next.confirmations);
        self.settlements.append(&mut next.settlements);
        self.submits.append(&mut next.submits);
        self.retired.extend(next.retired);
    }

    pub(crate) fn has_output(&self) -> bool {
        !self.actions.is_empty() || !self.confirmations.is_empty()
    }

    fn push_settlement(&mut self, settlement: EditSettlement, stamp: Option<&AuthoredActionStamp>) {
        if let Some(stamp) = stamp {
            self.settlement_stamps
                .push((self.settlements.len(), stamp.clone()));
        }
        self.settlements.push(settlement);
    }

    pub(crate) fn retire_settlements(&mut self, tree: &UiTree) {
        for settlement in &mut self.settlements {
            if !settlement.occupant.is_live_in(tree) {
                settlement.outcome = SettlementOutcome::Retired;
            }
        }
        for (index, stamp) in &self.settlement_stamps {
            if !stamp.occupants_are_current(tree) {
                self.settlements[*index].outcome = SettlementOutcome::Retired;
            }
        }
    }
}

type LocalProposal<'a> = (&'a UiAction, &'a AuthoredActionStamp);

#[derive(Default)]
struct LocalEditGroup<'a> {
    proposals: SmallVec<[LocalProposal<'a>; 4]>,
    cancelled_peer: bool,
}

fn local_edit_groups<'a>(
    actions: &'a [UiAction],
    stamps: &'a [AuthoredActionStamp],
) -> FxHashMap<TransactionId, LocalEditGroup<'a>> {
    use EditPhase::{Cancel, Commit};
    let proposals = || {
        stamps
            .iter()
            .filter(|stamp| DataStore::is_mounted_local_proposal(stamp))
            .filter_map(|stamp| Some((actions.get(stamp.offset)?, stamp)))
    };
    let mut commits = proposals().filter_map(|(action, _)| match *action {
        UiAction::SetPath {
            tx,
            source,
            phase: Commit,
            ..
        } => Some((tx, source)),
        _ => None,
    });
    let Some((first_tx, first_source)) = commits.next() else {
        return FxHashMap::default();
    };
    let cancels = || {
        actions.iter().filter_map(|action| match *action {
            UiAction::SetPath {
                tx,
                source,
                phase: Cancel,
                ..
            } => Some((tx, source)),
            _ => None,
        })
    };
    if commits.next().is_none()
        && !cancels().any(|(tx, source)| tx == first_tx && source != first_source)
    {
        return FxHashMap::default();
    }
    let mut groups = FxHashMap::<_, LocalEditGroup<'_>>::default();
    for (action, stamp) in proposals() {
        if let UiAction::SetPath { tx, .. } = action {
            groups
                .entry(*tx)
                .or_default()
                .proposals
                .push((action, stamp));
        }
    }
    // Core retains a Cancel when a queued session Commit loses its occupant. That
    // Cancel can shed its stamp while its surviving peer still has a typed Commit.
    for (tx, source) in cancels() {
        if let Some(group) = groups.get_mut(&tx)
            && group.proposals.iter().any(|(action, stamp)| {
                stamp.node != source && matches!(action, UiAction::SetPath { phase: Commit, .. })
            })
        {
            group.cancelled_peer = true;
        }
    }
    groups.retain(|_, group| {
        let mut commits = group.proposals.iter().filter_map(|(action, stamp)| {
            matches!(action, UiAction::SetPath { phase: Commit, .. }).then_some(stamp.node)
        });
        commits
            .next()
            .is_some_and(|first| group.cancelled_peer || commits.any(|node| node != first))
    });
    groups
}

impl DataStore {
    pub(super) fn install_events(
        &mut self,
        tree: &mut UiTree,
        node: NodeId,
        (mount, lifetime): (MountToken, &Arc<()>),
        program: &Arc<CompiledModule>,
        handlers: Option<Box<[Handler]>>,
        mode: RouteInstall,
    ) -> bool {
        let key = (tree.id(), node);
        let Some(handlers) = handlers else {
            return self.retire_node_events(tree, node);
        };
        if mode != RouteInstall::Reset
            && let Some(previous) = self.events.get_mut(&key)
        {
            let existing = || {
                previous
                    .handlers
                    .iter()
                    .map(|(_, handler)| handler.as_ref())
            };
            if previous
                .program
                .as_ref()
                .is_some_and(|prior| Arc::ptr_eq(prior, program))
                && existing().eq(handlers.iter())
            {
                return false;
            }
            if mode == RouteInstall::Restyle
                && existing()
                    .map(|handler| (&handler.event, &handler.action_target))
                    .eq(handlers
                        .iter()
                        .map(|handler| (&handler.event, &handler.action_target)))
            {
                previous.program = Some(Arc::clone(program));
                for ((_, old), updated) in previous.handlers.iter_mut().zip(handlers) {
                    *old = Arc::new(updated);
                }
                return false;
            }
        }
        let handlers: Vec<_> = handlers
            .into_iter()
            .map(|handler| (next_id(), Arc::new(handler)))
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
                program: Some(program.clone()),
                handlers,
                bundle_routes: Vec::new(),
                retired_epoch: None,
                submit_permits: Vec::new(),
            },
        );
        true
    }

    pub(crate) fn bundle_route_fingerprints(
        &self,
        tree: fret_core::TreeId,
        node: NodeId,
    ) -> Option<SmallVec<[(EventKind, u64, u64); 2]>> {
        let events = self.events.get(&(tree, node))?;
        if events.bundle_routes.is_empty() || events.retired_epoch.is_some() {
            return None;
        }
        events
            .bundle_routes
            .iter()
            .map(|(id, route)| Some((route.kind().clone(), *id, route.route_fingerprint()?)))
            .collect()
    }

    pub(crate) fn install_bundle_events(
        &mut self,
        tree: &mut UiTree,
        node: NodeId,
        mount: MountToken,
        lifetime: &Arc<()>,
        routes: impl Iterator<Item = BundleEventRoute>,
        preserved: Option<&[(EventKind, u64, u64)]>,
    ) {
        let routes: Vec<_> = routes.collect();
        let reuse = preserved.filter(|prior| {
            prior.len() == routes.len()
                && prior.iter().zip(&routes).all(|((kind, _, fp), route)| {
                    kind == route.kind() && route.route_fingerprint() == Some(*fp)
                })
        });
        let bundle_routes: Vec<_> = if let Some(prior) = reuse {
            prior
                .iter()
                .zip(routes)
                .map(|((_, id, _), route)| (*id, Arc::new(route)))
                .collect()
        } else {
            routes
                .into_iter()
                .map(|route| (next_id(), Arc::new(route)))
                .collect()
        };
        publish_bundle_event_handlers(tree, node, lifetime, &bundle_routes, None);
        self.events.insert(
            (tree.id(), node),
            RegisteredEvents {
                mount,
                program: None,
                handlers: Vec::new(),
                bundle_routes,
                retired_epoch: None,
                submit_permits: Vec::new(),
            },
        );
    }

    pub(crate) fn renew_bundle_events(
        &mut self,
        tree: &mut UiTree,
        node: NodeId,
        lifetime: &Arc<()>,
        input: Option<AuthoredInputRoute>,
    ) {
        let Some(events) = self.events.get_mut(&(tree.id(), node)) else {
            return;
        };
        events.retired_epoch = None;
        events.submit_permits.clear();
        for (generation, _) in &mut events.bundle_routes {
            *generation = next_id();
        }
        publish_bundle_event_handlers(tree, node, lifetime, &events.bundle_routes, input);
    }

    pub(crate) fn retire_node_events(&mut self, tree: &mut UiTree, node: NodeId) -> bool {
        if self.events.remove(&(tree.id(), node)).is_none() {
            return false;
        }
        tree.set_authored_event_handlers(node, &[], Default::default());
        true
    }

    #[cfg(feature = "source")]
    pub(crate) fn bind_bundle_event_input(
        &self,
        tree: &mut UiTree,
        node: NodeId,
        input_mount: MountToken,
        role: Option<&str>,
        lifetime: &Arc<()>,
    ) {
        let Some(events) = self.events.get(&(tree.id(), node)) else {
            return;
        };
        let Some(route) = self.bundle_input_route(input_mount, role) else {
            return;
        };
        publish_bundle_event_handlers(tree, node, lifetime, &events.bundle_routes, Some(route));
    }

    pub(super) fn retain_exit_handlers(
        &mut self,
        tree: &mut UiTree,
        node: NodeId,
        lifetime: &Arc<()>,
    ) {
        if let Some(routes) = self.events.get_mut(&(tree.id(), node)) {
            routes.submit_permits.clear();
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

    pub(super) fn has_node_handlers(&self, tree: fret_core::TreeId, node: NodeId) -> bool {
        self.events
            .get(&(tree, node))
            .is_some_and(|routes| !(routes.handlers.is_empty() && routes.bundle_routes.is_empty()))
    }

    /// Whether a mounted event has a deliverable operation after template forwarding.
    pub fn has_deliverable_event(&self, tree: &UiTree, node: NodeId, event: &EventKind) -> bool {
        tree.authored_handler(node, event)
            .is_some_and(|generation| {
                self.events.get(&(tree.id(), node)).is_some_and(|routes| {
                    routes
                        .bundle_routes
                        .iter()
                        .any(|(id, route)| *id == generation && route.delivers())
                        || routes.handlers.iter().any(|(id, handler)| {
                            *id == generation
                                && handler.blocks.iter().flatten().any(Operation::delivers)
                        })
                })
            })
    }

    /// Compatibility adapter for callers that inspect the Core action queue.
    /// Confirmations are delivered after publication and approved for the next publication.
    /// Prefer [`Self::publish_frame`].
    pub fn resolve_authored_events(
        &mut self,
        tree: &mut UiTree,
        mut confirm: impl FnMut(&AuthoredEvent, ActionId, &str) -> bool,
    ) {
        let Ok(batch) = self.publish_frame(tree, []) else {
            return;
        };
        for request in batch.confirmations {
            let accepted = request
                .actions()
                .iter()
                .all(|(action, prompt)| confirm(request.event(), *action, prompt));
            self.resolve_confirmation(tree, request, accepted);
        }
        tree.resolve_action_queue_with_provenance(|tree, actions, stamps| {
            let mut queued_actions = Vec::with_capacity(batch.actions.len() + actions.len());
            let mut queued_stamps = SmallVec::new();
            for resolved in batch.actions {
                if resolved.edit_phase() == Some(EditPhase::Begin)
                    && let Some(tx) = resolved.tx()
                {
                    self.published_begins.remove(&(tree.id(), tx));
                }
                if let Some(mut stamp) = resolved.stamp {
                    stamp.offset = queued_actions.len();
                    queued_stamps.push(stamp);
                }
                queued_actions.push(resolved.action);
            }
            queued_stamps.extend(stamps.into_iter().map(|mut stamp| {
                stamp.offset += queued_actions.len();
                stamp
            }));
            queued_actions.extend(actions);
            (queued_actions, queued_stamps)
        });
    }

    pub(crate) fn stage_frame_actions(&mut self, tree: &UiTree, refresh: bool) -> StagedActions {
        let (events, stamps) = tree.queued_authored_input();
        let actions = tree.pending_actions();
        self.resolve_queued(tree, events, actions, stamps, refresh)
    }

    /// Queues an approved request for the next publication. Its original route, occupants and
    /// confirmation requirements are checked again against that publication's inputs.
    pub fn approve_confirmation(&mut self, tree: &UiTree, request: ConfirmationRequest) -> bool {
        self.resolve_confirmation(tree, request, true)
    }

    /// Records a host confirmation decision for the next atomic publication.
    pub fn resolve_confirmation(
        &mut self,
        tree: &UiTree,
        request: ConfirmationRequest,
        accepted: bool,
    ) -> bool {
        if !request.event.input_is_current(tree)
            || self.confirmation_decisions.iter().any(|(pending, _)| {
                pending.event.source_occupant() == request.event.source_occupant()
                    && pending.event.tx == request.event.tx
                    && pending.event.handler == request.event.handler
            })
        {
            return false;
        }
        self.confirmation_decisions.push((request, accepted));
        true
    }

    pub(crate) fn finish_frame_actions(
        &mut self,
        tree: &mut UiTree,
        mut staged: StagedActions,
    ) -> (
        Vec<PublishedAction>,
        Vec<ConfirmationRequest>,
        Vec<crate::frame::EditSettlement>,
    ) {
        use crate::frame::SettlementOutcome::Retired;
        staged.retire_settlements(tree);
        self.accept_event_effects(tree, &staged);
        self.confirmation_decisions
            .retain(|(request, _)| request.event.source_occupant().tree != tree.id());
        let mut stale = FxHashSet::default();
        for action in &staged.actions {
            if action.edit_phase() != Some(EditPhase::Cancel)
                && !action.is_live(tree)
                && let Some(tx) = action.tx()
            {
                stale.insert(tx);
            }
        }
        let input_stamps = tree.queued_authored_input().1;
        let phase_b_cancels: SmallVec<[_; 4]> = tree
            .pending_actions()
            .iter()
            .enumerate()
            .filter_map(|(offset, action)| {
                let UiAction::SetPath {
                    tx,
                    phase: EditPhase::Cancel,
                    ..
                } = action
                else {
                    return None;
                };
                self.published_begins
                    .contains_key(&(tree.id(), *tx))
                    .then(|| {
                        let stamp = input_stamps
                            .binary_search_by_key(&offset, |stamp| stamp.offset)
                            .ok()
                            .map(|index| input_stamps[index].clone());
                        PublishedAction::new(tree, action.clone(), stamp)
                    })
            })
            .collect();
        let cancelled_in_phase_b = |tx| phase_b_cancels.iter().any(|item| item.tx() == Some(tx));
        if !phase_b_cancels.is_empty() {
            tree.retain_actions(|action| {
                !matches!(action, UiAction::SetPath {
                tx, phase: EditPhase::Cancel, ..
            } if cancelled_in_phase_b(*tx))
            });
        }
        let rejected = |tx| {
            staged.settlements.iter().any(|receipt| {
                receipt.tx == tx
                    && !matches!(
                        receipt.outcome,
                        crate::frame::SettlementOutcome::Applied { .. }
                    )
            })
        };
        let mut actions = Vec::new();
        let mut cancelled = FxHashSet::default();
        self.published_begins.retain(|&(id, tx), begins| {
            if id != tree.id() {
                return true;
            }
            if stale.contains(&tx) || begins.iter().any(|action| !action.is_live(tree)) {
                stale.insert(tx);
            }
            if stale.contains(&tx) || cancelled_in_phase_b(tx) || rejected(tx) {
                cancelled.insert(tx);
                actions.extend(begins.drain(..).map(|begin| {
                    let terminal = staged
                        .actions
                        .iter()
                        .chain(&phase_b_cancels)
                        .find(|action| action.cancels(&begin));
                    begin.cancel_with(terminal)
                }));
                return false;
            }
            true
        });
        let mut terminals = SmallVec::<[_; 4]>::new();
        for action in staged.actions {
            if !action.is_deliverable_in(tree)
                || action.tx().is_some_and(|tx| {
                    cancelled.contains(&tx)
                        || action.edit_phase() != Some(EditPhase::Cancel)
                            && (stale.contains(&tx) || rejected(tx))
                })
            {
                continue;
            }
            if let Some(tx) = action.tx() {
                match action.edit_phase() {
                    Some(EditPhase::Begin) => self
                        .published_begins
                        .entry((tree.id(), tx))
                        .or_default()
                        .push(action.clone()),
                    Some(EditPhase::Commit | EditPhase::Cancel) => terminals.push(tx),
                    _ => {}
                }
            }
            actions.push(action);
        }
        for tx in terminals {
            self.published_begins.remove(&(tree.id(), tx));
        }
        let confirmations = staged
            .confirmations
            .into_iter()
            .filter(|request| request.event.input_is_current(tree))
            .collect();
        let mut settlements = staged.settlements;
        for settlement in &mut settlements {
            if !settlement.occupant.is_live_in(tree) || stale.contains(&settlement.tx) {
                settlement.outcome = Retired;
            }
        }
        (actions, confirmations, settlements)
    }

    fn accept_event_effects(&mut self, tree: &UiTree, staged: &StagedActions) {
        for (permit, tx, stamp, route) in &staged.submits {
            if route.occupants_are_current(tree) {
                permit.accept(*tx, *stamp);
            }
        }
        for &(key, epoch) in &staged.retired {
            if self
                .events
                .get(&key)
                .is_some_and(|routes| routes.retired_epoch == Some(epoch))
            {
                self.events.remove(&key);
            }
        }
    }

    fn resolve_queued(
        &mut self,
        tree: &UiTree,
        events: &[(usize, AuthoredEvent)],
        actions: &[UiAction],
        stamps: &[AuthoredActionStamp],
        refresh: bool,
    ) -> StagedActions {
        let mut staged = StagedActions::default();
        let (action_end, event_end) = if refresh {
            let Some(last) = stamps
                .iter()
                .rfind(|stamp| Self::is_mounted_local_proposal(stamp))
            else {
                return staged;
            };
            let end = last.offset + 1;
            (end, events.partition_point(|(offset, _)| *offset < end))
        } else {
            (actions.len(), events.len())
        };
        staged.consumed = (action_end, event_end);
        let groups = local_edit_groups(actions, stamps);
        let approved = if !refresh {
            self.confirmation_decisions
                .iter()
                .filter(|(request, _)| request.event.source_occupant().tree == tree.id())
                .cloned()
                .collect::<SmallVec<[_; 2]>>()
        } else {
            SmallVec::new()
        };
        for (request, accepted) in approved {
            if accepted {
                self.resolve_event(tree, &request.event, Some(&request), &mut staged);
            } else if let Some(edit) = request.event.edit_proposal()
                && edit.phase == EditPhase::Commit
            {
                staged.push_settlement(
                    EditSettlement {
                        tx: edit.tx,
                        occupant: request.event.source_occupant(),
                        outcome: SettlementOutcome::Rejected,
                    },
                    Some(&request.event.publication_stamp(0)),
                );
            }
        }
        let mut stamps = stamps.iter().peekable();
        let mut ordinary = actions[..action_end]
            .iter()
            .enumerate()
            .map(|(offset, action)| {
                let stamp = stamps.next_if(|stamp| stamp.offset == offset);
                (offset, action, stamp)
            })
            .peekable();
        for (offset, event) in &events[..event_end] {
            while let Some((_, action, stamp)) = ordinary.next_if(|(index, _, _)| index < offset) {
                self.resolve_ordinary_action(tree, (action, stamp), &groups, &mut staged);
            }
            self.resolve_event(tree, event, None, &mut staged);
        }
        for (_, action, stamp) in ordinary {
            self.resolve_ordinary_action(tree, (action, stamp), &groups, &mut staged);
        }
        staged
    }

    fn resolve_ordinary_action(
        &mut self,
        tree: &UiTree,
        (action, stamp): (&UiAction, Option<&AuthoredActionStamp>),
        groups: &FxHashMap<TransactionId, LocalEditGroup<'_>>,
        staged: &mut StagedActions,
    ) {
        if let Some(stamp) = stamp.filter(|stamp| Self::is_mounted_local_proposal(stamp))
            && let Some(group) = stamp.tx.and_then(|tx| groups.get(&tx))
        {
            if group
                .proposals
                .last()
                .is_some_and(|(_, last)| last.offset == stamp.offset)
            {
                // Authored handlers between members see the pre-edit selection.
                self.resolve_local_edit_group(tree, group, staged);
            }
            return;
        }
        self.resolve_action(tree, action.clone(), stamp.cloned(), staged);
    }

    fn resolve_local_edit_group(
        &mut self,
        tree: &UiTree,
        group: &LocalEditGroup<'_>,
        staged: &mut StagedActions,
    ) {
        use EditPhase::{Begin, Cancel, Commit, Live};
        use SettlementOutcome::{Applied, Rejected, Retired, Superseded};
        let actions: SmallVec<[_; 4]> = group
            .proposals
            .iter()
            .map(|&(action, stamp)| PublishedAction::new(tree, action.clone(), Some(stamp.clone())))
            .collect();
        let outcomes = if group.cancelled_peer || actions.iter().any(|action| !action.is_live(tree))
        {
            Err(Retired)
        } else {
            self.with_local_edit_checkpoint(|store| {
                let mut outcomes = SmallVec::<[_; 2]>::new();
                // Acquire both leases against the pre-edit values before either Commit.
                for phase in [Begin, Live, Commit] {
                    for action in actions
                        .iter()
                        .filter(|action| action.edit_phase() == Some(phase))
                    {
                        let (forwarded, outcome) = store.route_publication_action(
                            tree,
                            action,
                            action.stamp.as_ref().and_then(|stamp| stamp.edit.as_ref()),
                        );
                        if forwarded.is_some() {
                            return Err(Rejected);
                        }
                        match (phase, outcome) {
                            (_, Some(failure @ (Rejected | Retired | Superseded))) => {
                                return Err(failure);
                            }
                            (Commit, Some(applied @ Applied { .. })) => outcomes.push(applied),
                            (Commit, None) => return Err(Rejected),
                            _ => {}
                        }
                    }
                }
                Ok(outcomes)
            })
        };
        let mut applied = outcomes.as_deref().unwrap_or_default().iter().copied();
        for mut action in actions
            .into_iter()
            .filter(|action| matches!(action.edit_phase(), Some(Commit | Cancel)))
        {
            let (Some(tx), Some(occupant)) = (action.tx(), action.occupant) else {
                continue;
            };
            let stamp = action.stamp.take();
            let outcome = match &outcomes {
                Ok(_) => applied.next().expect("successful local group Commit"),
                Err(outcome) => {
                    // A Begin can predate this queue. Release only this member's own lease.
                    self.route_publication_action(
                        tree,
                        &action.cancel(),
                        stamp.as_ref().and_then(|stamp| stamp.edit.as_ref()),
                    );
                    *outcome
                }
            };
            staged.push_settlement(
                EditSettlement {
                    tx,
                    occupant,
                    outcome,
                },
                stamp.as_ref(),
            );
        }
    }

    fn resolve_action(
        &mut self,
        tree: &UiTree,
        action: UiAction,
        stamp: Option<AuthoredActionStamp>,
        staged: &mut StagedActions,
    ) {
        let mut action = PublishedAction::new(tree, action, stamp);
        if let UiAction::SetPath { path, .. } = &action.action
            && action.writer.is_none_or(|writer| {
                matches!(writer, fret_core::WriterAuthority::ControlledRequest)
            })
        {
            action.writer = Some(self.writer_authority(*path));
        }
        if let UiAction::SetPath { phase, .. } = &action.action {
            let valid_cancel = *phase == EditPhase::Cancel;
            if !valid_cancel && !action.is_live(tree) {
                return;
            }
            let (routed, outcome) = self.route_publication_action(
                tree,
                &action,
                action.stamp.as_ref().and_then(|stamp| stamp.edit.as_ref()),
            );
            if let Some(outcome) = outcome
                && let (Some(tx), Some(occupant)) = (action.tx(), action.occupant)
            {
                staged.push_settlement(
                    EditSettlement {
                        tx,
                        occupant,
                        outcome,
                    },
                    action.stamp.as_ref(),
                );
            }
            let Some(routed) = routed else {
                return;
            };
            action.action = routed;
        }
        staged.actions.push(action);
    }

    pub(crate) fn is_mounted_local_proposal(stamp: &AuthoredActionStamp) -> bool {
        stamp.edit.as_ref().is_some_and(|edit| {
            matches!(
                edit.writer,
                Some(fret_core::WriterAuthority::MountedLocalPath(_))
            )
        })
    }

    fn resolve_event(
        &mut self,
        tree: &UiTree,
        event: &AuthoredEvent,
        approved: Option<&ConfirmationRequest>,
        staged: &mut StagedActions,
    ) {
        let key = (tree.id(), event.source);
        let Some(routes) = self.events.get(&key) else {
            return;
        };
        let live = event.source_occupant().is_live_in(tree);
        let current = match event.transition_epoch {
            Some(epoch) if routes.retired_epoch == Some(epoch) => {
                staged.retired.push((key, epoch));
                true
            }
            Some(epoch) => live && tree.transition_epoch(event.source) == Some(epoch),
            None => live,
        };
        let edit = event.edit_proposal();
        if !current || !event.input_is_current(tree) {
            if let Some(edit) = edit.filter(|edit| edit.phase == EditPhase::Commit) {
                staged.push_settlement(
                    EditSettlement {
                        tx: edit.tx,
                        occupant: event.source_occupant(),
                        outcome: SettlementOutcome::Retired,
                    },
                    None,
                );
            }
            return;
        }
        if let Some(EditReceiptDependency { occupant, tx }) = event.edit_dependency() {
            let outcome = staged
                .settlements
                .iter()
                .rev()
                .find(|receipt| (receipt.occupant, receipt.tx) == (occupant, tx))
                .copied()
                .or_else(|| self.edit_settlement_for(occupant, tx));
            if !outcome
                .is_some_and(|receipt| matches!(receipt.outcome, SettlementOutcome::Applied { .. }))
            {
                return;
            }
        }
        let mount = routes.mount;
        let bundle_route = routes
            .bundle_routes
            .iter()
            .find(|(id, _)| *id == event.handler)
            .map(|(_, route)| Arc::clone(route));
        let prepared = if let Some(route) = &bundle_route {
            route.prepare(tree, self, event).map(|(locals, actions)| {
                let confirmations = self.bundle_action_confirmations(mount, &actions);
                Prepared {
                    locals,
                    actions,
                    confirmations,
                }
            })
        } else {
            let Some((_, handler)) = routes.handlers.iter().find(|(id, _)| *id == event.handler)
            else {
                return;
            };
            let Some(program) = routes.program.clone() else {
                return;
            };
            let handler = Arc::clone(handler);
            self.with_event_action_checkpoint(|store| {
                Prepared::evaluate(
                    store,
                    tree,
                    &program,
                    (&handler.blocks, handler.action_target.as_ref()),
                    event,
                    mount,
                )
            })
            .ok()
        };
        let first_action = staged.actions.len();
        let first_settlement = staged.settlements.len();
        let mut readback = None;
        if let Some(prepared) = prepared {
            if !prepared.confirmations.is_empty()
                && approved.is_none_or(|request| request.actions != prepared.confirmations)
            {
                staged.confirmations.push(ConfirmationRequest {
                    event: event.clone(),
                    actions: prepared.confirmations,
                });
                return;
            }
            // Continuous request events can expose their typed intent, but only Commit settles
            // the handler's UI-local state.
            if edit.is_none_or(|edit| edit.phase == EditPhase::Commit) {
                let changed_readback =
                    edit.and_then(|edit| edit.readback_prop)
                        .is_some_and(|prop| {
                            if let Some(route) = &bundle_route {
                                route.changes_request_readback(self, &prepared.locals, event, prop)
                            } else {
                                self.changes_request_readback(
                                    &prepared.locals,
                                    event.source,
                                    prop,
                                    (mount, tree, event.seat, event.surface.root),
                                )
                            }
                        });
                readback = self
                    .publish_staged_write_revisions(prepared.locals)
                    .filter(|_| changed_readback);
            }
            for action in prepared.actions {
                if live
                    && event.transition_epoch.is_none()
                    && matches!(action, UiAction::Trigger { .. })
                {
                    let stamp = event.publication_stamp(0);
                    for permit in self.events[&key]
                        .submit_permits
                        .iter()
                        .filter_map(Weak::upgrade)
                    {
                        if let Some(submit) =
                            permit.stamp_event(tree, self, event.handler, event.source)
                        {
                            staged
                                .submits
                                .push((permit, event.tx, submit, stamp.clone()));
                        }
                    }
                }
                self.resolve_action(tree, action, Some(event.publication_stamp(0)), staged);
            }
        }
        if edit.is_some_and(|edit| edit.phase == EditPhase::Commit)
            && first_settlement == staged.settlements.len()
            && (readback.is_some() || first_action == staged.actions.len())
        {
            use crate::frame::SettlementOutcome::{Applied, Rejected};
            staged.push_settlement(
                EditSettlement {
                    tx: event.tx,
                    occupant: event.source_occupant(),
                    outcome: readback.map_or(Rejected, |revision| Applied { revision }),
                },
                Some(&event.publication_stamp(0)),
            );
        }
    }

    pub(super) fn register_submit(
        &mut self,
        tree: &UiTree,
        node: NodeId,
        permit: &Arc<SubmitPermit>,
    ) -> Result<(), SubmitReceiptError> {
        let routes = self
            .events
            .get_mut(&(tree.id(), node))
            .ok_or(SubmitReceiptError::Expired)?;
        routes
            .submit_permits
            .retain(|permit| permit.strong_count() != 0);
        if routes.submit_permits.len() >= 32 {
            return Err(SubmitReceiptError::Capacity);
        }
        routes.submit_permits.push(Arc::downgrade(permit));
        Ok(())
    }
}

pub(super) fn is_exit_completion(event: &EventKind) -> bool {
    matches!(event, EventKind::AnimationEnd | EventKind::TransitionEnd)
}

struct Prepared {
    locals: StagedWrites,
    actions: SmallVec<[UiAction; 4]>,
    confirmations: SmallVec<[(ActionId, smol_str::SmolStr); 2]>,
}

impl Prepared {
    fn evaluate(
        store: &mut DataStore,
        tree: &UiTree,
        program: &CompiledModule,
        (blocks, action_target): (&[Vec<Operation>], Option<&UiValue>),
        event: &AuthoredEvent,
        mount: MountToken,
    ) -> Checked<Self> {
        {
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
                    access(store, program, mount, path, false, span)?;
                }
                let value = store
                    .evaluate_staged(
                        expr,
                        &locals,
                        &host_writes,
                        (max, Default::default()),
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
                        StagedEvalError::InvalidOperand => {
                            invalid(span, crate::expr::EvalError::InvalidOperand.to_string()).into()
                        }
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
                    bindings,
                    ty,
                    codec,
                    span,
                } => {
                    let mismatch =
                        || invalid(*span, "snapshot payload does not match its event type");
                    let value = event.payload.as_ref().ok_or_else(mismatch)?;
                    let decoded;
                    let value = if let Some(codec) = codec
                        && *value != UiValue::Null
                    {
                        decoded = codec.decode(value).ok_or_else(mismatch)?;
                        &decoded
                    } else {
                        value
                    };
                    span.ensure(
                        ty.accepts(value),
                        "snapshot payload does not match its event type",
                    )?;
                    span.ensure(value.strings_fit(max), "event payload exceeds string limit")?;
                    if let Some(bindings) = bindings {
                        bindings.capture(value, &mut locals, &mut captures, *span)?;
                    }
                }
                Operation::ForwardPayload {
                    bindings,
                    ty,
                    value,
                    span,
                } => {
                    let value = evaluate(value, *span)?;
                    span.ensure(
                        ty.accepts(&value),
                        "forwarded payload does not match its event type",
                    )?;
                    if let Some(bindings) = bindings {
                        bindings.capture(&value, &mut locals, &mut captures, *span)?;
                    }
                }
                Operation::Let { path, value, span } => {
                    let value = evaluate(value, *span)?;
                    if let Some(path) = *path {
                        locals.capture(path, value);
                        captures.push(path);
                    }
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
                    let (base, origin) = access(store, program, mount, path, true, span)?;
                    let host = matches!(
                        store.writer_authority(path),
                        fret_core::WriterAuthority::HostPath(_)
                            | fret_core::WriterAuthority::ProjectedHostPath { .. }
                    );
                    if let Some(host_intent) = host_intent {
                        span.ensure(
                            if *host_intent {
                                host
                            } else {
                                origin == PathOrigin::Local && !host
                            },
                            "set requires a UI-local route and write_intent requires a host route",
                        )?;
                    }
                    let rejected = |_| invalid(span, "event target rejects the value");
                    if host {
                        let proposal = store
                            .stage_event_write(&mut hosts, *target, value.clone())
                            .map_err(rejected)?
                            .cloned()
                            .unwrap_or(value);
                        host_writes.insert(base);
                        actions.push(event.path_edit(target.base, proposal, target.channel));
                    } else {
                        store
                            .stage_event_write(&mut locals, *target, value)
                            .map_err(rejected)?;
                    }
                }
                Operation::Emit {
                    action,
                    dynamic,
                    payload,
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
                    let signature = value
                        .as_str()
                        .and_then(|name| program.action_signatures.get(name));
                    if let Some(signature) = signature {
                        span.ensure(
                            signature.accepts_call(payload.kind(), *dynamic),
                            "action payload shape does not match its signature",
                        )?;
                    }
                    let payload = payload
                        .expression()
                        .map(|arg| evaluate(arg, span))
                        .transpose()?;
                    let payload = if let Some(value) = payload.as_ref()
                        && fret_core::layout::CalcLengths::has_expression_tag(value)
                    {
                        let text = fret_core::layout::CalcLengths::expression_text(value)
                            .ok_or_else(|| invalid(span, "invalid action length calculation"))?;
                        program.check_limit(
                            crate::sandbox::SandboxLimit::StringBytes,
                            text.len(),
                            span,
                        )?;
                        Some(UiValue::from(text))
                    } else {
                        payload
                    };
                    if let Some(ty) = payload_type {
                        span.ensure(
                            payload.as_ref().is_some_and(|payload| ty.accepts(payload)),
                            "action payload does not match its linked type",
                        )?;
                    }
                    if let Some(signature) = signature {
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
                            confirmations.push((action, smol_str::SmolStr::new(prompt)));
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
                Operation::Match { tests, arms, span } => {
                    let snapshot = tests
                        .iter()
                        .map(|test| evaluate(test, *span))
                        .collect::<Checked<SmallVec<[UiValue; 8]>>>()?;
                    let (arm, selected) = arms
                        .iter()
                        .find_map(|arm| Some((arm, arm.pattern.select_product(&snapshot)?)))
                        .ok_or_else(|| invalid(*span, "event match did not select an arm"))?;
                    for (&path, value) in arm.captures.iter().zip(selected.values) {
                        locals.capture(path, value.clone());
                        captures.push(path);
                    }
                    branches.push(arm.operations.iter());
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
        Ok(Self {
            locals,
            actions,
            confirmations,
        })
    }
}

fn access(
    store: &DataStore,
    program: &CompiledModule,
    mount: MountToken,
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
            && (!store.is_diagnostic_redacted(path)),
        "event path is private",
    )?;
    if let Some(sandbox) = &program.sandbox
        && let Some(name) = store.resolve_path(base)
    {
        let namespace = store
            .mount_namespace(mount)
            .ok_or_else(|| invalid(span, "event mount is no longer live"))?;
        sandbox.access_in(store, namespace, name, origin, write, span)?;
    }
    Ok((base, origin))
}
