use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

use dockspace::{
    CloseOutcome, ClosePolicy, CloseResolution, CloseScope, DockDocument, DockLayout, DockNode,
    DockPolicy, DockRoot, Dockspace, DragSource, DropZone, ExternalKey, ItemId, ItemKeyMap,
    LayoutDirection, LogicalPoint, LogicalRect, LogicalSize, RootId, SurfaceId as DockSurfaceId,
    TabDecl, TabKey, UnknownKeyPolicy,
};
use fret_core::{
    PointerId,
    input::InputDeviceId,
    text::{ResolvedTextStyle, TextLayoutCache},
};
use fret_dockspace::{
    DockChromeState, DockInputController, PaneCapture, PanePlacement, SolvedSurface, StaticMetrics,
    TabLabelMeasurer, TabTextNodes,
};
use fret_render::{DrawList, SurfaceMapping};

use super::{
    CloseDecision, HostApp, HostError, HostSession, HostWindowId, SurfaceId, input::PhysicalPress,
    window::sample_accessibility_scroll,
};

#[path = "native_dock.rs"]
pub(super) mod native_dock;

pub(super) const DOCK_SURFACE: DockSurfaceId = DockSurfaceId::new(1);
pub(super) type DockContact = (InputDeviceId, PointerId);

pub(super) fn dock_metrics() -> StaticMetrics {
    StaticMetrics::with_min_pane_size(
        LogicalSize::new(96.0, 68.0).expect("valid minimum dock pane size"),
    )
}

fn policy() -> DockPolicy {
    DockPolicy {
        allow_contained_floating: true,
        allow_multiview: true,
        close: ClosePolicy::Confirm,
        ..DockPolicy::default()
    }
}

fn first_item_in_node(node: &DockNode, exclude: Option<ItemId>) -> Option<ItemId> {
    match node {
        DockNode::Pane(item) => (*item != exclude.unwrap_or(ItemId::new(0))).then_some(*item),
        DockNode::Tabs { tabs, .. } => tabs.iter().find_map(|tab| match tab {
            TabDecl::Item(item) => (*item != exclude.unwrap_or(ItemId::new(0))).then_some(*item),
            TabDecl::Layout { node, .. } => first_item_in_node(node, exclude),
        }),
        DockNode::Split { children, .. } => children
            .iter()
            .find_map(|(child, _)| first_item_in_node(child, exclude)),
        DockNode::Grid { children, .. } => children
            .iter()
            .find_map(|child| first_item_in_node(child, exclude)),
    }
}

pub(super) struct DockContainer {
    pub(super) dock: Dockspace,
    pub(super) chrome: DockChromeState,
    pub(super) input: DockInputController,
    pub(super) keys: Option<ItemKeyMap>,
    bindings: HashMap<ItemId, SurfaceId>,
    items: HashMap<SurfaceId, ItemId>,
    pub(super) presented: Option<DockPresentation>,
    pub(super) list: DrawList,
    pub(super) titles: TabTextNodes,
    pub(super) epoch: u64,
    pub(super) swallowed_release: HashSet<DockContact>,
    pub(super) hovered: HashMap<DockContact, ItemId>,
    pub(super) captures: HashMap<DockContact, PaneCapture>,
    pub(super) dock_presses: HashSet<DockContact>,
    pub(super) physical_presses: HashMap<DockContact, PhysicalPress>,
    pub(super) file_target: Option<(SurfaceId, [f32; 2])>,
    pub(super) scroll: super::driver::DockScroll,
    pub(super) pending_focus: Option<ItemId>,
    pub(super) pending_closes: Vec<dockspace::ClosePlan>,
    pub(super) input_clock: std::time::Instant,
    pub(super) a11y: DockAccessibility,
    pub(super) closing: HashSet<SurfaceId>,
    pub(super) native: native_dock::NativeDock,
    #[cfg(feature = "backend-wgpu")]
    pub(super) slot_placements: Vec<(SurfaceId, u32)>,
}

pub(super) struct DockPresentation {
    pub(super) surface: SolvedSurface,
    pub(super) mapping: SurfaceMapping,
}

impl DockContainer {
    fn new(
        dock: Dockspace,
        keys: Option<ItemKeyMap>,
        bindings: HashMap<ItemId, SurfaceId>,
    ) -> Result<Self, HostError> {
        if dock.primary_surface() != DOCK_SURFACE {
            return Err(HostError::Dock);
        }
        let items: HashMap<_, _> = bindings
            .iter()
            .map(|(&item, &surface)| (surface, item))
            .collect();
        if items.len() != bindings.len()
            || (keys.is_some()
                && dock
                    .all_items()
                    .into_iter()
                    .any(|item| !bindings.contains_key(&item)))
        {
            return Err(HostError::Dock);
        }
        Ok(Self {
            dock,
            chrome: DockChromeState::new(),
            input: DockInputController::new(),
            keys,
            bindings,
            items,
            presented: None,
            list: DrawList::new(),
            titles: TabTextNodes::new(),
            epoch: 0,
            swallowed_release: HashSet::new(),
            hovered: HashMap::new(),
            captures: HashMap::new(),
            dock_presses: HashSet::new(),
            physical_presses: HashMap::new(),
            file_target: None,
            scroll: Default::default(),
            pending_focus: None,
            pending_closes: Vec::new(),
            input_clock: std::time::Instant::now(),
            a11y: DockAccessibility::default(),
            closing: HashSet::new(),
            native: native_dock::NativeDock::default(),
            #[cfg(feature = "backend-wgpu")]
            slot_placements: Vec::new(),
        })
    }

    pub(super) fn has_active_manipulation(&self) -> bool {
        self.input.has_active_gesture(&self.dock)
    }

    pub(super) fn is_item_open(&self, item: ItemId) -> bool {
        self.dock.item_location(item).is_some()
    }

    pub(super) fn is_primary_item(&self, item: ItemId) -> bool {
        self.dock
            .item_location(item)
            .is_some_and(|location| location.surface == DOCK_SURFACE)
    }

    pub(super) fn item(&self, surface: SurfaceId) -> ItemId {
        self.items
            .get(&surface)
            .copied()
            .unwrap_or(ItemId::new(surface.0))
    }

    pub(super) fn surface(&self, item: ItemId) -> SurfaceId {
        self.bindings
            .get(&item)
            .copied()
            .unwrap_or(SurfaceId(item.get()))
    }

    pub(super) fn bound_item(&self, surface: SurfaceId) -> Option<ItemId> {
        if self.keys.is_some() {
            self.items.get(&surface).copied()
        } else {
            Some(ItemId::new(surface.0))
        }
    }

    pub(super) fn placement(&self, surface: SurfaceId) -> Option<PanePlacement> {
        let item = self.bound_item(surface)?;
        if !self.is_primary_item(item) {
            return None;
        }
        self.presented.as_ref()?.surface.placement(item)
    }

    pub(super) fn mouse_pane_hit(&self, point: [f32; 2]) -> Option<(SurfaceId, [f32; 2])> {
        let frame = self.presented.as_ref()?;
        if !frame.mapping.contains_logical_point(point) {
            return None;
        }
        let position = LogicalPoint::new(f64::from(point[0]), f64::from(point[1])).ok()?;
        let (pane, local) = frame.surface.pane_hit(position)?;
        self.is_primary_item(pane.item)
            .then(|| (self.surface(pane.item), local))
    }

    pub(super) fn open_surfaces(&self) -> Vec<SurfaceId> {
        self.dock
            .all_items()
            .into_iter()
            .filter(|&item| self.is_primary_item(item))
            .map(|item| self.surface(item))
            .collect()
    }

    fn main_anchor_node(&self, exclude: Option<ItemId>) -> Option<dockspace::NodeId> {
        let layout = self.dock.to_layout();
        let surf = layout.surfaces.iter().find(|s| s.id == DOCK_SURFACE)?;
        let main = surf.main.as_ref()?;
        let item = first_item_in_node(&main.node, exclude)?;
        self.dock.item_location(item).map(|loc| loc.node)
    }

    fn default_float_bounds(&self) -> LogicalRect {
        let (w, h) = self
            .presented
            .as_ref()
            .map(|frame| {
                let bounds = frame.surface.layout().bounds;
                (bounds.width(), bounds.height())
            })
            .unwrap_or((800.0, 600.0));
        let fw = (w * 0.55).clamp(200.0, w.max(200.0));
        let fh = (h * 0.55).clamp(160.0, h.max(160.0));
        let fx = ((w - fw) * 0.5).max(16.0);
        let fy = ((h - fh) * 0.5).max(16.0);
        LogicalRect::new(fx, fy, fw, fh)
            .unwrap_or_else(|_| LogicalRect::new(48.0, 48.0, 420.0, 300.0).expect("float rect"))
    }

    pub(super) fn show(&mut self, surface: SurfaceId) -> Result<(), HostError> {
        let item = self.bound_item(surface).ok_or(HostError::Dock)?;
        if self.is_item_open(item) {
            let _ = self.dock.set_item_visibility(item, true)?;
            let _ = self.dock.activate_item(item)?;
            self.pending_focus = Some(item);
            return Ok(());
        }
        if let Some(anchor) = self.main_anchor_node(None) {
            self.dock.add_item(item, anchor, DropZone::Center, None)?;
        } else {
            let mut layout = self.dock.to_layout();
            let surf = layout
                .surfaces
                .iter_mut()
                .find(|s| s.id == DOCK_SURFACE)
                .ok_or(HostError::Dock)?;
            surf.main = Some(DockRoot::new(RootId::new(1), DockNode::tabs([item])));
            self.dock.reset_layout(layout)?;
        }
        let _ = self.dock.activate_item(item);
        self.pending_focus = Some(item);
        Ok(())
    }

    pub(super) fn float(&mut self, surface: SurfaceId) -> Result<(), HostError> {
        let item = self.bound_item(surface).ok_or(HostError::Dock)?;
        let loc = self.dock.item_location(item).ok_or(HostError::Dock)?;
        let layout = self.dock.to_layout();
        if let Some(fl) = layout
            .surfaces
            .iter()
            .find(|s| s.id == DOCK_SURFACE)
            .and_then(|s| s.floating.iter().find(|f| f.root.id == loc.root))
            && self.dock.items_in_root(loc.root).len() <= 1
        {
            let _ = self.dock.bring_floating_to_front(DOCK_SURFACE, fl.id)?;
            self.pending_focus = Some(item);
            return Ok(());
        }
        let source = if loc.tab_index.is_some() {
            DragSource::Tab {
                tabs: loc.node,
                key: TabKey::Item(item),
            }
        } else {
            DragSource::Pane(loc.node)
        };
        let bounds = self.default_float_bounds();
        self.dock.float_source(source, DOCK_SURFACE, bounds, None)?;
        self.pending_focus = Some(item);
        Ok(())
    }

    pub(super) fn dock_back(&mut self, surface: SurfaceId) -> Result<(), HostError> {
        let item = self.bound_item(surface).ok_or(HostError::Dock)?;
        let loc = self.dock.item_location(item).ok_or(HostError::Dock)?;
        if loc.surface != DOCK_SURFACE {
            if let Some(anchor) = self.main_anchor_node(None) {
                self.dock.dock_back(loc.surface, anchor, DropZone::Center)?;
            } else {
                self.dock.recover_surface_to_primary(loc.surface)?;
            }
            self.dock.activate_item(item)?;
            self.pending_focus = Some(item);
            return Ok(());
        }
        let layout = self.dock.to_layout();
        let dock_surf = layout
            .surfaces
            .iter()
            .find(|s| s.id == DOCK_SURFACE)
            .ok_or(HostError::Dock)?;
        let Some(_floating) = dock_surf.floating.iter().find(|f| f.root.id == loc.root) else {
            return Err(HostError::Dock);
        };
        let anchor = self.main_anchor_node(Some(item));
        self.dock.remove_item(item)?;
        let _ = self.dock.drain_events();
        if let Some(node) = anchor {
            self.dock.add_item(item, node, DropZone::Center, None)?;
        } else {
            let mut next = self.dock.to_layout();
            let surf = next
                .surfaces
                .iter_mut()
                .find(|s| s.id == DOCK_SURFACE)
                .ok_or(HostError::Dock)?;
            surf.main = Some(DockRoot::new(RootId::new(1), DockNode::tabs([item])));
            self.dock.reset_layout(next)?;
        }
        let _ = self.dock.activate_item(item);
        self.pending_focus = Some(item);
        Ok(())
    }

    pub(super) fn record_close_outcome(&mut self, outcome: CloseOutcome) {
        match outcome {
            CloseOutcome::Pending(plan) => self.pending_closes.push(plan),
            CloseOutcome::Closed { items } => {
                for item in items {
                    self.closing.insert(self.surface(item));
                }
            }
            CloseOutcome::Vetoed => {}
        }
    }

    pub(super) fn request_close(&mut self, surface: SurfaceId) -> Result<(), HostError> {
        let item = self.bound_item(surface).ok_or(HostError::Dock)?;
        self.request_close_scope(CloseScope::Item(item))
    }

    pub(super) fn request_close_scope(&mut self, scope: CloseScope) -> Result<(), HostError> {
        let outcome = self.dock.request_close(scope)?;
        self.record_close_outcome(outcome);
        Ok(())
    }

    pub(super) fn resolve_close(
        &mut self,
        plan: &dockspace::ClosePlan,
        decision: CloseDecision,
    ) -> Result<(), HostError> {
        let decision = match decision {
            CloseDecision::Allow => dockspace::CloseDecision::Approve,
            CloseDecision::Cancel => dockspace::CloseDecision::Veto,
            CloseDecision::Defer => return Ok(()),
        };
        for entry in &plan.pending_items {
            match self.dock.resolve_close(entry.token, decision) {
                CloseResolution::Completed { closed_items, .. } => {
                    for item in closed_items {
                        self.closing.insert(self.surface(item));
                    }
                    break;
                }
                CloseResolution::Cancelled { .. } | CloseResolution::Stale => break,
                CloseResolution::Waiting { .. } => {}
            }
        }
        Ok(())
    }

    pub(super) fn prepare(
        &mut self,
        app: &impl HostApp,
        text: &mut TextLayoutCache,
        size: [f32; 2],
        scale: f32,
    ) -> Result<SolvedSurface, HostError> {
        let bounds = LogicalRect::new(0.0, 0.0, f64::from(size[0]), f64::from(size[1]))
            .map_err(|_| HostError::Dock)?;
        let metrics = dock_metrics();
        for surface in self.open_surfaces() {
            self.titles.set_title(
                self.item(surface),
                app.pane_title(surface).unwrap_or("Pane"),
            );
        }
        let mut measurer =
            TabLabelMeasurer::new(text, &mut self.titles, chrome_text_style(), scale);
        Ok(self.chrome.solve(
            &self.dock,
            DOCK_SURFACE,
            bounds,
            LayoutDirection::Ltr,
            &metrics,
            &mut measurer,
        )?)
    }

    pub(super) fn commit_presentation(&mut self, surface: SolvedSurface, mapping: SurfaceMapping) {
        self.presented = Some(DockPresentation { surface, mapping });
    }
}

pub(super) fn chrome_text_style() -> ResolvedTextStyle<'static> {
    static STYLE: std::sync::LazyLock<fret_core::text::TextStyle> =
        std::sync::LazyLock::new(Default::default);
    ResolvedTextStyle {
        font_size: 13.0,
        ..STYLE.resolve(fret_core::layout::Direction::Ltr, None, 16.0)
    }
}

impl HostSession {
    /// Installs a contained docking workspace before the native event loop starts.
    /// Numeric item IDs correspond to the IDs passed to `add_tab`.
    pub fn set_dockspace(&mut self, layout: DockLayout) -> Result<(), HostError> {
        let dock = Dockspace::from_layout(layout, policy())?;
        self.install_dock(DockContainer::new(dock, None, HashMap::new())?)
    }

    /// Installs a workspace with an upstream external key map for JSON snapshots.
    pub fn set_dockspace_document(
        &mut self,
        layout: DockLayout,
        keys: ItemKeyMap,
        panes: impl IntoIterator<Item = (ItemId, SurfaceId)>,
    ) -> Result<(), HostError> {
        let dock = Dockspace::from_layout(layout, policy())?;
        let mut bindings = HashMap::new();
        for (item, surface) in panes {
            if keys.key_of(item).is_none() || bindings.insert(item, surface).is_some() {
                return Err(HostError::Dock);
            }
        }
        self.install_dock(DockContainer::new(dock, Some(keys), bindings)?)
    }

    /// Cold-start restore of a dockspace document. On rejection the installed fallback is unchanged.
    pub fn restore_dockspace_document(
        &mut self,
        json: &[u8],
        panel_id: impl Fn(&str) -> Option<SurfaceId>,
    ) -> Result<(), HostError> {
        let text = std::str::from_utf8(json).map_err(|_| HostError::Dock)?;
        let document = DockDocument::from_json(text)?;
        let mut keys = ItemKeyMap::new();
        let mut recognized: HashMap<ExternalKey, SurfaceId> = HashMap::new();
        let surfaces = &self.surfaces;
        let (layout, report) =
            document.into_layout_with_policy(&mut keys, UnknownKeyPolicy::KeepVisible, |key| {
                let Some(surface) =
                    panel_id(key.as_str()).filter(|surface| surfaces.contains_key(surface))
                else {
                    return false;
                };
                recognized.insert(key.clone(), surface);
                true
            })?;
        if !report.unknown_keys.is_empty() {
            return Err(HostError::Dock);
        }
        let bindings: HashMap<_, _> = keys
            .iter()
            .filter_map(|(item, key)| Some((item, *recognized.get(key)?)))
            .collect();
        let dock = Dockspace::from_layout(layout, policy())?;
        self.install_dock(DockContainer::new(dock, Some(keys), bindings)?)
    }

    fn install_dock(&mut self, dock: DockContainer) -> Result<(), HostError> {
        if !self.windows.is_empty()
            || dock
                .dock
                .all_items()
                .into_iter()
                .any(|item| !self.surfaces.contains_key(&dock.surface(item)))
        {
            return Err(HostError::Dock);
        }
        self.dock = Some(Box::new(dock));
        Ok(())
    }

    /// Saves the upstream layout document, including its stable external pane keys.
    pub fn snapshot_workspace(&mut self) -> Result<Vec<u8>, HostError> {
        let dock = self.dock.as_ref().ok_or(HostError::Dock)?;
        let keys = dock.keys.as_ref().ok_or(HostError::Dock)?;
        let document = dock.dock.save_document(keys, None)?;
        Ok(document.to_json_pretty()?.into_bytes())
    }

    pub(super) fn window_for_surface(&self, surface: SurfaceId) -> Option<HostWindowId> {
        if self.dock.as_ref().is_some_and(|dock| {
            dock.placement(surface).is_some()
                || dock
                    .bound_item(surface)
                    .is_some_and(|item| dock.is_primary_item(item))
        }) {
            return Some(HostWindowId::PRIMARY);
        }
        self.windows.iter().find_map(|(&id, window)| {
            (!window.retiring
                && (window.active == Some(surface) || window.pending == Some(surface)))
            .then_some(id)
        })
    }

    pub(super) fn window_surfaces(&self, id: HostWindowId) -> Vec<SurfaceId> {
        if id == HostWindowId::PRIMARY
            && let Some(dock) = &self.dock
        {
            return dock.open_surfaces();
        }
        self.windows
            .get(&id)
            .into_iter()
            .flat_map(|window| window.pending.or(window.active))
            .collect()
    }
}

#[derive(Default)]
pub(super) struct DockAccessibility {
    pub(super) active: bool,
    pub(super) next_scroll_update: Option<Instant>,
    window_nodes: Vec<(accesskit::NodeId, accesskit::Node)>,
    focus: Option<(accesskit::NodeId, accesskit::TreeId)>,
    pub(super) panes: HashMap<SurfaceId, PaneAccessibility>,
}

pub(super) struct PaneAccessibility {
    pub(super) bridge: crate::a11y::Accessibility,
    sampled_at: Option<Instant>,
}

impl DockAccessibility {
    pub(super) fn set_active(&mut self, active: bool) {
        *self = Self {
            active,
            ..Default::default()
        };
    }

    pub(super) fn publish(
        &mut self,
        panes: &[(SurfaceId, PanePlacement)],
        focused: Option<SurfaceId>,
        mapping: SurfaceMapping,
        (surfaces, text, app): (
            &mut super::Surfaces,
            &mut TextLayoutCache,
            &mut impl HostApp,
        ),
        now: Instant,
        mut deliver: impl FnMut(accesskit::TreeUpdate),
    ) {
        use accesskit::{Affine, Node, NodeId, Role, TreeId, TreeInfo, TreeUpdate};
        self.next_scroll_update = None;
        if !self.active {
            return;
        }
        let root_id = NodeId(u64::MAX);
        let visible: HashSet<_> = panes.iter().map(|(surface, _)| *surface).collect();
        self.panes.retain(|surface, _| visible.contains(surface));
        let mut nodes = Vec::new();
        let mut children = Vec::new();
        let mut subtree_updates = Vec::new();
        let mut focus = None;
        let scale = f64::from(mapping.scale());
        for &(surface, pane) in panes {
            let Some((ui, _)) = surfaces.get_mut(&surface) else {
                continue;
            };
            let graft_id = NodeId(surface.0);
            let mut graft = Node::new(Role::GenericContainer);
            graft.set_tree_id(ui.tree_id);
            let origin = [pane.layout_bounds.x, pane.layout_bounds.y];
            let Some(clip) = pane.clip.intersection(pane.layout_bounds) else {
                continue;
            };
            let clip = clip.translated([-origin[0], -origin[1]]);
            graft.set_bounds(accesskit::Rect::new(
                f64::from(clip.x),
                f64::from(clip.y),
                f64::from(clip.x + clip.width),
                f64::from(clip.y + clip.height),
            ));
            graft.set_clips_children();
            let [x, y] = mapping.physical_point(origin).map(f64::from);
            graft.set_transform(Affine::new([scale, 0.0, 0.0, scale, x, y]));
            children.push(graft_id);
            nodes.push((graft_id, graft));
            let a11y = self.panes.entry(surface).or_insert_with(|| {
                let mut bridge = crate::a11y::Accessibility::default();
                bridge.set_active(true);
                PaneAccessibility {
                    bridge,
                    sampled_at: None,
                }
            });
            app.publish_virtual_viewports(surface, ui, &mut a11y.bridge);
            let frame = sample_accessibility_scroll(ui, &mut a11y.sampled_at, now);
            subtree_updates.extend(
                a11y.bridge
                    .update_with_scroll(
                        &ui.tree,
                        ui.root,
                        text,
                        crate::a11y::GraftTarget {
                            tree_id: ui.tree_id,
                            scale,
                        },
                        frame,
                    )
                    .into_iter()
                    .filter(|update| update.tree_id == ui.tree_id),
            );
            self.next_scroll_update = self
                .next_scroll_update
                .into_iter()
                .chain(a11y.bridge.next_scroll_update_after().map(|dt| now + dt))
                .min();
            if focused == Some(surface) {
                focus = Some((graft_id, ui.tree_id));
            }
        }
        let mut root = Node::new(Role::Window);
        root.set_children(children);
        nodes.push((root_id, root));
        if self.window_nodes != nodes {
            let initial = self.window_nodes.is_empty();
            self.focus = self.focus.filter(|(id, tree)| {
                nodes
                    .iter()
                    .any(|(node_id, node)| id == node_id && node.tree_id() == Some(*tree))
            });
            deliver(TreeUpdate {
                nodes: nodes.clone(),
                tree: initial.then(|| TreeInfo::new(root_id)),
                tree_id: TreeId::ROOT,
                focus: self.focus.map_or(root_id, |(id, _)| id),
            });
            self.window_nodes = nodes;
        }
        for update in subtree_updates {
            deliver(update);
        }
        if focus != self.focus {
            self.focus = focus;
            deliver(TreeUpdate {
                nodes: Vec::new(),
                tree: None,
                tree_id: TreeId::ROOT,
                focus: focus.map_or(root_id, |(id, _)| id),
            });
        }
    }
}
