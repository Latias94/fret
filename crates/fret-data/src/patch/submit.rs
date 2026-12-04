use std::sync::{Arc, Weak};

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
}

/// A host grant for a live authored submit route and its designated recipient.
#[derive(Debug)]
pub struct SubmitGrant {
    route: SubmitRoute,
    recipient: SmolStr,
    permit: Option<Arc<()>>,
    last_issued: Option<TransactionId>,
}

/// An opaque, single-use authorization. The draft stays in the store until consumption.
#[derive(Debug)]
pub struct SubmitReceipt {
    permit: Weak<()>,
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

impl MountedBlueprint {
    /// Grants the host recipient a submit route for a private draft. Only the host can call this.
    #[allow(clippy::too_many_arguments)]
    pub fn grant_submit(
        &self,
        tree: &UiTree,
        store: &DataStore,
        node: NodeId,
        event: EventKind,
        path: PathId,
        recipient: impl Into<SmolStr>,
    ) -> Result<SubmitGrant, SubmitReceiptError> {
        let Some(route @ EventRoute::Authored(_)) = self.event_route(tree, node, &event) else {
            return Err(SubmitReceiptError::Expired);
        };
        let grant = SubmitGrant {
            route: SubmitRoute {
                node,
                event,
                route,
                instance: self.instance(node).unwrap_or_else(|| self.root_instance()),
                occupant_gen: tree.semantics_id(node),
                store: store.id(),
                path,
            },
            recipient: recipient.into(),
            permit: Some(Arc::new(())),
            last_issued: None,
        };
        grant.revision(self, tree, store)?;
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
        if self.last_issued.is_some_and(|previous| previous.0 >= tx.0) {
            return Err(SubmitReceiptError::Used);
        }
        let permit = self.permit.as_ref().ok_or(SubmitReceiptError::Expired)?;
        let EventRoute::Authored(generation) = self.route.route else {
            return Err(SubmitReceiptError::Expired);
        };
        if !store.claim_submit(
            tree,
            self.route.node,
            super::events::AcceptedSubmit {
                generation,
                tx,
                value_revision: store.value_revision(),
                privacy_generation: store.privacy_generation(),
            },
        ) {
            return Err(SubmitReceiptError::Expired);
        }
        self.last_issued = Some(tx);
        Ok(SubmitReceipt {
            permit: Arc::downgrade(permit),
            tx,
            draft_rev,
            privacy_gen: store.privacy_generation(),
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
        if recipient != self.recipient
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
