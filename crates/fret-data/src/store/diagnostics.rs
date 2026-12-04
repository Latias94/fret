use fret_core::{NodeId, TreeId};
use rustc_hash::FxHashSet;
use smallvec::SmallVec;
use thiserror::Error;

use super::{BindingExpr, DataStore, EvalScratch, PathState, Refresh, StagedWrites};
use crate::value::{PathId, PathOrigin, UiValue, ValueKind, value_is_finite};

/// A diagnostic view of the last published value and direct graph edges of one store path.
#[derive(Debug, PartialEq)]
pub struct PathInspection<'a> {
    pub id: PathId,
    /// Synthetic row and vector projections have an ID and no name.
    pub name: Option<&'a str>,
    pub origin: PathOrigin,
    /// The declared kind, or the current non-null kind of a public untyped path.
    pub kind: Option<ValueKind>,
    pub value: InspectedValue<'a>,
    pub dependencies: Vec<PathId>,
    pub dependents: Vec<PathId>,
    pub subscribers: Vec<BindingSubscriber<'a>>,
    /// Omitted for redacted and uninitialized values.
    pub revision: Option<u64>,
    pub writable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InspectedValue<'a> {
    Public(&'a UiValue),
    Redacted,
    Uninitialized,
}

/// A retained node property that reads this path, including selector-bucket subscriptions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct BindingSubscriber<'a> {
    pub tree: TreeId,
    pub node: NodeId,
    pub property: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum InspectionWriteError {
    #[error("this path no longer exists")]
    UnknownPath,
    #[error("this path is private")]
    Redacted,
    #[error("this path is read-only")]
    ReadOnly,
    #[error("an active edit owns this path")]
    ActiveEdit,
    #[error("expected {expected:?}, received {actual:?}")]
    TypeMismatch {
        expected: ValueKind,
        actual: ValueKind,
    },
    #[error("this path requires finite numeric values")]
    NonFinite,
    #[error("the backing value rejected this projected edit")]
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
                    (!self.is_diagnostic_redacted(id)).then_some(&self.state.values[index]),
                )
            })
    }

    /// Inspects a named path or anonymous projection in the current reactive graph.
    pub fn inspect_path(&self, path: PathId) -> Option<PathInspection<'_>> {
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
                (value != &UiValue::Null).then(|| ValueKind::from(value))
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
                        .map(|&(id, _)| {
                            let binding = &partition.subs.bindings[id];
                            BindingSubscriber {
                                tree,
                                node: binding.node,
                                property: binding.prop.as_str(),
                            }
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
        let mut pending = SmallVec::<[PathId; 8]>::from_slice(&[path]);
        let mut visited = FxHashSet::default();
        while let Some(path) = pending.pop() {
            let Some(slot) = self.slot(path) else {
                return true;
            };
            if slot.secret.is_some() {
                return true;
            }
            let mut deps = self.diagnostic_dependencies(path).peekable();
            if deps.peek().is_some() && visited.insert(path) {
                pending.extend(deps);
            }
        }
        false
    }

    /// Applies a direct diagnostic write using the store's local/host source contracts.
    /// An untyped source with a current non-null value keeps its storage kind. Returns
    /// `Ok(false)` for an accepted write that leaves the published value unchanged.
    pub fn edit_inspected_path(
        &mut self,
        path: PathId,
        value: UiValue,
    ) -> Result<bool, InspectionWriteError> {
        self.reap_dropped_mounts();
        let slot = self.slot(path).ok_or(InspectionWriteError::UnknownPath)?;
        if self.is_diagnostic_redacted(path) {
            return Err(InspectionWriteError::Redacted);
        }
        self.check_inspection_write_route(path)?;
        if !value_is_finite(&value) {
            return Err(InspectionWriteError::NonFinite);
        }
        let actual = ValueKind::from(&value);
        let declared = slot.declared_kind();
        let mismatch = if let Some(expected) = declared {
            (!self.accepts(path, actual)).then_some(expected)
        } else if self.vector_projection(path).is_some() {
            (!matches!(actual, ValueKind::I64 | ValueKind::U64 | ValueKind::F64))
                .then_some(ValueKind::F64)
        } else {
            self.path_kind(path).filter(|&expected| expected != actual)
        };
        if let Some(expected) = mismatch {
            return Err(InspectionWriteError::TypeMismatch { expected, actual });
        }
        let mut staged = StagedWrites::default();
        self.stage_value(&mut staged, path, value)
            .map_err(|_| InspectionWriteError::InvalidProjection)?;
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
            .any(|&active| self.row_source_path(active) == source)
        {
            return Err(InspectionWriteError::ActiveEdit);
        }
        Ok(())
    }

    pub(crate) fn diagnostic_dependencies(
        &self,
        path: PathId,
    ) -> impl Iterator<Item = PathId> + '_ {
        self.slot(path)
            .and_then(|slot| slot.computed.as_deref())
            .into_iter()
            .flat_map(|computed| computed.expr.dependencies())
            .chain(
                self.slot(path)
                    .and_then(|slot| slot.state_default.as_deref())
                    .into_iter()
                    .flat_map(|expr| expr.dependencies()),
            )
            .chain(self.state.projection_parent(path))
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
