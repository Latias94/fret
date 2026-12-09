use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex, PoisonError, Weak},
};

use fret_core::{EventKind, NodeId, OccupantId, TransactionId, UiTree};
use smol_str::SmolStr;

use super::{
    EditorSubmitProvenance, EventRoute, InstanceId, MountedBlueprint,
    text_config::{editor_matches_path, editor_provenance, is_secret_editor},
};
use crate::{DataStore, PathId, PathPrivacy, UiValue, store::StoreId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
/// An authorized submit receipt could not be issued or consumed.
#[non_exhaustive]
pub enum SubmitReceiptError {
    #[error("submit route or host grant expired")]
    /// The receipt no longer identifies the latest live draft.
    Expired,
    #[error("submit receipt belongs to a different recipient or transaction")]
    /// The expected identity or transaction differs from the receipt.
    Mismatch,
    #[error("submit transaction was already issued or the receipt was already claimed")]
    /// The receipt has already been consumed.
    Used,
    #[error("too many active grants for this submit route")]
    /// The outstanding submit limit has been reached.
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
    stamp: SubmitStamp,
    claimed: bool,
}

#[derive(Debug)]
struct SubmitRoute {
    occupant: OccupantId,
    event: EventKind,
    route: EventRoute,
    instance: InstanceId,
    store: StoreId,
    path: PathId,
}

const MAX_PENDING: usize = 32;

#[derive(Debug)]
pub(super) struct SubmitPermit {
    generation: u64,
    occupant: OccupantId,
    editor: Option<EditorSubmitProvenance>,
    path: PathId,
    recipient: SmolStr,
    accepted: Mutex<AcceptedTransactions>,
}

#[derive(Debug, Default)]
struct AcceptedTransactions {
    latest: Option<u64>,
    pending: BTreeMap<u64, SubmitStamp>,
    issued: VecDeque<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SubmitStamp {
    editor: Option<EditorSubmitProvenance>,
    path_revision: u64,
    privacy_generation: u64,
}

impl SubmitPermit {
    pub(super) fn stamp_event(
        &self,
        tree: &UiTree,
        store: &DataStore,
        generation: u64,
        node: NodeId,
    ) -> Option<SubmitStamp> {
        if self.generation != generation
            || self.occupant.node != node
            || !self.occupant.is_live_in(tree)
            || store.privacy(self.path) != Some(PathPrivacy::Secret)
        {
            return None;
        }
        if let Some(editor) = self.editor
            && editor_provenance(tree, store, editor.editor, self.path) != Some(editor)
        {
            return None;
        }
        Some(SubmitStamp {
            editor: self.editor,
            path_revision: store.revision(self.path)?,
            privacy_generation: store.privacy_generation(),
        })
    }

    pub(super) fn accept(&self, tx: TransactionId, stamp: SubmitStamp) {
        let mut accepted = self.accepted.lock().unwrap_or_else(PoisonError::into_inner);
        if accepted.latest.is_some_and(|latest| latest >= tx.0) {
            return;
        }
        accepted.latest = Some(tx.0);
        if accepted.pending.len() == MAX_PENDING {
            accepted.pending.pop_first();
        }
        accepted.pending.insert(tx.0, stamp);
    }

    fn claim(&self, tx: TransactionId, stamp: SubmitStamp) -> Result<(), SubmitReceiptError> {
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
        let mut editors = self
            .owned_subtree(tree, self.root())
            .filter(|&editor| is_secret_editor(tree, editor));
        let editor = if is_secret_editor(tree, node) {
            Some(node)
        } else if let Some(first) = editors.next() {
            let mut matches = std::iter::once(first)
                .chain(editors)
                .filter(|&editor| editor_matches_path(self, editor, path));
            let editor = matches.next().ok_or(SubmitReceiptError::Expired)?;
            if matches.next().is_some() {
                return Err(SubmitReceiptError::Mismatch);
            }
            Some(editor)
        } else {
            None
        };
        self.grant_submit_route(tree, store, (node, event), editor, path, recipient.into())
    }

    /// Grants submission of a specific retained password editor and its current draft.
    /// The secret path must contain that draft when the grant is issued and used.
    /// Use this when more than one editor can submit to the same host path.
    pub fn grant_editor_submit(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        submit: (NodeId, EventKind),
        (editor, path): (NodeId, PathId),
        recipient: impl Into<SmolStr>,
    ) -> Result<SubmitGrant, SubmitReceiptError> {
        self.grant_submit_route(tree, store, submit, Some(editor), path, recipient.into())
    }

    fn grant_submit_route(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        (node, event): (NodeId, EventKind),
        editor: Option<NodeId>,
        path: PathId,
        recipient: SmolStr,
    ) -> Result<SubmitGrant, SubmitReceiptError> {
        if !self.owns_live_node(tree, node) {
            return Err(SubmitReceiptError::Expired);
        }
        let route @ EventRoute::Authored(generation) = self
            .event_route(tree, node, &event)
            .ok_or(SubmitReceiptError::Expired)?;
        let occupant = tree.occupant_id(node).ok_or(SubmitReceiptError::Expired)?;
        let editor = editor
            .map(|editor| {
                if !self.owns_live_node(tree, editor) || !editor_matches_path(self, editor, path) {
                    return Err(SubmitReceiptError::Expired);
                }
                tree.occupant_id(editor)
                    .and_then(|editor| editor_provenance(tree, store, editor, path))
                    .ok_or(SubmitReceiptError::Expired)
            })
            .transpose()?;
        let permit = Arc::new(SubmitPermit {
            generation,
            occupant,
            editor,
            path,
            recipient,
            accepted: Mutex::default(),
        });
        let grant = SubmitGrant {
            route: SubmitRoute {
                occupant,
                event,
                route,
                instance: self.instance(node).unwrap_or_else(|| self.root_instance()),
                store: store.id(),
                path,
            },
            permit: Some(permit.clone()),
        };
        grant.stamp(self, tree, store)?;
        store.register_submit(tree, node, &permit)?;
        Ok(grant)
    }
}

impl SubmitGrant {
    /// Returns the editor and revisions recorded by this submit receipt.
    pub fn editor_provenance(&self) -> Option<EditorSubmitProvenance> {
        self.permit.as_ref()?.editor
    }

    /// Revokes the receipt so it can no longer authorize consumption.
    pub fn revoke(&mut self) {
        self.permit = None;
    }

    /// Issues an authorized one-shot receipt for the current submit proposal.
    pub fn issue(
        &mut self,
        mount: &MountedBlueprint,
        tree: &UiTree,
        store: &mut DataStore,
        tx: TransactionId,
    ) -> Result<SubmitReceipt, SubmitReceiptError> {
        let stamp = self.stamp(mount, tree, store)?;
        let permit = self.permit.as_ref().ok_or(SubmitReceiptError::Expired)?;
        permit.claim(tx, stamp)?;
        Ok(SubmitReceipt {
            permit: Arc::downgrade(permit),
            tx,
            stamp,
            claimed: false,
        })
    }

    /// Consumes the receipt and returns the protected value if provenance still matches.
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
        if self.stamp(mount, tree, store)? != receipt.stamp {
            return Err(SubmitReceiptError::Expired);
        }
        store
            .get(self.route.path)
            .ok_or(SubmitReceiptError::Expired)
    }

    fn stamp(
        &self,
        mount: &MountedBlueprint,
        tree: &UiTree,
        store: &DataStore,
    ) -> Result<SubmitStamp, SubmitReceiptError> {
        let route = &self.route;
        let permit = self.permit.as_ref().ok_or(SubmitReceiptError::Expired)?;
        let node = route.occupant.node;
        if mount.ensure_mounted(store).is_err()
            || route.store != store.id()
            || !mount.owns_live_node(tree, node)
            || mount.event_route(tree, node, &route.event) != Some(route.route)
            || mount
                .instance(node)
                .unwrap_or_else(|| mount.root_instance())
                != route.instance
            || permit.editor.is_some_and(|editor| {
                !mount.owns_live_node(tree, editor.editor.node)
                    || !editor_matches_path(mount, editor.editor.node, route.path)
            })
        {
            return Err(SubmitReceiptError::Expired);
        }
        permit
            .stamp_event(tree, store, permit.generation, node)
            .ok_or(SubmitReceiptError::Expired)
    }
}

impl SubmitReceipt {
    /// Returns the editor provenance associated with this guarded submit.
    pub fn editor_provenance(&self) -> Option<EditorSubmitProvenance> {
        self.stamp.editor
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::patch::{
        MountOptions,
        test_support::{BlueprintFixture, annotation, arg, node, prop, template},
    };
    use fret_core::{ChangeSource, UiAction};

    struct Form {
        tree: UiTree,
        store: DataStore,
        mount: MountedBlueprint,
        editor: NodeId,
        submit: NodeId,
        path: PathId,
    }

    impl Form {
        fn new() -> Self {
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let path = store.path("draft");
            assert!(store.set(path, "first".into()));
            let mount = BlueprintFixture::default()
                .finish([
                    node(
                        "extern",
                        [arg("draft"), arg("string"), prop("@secret", true)],
                        [],
                    ),
                    node("action", [arg("save")], []),
                    template(
                        "Main",
                        [
                            node(
                                "text_input",
                                [
                                    prop("key", "editor"),
                                    prop("secret", true),
                                    prop("value", "first"),
                                ],
                                [],
                            ),
                            node(
                                "button",
                                [prop("key", "submit")],
                                [node(
                                    "on",
                                    [arg("click")],
                                    [node("emit", [annotation(arg("save"), "@emit-bare")], [])],
                                )],
                            ),
                            node("host_slot", [prop("key", "attachment")], []),
                        ],
                    ),
                ])
                .compile(&[])
                .unwrap()
                .mount(&mut tree, &mut store, "Main", MountOptions::default())
                .unwrap();
            let editor = tree.find_by_key(mount.root(), "editor").unwrap();
            let submit = tree.find_by_key(mount.root(), "submit").unwrap();
            Self {
                tree,
                store,
                mount,
                editor,
                submit,
                path,
            }
        }

        fn grant(&mut self) -> SubmitGrant {
            self.mount
                .grant_editor_submit(
                    &self.tree,
                    &mut self.store,
                    (self.submit, EventKind::Click),
                    (self.editor, self.path),
                    "recipient",
                )
                .unwrap()
        }

        fn issue(&mut self, grant: &mut SubmitGrant) -> (TransactionId, SubmitReceipt) {
            assert!(
                self.tree
                    .trigger(self.submit, &EventKind::Click, ChangeSource::Programmatic)
            );
            let batch = self
                .store
                .publish_frame(&mut self.tree, [&mut self.mount])
                .unwrap();
            let [
                UiAction::Trigger {
                    tx, payload: None, ..
                },
            ]: [UiAction; 1] = batch.into_actions().collect::<Vec<_>>().try_into().unwrap()
            else {
                panic!("expected one submit trigger");
            };
            let receipt = grant
                .issue(&self.mount, &self.tree, &mut self.store, tx)
                .unwrap();
            (tx, receipt)
        }

        fn consume(
            &self,
            grant: &SubmitGrant,
            receipt: &mut SubmitReceipt,
            recipient: &str,
            tx: TransactionId,
        ) -> Result<&UiValue, SubmitReceiptError> {
            grant.consume(receipt, &self.mount, &self.tree, &self.store, recipient, tx)
        }
    }

    #[test]
    fn editor_grant_rejects_a_secret_path_with_different_content() {
        let mut form = Form::new();
        assert!(form.store.set(form.path, "unrelated value".into()));
        assert!(matches!(
            form.mount.grant_editor_submit(
                &form.tree,
                &mut form.store,
                (form.submit, EventKind::Click),
                (form.editor, form.path),
                "recipient",
            ),
            Err(SubmitReceiptError::Expired)
        ));
    }

    #[test]
    fn receipt_expires_on_editor_recycle_or_draft_only_change() {
        for recycle in [false, true] {
            let mut form = Form::new();
            let mut grant = form.grant();
            let (tx, mut receipt) = form.issue(&mut grant);
            let before = grant.editor_provenance().unwrap();
            assert_eq!(receipt.editor_provenance(), Some(before));
            let submit = form.tree.occupant_id(form.submit).unwrap();
            if recycle {
                form.tree.retire_occupant(form.editor).unwrap();
                assert!(!before.editor.is_live_in(&form.tree));
            } else {
                form.tree
                    .node_mut(form.editor)
                    .unwrap()
                    .set_text("second")
                    .unwrap();
                assert!(before.editor.is_live_in(&form.tree));
                assert_ne!(
                    form.tree.text_edit(form.editor).unwrap().content_revision(),
                    before.draft_revision
                );
            }
            assert!(submit.is_live_in(&form.tree));
            assert_eq!(form.store.revision(form.path), Some(before.path_revision));
            assert_eq!(
                form.consume(&grant, &mut receipt, "recipient", tx),
                Err(SubmitReceiptError::Expired)
            );
        }
    }

    #[test]
    fn editor_receipt_authenticates_recipient_and_is_single_use() {
        let mut form = Form::new();
        let mut grant = form.grant();
        let (tx, mut receipt) = form.issue(&mut grant);
        assert_eq!(
            form.consume(&grant, &mut receipt, "another", tx),
            Err(SubmitReceiptError::Mismatch)
        );
        assert_eq!(
            form.consume(&grant, &mut receipt, "recipient", tx),
            Err(SubmitReceiptError::Used)
        );
        let (tx, mut receipt) = form.issue(&mut grant);
        assert_eq!(
            form.consume(&grant, &mut receipt, "recipient", tx),
            Ok(&"first".into())
        );
        assert_eq!(
            form.consume(&grant, &mut receipt, "recipient", tx),
            Err(SubmitReceiptError::Used)
        );
    }

    #[test]
    fn derived_secret_attributes_require_current_mount_owned_grants() {
        let mut form = Form::new();
        let slot = form
            .tree
            .find_by_key(form.mount.root(), "attachment")
            .unwrap();
        let nested = BlueprintFixture::default()
            .finish([template(
                "Main",
                [node("text", [prop("key", "nested")], [])],
            )])
            .compile(&[])
            .unwrap()
            .mount(
                &mut form.tree,
                &mut form.store,
                "Main",
                MountOptions::default(),
            )
            .unwrap();
        form.tree.append_child(slot, nested.root()).unwrap();
        assert!(
            form.mount
                .owned_subtree(&form.tree, form.mount.root())
                .any(|node| node == slot)
        );
        assert!(!form.mount.owns_live_node(&form.tree, nested.root()));
        let field = (form.editor, form.path);
        assert!(
            form.mount
                .authorize_secret_field_attr(
                    &form.tree,
                    &form.store,
                    field,
                    nested.root(),
                    "data-filled"
                )
                .is_none()
        );
        let grant = form
            .mount
            .authorize_secret_field_attr(&form.tree, &form.store, field, form.submit, "data-filled")
            .unwrap();
        let allowed = |form: &Form, attribute, grant| {
            form.store.allows_derived_field_attr(
                &form.tree,
                (form.editor, Some(form.path)),
                form.submit,
                attribute,
                grant,
            )
        };
        assert!(!allowed(&form, "data-filled", None));
        assert!(allowed(&form, "data-filled", Some(&grant)));
        assert!(!allowed(&form, "data-dirty", Some(&grant)));
        form.tree.retire_occupant(form.editor).unwrap();
        assert!(!allowed(&form, "data-filled", Some(&grant)));
    }
}
