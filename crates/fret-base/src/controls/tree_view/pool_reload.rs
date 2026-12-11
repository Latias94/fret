use fret_data::{
    BlueprintError,
    patch::{
        ControllerAnchor, PreparedRowPoolMount, PreparedRowPoolReload, PreparedRowWindow,
        ResidentMountCandidate,
    },
};

use super::{row_pool::RowHost, *};

fn pool_admission_error(error: VirtualRowPoolError) -> BlueprintError {
    match error {
        VirtualRowPoolError::Blueprint(error) => error,
        error => BlueprintError::new(Default::default(), error.to_string()),
    }
}

fn tree_admission_error(error: TreeViewError) -> BlueprintError {
    match error {
        TreeViewError::Pool(error) => pool_admission_error(error),
        error => BlueprintError::new(Default::default(), error.to_string()),
    }
}

pub(in crate::runtime) struct TreeViewPoolReload {
    control: ControlId,
    skin: TreeViewSkin,
    prepared: ResidentPoolUpdate,
}

pub(in crate::runtime) type TreeViewPoolReloads = SmallVec<[TreeViewPoolReload; 2]>;

enum ResidentPoolUpdate {
    Source(PreparedRowPoolReload),
    Window {
        prepared: Box<PreparedRowWindow<RowKey>>,
        indices: Vec<usize>,
        string_row_key: bool,
        axis: VirtualAxis,
    },
}

pub(in crate::runtime) struct TreeViewPoolMount {
    anchor: ControllerAnchor,
    previous: Option<ControlId>,
    skin: TreeViewSkin,
    window: Option<NewTreePool>,
}

struct NewTreePool {
    pool: VirtualRowPool<RowKey>,
    prepared: PreparedRowPoolMount<RowKey>,
    indices: Vec<usize>,
}

pub(in crate::runtime) type TreeViewPoolMounts = SmallVec<[TreeViewPoolMount; 2]>;

impl TreeViewPoolReload {
    pub(in crate::runtime) fn closing_layers(&self) -> impl Iterator<Item = NodeId> + '_ {
        let (source, window) = match &self.prepared {
            ResidentPoolUpdate::Source(plan) => (Some(plan), None),
            ResidentPoolUpdate::Window { prepared, .. } => (None, Some(prepared)),
        };
        source
            .into_iter()
            .flat_map(PreparedRowPoolReload::closing_layers)
            .chain(window.into_iter().flat_map(|plan| plan.closing_layers()))
    }
}

impl BaseRuntime {
    pub(in crate::runtime) fn prepare_tree_view_pool_reloads(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        candidate: &ResidentMountCandidate<'_>,
    ) -> Result<TreeViewPoolReloads, BlueprintError> {
        let mut plans = SmallVec::new();
        for &id in &self.tree_views {
            let control = &self.controls[id];
            if control.mount_instance != Some(mount.root_instance()) {
                continue;
            }
            let Some(view) = self.tree_view(id) else {
                continue;
            };
            let Some(rows) = &view.rows else { continue };
            if tree.parent(rows.canvas) != Some(rows.host.content)
                || ![control.root, rows.host.content, rows.host.viewport]
                    .into_iter()
                    .all(|node| candidate.retains(node))
            {
                continue;
            }
            if candidate.has_tree()
                && !candidate.controllers(tree, TREE_VIEW.tag).any(|next| {
                    next.previous() == Some(control.root)
                        && next
                            .owned_parts(tree, mount)
                            .find(|part| part.is_part(CONTENT.0))
                            .is_some_and(|part| {
                                part.is_host_container()
                                    && part.previous() == Some(rows.host.content)
                                    && next
                                        .vertical_scroll_viewport(&part, tree, mount, store)
                                        .is_some_and(|(viewport, _)| {
                                            viewport == Some(rows.host.viewport)
                                        })
                            })
                })
            {
                continue;
            }
            let skin = view.skin_override.clone().or_else(|| {
                TreeViewSkin::from_properties(
                    candidate.program(),
                    |name| candidate.property(tree, store, control.root, name),
                    |name| candidate.resolve_entry_template(control.root, name),
                )
            });
            let Some(skin) = skin.filter(|skin| rows.skin.shares_pool_layout(skin)) else {
                continue;
            };
            let themes = candidate.row_themes(rows.host.content, &skin.module);
            let same_source = Arc::ptr_eq(&rows.skin.module, &skin.module)
                && rows.pool.has_theme_overrides(store, &themes);
            let row_height = row_height(
                candidate
                    .property(tree, store, control.root, "row-height")
                    .as_ref(),
            );
            if same_source
                && (rows.skin.overscan != skin.overscan || view.row_height != row_height)
                && !view.model.visible.is_empty()
            {
                let axis = view
                    .axis_for_height(&view.model, row_height)
                    .map_err(tree_admission_error)?;
                let viewport = rows.viewport(tree, row_height);
                let pins = rows.pinned_indices(tree, &view.model, view.rename.as_ref());
                let plan = plan_tree_window(&axis, viewport.offset, viewport.extent, &skin, &pins)
                    .map_err(pool_admission_error)?;
                let mut indices: Vec<_> = plan.indices().collect();
                indices.sort_unstable();
                let mut string_row_key = rows.string_row_key;
                let seeds: Vec<_> = indices
                    .iter()
                    .map(|&index| {
                        let entry = &view.model.entries[view.model.visible[index]];
                        let key = entry.key.to_value();
                        let key = if !rows.pool.accepts_field_value(store, 0, &key) {
                            string_row_key = true;
                            UiValue::from(entry.key.focus_key())
                        } else {
                            key
                        };
                        (
                            entry.key.clone(),
                            [key, UiValue::from(entry.row.label.as_str())],
                        )
                    })
                    .collect();
                let prepared = rows
                    .pool
                    .prepare_window(
                        tree,
                        store,
                        rows.canvas,
                        seeds
                            .iter()
                            .map(|(key, fields)| (key.clone(), fields.as_slice())),
                        false,
                    )
                    .map_err(pool_admission_error)?;
                for template in prepared.new_templates() {
                    RowParts::validate(store, template).map_err(tree_admission_error)?;
                }
                plans.push(TreeViewPoolReload {
                    control: id,
                    skin,
                    prepared: ResidentPoolUpdate::Window {
                        prepared: Box::new(prepared),
                        indices,
                        string_row_key,
                        axis,
                    },
                });
                continue;
            }
            let prepared = if same_source && rows.skin.matches(&skin) {
                rows.pool.prepare_resident_flush(tree, store)
            } else {
                rows.pool.prepare_module_reload_with_themes(
                    tree,
                    store,
                    Arc::clone(&skin.module),
                    themes,
                )
            };
            if let Some(prepared) = prepared.map_err(pool_admission_error)? {
                plans.push(TreeViewPoolReload {
                    control: id,
                    skin,
                    prepared: ResidentPoolUpdate::Source(prepared),
                });
            }
        }
        Ok(plans)
    }

    pub(in crate::runtime) fn prepare_tree_view_pool_mounts(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        candidate: &ResidentMountCandidate<'_>,
        reloads: &TreeViewPoolReloads,
    ) -> Result<TreeViewPoolMounts, BlueprintError> {
        let mut candidates = SmallVec::<[_; 2]>::new();
        let mut plans = SmallVec::new();
        for node in candidate.controllers(tree, TREE_VIEW.tag) {
            let previous = node
                .previous()
                .and_then(|node| self.mount_control(mount.root_instance(), node));
            if reloads
                .iter()
                .any(|reload| Some(reload.control) == previous)
            {
                continue;
            }
            let view = previous.and_then(|id| self.tree_view(id));
            let skin = match view.and_then(|view| view.skin_override.clone()) {
                Some(skin) => skin,
                None => {
                    let Some(name) = node.property(store, "row-template") else {
                        continue;
                    };
                    let Some(name) = name.as_str().filter(|name| !name.trim().is_empty()) else {
                        continue;
                    };
                    let skin = TreeViewSkin::from_properties(
                        candidate.program(),
                        |property| node.property(store, property),
                        |name| node.resolve_entry_template(name),
                    );
                    let Some(skin) = skin else {
                        if !candidate.reloading() || node.property_is_bound("row-template") {
                            continue;
                        }
                        return Err(BlueprintError::new(
                            node.span(),
                            format!("unknown tree row template `{name}`"),
                        ));
                    };
                    skin
                }
            };
            let content = node
                .owned_parts(tree, mount)
                .find(|part| part.is_part(CONTENT.0))
                .filter(|part| part.is_host_container())
                .ok_or_else(|| {
                    BlueprintError::new(node.span(), "tree view `content` must be a host slot")
                })?;
            let (viewport, height) = node
                .vertical_scroll_viewport(&content, tree, mount, store)
                .ok_or_else(|| {
                    BlueprintError::new(
                        node.span(),
                        "tree view `content` must be in a vertical scroll viewport",
                    )
                })?;
            let themes = content.row_themes(mount, &skin.module);
            let old_rows = view.and_then(|view| view.rows.as_ref());
            if old_rows.is_some_and(|rows| {
                content.previous() == Some(rows.host.content)
                    && viewport == Some(rows.host.viewport)
                    && tree.parent(rows.canvas) == Some(rows.host.content)
                    && rows.skin.matches(&skin)
                    && rows.pool.has_theme_overrides(store, &themes)
            }) {
                continue;
            }
            let mut window = Vec::new();
            let mut seeds = Vec::new();
            if let Some(view) = view.filter(|view| !view.model.visible.is_empty()) {
                let row_height = row_height(node.property(store, "row-height").as_ref());
                let axis = view
                    .axis_for_height(&view.model, row_height)
                    .map_err(tree_admission_error)?;
                let (offset, measured) = viewport.map_or((0.0, None), |viewport| {
                    let offset = old_rows
                        .filter(|rows| rows.host.viewport == viewport)
                        .map(|rows| rows.viewport(tree, row_height).offset)
                        .or_else(|| {
                            let host = RowHost {
                                content: content.previous()?,
                                viewport,
                                surface: mount.presenting_surface(),
                            };
                            Some(host.measure(tree, None, row_height).offset)
                        })
                        .unwrap_or_else(|| tree.scroll_offset_f64(viewport)[1]);
                    let measured = tree
                        .style(viewport)
                        .filter(|style| style.h == height)
                        .and_then(|_| tree.scroll_viewport_rect(viewport))
                        .map(|rect| rect.height);
                    (offset, measured)
                });
                let extent = RowHost::extent(measured, height, row_height);
                let plan = match plan_tree_window(&axis, offset, f64::from(extent), &skin, &[]) {
                    Ok(plan) => plan,
                    Err(VirtualRowPoolError::Capacity(_)) if !candidate.reloading() => {
                        // The visible window can fit after a smaller viewport is measured.
                        plans.push(TreeViewPoolMount {
                            anchor: node.anchor(),
                            previous,
                            skin,
                            window: None,
                        });
                        continue;
                    }
                    Err(error) => return Err(pool_admission_error(error)),
                };
                window.extend(plan.indices());
                window.sort_unstable();
                for &index in &window {
                    let entry = &view.model.entries[view.model.visible[index]];
                    seeds.push((
                        Some(entry.key.clone()),
                        [
                            entry.key.to_value(),
                            UiValue::from(entry.row.label.as_str()),
                        ],
                        entry
                            .key
                            .as_str()
                            .is_none()
                            .then(|| UiValue::from(entry.key.focus_key())),
                    ));
                }
            }
            if seeds.is_empty() {
                seeds.push((
                    None,
                    [UiValue::U64(0), UiValue::from("")],
                    Some(UiValue::from("")),
                ));
            }
            if let Some(rows) = old_rows {
                rows.pool.stage_retirement(tree, store);
            }
            candidates.push((
                node.anchor(),
                previous,
                skin,
                themes,
                candidate.effective_rtl(tree, store, &content),
                window,
                seeds,
            ));
        }
        for (anchor, previous, skin, themes, rtl, window, seeds) in candidates {
            let pool = Rows::new_pool(mount.presenting_surface(), &skin);
            let prepared = pool
                .prepare_initial_window(
                    tree,
                    store,
                    (themes, rtl),
                    seeds.iter().map(|(key, fields, fallback)| {
                        (
                            key.clone(),
                            fields.as_slice(),
                            fallback.as_ref().map(|value| (0, value)),
                        )
                    }),
                    |store, template| {
                        RowParts::validate(store, template).map_err(tree_admission_error)
                    },
                )
                .map_err(pool_admission_error)?;
            plans.push(TreeViewPoolMount {
                anchor,
                previous,
                skin,
                window: Some(NewTreePool {
                    pool,
                    prepared,
                    indices: window,
                }),
            });
        }
        Ok(plans)
    }

    pub(in crate::runtime) fn publish_tree_view_pool_mounts(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        plans: TreeViewPoolMounts,
    ) {
        for TreeViewPoolMount {
            anchor,
            previous,
            skin,
            window,
        } in plans
        {
            let attached = anchor.node().and_then(|root| {
                let id = self.mount_control(mount.root_instance(), root)?;
                Some((root, id, self.tree_view_host(tree, mount, id).ok()?))
            });
            let Some(NewTreePool {
                pool,
                prepared,
                indices,
            }) = window
            else {
                if let Some((_, id, host)) = attached {
                    let pending = PendingSkin::new(tree, store, mount, host, skin)
                        .ok()
                        .map(Box::new);
                    self.tree_view_mut(id)
                        .expect("mounted tree view")
                        .pending_skin = pending;
                }
                continue;
            };
            if let Some(previous) = previous.filter(|&id| self.tree_view(id).is_some()) {
                self.retire_tree_view(tree, store, previous);
            }
            let Some((root, id, host)) = attached else {
                continue;
            };
            let mut rows =
                Rows::attach_pool(tree, host, skin, pool).expect("admitted tree row host");
            rows.string_row_key = prepared.used_fallback();
            rows.pool
                .publish_initial_window(tree, store, rows.canvas, prepared);
            let Behavior::TreeView(view) = &mut self.controls[id].behavior else {
                unreachable!("admitted tree view");
            };
            let axis = view.axis().expect("admitted row geometry");
            rows.drag_kind = view.drag_kind.or(rows.skin.drag_kind);
            tree.node_mut(rows.canvas)
                .and_then(|mut canvas| {
                    canvas.edit_style(|style| {
                        style.h = Some(fret_core::layout::AxisSizing::Fixed(Length::Px(
                            axis.total_size() as f32,
                        )));
                    })
                })
                .expect("admitted tree canvas");
            let origin = VirtualAxis::scene_origin(rows.viewport(tree, view.row_height).offset);
            let geometry: (&VirtualAxis, f64) = (&axis, origin);
            rows.bind_window(
                tree,
                store,
                &view.model,
                geometry,
                view.indentation,
                indices,
            )
            .expect("admitted tree row parts");
            rows.install_owners(tree, &view.model, &mut self.owners, root, id);
            view.rows = Some(rows);
            view.pending_skin = None;
            self.project(tree, id);
        }
    }

    pub(in crate::runtime) fn publish_tree_view_pool_reloads(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        plans: impl IntoIterator<Item = TreeViewPoolReload>,
    ) {
        for TreeViewPoolReload {
            control,
            skin,
            prepared,
        } in plans
        {
            let root = self.controls[control].root;
            let Behavior::TreeView(view) = &mut self.controls[control].behavior else {
                unreachable!("prepared tree view");
            };
            let current_axis = view.axis().ok();
            let rows = view.rows.as_mut().expect("prepared tree view pool");
            if tree.parent(rows.canvas) != Some(rows.host.content) {
                continue;
            }
            rows.dirty |= rows.skin.overscan != skin.overscan;
            rows.skin = skin;
            rows.failed_window = None;
            view.pending_skin = None;
            match prepared {
                ResidentPoolUpdate::Source(prepared) => {
                    rows.pool.publish_module_reload(tree, store, prepared);
                    // The cascade may have rewritten properties owned by the virtual layout.
                    if let Some(axis) = &current_axis {
                        for (key, &parts) in &rows.live {
                            if let Some(entry) = view.model.get(key)
                                && let Some(visible) = entry.visible
                                && let Some(row) = rows.pool.row_mount(key)
                            {
                                let _ = Rows::position_row(
                                    tree,
                                    store,
                                    row,
                                    parts,
                                    Rows::row_geometry(axis, visible.index, rows.scene_origin),
                                    entry.depth as f32 * view.indentation,
                                );
                            }
                        }
                    }
                }
                ResidentPoolUpdate::Window {
                    prepared,
                    indices,
                    string_row_key,
                    axis,
                } => {
                    let previous: SmallVec<[_; 32]> = rows.by_node.keys().copied().collect();
                    rows.pool.publish_window(tree, store, *prepared);
                    rows.string_row_key = string_row_key;
                    let geometry: (&VirtualAxis, f64) = (&axis, rows.scene_origin);
                    rows.bind_window(
                        tree,
                        store,
                        &view.model,
                        geometry,
                        view.indentation,
                        indices,
                    )
                    .expect("admitted tree row window");
                    for node in previous
                        .into_iter()
                        .filter(|node| !rows.by_node.contains_key(node))
                    {
                        tree.clear_logical_focus_item(node);
                        self.owners.remove(&node);
                    }
                    rows.install_owners(tree, &view.model, &mut self.owners, root, control);
                    self.project(tree, control);
                }
            }
        }
    }

    pub(in crate::runtime) fn reconcile_tree_view(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        id: ControlId,
    ) {
        let control = &self.controls[id];
        let Behavior::TreeView(view) = &control.behavior else {
            return;
        };
        let skin = view
            .skin_override
            .clone()
            .or_else(|| TreeViewSkin::authored(mount, store, control.root));
        let host = self.tree_view_host(tree, mount, id);
        let (Some(skin), Ok(host)) = (skin, host) else {
            self.retire_tree_view(tree, store, id);
            return;
        };
        let live_host =
            |rows: &Rows| rows.host == host && tree.parent(rows.canvas) == Some(host.content);
        let current_skin = view
            .rows
            .as_ref()
            .is_some_and(|rows| live_host(rows) && rows.skin.matches(&skin));
        if store.publication_stage().is_some() {
            if view.rows.as_ref().is_some_and(|rows| !live_host(rows)) {
                self.retire_tree_view(tree, store, id);
            }
            if let Some(view) = self.tree_view_mut(id) {
                if current_skin {
                    view.pending_skin = None;
                } else if view
                    .pending_skin
                    .as_ref()
                    .is_none_or(|pending| pending.host != host || !pending.skin.matches(&skin))
                {
                    view.pending_skin = PendingSkin::new(tree, store, mount, host, skin)
                        .ok()
                        .map(Box::new);
                }
            }
            return;
        }
        let view = self.tree_view_mut(id).expect("mounted tree view");
        if current_skin {
            view.pending_skin = None;
        } else if let Some(pending) = view
            .pending_skin
            .as_mut()
            .filter(|pending| pending.host == host && pending.skin.matches(&skin))
        {
            pending.inherit_themes(tree, store, mount);
        } else {
            self.try_tree_view_skin(tree, store, mount, id, host, skin);
        }
        let _ = self.refresh_tree_view(tree, store, id);
    }

    pub(in crate::runtime) fn flush_tree_view_selectors(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
    ) {
        if !tree.has_pending_selector_changes(|_| true) {
            return;
        }
        for &id in &self.tree_views {
            let control = &mut self.controls[id];
            if control.mount_instance == Some(mount.root_instance())
                && let Behavior::TreeView(view) = &mut control.behavior
                && let Some(rows) = &mut view.rows
            {
                rows.pool.flush_admitted_selectors(tree, store);
            }
        }
    }
}
