mod color;
mod rows;

use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicU64, Ordering},
};

use fret_core::{
    ActionId, EditMode, EditPhase, EventKind, InputEvent, InputResponse, NodeId, PathId,
    PointerButton, PointerId, SeatId, SurfaceOrigin, TransactionId, TreeError, UiAction, UiTree,
    input::{CursorIcon, DragPayload, DropZone, PointerCapture},
    layout::{EdgeInsets, Length},
    semantics::{SemanticsNode, SemanticsRole},
    value::VectorChannel,
};
use fret_data::{
    BlueprintError, DataStore, FieldKind, FieldMeta, MountId, UiBlueprint, UiReflect, UiSchema,
    UiValue as Value,
    patch::{EnvironmentScope, MountOptions, MountedBlueprint, patch_blueprint},
    reflect::ReflectedWrite,
    store::StoreId,
};
use smol_str::{SmolStr, format_smolstr};

use crate::{
    EditHistory, WIDGET_TAGS, Widgets,
    asset::{ASSET_CHOOSE_ACTION, ASSET_DRAG, AssetAssignment, AssetCatalog, AssetId, AssetPicker},
    color::Hsv,
    edit_history::{MergeMode, TransactionCoalescer},
};

use super::{
    BuiltInspector, CollectionEdit, Consensus, Field, InspectTarget, InspectorAction,
    InspectorEdit, InspectorError, InspectorReplayError, TargetId,
    document::{FieldState, Snapshot, SnapshotKind},
    edited_value, field_label,
};
use rows::{CollectionKind, Row, RowPaths, selection_rows, selection_source, shared_schema};

static NEXT_INSPECTOR: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub(super) struct Selection {
    mount: MountedBlueprint,
    store_id: StoreId,
    skin: UiBlueprint,
    schema: UiSchema,
    ids: Vec<TargetId>,
    epoch: u64,
    rows: Vec<Row>,
    row_paths: Vec<RowPaths>,
    asset_controls: HashMap<NodeId, usize>,
    collections: HashMap<SmolStr, CollectionKind>,
    label_width: PathId,
    color_swatch_action: PathId,
    label_heading: NodeId,
    divider: NodeId,
    resize: Option<LabelResize>,
    edit: TransactionCoalescer<EditOwner, Vec<FieldState>>,
    color_preview: Option<color::ColorPreview>,
    color_hints: HashMap<SmolStr, HashMap<TargetId, Hsv>>,
}

#[derive(Debug, Clone, Copy)]
struct LabelResize {
    pointer: PointerId,
    start: f64,
    width: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct EditOwner {
    source: NodeId,
    seat: SeatId,
    surface: SurfaceOrigin,
    tx: TransactionId,
}

impl BuiltInspector {
    /// Mounts the fields shared by `ids` with a caller-resolved Studio `PropertyRow` skin.
    /// The blueprint must expose `PropertyRow`, `PropertyGroup`, and `AssetReferenceField`
    /// from the official Studio component and supply its theme tokens. An exported
    /// `ScrubNumber` and `Vec3Row` supply the full numeric skin. An exported
    /// `AssetPickerPopover` adds a searchable popover to each assignable asset field.
    pub fn from_targets(
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &dyn InspectTarget,
        ids: &[TargetId],
        skin: UiBlueprint,
    ) -> Result<Self, InspectorError> {
        Self::from_targets_with_environment(
            tree,
            store,
            widgets,
            targets,
            ids,
            skin,
            EnvironmentScope::Surface,
        )
    }

    /// Mounts a reflected selection against the same palette and metrics as its presenting surface.
    pub fn from_targets_with_environment(
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &dyn InspectTarget,
        ids: &[TargetId],
        skin: UiBlueprint,
        environment: EnvironmentScope,
    ) -> Result<Self, InspectorError> {
        if !widgets.owns_tree(tree) {
            return Err(TreeError::ForeignTree.into());
        }
        validate_selection(ids)?;
        let objects = resolve_selection(targets, ids)?;
        let schema = shared_schema(&objects);
        let (rows, collections) = selection_rows(&schema, &objects);
        let namespace = MountId(format_smolstr!(
            "inspector.{}",
            NEXT_INSPECTOR.fetch_add(1, Ordering::Relaxed)
        ));
        let mut mount = selection_source(&skin, &rows, 0)?
            .compile(WIDGET_TAGS)?
            .mount(
                tree,
                store,
                rows::TEMPLATE,
                MountOptions {
                    namespace: Some(namespace),
                    track_changes: true,
                    environment,
                },
            )?;
        let root = mount.root();
        let setup = (|| {
            tree.node_mut(root)?.edit_style(|style| {
                style.width = Length::Percent(100.0);
                style.min_width = Length::Px(0.0);
            })?;
            let label_width = rows::local_path(&mount, store, rows::LABEL_WIDTH)?;
            let color_swatch_action = rows::local_path(&mount, store, rows::COLOR_SWATCH_ACTION)?;
            let label_heading = tree
                .find_by_key(root, "inspector-label-heading")
                .ok_or(InspectorError::Skin)?;
            let divider = tree
                .find_by_key(root, "inspector-divider")
                .ok_or(InspectorError::Skin)?;
            tree.node_mut(divider)?.set_semantics(Some(
                SemanticsNode::new(SemanticsRole::Splitter).with(|semantics| {
                    semantics.label = Some("Property label width".into());
                }),
            ))?;
            tree.node_mut(divider)?.edit_style(|style| {
                style.hit_slop = EdgeInsets {
                    start: Length::Px(4.0),
                    end: Length::Px(4.0),
                    ..Default::default()
                };
            })?;
            tree.node_mut(divider)?
                .set_cursor(Some(CursorIcon::ColResize))?;
            Ok::<_, InspectorError>((label_width, color_swatch_action, label_heading, divider))
        })();
        let (label_width, color_swatch_action, label_heading, divider) = match setup {
            Ok(parts) => parts,
            Err(error) => {
                mount.unmount(tree, store);
                return Err(error);
            }
        };
        let mut inspector = Self {
            root,
            field_nodes: Vec::new(),
            categories: HashMap::new(),
            category_action: ActionId::default(),
            fields: Vec::new(),
            editors: HashMap::new(),
            selection: Some(Selection {
                mount,
                store_id: store.id(),
                skin,
                schema,
                ids: ids.to_vec(),
                epoch: 0,
                rows,
                row_paths: Vec::new(),
                asset_controls: HashMap::new(),
                collections,
                label_width,
                color_swatch_action,
                label_heading,
                divider,
                resize: None,
                edit: TransactionCoalescer::default(),
                color_preview: None,
                color_hints: HashMap::new(),
            }),
        };
        let result = inspector.attach_rows(tree, store).and_then(|()| {
            inspector.publish_rows(tree, store, widgets, &objects, None)?;
            Ok(())
        });
        if let Err(error) = result {
            inspector.retire_mount(tree, store, widgets);
            return Err(error);
        }
        Ok(inspector)
    }

    /// Includes the authored skin in the presenting surface's normal widget flush.
    pub fn skin_mount(&mut self) -> Option<&mut MountedBlueprint> {
        Some(&mut self.selection.as_mut()?.mount)
    }

    /// Routes editable selection swatches to a host action after the next skin flush.
    /// The trigger payload contains the reflected field path. `None` leaves swatches display-only.
    pub fn set_color_swatch_action(&self, store: &mut DataStore, action: Option<&str>) -> bool {
        self.selection.as_ref().is_some_and(|selection| {
            selection.store_id == store.id()
                && store.set(
                    selection.color_swatch_action,
                    action.map_or(Value::Null, Value::from),
                )
        })
    }

    /// Settles queued commits and cancels unfinished previews against the old IDs
    /// before binding any editors to `ids`.
    pub fn set_selection<T: From<InspectorEdit>>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut dyn InspectTarget,
        history: &mut EditHistory<T>,
        ids: &[TargetId],
    ) -> Result<(), InspectorError> {
        let selection = self.selection.as_ref().ok_or(InspectorError::NoSelection)?;
        if selection.ids == ids {
            return self.refresh_targets(tree, store, widgets, targets);
        }
        validate_selection(ids)?;
        resolve_selection(targets, ids)?;
        let (active, commits) = selection.take_completed_edits(tree, store);
        let active_result = active.into_iter().try_for_each(|action| {
            self.handle_target_action(tree, store, widgets, targets, history, None, action)
                .map(drop)
        });
        let cancelled = self.cancel_preview(tree, store, widgets, targets);
        if let Err(InspectorError::PreviewRollback {
            path, remaining, ..
        }) = &cancelled
            && let Some(field) = self.field_meta(path)
        {
            record(history, field, "Edit", remaining.clone());
        }
        if let Err(error) = cancelled.and(active_result) {
            for action in commits {
                tree.emit_action(action);
            }
            return Err(error);
        }
        let mut commits = commits.into_iter();
        let result = commits.try_for_each(|action| {
            if let Some(InspectorAction::Forward(action)) =
                self.handle_target_action(tree, store, widgets, targets, history, None, action)?
            {
                tree.emit_action(action);
            }
            Ok::<_, InspectorError>(())
        });
        if let Err(error) = result {
            for action in commits {
                tree.emit_action(action);
            }
            return Err(error);
        }
        let objects = resolve_selection(targets, ids)?;
        let schema = shared_schema(&objects);
        let (rows, collections) = selection_rows(&schema, &objects);
        let selection = self.selection.as_mut().ok_or(InspectorError::NoSelection)?;
        let epoch = selection.epoch + 1;
        let source = selection_source(&selection.skin, &rows, epoch)?;
        patch_blueprint(tree, store, &mut selection.mount, source)?;
        selection.epoch = epoch;
        selection.ids = ids.to_vec();
        selection.schema = schema;
        selection.rows = rows;
        selection.collections = collections;
        self.attach_rows(tree, store)?;
        self.publish_rows(tree, store, widgets, &objects, None)
    }

    /// Cancels any preview, unmounts the view, and releases its local paths.
    pub fn close_targets(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut dyn InspectTarget,
    ) -> Result<(), InspectorError> {
        self.cancel_preview(tree, store, widgets, targets)?;
        if let Some(selection) = &self.selection {
            tree.retain_actions(|action| match action {
                UiAction::SetPath { source, .. } | UiAction::Trigger { source, .. } => {
                    selection.mount.tag(*source).is_none()
                }
                _ => true,
            });
        }
        self.retire_mount(tree, store, widgets);
        Ok(())
    }

    fn retire_mount(&mut self, tree: &mut UiTree, store: &mut DataStore, widgets: &mut Widgets) {
        if let Some(mut selection) = self.selection.take() {
            selection.mount.unmount(tree, store);
            widgets.prune(tree);
            self.fields.clear();
            self.editors.clear();
            self.field_nodes.clear();
        }
    }

    fn cancel_preview(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut dyn InspectTarget,
    ) -> Result<(), InspectorError> {
        let selection = self.selection.as_mut().ok_or(InspectorError::NoSelection)?;
        let active = selection.edit.owner().map(|&owner| {
            let (index, axis) = self.editors[&owner.source];
            (owner, index, axis)
        });
        let color_path = selection
            .color_preview
            .as_ref()
            .map(|preview| preview.field.clone());
        let color_result = selection.cancel_color_preview(tree, widgets, targets);
        let result = active.map_or(Ok(()), |(owner, index, axis)| {
            selection.cancel_field(targets, &self.fields[index], owner, axis)
        });
        widgets.suspend(tree, self.root);
        if let Some((owner, index, _)) = active {
            let objects = live_targets(targets, &selection.ids);
            self.fields[index].publish_row(
                tree,
                store,
                widgets,
                &selection.rows[index],
                &selection.row_paths[index],
                &objects,
                Some((owner.source, None)),
            );
        }
        tree.retain_actions(|action| match action {
            UiAction::SetPath {
                source,
                phase: EditPhase::Cancel,
                ..
            } => selection.mount.tag(*source).is_none(),
            _ => true,
        });
        selection.resize = None;
        let published = color_path.as_deref().map_or(Ok(()), |path| {
            self.publish_color_row(tree, store, widgets, targets, path)
        });
        color_result.and(result).and(published)
    }

    fn attach_rows(&mut self, tree: &mut UiTree, store: &DataStore) -> Result<(), InspectorError> {
        let selection = self.selection.as_ref().ok_or(InspectorError::NoSelection)?;
        let parts = rows::row_parts(
            tree,
            store,
            &selection.mount,
            &selection.rows,
            selection.epoch,
        )?;
        let keys = selection.rows.iter().map(Row::key).collect::<Vec<_>>();
        self.fields.clear();
        self.editors.clear();
        self.field_nodes.clear();
        let mut paths = Vec::with_capacity(keys.len());
        for (key, (row, field, row_paths)) in keys.into_iter().zip(parts) {
            self.push_field(key, row, field);
            paths.push(row_paths);
        }
        let selection = self.selection.as_mut().ok_or(InspectorError::NoSelection)?;
        selection.asset_controls = paths
            .iter()
            .enumerate()
            .filter_map(|(index, paths)| Some((index, paths.asset.as_ref()?.controls())))
            .flat_map(|(index, nodes)| nodes.into_iter().map(move |node| (node, index)))
            .collect();
        selection.row_paths = paths;
        Ok(())
    }

    /// Reads the reflected consensus over the current selection.
    pub fn consensus(
        &self,
        targets: &dyn InspectTarget,
        name: &str,
        channel: Option<VectorChannel>,
    ) -> Option<Consensus> {
        let selection = self.selection.as_ref()?;
        let index = self.field_nodes.iter().position(|(key, _)| key == name)?;
        let row = &selection.rows[index];
        if let Some(channel) = channel
            && !row
                .meta
                .kind
                .channels()
                .iter()
                .any(|meta| meta.channel == channel)
        {
            return None;
        }
        let objects = resolve_selection(targets, &selection.ids).ok()?;
        let values = objects.iter().map(|object| {
            let value = row.value(*object).unwrap_or_default();
            channel.map_or_else(
                || value.clone(),
                |channel| super::document::project(&value, channel).unwrap_or_default(),
            )
        });
        Some(agreement(values))
    }

    /// Imports model changes (including document undo/redo) and reconciles collection rows.
    pub fn refresh_targets(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &dyn InspectTarget,
    ) -> Result<(), InspectorError> {
        self.refresh_selection(tree, store, widgets, targets, None)
    }

    /// Refreshes reflected state and resolves saved asset references to their catalog names.
    pub fn refresh_targets_with_assets(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &dyn InspectTarget,
        catalog: &AssetCatalog,
    ) -> Result<(), InspectorError> {
        self.refresh_selection(tree, store, widgets, targets, Some(catalog))
    }

    fn refresh_selection(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &dyn InspectTarget,
        catalog: Option<&AssetCatalog>,
    ) -> Result<(), InspectorError> {
        let selection = self.selection.as_mut().ok_or(InspectorError::NoSelection)?;
        let objects = resolve_selection(targets, &selection.ids)?;
        let (rows, collections) = selection_rows(&selection.schema, &objects);
        if selection.rows != rows && selection.edit.owner().is_none() {
            let source = selection_source(&selection.skin, &rows, selection.epoch)?;
            patch_blueprint(tree, store, &mut selection.mount, source)?;
            selection.rows = rows;
            self.attach_rows(tree, store)?;
        }
        self.selection
            .as_mut()
            .ok_or(InspectorError::NoSelection)?
            .collections = collections;
        self.publish_rows(tree, store, widgets, &objects, catalog)
    }

    fn publish_rows(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        objects: &[&dyn UiReflect],
        catalog: Option<&AssetCatalog>,
    ) -> Result<(), InspectorError> {
        let selection = self.selection.as_mut().ok_or(InspectorError::NoSelection)?;
        for ((field, row), paths) in self
            .fields
            .iter_mut()
            .zip(&selection.rows)
            .zip(&selection.row_paths)
        {
            if selection.edit.owner().is_some_and(|owner| {
                field.editors.contains(&owner.source) && !widgets.has_number_draft(owner.source)
            }) {
                continue;
            }
            field.publish_row(tree, store, widgets, row, paths, objects, None);
            if let Some(catalog) = catalog {
                paths.publish_asset_caption(store, catalog, field);
                if let Some(asset) = &paths.asset
                    && asset.is_open(store)
                {
                    refresh_asset_results(store, asset, &field.meta, catalog);
                }
            }
        }
        selection.flush(tree, store, widgets)?;
        let relative = selection.ids.len() > 1;
        for &editor in self.editors.keys() {
            let _ = widgets.set_number_relative_scrub(tree, editor, relative);
        }
        Ok(())
    }

    /// Routes authored editor actions and records each committed edit in document history.
    pub fn drain_target_actions<T: From<InspectorEdit>>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut dyn InspectTarget,
        history: &mut EditHistory<T>,
        response: &mut InputResponse,
    ) -> Result<Vec<InspectorAction>, InspectorError> {
        self.drain_selection_actions(tree, store, widgets, targets, history, None, response)
    }

    /// Routes document edits and the official asset picker, using the current catalog for
    /// search and assignment. Call before routing the remaining actions through the store.
    #[expect(
        clippy::too_many_arguments,
        reason = "extends document action routing with a catalog"
    )]
    pub fn drain_target_actions_with_assets<T: From<InspectorEdit>>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut dyn InspectTarget,
        history: &mut EditHistory<T>,
        catalog: &AssetCatalog,
        response: &mut InputResponse,
    ) -> Result<Vec<InspectorAction>, InspectorError> {
        self.drain_selection_actions(
            tree,
            store,
            widgets,
            targets,
            history,
            Some(catalog),
            response,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared view and document action routing"
    )]
    fn drain_selection_actions<T: From<InspectorEdit>>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut dyn InspectTarget,
        history: &mut EditHistory<T>,
        catalog: Option<&AssetCatalog>,
        response: &mut InputResponse,
    ) -> Result<Vec<InspectorAction>, InspectorError> {
        let mut routed = Vec::new();
        let mut failure = None;
        while !tree.pending_actions().is_empty() {
            let actions: Vec<_> = tree.drain_actions().collect();
            for action in actions {
                let asset = catalog.map_or(Ok(None), |catalog| {
                    self.handle_asset_action(
                        tree, store, widgets, targets, history, catalog, &action,
                    )
                });
                let result = asset.and_then(|handled| match handled {
                    Some(changed) => Ok(changed.then_some(InspectorAction::BatchApplied(action))),
                    None => self.handle_target_action(
                        tree, store, widgets, targets, history, catalog, action,
                    ),
                });
                match result {
                    Ok(Some(action)) => routed.push(action),
                    Ok(None) => {}
                    Err(error) => {
                        failure.get_or_insert(error);
                    }
                }
            }
        }
        let flushed = self
            .selection
            .as_mut()
            .map_or(Ok(()), |selection| selection.flush(tree, store, widgets));
        response.pointer_lock = tree.take_pointer_lock_request().or(response.pointer_lock);
        if let Some(error) = failure.or_else(|| flushed.err().map(InspectorError::from)) {
            for action in routed {
                if let InspectorAction::Forward(action) = action {
                    tree.emit_action(action);
                }
            }
            return Err(error);
        }
        Ok(routed)
    }

    /// Checks a proposed asset drop for both hover feedback and the release policy.
    pub fn allows_asset_drop(
        &self,
        targets: &dyn InspectTarget,
        catalog: &AssetCatalog,
        target: NodeId,
        payload: &DragPayload,
        zone: DropZone,
    ) -> bool {
        self.asset_drop_request(target, payload, zone)
            .and_then(|(index, assignment)| self.asset_value(targets, catalog, index, assignment))
            .is_some()
    }

    /// Applies an asset drop to its inspector field. A transferred drop may have no local source.
    #[expect(
        clippy::too_many_arguments,
        reason = "uses the view, document history and current catalog"
    )]
    pub fn apply_asset_drop<T: From<InspectorEdit>>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut dyn InspectTarget,
        history: &mut EditHistory<T>,
        catalog: &AssetCatalog,
        action: &UiAction,
    ) -> Result<bool, InspectorError> {
        let UiAction::DragDrop {
            target,
            payload,
            zone,
            surface,
            ..
        } = action
        else {
            return Ok(false);
        };
        if surface.tree != tree.id() || tree.kind(*target).is_none() {
            return Ok(false);
        }
        let Some((index, assignment)) = self.asset_drop_request(*target, payload, *zone) else {
            return Ok(false);
        };
        self.assign_asset_at(
            tree, store, widgets, targets, history, catalog, index, assignment,
        )
    }

    /// Assigns a live asset or clears its reference as one document transaction.
    #[expect(
        clippy::too_many_arguments,
        reason = "uses the view, document history and current catalog"
    )]
    pub fn assign_asset<T: From<InspectorEdit>>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut dyn InspectTarget,
        history: &mut EditHistory<T>,
        catalog: &AssetCatalog,
        path: &str,
        assignment: AssetAssignment,
    ) -> Result<bool, InspectorError> {
        let Some(index) = self.field_nodes.iter().position(|(key, _)| key == path) else {
            return Ok(false);
        };
        self.assign_asset_at(
            tree, store, widgets, targets, history, catalog, index, assignment,
        )
    }

    fn asset_drop_request(
        &self,
        target: NodeId,
        payload: &DragPayload,
        zone: DropZone,
    ) -> Option<(usize, AssetAssignment)> {
        let &(index, _) = self.editors.get(&target)?;
        (zone == DropZone::Inside).then_some((
            index,
            AssetAssignment::Set(AssetId::from_drag_payload(payload)?),
        ))
    }

    fn asset_value(
        &self,
        targets: &dyn InspectTarget,
        catalog: &AssetCatalog,
        index: usize,
        assignment: AssetAssignment,
    ) -> Option<Value> {
        let selection = self.selection.as_ref()?;
        let field = &selection.rows[index].meta;
        if field.read_only
            || !matches!(field.kind, FieldKind::Asset { .. })
            || selection.edit.owner().is_some()
        {
            return None;
        }
        let asset = match assignment {
            AssetAssignment::Set(id) => Some(catalog.get(id)?),
            AssetAssignment::Clear => None,
        };
        let value = Value::from(asset.map_or("", |asset| asset.reference.as_str()));
        let asset_type = asset.map(|asset| asset.asset_type.as_str());
        selection
            .ids
            .iter()
            .all(|&id| {
                targets.resolve(id).is_some_and(|object| {
                    object.get_field(&field.path).is_some()
                        && ReflectedWrite::SetField(&value).preflight_asset(
                            object,
                            &field.path,
                            asset_type,
                        )
                })
            })
            .then_some(value)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shares the typed assignment across input routes"
    )]
    fn assign_asset_at<T: From<InspectorEdit>>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut dyn InspectTarget,
        history: &mut EditHistory<T>,
        catalog: &AssetCatalog,
        index: usize,
        assignment: AssetAssignment,
    ) -> Result<bool, InspectorError> {
        let selection = self.selection.as_ref().ok_or(InspectorError::NoSelection)?;
        if selection.mount.tree_id() != tree.id() {
            return Err(TreeError::ForeignTree.into());
        }
        let Some(value) = self.asset_value(targets, catalog, index, assignment) else {
            return Ok(false);
        };
        let field = &self.fields[index];
        let Some(before) = field_states(targets, &selection.ids, &field.meta.path) else {
            return Ok(false);
        };
        let requested = before.iter().map(|state| {
            if state.value == value {
                state.snapshot()
            } else {
                Snapshot::Field(value.clone())
            }
        });
        let command = field_command(field, 0, &selection.ids, &before, requested);
        if !InspectorEdit::accepted(command.apply_request(targets, Some(catalog)))? {
            return Ok(false);
        }
        let Some(after) = field_states(targets, &selection.ids, &field.meta.path) else {
            return Ok(false);
        };
        let edit = field_command(
            field,
            0,
            &selection.ids,
            &before,
            after.iter().map(FieldState::snapshot),
        )
        .with_recorded_assets(targets, Some(catalog));
        let changed = edit.changed();
        let closed = selection.row_paths[index]
            .asset
            .as_ref()
            .is_some_and(|asset| {
                if !asset.is_open(store) {
                    return false;
                }
                asset.close(store);
                true
            });
        record(history, &field.meta, "Set", edit);
        if changed || closed {
            self.refresh_targets_with_assets(tree, store, widgets, targets, catalog)?;
        }
        Ok(changed)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "routes asset actions to the document assignment"
    )]
    fn handle_asset_action<T: From<InspectorEdit>>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut dyn InspectTarget,
        history: &mut EditHistory<T>,
        catalog: &AssetCatalog,
        action: &UiAction,
    ) -> Result<Option<bool>, InspectorError> {
        if let UiAction::DragDrop {
            target, payload, ..
        } = action
            && payload.kind == ASSET_DRAG
            && self.editors.get(target).is_some_and(|&(index, _)| {
                matches!(self.fields[index].meta.kind, FieldKind::Asset { .. })
            })
        {
            return self
                .apply_asset_drop(tree, store, widgets, targets, history, catalog, action)
                .map(Some);
        }
        let source = match action {
            UiAction::Trigger { source, .. } | UiAction::SetPath { source, .. } => *source,
            _ => return Ok(None),
        };
        let Some(selection) = &self.selection else {
            return Ok(None);
        };
        let Some(index) = selection
            .asset_controls
            .get(&source)
            .copied()
            .or_else(|| self.editors.get(&source).map(|&(index, _)| index))
        else {
            return Ok(None);
        };
        let Some(asset) = &selection.row_paths[index].asset else {
            return Ok(None);
        };
        let field = &self.fields[index];
        let open = asset.is_open(store);
        match action {
            UiAction::SetPath { path, .. } if source == asset.search && *path == asset.query => {
                if open {
                    let before = store.get(asset.query).cloned();
                    let _ = store.route_action(tree.id(), action.clone());
                    if store.get(asset.query) != before.as_ref() {
                        refresh_asset_results(store, asset, &field.meta, catalog);
                    }
                }
            }
            UiAction::SetPath {
                path,
                mode: EditMode::Absolute(Value::Bool(false)),
                phase: EditPhase::Commit,
                ..
            } if source == asset.panel && *path == asset.open => asset.close(store),
            UiAction::Trigger { action: id, .. }
                if field.editors.first() == Some(&source)
                    && store.action_interner().resolve(*id) == Some(ASSET_CHOOSE_ACTION)
                    && selection.mount.event_action(source, &EventKind::Click) == Some(*id) =>
            {
                if open {
                    asset.close(store);
                } else if selection.edit.owner().is_none()
                    && selection.ids.iter().all(|&id| {
                        targets.resolve(id).is_some_and(|object| {
                            object.read_only_reason(&field.meta.path).is_none()
                        })
                    })
                {
                    let _ = store.set(asset.query, "".into());
                    refresh_asset_results(store, asset, &field.meta, catalog);
                    let _ = store.set(asset.open, Value::Bool(true));
                }
            }
            UiAction::Trigger { .. } if source == asset.results || source == asset.clear => {
                if open
                    && let Some(assignment) = AssetPicker::assignment(store, action)
                    && match assignment {
                        AssetAssignment::Set(id) => {
                            source == asset.results
                                && widgets
                                    .tree_model(source)
                                    .is_some_and(|model| model.row(&id.0.to_string()).is_some())
                        }
                        AssetAssignment::Clear => source == asset.clear,
                    }
                {
                    let changed = self.assign_asset_at(
                        tree, store, widgets, targets, history, catalog, index, assignment,
                    )?;
                    if !changed
                        && let Some(asset) = self
                            .selection
                            .as_ref()
                            .and_then(|selection| selection.row_paths[index].asset.as_ref())
                        && asset.is_open(store)
                    {
                        refresh_asset_results(store, asset, &self.fields[index].meta, catalog);
                    }
                    return Ok(Some(changed));
                }
            }
            _ => return Ok(None),
        }
        Ok(Some(false))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "routes reflected actions with the presenting view and live asset catalog"
    )]
    fn handle_target_action<T: From<InspectorEdit>>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut dyn InspectTarget,
        history: &mut EditHistory<T>,
        catalog: Option<&AssetCatalog>,
        action: UiAction,
    ) -> Result<Option<InspectorAction>, InspectorError> {
        let selection = self.selection.as_mut().ok_or(InspectorError::NoSelection)?;
        if let UiAction::Trigger {
            source, action: id, ..
        } = action
        {
            let kind = match store.action_interner().resolve(id) {
                Some(rows::RESET) => SnapshotKind::Override,
                Some(rows::KEYFRAME) => SnapshotKind::Keyframe,
                _ => return Ok(Some(InspectorAction::Forward(action))),
            };
            let Some(index) = std::iter::successors(tree.parent(source), |&node| tree.parent(node))
                .find_map(|ancestor| {
                    self.field_nodes
                        .iter()
                        .position(|(_, row)| *row == ancestor)
                })
            else {
                return Ok(Some(InspectorAction::Forward(action)));
            };
            if selection.mount.event_action(source, &EventKind::Click) != Some(id)
                || selection.edit.owner().is_some()
            {
                return Ok(None);
            }
            let row = &selection.rows[index];
            let Some(edit) = customization_edit(targets, &selection.ids, row, kind, catalog)?
            else {
                return Ok(None);
            };
            let verb = if matches!(kind, SnapshotKind::Override) {
                "Reset"
            } else {
                "Keyframe"
            };
            record(history, &row.meta, verb, edit);
            self.refresh_selection(tree, store, widgets, targets, catalog)?;
            return Ok(Some(InspectorAction::BatchApplied(action)));
        }
        let UiAction::SetPath {
            source,
            path,
            ref mode,
            phase,
            seat,
            surface,
            tx,
            ..
        } = action
        else {
            return Ok(Some(InspectorAction::Forward(action)));
        };
        let Some(&(index, axis)) = self.editors.get(&source) else {
            return Ok(
                (selection.mount.tag(source).is_none()).then_some(InspectorAction::Forward(action))
            );
        };
        let row = &selection.rows[index];
        let field = &mut self.fields[index];
        if path != field.editor_path(axis) || (row.meta.read_only && phase != EditPhase::Cancel) {
            return Ok(None);
        }
        if row.presence {
            if let (EditPhase::Commit, EditMode::Absolute(Value::Bool(present))) = (phase, mode) {
                let name = row.meta.path.clone();
                let edited = self.edit_selection_collection(
                    tree,
                    store,
                    widgets,
                    targets,
                    history,
                    catalog,
                    &name,
                    CollectionEdit::SetPresent(*present),
                )?;
                return Ok(edited.then_some(InspectorAction::BatchApplied(action)));
            }
            return Ok(None);
        }
        let owner = EditOwner {
            source,
            seat,
            surface,
            tx,
        };
        let was_active = selection.edit.owner() == Some(&owner);
        let result = selection.apply_field(targets, field, owner, axis, phase, mode);
        if matches!(result, Ok(None)) {
            return Ok(None);
        }
        if was_active && phase == EditPhase::Live && selection.edit.owner().is_none() {
            widgets.suspend(tree, self.root);
        }
        let row = &selection.rows[index];
        if phase != EditPhase::Begin {
            let objects = live_targets(targets, &selection.ids);
            let preview = match (phase, mode) {
                (EditPhase::Live, EditMode::Absolute(value)) => Some(value),
                _ => None,
            };
            field.publish_row(
                tree,
                store,
                widgets,
                row,
                &selection.row_paths[index],
                &objects,
                Some((source, preview)),
            );
        }
        match result {
            Ok(Some(Some(edit))) => record(history, &row.meta, "Edit", edit),
            Err(error) => {
                if let InspectorError::PreviewRollback { remaining, .. } = &error {
                    record(history, &row.meta, "Edit", remaining.clone());
                }
                return Err(error);
            }
            _ => {}
        }
        Ok(Some(InspectorAction::BatchApplied(action)))
    }

    /// Applies a collection operation to the selection and records one document transaction.
    #[expect(
        clippy::too_many_arguments,
        reason = "uses the same view and document inputs as routed edits"
    )]
    pub fn edit_collection<T: From<InspectorEdit>>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut dyn InspectTarget,
        history: &mut EditHistory<T>,
        path: &str,
        edit: CollectionEdit,
    ) -> Result<bool, InspectorError> {
        self.edit_selection_collection(tree, store, widgets, targets, history, None, path, edit)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "records catalog identities for routed collection edits"
    )]
    fn edit_selection_collection<T: From<InspectorEdit>>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut dyn InspectTarget,
        history: &mut EditHistory<T>,
        catalog: Option<&AssetCatalog>,
        path: &str,
        edit: CollectionEdit,
    ) -> Result<bool, InspectorError> {
        let selection = self.selection.as_ref().ok_or(InspectorError::NoSelection)?;
        let (kind, snapshot, verb) = match edit {
            CollectionEdit::SetPresent(_) => (
                CollectionKind::Optional,
                SnapshotKind::Optional,
                "Set presence of",
            ),
            CollectionEdit::ListPushDefault => (
                CollectionKind::List,
                SnapshotKind::Field(None),
                "Add item to",
            ),
            CollectionEdit::ListRemove(_) => (
                CollectionKind::List,
                SnapshotKind::Field(None),
                "Remove item from",
            ),
            CollectionEdit::ListMove { .. } => {
                (CollectionKind::List, SnapshotKind::Field(None), "Reorder")
            }
        };
        if selection.collections.get(path) != Some(&kind) || selection.edit.owner().is_some() {
            return Ok(false);
        }
        let Some(command) = collection_edit(targets, &selection.ids, path, snapshot, edit)? else {
            return Ok(false);
        };
        let changed = command.changed();
        if changed {
            let command = command.with_recorded_assets(targets, catalog);
            history.push_with(
                format_smolstr!("{verb} {path}"),
                [command.into()],
                MergeMode::Disable,
                true,
            );
        }
        self.refresh_selection(tree, store, widgets, targets, catalog)?;
        Ok(changed)
    }

    pub fn label_divider(&self) -> Option<NodeId> {
        self.selection.as_ref().map(|selection| selection.divider)
    }

    pub fn label_width_path(&self) -> Option<PathId> {
        self.selection
            .as_ref()
            .map(|selection| selection.label_width)
    }

    /// Routes the shared label-column divider after normal widget dispatch.
    pub fn resize_labels(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> Result<bool, BlueprintError> {
        let Some(selection) = &mut self.selection else {
            return Ok(false);
        };
        if selection.mount.tree_id() != tree.id() || selection.store_id != store.id() {
            return Ok(false);
        }
        if let InputEvent::PointerDown {
            id,
            button: PointerButton::Primary,
            ..
        } = *event
            && response.target == Some(selection.divider)
            && selection.resize.is_none()
            && let Some(heading) = tree.local_bounds(selection.label_heading)
            && tree.capture_pointer(PointerCapture {
                id,
                button: PointerButton::Primary,
                target: selection.divider,
                pointer_lock: false,
                cancel_on_escape: true,
            })
        {
            let width = f64::from(heading.width);
            selection.resize = Some(LabelResize {
                pointer: id,
                start: width,
                width,
            });
            response.consumed = true;
            return Ok(true);
        }
        let Some(LabelResize {
            pointer,
            start,
            width,
        }) = selection.resize
        else {
            return Ok(false);
        };
        let (base, delta) = if tree
            .pointer_capture(pointer)
            .is_none_or(|capture| capture.target != selection.divider)
        {
            selection.resize = None;
            if matches!(*event, InputEvent::PointerUp { id, button: PointerButton::Primary, .. } if id == pointer)
            {
                return Ok(true);
            }
            (start, 0.0)
        } else if let InputEvent::PointerMove {
            id,
            delta: [delta, _],
            ..
        } = *event
            && id == pointer
            && delta.is_finite()
        {
            let delta = if tree.root_direction().is_rtl() {
                -delta
            } else {
                delta
            };
            (width, f64::from(delta))
        } else {
            return Ok(false);
        };
        let Some(track) = tree
            .parent(selection.divider)
            .and_then(|track| tree.content_bounds(track))
        else {
            return Ok(false);
        };
        let max = f64::from(track.width).max(0.0) * f64::from(rows::LABEL_MAX_PERCENT) / 100.0;
        let min = 48.0_f64.min(max);
        let width = (base.min(max) + delta).clamp(min, max);
        if let Some(resize) = &mut selection.resize {
            resize.width = width;
        }
        if store.set(selection.label_width, Value::F64(width)) {
            selection.mount.flush(tree, store)?;
        }
        response.consumed = true;
        Ok(true)
    }
}

impl Selection {
    fn take_completed_edits(
        &self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> (Vec<UiAction>, Vec<UiAction>) {
        let mut gestures = HashMap::<EditOwner, Vec<UiAction>>::new();
        let mut active = Vec::new();
        let mut commits = Vec::new();
        tree.retain_actions(|action| match action {
            UiAction::SetPath {
                source,
                seat,
                surface,
                tx,
                phase,
                ..
            } if self.mount.tag(*source).is_some() => {
                let owner = EditOwner {
                    source: *source,
                    seat: *seat,
                    surface: *surface,
                    tx: *tx,
                };
                match phase {
                    EditPhase::Begin | EditPhase::Live => {
                        gestures.entry(owner).or_default().push(action.clone());
                    }
                    EditPhase::Cancel => {
                        gestures.remove(&owner);
                    }
                    EditPhase::Commit => {
                        let output = if self.edit.owner() == Some(&owner) {
                            &mut active
                        } else {
                            &mut commits
                        };
                        if let Some(gesture) = gestures.remove(&owner) {
                            output.extend(gesture);
                        }
                        output.push(action.clone());
                    }
                }
                false
            }
            UiAction::Trigger {
                source, action: id, ..
            } if self.mount.event_action(*source, &EventKind::Click) == Some(*id)
                && matches!(
                    store.action_interner().resolve(*id),
                    Some(rows::RESET | rows::KEYFRAME)
                ) =>
            {
                commits.push(action.clone());
                false
            }
            _ => true,
        });
        (active, commits)
    }

    fn flush(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
    ) -> Result<(), BlueprintError> {
        self.mount.flush(tree, store)?;
        let delta = self.mount.take_delta(store);
        widgets.sync_mount(tree, store, &self.mount, &delta);
        widgets.sync_store(tree, store);
        Ok(())
    }

    /// `None` ignores an unrelated or stale action. `Some(None)` is a preview or no-op.
    fn apply_field(
        &mut self,
        targets: &mut dyn InspectTarget,
        field: &Field,
        owner: EditOwner,
        axis: usize,
        phase: EditPhase,
        mode: &EditMode,
    ) -> Result<Option<Option<InspectorEdit>>, InspectorError> {
        if self.edit.owner().is_some_and(|active| *active != owner) {
            return Ok(None);
        }
        let path = &field.meta.path;
        let active = self.edit.owner() == Some(&owner);
        if phase == EditPhase::Cancel {
            if !active {
                return Ok(None);
            }
            self.cancel_field(targets, field, owner, axis)?;
            return Ok(Some(None));
        }
        let Some(current) = field_states(targets, &self.ids, path) else {
            if active {
                self.cancel_field(targets, field, owner, axis)?;
            }
            return Ok(active.then_some(None));
        };
        if phase == EditPhase::Begin {
            let can_edit = self.ids.iter().all(|&id| {
                targets
                    .resolve(id)
                    .is_some_and(|object| object.read_only_reason(path).is_none())
            });
            return Ok((can_edit && self.edit.begin(owner, current)).then_some(None));
        }
        let relative = matches!(mode, EditMode::RelativeDelta(_));
        if !active && (phase != EditPhase::Commit || relative) {
            return Ok(None);
        }
        let channel = field.channel(axis);
        let edit = self.edit.get(&owner);
        let mut before = edit.map_or_else(|| current.clone(), |edit| edit.before.clone());
        if relative && let Some(edit) = edit {
            // A writer outside the inspector can replace one target while the scrub is held.
            let previous = edit.latest.as_ref().unwrap_or(&edit.before);
            for ((baseline, current), previous) in before.iter_mut().zip(&current).zip(previous) {
                if !current.same_component(previous, channel) {
                    *baseline = current.clone();
                }
            }
        }
        let desired = current
            .iter()
            .zip(&before)
            .map(|(current, baseline)| {
                let requested = mode.apply_to(&field.editor_value(axis, &baseline.value))?;
                edited_value(&field.meta.kind, &current.value, axis, requested)
            })
            .collect::<Option<Vec<_>>>();
        let accepted = desired.map_or(Ok(false), |desired| {
            let requested = current.iter().zip(desired).map(|(current, value)| {
                if current.value == value {
                    current.snapshot()
                } else {
                    Snapshot::Field(value)
                }
            });
            let command = field_command(field, axis, &self.ids, &current, requested);
            InspectorEdit::accepted(command.apply_request(targets, None))
        });
        let Some(values) = field_states(targets, &self.ids, path) else {
            self.cancel_field(targets, field, owner, axis)?;
            accepted?;
            return Ok(Some(None));
        };
        if phase == EditPhase::Live {
            if !matches!(accepted, Ok(false))
                && let Some(edit) = self.edit.get_mut(&owner)
            {
                edit.before = before;
                edit.latest = Some(values);
            }
            accepted?;
            return Ok(Some(None));
        }
        self.edit.finish(&owner);
        let record = accepted? || active;
        Ok(Some(record.then(|| {
            field_command(
                field,
                axis,
                &self.ids,
                &before,
                values.iter().map(FieldState::snapshot),
            )
        })))
    }

    fn cancel_field(
        &mut self,
        targets: &mut dyn InspectTarget,
        field: &Field,
        owner: EditOwner,
        axis: usize,
    ) -> Result<(), InspectorError> {
        let Some(edit) = self.edit.finish(&owner) else {
            return Ok(());
        };
        let Some(latest) = edit.latest else {
            return Ok(());
        };
        let path = &field.meta.path;
        let channel = field.channel(axis);
        let mut failed = Vec::new();
        let mut remaining = Vec::new();
        for (&id, (before, last)) in self.ids.iter().zip(edit.before.iter().zip(&latest)) {
            if before.same_component(last, channel) {
                continue;
            }
            let Some(object) = targets.resolve_mut(id) else {
                continue;
            };
            let Some(current) = FieldState::read(object, path) else {
                failed.push(id);
                continue;
            };
            if field.is_numeric() && !current.same_component(last, channel) {
                continue;
            }
            let baseline = if let (Some(channel), Some(None), Some(Some(local))) =
                (channel, &before.local_override, &current.local_override)
                && current.local_override != last.local_override
                && let Some(value) = super::document::project(&before.value, channel)
                    .and_then(|value| super::document::replace(local, channel, &value))
            {
                // Inheriting the whole field here would also erase an external axis edit.
                Snapshot::Override(Some(value))
            } else {
                before.snapshot()
            };
            if !baseline.restore(object, path, channel) {
                failed.push(id);
                if let Some(after) = FieldState::read(object, path) {
                    remaining.push((id, baseline, after.snapshot()));
                }
            }
        }
        if failed.is_empty() {
            return Ok(());
        }
        Err(InspectorError::PreviewRollback {
            path: path.clone(),
            failed,
            remaining: InspectorEdit::new(path, SnapshotKind::Field(channel), remaining),
        })
    }
}

impl Field {
    #[expect(
        clippy::too_many_arguments,
        reason = "publishes model consensus and an optional editor echo"
    )]
    fn publish_row(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        row: &Row,
        paths: &RowPaths,
        objects: &[&dyn UiReflect],
        echo: Option<(NodeId, Option<&Value>)>,
    ) {
        let values = objects
            .iter()
            .map(|object| row.value(*object).unwrap_or_default())
            .collect::<Vec<_>>();
        let whole = agreement(values.iter().cloned());
        let mixed = whole == Consensus::Mixed;
        let whole = whole.display();
        let _ = store.set(self.path, whole.clone());
        paths.publish(store, row, objects, &whole, mixed);
        if !row.meta.read_only {
            for (axis, &editor) in self.editors.iter().enumerate() {
                let project = |value: &Value| self.editor_value(axis, value);
                let changed = self.published.len() != values.len()
                    || self
                        .published
                        .iter()
                        .zip(&values)
                        .any(|(old, new)| project(old) != project(new));
                let own_action = echo.filter(|(source, _)| *source == editor);
                if !changed && own_action.is_none() {
                    continue;
                }
                let value = agreement(values.iter().map(project)).display();
                let _ = store.set(self.editor_path(axis), value.clone());
                if let Some((_, Some(requested))) = own_action
                    && widgets.acknowledge_number_preview(tree, editor, requested, &value)
                {
                    continue;
                }
                let _ = widgets.set_value(tree, editor, value);
            }
        }
        self.published = values;
    }
}

fn field_command(
    field: &Field,
    axis: usize,
    ids: &[TargetId],
    before: &[FieldState],
    after: impl IntoIterator<Item = Snapshot>,
) -> InspectorEdit {
    let kind = SnapshotKind::Field(field.channel(axis));
    let changes = ids
        .iter()
        .zip(before.iter().zip(after))
        .map(|(&id, (before, after))| (id, before.snapshot(), after));
    InspectorEdit::new(&field.meta.path, kind, changes)
}

fn field_states(
    targets: &dyn InspectTarget,
    ids: &[TargetId],
    path: &str,
) -> Option<Vec<FieldState>> {
    ids.iter()
        .map(|&id| FieldState::read(targets.resolve(id)?, path))
        .collect()
}

fn refresh_asset_results(
    store: &mut DataStore,
    asset: &rows::AssetRow,
    field: &FieldMeta,
    catalog: &AssetCatalog,
) {
    let query = store
        .get(asset.query)
        .and_then(Value::as_str)
        .unwrap_or_default();
    let rows = AssetPicker::rows(catalog, &field.kind, query);
    let _ = store.set(asset.rows, rows);
}

fn live_targets<'a>(targets: &'a dyn InspectTarget, ids: &[TargetId]) -> Vec<&'a dyn UiReflect> {
    ids.iter().filter_map(|&id| targets.resolve(id)).collect()
}

fn customization_edit(
    targets: &mut dyn InspectTarget,
    ids: &[TargetId],
    row: &Row,
    kind: SnapshotKind,
    catalog: Option<&AssetCatalog>,
) -> Result<Option<InspectorEdit>, InspectorReplayError> {
    if row.meta.read_only || row.presence {
        return Ok(None);
    }
    let path = &row.meta.path;
    let Ok(objects) = resolve_selection(targets, ids) else {
        return Ok(None);
    };
    let Some(before) = objects
        .iter()
        .map(|object| kind.read(*object, path))
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(None);
    };
    let remove_keyframes = before
        .iter()
        .all(|state| matches!(state, Snapshot::Keyframe(Some(_))));
    let Some(after) = objects
        .iter()
        .zip(&before)
        .map(|(object, state)| {
            Some(match state {
                Snapshot::Override(_) => Snapshot::Override(None),
                Snapshot::Keyframe(_) if remove_keyframes => Snapshot::Keyframe(None),
                Snapshot::Keyframe(Some(_)) => state.clone(),
                Snapshot::Keyframe(None) => Snapshot::Keyframe(Some(object.get_field(path)?)),
                _ => return None,
            })
        })
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(None);
    };
    let command = InspectorEdit::new(
        path,
        kind,
        ids.iter()
            .copied()
            .zip(before.into_iter().zip(after))
            .map(|(id, (before, after))| (id, before, after)),
    );
    if !command.changed() {
        return Ok(None);
    }
    let command = command.with_recorded_assets(targets, catalog);
    let edits = std::slice::from_ref(&command);
    let applied = InspectorEdit::accepted(match catalog {
        Some(catalog) => InspectorEdit::try_redo_with_assets(edits, targets, catalog),
        None => InspectorEdit::try_redo(edits, targets),
    })?;
    Ok(applied.then_some(command))
}

fn collection_edit(
    targets: &mut dyn InspectTarget,
    ids: &[TargetId],
    path: &str,
    snapshot: SnapshotKind,
    edit: CollectionEdit,
) -> Result<Option<InspectorEdit>, InspectorReplayError> {
    let Ok(objects) = resolve_selection(targets, ids) else {
        return Ok(None);
    };
    if objects
        .iter()
        .any(|object| object.read_only_reason(path).is_some())
    {
        return Ok(None);
    }
    let Some(before) = objects
        .iter()
        .map(|object| snapshot.read(*object, path))
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(None);
    };
    let mut changes = Vec::with_capacity(ids.len());
    let result = (|| {
        for (&id, before) in ids.iter().zip(&before) {
            let object = targets
                .resolve_mut(id)
                .ok_or(InspectorReplayError::MissingTarget(id))?;
            let accepted = match edit {
                CollectionEdit::SetPresent(present) => {
                    object.is_present(path) == present || object.set_present(path, present)
                }
                CollectionEdit::ListPushDefault => object.list_push_default(path),
                CollectionEdit::ListRemove(index) => object.list_remove(path, index),
                CollectionEdit::ListMove { from, to } => object.list_move(path, from, to),
            };
            let after = snapshot.read(object, path);
            if accepted || after.as_ref() != Some(before) {
                changes.push((id, before.clone(), after.clone()));
            }
            if !accepted || after.is_none() {
                return Err(InspectorReplayError::Rejected {
                    target: id,
                    path: path.into(),
                });
            }
        }
        Ok(())
    })();
    if let Err(cause) = result {
        let error = InspectorEdit::rollback(
            targets,
            changes
                .into_iter()
                .rev()
                .map(|(id, before, _)| (path, id, before)),
            cause,
        );
        InspectorEdit::accepted(Err(error))?;
        return Ok(None);
    }
    Ok(Some(InspectorEdit::new(
        &path.into(),
        snapshot,
        changes
            .into_iter()
            .filter_map(|(id, before, after)| Some((id, before, after?))),
    )))
}

fn record<T: From<InspectorEdit>>(
    history: &mut EditHistory<T>,
    meta: &FieldMeta,
    verb: &str,
    edit: InspectorEdit,
) {
    if edit.changed() {
        history.push_with(
            format_smolstr!("{verb} {}", field_label(meta)),
            [edit.into()],
            MergeMode::Disable,
            true,
        );
    }
}

fn validate_selection(ids: &[TargetId]) -> Result<(), InspectorError> {
    let mut seen = HashSet::with_capacity(ids.len());
    for &id in ids {
        if !seen.insert(id) {
            return Err(InspectorError::DuplicateTarget(id));
        }
    }
    Ok(())
}

fn resolve_selection<'a>(
    targets: &'a dyn InspectTarget,
    ids: &[TargetId],
) -> Result<Vec<&'a dyn UiReflect>, InspectorError> {
    ids.iter()
        .map(|&id| targets.resolve(id).ok_or(InspectorError::MissingTarget(id)))
        .collect()
}

fn agreement(mut values: impl Iterator<Item = Value>) -> Consensus {
    let first = values.next().unwrap_or_default();
    if values.all(|value| value == first) {
        Consensus::Same(first)
    } else {
        Consensus::Mixed
    }
}
