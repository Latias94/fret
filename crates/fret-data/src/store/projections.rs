//! Keyed rows, value lenses, and projected paths.

use super::*;

pub(super) type ProjectionUpdates = SmallVec<[(PathId, UiValue, PathId); 4]>;
pub(super) type RowLists = FxHashMap<SmolStr, FxHashMap<ValueKey, RowFields>>;
pub(super) type RowKeyFields = SmallVec<[SmolStr; 1]>;
pub(crate) type RowWatches = FxHashMap<PathId, RowKeyFields>;

#[derive(Default)]
pub(super) struct RowFields {
    index: Option<usize>,
    pub(super) paths: FxHashMap<(MountToken, SmolStr), PathId>,
}

#[derive(Clone)]
pub(super) struct RowProjection {
    pub(super) list: PathId,
    pub(super) key_field: SmolStr,
    pub(super) key: ValueKey,
    pub(super) field: SmolStr,
    pub(super) owner: MountToken,
}
impl RowProjection {
    pub(super) fn writes_key(&self) -> bool {
        self.field.is_empty()
            || field_covers(&self.field, &self.key_field)
            || field_covers(&self.key_field, &self.field)
    }
}

fn field_covers(parent: &str, field: &str) -> bool {
    field == parent
        || field
            .strip_prefix(parent)
            .is_some_and(|tail| tail.starts_with('.'))
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ValueField {
    pub(crate) ordinal: usize,
    pub(crate) name: Option<SmolStr>,
}

impl ValueField {
    pub(super) fn get<'a>(&self, value: &'a UiValue) -> Option<&'a UiValue> {
        match value {
            UiValue::List(values) => values.get(self.ordinal),
            UiValue::Object(values) => values.get(self.name.as_deref()?),
            _ => None,
        }
    }

    pub(crate) fn replace(
        fields: &[Self],
        mut value: UiValue,
        replacement: UiValue,
    ) -> Option<UiValue> {
        let mut destination = &mut value;
        for (index, field) in fields.iter().enumerate() {
            destination = match destination {
                UiValue::List(values) => Arc::make_mut(values).get_mut(field.ordinal)?,
                UiValue::Object(values) => Arc::make_mut(values).get_mut(field.name.as_deref()?)?,
                vector if index + 1 == fields.len() && vector.as_vector().is_some() => {
                    *vector =
                        VectorChannel::from_index(field.ordinal)?.merge(vector, &replacement)?;
                    return Some(value);
                }
                _ => return None,
            };
        }
        *destination = replacement;
        Some(value)
    }
}

pub(super) struct ValueLens {
    pub(super) owner: Option<MountToken>,
    pub(super) base: PathId,
    pub(super) fields: SmallVec<[ValueField; 2]>,
}

impl ValueLens {
    pub(super) fn vector_input<'a>(
        &self,
        base: &'a UiValue,
    ) -> Option<(&'a UiValue, VectorChannel)> {
        let (last, prefix) = self.fields.split_last()?;
        let component = VectorChannel::from_index(last.ordinal)?;
        let value = prefix
            .iter()
            .try_fold(base, |value, field| field.get(value))?;
        value.as_vector()?.get(component.index())?;
        Some((value, component))
    }
}

impl DataStore {
    /// Projects a field of a uniquely keyed list row into an interned path. `index` describes
    /// the row's current position. An empty `field` reads the whole row. A projection's write
    /// policy follows its source. Whole rows and fields overlapping the key are read-only.
    pub fn project_row(
        &mut self,
        list: PathId,
        key_field: &str,
        key: &ValueKey,
        index: usize,
        field: &str,
    ) -> Option<PathId> {
        self.reap_dropped_mounts();
        let origin = self.origin(list)?;
        let row = value_at(self.state.value_slots(), list)
            .as_list()?
            .get(index)?;
        if row_key(row, key_field).as_ref() != Some(key) {
            return None;
        }
        let value = row_field(row, field).cloned().unwrap_or(Null);
        let owner = self
            .journal
            .as_ref()
            .map_or(MountToken::default(), |j| j.mount);
        let fields = self
            .state
            .rows
            .entry(list)
            .or_default()
            .entry(key_field.into())
            .or_default()
            .entry(key.clone())
            .or_insert_with(|| RowFields {
                index: Some(index),
                ..RowFields::default()
            });
        let field = SmolStr::new(field);
        let path = if let Some(&path) = fields.paths.get(&(owner, field.clone())) {
            path
        } else {
            let (path, slot) = self.state.interner.insert_anonymous();
            fields.paths.insert((owner, field.clone()), path);
            self.state.projections.insert(
                path,
                RowProjection {
                    list,
                    key_field: key_field.into(),
                    key: key.clone(),
                    field,
                    owner,
                },
            );
            self.init_path_slot(
                path,
                slot,
                PathState {
                    origin,
                    initialized: true,
                    ..PathState::default()
                },
                value,
            );
            path
        };
        if let Some(journal) = &mut self.journal {
            journal.projected.insert(path);
        }
        Some(path)
    }

    /// Describes a projected write for hosts that own the underlying list.
    pub fn row_projection(&self, path: PathId) -> Option<(PathId, &str, &ValueKey, &str)> {
        let projection = self.state.projections.get(&path)?;
        Some((
            projection.list,
            &projection.key_field,
            &projection.key,
            &projection.field,
        ))
    }

    /// Returns the named backing path, including for a synthetic row projection.
    pub fn row_source_path(&self, path: PathId) -> PathId {
        self.state
            .row_source_path(self.value_lenses.get(&path).map_or(path, |lens| lens.base))
    }

    /// Resolves a projected row field into its backing list, row index, and field name.
    pub fn row_field_binding(&self, path: PathId) -> Option<(PathId, usize, &str)> {
        let lens = self.value_lenses.get(&path)?;
        let [row, field] = lens.fields.as_slice() else {
            return None;
        };
        row.name
            .is_none()
            .then_some((lens.base, row.ordinal, field.name.as_deref()?))
    }

    pub(crate) fn register_mount_row_writer(&mut self, mount: MountToken, source: PathId) -> bool {
        self.slot(source).is_some()
            && self
                .mounts
                .get_mut(&mount)
                .is_some_and(|mount| mount.transactional_row_sources.insert(source))
    }

    pub(crate) fn registered_row_writer(&self, projection: PathId, source: PathId) -> bool {
        self.state
            .projections
            .get(&projection)
            .and_then(|row| self.mounts.get(&row.owner))
            .is_some_and(|mount| mount.transactional_row_sources.contains(&source))
    }

    pub(crate) fn projected_host_source(&self, path: PathId) -> Option<PathId> {
        let base = self.vector_projection(path).map_or(path, |(base, _)| base);
        if self.row_projection(base).is_some() {
            let host = self.row_source_path(base);
            return (self.origin(path) == Some(Host) || self.registered_row_writer(base, host))
                .then_some(host);
        }
        let (host, _, _) = self.row_field_binding(path)?;
        let lens = self.value_lenses.get(&path)?;
        let owner = self.mounts.get(&lens.owner?)?;
        let parent = owner
            .bundle_parent
            .and_then(|parent| self.mounts.get(&parent));
        (self.origin(host) == Some(Host)
            || parent
                .unwrap_or(owner)
                .transactional_row_sources
                .contains(&host))
        .then_some(host)
    }

    /// Returns the base value path and component backing a controller's scalar path.
    pub fn vector_projection(&self, path: PathId) -> Option<(PathId, VectorChannel)> {
        let &(base, channel, _) = self.state.channels.get(&path)?;
        if self.value_lenses.contains_key(&path)
            && self
                .public_value(base)?
                .as_vector()?
                .get(channel.index())
                .is_none()
        {
            return None;
        }
        Some((base, channel))
    }

    pub(crate) fn project_channel(
        &mut self,
        base: PathId,
        channel: VectorChannel,
    ) -> Option<PathId> {
        let origin = self.origin(base)?;
        let owner = self.journal.as_ref()?.mount;
        let value = self
            .public_value(base)
            .and_then(|value| channel.project(value));
        let readers = self.state.channel_readers.entry(base).or_default();
        let path = if let Some(&path) = readers.get(&(channel, owner)) {
            path
        } else {
            let (path, slot) = self.state.interner.insert_anonymous();
            readers.insert((channel, owner), path);
            self.state.channels.insert(path, (base, channel, owner));
            self.init_path_slot(
                path,
                slot,
                PathState {
                    origin,
                    initialized: true,
                    ..Default::default()
                },
                value.unwrap_or(Null),
            );
            path
        };
        self.journal.as_mut()?.projected.insert(path);
        Some(path)
    }

    /// Releases projections that the mount's completed expansion no longer references.
    pub(crate) fn finish_rows(&mut self, tree: &UiTree, token: MountToken) {
        let Some(mount) = self.mounts.get_mut(&token) else {
            return;
        };
        let next = mem::take(&mut mount.next_projections);
        let previous = mem::replace(&mut mount.projected, next);
        let retired: SmallVec<[_; 4]> = previous.difference(&mount.projected).copied().collect();
        if retired.is_empty() {
            return;
        }
        let pending = self.queued_projections(tree);
        for path in retired {
            if pending.contains(&path) {
                self.hold_projection(tree.id(), path);
            } else {
                self.retire_projection(path);
            }
        }
    }

    /// Keeps only projections still needed to deliver edits queued by unmounting.
    pub(crate) fn preserve_unmount_edits(&mut self, tree: &UiTree, token: MountToken) {
        let pending = self.queued_projections(tree);
        let Some(mount) = self.mounts.get_mut(&token) else {
            return;
        };
        let held: SmallVec<[_; 4]> = pending
            .into_iter()
            .filter(|path| mount.projected.remove(path) | mount.next_projections.remove(path))
            .collect();
        for path in held {
            self.hold_projection(tree.id(), path);
        }
    }

    pub(super) fn queued_projections(&self, tree: &UiTree) -> FxHashSet<PathId> {
        let open = self
            .published_begins
            .iter()
            .filter(|(key, _)| key.0 == tree.id())
            .flat_map(|(_, begins)| begins.iter().map(|begin| &begin.action));
        let deferred = self
            .deferred_frame_actions
            .get(&tree.id())
            .into_iter()
            .flat_map(|staged| staged.actions.iter().map(|item| &item.action));
        let mut pending =
            self.action_projections(tree.pending_actions().iter().chain(open).chain(deferred));
        let writer_paths = tree
            .queued_authored_input()
            .1
            .iter()
            .filter_map(|stamp| stamp.edit.as_ref()?.writer)
            .chain(
                self.published_begins
                    .iter()
                    .filter(|(key, _)| key.0 == tree.id())
                    .flat_map(|(_, begins)| begins.iter().filter_map(|begin| begin.writer)),
            );
        for writer in writer_paths {
            match writer {
                WriterAuthority::HostPath(path)
                | WriterAuthority::ProjectedHostPath { local: path, .. }
                | WriterAuthority::MountedLocalPath(path) => {
                    self.collect_projection_paths(path, &mut pending)
                }
                _ => {}
            }
        }
        if let Some(batch) = &self.batch {
            pending.extend(&batch.action_projections);
        }
        pending
    }

    fn action_projections<'a>(
        &self,
        actions: impl IntoIterator<Item = &'a UiAction>,
    ) -> FxHashSet<PathId> {
        let mut pending = FxHashSet::default();
        for action in actions {
            if let UiAction::SetPath { path, .. } = action {
                self.collect_projection_paths(*path, &mut pending);
            }
        }
        pending
    }

    fn collect_projection_paths(&self, mut path: PathId, pending: &mut FxHashSet<PathId>) {
        loop {
            let lens = self.value_lenses.get(&path);
            let Some(parent) = lens
                .map(|lens| lens.base)
                .or_else(|| self.state.projection_parent(path))
            else {
                break;
            };
            if !pending.insert(path) {
                break;
            }
            if lens.is_some() && self.origin(parent) == Some(Local) {
                pending.insert(parent);
            }
            path = parent;
        }
    }

    pub(crate) fn hold_staged_action_projections<'a>(
        &mut self,
        tree: &'a UiTree,
        actions: impl Iterator<Item = &'a UiAction>,
    ) {
        let pending = self.action_projections(actions.chain(tree.pending_actions()));
        if let Some(batch) = &mut self.batch {
            batch.action_projections.extend(pending);
        }
    }

    pub(super) fn hold_projection(&mut self, tree: TreeId, path: PathId) {
        self.state.detach_projection_owner(path);
        self.retiring_projections
            .entry(tree)
            .or_default()
            .insert(path);
    }

    pub(crate) fn release_delivered_projections(&mut self, tree: &UiTree) {
        let Some(retiring) = self.retiring_projections.remove(&tree.id()) else {
            return;
        };
        let pending = self.queued_projections(tree);
        for path in retiring {
            if pending.contains(&path) {
                self.retiring_projections
                    .entry(tree.id())
                    .or_default()
                    .insert(path);
            } else {
                self.retire_projection(path);
            }
        }
    }

    pub(super) fn retire_projection(&mut self, path: PathId) {
        self.retire_local_path(path);
        self.reset_source(path);
        self.state.forget_projection(path);
        self.remove_path_slot(path);
    }

    pub(super) fn remove_path_slot(&mut self, path: PathId) {
        self.bundle_changes.changed(path);
        if let Some(lens) = self.value_lenses.remove(&path) {
            self.state.forget_projection(path);
            if let Entry::Occupied(mut entry) = self.nested_vector_readers.entry(lens.base) {
                entry.get_mut().retain(|reader| *reader != path);
                if entry.get().is_empty() {
                    entry.remove();
                }
            }
        }
        self.state.topology.remove(&path);
        let index = self.state.interner.remove(path, true);
        self.state.paths[index] = PathState::default();
        self.state.values.replace(index, Null);
        if let Some(attributions) = &mut self.attributions {
            attributions.remove(path);
        }
    }

    pub(super) fn set_row_field(
        &mut self,
        mut path: PathId,
        mut value: UiValue,
        source: Option<(WriteSource, Option<TransactionId>)>,
    ) -> bool {
        if !self.is_writable(path) || !value_is_finite(&value) {
            return false;
        }
        loop {
            let projection = &self.state.projections[&path];
            let Some(index) = self.state.row_index(projection) else {
                return false;
            };
            let UiValue::List(rows) = value_at(self.state.value_slots(), projection.list) else {
                return false;
            };
            let Some(row) = rows.get(index) else {
                return false;
            };
            let Ok(edited) = edit_row_field(row, &projection.field, value) else {
                return false;
            };
            let Some(edited) = edited else {
                let base = self.state.row_source_path(projection.list);
                if let Some(index) = self.state.interner.index(base) {
                    self.mark_state_edited(base, index);
                }
                return false;
            };
            if self.state.projections.contains_key(&projection.list) {
                let mut rows = rows.clone();
                Arc::make_mut(&mut rows)[index] = edited;
                path = projection.list;
                value = UiValue::List(rows);
                continue;
            }
            let list = projection.list;
            let projected_keys = self.state.rows[&list].keys();
            let watched_keys = self
                .row_watches
                .get(&list)
                .into_iter()
                .flat_map(|owners| owners.values().flatten());
            let rekeyed = projected_keys
                .chain(watched_keys)
                .any(|field| row_key(row, field) != row_key(&edited, field));
            let slot = self.state.interner.index(list).expect("live row list");
            let state = &self.state.paths[slot];
            if !state
                .extern_refs
                .as_ref()
                .and_then(|(contract, _)| contract.linked.as_ref())
                .into_iter()
                .chain(&state.local_type)
                .all(|ty| ty.accepts_list_item(&edited))
            {
                return false;
            }
            self.touch(list);
            self.mark_state_edited(list, slot);
            let Some(UiValue::List(rows)) = self.state.values.dynamic_mut(slot) else {
                return false;
            };
            Arc::make_mut(rows)[index] = edited;
            self.state.paths[slot].revision = self.state.paths[slot].revision.wrapping_add(1);
            let cause = self.source_write_attribution(list, source);
            self.value_changed_from(list, None, (!rekeyed).then_some(index), cause);
            return true;
        }
    }

    pub(crate) fn allocate_value_lens(
        &mut self,
        token: MountToken,
        base: PathId,
        fields: SmallVec<[ValueField; 2]>,
    ) -> Option<PathId> {
        let origin = self.origin(base)?;
        let _ = self.mounts.get(&token)?;
        let channel = match fields.as_slice() {
            [field] => VectorChannel::from_index(field.ordinal),
            _ => None,
        };
        let lens = ValueLens {
            owner: Some(token),
            base,
            fields,
        };
        let value = self
            .public_value(base)
            .and_then(|value| lens.vector_input(value))
            .and_then(|(value, channel)| channel.project(value))
            .unwrap_or(Null);
        let (path, index) = self.state.interner.insert_anonymous();
        self.init_path_slot(
            path,
            index,
            PathState {
                origin,
                ..Default::default()
            },
            value,
        );
        if let Some(channel) = channel {
            self.state
                .channel_readers
                .entry(base)
                .or_default()
                .insert((channel, token), path);
            self.state.channels.insert(path, (base, channel, token));
        } else if lens
            .fields
            .last()
            .is_some_and(|field| VectorChannel::from_index(field.ordinal).is_some())
        {
            self.nested_vector_readers
                .entry(base)
                .or_default()
                .push(path);
        }
        self.value_lenses.insert(path, lens);
        self.mounts.get_mut(&token)?.owned_paths.insert(path);
        Some(path)
    }
}

impl StoreState {
    pub(super) fn row_source_path(&self, mut path: PathId) -> PathId {
        while let Some(parent) = self.projection_parent(path) {
            path = parent;
        }
        path
    }

    pub(super) fn projection_parent(&self, path: PathId) -> Option<PathId> {
        self.channels
            .get(&path)
            .map(|&(base, ..)| base)
            .or_else(|| self.projections.get(&path).map(|row| row.list))
    }

    // Queued edits keep the old path until delivery, while a new mount expansion can create
    // a fresh projection for the same row or vector axis.
    pub(super) fn detach_projection_owner(&mut self, path: PathId) {
        let detached = MountToken(next_id());
        if let Some((base, channel, owner)) = self.channels.get_mut(&path) {
            let readers = self
                .channel_readers
                .get_mut(base)
                .expect("live vector projection");
            readers.remove(&(*channel, *owner));
            readers.insert((*channel, detached), path);
            *owner = detached;
        } else if let Some(projection) = self.projections.get_mut(&path) {
            let fields = self
                .rows
                .get_mut(&projection.list)
                .and_then(|lists| lists.get_mut(&projection.key_field))
                .and_then(|keys| keys.get_mut(&projection.key))
                .expect("live row projection");
            fields
                .paths
                .remove(&(projection.owner, projection.field.clone()));
            fields
                .paths
                .insert((detached, projection.field.clone()), path);
            projection.owner = detached;
        }
    }

    pub(super) fn staged_projection(
        &self,
        mut path: PathId,
        values: &FxHashMap<PathId, UiValue>,
    ) -> Option<UiValue> {
        let mut projections = SmallVec::<[PathId; 8]>::new();
        loop {
            if let Some(value) = values.get(&path) {
                return Some(
                    projections
                        .into_iter()
                        .rev()
                        .fold(value.clone(), |value, path| {
                            self.project_staged_value(path, &value)
                        }),
                );
            }
            projections.push(path);
            path = self.projection_parent(path)?;
        }
    }

    pub(super) fn project_staged_value(&self, path: PathId, value: &UiValue) -> UiValue {
        if let Some(&(_, channel, _)) = self.channels.get(&path) {
            return channel.project(value).unwrap_or(Null);
        }
        let projection = &self.projections[&path];
        let field = value.as_list().and_then(|rows| {
            let index = unique_row_index(rows, &projection.key_field, &projection.key)?;
            row_field(&rows[index], &projection.field)
        });
        field.cloned().unwrap_or(Null)
    }

    pub(super) fn row_index(&self, projection: &RowProjection) -> Option<usize> {
        let index = self
            .rows
            .get(&projection.list)?
            .get(&projection.key_field)?
            .get(&projection.key)?
            .index
            .filter(|&index| index != usize::MAX)?;
        let row = value_at(self.value_slots(), projection.list)
            .as_list()?
            .get(index)?;
        (row_key(row, &projection.key_field).as_ref() == Some(&projection.key)).then_some(index)
    }

    pub(super) fn forget_projection(&mut self, path: PathId) {
        if let Some((base, channel, owner)) = self.channels.remove(&path) {
            let readers = self
                .channel_readers
                .get_mut(&base)
                .expect("live vector projection");
            readers.remove(&(channel, owner));
            if readers.is_empty() {
                self.channel_readers.remove(&base);
            }
            return;
        }
        let Some(projection) = self.projections.remove(&path) else {
            return;
        };
        let lists = self
            .rows
            .get_mut(&projection.list)
            .expect("row projections");
        let keys = lists
            .get_mut(&projection.key_field)
            .expect("projected key field");
        let row = keys.get_mut(&projection.key).expect("projected row");
        row.paths.remove(&(projection.owner, projection.field));
        if row.paths.is_empty() {
            keys.remove(&projection.key);
        }
        if keys.is_empty() {
            lists.remove(&projection.key_field);
        }
        if lists.is_empty() {
            self.rows.remove(&projection.list);
        }
    }

    pub(super) fn projected_values(
        &mut self,
        list: PathId,
        index: Option<usize>,
    ) -> SmallVec<[(PathId, UiValue); 4]> {
        let mut updates = SmallVec::new();
        let Some(lists) = self.rows.get_mut(&list) else {
            return updates;
        };
        let slot = self.interner.index(list).expect("row source path");
        let rows = self.values[slot].as_list().unwrap_or_default();
        for (key_field, keys) in lists {
            if let Some(index) = index {
                let row = &rows[index];
                if let Some(fields) = row_key(row, key_field).and_then(|key| keys.get(&key))
                    && fields.index == Some(index)
                {
                    collect_row_fields(fields, Some(row), &mut updates);
                }
            } else {
                refresh_row_indices(rows, key_field, keys);
                for fields in keys.values() {
                    collect_row_fields(
                        fields,
                        fields.index.and_then(|idx| rows.get(idx)),
                        &mut updates,
                    );
                }
            }
        }
        updates
    }
}

pub(super) fn edit_row_field(
    row: &UiValue,
    field: &str,
    value: UiValue,
) -> Result<Option<UiValue>, InspectionWriteError> {
    if row_field(row, field).is_some_and(|old| values_equal(old, &value)) {
        return Ok(None);
    }
    let mut edited = row.clone();
    replace_row_field(&mut edited, field, value)
        .then_some(Some(edited))
        .ok_or(InspectionWriteError::InvalidProjection)
}

pub(super) fn refresh_row_indices(
    rows: &[UiValue],
    key_field: &str,
    keys: &mut FxHashMap<ValueKey, RowFields>,
) {
    for fields in keys.values_mut() {
        fields.index = None;
    }
    for (index, row) in rows.iter().enumerate() {
        if let Some(fields) = row_key(row, key_field).and_then(|key| keys.get_mut(&key)) {
            fields.index = Some(if fields.index.is_none() {
                index
            } else {
                usize::MAX
            });
        }
    }
}

fn collect_row_fields(
    fields: &RowFields,
    row: Option<&UiValue>,
    updates: &mut SmallVec<[(PathId, UiValue); 4]>,
) {
    updates.extend(fields.paths.iter().map(|((_, field), &path)| {
        let value = row
            .and_then(|row| row_field(row, field))
            .cloned()
            .unwrap_or(Null);
        (path, value)
    }));
}
