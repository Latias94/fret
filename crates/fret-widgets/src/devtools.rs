//! Live `.fret` inspection and source editing.

use fret_core::{
    DirtyFlags, InputEvent, NodeId, NodeKind, NodeStyle, PointerButton, PointerFilter, PointerId,
    PseudoState, Transform2d, TreeError, UiAction, UiTree,
    behaviors::{Layer, LayerKind},
    input::KeyCode,
    layout::{Display, FlexDirection, Length, Overflow, Position},
    observe::{CoreFrameStats, InvalidationCause, SnapshotMode, UiObserver, UiSnapshot},
    semantics::{SemanticsFlags, SemanticsNode, SourceSpan},
    text::TextLayoutCache,
};
use fret_data::{
    BlueprintDraft, DataStore, MountId, NodeAddress, PatchOp, SandboxPolicy, UiBlueprint,
    UiValue as Value, ValidationIssue,
    blueprint::{BlueprintEntry, BlueprintError, PropExpr, parse_blueprint},
    patch::{MountOptions, MountedBlueprint, canonical_property},
};
use fret_render::{BatchBreakCounts, BatchBreakReason, BorderWidths, Color, Rect};
use smol_str::{SmolStr, format_smolstr};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use thiserror::Error;

static VISUAL_MOUNT: AtomicU64 = AtomicU64::new(1);
const KDL_NEWLINES: [char; 7] = [
    '\n', '\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}',
];
const MAX_MARKS: usize = 512;
const HIERARCHY_PAGE: usize = 64;
const INSPECTOR_TOOLS: &str = r##"
state visual_layout #false
state visual_clips #false
state visual_dirty #false
state visual_batches #false
state visual_hierarchy #false
state visual_rows #null
state visual_previous #false
state visual_next #false
style ".visual-selected" { bg "#426788"; }

template InspectorTools {
    box class=row {
        button class=control class:visual-selected="{visual_layout}" label="Layout" on-click="fret.visual.layout"
        button class=control class:visual-selected="{visual_clips}" label="Clips" on-click="fret.visual.clips"
        button class=control class:visual-selected="{visual_dirty}" label="Dirty" on-click="fret.visual.dirty"
        button class=control class:visual-selected="{visual_batches}" label="Batches" on-click="fret.visual.batches"
        button class=control class:visual-selected="{visual_hierarchy}" label="Tree" on-click="fret.visual.tree"
    }
    if "{visual_hierarchy}" {
        box flex-direction=column gap=2 {
            box class=row {
                if "{visual_previous}" { button class=control label="Previous rows" on-click="fret.visual.previous"; }
                if "{visual_next}" { button class=control label="Next rows" on-click="fret.visual.next"; }
            }
            for item=row in="{visual_rows}" key=id {
                box class=row padding-start="{row.indent}" {
                    if "{row.branch}" {
                        button class=control label="{row.fold}" aria-label="{row.fold_label}" \
                            on-click="fret.visual.fold" arg="{row.id}";
                    }
                    button class=control class:visual-selected="{row.selected}" label="{row.label}" on-click="fret.visual.select" arg="{row.id}"
                }
            }
        }
    }
}
template InspectorToolsEntry { use InspectorTools; }
"##;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum VisualInspectorError {
    #[error(transparent)]
    Source(#[from] BlueprintError),
    #[error(transparent)]
    Tree(#[from] TreeError),
    #[error("no authored node is selected")]
    NoSelection,
    #[error("expected an editable CSS-style property and one single-line KDL literal")]
    Property,
    #[error("patch rejected: {0:?}")]
    Patch(Vec<ValidationIssue>),
    #[error("the Visual Inspector panel template is incomplete")]
    Panel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VisualAction {
    Handled,
    Forward,
    Close,
}

/// Optional diagnostics. The selected node's box-model outline is independent of these layers.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct VisualOverlays {
    pub layout: bool,
    pub clips: bool,
    pub dirty: bool,
    pub batches: bool,
}

/// One renderer batch boundary, in the inspected surface's logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VisualBatchTrace {
    pub rect: Rect,
    pub instance_start: u32,
    pub reason: BatchBreakReason,
}

#[derive(Debug, Default)]
struct VisualObserver {
    dirty: AtomicBool,
    state: Mutex<Observed>,
}

#[derive(Debug, Default)]
struct Observed {
    stats: CoreFrameStats,
    dirty: BTreeMap<NodeId, u16>,
}

impl VisualObserver {
    fn state(&self) -> std::sync::MutexGuard<'_, Observed> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl UiObserver for VisualObserver {
    fn on_frame(&self, stats: CoreFrameStats) {
        self.state().stats = stats;
    }

    fn on_invalidation(&self, node: NodeId, _flags: DirtyFlags, _cause: InvalidationCause) {
        if self.dirty.load(Ordering::Relaxed) {
            let mut state = self.state();
            if state.dirty.len() < MAX_MARKS || state.dirty.contains_key(&node) {
                let count = state.dirty.entry(node).or_default();
                *count = count.saturating_add(1);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Mark {
    rect: Rect,
    fill: Color,
    border: Color,
}

#[derive(Debug, Default)]
struct Hierarchy {
    open: bool,
    expanded: BTreeSet<NodeId>,
    page: usize,
    more: bool,
    rows: Vec<HierarchyRow>,
}

#[derive(Debug, PartialEq, Eq)]
struct HierarchyRow {
    id: NodeId,
    key: SmolStr,
    label: SmolStr,
    indent: i64,
    branch: bool,
    expanded: bool,
    selected: bool,
}

#[derive(Debug, Default)]
struct PropertyDiff {
    tag: SmolStr,
    key: Option<SmolStr>,
    new_values: Vec<(SmolStr, String)>,
}

/// A `.fret` overlay for picking, inspecting, and editing the live tree.
#[derive(Debug)]
pub struct VisualInspector {
    surface: NodeId,
    panel: MountedBlueprint,
    selected: Option<NodeId>,
    overlay_root: NodeId,
    outlines: Vec<(NodeId, Mark)>,
    overlays: VisualOverlays,
    observer: Arc<VisualObserver>,
    heatmap: BTreeMap<NodeId, u16>,
    batch_trace: Vec<VisualBatchTrace>,
    batch_sampled: bool,
    hierarchy: Hierarchy,
    picking: bool,
    picked_pointer: Option<PointerId>,
    forced: Option<(NodeId, PseudoState)>,
    changes: BTreeMap<(SmolStr, u32, usize), PropertyDiff>,
    layout_pending: bool,
}

impl VisualInspector {
    pub fn mount(
        tree: &mut UiTree,
        surface: NodeId,
        store: &mut DataStore,
    ) -> Result<Self, VisualInspectorError> {
        tree.kind(surface).ok_or(TreeError::MissingNode)?;
        let blueprint = inspector_blueprint()?;
        let sequence = VISUAL_MOUNT.fetch_add(1, Ordering::Relaxed);
        let namespace = MountId(format_smolstr!("fret.visual.{sequence}"));
        let panel = blueprint.compile(&[])?.mount(
            tree,
            store,
            "VisualInspector",
            MountOptions {
                namespace: Some(namespace),
                track_changes: true,
                environment: fret_data::patch::EnvironmentScope::Shared(surface),
            },
        )?;
        let root = panel.root();
        tree.node_mut(root)
            .and_then(|mut node| node.set_semantics(Some(debug_semantics())))
            .unwrap_or_default();
        let mut style = tree.style(root).unwrap_or_default();
        style.width = Length::Px(318.0);
        style.flex_direction = FlexDirection::Column;
        tree.node_mut(root)
            .and_then(|mut node| node.set_style(style))?;
        tree.node_mut(root).and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [16.0, 54.0],
                ..Default::default()
            })
        })?;
        let overlay_root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.pointer_filter = PointerFilter::IgnoreTree;
                style.width = Length::Percent(100.0);
                style.height = Length::Percent(100.0);
                style.direction = fret_core::layout::LayoutDirection::Ltr;
            }),
        );
        tree.node_mut(overlay_root)?
            .set_semantics(Some(debug_semantics()))?;
        tree.open_layer(surface, visual_layer(overlay_root))?;
        tree.open_layer(surface, visual_layer(root))?;
        Ok(Self {
            surface,
            panel,
            selected: None,
            overlay_root,
            outlines: Vec::new(),
            overlays: VisualOverlays::default(),
            observer: Arc::default(),
            heatmap: BTreeMap::new(),
            batch_trace: Vec::new(),
            batch_sampled: false,
            hierarchy: Hierarchy::default(),
            picking: false,
            picked_pointer: None,
            forced: None,
            changes: BTreeMap::new(),
            layout_pending: true,
        })
    }

    pub fn root(&self) -> NodeId {
        self.panel.root()
    }

    pub fn namespace(&self) -> &MountId {
        self.panel.namespace()
    }

    fn set_visual(&self, store: &mut DataStore, name: &str, value: impl Into<std::sync::Arc<str>>) {
        self.set_state(store, name, Value::Str(value.into()));
    }

    fn set_state(&self, store: &mut DataStore, name: &str, value: Value) -> bool {
        if let Some(path) = store.find_path(&self.namespace().qualify(name)) {
            store.set(path, value)
        } else {
            false
        }
    }

    fn visual_text<'a>(&self, store: &'a DataStore, name: &str) -> &'a str {
        store
            .find_path(&self.namespace().qualify(name))
            .and_then(|id| store.get(id))
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    pub fn selected(&self) -> Option<NodeId> {
        self.selected
    }

    /// Install this observer while the inspector is open, or forward events to it from a host observer.
    pub fn observer(&self) -> Arc<dyn UiObserver> {
        self.observer.clone()
    }

    pub fn frame_stats(&self) -> CoreFrameStats {
        self.observer.state().stats
    }

    pub fn overlays(&self) -> VisualOverlays {
        self.overlays
    }

    /// Changes the displayed diagnostics on the next sync. Disabled streams do not retain samples.
    pub fn set_overlays(&mut self, overlays: VisualOverlays) {
        self.observer.dirty.store(overlays.dirty, Ordering::Relaxed);
        if !overlays.dirty {
            self.heatmap.clear();
            self.observer.state().dirty.clear();
        }
        if !overlays.batches {
            self.batch_trace.clear();
            self.batch_sampled = false;
        }
        self.overlays = overlays;
    }

    /// Selects a retained node on this surface, including nodes with no display or pointer events.
    pub fn select(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
        node: Option<NodeId>,
    ) -> Result<(), VisualInspectorError> {
        self.check_tree(tree)?;
        if node.is_some_and(|id| !self.subject(tree, id)) {
            return Err(VisualInspectorError::NoSelection);
        }
        self.clear_preview(tree, store, mounts);
        self.selected = node;
        self.describe(tree, store, mounts);
        self.layout_pending = true;
        Ok(())
    }

    /// Requests one trace snapshot when the batch overlay is enabled.
    pub fn wants_batch_trace(&self) -> bool {
        self.overlays.batches && !self.batch_sampled
    }

    /// Replaces the batch overlay with logical rects from one frame.
    pub fn set_batch_trace(&mut self, trace: impl IntoIterator<Item = VisualBatchTrace>) {
        self.batch_trace.clear();
        if self.overlays.batches {
            self.batch_sampled = true;
            self.batch_trace.extend(
                trace
                    .into_iter()
                    .filter(|batch| valid_rect(batch.rect))
                    .take(MAX_MARKS),
            );
        }
    }

    /// Intercepts a pick before dispatch. Plain Escape or window blur restores the panel.
    pub fn pick_input(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
        root: NodeId,
        event: &InputEvent,
    ) -> Result<bool, VisualInspectorError> {
        self.check_tree(tree)?;
        use InputEvent::*;
        Ok(match *event {
            PointerUp {
                id,
                button: PointerButton::Primary,
                ..
            }
            | PointerCancel { id }
                if self.picked_pointer == Some(id) =>
            {
                self.picked_pointer = None;
                true
            }
            PointerDown {
                button: PointerButton::Primary,
                id,
                point: [x, y],
            } if self.picking && root == self.surface => {
                let hit = tree.inspect_hit_test(root, [x, y]);
                self.select(tree, store, mounts, hit)?;
                self.set_picking(tree, false)?;
                self.picked_pointer = Some(id);
                true
            }
            _ if self.picking
                && (matches!(event, Cancel { .. })
                    || matches!(event, KeyDown { stroke, repeat: false }
                        if stroke.key == KeyCode::Escape && !stroke.modifiers.shortcut())) =>
            {
                self.set_picking(tree, false)?;
                true
            }
            WindowFocus(false) => {
                self.picked_pointer = None;
                self.set_picking(tree, false)?;
                false
            }
            _ => false,
        })
    }

    fn check_tree(&self, tree: &UiTree) -> Result<(), TreeError> {
        if self.panel.tree_id() != tree.id() {
            return Err(TreeError::ForeignTree);
        }
        Ok(())
    }

    fn set_picking(&mut self, tree: &mut UiTree, enabled: bool) -> Result<(), TreeError> {
        if self.picking == enabled {
            return Ok(());
        }
        tree.kind(self.surface).ok_or(TreeError::MissingNode)?;
        let display = if enabled {
            Display::None
        } else {
            Display::Flex
        };
        tree.node_mut(self.root())
            .and_then(|mut node| node.edit_style(|style| style.display = display))?;
        self.picking = enabled;
        self.sync_outline(tree)?;
        if !enabled {
            tree.open_layer(self.surface, visual_layer(self.root()))?;
        }
        Ok(())
    }

    /// Captures the inspected UI with debug overlays removed and secret content redacted.
    pub fn snapshot(&self, tree: &UiTree) -> UiSnapshot {
        let mut snapshot = tree.snapshot(SnapshotMode::Inspector);
        snapshot
            .nodes
            .retain(|node| !node.semantics.flags.contains(SemanticsFlags::DEBUG_OVERLAY));
        snapshot.focused = snapshot.focused.filter(|&id| {
            !tree
                .semantic_flags(id)
                .contains(SemanticsFlags::DEBUG_OVERLAY)
        });
        snapshot
    }

    /// Refreshes the retained outline after layout and reports whether it changed.
    pub fn sync_outline(&mut self, tree: &mut UiTree) -> Result<bool, TreeError> {
        self.check_tree(tree)?;
        tree.kind(self.surface).ok_or(TreeError::MissingNode)?;
        let marks = if self.picking {
            Vec::new()
        } else {
            self.marks(tree)
        };
        sync_marks(tree, self.overlay_root, &mut self.outlines, marks)
    }

    fn marks(&mut self, tree: &UiTree) -> Vec<Mark> {
        let mut marks = Vec::new();
        if self.overlays.layout || self.overlays.clips {
            self.layout_marks(tree, &mut marks);
        }
        if self.overlays.dirty {
            let mut invalidations = std::mem::take(&mut self.observer.state().dirty);
            invalidations.retain(|&node, _| self.painted_subject(tree, node));
            if !invalidations.is_empty() {
                self.heatmap = invalidations;
            }
            self.heatmap.retain(|&node, _| tree.kind(node).is_some());
            for (&node, &count) in &self.heatmap {
                if self.painted_subject(tree, node)
                    && let Some(rect) = tree.visual_bounds(node)
                {
                    let color = Color::from_srgb8(255, 96, 62, 255);
                    let alpha = (0.12 + f32::from(count) * 0.035).min(0.60);
                    marks.push(Mark {
                        rect,
                        fill: color.modulate_alpha(alpha),
                        border: Color::TRANSPARENT,
                    });
                }
            }
        }
        for batch in &self.batch_trace {
            marks.push(Mark {
                rect: batch.rect,
                fill: Color::TRANSPARENT,
                border: batch_color(batch.reason),
            });
        }
        let colors = [
            [230, 176, 99],
            [241, 220, 139],
            [112, 201, 146],
            [100, 173, 231],
        ];
        if let Some(boxes) = self
            .selected
            .filter(|&id| self.painted_subject(tree, id))
            .and_then(|id| tree.box_model(id))
        {
            marks.extend(
                boxes
                    .rects()
                    .into_iter()
                    .zip(colors)
                    .map(|(rect, [r, g, b])| {
                        let border = Color::from_srgb8(r, g, b, 255);
                        Mark {
                            rect,
                            fill: border.modulate_alpha(0.08),
                            border,
                        }
                    }),
            );
        }
        marks.retain(|mark| valid_rect(mark.rect));
        marks
    }

    fn layout_marks(&self, tree: &UiTree, marks: &mut Vec<Mark>) {
        let Some(viewport) = tree.visual_bounds(self.surface) else {
            return;
        };
        let mut pending: Vec<_> = self.branches(tree).rev().collect();
        while let Some(node) = pending.pop() {
            if marks.len() >= MAX_MARKS {
                break;
            }
            if tree
                .semantic_flags(node)
                .intersects(SemanticsFlags::DEBUG_OVERLAY | SemanticsFlags::HIDDEN)
            {
                continue;
            }
            if self.overlays.layout
                && let Some(rect) = tree
                    .visual_bounds(node)
                    .and_then(|bounds| bounds.intersection(viewport))
            {
                marks.push(wire(rect, Color::from_srgb8(88, 189, 228, 255)));
            }
            if self.overlays.clips
                && let Some(rect) = clip_bounds(tree, node, viewport)
            {
                marks.push(wire(rect, Color::from_srgb8(224, 94, 226, 255)));
            }
            pending.extend(
                tree.children(node)
                    .iter()
                    .rev()
                    .copied()
                    .filter(|&child| tree.layer_surface(child).is_none()),
            );
        }
    }

    fn branches<'a>(&self, tree: &'a UiTree) -> impl DoubleEndedIterator<Item = NodeId> + 'a {
        std::iter::once(self.surface).chain(
            tree.layers()
                .paint_order_in(self.surface)
                .map(|layer| layer.root),
        )
    }

    fn subject(&self, tree: &UiTree, id: NodeId) -> bool {
        if tree.kind(id).is_none()
            || tree
                .semantic_flags(id)
                .contains(SemanticsFlags::DEBUG_OVERLAY)
        {
            return false;
        }
        let parent = |node| tree.layer_surface(node).or_else(|| tree.parent(node));
        std::iter::successors(Some(id), |&node| parent(node)).any(|node| node == self.surface)
    }

    fn painted_subject(&self, tree: &UiTree, id: NodeId) -> bool {
        self.subject(tree, id) && !tree.semantic_flags(id).contains(SemanticsFlags::HIDDEN)
    }

    /// Receives both the observer counters and the renderer histogram without a GPU dependency.
    pub fn set_stats(
        &self,
        store: &mut DataStore,
        core: CoreFrameStats,
        batch_breaks: BatchBreakCounts,
    ) {
        use BatchBreakReason::*;
        let [pipeline, texture, order, transform, barrier, scissor] = [
            PipelineKind,
            TextureOrAtlasPage,
            OverlapOrder,
            TransformChange,
            Barrier,
            HardwareScissor,
        ]
        .map(|reason| batch_breaks.count(reason));
        self.set_visual(
            store,
            "stats",
            format!(
                "{} nodes · {} layouts · {} draws · {} glyphs\nBatch breaks  pipeline {pipeline} · texture {texture} · order {order} · transform {transform} · barrier {barrier} · scissor {scissor}",
                core.live_nodes, core.layout_passes, core.draw_commands, core.glyphs
            ),
        );
    }

    pub fn flush(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), BlueprintError> {
        self.refresh_hierarchy(tree, store);
        self.panel.flush(tree, store).map(drop)
    }

    fn refresh_hierarchy(&mut self, tree: &UiTree, store: &mut DataStore) {
        if self.selected.is_some_and(|node| !self.subject(tree, node)) {
            self.selected = None;
            self.set_visual(store, "selection", "Pick a node");
            self.set_visual(store, "source", "");
        }
        for (name, enabled) in [
            ("visual_layout", self.overlays.layout),
            ("visual_clips", self.overlays.clips),
            ("visual_dirty", self.overlays.dirty),
            ("visual_batches", self.overlays.batches),
            ("visual_hierarchy", self.hierarchy.open),
        ] {
            self.layout_pending |= self.set_state(store, name, Value::Bool(enabled));
        }
        if !self.hierarchy.open {
            return;
        }
        self.hierarchy
            .expanded
            .retain(|&node| tree.kind(node).is_some());
        let mut rows = self.hierarchy_page(tree, self.hierarchy.page);
        if rows.is_empty() && self.hierarchy.page != 0 {
            self.hierarchy.page = 0;
            rows = self.hierarchy_page(tree, 0);
        }
        self.hierarchy.more = rows.len() > HIERARCHY_PAGE;
        rows.truncate(HIERARCHY_PAGE);
        if rows != self.hierarchy.rows {
            let value = Value::List(rows.iter().map(HierarchyRow::value).collect());
            self.layout_pending |= self.set_state(store, "visual_rows", value);
            self.hierarchy.rows = rows;
        }
        self.layout_pending |= self.set_state(
            store,
            "visual_previous",
            Value::Bool(self.hierarchy.page != 0),
        );
        self.layout_pending |=
            self.set_state(store, "visual_next", Value::Bool(self.hierarchy.more));
    }

    fn hierarchy_page(&self, tree: &UiTree, page: usize) -> Vec<HierarchyRow> {
        let mut rows = Vec::new();
        let mut skipped = page.saturating_mul(HIERARCHY_PAGE);
        let mut pending: Vec<_> = self.branches(tree).rev().map(|node| (node, 0)).collect();
        while let Some((node, depth)) = pending.pop() {
            let flags = tree.semantic_flags(node);
            let Some(style) = tree
                .style(node)
                .filter(|_| !flags.contains(SemanticsFlags::DEBUG_OVERLAY))
            else {
                continue;
            };
            let children = tree
                .children(node)
                .iter()
                .copied()
                .filter(|&child| tree.layer_surface(child).is_none());
            let expanded = self.hierarchy.expanded.contains(&node);
            if skipped != 0 {
                skipped -= 1;
            } else {
                let label = if flags.contains(SemanticsFlags::SECRET) {
                    "[redacted]".into()
                } else {
                    tree.key(node).map_or_else(
                        || {
                            let role = tree
                                .semantic_node(node)
                                .map(|semantics| semantics.role)
                                .unwrap_or_default();
                            format_smolstr!("{role:?} {node:?}")
                        },
                        SmolStr::new,
                    )
                };
                let status = match (
                    style.display == Display::None,
                    style.pointer_filter == PointerFilter::IgnoreTree,
                ) {
                    (true, true) => " · display:none · pointer-filter:ignore-tree",
                    (true, false) => " · display:none",
                    (false, true) => " · pointer-filter:ignore-tree",
                    _ if flags.contains(SemanticsFlags::HIDDEN) => " · hidden",
                    _ => "",
                };
                rows.push(HierarchyRow {
                    id: node,
                    key: format_smolstr!("{node:?}"),
                    label: format_smolstr!("{label}{status}"),
                    indent: depth * 10,
                    branch: children.clone().next().is_some(),
                    expanded,
                    selected: self.selected == Some(node),
                });
                if rows.len() > HIERARCHY_PAGE {
                    break;
                }
            }
            if expanded {
                pending.extend(children.rev().map(|child| (child, depth.min(7) + 1)));
            }
        }
        rows
    }

    /// Refreshes the outline and requests a follow-up frame after mounting or editing.
    pub fn sync(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<bool, VisualInspectorError> {
        self.flush(tree, store)?;
        Ok(self.sync_outline(tree)? | std::mem::take(&mut self.layout_pending))
    }

    pub fn close(
        mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
        text: &mut TextLayoutCache,
    ) -> Result<(), VisualInspectorError> {
        self.check_tree(tree)?;
        self.clear_preview(tree, store, mounts);
        self.set_overlays(VisualOverlays::default());
        let _ = tree.remove_subtree(self.overlay_root);
        self.panel.take_delta(store);
        for id in self.panel.unmount(tree, store).removed {
            text.remove((tree.id(), id));
        }
        Ok(())
    }

    pub fn edit(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
        name: &str,
        literal: &str,
    ) -> Result<(), VisualInspectorError> {
        self.check_tree(tree)?;
        let id = self
            .selected
            .filter(|&id| {
                self.subject(tree, id) && !tree.semantic_flags(id).contains(SemanticsFlags::SECRET)
            })
            .ok_or(VisualInspectorError::NoSelection)?;
        let index = owner_index(tree, mounts, id).ok_or(VisualInspectorError::NoSelection)?;
        let mounted = &mut *mounts[index];
        let span = mounted
            .source_span(id)
            .ok_or(VisualInspectorError::NoSelection)?;
        let tag = mounted.tag(id).ok_or(VisualInspectorError::NoSelection)?;
        let name = name.trim();
        let mut entry = visual_property(name, literal)?;
        let name = canonical_property(tag, name);
        let tag = SmolStr::new(tag);
        let namespace = mounted.namespace().0.clone();
        let key = tree.key(id).map(SmolStr::new);
        entry.span = mounted.property_source(id, name).unwrap_or(span);
        let op = PatchOp::UpdateProps {
            target: NodeAddress::SourceSpan(span),
            props: vec![entry],
        };
        BlueprintDraft::from_mounted(mounted)
            .apply(tree, store, mounted, &SandboxPolicy::trusted(), [op])
            .map_err(VisualInspectorError::Patch)?;
        let diff = self
            .changes
            .entry((namespace, span.file_id, span.start))
            .or_insert_with(|| PropertyDiff {
                tag,
                key,
                ..Default::default()
            });
        diff.new_values.retain(|(property, _)| property != name);
        diff.new_values.push((name.into(), literal.trim().into()));
        self.layout_pending = true;
        self.describe(tree, store, mounts);
        Ok(())
    }

    /// Exports the revised KDL entries with the source node's file and byte offset.
    pub fn export_diff(&self) -> String {
        use std::fmt::Write as _;
        let mut diff = String::new();
        for ((namespace, file, byte), node) in &self.changes {
            let _ = write!(diff, "// Source file {file}, byte {byte}, mount ");
            write_kdl_string(&mut diff, namespace);
            diff.push('\n');
            write_kdl_string(&mut diff, &node.tag);
            if let Some(key) = &node.key {
                diff.push_str(" id=");
                write_kdl_string(&mut diff, key);
            }
            for (name, literal) in &node.new_values {
                let _ = write!(diff, " {name}={literal}");
            }
            diff.push('\n');
        }
        diff
    }

    /// Routes only actions originating in the inspector. Pass other actions to the application.
    pub fn handle_action(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
        action: &UiAction,
    ) -> Result<VisualAction, VisualInspectorError> {
        self.check_tree(tree)?;
        let UiAction::Trigger {
            source,
            action: id,
            payload,
            ..
        } = action
        else {
            if let UiAction::SetPath { source, .. } = action
                && self.owns(tree, *source)
            {
                store.route_action(tree.id(), action.clone());
                return Ok(VisualAction::Handled);
            }
            return Ok(VisualAction::Forward);
        };
        if !self.owns(tree, *source) {
            return Ok(VisualAction::Forward);
        }
        match store.action_interner().resolve(*id) {
            Some("fret.visual.close") => return Ok(VisualAction::Close),
            Some("fret.visual.pick") => self.set_picking(tree, true)?,
            Some("fret.visual.snapshot") => self.write_snapshot(tree, store),
            Some("fret.visual.export") => self.set_visual(store, "export", self.export_diff()),
            Some("fret.visual.layout") => self.toggle_overlay(|flags| &mut flags.layout),
            Some("fret.visual.clips") => self.toggle_overlay(|flags| &mut flags.clips),
            Some("fret.visual.dirty") => self.toggle_overlay(|flags| &mut flags.dirty),
            Some("fret.visual.batches") => self.toggle_overlay(|flags| &mut flags.batches),
            Some("fret.visual.tree") => {
                self.hierarchy.open = !self.hierarchy.open;
                self.hierarchy.expanded.insert(self.surface);
            }
            Some("fret.visual.previous") => {
                self.hierarchy.page = self.hierarchy.page.saturating_sub(1)
            }
            Some("fret.visual.next") if self.hierarchy.more => self.hierarchy.page += 1,
            Some("fret.visual.fold") => {
                if let Some(node) = self.hierarchy.node(payload.as_ref())
                    && !self.hierarchy.expanded.remove(&node)
                {
                    self.hierarchy.expanded.insert(node);
                }
            }
            Some("fret.visual.select") => {
                if let Some(node) = self
                    .hierarchy
                    .node(payload.as_ref())
                    .filter(|&id| self.subject(tree, id))
                {
                    self.select(tree, store, mounts, Some(node))?;
                }
            }
            Some("fret.visual.apply") => {
                let name = self.visual_text(store, "property").trim().to_owned();
                let literal = self.visual_text(store, "literal").to_owned();
                let report = match self.edit(tree, store, mounts, &name, &literal) {
                    Ok(()) => format!("Applied {name}"),
                    Err(error) => error.to_string(),
                };
                self.set_visual(store, "report", report);
            }
            Some("fret.visual.hover") => {
                self.toggle_preview(tree, store, mounts, PseudoState::HOVERED)
            }
            Some("fret.visual.active") => {
                self.toggle_preview(tree, store, mounts, PseudoState::ACTIVE)
            }
            Some("fret.visual.focus") => self.toggle_preview(
                tree,
                store,
                mounts,
                PseudoState::FOCUSED | PseudoState::FOCUS_VISIBLE,
            ),
            Some("fret.visual.reset") => {
                self.clear_preview(tree, store, mounts);
                self.describe(tree, store, mounts);
            }
            _ => return Ok(VisualAction::Forward),
        }
        Ok(VisualAction::Handled)
    }

    fn owns(&self, tree: &UiTree, id: NodeId) -> bool {
        std::iter::successors(Some(id), |&node| tree.parent(node)).any(|node| node == self.root())
    }

    fn toggle_overlay(&mut self, which: impl FnOnce(&mut VisualOverlays) -> &mut bool) {
        let mut overlays = self.overlays;
        let enabled = which(&mut overlays);
        *enabled = !*enabled;
        self.set_overlays(overlays);
    }

    fn describe(&self, tree: &UiTree, store: &mut DataStore, mounts: &[&mut MountedBlueprint]) {
        let Some((id, node)) = self
            .selected
            .and_then(|id| Some((id, tree.semantic_node(id)?)))
        else {
            self.set_visual(store, "selection", "Pick a node");
            self.set_visual(store, "source", "");
            return;
        };
        self.set_visual(
            store,
            "selection",
            format!(
                "{:?} · {:?} {}",
                id,
                node.role,
                node.label.as_deref().unwrap_or_default()
            ),
        );
        let authored = self.visual_text(store, "property").trim();
        let location = owner_index(tree, mounts, id).map_or_else(
            || {
                node.source_span
                    .map_or_else(|| "Rust node".to_owned(), format_span)
            },
            |index| {
                let mounted = &*mounts[index];
                let span = mounted
                    .property_source(id, authored)
                    .or_else(|| mounted.source_span(id));
                span.map_or_else(
                    || "Rust node".to_owned(),
                    |span| format!("{} · {}", mounted.namespace().0, format_span(span)),
                )
            },
        );
        self.set_visual(store, "source", location);
    }

    fn write_snapshot(&self, tree: &UiTree, store: &mut DataStore) {
        use std::fmt::Write as _;
        let snapshot = self.snapshot(tree);
        let mut text = format!(
            "{} semantic nodes, focus {:?}",
            snapshot.nodes.len(),
            snapshot.focused
        );
        if let Some(node) = snapshot
            .nodes
            .iter()
            .find(|node| Some(node.id) == self.selected)
        {
            let _ = write!(
                text,
                "\n{:?} · {:?} · {:?}",
                node.semantics.role, node.bounds, node.state
            );
        }
        for (_, key, value) in store.inspect_paths(DataStore::INSPECT_COLLECTION_LIMIT) {
            let preview =
                value.map_or_else(|| "[redacted]".to_owned(), |value| visual_value(value, 0));
            let _ = write!(text, "\n{key} = {preview}");
        }
        self.set_visual(store, "report", text);
    }

    fn toggle_preview(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
        flag: PseudoState,
    ) {
        if let Some(id) = self.selected.filter(|&id| self.subject(tree, id))
            && let Some(index) = owner_index(tree, mounts, id)
        {
            let mut state = self
                .forced
                .filter(|(node, _)| *node == id)
                .map_or(tree.pseudo_state(id), |(_, state)| state);
            state.set(flag, !state.contains(flag));
            if mounts[index].force_pseudo(tree, store, id, Some(state)) {
                self.forced = Some((id, state));
                self.describe(tree, store, mounts);
            }
        }
    }

    fn clear_preview(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
    ) {
        if let Some((id, _)) = self.forced.take()
            && tree.kind(id).is_some()
            && let Some(index) = owner_index(tree, mounts, id)
        {
            let _ = mounts[index].force_pseudo(tree, store, id, None);
        }
    }
}

impl Hierarchy {
    fn node(&self, value: Option<&Value>) -> Option<NodeId> {
        let key = value?.as_str()?;
        self.rows
            .iter()
            .find(|row| row.key == key)
            .map(|row| row.id)
    }
}

impl HierarchyRow {
    fn value(&self) -> Value {
        let (fold, action) = if self.expanded {
            ("▾", "Collapse")
        } else {
            ("▸", "Expand")
        };
        Value::Object(Arc::new(
            [
                ("id".into(), Value::Str(self.key.as_str().into())),
                ("label".into(), Value::Str(self.label.as_str().into())),
                ("indent".into(), Value::I64(self.indent)),
                ("fold".into(), Value::Str(fold.into())),
                (
                    "fold_label".into(),
                    Value::Str(format!("{action} {}", self.label).into()),
                ),
                ("branch".into(), Value::Bool(self.branch)),
                ("selected".into(), Value::Bool(self.selected)),
            ]
            .into(),
        ))
    }
}

fn inspector_blueprint() -> Result<UiBlueprint, VisualInspectorError> {
    let mut panel = parse_blueprint(include_str!("visual_inspector.fret"))?;
    let mut tools = parse_blueprint(INSPECTOR_TOOLS)?;
    let entry = tools
        .declarations
        .pop()
        .and_then(|mut template| template.children.pop())
        .ok_or(VisualInspectorError::Panel)?;
    let container = panel
        .declarations
        .iter_mut()
        .find(|node| {
            node.tag == "template"
                && node.arg(0).and_then(BlueprintEntry::as_str) == Some("VisualInspector")
        })
        .and_then(|template| template.children.first_mut())
        .ok_or(VisualInspectorError::Panel)?;
    container.children.push(entry);
    panel.declarations.extend(tools.declarations);
    Ok(panel)
}

fn owner_index(tree: &UiTree, mounts: &[&mut MountedBlueprint], node: NodeId) -> Option<usize> {
    mounts
        .iter()
        .position(|mount| mount.tree_id() == tree.id() && mount.tag(node).is_some())
}

fn wire(rect: Rect, border: Color) -> Mark {
    Mark {
        rect,
        fill: Color::TRANSPARENT,
        border,
    }
}

fn valid_rect(rect: Rect) -> bool {
    rect.width > 0.0
        && rect.height > 0.0
        && [
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            rect.x + rect.width,
            rect.y + rect.height,
        ]
        .into_iter()
        .all(f32::is_finite)
}

fn clip_bounds(tree: &UiTree, node: NodeId, surface: Rect) -> Option<Rect> {
    let style = tree.style(node)?;
    let [clip_x, clip_y] = [style.overflow_x, style.overflow_y]
        .map(|overflow| style.clip_children || overflow != Overflow::Visible);
    if !clip_x && !clip_y {
        return None;
    }
    let bounds = tree.local_bounds(node)?;
    let world = tree.world_affine(node)?;
    let visible = world.inverse(1e-6)?.bounds(surface);
    let rect = Rect::new(
        if clip_x { 0.0 } else { visible.x },
        if clip_y { 0.0 } else { visible.y },
        if clip_x { bounds.width } else { visible.width },
        if clip_y {
            bounds.height
        } else {
            visible.height
        },
    );
    world.bounds(rect).intersection(surface)
}

fn batch_color(reason: BatchBreakReason) -> Color {
    let [r, g, b] = match reason {
        BatchBreakReason::PipelineKind => [248, 212, 91],
        BatchBreakReason::TextureOrAtlasPage => [247, 161, 77],
        BatchBreakReason::OverlapOrder => [239, 113, 103],
        BatchBreakReason::TransformChange => [131, 156, 247],
        BatchBreakReason::Barrier => [228, 110, 190],
        BatchBreakReason::HardwareScissor => [105, 226, 171],
        _ => [235, 235, 235],
    };
    Color::from_srgb8(r, g, b, 255)
}

fn sync_marks(
    tree: &mut UiTree,
    root: NodeId,
    outlines: &mut Vec<(NodeId, Mark)>,
    marks: Vec<Mark>,
) -> Result<bool, TreeError> {
    tree.kind(root).ok_or(TreeError::MissingNode)?;
    let mut changed = outlines.len() != marks.len();
    for (node, _) in outlines.drain(marks.len().min(outlines.len())..) {
        let _ = tree.remove_subtree(node);
    }
    for (index, mark) in marks.into_iter().enumerate() {
        if let Some((node, previous)) = outlines.get_mut(index)
            && tree.kind(*node).is_some()
        {
            if *previous != mark {
                tree.node_mut(*node)?.set_style(mark_style(mark))?;
                *previous = mark;
                changed = true;
            }
        } else {
            let node = tree.spawn_child(root, NodeKind::Box, mark_style(mark))?;
            if let Some(slot) = outlines.get_mut(index) {
                *slot = (node, mark);
                let order = outlines.iter().map(|&(node, _)| node).collect::<Vec<_>>();
                tree.reorder_children(root, &order)?;
            } else {
                outlines.push((node, mark));
            }
            changed = true;
        }
    }
    Ok(changed)
}

fn mark_style(Mark { rect, fill, border }: Mark) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.position = Position::Absolute;
        style.inset.left = Some(Length::Px(rect.x));
        style.inset.top = Length::Px(rect.y);
        style.width = Length::Px(rect.width);
        style.height = Length::Px(rect.height);
        style.pointer_filter = PointerFilter::IgnoreTree;
        style.background = fill;
        style.border_color = border;
        style.paint_border = Some(BorderWidths([1.0; 4]));
    })
}

fn format_span(
    SourceSpan {
        file_id,
        start,
        len,
    }: SourceSpan,
) -> String {
    format!(
        "Source {file_id} · bytes {start}–{}",
        start.saturating_add(len)
    )
}

fn visual_value(value: &Value, depth: u8) -> String {
    let limit = DataStore::INSPECT_COLLECTION_LIMIT;
    match value {
        Value::List(items) if depth < 2 => items
            .iter()
            .take(limit)
            .map(|item| visual_value(item, depth + 1))
            .collect::<Vec<_>>()
            .join(", "),
        Value::Object(fields) if depth < 2 => fields
            .iter()
            .take(limit)
            .map(|(name, item)| format!("{name}: {}", visual_value(item, depth + 1)))
            .collect::<Vec<_>>()
            .join(", "),
        Value::List(items) => format!("{} items", items.len()),
        Value::Object(fields) => format!("{} fields", fields.len()),
        Value::Str(text) => text.chars().take(160).collect(),
        Value::Bool(value) => value.to_string(),
        Value::I64(value) => value.to_string(),
        Value::F64(value) => value.to_string(),
        Value::Vec2(value) => format!("{value:?}"),
        Value::Vec3(value) => format!("{value:?}"),
        Value::Vec4(value) => format!("{value:?}"),
        Value::Color(value) => format!("{:?}", value.to_array()),
        _ => String::new(),
    }
}

fn debug_semantics() -> SemanticsNode {
    SemanticsNode::default().with(|node| {
        node.flags = SemanticsFlags::DEBUG_OVERLAY;
    })
}

fn visual_layer(root: NodeId) -> Layer {
    Layer::new(root, LayerKind::Persistent)
}

fn write_kdl_string(out: &mut String, text: &str) {
    use std::fmt::Write as _;
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control()
                || matches!(ch, '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}') =>
            {
                let _ = write!(out, "\\u{{{:x}}}", u32::from(ch));
            }
            _ => out.push(ch),
        }
    }
    out.push('"');
}

fn visual_property(name: &str, literal: &str) -> Result<BlueprintEntry, VisualInspectorError> {
    if matches!(name, "" | "id" | "key")
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'-' || byte.is_ascii_digit())
        || literal.contains(KDL_NEWLINES)
    {
        return Err(VisualInspectorError::Property);
    }
    let literal = literal.trim();
    let source = format!("template \"Edit\" {{ box {name}={literal}; }}");
    let document = parse_blueprint(&source)?;
    let [template] = document.declarations.as_slice() else {
        return Err(VisualInspectorError::Property);
    };
    let [node] = template.children.as_slice() else {
        return Err(VisualInspectorError::Property);
    };
    let [entry] = node.entries.as_ref() else {
        return Err(VisualInspectorError::Property);
    };
    if entry.name.as_deref() != Some(name)
        || entry.span.len != name.len() + 1 + literal.len()
        || !node.children.is_empty()
        || !matches!(entry.value, PropExpr::Literal(_))
    {
        return Err(VisualInspectorError::Property);
    }
    Ok(entry.clone())
}
