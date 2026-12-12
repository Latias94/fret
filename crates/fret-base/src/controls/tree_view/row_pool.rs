use fret_core::{
    NodeKind, NodeStyle, PointerFilter,
    layout::{AxisSizing, ContainerTopology, Overflow, OverflowAnchor, Position},
    text::TextContent,
};
use fret_data::{GuardedRowAction, PathId, patch::RowTemplateCandidate};

use crate::{
    PartOwner,
    virtual_axis::{VirtualFocusOutcome, VirtualPlan},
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
    let (offset, extent) = canvas_window(axis, offset, extent);
    let frame = axis.begin_frame(offset, extent, ScrollAnchor::Start);
    let capacity = skin.capacity.unwrap_or(TreeViewSkin::DEFAULT_ROW_BUDGET);
    match axis.plan_budgeted(&frame, skin.overscan, &[], pins, capacity) {
        Ok(plan) => Ok(plan),
        Err(_) if skin.capacity.is_none() => Ok(axis.plan(&frame, 0, &[], pins)),
        Err(_) => Err(VirtualRowPoolError::Capacity(capacity)),
    }
}

fn canvas_window(axis: &VirtualAxis, offset: f64, extent: f64) -> (f64, f64) {
    let total = axis.total_size();
    let top = offset.clamp(0.0, total);
    let bottom = (offset + extent).clamp(top, total);
    (top, bottom - top)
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
            !matches!(tree.text_content(node), Some(TextContent::Plain(_)))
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
    last_viewport: Option<RowViewport>,
    pub(super) scene_origin: f64,
    pub(super) failed_window: Option<FailedWindow>,
    pub(super) dirty: bool,
    pub(super) pending_scroll: Option<f64>,
    canvas_resize: Option<u64>,
    binding_layout: FxHashMap<RowKey, (SlotToken, u64)>,
    pub(super) string_row_key: bool,
    pub(super) had_drop_zone: bool,
    sticky: Option<StickyParent>,
}

#[derive(Debug)]
pub(super) struct FailedWindow {
    viewport: RowViewport,
    row_revision: u64,
    pinned: SmallVec<[usize; 2]>,
    focus_sequence: Option<u64>,
    admission: Option<(u64, fret_core::RemovalCursor)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RowHost {
    pub(super) content: NodeId,
    pub(super) viewport: NodeId,
    pub(super) surface: NodeId,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct RowViewport {
    pub(super) offset: f64,
    pub(super) extent: f64,
    origin: f64,
    limit: f64,
}

impl RowViewport {
    pub(super) fn visible(self, axis: &VirtualAxis, offset: f64) -> (f64, f64) {
        canvas_window(axis, offset, self.extent)
    }

    fn native(self, offset: f64) -> f64 {
        offset + self.origin
    }

    fn clamp_native(self, offset: f64) -> f64 {
        offset.clamp(self.limit.min(0.0), self.limit.max(0.0))
    }

    pub(super) fn reachable(self, offset: f64) -> f64 {
        self.clamp_native(self.native(offset)) - self.origin
    }
}

#[derive(Debug)]
pub(super) struct PendingSkin {
    pub(super) host: RowHost,
    pub(super) skin: TreeViewSkin,
    pool: Option<VirtualRowPool<RowKey>>,
    last_attempt: Option<(RowViewport, u64)>,
}

impl PendingSkin {
    pub(super) fn new(
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        host: RowHost,
        skin: TreeViewSkin,
    ) -> Result<Self, TreeViewError> {
        let mut pool = Rows::new_pool(host.surface, &skin);
        pool.inherit_themes(tree, store, mount, host.content)?;
        Ok(Self {
            host,
            skin,
            pool: Some(pool),
            last_attempt: None,
        })
    }

    pub(super) fn inherit_themes(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
    ) {
        if let Some(pool) = &mut self.pool {
            let _ = pool.inherit_themes(tree, store, mount, self.host.content);
        }
    }

    fn should_retry(&self, tree: &UiTree, view: &TreeView) -> bool {
        self.pool.is_some() && self.last_attempt != Some(self.attempt_key(tree, view))
    }

    fn attempt_key(&self, tree: &UiTree, view: &TreeView) -> (RowViewport, u64) {
        (
            self.host.measure(tree, None, view.row_height),
            view.row_revision,
        )
    }

    fn is_untried(&self) -> bool {
        self.last_attempt.is_none()
    }
}

impl TreeView {
    /// Returns the sticky header for the last realized viewport, when present.
    pub fn sticky_parent(&self) -> Option<&StickyParent> {
        self.rows.as_ref()?.sticky.as_ref()
    }

    /// Borrows the blueprint mount currently serving the row's text address.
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

    /// Finds the resident semantic `item` node by text address.
    pub fn row_node(&self, key: &str) -> Option<NodeId> {
        self.row_node_by_key(&self.model.get_address(key)?.key)
    }

    /// Finds the resident semantic `item` node by typed key. Unmounted rows return `None`.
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

    /// Looks up the logical key currently bound to an indexed row part.
    pub fn row_typed_key(&self, part: NodeId) -> Option<&RowKey> {
        self.rows.as_ref()?.by_node.get(&part)
    }

    /// Captures the current pooled assignment for a row's text address.
    pub fn slot_token(&self, key: &TextRowKey) -> Option<SlotToken> {
        self.slot_token_by_key(&self.model.get_address(key)?.key)
    }

    pub(super) fn slot_token_by_key(&self, key: &RowKey) -> Option<SlotToken> {
        self.rows.as_ref()?.pool.slot_token(key)
    }

    /// Checks that the token still names the same live assignment in this pool.
    pub fn accepts_slot_token(&self, token: SlotToken) -> bool {
        self.rows
            .as_ref()
            .is_some_and(|rows| rows.pool.accepts_slot_token(token))
    }

    /// Resolves a mounted row's local field by text address.
    pub fn row_path(&self, key: &TextRowKey, field: &str) -> Option<PathId> {
        self.row_path_by_key(&self.model.get_address(key)?.key, field)
    }

    /// Resolves a mounted row's local field by typed key. The path is tied to the slot.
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

    /// Releases a deferred action only while all its captured endpoints are still current.
    pub fn validate_action(&self, tree: &UiTree, action: GuardedRowAction) -> Option<UiAction> {
        self.rows.as_ref()?.pool.validate_action(tree, action)
    }

    /// Counts mounted row slots, including parked slots available for reuse.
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
                style.topology = Some(ContainerTopology::Col);
                style.w = Some(AxisSizing::Fixed(Length::Percent(100.0)));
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
            scene_origin: 0.0,
            failed_window: None,
            dirty: true,
            pending_scroll: None,
            canvas_resize: None,
            binding_layout: FxHashMap::default(),
            string_row_key: false,
            had_drop_zone: false,
            sticky: None,
        })
    }

    pub(super) fn viewport(&self, tree: &UiTree, row_height: f32) -> RowViewport {
        self.host.measure(tree, Some(self.canvas), row_height)
    }

    pub(super) fn reveal_offset(
        &self,
        tree: &UiTree,
        model: &Model,
        axis: &VirtualAxis,
        row_height: f32,
        index: usize,
    ) -> Option<f64> {
        let viewport = self.viewport(tree, row_height);
        let current = self.pending_scroll.unwrap_or(viewport.offset);
        let inset = Self::sticky_at(model, axis, current)
            .filter(|(_, sticky, _)| sticky.index != index)
            .map_or(0.0, |(_, _, inset)| inset.min(viewport.extent));
        if index >= axis.item_count() {
            return None;
        }
        // The native viewport can start before the canvas or extend past its end.
        let start = axis.prefix(index) - inset;
        let end = axis.prefix(index + 1) - viewport.extent;
        Some(current.clamp(start.min(end), start.max(end)))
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

    pub(super) fn scroll_to(&self, tree: &mut UiTree, offset: f64, geometry: RowViewport) {
        let viewport = self.host.viewport;
        let mut requested = tree.scroll_offset_f64(viewport);
        requested[1] = geometry.clamp_native(geometry.native(offset));
        let _ = tree.set_scroll_offset_for_reveal_f64(viewport, requested);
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
        let viewport = self.viewport(tree, row_height);
        let pins = self.pinned_indices(tree, model, rename);
        plan_tree_window(
            axis,
            scroll.unwrap_or(viewport.offset),
            viewport.extent,
            &self.skin,
            &pins,
        )
        .map_err(Into::into)
    }

    fn probe_empty(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), TreeViewError> {
        let key = RowKey::default();
        let mut seed = |tree: &mut UiTree, store: &mut DataStore, value| {
            let values = [value, UiValue::from("")];
            self.pool
                .reconcile(tree, store, self.canvas, [(key.clone(), values.as_slice())])
        };
        match seed(tree, store, UiValue::U64(0)) {
            Err(VirtualRowPoolError::InvalidValue(name)) if name == "row_key" => {
                seed(tree, store, key.to_value())?;
                self.string_row_key = true;
            }
            result => result?,
        }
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
        store: &DataStore,
        mount: &MountedBlueprint,
        parts: RowParts,
        [top, height]: [f32; 2],
        indentation: f32,
    ) -> Result<(), fret_core::TreeError> {
        if let Some(indent) = parts.indent {
            tree.node_mut(indent)?.edit_style(|style| {
                style.w = Some(AxisSizing::Fixed(Length::Px(indentation)));
            })?;
        }
        if let Some(toggle) = parts.toggle
            && let Some(checked) = mount
                .active_prop(store, toggle, "checked")
                .and_then(|value| value.as_bool())
        {
            tree.set_pseudo_state(toggle, PseudoState::CHECKED, checked);
        }
        tree.node_mut(mount.root())?.edit_style(|style| {
            style.position = Position::Absolute;
            style.inset.top = Length::Px(top);
            style.inset.start = Length::Px(if parts.indent.is_some() {
                0.0
            } else {
                indentation
            });
            style.inset.end = Length::Px(0.0);
            style.w = None;
            style.h = Some(AxisSizing::Fixed(Length::Px(height)));
            style.overflow_anchor = OverflowAnchor::None;
            style.pointer_filter = PointerFilter::IgnoreSelf;
        })
    }

    pub(super) fn row_geometry(axis: &VirtualAxis, index: usize, scene_origin: f64) -> [f32; 2] {
        [
            axis.local_prefix(index, scene_origin),
            (axis.prefix(index + 1) - axis.prefix(index)) as f32,
        ]
    }

    pub(super) fn bind_window(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        model: &Model,
        (axis, scene_origin): (&VirtualAxis, f64),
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
                store,
                mount,
                parts,
                Self::row_geometry(axis, index, scene_origin),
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
        self.scene_origin = scene_origin;
        tree.set_scroll_scene_origin(self.host.viewport, [0.0, scene_origin]);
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
        let reachable = self.pending_scroll.map(|offset| viewport.reachable(offset));
        let plan = self.plan(tree, model, axis, row_height, rename, reachable)?;
        let origin = VirtualAxis::scene_origin(reachable.unwrap_or(viewport.offset));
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
            self.bind_window(tree, store, model, (axis, origin), indentation, window)?;
        } else if self.scene_origin != origin {
            for &index in &self.window {
                let entry = &model.entries[model.visible[index]];
                let mount = self
                    .pool
                    .row_mount(&entry.key)
                    .ok_or(VirtualRowPoolError::Detached)?;
                let parts = *self
                    .live
                    .get(&entry.key)
                    .ok_or(VirtualRowPoolError::Detached)?;
                Self::position_row(
                    tree,
                    store,
                    mount,
                    parts,
                    Self::row_geometry(axis, index, origin),
                    entry.depth as f32 * indentation,
                )?;
            }
            self.scene_origin = origin;
            tree.set_scroll_scene_origin(self.host.viewport, [0.0, origin]);
        }
        let height = Some(AxisSizing::Fixed(Length::Px(axis.total_size() as f32)));
        let layout = tree.settled_layout_revision();
        if tree
            .style(self.canvas)
            .is_some_and(|style| style.h != height)
        {
            tree.node_mut(self.canvas)?
                .edit_style(|style| style.h = height)?;
            self.canvas_resize = Some(layout);
        }
        if let Some(offset) = self.pending_scroll {
            self.scroll_to(tree, offset, viewport);
            // The next layout can extend the native range after a canvas resize.
            let requested = viewport.native(offset);
            if self.canvas_resize != Some(layout) || requested == viewport.clamp_native(requested) {
                self.pending_scroll = None;
            }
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
        self.last_viewport = Some(RowViewport {
            offset: reachable.unwrap_or(viewport.offset),
            ..viewport
        });
        Ok(())
    }

    fn unmount(mut self, tree: &mut UiTree, store: &mut DataStore) -> VirtualRowPool<RowKey> {
        tree.set_scroll_scene_origin(self.host.viewport, [0.0; 2]);
        let _ = self.pool.unmount(tree, store);
        let _ = tree.remove_subtree(self.canvas);
        self.pool
    }
}

impl RowHost {
    pub(super) fn extent(
        measured: Option<f32>,
        sizing: Option<AxisSizing>,
        row_height: f32,
    ) -> f32 {
        measured
            .filter(|&height| height > 0.0)
            .unwrap_or(match sizing {
                Some(AxisSizing::Fixed(Length::Px(height))) if height > 0.0 => height,
                _ => row_height,
            })
    }

    pub(super) fn measure(
        self,
        tree: &UiTree,
        canvas: Option<NodeId>,
        row_height: f32,
    ) -> RowViewport {
        let measured = tree.scroll_viewport_rect(self.viewport);
        let extent = Self::extent(
            measured.map(|rect| rect.height),
            tree.style(self.viewport).and_then(|style| style.h),
            row_height,
        );
        let origin = canvas
            .filter(|&canvas| {
                tree.local_bounds(canvas)
                    .is_some_and(|rect| rect.width > 0.0 || rect.height > 0.0)
            })
            .and_then(|canvas| tree.bounds(canvas))
            .or_else(|| tree.bounds(self.content))
            .zip(tree.bounds(self.viewport))
            .map_or(0.0, |(content, viewport)| {
                f64::from(content.y)
                    - f64::from(viewport.y)
                    - f64::from(measured.map_or(0.0, |rect| rect.y))
            });
        RowViewport {
            offset: tree.scroll_offset_f64(self.viewport)[1] - origin,
            extent: f64::from(extent),
            origin,
            limit: f64::from(tree.scroll_limit(self.viewport)[1]),
        }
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
        let mut candidate = PendingSkin::new(tree, store, mount, host, skin.clone())?;
        self.install_tree_view_skin(tree, store, id, &mut candidate, Some(mount))?;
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
        id: ControlId,
        candidate: &mut PendingSkin,
        mount: Option<&MountedBlueprint>,
    ) -> Result<(), TreeViewError> {
        let PendingSkin {
            host, skin, pool, ..
        } = candidate;
        if let Some(mount) = mount
            && let Some(view) = self.tree_view_mut(id)
            && let Some(rows) = &mut view.rows
            && rows.host == *host
            && tree.parent(rows.canvas) == Some(host.content)
            && rows.skin.shares_pool_layout(skin)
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
                    rows.pool.inherit_themes(tree, store, mount, host.content)?;
                    rows.skin = skin.clone();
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
        if skin.capacity == Some(0) {
            return Err(VirtualRowPoolError::Capacity(0).into());
        }
        let mut rows = Rows::attach_pool(
            tree,
            *host,
            skin.clone(),
            pool.take().ok_or(TreeViewError::Unavailable)?,
        )?;
        rows.drag_kind = view.drag_kind.or(rows.skin.drag_kind);
        let initialized = if view.model.visible.is_empty() {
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
            *pool = Some(rows.unmount(tree, store));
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
        mount: &MountedBlueprint,
        id: ControlId,
        host: RowHost,
        skin: TreeViewSkin,
    ) {
        if self.tree_view(id).is_none() {
            return;
        }
        let Ok(candidate) = PendingSkin::new(tree, store, mount, host, skin) else {
            return;
        };
        self.try_pending_tree_skin(tree, store, id, Box::new(candidate), Some(mount));
    }

    fn try_pending_tree_skin(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        mut candidate: Box<PendingSkin>,
        mount: Option<&MountedBlueprint>,
    ) {
        if self
            .install_tree_view_skin(tree, store, id, &mut candidate, mount)
            .is_ok()
        {
            return;
        }
        if self
            .tree_view(id)
            .and_then(|view| view.rows.as_ref())
            .is_some_and(|rows| {
                rows.host != candidate.host
                    || tree.parent(rows.canvas) != Some(candidate.host.content)
            })
        {
            self.retire_tree_view(tree, store, id);
        }
        if let Some(view) = self.tree_view_mut(id) {
            // Keep the last usable rows while the candidate waits for new geometry or capacity.
            candidate.last_attempt = Some(candidate.attempt_key(tree, view));
            view.pending_skin = candidate.pool.is_some().then_some(candidate);
        }
    }

    pub(in crate::runtime) fn settle_published_tree_skins(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
    ) {
        let instance = mount.root_instance();
        let mut pending: SmallVec<[_; 4]> = self
            .tree_views
            .iter()
            .copied()
            .filter(|&id| self.control_owned_by(id, instance))
            .filter(|&id| {
                self.tree_view(id)
                    .and_then(|view| view.pending_skin.as_deref())
                    .is_some_and(PendingSkin::is_untried)
            })
            .collect();
        pending.sort_unstable();
        for id in pending {
            if let Some(skin) = self
                .tree_view_mut(id)
                .and_then(|view| view.pending_skin.take())
            {
                self.try_pending_tree_skin(tree, store, id, skin, Some(mount));
                let _ = self.refresh_tree_view(tree, store, id);
            }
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
        let view = self.tree_view_mut(id).ok_or(TreeViewError::Unavailable)?;
        if view
            .pending_skin
            .as_ref()
            .is_some_and(|pending| pending.should_retry(tree, view))
            && let Some(pending) = view.pending_skin.take()
        {
            self.try_pending_tree_skin(tree, store, id, pending, None);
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
        let mut renames = SmallVec::<[_; 1]>::new();
        let mut range_edits = SmallVec::<[_; 2]>::new();
        if let Some(rows) = &mut view.rows {
            let previous_scroll = rows.pending_scroll;
            if let Some(index) = reveal {
                rows.pending_scroll = rows
                    .reveal_offset(tree, &view.model, &axis, view.row_height, index)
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
                if let TreeViewError::Pool(
                    VirtualRowPoolError::Capacity(_) | VirtualRowPoolError::Blueprint(_),
                ) = &error
                {
                    rows.failed_window = Some(FailedWindow {
                        viewport: rows.viewport(tree, view.row_height),
                        row_revision: view.row_revision,
                        pinned: rows.pinned_indices(tree, &view.model, view.rename.as_ref()),
                        focus_sequence: focus.map(|request| request.sequence),
                        // A rejected publication may become viable after data changes or another
                        // mount releases its reserved resources.
                        admission: matches!(
                            &error,
                            TreeViewError::Pool(VirtualRowPoolError::Blueprint(_))
                        )
                        .then(|| (store.value_revision(), tree.removal_cursor())),
                    });
                    if self.update_tree_hover(tree, id, None) {
                        self.project(tree, id);
                        if let Some(view) = self.tree_view_mut(id) {
                            view.sync_row_drop_zones(tree, store);
                        }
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
            let viewport = rows.viewport(tree, view.row_height);
            let (offset, extent) = viewport.visible(&axis, viewport.offset);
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
                    if request.rename {
                        renames.push((request.surface, seat, request.key.clone()));
                    }
                    view.land_cursor(request.seat_stamp, request.key);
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
        if let Some(view) = self.tree_view_mut(id) {
            view.sync_row_drop_zones(tree, store);
        }
        if let Some(rows) = self.tree_view_mut(id).and_then(|view| view.rows.as_mut()) {
            rows.pool.flush(tree, store)?;
        }
        self.settle_logical_focus(tree);
        for (surface, seat, key) in renames {
            self.start_tree_rename(tree, surface, id, &key, seat);
        }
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
                .is_some_and(|pending| pending.should_retry(tree, view))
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
                            || failed.row_revision != view.row_revision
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
            let admission_changed = self
                .tree_view_mut(id)
                .and_then(|view| view.rows.as_mut())
                .and_then(|rows| rows.failed_window.as_mut())
                .and_then(|failed| failed.admission.as_mut())
                .is_some_and(|(revision, removals)| {
                    *revision != store.value_revision()
                        || tree
                            .drain_removals(removals)
                            .map_or(true, |mut removed| removed.next().is_some())
                });
            if admission_changed || self.tree_view_needs_layout(tree, id) {
                let _ = self.refresh_tree_view(tree, store, id);
            } else if let Some(view) = self.tree_view_mut(id) {
                view.sync_row_drop_zones(tree, store);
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
            view.focus_requests.clear_cursors();
            view.active_cursor_seat = None;
            view.projected_focus_seat = None;
            view.typeahead.clear();
            if let Some(rows) = view.rows.take() {
                for node in rows.spring_targets.keys() {
                    self.spring_loads.remove(node);
                    tree.set_spring_load(*node, None);
                }
                for node in rows.by_node.keys() {
                    self.owners.remove(node);
                }
                let _ = rows.unmount(tree, store);
            }
        }
        self.timed.remove(&id);
    }
}
