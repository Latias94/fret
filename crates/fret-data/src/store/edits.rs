//! Local controller edits and settlement.

use super::*;

pub(super) type LocalAddress = (PathId, Option<VectorChannel>);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct LocalEditOwner {
    pub(super) tree: TreeId,
    source: NodeId,
    seat: SeatId,
    tx: TransactionId,
}

#[derive(Clone)]
pub(super) struct LocalEdit {
    pub(super) owner: LocalEditOwner,
    occupant: Option<OccupantId>,
    baseline: UiValue,
    version_path: PathId,
    revision: u64,
    current: UiValue,
}

impl DataStore {
    pub(crate) fn pool_defaults(&mut self, token: MountToken) -> Option<Box<[(PathId, UiValue)]>> {
        if self.has_structural_reads(token) {
            return None;
        }
        let mount = self.mounts.get(&token)?;
        let mut defaults: Vec<_> = mount
            .sources
            .definitions
            .state
            .union(&mount.owned_paths)
            .filter(|&&path| self.origin(path) == Some(Local) && self.is_writable(path))
            .filter_map(|&path| Some((path, self.public_value(path)?.clone())))
            .collect();
        defaults.sort_unstable_by_key(|(path, _)| path.0);
        self.mounts.get_mut(&token)?.pooled = true;
        Some(defaults.into_boxed_slice())
    }

    pub(crate) fn retire_pooled_edits(
        &mut self,
        tree: &mut UiTree,
        paths: impl IntoIterator<Item = PathId>,
    ) {
        let retired: FxHashSet<_> = paths.into_iter().collect();
        if retired.is_empty() {
            return;
        }
        let state = &self.state;
        let belongs = |path| retired.contains(&state.row_source_path(path));
        self.local_edits.retain(|&(path, _), _| !belongs(path));
        tree.retire_queued_path_edits(|_, path| belongs(path));
    }

    pub(crate) fn cancel_mount_edits(&mut self, tree: &mut UiTree, owns: impl Fn(NodeId) -> bool) {
        let tree_id = tree.id();
        self.local_edits
            .retain(|_, edit| edit.owner.tree != tree_id || !owns(edit.owner.source));
        tree.retire_queued_path_edits(|source, _| owns(source));
    }

    pub(crate) fn route_publication_action(
        &mut self,
        tree: &UiTree,
        action: &PublishedAction,
        proposal: Option<&CoreEditProposal>,
    ) -> (Option<UiAction>, Option<SettlementOutcome>) {
        self.route_edit(
            tree.id(),
            action.action.clone(),
            action.writer,
            action.occupant,
            proposal,
        )
    }

    pub(crate) fn retire_local_edit_occupants(&mut self, tree: &UiTree) {
        self.local_edits.retain(|_, edit| {
            edit.owner.tree != tree.id()
                || edit
                    .occupant
                    .is_none_or(|occupant| occupant.is_live_in(tree))
                || tree.pending_actions().iter().any(|action| {
                    matches!(action, UiAction::SetPath {
                        source, seat, tx, phase: EditPhase::Cancel, ..
                    } if (*source, *seat, *tx) == (edit.owner.source, edit.owner.seat, edit.owner.tx))
                })
        });
    }

    pub(super) fn route_edit(
        &mut self,
        tree: TreeId,
        action: UiAction,
        writer: Option<WriterAuthority>,
        occupant: Option<OccupantId>,
        proposal: Option<&CoreEditProposal>,
    ) -> (Option<UiAction>, Option<SettlementOutcome>) {
        use SettlementOutcome::Rejected;
        let UiAction::SetPath {
            source,
            path,
            mode,
            phase,
            source_kind,
            reason,
            seat,
            surface,
            tx,
            channel,
        } = action
        else {
            return (Some(action), None);
        };
        self.reap_dropped_mounts();
        let selected_writer = writer.unwrap_or_else(|| self.writer_authority(path));
        let (base, selected) = self.canonical_local_address(path, channel);
        let (bound, host) = match selected_writer {
            WriterAuthority::HostPath(bound)
            | WriterAuthority::ProjectedHostPath { local: bound, .. } => (bound, true),
            WriterAuthority::MountedLocalPath(bound) => (bound, false),
            _ => return (None, (phase == EditPhase::Commit).then_some(Rejected)),
        };
        let retiring_host_edit = host
            && phase == EditPhase::Cancel
            && (writer.is_some()
                || self
                    .retiring_projections
                    .get(&tree)
                    .is_some_and(|paths| paths.contains(&bound)));
        if (bound != path && self.canonical_local_address(bound, None) != (base, selected))
            || (!retiring_host_edit
                && (!self.is_writable(path) || self.writer_authority(bound) != selected_writer))
        {
            return (None, (phase == EditPhase::Commit).then_some(Rejected));
        }
        match &mode {
            EditMode::RelativeDelta(operand) | EditMode::ScaleRatio(operand)
                if !operand.is_finite() =>
            {
                return (None, Some(Rejected));
            }
            EditMode::Absolute(value) if phase != EditPhase::Cancel => {
                let limit = self
                    .trees
                    .get(&tree)
                    .and_then(|tree| tree.nodes.get(source))
                    .and_then(|node| node.max_string_bytes);
                let valid = if let Some(channel) = selected {
                    self.public_value(base)
                        .and_then(|vector| channel.merge(vector, value))
                        .is_some_and(|value| self.can_set_value(base, &value))
                } else {
                    self.can_set_value(path, value)
                };
                if limit.is_some_and(|max| !value.strings_fit(max)) || !valid {
                    return (None, (phase == EditPhase::Commit).then_some(Rejected));
                }
            }
            _ => {}
        }
        if host {
            let (base, mode) = if let Some(lens) = self.value_lenses.get(&path)
                && selected.is_none()
                && !matches!(selected_writer, WriterAuthority::ProjectedHostPath { .. })
            {
                let proposal = self
                    .public_value(path)
                    .and_then(|current| mode.apply_to(current))
                    .and_then(|value| {
                        ValueField::replace(
                            &lens.fields,
                            self.public_value(lens.base)?.clone(),
                            value,
                        )
                    })
                    .filter(|value| self.can_set_value(lens.base, value));
                let mode = match proposal {
                    Some(value) => EditMode::Absolute(value),
                    None if phase == EditPhase::Cancel => mode,
                    None => return (None, (phase == EditPhase::Commit).then_some(Rejected)),
                };
                (lens.base, mode)
            } else {
                (base, mode)
            };
            return (
                Some(UiAction::SetPath {
                    source,
                    path: base,
                    mode,
                    phase,
                    source_kind,
                    reason,
                    seat,
                    surface,
                    tx,
                    channel: selected,
                }),
                None,
            );
        }
        let version_path = match selected_writer {
            WriterAuthority::MountedLocalPath(bound) => bound,
            _ => path,
        };
        let owner = LocalEditOwner {
            tree,
            source,
            seat,
            tx,
        };
        (
            None,
            self.route_local_edit(
                (base, selected),
                version_path,
                (owner, occupant),
                phase,
                mode,
                proposal,
            ),
        )
    }

    fn canonical_local_address(
        &self,
        path: PathId,
        channel: Option<VectorChannel>,
    ) -> LocalAddress {
        self.vector_projection(path)
            .map_or((path, channel), |(base, channel)| (base, Some(channel)))
    }

    fn equivalent_local_path(&self, mut left: PathId, mut right: PathId) -> bool {
        while left != right {
            let (Some(l), Some(r)) = (
                self.state.projections.get(&left),
                self.state.projections.get(&right),
            ) else {
                return false;
            };
            if l.key_field != r.key_field || l.key != r.key || l.field != r.field {
                return false;
            }
            (left, right) = (l.list, r.list);
        }
        true
    }

    fn active_local_address(&self, address: LocalAddress) -> Option<LocalAddress> {
        if self.local_edits.contains_key(&address) {
            return Some(address);
        }
        self.local_edits.keys().copied().find(|&(path, channel)| {
            (channel == address.1 || channel.is_none() || address.1.is_none())
                && self.equivalent_local_path(path, address.0)
        })
    }

    pub(super) fn retire_local_path(&mut self, path: PathId) {
        self.local_edits
            .retain(|&(base, _), edit| base != path && edit.version_path != path);
    }

    fn route_local_edit(
        &mut self,
        address: LocalAddress,
        version_path: PathId,
        (owner, occupant): (LocalEditOwner, Option<OccupantId>),
        phase: EditPhase,
        mode: EditMode,
        proposal: Option<&CoreEditProposal>,
    ) -> Option<SettlementOutcome> {
        use SettlementOutcome::*;
        let (path, channel) = address;
        let read = |store: &Self| {
            let base = if channel.is_some() {
                store.public_value(path)?
            } else {
                store.get(path)?
            };
            channel.map_or_else(|| Some(base.clone()), |channel| channel.project(base))
        };
        let current = read(self)?;
        let revision = self.revision(version_path)?;
        let active = self.active_local_address(address);
        let controller = proposal.is_some_and(|proposal| {
            matches!(proposal.writer, Some(WriterAuthority::MountedLocalPath(_)))
        });
        let capture = proposal.and_then(|proposal| proposal.address_revision);
        if let Some(journal) = &mut self.journal {
            let key = active.unwrap_or(address);
            journal
                .local_edits
                .entry(key)
                .or_insert_with(|| self.local_edits.get(&key).cloned());
        }
        if phase == EditPhase::Begin {
            if active.is_none()
                && capture.is_none_or(|captured| captured == revision)
                && (matches!(mode, EditMode::Absolute(_)) || mode.apply_to(&current).is_some())
            {
                self.local_edits.insert(
                    address,
                    LocalEdit {
                        owner,
                        occupant,
                        baseline: current.clone(),
                        version_path,
                        revision,
                        current,
                    },
                );
            }
            return None;
        }
        let value = if let Some(active) = active {
            let edit = &self.local_edits[&active];
            if edit.owner != owner || active.1 != channel {
                return (phase == EditPhase::Commit).then_some(Superseded);
            }
            let unchanged = edit.current == current
                && (self.revision(edit.version_path) == Some(edit.revision)
                    || channel.is_some() && self.vector_projection(edit.version_path).is_none());
            let value = if unchanged {
                match (phase, mode) {
                    (EditPhase::Cancel, _) if !controller => Some(edit.baseline.clone()),
                    (EditPhase::Cancel, _) | (EditPhase::Live, _) if controller => None,
                    (_, EditMode::Absolute(value)) => Some(value),
                    (_, mode) => mode.apply_to(&edit.baseline),
                }
            } else {
                None
            };
            if phase != EditPhase::Live {
                self.local_edits.remove(&active);
            }
            value
        } else if !controller && phase != EditPhase::Cancel {
            match mode {
                EditMode::Absolute(value) => Some(value),
                _ => None,
            }
        } else {
            None
        };
        let Some(value) = value else {
            return (phase == EditPhase::Commit).then_some(Superseded);
        };
        let merged = channel.map_or_else(
            || Some(value.clone()),
            |channel| channel.merge(self.public_value(path)?, &value),
        )?;
        if !self.can_set_value(path, &merged) {
            return (phase == EditPhase::Commit).then_some(Rejected);
        }
        let changed = self.set_from(
            path,
            merged.clone(),
            Some((WriteSource::Local, Some(owner.tx))),
        );
        let settled = changed
            || if channel.is_some() {
                self.public_value(path) == Some(&merged)
            } else {
                self.get(path) == Some(&merged)
            };
        if let Some(active) = active
            && let (Some(current), Some(revision)) = (read(self), self.revision(version_path))
            && let Some(edit) = self.local_edits.get_mut(&active)
        {
            edit.current = current;
            edit.revision = revision;
        }
        (phase == EditPhase::Commit).then(|| {
            if settled {
                Applied {
                    revision: self.revision(path).unwrap_or(revision),
                }
            } else {
                Rejected
            }
        })
    }

    /// Commits a controller edit to a UI-local path as a single store operation.
    /// The receipt is also returned for a valid identical-value write.
    pub fn commit_local_value(&mut self, path: PathId, value: UiValue) -> Option<u64> {
        self.reap_dropped_mounts();
        if self.origin(path) != Some(PathOrigin::Local)
            || !self.is_writable(path)
            || self
                .active_local_address(self.canonical_local_address(path, None))
                .is_some()
            || !self.can_set_value(path, &value)
        {
            return None;
        }
        let changed = self.set(path, value.clone());
        if changed || self.get(path) == Some(&value) {
            self.revision(self.vector_projection(path).map_or(path, |(base, _)| base))
        } else {
            None
        }
    }
}
