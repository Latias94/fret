use std::collections::{HashMap, HashSet};

use dockspace::geometry::{LogicalPoint, LogicalRect, LogicalSize};
use dockspace::host::{
    LogicalHost, LogicalPaintOutcome, SurfaceDisplayList, SurfaceDisplayStep, SurfaceMeasurer,
    SurfaceMetrics,
};
use dockspace::model::{
    DockAnchor, DockPlacement, DockspaceAxis, DockspaceLayout, ItemId, SurfaceId as DockSurfaceId,
};
use dockspace::policy::DockPolicy;
use dockspace::runtime::{
    DockspaceSession, DockspaceSubmittedAction, HostInputOutcome,
    close::DockspaceClosePlan,
    paint::{DockspaceReceiverRole, SurfacePresentationResult, SurfaceUnavailableReason},
    persistence::DockspaceDocumentBootstrap,
    pointer::{PointerDeviceKind, PointerId as DockPointerId},
};
use fret_core::{
    CursorIcon, PointerId,
    input::InputDeviceId,
    text::{ResolvedTextStyle, TextLayoutCache},
};
use fret_dockspace::{
    FretSurfaceMeasurer, PaneCapture, PanePlacement, PresentedPaneMap, TabTextNodes, pane_hit,
};
use fret_render::{DrawList, SurfaceMapping};

use super::{
    CloseDecision, HostApp, HostError, HostSession, HostWindowId, SurfaceId, input::PhysicalPress,
};

pub(super) const DOCK_SURFACE: DockSurfaceId = DockSurfaceId::new(1);
pub(super) type DockContact = (InputDeviceId, PointerId);

fn open_items(host: &LogicalHost) -> impl Iterator<Item = ItemId> + '_ {
    host.view()
        .surface(DOCK_SURFACE)
        .into_iter()
        .flat_map(|surface| {
            surface
                .main_root()
                .into_iter()
                .chain(surface.contained().filter_map(|pane| pane.root()))
        })
        .flat_map(|root| root.items())
}

pub(super) struct DockContainer {
    pub(super) host: LogicalHost,
    bindings: HashMap<ItemId, SurfaceId>,
    items: HashMap<SurfaceId, ItemId>,
    pub(super) presented: Option<DockPresentation>,
    pub(super) list: DrawList,
    pub(super) titles: TabTextNodes,
    pub(super) epoch: u64,
    pub(super) pointers: HashMap<DockContact, DockPointerId>,
    pub(super) swallowed_release: HashSet<DockContact>,
    pub(super) hovered: HashMap<DockContact, ItemId>,
    pub(super) captures: HashMap<DockContact, PaneCapture>,
    pub(super) dock_presses: HashSet<DockContact>,
    pub(super) raised_presses: HashSet<DockContact>,
    pub(super) physical_presses: HashMap<DockContact, PhysicalPress>,
    pub(super) file_target: Option<(SurfaceId, [f32; 2])>,
    pub(super) scroll: super::driver::DockScroll,
    pub(super) workspace_focus: bool,
    next_pointer: u64,
    pub(super) input_clock: std::time::Instant,
    pub(super) a11y: DockAccessibility,
    pub(super) closing: HashSet<SurfaceId>,
}

pub(super) struct DockPresentation {
    pub(super) panes: PresentedPaneMap,
    pub(super) mapping: SurfaceMapping,
    resize_handles: Vec<(DockspaceReceiverRole, LogicalRect, CursorIcon)>,
}

impl DockPresentation {
    pub(super) fn resize_cursor(
        &self,
        role: DockspaceReceiverRole,
        bounds: LogicalRect,
    ) -> Option<CursorIcon> {
        self.resize_handles
            .iter()
            .rfind(|(handle, rect, _)| *handle == role && *rect == bounds)
            .map(|(_, _, cursor)| *cursor)
    }
}

fn dock_resize_cursor(horizontal: bool, vertical: bool) -> Option<CursorIcon> {
    match (horizontal, vertical) {
        (true, true) => Some(CursorIcon::Move),
        (true, false) => Some(CursorIcon::ColResize),
        (false, true) => Some(CursorIcon::RowResize),
        (false, false) => None,
    }
}

#[test]
fn splitter_cursor_tracks_resize_axes_not_divider_orientation() {
    assert_eq!(dock_resize_cursor(true, false), Some(CursorIcon::ColResize));
    assert_eq!(dock_resize_cursor(false, true), Some(CursorIcon::RowResize));
    assert_eq!(dock_resize_cursor(true, true), Some(CursorIcon::Move));
    assert_eq!(dock_resize_cursor(false, false), None);
}

fn policy() -> DockPolicy {
    let mut policy = DockPolicy::default();
    policy.set_allow_contained_floating(true);
    policy.set_allow_native_surfaces(false);
    policy
}

impl DockContainer {
    fn new(host: LogicalHost, bindings: HashMap<ItemId, SurfaceId>) -> Result<Self, HostError> {
        if !host
            .view()
            .surfaces()
            .map(|surface| surface.id())
            .eq([DOCK_SURFACE])
        {
            return Err(HostError::Dock);
        }
        let items: HashMap<_, _> = bindings
            .iter()
            .map(|(&item, &surface)| (surface, item))
            .collect();
        if items.len() != bindings.len()
            || (host.session().document_id().is_some()
                && open_items(&host).any(|item| !bindings.contains_key(&item)))
        {
            return Err(HostError::Dock);
        }
        Ok(Self {
            host,
            bindings,
            items,
            presented: None,
            list: DrawList::new(),
            titles: TabTextNodes::new(),
            epoch: 0,
            pointers: HashMap::new(),
            swallowed_release: HashSet::new(),
            hovered: HashMap::new(),
            captures: HashMap::new(),
            dock_presses: HashSet::new(),
            raised_presses: HashSet::new(),
            physical_presses: HashMap::new(),
            file_target: None,
            scroll: Default::default(),
            workspace_focus: false,
            next_pointer: 1,
            input_clock: std::time::Instant::now(),
            a11y: DockAccessibility::default(),
            closing: HashSet::new(),
        })
    }

    pub(super) fn known_pointer(&self, contact: DockContact) -> Option<DockPointerId> {
        if contact == (InputDeviceId::DEFAULT, PointerId::Mouse) {
            return Some(dockspace::host::DEFAULT_MOUSE_POINTER);
        }
        self.pointers.get(&contact).copied()
    }

    pub(super) fn pointer(&mut self, contact: DockContact) -> DockPointerId {
        if let Some(pointer) = self.known_pointer(contact) {
            return pointer;
        }
        *self.pointers.entry(contact).or_insert_with(|| {
            self.next_pointer += 1;
            DockPointerId::new(self.next_pointer)
        })
    }

    pub(super) fn forget_pointer(&mut self, contact: DockContact) {
        self.pointers.remove(&contact);
    }

    pub(super) fn active_manipulations(
        &self,
    ) -> impl Iterator<Item = (DockContact, DockPointerId)> + '_ {
        std::iter::once((
            (InputDeviceId::DEFAULT, PointerId::Mouse),
            dockspace::host::DEFAULT_MOUSE_POINTER,
        ))
        .chain(
            self.pointers
                .iter()
                .map(|(&contact, &pointer)| (contact, pointer)),
        )
        .filter(|&(_, pointer)| self.host.has_active_manipulation(pointer))
    }

    pub(super) fn report_focus(
        &mut self,
        focus: dockspace::runtime::DockspaceHostFocus,
    ) -> Result<bool, HostError> {
        let mut frame = self.host.session_mut().begin_host_frame()?;
        frame.report_host_focus(DOCK_SURFACE, focus)?;
        let report = frame.commit()?;
        Ok(report.repaint_surfaces().contains(&DOCK_SURFACE))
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
        if self.host.session().document_id().is_some() {
            self.items.get(&surface).copied()
        } else {
            Some(ItemId::new(surface.0))
        }
    }

    pub(super) fn placement(&self, surface: SurfaceId) -> Option<PanePlacement> {
        self.presented
            .as_ref()?
            .panes
            .placement(self.bound_item(surface)?)
    }

    pub(super) fn mouse_pane_hit(&self, point: [f32; 2]) -> Option<(SurfaceId, [f32; 2])> {
        let frame = self.presented.as_ref()?;
        if !frame.mapping.contains_logical_point(point) {
            return None;
        }
        let position = LogicalPoint::new(f64::from(point[0]), f64::from(point[1])).ok()?;
        let (pane, local) = pane_hit(
            self.host.session(),
            &frame.panes,
            position,
            PointerDeviceKind::Mouse,
        )?;
        Some((self.surface(pane.item), local))
    }

    pub(super) fn is_source_gap(&self, surface: SurfaceId) -> bool {
        let Some(item) = self.bound_item(surface) else {
            return false;
        };
        self.host.view().is_item_open(item)
            && self
                .presented
                .as_ref()
                .is_some_and(|frame| frame.panes.is_source_gap(item))
    }

    pub(super) fn open_surfaces(&self) -> Vec<SurfaceId> {
        open_items(&self.host)
            .map(|item| self.surface(item))
            .collect()
    }

    pub(super) fn show(&mut self, surface: SurfaceId) -> Result<(), HostError> {
        let item = self.bound_item(surface).ok_or(HostError::Dock)?;
        let view = self.host.view();
        let select = view.is_item_open(item);
        let placement = view
            .surface(DOCK_SURFACE)
            .and_then(|surface| surface.main_root())
            .and_then(|root| root.items().next().map(DockAnchor::Item))
            .map_or(DockPlacement::Main(DOCK_SURFACE), DockPlacement::Center);
        product(&mut self.host, |frame| {
            if select {
                frame.set_item_visibility_current(item, true)?;
                frame.select_item_current(item)
            } else {
                frame.open_item_current(item, placement)
            }
        })
    }

    pub(super) fn float(&mut self, surface: SurfaceId) -> Result<(), HostError> {
        let item = self.bound_item(surface).ok_or(HostError::Dock)?;
        product(&mut self.host, |frame| {
            frame.float_item_current(item, DOCK_SURFACE)
        })
    }

    pub(super) fn dock_back(&mut self, surface: SurfaceId) -> Result<(), HostError> {
        let item = self.bound_item(surface).ok_or(HostError::Dock)?;
        let placement = self
            .host
            .view()
            .surface(DOCK_SURFACE)
            .and_then(|surface| surface.main_root())
            .and_then(|root| root.items().find(|&candidate| candidate != item))
            .map_or(DockPlacement::Main(DOCK_SURFACE), |anchor| {
                DockPlacement::Center(DockAnchor::Item(anchor))
            });
        product(&mut self.host, |frame| {
            frame.dock_item_current(item, placement)
        })
    }

    pub(super) fn request_close(&mut self, surface: SurfaceId) -> Result<(), HostError> {
        let item = self.bound_item(surface).ok_or(HostError::Dock)?;
        let mut frame = self.host.session_mut().begin_host_frame()?;
        frame.request_close_item_current(item)?;
        frame.complete_unpainted_surfaces(SurfaceUnavailableReason::Deferred)?;
        frame.commit()?;
        Ok(())
    }

    pub(super) fn resolve_close(
        &mut self,
        plan: &DockspaceClosePlan,
        decision: CloseDecision,
    ) -> Result<(), HostError> {
        let decision = match decision {
            CloseDecision::Allow => dockspace::close::CloseDecision::Allow,
            CloseDecision::Cancel => dockspace::close::CloseDecision::Veto,
            CloseDecision::Defer => return Ok(()),
        };
        let mut frame = self.host.session_mut().begin_host_frame()?;
        let items: Vec<_> = frame.pending_close_decisions(plan.request()).collect();
        for item in items {
            frame.resolve_close(plan.request(), item.token(), decision)?;
            if decision == dockspace::close::CloseDecision::Veto {
                break;
            }
        }
        frame.complete_unpainted_surfaces(SurfaceUnavailableReason::Deferred)?;
        frame.commit()?;
        if decision == dockspace::close::CloseDecision::Allow {
            for item in plan.items() {
                if !self.host.view().is_item_open(item.item()) {
                    self.closing.insert(self.surface(item.item()));
                }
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
    ) -> Result<LogicalPaintOutcome<SurfaceDisplayList>, HostError> {
        let bounds = LogicalRect::new(0.0, 0.0, f64::from(size[0]), f64::from(size[1]))
            .map_err(|_| HostError::Dock)?;
        let minimum = LogicalSize::new(96.0, 68.0).map_err(|_| HostError::Dock)?;
        let metrics = SurfaceMetrics::new(bounds)
            .with_pane_sizing(minimum)
            .with_default_overflow_controls();
        for surface in self.open_surfaces() {
            self.titles.set_title(
                self.item(surface),
                app.pane_title(surface).unwrap_or("Pane"),
            );
        }
        let mut measurer =
            FretSurfaceMeasurer::new(text, &mut self.titles, chrome_text_style(), scale, metrics);
        Ok(self
            .host
            .paint_display_list_with(DOCK_SURFACE, |request| measurer.measure_request(request))?)
    }

    pub(super) fn publish(
        &mut self,
        display: &SurfaceDisplayList,
        token: dockspace::host::LogicalPresentationToken,
        mapping: SurfaceMapping,
        presented: bool,
    ) -> Result<(bool, bool), HostError> {
        let result = if presented {
            SurfacePresentationResult::Presented
        } else {
            SurfacePresentationResult::Dropped
        };
        // LogicalHost's token only exposes its artifacts when consumed. Settle the
        // affine outputs with the same report-and-commit protocol as finish_presentation.
        let outputs = token.into_outputs();
        let artifact = outputs
            .first()
            .ok_or(HostError::Dock)?
            .presentation_artifact();
        let session = self.host.session_mut();
        session
            .report_surface_presentations(outputs, result)
            .map_err(dockspace::host::LogicalPresentationError::from)?;
        let report = session.begin_host_frame()?.commit()?;
        let accepted = presented
            && report
                .surface_presentation_commits()
                .iter()
                .any(|commit| commit.presents(artifact));
        if accepted {
            self.presented = Some(DockPresentation {
                panes: PresentedPaneMap::from_display_list(display, artifact),
                mapping,
                resize_handles: display
                    .steps()
                    .iter()
                    .filter_map(|step| match step {
                        SurfaceDisplayStep::Splitter(splitter) if splitter.operable => Some((
                            DockspaceReceiverRole::Splitter,
                            splitter.hit_bounds,
                            dock_resize_cursor(
                                splitter.axis == DockspaceAxis::Horizontal,
                                splitter.axis == DockspaceAxis::Vertical,
                            )?,
                        )),
                        SurfaceDisplayStep::SplitterJunction(junction) => Some((
                            DockspaceReceiverRole::SplitterJunction,
                            junction.hit_bounds,
                            dock_resize_cursor(junction.has_horizontal, junction.has_vertical)?,
                        )),
                        _ => None,
                    })
                    .collect(),
            });
        }
        Ok((accepted, report.repaint_surfaces().contains(&DOCK_SURFACE)))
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

fn product(
    host: &mut LogicalHost,
    submit: impl FnOnce(
        &mut dockspace::runtime::DockspaceHostFrame<'_>,
    )
        -> Result<DockspaceSubmittedAction, dockspace::runtime::DockspaceRuntimeError>,
) -> Result<(), HostError> {
    let mut frame = host.session_mut().begin_host_frame()?;
    let action = submit(&mut frame)?;
    frame.complete_unpainted_surfaces(SurfaceUnavailableReason::Deferred)?;
    let report = frame.commit()?;
    match report.submitted_action_outcome(action) {
        Some(HostInputOutcome::ProductActionApplied(_)) => Ok(()),
        _ => Err(HostError::Dock),
    }
}

impl HostSession {
    /// Installs a contained docking workspace before the native event loop starts.
    /// Numeric item IDs correspond to the IDs passed to `add_tab`.
    pub fn set_dockspace(&mut self, layout: DockspaceLayout) -> Result<(), HostError> {
        self.install_dock(DockContainer::new(
            LogicalHost::from_layout(layout, policy())?,
            HashMap::new(),
        )?)
    }

    /// Installs a workspace with an upstream document binding for JSON snapshots.
    pub fn set_dockspace_document(
        &mut self,
        layout: DockspaceLayout,
        bootstrap: DockspaceDocumentBootstrap,
        panes: impl IntoIterator<Item = (ItemId, SurfaceId)>,
    ) -> Result<(), HostError> {
        let session = DockspaceSession::from_persistent_layout(layout, policy(), bootstrap)?;
        let mut bindings = HashMap::new();
        for (item, surface) in panes {
            if session.external_key_for_item(item).is_none()
                || bindings.insert(item, surface).is_some()
            {
                return Err(HostError::Dock);
            }
        }
        self.install_dock(DockContainer::new(LogicalHost::new(session)?, bindings)?)
    }

    /// Cold-start restore of a dockspace document. On rejection the installed fallback is unchanged.
    pub fn restore_dockspace_document(
        &mut self,
        json: &[u8],
        panel_id: impl Fn(&str) -> Option<SurfaceId>,
    ) -> Result<(), HostError> {
        let keys = std::cell::RefCell::new(HashMap::new());
        let surfaces = &self.surfaces;
        let session = DockspaceSession::from_document_json(json, policy(), |_, key| {
            let Some(surface) = panel_id(key).filter(|surface| surfaces.contains_key(surface))
            else {
                return false;
            };
            keys.borrow_mut().insert(key.to_owned(), surface);
            true
        })?;
        let bindings = keys
            .into_inner()
            .into_iter()
            .filter_map(|(key, surface)| Some((session.item_id_for_external_key(&key)?, surface)))
            .collect();
        self.install_dock(DockContainer::new(LogicalHost::new(session)?, bindings)?)
    }

    fn install_dock(&mut self, dock: DockContainer) -> Result<(), HostError> {
        if !self.windows.is_empty()
            || dock
                .open_surfaces()
                .into_iter()
                .any(|surface| !self.surfaces.contains_key(&surface))
        {
            return Err(HostError::Dock);
        }
        self.dock = Some(Box::new(dock));
        Ok(())
    }

    /// Saves the upstream layout document, including its stable external pane keys.
    pub fn snapshot_workspace(&mut self) -> Result<Vec<u8>, HostError> {
        Ok(self
            .dock
            .as_mut()
            .ok_or(HostError::Dock)?
            .host
            .session_mut()
            .save_document_json()?)
    }

    pub(super) fn window_for_surface(&self, surface: SurfaceId) -> Option<HostWindowId> {
        if self.dock.as_ref().is_some_and(|dock| {
            dock.placement(surface).is_some()
                || dock
                    .bound_item(surface)
                    .is_some_and(|item| dock.host.view().is_item_open(item))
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
    window_nodes: Vec<(accesskit::NodeId, accesskit::Node)>,
    focus: Option<(accesskit::NodeId, accesskit::TreeId)>,
    pub(super) panes: HashMap<SurfaceId, crate::a11y::Accessibility>,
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
        surfaces: &mut super::Surfaces,
        text: &mut TextLayoutCache,
        mut deliver: impl FnMut(accesskit::TreeUpdate),
    ) {
        use accesskit::{Affine, Node, NodeId, Role, TreeId, TreeInfo, TreeUpdate};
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
            let Some((ui, _)) = surfaces.get(&surface) else {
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
            let bridge = self.panes.entry(surface).or_insert_with(|| {
                let mut bridge = crate::a11y::Accessibility::default();
                bridge.set_active(true);
                bridge
            });
            subtree_updates.extend(
                bridge
                    .update(
                        &ui.tree,
                        ui.root,
                        text,
                        crate::a11y::GraftTarget {
                            tree_id: ui.tree_id,
                            scale,
                        },
                    )
                    .into_iter()
                    .filter(|update| update.tree_id == ui.tree_id),
            );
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
