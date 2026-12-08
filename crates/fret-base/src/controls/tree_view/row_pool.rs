use fret_core::{
    NodeKind, NodeStyle, PointerFilter,
    layout::{Overflow, OverflowAnchor, Position},
};
use fret_data::{GuardedRowAction, PathId, patch::RowTemplateCandidate};

use crate::{
    PartOwner,
    virtual_axis::{ScrollAlign, VirtualFocusOutcome, VirtualPlan},
};

use super::*;

const ROW_FIELDS: [&str; 2] = ["row_key", "label"];

pub(super) fn plan_tree_window(
    axis: &VirtualAxis,
    offset: f64,
    extent: f64,
    skin: &TreeViewSkin,
    pins: &[usize],
) -> Result<VirtualPlan, VirtualRowPoolError> {
    let frame = axis.begin_frame(offset, extent, ScrollAnchor::Start);
    let capacity = skin.capacity.unwrap_or(TreeViewSkin::DEFAULT_ROW_BUDGET);
    match axis.plan_budgeted(&frame, skin.overscan, &[], pins, capacity) {
        Ok(plan) => Ok(plan),
        Err(_) if skin.capacity.is_none() => Ok(axis.plan(&frame, 0, &[], pins)),
        Err(_) => Err(VirtualRowPoolError::Capacity(capacity)),
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct RowParts {
    pub(super) item: NodeId,
    indent: Option<NodeId>,
    pub(super) trigger: Option<NodeId>,
    pub(super) input: Option<NodeId>,
    pub(super) toggle: Option<NodeId>,
}

impl RowParts {
    pub(super) fn validate(
        store: &mut DataStore,
        template: RowTemplateCandidate<'_>,
    ) -> Result<(), TreeViewError> {
        let part = |role: PartId| {
            let mut nodes = template.parts().filter(|node| node.name() == role.0);
            let node = nodes.next();
            if nodes.next().is_some() {
                return Err(TreeViewError::RowPart {
                    name: role.0,
                    requirement: "must be unique",
                });
            }
            Ok(node)
        };
        let item = part(ITEM)?.ok_or(TreeViewError::RowPart {
            name: ITEM.0,
            requirement: "is required",
        })?;
        for role in [INDENT, TRIGGER, INPUT, TOGGLE] {
            if let Some(node) = part(role)? {
                if !node.is_within(&item) {
                    return Err(TreeViewError::RowPart {
                        name: role.0,
                        requirement: "must be inside `item`",
                    });
                }
                if role == INPUT && !node.is_unbound_text(store) {
                    return Err(TreeViewError::RowPart {
                        name: INPUT.0,
                        requirement: "must be unbound, unmasked text",
                    });
                }
            }
        }
        Ok(())
    }

    fn read(tree: &UiTree, mount: &MountedBlueprint) -> Result<Self, TreeViewError> {
        let part = |role: PartId| {
            let mut nodes = mount
                .live_nodes()
                .filter(|&node| mount.part(node) == Some(role.0));
            let node = nodes.next();
            if nodes.next().is_some() {
                return Err(TreeViewError::RowPart {
                    name: role.0,
                    requirement: "must be unique",
                });
            }
            Ok(node)
        };
        let item = part(ITEM)?.ok_or(TreeViewError::RowPart {
            name: ITEM.0,
            requirement: "is required",
        })?;
        let indent = part(INDENT)?;
        let trigger = part(TRIGGER)?;
        let input = part(INPUT)?;
        let toggle = part(TOGGLE)?;
        for (role, node) in [
            (INDENT, indent),
            (TRIGGER, trigger),
            (INPUT, input),
            (TOGGLE, toggle),
        ] {
            if node.is_some_and(|node| !within(tree, node, item)) {
                return Err(TreeViewError::RowPart {
                    name: role.0,
                    requirement: "must be inside `item`",
                });
            }
        }
        if input.is_some_and(|node| {
            !matches!(tree.kind(node), Some(NodeKind::Text(_)))
                || mount.write_binding(node, "value").is_some()
                || tree.semantic_flags(node).contains(SemanticsFlags::SECRET)
        }) {
            return Err(TreeViewError::RowPart {
                name: INPUT.0,
                requirement: "must be unbound, unmasked text",
            });
        }
        Ok(Self {
            item,
            indent,
            trigger,
            input,
            toggle,
        })
    }

    fn nodes(self) -> impl Iterator<Item = (PartId, NodeId)> {
        [
            (ITEM, Some(self.item)),
            (INDENT, self.indent),
            (TRIGGER, self.trigger),
            (INPUT, self.input),
            (TOGGLE, self.toggle),
        ]
        .into_iter()
        .filter_map(|(part, node)| Some((part, node?)))
    }
}

#[derive(Debug)]
pub(super) struct Rows {
    pub(super) pool: VirtualRowPool<RowKey>,
    pub(super) skin: TreeViewSkin,
    pub(super) host: RowHost,
    pub(super) canvas: NodeId,
    pub(super) drag_kind: Option<DragKindId>,
    pub(super) external_drop_kinds: SmallVec<[DragKindId; 2]>,
    pub(super) spring_targets: FxHashMap<NodeId, SlotToken>,
    slots: FxHashMap<NodeId, RowParts>,
    pub(super) live: FxHashMap<RowKey, RowParts>,
    pub(super) by_node: FxHashMap<NodeId, RowKey>,
    pub(super) draggable: FxHashMap<NodeId, SlotToken>,
    pub(super) drags: Vec<RowDrag>,
    pub(super) swipe: Option<RowSwipe>,
    window: Vec<usize>,
    last_viewport: Option<(f64, f64, f64)>,
    pub(super) failed_window: Option<FailedWindow>,
    pub(super) model_revision: u64,
    pub(super) dirty: bool,
    pub(super) pending_scroll: Option<f64>,
    binding_layout: FxHashMap<RowKey, (SlotToken, u64)>,
    pub(super) string_row_key: bool,
    sticky: Option<StickyParent>,
}

#[derive(Debug)]
pub(super) struct FailedWindow {
    viewport: (f64, f64, f64),
    capacity: usize,
    model_revision: u64,
    pinned: SmallVec<[usize; 2]>,
    focus_sequence: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RowHost {
    pub(super) content: NodeId,
    pub(super) viewport: NodeId,
    pub(super) surface: NodeId,
}

#[derive(Debug)]
pub(super) struct PendingSkin {
    pub(super) host: RowHost,
    pub(super) skin: TreeViewSkin,
    pub(super) last_viewport: (f64, f64, f64),
    pub(super) last_row_height: f32,
}

impl PendingSkin {
    fn should_retry(&self, tree: &UiTree, row_height: f32) -> bool {
        self.last_row_height != row_height
            || self.last_viewport != self.host.measure(tree, None, row_height)
    }
}

impl TreeView {
    pub fn sticky_parent(&self) -> Option<&StickyParent> {
        self.rows.as_ref()?.sticky.as_ref()
    }

    pub fn row_mount(&self, key: &TextRowKey) -> Option<&MountedBlueprint> {
        self.rows
            .as_ref()?
            .pool
            .row_mount(&self.model.get_address(key)?.key)
    }

    /// Iterates resident template mounts, including parked slots with no key.
    pub fn row_slots(&self) -> impl Iterator<Item = (Option<&TextRowKey>, &MountedBlueprint)> + '_ {
        self.rows.iter().flat_map(|rows| {
            rows.pool.slots().map(|(key, mount)| {
                (
                    key.and_then(|key| self.model.get(key))
                        .map(|entry| &entry.row.key),
                    mount,
                )
            })
        })
    }

    pub fn row_node(&self, key: &str) -> Option<NodeId> {
        self.row_node_by_key(&self.model.get_address(key)?.key)
    }

    pub fn row_node_by_key(&self, key: &RowKey) -> Option<NodeId> {
        Some(self.rows.as_ref()?.live.get(key)?.item)
    }

    /// Returns each mounted row's key and semantic `item` node, in unspecified order.
    pub fn mounted_rows(&self) -> impl Iterator<Item = (&TextRowKey, NodeId)> + '_ {
        self.rows.iter().flat_map(|rows| {
            rows.live
                .iter()
                .filter_map(|(key, parts)| Some((&self.model.get(key)?.row.key, parts.item)))
        })
    }

    /// Returns the encoded address accepted by the string-addressed row APIs.
    pub fn row_key(&self, part: NodeId) -> Option<&TextRowKey> {
        Some(&self.model.get(self.row_typed_key(part)?)?.row.key)
    }

    pub fn row_typed_key(&self, part: NodeId) -> Option<&RowKey> {
        self.rows.as_ref()?.by_node.get(&part)
    }

    pub fn slot_token(&self, key: &TextRowKey) -> Option<SlotToken> {
        self.slot_token_by_key(&self.model.get_address(key)?.key)
    }

    pub(super) fn slot_token_by_key(&self, key: &RowKey) -> Option<SlotToken> {
        self.rows.as_ref()?.pool.slot_token(key)
    }

    pub fn accepts_slot_token(&self, token: SlotToken) -> bool {
        self.rows
            .as_ref()
            .is_some_and(|rows| rows.pool.accepts_slot_token(token))
    }

    pub fn row_path(&self, key: &TextRowKey, field: &str) -> Option<PathId> {
        self.row_path_by_key(&self.model.get_address(key)?.key, field)
    }

    pub fn row_path_by_key(&self, key: &RowKey, field: &str) -> Option<PathId> {
        self.rows.as_ref()?.pool.row_path(key, field)
    }

    /// Captures current pooled endpoint identities before deferring a row action.
    pub fn guard_action(
        &self,
        tree: &UiTree,
        store: &DataStore,
        action: UiAction,
    ) -> Option<GuardedRowAction> {
        self.rows.as_ref()?.pool.guard_action(tree, store, action)
    }

    pub fn validate_action(&self, tree: &UiTree, action: GuardedRowAction) -> Option<UiAction> {
        self.rows.as_ref()?.pool.validate_action(tree, action)
    }

    pub fn resident_slots(&self) -> usize {
        self.rows
            .as_ref()
            .map_or(0, |rows| rows.pool.resident_slots())
    }
}

impl Rows {
    pub(super) fn new_pool(host_surface: NodeId, skin: &TreeViewSkin) -> VirtualRowPool<RowKey> {
        VirtualRowPool::new(
            Arc::clone(&skin.module),
            skin.template.clone(),
            skin.capacity.unwrap_or(usize::MAX),
            ROW_FIELDS,
        )
        .with_presenting_surface(host_surface)
    }

    fn mount(tree: &mut UiTree, host: RowHost, skin: TreeViewSkin) -> Result<Self, TreeViewError> {
        if skin.capacity == Some(0) {
            return Err(VirtualRowPoolError::Capacity(0).into());
        }
        let pool = Self::new_pool(host.surface, &skin);
        Self::attach_pool(tree, host, skin, pool)
    }

    pub(super) fn attach_pool(
        tree: &mut UiTree,
        host: RowHost,
        skin: TreeViewSkin,
        pool: VirtualRowPool<RowKey>,
    ) -> Result<Self, TreeViewError> {
        let canvas = tree.spawn_child(
            host.content,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Percent(100.0);
                style.flex_shrink = 0.0;
                style.overflow_anchor = OverflowAnchor::None;
                style.pointer_filter = PointerFilter::IgnoreSelf;
            }),
        )?;
        Ok(Self {
            pool,
            host,
            canvas,
            drag_kind: skin.drag_kind,
            external_drop_kinds: skin.external_drop_kinds.clone(),
            spring_targets: FxHashMap::default(),
            skin,
            slots: FxHashMap::default(),
            live: FxHashMap::default(),
            by_node: FxHashMap::default(),
            draggable: FxHashMap::default(),
            drags: Vec::new(),
            swipe: None,
            window: Vec::new(),
            last_viewport: None,
            failed_window: None,
            model_revision: 0,
            dirty: true,
            pending_scroll: None,
            binding_layout: FxHashMap::default(),
            string_row_key: false,
            sticky: None,
        })
    }

    pub(super) fn viewport(&self, tree: &UiTree, row_height: f32) -> (f64, f64, f64) {
        self.host.measure(tree, Some(self.canvas), row_height)
    }

    pub(super) fn reveal_offset(
        &self,
        tree: &UiTree,
        model: &Model,
        axis: &VirtualAxis,
        row_height: f32,
        index: usize,
    ) -> Option<(f64, f64)> {
        let (native, extent, origin) = self.viewport(tree, row_height);
        let current = self.pending_scroll.unwrap_or(native);
        let inset = Self::sticky_at(model, axis, current)
            .filter(|(_, sticky, _)| sticky.index != index)
            .map_or(0.0, |(_, _, inset)| inset);
        let offset = axis.scroll_to_index_with_insets(
            index,
            ScrollAlign::Nearest,
            current,
            extent,
            [inset, 0.0],
        )?;
        Some((offset, origin))
    }

    fn sticky_at<'a>(
        model: &'a Model,
        axis: &VirtualAxis,
        offset: f64,
    ) -> Option<(&'a Entry, Visible, f64)> {
        let &index = model.visible.get(axis.lookup(offset))?;
        let parent = &model.entries[model.entries[index].parent?];
        let visible = parent.visible?;
        let start = axis.prefix(visible.index);
        let height = axis.prefix(visible.index + 1) - start;
        (start < offset).then(|| {
            (
                parent,
                visible,
                height.min((axis.prefix(visible.end) - offset).max(0.0)),
            )
        })
    }

    pub(super) fn scroll_to(&self, tree: &mut UiTree, offset: f64, origin: f64) -> bool {
        let viewport = self.host.viewport;
        let mut requested = tree.scroll_offset(viewport);
        requested[1] = (offset + origin).max(0.0) as f32;
        if tree.scroll_offset(viewport) != requested {
            let _ = tree.set_scroll_offset(viewport, requested);
        }
        tree.scroll_offset(viewport) == requested
    }

    pub(super) fn bound_parts(&self, tree: &UiTree, key: &RowKey) -> Option<RowParts> {
        let token = self.pool.slot_token(key)?;
        self.pool.accepts_slot_token_in(tree, token).then_some(())?;
        let root = self.pool.row_mount(key)?.root();
        let parts = *self.live.get(key)?;
        (tree.parent(root) == Some(self.canvas)
            && tree.kind(parts.item).is_some()
            && within(tree, parts.item, root))
        .then_some(parts)
    }

    fn focus_outcome(
        &self,
        tree: &UiTree,
        request: &VirtualFocusRequest<RowKey>,
    ) -> VirtualFocusOutcome<NodeId> {
        if self.host.surface != request.surface || !request.is_current(tree, request.owner()) {
            return VirtualFocusOutcome::Rejected;
        }
        let Some(&(token, revision)) = self.binding_layout.get(&request.key) else {
            return VirtualFocusOutcome::Pending;
        };
        let Some(parts) = self
            .bound_parts(tree, &request.key)
            .filter(|_| self.pool.slot_token(&request.key) == Some(token))
        else {
            return VirtualFocusOutcome::Rejected;
        };
        if tree.settled_layout_revision() == revision {
            return VirtualFocusOutcome::Pending;
        }
        let Some(occupant) = tree
            .occupant_id(parts.item)
            .filter(|_| tree.bounds(parts.item).is_some())
        else {
            return VirtualFocusOutcome::Rejected;
        };
        request.resolve_candidate(tree, Some(occupant))
    }

    pub(super) fn pinned_indices(
        &self,
        tree: &UiTree,
        model: &Model,
        rename: Option<&Rename>,
    ) -> SmallVec<[usize; 2]> {
        let mut pinned = SmallVec::new();
        pinned.extend(rename.and_then(|rename| model.focus_index(&rename.key)));
        pinned.extend(self.live.iter().filter_map(|(key, parts)| {
            tree.drag_source_active(parts.item)
                .then(|| model.focus_index(key))
                .flatten()
        }));
        pinned.sort_unstable();
        pinned.dedup();
        pinned
    }

    pub(super) fn plan(
        &self,
        tree: &UiTree,
        model: &Model,
        axis: &VirtualAxis,
        row_height: f32,
        rename: Option<&Rename>,
        scroll: Option<f64>,
    ) -> Result<VirtualPlan, TreeViewError> {
        let (native, extent, _) = self.viewport(tree, row_height);
        let pins = self.pinned_indices(tree, model, rename);
        plan_tree_window(axis, scroll.unwrap_or(native), extent, &self.skin, &pins)
            .map_err(Into::into)
    }

    fn probe_empty(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), TreeViewError> {
        let key = RowKey::default();
        let values = [key.to_value(), UiValue::from("")];
        self.pool
            .reconcile(tree, store, self.canvas, [(key.clone(), values.as_slice())])?;
        let mount = self
            .pool
            .row_mount(&key)
            .ok_or(VirtualRowPoolError::Detached)?;
        self.slots
            .insert(mount.root(), RowParts::read(tree, mount)?);
        self.pool.reconcile(tree, store, self.canvas, [])?;
        Ok(())
    }

    pub(super) fn position_row(
        tree: &mut UiTree,
        root: NodeId,
        parts: RowParts,
        axis: &VirtualAxis,
        index: usize,
        indentation: f32,
    ) -> Result<(), fret_core::TreeError> {
        if let Some(indent) = parts.indent {
            tree.node_mut(indent)?.edit_style(|style| {
                style.width = Length::Px(indentation);
                style.flex_shrink = 0.0;
            })?;
        }
        tree.node_mut(root)?.edit_style(|style| {
            style.position = Position::Absolute;
            style.inset.top = Length::Px(axis.prefix(index) as f32);
            style.inset.start = Length::Px(if parts.indent.is_some() {
                0.0
            } else {
                indentation
            });
            style.inset.end = Length::Px(0.0);
            style.width = Length::Auto;
            style.height = Length::Px((axis.prefix(index + 1) - axis.prefix(index)) as f32);
            style.overflow_anchor = OverflowAnchor::None;
            style.pointer_filter = PointerFilter::IgnoreSelf;
        })
    }

    pub(super) fn bind_window(
        &mut self,
        tree: &mut UiTree,
        model: &Model,
        axis: &VirtualAxis,
        indentation: f32,
        window: Vec<usize>,
    ) -> Result<(), TreeViewError> {
        self.live.clear();
        self.by_node.clear();
        self.binding_layout
            .retain(|key, (token, _)| self.pool.slot_token(key) == Some(*token));
        for &index in &window {
            let entry = &model.entries[model.visible[index]];
            let key = &entry.key;
            let mount = self
                .pool
                .row_mount(key)
                .ok_or(VirtualRowPoolError::Detached)?;
            let root = mount.root();
            if let Some(token) = self.pool.slot_token(key) {
                self.binding_layout
                    .entry(key.clone())
                    .or_insert((token, tree.settled_layout_revision()));
            }
            let parts = match self.slots.entry(root) {
                std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    *entry.insert(RowParts::read(tree, mount)?)
                }
            };
            Self::position_row(
                tree,
                root,
                parts,
                axis,
                index,
                entry.depth as f32 * indentation,
            )?;
            self.by_node
                .extend(parts.nodes().map(|(_, node)| (node, key.clone())));
            self.live.insert(key.clone(), parts);
        }
        if self
            .swipe
            .as_ref()
            .is_some_and(|swipe| !swipe.is_current(tree, &self.pool))
        {
            self.retire_swipe(tree);
        }
        self.register_drag_rows(tree, model);
        self.window = window;
        self.dirty = false;
        Ok(())
    }

    pub(super) fn install_owners(
        &self,
        tree: &mut UiTree,
        model: &Model,
        owners: &mut FxHashMap<NodeId, PartOwner>,
        root: NodeId,
        id: ControlId,
    ) {
        for (key, parts) in &self.live {
            if let Some(entry) = model.get(key)
                && let Some(visible) = entry.visible
            {
                tree.set_logical_focus_row(
                    parts.item,
                    root,
                    LogicalFocusRow {
                        key: entry.row.key.clone(),
                        index: visible.index,
                        parent: entry.row.parent.clone(),
                    },
                );
            }
            owners.extend(
                parts
                    .nodes()
                    .map(|(part, node)| (node, PartOwner { control: id, part })),
            );
        }
    }

    fn sync(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        model: &Model,
        axis: &VirtualAxis,
        geometry: [f32; 2],
        rename: Option<&Rename>,
    ) -> Result<(), TreeViewError> {
        let [row_height, indentation] = geometry;
        let viewport = self.viewport(tree, row_height);
        let (native, extent, origin) = viewport;
        let requested = self.plan(tree, model, axis, row_height, rename, self.pending_scroll)?;
        if self.dirty {
            let extent = Length::Px(axis.total_size() as f32);
            tree.node_mut(self.canvas)?
                .edit_style(|style| style.height = extent)?;
        }
        let plan = if self.pending_scroll.is_some() || native > axis.scroll_limit(extent) {
            if self.scroll_to(tree, requested.scroll_offset, origin) {
                self.pending_scroll = None;
                requested
            } else {
                self.pending_scroll = Some(requested.scroll_offset);
                self.plan(tree, model, axis, row_height, rename, None)?
            }
        } else {
            requested
        };
        let mut window: Vec<_> = plan.indices().collect();
        window.sort_unstable();
        if self.dirty || self.window != window {
            let mut values: Vec<_> = window
                .iter()
                .map(|&index| {
                    let entry = &model.entries[model.visible[index]];
                    (
                        entry.key.clone(),
                        [
                            if self.string_row_key {
                                UiValue::from(entry.row.key.as_str())
                            } else {
                                entry.key.to_value()
                            },
                            UiValue::from(entry.row.label.as_str()),
                        ],
                    )
                })
                .collect();
            let result = self.pool.reconcile_authoritative(
                tree,
                store,
                self.canvas,
                values
                    .iter()
                    .map(|(key, values)| (key.clone(), values.as_slice())),
            );
            if matches!(&result, Err(VirtualRowPoolError::InvalidValue(name)) if name == "row_key")
                && !self.string_row_key
                && values.iter().any(|(key, _)| key.as_str().is_none())
            {
                for (key, values) in &mut values {
                    values[0] = UiValue::from(key.focus_key());
                }
                self.pool.reconcile_authoritative(
                    tree,
                    store,
                    self.canvas,
                    values
                        .iter()
                        .map(|(key, values)| (key.clone(), values.as_slice())),
                )?;
                self.string_row_key = true;
            } else {
                result?;
            }
            self.bind_window(tree, model, axis, indentation, window)?;
        }
        self.sticky = (!plan.visible.is_empty())
            .then(|| Self::sticky_at(model, axis, plan.scroll_offset))
            .flatten()
            .map(|(parent, visible, inset)| StickyParent {
                key: parent.row.key.clone(),
                label: parent.row.label.clone(),
                depth: parent.depth,
                offset: inset - (axis.prefix(visible.index + 1) - axis.prefix(visible.index)),
            });
        self.last_viewport = Some(viewport);
        Ok(())
    }

    fn unmount(mut self, tree: &mut UiTree, store: &mut DataStore) {
        let _ = self.pool.unmount(tree, store);
        let _ = tree.remove_subtree(self.canvas);
    }
}

impl RowHost {
    pub(super) fn measure(
        self,
        tree: &UiTree,
        canvas: Option<NodeId>,
        row_height: f32,
    ) -> (f64, f64, f64) {
        let measured = tree.scroll_viewport_rect(self.viewport);
        let extent = measured
            .map(|rect| rect.height)
            .filter(|&height| height > 0.0)
            .or_else(|| match tree.style(self.viewport)?.height {
                Length::Px(height) if height > 0.0 => Some(height),
                _ => None,
            })
            .unwrap_or(row_height);
        let origin = canvas
            .and_then(|canvas| tree.bounds(canvas))
            .or_else(|| tree.bounds(self.content))
            .zip(tree.bounds(self.viewport))
            .map_or(0.0, |(content, viewport)| {
                f64::from(content.y - viewport.y - measured.map_or(0.0, |rect| rect.y))
            });
        (
            f64::from(tree.scroll_offset(self.viewport)[1]) - origin,
            f64::from(extent),
            origin,
        )
    }
}

impl BaseRuntime {
    /// Installs a Rust skin override at this tree view's `content` part.
    pub fn set_tree_view_skin(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        id: ControlId,
        skin: TreeViewSkin,
    ) -> Result<(), TreeViewError> {
        if !self.owns(tree, store) || mount.tree_id() != tree.id() {
            return Err(TreeViewError::Unavailable);
        }
        let host = self.tree_view_host(tree, mount, id)?;
        self.install_tree_view_skin(tree, store, Some(mount), id, host, skin.clone())?;
        self.refresh_tree_view(tree, store, id)?;
        self.tree_view_mut(id)
            .ok_or(TreeViewError::Unavailable)?
            .skin_override = Some(skin);
        Ok(())
    }

    pub(super) fn tree_view_host(
        &self,
        tree: &UiTree,
        mount: &MountedBlueprint,
        id: ControlId,
    ) -> Result<RowHost, TreeViewError> {
        let control = self.state(id).ok_or(TreeViewError::Unavailable)?;
        let content = control
            .part(CONTENT)
            .filter(|&node| mount.is_host_container(node))
            .ok_or(TreeViewError::RowPart {
                name: CONTENT.0,
                requirement: "must be a host slot",
            })?;
        let viewport = successors(Some(content), |&node| tree.parent(node))
            .take_while(|&node| within(tree, node, control.root))
            .find(|&node| {
                tree.style(node)
                    .is_some_and(|style| style.overflow_y == Overflow::Scroll)
            })
            .ok_or(TreeViewError::RowPart {
                name: CONTENT.0,
                requirement: "must be in a vertical scroll viewport",
            })?;
        Ok(RowHost {
            content,
            viewport,
            surface: mount.presenting_surface(),
        })
    }

    fn install_tree_view_skin(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: Option<&MountedBlueprint>,
        id: ControlId,
        host: RowHost,
        skin: TreeViewSkin,
    ) -> Result<(), TreeViewError> {
        if let Some(view) = self.tree_view_mut(id)
            && let Some(rows) = &mut view.rows
            && rows.host == host
            && tree.parent(rows.canvas) == Some(host.content)
            && rows.skin.shares_pool_layout(&skin)
        {
            match rows
                .pool
                .reload_module(tree, store, Arc::clone(&skin.module))
            {
                Ok(()) => {
                    rows.slots = rows
                        .pool
                        .slots()
                        .map(|(_, mount)| Ok((mount.root(), RowParts::read(tree, mount)?)))
                        .collect::<Result<_, TreeViewError>>()?;
                    if let Some(mount) = mount {
                        rows.pool.inherit_themes(tree, store, mount, host.content)?;
                    }
                    rows.skin = skin;
                    rows.dirty = true;
                    rows.failed_window = None;
                    view.pending_skin = None;
                    return Ok(());
                }
                Err(VirtualRowPoolError::IncompatibleTemplate) => {}
                Err(error) => return Err(error.into()),
            }
        }
        let view = self.tree_view(id).ok_or(TreeViewError::Unavailable)?;
        let axis = view.axis()?;
        let mut rows = Rows::mount(tree, host, skin)?;
        rows.drag_kind = view.drag_kind.or(rows.skin.drag_kind);
        let themed = mount.map_or(Ok(()), |mount| {
            rows.pool.inherit_themes(tree, store, mount, host.content)
        });
        let initialized = if let Err(error) = themed {
            Err(error.into())
        } else if view.model.visible.is_empty() {
            rows.probe_empty(tree, store)
        } else {
            rows.sync(
                tree,
                store,
                &view.model,
                &axis,
                [view.row_height, view.indentation],
                None,
            )
        };
        if let Err(error) = initialized {
            rows.unmount(tree, store);
            return Err(error);
        }
        self.retire_tree_view(tree, store, id);
        self.tree_view_mut(id)
            .ok_or(TreeViewError::Unavailable)?
            .rows = Some(rows);
        Ok(())
    }

    pub(super) fn try_tree_view_skin(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: Option<&MountedBlueprint>,
        id: ControlId,
        host: RowHost,
        skin: TreeViewSkin,
    ) {
        if self
            .install_tree_view_skin(tree, store, mount, id, host, skin.clone())
            .is_ok()
        {
            return;
        }
        if self
            .tree_view(id)
            .and_then(|view| view.rows.as_ref())
            .is_some_and(|rows| rows.host != host || tree.parent(rows.canvas) != Some(host.content))
        {
            self.retire_tree_view(tree, store, id);
        }
        if let Some(view) = self.tree_view_mut(id) {
            // Keep the last usable rows while the candidate waits for new geometry or capacity.
            view.pending_skin = Some(PendingSkin {
                host,
                skin,
                last_viewport: host.measure(tree, None, view.row_height),
                last_row_height: view.row_height,
            });
        }
    }

    /// Updates the resident rows after layout, resize, scrolling, or an external value update.
    pub fn refresh_tree_view(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
    ) -> Result<(), TreeViewError> {
        if !self.owns(tree, store) {
            return Err(TreeViewError::Unavailable);
        }
        let view = self.tree_view(id).ok_or(TreeViewError::Unavailable)?;
        if let Some(pending) = &view.pending_skin
            && pending.should_retry(tree, view.row_height)
        {
            self.try_tree_view_skin(tree, store, None, id, pending.host, pending.skin.clone());
        }
        let view = self.tree_view(id).ok_or(TreeViewError::Unavailable)?;
        let root = self.controls[id].root;
        if let Some(rename) = &view.rename {
            if !view.rename_is_eligible(tree, root, rename) {
                self.cancel_tree_rename(tree, id, true);
            } else if tree.focused_for_seat(rename.seat) != Some(rename.editor)
                && tree.marked_range_utf16(rename.editor).is_none()
            {
                self.commit_tree_rename(tree, store, id, false);
            }
        }
        let control = self
            .controls
            .get_mut(id)
            .ok_or(TreeViewError::Unavailable)?;
        let Behavior::TreeView(view) = &mut control.behavior else {
            return Err(TreeViewError::Unavailable);
        };
        view.focus_requests.retain(|request| {
            request.is_current(tree, root) && view.model.focus_index(&request.key).is_some()
        });
        let focus = view.focus_requests.first();
        let reveal = focus.and_then(|request| view.model.focus_index(&request.key));
        let axis = view.axis()?;
        let mut range_edits = SmallVec::<[_; 2]>::new();
        if let Some(rows) = &mut view.rows {
            let previous_scroll = rows.pending_scroll;
            if let Some(index) = reveal {
                rows.pending_scroll = rows
                    .reveal_offset(tree, &view.model, &axis, view.row_height, index)
                    .map(|(offset, _)| offset)
                    .or(previous_scroll);
            }
            let previous: SmallVec<[_; 32]> = rows.by_node.keys().copied().collect();
            let drag_kind = view.drag_kind.or(rows.skin.drag_kind);
            if rows.drag_kind != drag_kind {
                for node in rows.draggable.drain().map(|(node, _)| node) {
                    tree.set_drag_source(node, None);
                    tree.set_drop_target(node, None);
                }
                rows.drags.clear();
                rows.drag_kind = drag_kind;
            }
            if let Err(error) = rows.sync(
                tree,
                store,
                &view.model,
                &axis,
                [view.row_height, view.indentation],
                view.rename.as_ref(),
            ) {
                rows.pending_scroll = previous_scroll;
                rows.register_drop_targets(tree, &view.model);
                if let TreeViewError::Pool(VirtualRowPoolError::Capacity(capacity)) = &error {
                    rows.failed_window = Some(FailedWindow {
                        viewport: rows.viewport(tree, view.row_height),
                        capacity: *capacity,
                        model_revision: rows.model_revision,
                        pinned: rows.pinned_indices(tree, &view.model, view.rename.as_ref()),
                        focus_sequence: focus.map(|request| request.sequence),
                    });
                    if self.update_tree_hover(tree, id, None) {
                        self.project(tree, id);
                    }
                } else {
                    rows.failed_window = None;
                }
                return Err(error);
            }
            rows.failed_window = None;
            for node in previous
                .into_iter()
                .filter(|node| !rows.by_node.contains_key(node))
            {
                tree.clear_logical_focus_item(node);
                self.owners.remove(&node);
            }
            rows.install_owners(tree, &view.model, &mut self.owners, root, id);
            let (offset, extent, _) = rows.viewport(tree, view.row_height);
            let sticky = Rows::sticky_at(&view.model, &axis, offset);
            let mut terminal = SmallVec::<[_; 2]>::new();
            for request in view.focus_requests.iter() {
                let outcome = rows.focus_outcome(tree, request);
                let ready = matches!(outcome, VirtualFocusOutcome::Ready(_))
                    && view.model.focus_index(&request.key).is_some_and(|index| {
                        let leading = sticky
                            .filter(|(_, parent, _)| parent.index != index)
                            .map_or(0.0, |(_, _, inset)| inset);
                        axis.prefix(index) < offset + extent
                            && axis.prefix(index + 1) > offset + leading
                    });
                if ready || matches!(outcome, VirtualFocusOutcome::Rejected) {
                    terminal.push((request.seat, ready));
                }
            }
            for (seat, ready) in terminal {
                let request = view.focus_requests.take(seat).expect("resolved tree focus");
                if ready {
                    if let Some(range) = request.range {
                        range_edits.push((request.surface, seat, request.key.clone(), range));
                    }
                    view.focus_requests.set_cursor(seat, request.key);
                }
            }
            if let Some(request) = view.focus_requests.first() {
                tree.request_anim_frame(request.surface);
            }
        }
        for (surface, seat, key, range) in range_edits {
            let control = &mut self.controls[id];
            let Behavior::TreeView(view) = &mut control.behavior else {
                continue;
            };
            let modifiers = fret_core::Modifiers {
                shift: true,
                ..Default::default()
            };
            if let Some((value, cursor)) = view.select_value(
                tree,
                &control.value_state.accepted,
                &key,
                seat,
                (modifiers, range.fallback_anchor),
            ) {
                let origin = EditOrigin {
                    target: root,
                    surface,
                    seat,
                    source: range.source,
                };
                self.submit_tree_selection(tree, store, id, origin, value, Some(cursor));
            }
        }
        self.update_tree_hover(tree, id, None);
        self.project(tree, id);
        if let Some(rows) = self.tree_view_mut(id).and_then(|view| view.rows.as_mut()) {
            rows.pool.flush(tree, store)?;
        }
        self.settle_logical_focus(tree);
        Ok(())
    }

    pub(crate) fn tree_view_layout_changed(&self, tree: &UiTree) -> bool {
        self.tree_views
            .iter()
            .any(|&id| self.tree_view_needs_layout(tree, id))
    }

    fn tree_view_needs_layout(&self, tree: &UiTree, id: ControlId) -> bool {
        self.tree_view(id).is_some_and(|view| {
            let root = self.controls[id].root;
            let focus = view.focus_requests.first();
            view.rename.as_ref().is_some_and(|rename| {
                !view.rename_is_eligible(tree, root, rename)
                    || (tree.focused_for_seat(rename.seat) != Some(rename.editor)
                        && tree.marked_range_utf16(rename.editor).is_none())
            }) || view
                .pending_skin
                .as_ref()
                .is_some_and(|pending| pending.should_retry(tree, view.row_height))
                || view.rows.as_ref().is_some_and(|rows| {
                    if rows.drags.iter().any(|drag| {
                        !drag.is_current(tree, &rows.pool)
                            || drag
                                .hover
                                .is_some_and(|hover| !rows.hover_is_current(tree, drag, hover))
                    }) {
                        return true;
                    }
                    if let Some(failed) = &rows.failed_window {
                        // Keep dirty rows and queued reveals for the next viable window.
                        return failed.viewport != rows.viewport(tree, view.row_height)
                            || rows.skin.capacity != Some(failed.capacity)
                            || failed.model_revision != rows.model_revision
                            || failed.focus_sequence != focus.map(|request| request.sequence)
                            || focus.is_some_and(|request| !request.is_current(tree, root))
                            || failed.pinned
                                != rows.pinned_indices(tree, &view.model, view.rename.as_ref());
                    }
                    focus.is_some()
                        || rows.dirty
                        || rows.pending_scroll.is_some()
                        || rows.last_viewport != Some(rows.viewport(tree, view.row_height))
                })
        })
    }

    pub(crate) fn sync_tree_view_layout(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        if !self.owns(tree, store) {
            return;
        }
        let mut trees: SmallVec<[_; 4]> = self.tree_views.iter().copied().collect();
        trees.sort_unstable();
        for id in trees {
            if self.tree_view_needs_layout(tree, id) {
                let _ = self.refresh_tree_view(tree, store, id);
            }
        }
    }

    pub(in crate::runtime) fn retire_tree_view(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
    ) {
        tree.clear_logical_focus_cursors(self.controls[id].root);
        self.cancel_tree_rename(tree, id, false);
        if let Some(view) = self.tree_view_mut(id) {
            view.pending_skin = None;
            view.focus_requests.clear();
            view.typeahead.clear();
            if let Some(rows) = view.rows.take() {
                for node in rows.spring_targets.keys() {
                    self.spring_loads.remove(node);
                    tree.set_spring_load(*node, None);
                }
                for node in rows.by_node.keys() {
                    self.owners.remove(node);
                }
                rows.unmount(tree, store);
            }
        }
        self.timed.remove(&id);
    }
}
