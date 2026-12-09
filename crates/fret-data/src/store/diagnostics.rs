use fret_core::{NodeId, TreeId, UiTree};
use thiserror::Error;

use super::{BindingExpr, DataStore, EvalScratch, PathState, Refresh, StagedWrites};
use crate::value::{PathId, PathOrigin, UiValue, ValueKind};

/// A diagnostic view of the last published value and direct graph edges of one store path.
#[derive(Debug, PartialEq)]
pub struct PathInspection<'a> {
    /// Interned path in the inspected store.
    pub id: PathId,
    /// Synthetic row and vector projections have an ID and no name.
    pub name: Option<&'a str>,
    /// Origin of the retained path.
    pub origin: PathOrigin,
    /// The declared kind, or the current non-null kind of a public untyped path.
    pub kind: Option<ValueKind>,
    /// Current value or its observation status.
    pub value: InspectedValue<'a>,
    /// Paths read by this computed value.
    pub dependencies: Vec<PathId>,
    /// Computed paths that read this value.
    pub dependents: Vec<PathId>,
    /// Live node properties subscribed to the value.
    pub subscribers: Vec<BindingSubscriber<'a>>,
    /// Omitted for redacted and uninitialized values.
    pub revision: Option<u64>,
    /// Whether an inspector may propose a direct write.
    pub writable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
/// Value exposed by a store inspection.
pub enum InspectedValue<'a> {
    /// Readable value at the path.
    Public(&'a UiValue),
    /// Value withheld by the path's privacy policy.
    Redacted,
    /// The path has no initialized value.
    Uninitialized,
}

/// A retained node property that reads this path, including selector-bucket subscriptions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct BindingSubscriber<'a> {
    /// Tree owning the binding target.
    pub tree: TreeId,
    /// Node receiving the bound value.
    pub node: NodeId,
    /// Property on the receiving node.
    pub property: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
/// A direct store inspection write failed validation.
pub enum InspectionWriteError {
    #[error("this path no longer exists")]
    /// The requested path is unknown to the store.
    UnknownPath,
    #[error("this path is private")]
    /// The path's privacy policy excludes inspection writes.
    Redacted,
    #[error("this path is read-only")]
    /// The path's authority excludes direct inspection writes.
    ReadOnly,
    #[error("an active edit owns this path")]
    /// The field is being edited by another active session.
    ActiveEdit,
    #[error("the path changed after the draft was opened")]
    /// The current value revision differs from the edit's baseline.
    RevisionConflict,
    #[error("expected {expected:?}, received {actual:?}")]
    /// The proposed value does not satisfy the declared kind.
    TypeMismatch {
        /// Kind required by the destination.
        expected: ValueKind,
        /// Kind of the proposed value.
        actual: ValueKind,
    },
    #[error("this path requires finite numeric values")]
    /// The proposed numeric value is not finite.
    NonFinite,
    #[error("the backing value rejected this projected edit")]
    /// The requested projection does not address an editable channel.
    InvalidProjection,
}

impl InspectionWriteError {
    /// A stable identifier for a controller's write rejection.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::UnknownPath => "unknown-path",
            Self::Redacted => "redacted",
            Self::ReadOnly => "read-only",
            Self::ActiveEdit => "active-edit",
            Self::RevisionConflict => "revision-conflict",
            Self::TypeMismatch { .. } => "type-mismatch",
            Self::NonFinite => "non-finite",
            Self::InvalidProjection => "invalid-projection",
        }
    }
}

impl PathState {
    pub(super) fn declared_kind(&self) -> Option<ValueKind> {
        self.extern_refs
            .as_ref()
            .map(|(contract, _)| contract.kind)
            .filter(|kind| *kind != ValueKind::Null)
            .or_else(|| self.local_kind.map(|local| local.kind))
    }
}

impl DataStore {
    /// Walks up to `limit` named live paths in slot order. Redacted values are `None`.
    /// Use [`Self::inspect_path`] to distinguish uninitialized paths from published nulls.
    pub fn inspect_paths(
        &self,
        limit: usize,
    ) -> impl Iterator<Item = (PathId, &str, Option<&UiValue>)> {
        self.state
            .interner
            .entries()
            .take(limit)
            .map(move |(index, id, name)| {
                (
                    id,
                    name,
                    (!self.is_diagnostic_redacted(id)).then(|| &self.state.values[index]),
                )
            })
    }

    /// Inspects a named path or anonymous projection in the current reactive graph.
    /// Use [`Self::inspect_path_with_tree`] to account for direct tree removals since the last flush.
    pub fn inspect_path(&self, path: PathId) -> Option<PathInspection<'_>> {
        self.inspect_path_filtering_tree(path, None)
    }

    /// Inspects a path and checks subscribers in `tree` against its current live nodes.
    /// Subscribers in other trees follow the store's most recently observed state.
    pub fn inspect_path_with_tree(
        &self,
        path: PathId,
        tree: &UiTree,
    ) -> Option<PathInspection<'_>> {
        self.inspect_path_filtering_tree(path, Some(tree))
    }

    fn inspect_path_filtering_tree(
        &self,
        path: PathId,
        live_tree: Option<&UiTree>,
    ) -> Option<PathInspection<'_>> {
        let index = self.state.interner.index(path)?;
        let slot = &self.state.paths[index];
        let redacted = self.is_diagnostic_redacted(path);
        let value = if redacted {
            InspectedValue::Redacted
        } else if slot.initialized {
            InspectedValue::Public(&self.state.values[index])
        } else {
            InspectedValue::Uninitialized
        };
        let kind = slot.declared_kind().or_else(|| {
            if self.vector_projection(path).is_some() {
                Some(ValueKind::F64)
            } else if let InspectedValue::Public(value) = value {
                (value != &UiValue::Null).then(|| crate::expr::value_kind(value))
            } else {
                None
            }
        });
        let mut dependencies: Vec<_> = self.diagnostic_dependencies(path).collect();
        let mut dependents: Vec<_> = self.path_dependents(path).collect();
        dependencies.sort_unstable();
        dependencies.dedup();
        dependents.sort_unstable();
        dependents.dedup();
        let dropped = self.dropped_mounts.pending_tokens();
        let mut subscribers = Vec::new();
        for (&tree, partition) in &self.trees {
            if !partition.removed.is_live() {
                continue;
            }
            if let Some(readers) = partition.subs.paths.get(&path) {
                subscribers.extend(
                    readers
                        .direct
                        .iter()
                        .chain(readers.selectors.values().flatten())
                        .filter_map(|&(id, _)| {
                            let binding = &partition.subs.bindings[id];
                            if dropped.contains(&binding.owner)
                                || live_tree.is_some_and(|live| {
                                    live.id() == tree && live.kind(binding.node).is_none()
                                })
                            {
                                return None;
                            }
                            Some(BindingSubscriber {
                                tree,
                                node: binding.node,
                                property: binding.prop.as_str(),
                            })
                        }),
                );
            }
        }
        subscribers.sort_unstable();
        subscribers.dedup();
        Some(PathInspection {
            id: path,
            name: self.resolve_path(path),
            origin: slot.origin,
            kind,
            value,
            dependencies,
            dependents,
            subscribers,
            revision: matches!(value, InspectedValue::Public(_)).then_some(slot.revision),
            writable: !redacted && self.check_inspection_write_route(path).is_ok(),
        })
    }

    /// Treats secret inputs, projections of secret sources, and transitive computed reads as
    /// private. Unknown or retired IDs are also redacted so delayed event payloads fail closed.
    pub fn is_diagnostic_redacted(&self, path: PathId) -> bool {
        self.state.is_redacted(path)
    }

    /// Applies a direct diagnostic write using the store's local/host source contracts.
    /// An untyped source with a current non-null value keeps its storage kind. Returns
    /// `Ok(false)` for an accepted write that leaves the published value unchanged.
    pub fn edit_inspected_path(
        &mut self,
        path: PathId,
        value: UiValue,
    ) -> Result<bool, InspectionWriteError> {
        self.edit_inspected_path_at_revision(path, None, value)
    }

    /// Applies an inspection write if the value revision still matches the draft's baseline.
    /// A stale revision rejects an edit even if the proposed value equals the current value.
    pub fn edit_inspected_path_if_revision(
        &mut self,
        path: PathId,
        expected_revision: u64,
        value: UiValue,
    ) -> Result<bool, InspectionWriteError> {
        self.edit_inspected_path_at_revision(path, Some(expected_revision), value)
    }

    fn edit_inspected_path_at_revision(
        &mut self,
        path: PathId,
        expected_revision: Option<u64>,
        value: UiValue,
    ) -> Result<bool, InspectionWriteError> {
        self.reap_dropped_mounts();
        let slot = self.slot(path).ok_or(InspectionWriteError::UnknownPath)?;
        if self.is_diagnostic_redacted(path) {
            return Err(InspectionWriteError::Redacted);
        }
        if expected_revision.is_some_and(|revision| revision != slot.revision) {
            return Err(InspectionWriteError::RevisionConflict);
        }
        self.check_inspection_write_route(path)?;
        let inferred_kind = match slot.declared_kind() {
            Some(_) => None,
            None if self.vector_projection(path).is_some() => Some(ValueKind::F64),
            None => self.path_kind(path),
        };
        let mut staged = StagedWrites::default();
        self.stage_value(&mut staged, path, value, inferred_kind)?;
        Ok(self.publish_staged_writes(staged))
    }

    fn check_inspection_write_route(&self, path: PathId) -> Result<(), InspectionWriteError> {
        if !self.is_writable(path) {
            return Err(InspectionWriteError::ReadOnly);
        }
        let source = self.row_source_path(path);
        if self
            .local_edits
            .keys()
            .any(|&(active, _)| self.row_source_path(active) == source)
        {
            return Err(InspectionWriteError::ActiveEdit);
        }
        Ok(())
    }

    pub(crate) fn diagnostic_dependencies(
        &self,
        path: PathId,
    ) -> impl Iterator<Item = PathId> + '_ {
        self.state.privacy_dependencies(path)
    }

    pub(crate) fn diagnostic_binding_value(
        &self,
        tree: TreeId,
        node: NodeId,
        expr: &BindingExpr,
        limit: Option<usize>,
    ) -> Option<UiValue> {
        if expr
            .dependencies()
            .any(|path| self.is_diagnostic_redacted(path))
        {
            return None;
        }
        self.state
            .eval_binding(
                expr,
                &mut EvalScratch::default(),
                None,
                (limit.unwrap_or(usize::MAX), self.layout_sample(tree, node)),
            )
            .ok()
    }

    pub(crate) fn diagnostic_binding_pending(
        &self,
        tree: TreeId,
        node: NodeId,
        property: &str,
    ) -> bool {
        let Some(partition) = self.trees.get(&tree) else {
            return false;
        };
        partition
            .nodes
            .get(node)
            .into_iter()
            .flat_map(|node| &node.bindings)
            .any(|&id| {
                let binding = &partition.subs.bindings[id];
                binding.prop == property
                    && (!matches!(binding.pending, None | Some(Refresh::Unchanged))
                        || binding.selector.as_ref().is_some_and(|(path, _)| {
                            partition.subs.selected_before.contains_key(path)
                        }))
            })
    }
}
