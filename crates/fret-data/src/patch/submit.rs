use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex, PoisonError, Weak},
};

use fret_core::{EventKind, NodeId, TransactionId, UiTree};
use smol_str::SmolStr;

use super::{EventRoute, InstanceId, MountedBlueprint};
use crate::{DataStore, PathId, PathPrivacy, UiValue, store::StoreId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SubmitReceiptError {
    #[error("submit route or host grant expired")]
    Expired,
    #[error("submit receipt belongs to a different recipient or transaction")]
    Mismatch,
    #[error("submit transaction was already issued or the receipt was already claimed")]
    Used,
    #[error("too many active grants for this submit route")]
    Capacity,
}

/// A host grant for a live authored submit route and its designated recipient.
#[derive(Debug)]
pub struct SubmitGrant {
    route: SubmitRoute,
    permit: Option<Arc<SubmitPermit>>,
}

/// An opaque, single-use authorization. The draft stays in the store until consumption.
#[derive(Debug)]
pub struct SubmitReceipt {
    permit: Weak<SubmitPermit>,
    tx: TransactionId,
    draft_rev: u64,
    privacy_gen: u64,
    claimed: bool,
}

#[derive(Debug)]
struct SubmitRoute {
    node: NodeId,
    event: EventKind,
    route: EventRoute,
    instance: InstanceId,
    occupant_gen: u64,
    store: StoreId,
    path: PathId,
}

const MAX_PENDING: usize = 32;

#[derive(Debug)]
pub(super) struct SubmitPermit {
    generation: u64,
    occupant: u64,
    path: PathId,
    recipient: SmolStr,
    accepted: Mutex<AcceptedTransactions>,
}

#[derive(Debug, Default)]
struct AcceptedTransactions {
    latest: Option<u64>,
    pending: BTreeMap<u64, (u64, u64)>,
    issued: VecDeque<u64>,
}

impl SubmitPermit {
    pub(super) fn accept(
        &self,
        store: &DataStore,
        generation: u64,
        occupant: u64,
        tx: TransactionId,
    ) {
        if self.generation != generation
            || self.occupant != occupant
            || store.privacy(self.path) != Some(PathPrivacy::Secret)
        {
            return;
        }
        let Some(revision) = store.revision(self.path) else {
            return;
        };
        let mut accepted = self.accepted.lock().unwrap_or_else(PoisonError::into_inner);
        if accepted.latest.is_some_and(|latest| latest >= tx.0) {
            return;
        }
        accepted.latest = Some(tx.0);
        if accepted.pending.len() == MAX_PENDING {
            accepted.pending.pop_first();
        }
        accepted
            .pending
            .insert(tx.0, (revision, store.privacy_generation()));
    }

    fn claim(&self, tx: TransactionId, stamp: (u64, u64)) -> Result<(), SubmitReceiptError> {
        let mut accepted = self.accepted.lock().unwrap_or_else(PoisonError::into_inner);
        if accepted.issued.contains(&tx.0) {
            return Err(SubmitReceiptError::Used);
        }
        if accepted.pending.remove(&tx.0) != Some(stamp) {
            return Err(SubmitReceiptError::Expired);
        }
        if accepted.issued.len() == MAX_PENDING {
            accepted.issued.pop_front();
        }
        accepted.issued.push_back(tx.0);
        Ok(())
    }
}

impl MountedBlueprint {
    /// Grants the host recipient a submit route for a private draft. Only the host can call this.
    #[allow(clippy::too_many_arguments)]
    pub fn grant_submit(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        node: NodeId,
        event: EventKind,
        path: PathId,
        recipient: impl Into<SmolStr>,
    ) -> Result<SubmitGrant, SubmitReceiptError> {
        let Some(route @ EventRoute::Authored(generation)) = self.event_route(tree, node, &event)
        else {
            return Err(SubmitReceiptError::Expired);
        };
        let occupant = tree.semantics_id(node);
        let permit = Arc::new(SubmitPermit {
            generation,
            occupant,
            path,
            recipient: recipient.into(),
            accepted: Mutex::default(),
        });
        let grant = SubmitGrant {
            route: SubmitRoute {
                node,
                event,
                route,
                instance: self.instance(node).unwrap_or_else(|| self.root_instance()),
                occupant_gen: occupant,
                store: store.id(),
                path,
            },
            permit: Some(permit.clone()),
        };
        grant.revision(self, tree, store)?;
        store.register_submit(tree, node, &permit)?;
        Ok(grant)
    }
}

impl SubmitGrant {
    pub fn revoke(&mut self) {
        self.permit = None;
    }

    pub fn issue(
        &mut self,
        mount: &MountedBlueprint,
        tree: &UiTree,
        store: &mut DataStore,
        tx: TransactionId,
    ) -> Result<SubmitReceipt, SubmitReceiptError> {
        let draft_rev = self.revision(mount, tree, store)?;
        let permit = self.permit.as_ref().ok_or(SubmitReceiptError::Expired)?;
        let privacy_gen = store.privacy_generation();
        permit.claim(tx, (draft_rev, privacy_gen))?;
        Ok(SubmitReceipt {
            permit: Arc::downgrade(permit),
            tx,
            draft_rev,
            privacy_gen,
            claimed: false,
        })
    }

    pub fn consume<'store>(
        &self,
        receipt: &mut SubmitReceipt,
        mount: &MountedBlueprint,
        tree: &UiTree,
        store: &'store DataStore,
        recipient: &str,
        tx: TransactionId,
    ) -> Result<&'store UiValue, SubmitReceiptError> {
        if std::mem::replace(&mut receipt.claimed, true) {
            return Err(SubmitReceiptError::Used);
        }
        let permit = self.permit.as_ref().ok_or(SubmitReceiptError::Expired)?;
        if recipient != permit.recipient
            || tx != receipt.tx
            || !receipt.permit.ptr_eq(&Arc::downgrade(permit))
        {
            return Err(SubmitReceiptError::Mismatch);
        }
        if self.revision(mount, tree, store)? != receipt.draft_rev
            || store.privacy_generation() != receipt.privacy_gen
        {
            return Err(SubmitReceiptError::Expired);
        }
        store
            .get(self.route.path)
            .ok_or(SubmitReceiptError::Expired)
    }

    fn revision(
        &self,
        mount: &MountedBlueprint,
        tree: &UiTree,
        store: &DataStore,
    ) -> Result<u64, SubmitReceiptError> {
        let route = &self.route;
        if self.permit.is_none()
            || mount.ensure_mounted(store).is_err()
            || route.store != store.id()
            || mount.event_route(tree, route.node, &route.event) != Some(route.route)
            || tree.semantics_id(route.node) != route.occupant_gen
            || mount
                .instance(route.node)
                .unwrap_or_else(|| mount.root_instance())
                != route.instance
            || store.privacy(route.path) != Some(PathPrivacy::Secret)
        {
            return Err(SubmitReceiptError::Expired);
        }
        store
            .revision(route.path)
            .ok_or(SubmitReceiptError::Expired)
    }
}
