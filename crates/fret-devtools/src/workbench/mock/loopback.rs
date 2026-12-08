use std::collections::HashMap;

use fret_base::{BaseRuntime, DraftPhase, EditKey, PortMode, WriteOutcome, WriteRejection};
use fret_core::{EditMode, EditPhase, PathId, SurfaceOrigin, TransactionId, UiAction, UiTree};
use fret_data::{DataStore, UiValue, WriterAuthority, expr::VectorChannel, frame::PublishedAction};

use super::ChaosBench;

type Address = (TransactionId, PathId, Option<VectorChannel>);

struct PendingWrite {
    action: PublishedAction,
    address: Address,
    baseline: Option<UiValue>,
    key: Option<EditKey>,
    ready: u64,
    rejected: bool,
}

#[derive(Default)]
pub(super) struct Loopback {
    epoch: Option<u64>,
    frame: u64,
    baselines: HashMap<Address, UiValue>,
    pending: Vec<PendingWrite>,
}

#[derive(Default)]
pub(super) struct SettledWrites {
    pub(super) changed_store: bool,
    receipts: Vec<(EditKey, WriteOutcome)>,
}

impl SettledWrites {
    pub(super) fn acknowledge(
        self,
        tree: &mut UiTree,
        store: &mut DataStore,
        controls: &mut BaseRuntime,
    ) -> bool {
        let mut acknowledged = false;
        for (key, mut outcome) in self.receipts {
            if let WriteOutcome::Accepted {
                canonical,
                revision,
            } = &mut outcome
                && let Some(state) = controls.state(key.control)
                && state.port().mode() == PortMode::Controlled
            {
                // An authored handler can write a different path or transform the proposal.
                // After publication the controller has observed its actual readback.
                *canonical = state.accepted_value().clone();
                *revision = state.revision();
            }
            acknowledged |= controls.acknowledge_write(tree, store, key, outcome);
        }
        acknowledged
    }
}

impl Loopback {
    pub(super) fn advance(&mut self, epoch: u64) {
        if self.epoch.is_none_or(|previous| epoch > previous) {
            self.epoch = Some(epoch);
            self.frame = self.frame.saturating_add(1);
        }
    }

    pub(super) fn receive(
        &mut self,
        store: &DataStore,
        controls: &BaseRuntime,
        surface: SurfaceOrigin,
        chaos: ChaosBench,
        action: PublishedAction,
    ) {
        let UiAction::SetPath {
            path,
            phase,
            tx,
            channel,
            ref mode,
            ..
        } = action.action
        else {
            return;
        };
        if action.action.surface() != surface {
            return;
        }
        let address = (tx, path, channel);
        if phase == EditPhase::Cancel {
            self.baselines.remove(&address);
            self.pending.retain(|entry| entry.address != address);
            return;
        }
        if !can_write(store, path) {
            self.baselines.remove(&address);
            return;
        }
        match phase {
            EditPhase::Begin if !matches!(mode, EditMode::Absolute(_)) => {
                if let Some(value) = read(store, path, channel) {
                    self.baselines.entry(address).or_insert(value);
                }
            }
            EditPhase::Commit => {
                let key = controls.edit_key_for_action(&action.action);
                self.pending.push(PendingWrite {
                    action,
                    address,
                    baseline: self.baselines.remove(&address),
                    key,
                    ready: self.frame.saturating_add(u64::from(chaos.latency_frames)),
                    rejected: chaos.reject_writes,
                });
            }
            _ => {}
        }
    }

    pub(super) fn settle(
        &mut self,
        tree: &UiTree,
        store: &mut DataStore,
        controls: &BaseRuntime,
    ) -> SettledWrites {
        self.pending.retain(|entry| {
            entry.action.is_deliverable_in(tree)
                && entry.key.is_none_or(|key| {
                    controls.edit_key_for_action(&entry.action.action) == Some(key)
                        && controls
                            .state(key.control)
                            .and_then(|state| state.draft_phase())
                            != Some(DraftPhase::Editing)
                })
        });
        let mut settled = SettledWrites::default();
        let frame = self.frame;
        for entry in self.pending.extract_if(.., |entry| entry.ready <= frame) {
            let (_, path, channel) = entry.address;
            if !can_write(store, path) {
                continue;
            }
            let outcome = if entry.rejected {
                rejected("chaos-rejection", "Chaos Bench rejected the write")
            } else if let Some(changed) = entry.apply(store) {
                settled.changed_store |= changed;
                let Some((canonical, revision)) =
                    read(store, path, channel).zip(store.revision(path))
                else {
                    continue;
                };
                WriteOutcome::Accepted {
                    canonical,
                    revision,
                }
            } else {
                rejected("invalid-mock-write", "The mock path rejected the value")
            };
            if let Some(key) = entry.key {
                match settled
                    .receipts
                    .iter_mut()
                    .find(|(pending, _)| *pending == key)
                {
                    None => settled.receipts.push((key, outcome)),
                    Some((_, recorded)) if matches!(&outcome, WriteOutcome::Rejected(_)) => {
                        *recorded = outcome;
                    }
                    Some(_) => {}
                }
            }
        }
        settled
    }

    pub(super) fn is_pending(&self) -> bool {
        !self.pending.is_empty()
    }
}

impl PendingWrite {
    fn apply(&self, store: &mut DataStore) -> Option<bool> {
        let UiAction::SetPath { mode, .. } = &self.action.action else {
            return None;
        };
        let (_, path, channel) = self.address;
        let current = store.public_value(path)?;
        let canonical = match (mode, self.baseline.as_ref()) {
            (EditMode::Absolute(value), _) => value.clone(),
            (_, Some(baseline)) => mode.apply_to(baseline)?,
            (_, None) => mode.apply_to(&read(store, path, channel)?)?,
        };
        let proposed = match channel {
            Some(channel) => channel.merge(current, &canonical)?,
            None => canonical,
        };
        store.edit_inspected_path(path, proposed).ok()
    }
}

fn can_write(store: &DataStore, path: PathId) -> bool {
    let source = match store.writer_authority(path) {
        WriterAuthority::HostPath(source)
        | WriterAuthority::ProjectedHostPath { host: source, .. } => source,
        _ => return false,
    };
    !store.is_diagnostic_redacted(path) && !store.is_diagnostic_redacted(source)
}

fn read(store: &DataStore, path: PathId, channel: Option<VectorChannel>) -> Option<UiValue> {
    let value = store.public_value(path)?;
    match channel {
        Some(channel) => channel.project(value),
        None => Some(value.clone()),
    }
}

fn rejected(code: &str, message: &str) -> WriteOutcome {
    WriteOutcome::Rejected(WriteRejection {
        code: code.into(),
        message: message.into(),
    })
}
