use std::collections::{HashMap, HashSet, hash_map::Entry};

use fret_base::{DraftPhase, EditKey};
use fret_core::{
    EditMode, EditPhase, NodeId, OccupantId, SeatId, SurfaceOrigin, TransactionId, UiAction,
    UiTree, WakeDemand, behaviors::Interaction, value::VectorChannel,
};
use fret_data::PathId;

use super::{StepError, catch_contract};
use crate::{FretTester, assert_mount_invariants, assert_retained_topology};

pub(super) fn audit_topology(ui: &FretTester) -> Result<(), StepError> {
    catch_contract(|| {
        assert_retained_topology(&ui.tree);
        if let Some(mount) = ui.mounted() {
            assert_eq!(ui.root(), mount.root(), "tester and mount roots differ");
            assert_mount_invariants(&ui.tree, mount);
        }
        Ok(())
    })
    .map_err(|error| StepError::oracle("retained topology", error.to_string()))
}

pub(super) fn audit_focus(ui: &FretTester) -> Result<(), StepError> {
    let tree = &ui.tree;
    let failure = |detail| StepError::oracle("focus and scope", detail);
    for (seat, node) in tree.focused_seats() {
        let surface = tree
            .focus_surface(seat)
            .ok_or_else(|| failure(format!("{seat:?} has focus {node:?} without a surface")))?;
        if !tree.eligibility(node).is_focus_eligible()
            || !tree.can_interact_for_seat(surface, seat, node, Interaction::Focus)
        {
            return Err(failure(format!(
                "{seat:?} focus {node:?} is ineligible on {surface:?}"
            )));
        }
        check_scope_chain(tree, node)?;
    }
    let mut layers = HashSet::new();
    for layer in tree.layers().paint_order() {
        let surface = tree
            .layer_surface(layer.root)
            .ok_or_else(|| failure(format!("layer {:?} has no surface", layer.root)))?;
        if !layers.insert(layer.root)
            || [
                Some(layer.root),
                Some(surface),
                layer.anchor,
                layer.initial_focus,
            ]
            .into_iter()
            .flatten()
            .any(|node| tree.kind(node).is_none())
            || layer
                .parent_layer
                .is_some_and(|parent| tree.layer_surface(parent) != Some(surface))
        {
            return Err(failure(format!(
                "layer {:?} has invalid scope endpoints on {surface:?}",
                layer.root
            )));
        }
        check_scope_chain(tree, layer.root)?;
    }
    Ok(())
}

fn check_scope_chain(tree: &UiTree, node: NodeId) -> Result<(), StepError> {
    let mut seen = HashSet::new();
    let mut scope = tree.nearest_scope(node);
    while let Some(id) = scope {
        let record = tree.scope_record(id).filter(|record| {
            record.active
                && record
                    .surface_root
                    .is_some_and(|root| tree.kind(root).is_some())
                && record
                    .logical_opener
                    .is_none_or(|opener| opener.is_live_in(tree))
        });
        let Some(record) = record.filter(|_| seen.insert(id)) else {
            return Err(StepError::oracle(
                "focus and scope",
                format!("{node:?} has an invalid or cyclic scope at {id:?}"),
            ));
        };
        scope = record.logical_parent;
    }
    Ok(())
}

pub(super) fn wake_demand(ui: &FretTester) -> WakeDemand {
    let now = ui.tree.frame_monotonic_ns();
    let root = ui.root();
    ui.tree.surface_wake_demand(root, now).demand.combine(
        ui.base
            .surface_timer_wake_demand(&ui.tree, root, now)
            .demand,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct EditId {
    tx: TransactionId,
    path: PathId,
    channel: Option<VectorChannel>,
}

#[derive(Debug)]
struct Edit {
    source: NodeId,
    source_occupant: Option<OccupantId>,
    surface_occupant: Option<OccupantId>,
    target: Option<OccupantId>,
    key: Option<EditKey>,
    terminal: Option<EditPhase>,
}

impl Edit {
    fn is_live(&self, tree: &UiTree) -> bool {
        self.source_occupant
            .is_some_and(|owner| owner.is_live_in(tree))
            && self
                .surface_occupant
                .is_some_and(|owner| owner.is_live_in(tree))
            && self.target.is_none_or(|owner| owner.is_live_in(tree))
    }
}

/// Observes actions at the publication boundary, including the writes emitted by staged frames.
#[derive(Debug, Default)]
pub(super) struct Transactions {
    origins: HashMap<TransactionId, (SurfaceOrigin, SeatId)>,
    edits: HashMap<EditId, Edit>,
}

impl Transactions {
    pub(super) fn observe(
        &mut self,
        ui: &FretTester,
        actions: &[UiAction],
    ) -> Result<(), StepError> {
        for action in actions {
            let surface = action.surface();
            let retires_edit = matches!(
                action,
                UiAction::SetPath {
                    phase: EditPhase::Cancel,
                    ..
                } | UiAction::DragCancel { .. }
            );
            if surface.tree != ui.tree.id()
                || (!retires_edit && ui.tree.kind(surface.root).is_none())
            {
                return Err(transaction_error(format!(
                    "action refers to invalid surface {surface:?}"
                )));
            }
            match action {
                UiAction::Trigger {
                    tx, seat, source, ..
                } => {
                    self.check_origin(*tx, surface, *seat)?;
                    if ui.tree.kind(*source).is_none() {
                        return Err(transaction_error(format!(
                            "{tx:?} action refers to retired node {source:?}"
                        )));
                    }
                }
                UiAction::SetPath {
                    source,
                    tx,
                    path,
                    channel,
                    phase,
                    mode,
                    seat,
                    ..
                } => {
                    self.check_origin(*tx, surface, *seat)?;
                    let id = EditId {
                        tx: *tx,
                        path: *path,
                        channel: *channel,
                    };
                    self.observe_edit(ui, action, id, *source, *phase, mode)?;
                }
                _ => {}
            }
        }
        for (id, edit) in &self.edits {
            let draft = edit.key.and_then(|key| {
                ui.base
                    .state(key.control)
                    .filter(|state| state.edit_key() == Some(key))
            });
            if (edit.terminal.is_none() || draft.is_some()) && !edit.is_live(&ui.tree) {
                return Err(transaction_error(format!(
                    "{id:?} has a retired edit lease"
                )));
            }
            if edit.terminal.is_none()
                && edit.key.is_some()
                && draft.and_then(|state| state.draft_phase()) != Some(DraftPhase::Editing)
            {
                return Err(transaction_error(format!(
                    "{id:?} lost its draft before Commit or Cancel"
                )));
            }
        }
        Ok(())
    }

    fn check_origin(
        &mut self,
        tx: TransactionId,
        surface: SurfaceOrigin,
        seat: SeatId,
    ) -> Result<(), StepError> {
        let origin = self.origins.entry(tx).or_insert((surface, seat));
        if *origin != (surface, seat) {
            return Err(transaction_error(format!(
                "{tx:?} changed surface or seat from {origin:?} to {surface:?}, {seat:?}"
            )));
        }
        Ok(())
    }

    fn observe_edit(
        &mut self,
        ui: &FretTester,
        action: &UiAction,
        id: EditId,
        source: NodeId,
        phase: EditPhase,
        mode: &EditMode,
    ) -> Result<(), StepError> {
        if let EditMode::ScaleRatio(ratio) = mode
            && (!ratio.is_finite()
                || matches!(phase, EditPhase::Begin | EditPhase::Cancel) && *ratio != 1.0)
        {
            return Err(transaction_error(format!(
                "{id:?} published invalid scale ratio {ratio} for {phase:?}"
            )));
        }
        match self.edits.entry(id) {
            Entry::Vacant(entry) => {
                let terminal = match (phase, mode) {
                    (EditPhase::Begin, _) => None,
                    (EditPhase::Commit, EditMode::Absolute(_)) => Some(phase),
                    _ => {
                        return Err(transaction_error(format!(
                            "{id:?} published {phase:?} without Begin"
                        )));
                    }
                };
                let key = ui.base.edit_key_for_action(action);
                let target = ui
                    .base
                    .proposal_for_action(&ui.tree, action)
                    .and_then(|proposal| proposal.occupant);
                let edit = Edit {
                    source,
                    source_occupant: ui.tree.occupant_id(source),
                    surface_occupant: ui.tree.occupant_id(action.surface().root),
                    target,
                    key,
                    terminal,
                };
                if !edit.is_live(&ui.tree) {
                    return Err(transaction_error(format!(
                        "{id:?} published {phase:?} for a retired edit lease"
                    )));
                }
                entry.insert(edit);
            }
            Entry::Occupied(mut entry) => {
                let edit = entry.get_mut();
                if edit.source != source || edit.terminal.is_some() || phase == EditPhase::Begin {
                    return Err(transaction_error(format!(
                        "{id:?} unexpected {phase:?} from {source:?} after {:?}",
                        edit.terminal
                    )));
                }
                if phase != EditPhase::Cancel && !edit.is_live(&ui.tree) {
                    return Err(transaction_error(format!(
                        "{id:?} published {phase:?} for a retired edit lease"
                    )));
                }
                if phase != EditPhase::Live {
                    edit.terminal = Some(phase);
                }
            }
        }
        Ok(())
    }

    pub(super) fn finish(&self) -> Result<(), StepError> {
        if let Some((id, _)) = self.edits.iter().find(|(_, edit)| edit.terminal.is_none()) {
            return Err(transaction_error(format!(
                "{id:?} ended the contract without Commit or Cancel"
            )));
        }
        Ok(())
    }
}

fn transaction_error(detail: String) -> StepError {
    StepError::oracle("transactions and actions", detail)
}
