use std::iter::successors;

use fret_core::behaviors::{Layer, LayerKind, Placement, PopupHopCredential, compute_placement};
use fret_core::layout::RootSizing;
use fret_core::semantics::SemanticsFlags;
use fret_core::{NodeId, OccupantId, PseudoState, TreeId};
use fret_data::frame::SurfaceFrameInput;
use fret_render::{Rect, UiSurface};
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event_loop::ActiveEventLoop;
use winit::monitor::MonitorHandle;
#[cfg(target_os = "windows")]
use winit::window::Window;
use winit::window::{WindowAttributes, WindowLevel};

use super::driver::{Driver, remove_surface};
use super::window::NativeWindow;
use super::{
    HostApp, HostEnvironment, HostError, HostedSurface, SurfaceCoordinates, restore_surface,
};
use crate::{HostWindowId, SurfaceId};

/// Presents a popup in a borderless window when global positioning is available.
/// Otherwise, presents an anchored popover in the owner's active surface.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NativePopup {
    pub owner: HostWindowId,
    pub surface: SurfaceId,
    pub anchor: NodeId,
    pub placement: Placement,
    /// Overrides the native popup's working area in desktop physical pixels.
    pub working_area: Option<Rect>,
    /// Detached or parked popup content in the owner's active `UiTree`.
    /// Its actions and layout use the owner surface. The app retains the subtree for reuse.
    pub fallback_root: NodeId,
}

impl NativePopup {
    fn frame_input(self, root: NodeId, area: Rect, scale: f32, dt: f32) -> SurfaceFrameInput {
        let screen = UiSurface::ScreenOverlay {
            width: area.width / scale,
            height: area.height / scale,
            scale_factor: scale,
        };
        let mut input = super::frame_input(root, screen, dt);
        let max =
            self.placement
                .max_size(Rect::new(0.0, 0.0, area.width / scale, area.height / scale));
        input.root_sizing = RootSizing::Intrinsic {
            max: Some(max.map(|cap| cap.unwrap_or(f32::INFINITY))),
        };
        input
    }

    fn measure(
        self,
        ui: &mut HostedSurface,
        app: &mut impl HostApp,
        anchor: Rect,
        area: Rect,
        (environment, coordinates): (&HostEnvironment, SurfaceCoordinates),
        text: &mut fret_core::text::TextLayoutCache,
    ) -> Result<Frame, HostError> {
        let mut input = self.frame_input(ui.root, area, coordinates.scale() as f32, 0.0);
        environment.sync(self.surface, ui, app, &mut input, coordinates);
        ui.flush_mounts_with_app(self.surface, Some(input), text, app)?;
        self.measure_published(ui, app, anchor, area, input, text)
    }

    fn measure_published(
        self,
        ui: &mut HostedSurface,
        app: &mut impl HostApp,
        anchor: Rect,
        area: Rect,
        input: SurfaceFrameInput,
        text: &mut fret_core::text::TextLayoutCache,
    ) -> Result<Frame, HostError> {
        ui.layout_with_app(self.surface, input, text, app);
        let size = ui.tree.bounds(ui.root).ok_or(HostError::PopupUnavailable)?;
        popup_frame(
            anchor,
            [size.width, size.height],
            area,
            input.scale_factor(),
            self.placement,
        )
        .ok_or(HostError::PopupUnavailable)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Frame {
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
}

impl Frame {
    fn needs_resize(self, previous: Self, size_after_dpi: Option<PhysicalSize<u32>>) -> bool {
        self.size != previous.size || size_after_dpi.is_some_and(|size| size != self.size)
    }
}

#[derive(Debug, Clone)]
struct Target {
    anchor: Rect,
    monitor: MonitorHandle,
    monitor_bounds: Rect,
    area: Rect,
    scale: f32,
}

#[derive(Debug)]
pub(super) struct PopupWindow {
    request: NativePopup,
    owner_surface: SurfaceId,
    hop: NativePopupHop,
    target: Target,
    frame: Frame,
    pub(super) dpi_resize_pending: bool,
}

impl PopupWindow {
    pub(super) fn mark_presented(&mut self, id: HostWindowId, ui: &HostedSurface) {
        self.hop.presentation.presented = matches_popup_surface(self.hop.presentation, id, ui);
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct NativePopupHop {
    pub(super) presentation: PopupHopCredential,
    owner_opening: Option<u64>,
}

impl NativePopupHop {
    pub(super) fn new(
        id: HostWindowId,
        child: &HostedSurface,
        (logical_opener, owner_opening): (OccupantId, Option<u64>),
    ) -> Self {
        Self {
            presentation: PopupHopCredential {
                presented: false,
                tree: child.tree.id(),
                surface_root: child.root,
                logical_opener,
                opening_generation: id.0,
            },
            owner_opening,
        }
    }

    fn opener_is_current(self, parent: &HostedSurface) -> bool {
        let occupant = self.presentation.logical_opener;
        popup_opener(parent, occupant.node) == Some((occupant, self.owner_opening))
    }
}

fn matches_popup_surface(edge: PopupHopCredential, id: HostWindowId, ui: &HostedSurface) -> bool {
    edge.opening_generation == id.0
        && edge.tree == ui.tree.id()
        && edge.surface_root == ui.root
        && ui.tree.is_available(ui.root)
}

fn live_opener_bounds(ui: &HostedSurface, opener: OccupantId) -> Option<Rect> {
    opener.is_live_in(&ui.tree).then_some(())?;
    anchor_bounds(ui, opener.node)
}

pub(super) fn authorizes_popup_hop(
    hop: NativePopupHop,
    id: HostWindowId,
    child: &HostedSurface,
    parent: &HostedSurface,
) -> bool {
    hop.presentation.presented
        && matches_popup_surface(hop.presentation, id, child)
        && hop.opener_is_current(parent)
}

pub(super) fn popup_opener(
    parent: &HostedSurface,
    opener: NodeId,
) -> Option<(OccupantId, Option<u64>)> {
    let tree = &parent.tree;
    let occupant = tree.occupant_id(opener)?;
    tree.popup_opener_is_authorized(parent.root, occupant)
        .then_some(())?;
    anchor_bounds(parent, opener)?;
    let opening = successors(Some(opener), |&node| tree.parent(node))
        .find(|&node| node == parent.root || tree.layers().is_layer_root(node))
        .and_then(|layer| tree.layer_open_generation(layer));
    Some((occupant, opening))
}

impl super::HostSession {
    pub(super) fn authorized_popup_owner(
        &self,
        id: HostWindowId,
    ) -> Option<(HostWindowId, SurfaceId)> {
        let window = self.windows.get(&id).filter(|window| !window.retiring)?;
        let popup = window.popup.as_ref()?;
        let parent = self.popup_parent(popup)?;
        let child = &self.surfaces.get(&popup.request.surface)?.0;
        (window.active == Some(popup.request.surface)
            && window.window.is_minimized() != Some(true)
            && authorizes_popup_hop(popup.hop, id, child, parent))
        .then_some((popup.request.owner, popup.owner_surface))
    }

    pub(super) fn popup_route_is_live(&self, mut id: HostWindowId) -> bool {
        while let Some(window) = self.windows.get(&id).filter(|window| !window.retiring) {
            if window.popup.is_none() {
                return true;
            }
            let Some((owner, _)) = self.authorized_popup_owner(id) else {
                return false;
            };
            if owner >= id {
                return false;
            }
            id = owner;
        }
        false
    }

    fn popup_parent(&self, popup: &PopupWindow) -> Option<&HostedSurface> {
        let owner = self.windows.get(&popup.request.owner)?;
        if owner.retiring
            || owner.active != Some(popup.owner_surface)
            || owner.window.is_minimized() == Some(true)
        {
            return None;
        }
        Some(&self.surfaces.get(&popup.owner_surface)?.0)
    }
}

#[derive(Debug)]
struct InTreePopup {
    surface: SurfaceId,
    tree: TreeId,
    root: NodeId,
}

impl InTreePopup {
    fn is_presented(&self, ui: &HostedSurface) -> bool {
        self.tree == ui.tree.id() && ui.tree.layer_surface(self.root) == Some(ui.root)
    }

    fn is_exiting(&self, ui: &HostedSurface) -> bool {
        ui.tree
            .pseudo_state(self.root)
            .contains(PseudoState::EXITING)
    }

    fn retire(&self, ui: &mut HostedSurface) -> bool {
        !self.is_exiting(ui) && ui.tree.retire_layer(self.root)
    }
}

#[derive(Debug, Default)]
pub(super) struct InTreePopups(Vec<InTreePopup>);

impl InTreePopups {
    fn open(&mut self, ui: &mut HostedSurface, request: NativePopup) -> Result<(), HostError> {
        self.prune(ui);
        let root = request.fallback_root;
        let reopening = self.can_reopen(ui, request);
        if anchor_bounds(ui, request.anchor).is_none()
            || !reopening && (self.contains(ui, request.surface) || ui.tree.layers().contains(root))
            || ui.tree.parent(root).is_some() && !ui.tree.layers().is_layer_root(root)
        {
            return Err(HostError::PopupUnavailable);
        }
        let layer = Layer::new(root, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(request.anchor);
            layer.placement = Some(request.placement);
            layer.hide_when_detached = true;
            layer.dismiss_on_escape = true;
            layer.dismiss_on_backdrop = true;
            layer.dismiss_on_blur = true;
        });
        ui.tree
            .open_layer(ui.root, layer)
            .map_err(|_| HostError::PopupUnavailable)?;
        if !reopening {
            self.0.push(InTreePopup {
                surface: request.surface,
                tree: ui.tree.id(),
                root,
            });
        }
        Ok(())
    }

    fn contains(&self, ui: &HostedSurface, surface: SurfaceId) -> bool {
        self.0
            .iter()
            .any(|popup| popup.surface == surface && popup.is_presented(ui))
    }

    fn can_reopen(&self, ui: &HostedSurface, request: NativePopup) -> bool {
        self.0.iter().any(|popup| {
            popup.surface == request.surface
                && popup.root == request.fallback_root
                && popup.is_presented(ui)
                && popup.is_exiting(ui)
        })
    }

    fn close(&mut self, ui: &mut HostedSurface, surface: SurfaceId) -> bool {
        self.prune(ui);
        let closed = self
            .0
            .iter()
            .find(|popup| popup.surface == surface)
            .is_some_and(|popup| popup.retire(ui));
        self.prune(ui);
        closed
    }

    pub(super) fn close_all(&mut self, ui: Option<&mut HostedSurface>) -> bool {
        let Some(ui) = ui else {
            self.0.clear();
            return false;
        };
        let mut closed = false;
        for popup in self.0.drain(..).rev() {
            closed |= popup.is_presented(ui) && ui.tree.close_layer(popup.root);
        }
        closed
    }

    fn prune(&mut self, ui: &HostedSurface) {
        self.0.retain(|popup| popup.is_presented(ui));
    }

    fn sync_owner(
        &mut self,
        ui: Option<&mut HostedSurface>,
        available: bool,
        native_focus: Option<bool>,
    ) -> bool {
        match ui {
            Some(ui) if available => {
                self.prune(ui);
                let mut closed = false;
                if native_focus == Some(false) {
                    for popup in self.0.iter().rev() {
                        closed |= popup.is_presented(ui) && popup.retire(ui);
                    }
                    self.prune(ui);
                }
                closed
            }
            ui => self.close_all(ui),
        }
    }
}

impl<A: HostApp> Driver<A> {
    pub(super) fn open_popup(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        request: NativePopup,
    ) -> Result<(), HostError> {
        if self.session.modal_blocks_target(request.owner, None) {
            return Err(HostError::PopupUnavailable);
        }
        let host = &self.session;
        if host.window_for_surface(request.surface).is_some()
            || host.windows.iter().any(|(&id, window)| {
                window
                    .popup
                    .as_ref()
                    .is_some_and(|popup| popup.request.surface == request.surface)
                    || window
                        .active
                        .and_then(|id| host.surfaces.get(&id))
                        .is_some_and(|(ui, _)| {
                            window.in_tree_popups.contains(ui, request.surface)
                                && (id != request.owner
                                    || !window.in_tree_popups.can_reopen(ui, request))
                        })
            })
        {
            return Err(HostError::PopupAlreadyOpen(request.surface));
        }
        let owner = host
            .windows
            .get(&request.owner)
            .filter(|owner| !owner.retiring && owner.window.is_minimized() != Some(true))
            .ok_or(HostError::PopupUnavailable)?;
        let owner_surface = owner.active.ok_or(HostError::PopupUnavailable)?;
        let owner_ui = &host
            .surfaces
            .get(&owner_surface)
            .ok_or(HostError::PopupUnavailable)?
            .0;
        if popup_opener(owner_ui, request.anchor).is_none() {
            return Err(HostError::PopupUnavailable);
        }
        if host
            .surfaces
            .get(&owner_surface)
            .is_some_and(|(ui, _)| owner.in_tree_popups.can_reopen(ui, request))
        {
            return self.open_in_tree_popup(request);
        }
        // Wayland reports an unavailable client origin for top-level windows.
        let origin = super::window::surface_origin(owner.window.as_ref());
        present_popup(
            self,
            origin,
            |driver, origin| {
                driver.open_positioned_popup(event_loop, request, owner_surface, origin)
            },
            |driver| driver.open_in_tree_popup(request),
        )
    }

    fn open_in_tree_popup(&mut self, request: NativePopup) -> Result<(), HostError> {
        let (window, _, ui, _) = self
            .session
            .active_mut(request.owner)
            .ok_or(HostError::PopupUnavailable)?;
        window.in_tree_popups.open(ui, request)?;
        window.request_redraw();
        self.check_popup_lifetimes = true;
        Ok(())
    }

    fn open_positioned_popup(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        request: NativePopup,
        owner_surface: SurfaceId,
        origin: PhysicalPosition<i32>,
    ) -> Result<(), HostError> {
        let host = &mut self.session;
        let owner = &host.windows[&request.owner];
        let owner_ui = &host
            .surfaces
            .get(&owner_surface)
            .ok_or(HostError::PopupUnavailable)?
            .0;
        let opener = popup_opener(owner_ui, request.anchor).ok_or(HostError::PopupUnavailable)?;
        let target = popup_target(
            owner,
            owner_ui,
            origin,
            request,
            opener.0,
            None,
            #[cfg(target_os = "linux")]
            host.x11.get().as_deref(),
        )
        .ok_or(HostError::PopupUnavailable)?;
        let zoom = owner.coordinates.zoom();
        let environment = owner.environment.clone();
        let mut options = owner.options;
        #[cfg(feature = "devtools")]
        {
            options.visual_inspector = false;
        }
        options.scale_policy = fret_core::UiScalePolicy::NativeDpi;
        options.scale_snap = fret_core::UiScaleSnap::Continuous;
        #[cfg(target_os = "windows")]
        let owner_window = owner.window.clone();
        let registered = host.surfaces.contains_key(&request.surface);
        if !restore_surface(&mut self.app, &mut host.surfaces, request.surface) {
            return Err(HostError::PopupUnavailable);
        }
        let frame = request.measure(
            &mut host
                .surfaces
                .get_mut(&request.surface)
                .expect("popup restored")
                .0,
            &mut self.app,
            target.anchor,
            target.area,
            (
                &environment,
                measurement_coordinates(target.area, target.monitor.scale_factor(), zoom),
            ),
            &mut host.text,
        );
        let id = HostWindowId(host.next_window);
        host.next_window += 1;
        let result = frame.and_then(|frame| {
            self.open_independent(
                event_loop,
                request.surface,
                id,
                popup_attributes(
                    frame,
                    #[cfg(target_os = "windows")]
                    owner_window.as_ref(),
                ),
                options,
            )?;
            Ok(frame)
        });
        let frame = match result {
            Ok(frame) => frame,
            Err(error) => {
                if !registered {
                    remove_surface(&mut self.app, &mut self.session.surfaces, request.surface);
                }
                return Err(error);
            }
        };
        let window = self
            .session
            .windows
            .get_mut(&id)
            .expect("popup window created");
        let (ui, _) = &self.session.surfaces[&request.surface];
        window.coordinates.set_zoom(zoom);
        window.popup = Some(PopupWindow {
            request,
            owner_surface,
            hop: NativePopupHop::new(id, ui, opener),
            target,
            frame,
            dpi_resize_pending: false,
        });
        self.check_popup_lifetimes = true;
        Ok(())
    }

    pub(super) fn close_popup(&mut self, event_loop: &dyn ActiveEventLoop, surface: SurfaceId) {
        let id = self.session.windows.iter().find_map(|(&id, window)| {
            (!window.retiring
                && window
                    .popup
                    .as_ref()
                    .is_some_and(|popup| popup.request.surface == surface))
            .then_some(id)
        });
        if let Some(id) = id {
            self.close_popup_at(event_loop, id);
            return;
        }
        let host = &mut self.session;
        for window in host.windows.values_mut().filter(|window| !window.retiring) {
            if let Some((_, ui)) = window.active_surface(&mut host.surfaces)
                && window.in_tree_popups.close(ui, surface)
            {
                window.request_redraw();
                break;
            }
        }
    }

    pub(super) fn close_popup_at(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
    ) -> bool {
        let Some(popup) = self
            .session
            .windows
            .get_mut(&id)
            .and_then(|window| window.popup.take())
        else {
            return false;
        };
        self.drop_frame(event_loop, id);
        self.session.retire(event_loop, id);
        self.suspend(event_loop, popup.request.surface);
        self.sync_popups(event_loop, id);
        self.check_popup_lifetimes = true;
        true
    }

    pub(super) fn dismiss_inactive_popups(&mut self, event_loop: &dyn ActiveEventLoop) {
        for window in self.session.windows.values_mut() {
            sync_in_tree_popups(window, &mut self.session.surfaces, true);
        }
        let windows = &self.session.windows;
        let popups: Vec<_> = windows
            .iter()
            .filter_map(|(&id, window)| {
                let popup = window.popup.as_ref().filter(|_| !window.retiring)?;
                Some((id, popup.request.owner))
            })
            .collect();
        if popups.is_empty() {
            return;
        }
        let focused = windows
            .iter()
            .find_map(|(&id, window)| (!window.retiring && window.has_focus()).then_some(id));
        for id in popup_dismissals(&popups, focused, |owner| {
            windows
                .get(&owner)
                .is_some_and(|owner| !owner.retiring && owner.window.is_minimized() != Some(true))
        }) {
            self.close_popup_at(event_loop, id);
        }
    }

    pub(super) fn sync_popups(&mut self, event_loop: &dyn ActiveEventLoop, owner: HostWindowId) {
        if let Some(window) = self.session.windows.get_mut(&owner) {
            sync_in_tree_popups(window, &mut self.session.surfaces, false);
        }
        let popups: Vec<_> = self
            .session
            .windows
            .iter()
            .filter_map(|(&id, window)| {
                window
                    .popup
                    .as_ref()
                    .filter(|popup| popup.request.owner == owner && !window.retiring)?;
                Some(id)
            })
            .collect();
        for id in popups {
            if self.sync_popup(event_loop, id, true)
                && let Some(window) = self.session.windows.get(&id)
                && (window.extracted.is_none()
                    || window
                        .active
                        .and_then(|surface| {
                            self.session
                                .surfaces
                                .get(&surface)
                                .map(|(ui, _)| (surface, ui))
                        })
                        .is_some_and(|(surface, ui)| {
                            window.extracted != Some(ui.paint_identity(surface))
                                || ui.tree.has_dirty_visuals()
                        }))
            {
                window.request_redraw();
            }
        }
    }

    pub(super) fn sync_popup(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        placement_only: bool,
    ) -> bool {
        match self.position_popup(id, placement_only) {
            Ok(()) => true,
            Err(HostError::PopupUnavailable) => {
                self.close_popup_at(event_loop, id);
                false
            }
            Err(error) => {
                self.app.on_error(id, &error.to_string());
                false
            }
        }
    }

    fn position_popup(&mut self, id: HostWindowId, placement_only: bool) -> Result<(), HostError> {
        let host = &mut self.session;
        let limit = host.max_surface_extent();
        let window = host.windows.get(&id).ok_or(HostError::PopupUnavailable)?;
        let Some(popup) = window.popup.as_ref() else {
            return Ok(());
        };
        let owner_ui = host
            .popup_parent(popup)
            .ok_or(HostError::PopupUnavailable)?;
        let owner = &host.windows[&popup.request.owner];
        let ui = &host
            .surfaces
            .get(&popup.request.surface)
            .ok_or(HostError::PopupUnavailable)?
            .0;
        if window.pending.or(window.active) != Some(popup.request.surface)
            || !matches_popup_surface(popup.hop.presentation, id, ui)
            || !host.popup_route_is_live(popup.request.owner)
            || !popup.hop.opener_is_current(owner_ui)
        {
            return Err(HostError::PopupUnavailable);
        }
        let target = popup_target(
            owner,
            owner_ui,
            super::window::surface_origin(owner.window.as_ref())
                .ok_or(HostError::PopupUnavailable)?,
            popup.request,
            popup.hop.presentation.logical_opener,
            Some(&popup.target),
            #[cfg(target_os = "linux")]
            host.x11.get().as_deref(),
        )
        .ok_or(HostError::PopupUnavailable)?;
        let zoom = owner.coordinates.zoom();
        let window = host
            .windows
            .get_mut(&id)
            .ok_or(HostError::PopupUnavailable)?;
        let popup = window.popup.as_ref().ok_or(HostError::PopupUnavailable)?;
        let ui = &mut host
            .surfaces
            .get_mut(&popup.request.surface)
            .ok_or(HostError::PopupUnavailable)?
            .0;
        let target_unchanged =
            target.area == popup.target.area && target.scale == popup.target.scale;
        let frame = if target_unchanged && (placement_only || !ui.tree.has_dirty_visuals()) {
            if target.anchor == popup.target.anchor {
                popup.frame
            } else {
                let bounds = ui.tree.bounds(ui.root).ok_or(HostError::PopupUnavailable)?;
                popup_frame(
                    target.anchor,
                    [bounds.width, bounds.height],
                    target.area,
                    target.scale,
                    popup.request.placement,
                )
                .ok_or(HostError::PopupUnavailable)?
            }
        } else if placement_only {
            window.extracted = None;
            return Ok(());
        } else {
            let mut input = popup
                .request
                .frame_input(ui.root, target.area, target.scale, 0.0);
            input.viewport.root_font_size = window.frame_input(ui, 0.0).viewport.root_font_size;
            popup.request.measure_published(
                ui,
                &mut self.app,
                target.anchor,
                target.area,
                input,
                &mut host.text,
            )?
        };
        if window.coordinates.zoom() != zoom {
            window.coordinates.set_zoom(zoom);
            window.extracted = None;
        }
        if target.scale != popup.target.scale || target.area != popup.target.area {
            window.extracted = None;
        }
        if frame.position != popup.frame.position {
            window.window.set_outer_position(frame.position.into());
        }
        let size_after_dpi = popup
            .dpi_resize_pending
            .then(|| window.window.surface_size());
        if frame.needs_resize(popup.frame, size_after_dpi)
            && let Some(size) = window.window.request_surface_size(frame.size.into())
        {
            window.resize(size, limit);
        }
        let popup = window.popup.as_mut().ok_or(HostError::PopupUnavailable)?;
        popup.target = target;
        popup.frame = frame;
        popup.dpi_resize_pending = false;
        Ok(())
    }
}

fn present_popup<T>(
    owner: &mut T,
    origin: Option<PhysicalPosition<i32>>,
    native: impl FnOnce(&mut T, PhysicalPosition<i32>) -> Result<(), HostError>,
    in_tree: impl FnOnce(&mut T) -> Result<(), HostError>,
) -> Result<(), HostError> {
    match origin {
        Some(origin) => native(owner, origin),
        None => in_tree(owner),
    }
}

fn sync_in_tree_popups(
    window: &mut NativeWindow,
    surfaces: &mut super::Surfaces,
    dismiss_on_blur: bool,
) {
    if window.in_tree_popups.0.is_empty() {
        return;
    }
    let owner_available = !window.retiring;
    let native_focus = if window.window.is_minimized() == Some(true) {
        Some(false)
    } else {
        dismiss_on_blur.then(|| window.has_focus())
    };
    let ui = window.active_surface(surfaces).map(|(_, ui)| ui);
    if window
        .in_tree_popups
        .sync_owner(ui, owner_available, native_focus)
    {
        window.request_redraw();
    }
}

fn measurement_coordinates(area: Rect, dpi: f64, zoom: f64) -> SurfaceCoordinates {
    SurfaceCoordinates::new([area.width as u32, area.height as u32], dpi, zoom)
}

fn popup_dismissals(
    popups: &[(HostWindowId, HostWindowId)],
    focused: Option<HostWindowId>,
    owner_available: impl Fn(HostWindowId) -> bool,
) -> Vec<HostWindowId> {
    let ancestors = |window| {
        successors(Some(window), |&window| {
            popups
                .iter()
                .find_map(|&(popup, owner)| (window == popup).then_some(owner))
        })
    };
    let focused_owner = focused.and_then(|window| ancestors(window).last());
    popups
        .iter()
        .filter_map(|&(popup, owner)| {
            let mut owners = ancestors(owner);
            (owners.clone().last() != focused_owner || !owners.all(&owner_available))
                .then_some(popup)
        })
        .collect()
}

fn popup_frame(
    anchor: Rect,
    size: [f32; 2],
    area: Rect,
    scale: f32,
    mut placement: Placement,
) -> Option<Frame> {
    if !scale.is_finite() || scale <= 0.0 || size.into_iter().any(|v| !v.is_finite() || v <= 0.0) {
        return None;
    }
    placement.gap *= scale;
    placement.margin *= scale;
    let (rect, _) = compute_placement(anchor, size.map(|v| v * scale), area, placement);
    (rect.width >= 1.0 && rect.height >= 1.0).then(|| Frame {
        position: PhysicalPosition::new(rect.x.round() as i32, rect.y.round() as i32),
        size: PhysicalSize::new(rect.width.floor() as u32, rect.height.floor() as u32),
    })
}

fn popup_target(
    owner: &NativeWindow,
    ui: &HostedSurface,
    origin: PhysicalPosition<i32>,
    request: NativePopup,
    logical_opener: OccupantId,
    previous: Option<&Target>,
    #[cfg(target_os = "linux")] x11: Option<&super::files::X11Connection>,
) -> Option<Target> {
    let mut anchor = live_opener_bounds(ui, logical_opener)?;
    if let Some(pane) = owner.pane_placement {
        anchor = anchor.translated([pane.layout_bounds.x, pane.layout_bounds.y]);
        anchor = anchor.intersection(pane.clip)?;
    }
    let monitor = owner
        .window
        .current_monitor()
        .or_else(|| owner.window.available_monitors().next())?;
    let anchor = owner
        .input_mapping()
        .physical_rect(anchor)
        .translated([origin.x as f32, origin.y as f32]);
    let center = [
        anchor.x + anchor.width * 0.5,
        anchor.y + anchor.height * 0.5,
    ];
    let monitor = owner
        .window
        .available_monitors()
        .find(|monitor| {
            monitor_bounds(monitor).is_some_and(|bounds| bounds.contains(center[0], center[1]))
        })
        .unwrap_or(monitor);
    let monitor_bounds = monitor_bounds(&monitor)?;
    let area = if let Some(area) = request.working_area {
        area.intersection(monitor_bounds)?
    } else if let Some(previous) = previous
        .filter(|previous| previous.monitor == monitor && previous.monitor_bounds == monitor_bounds)
    {
        previous.area
    } else {
        working_area(
            &monitor,
            center,
            #[cfg(target_os = "linux")]
            x11,
        )
        .and_then(|area| area.intersection(monitor_bounds))
        .unwrap_or(monitor_bounds)
    };
    Some(Target {
        anchor,
        area,
        scale: (monitor.scale_factor() * owner.coordinates.zoom()) as f32,
        monitor,
        monitor_bounds,
    })
}

fn anchor_bounds(ui: &HostedSurface, anchor: NodeId) -> Option<Rect> {
    let flags = SemanticsFlags::HIDDEN | SemanticsFlags::DISABLED;
    let tree = &ui.tree;
    let routed_root = successors(Some(anchor), |&node| tree.parent(node))
        .find(|&node| node == ui.root || tree.layers().is_layer_root(node))?;
    (routed_root == ui.root
        || tree.layer_surface(routed_root) == Some(ui.root)
            && tree.layer_open_generation(routed_root).is_some())
    .then_some(())?;
    if !tree.is_available(anchor)
        || tree.semantic_flags(ui.root).intersects(flags)
        || tree.semantic_flags(anchor).intersects(flags)
    {
        return None;
    }
    tree.visual_bounds(anchor)
}

fn monitor_bounds(monitor: &MonitorHandle) -> Option<Rect> {
    let position = monitor.position()?;
    let size = monitor.current_video_mode()?.size();
    Some(Rect::new(
        position.x as f32,
        position.y as f32,
        size.width as f32,
        size.height as f32,
    ))
}

fn popup_attributes(
    frame: Frame,
    #[cfg(target_os = "windows")] owner: &dyn Window,
) -> WindowAttributes {
    let attributes = WindowAttributes::default()
        .with_visible(false)
        .with_active(false)
        .with_decorations(false)
        .with_resizable(false)
        .with_window_level(WindowLevel::AlwaysOnTop)
        .with_surface_size(frame.size)
        .with_position(frame.position);
    #[cfg(target_os = "windows")]
    {
        use winit::platform::windows::WindowAttributesWindows;
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let mut platform = WindowAttributesWindows::default().with_skip_taskbar(true);
        if let Ok(RawWindowHandle::Win32(handle)) =
            owner.window_handle().map(|handle| handle.as_raw())
        {
            platform = platform.with_owner_window(handle.hwnd.get() as *mut _);
        }
        attributes.with_platform_attributes(Box::new(platform))
    }
    #[cfg(target_os = "linux")]
    {
        use winit::platform::x11::{WindowAttributesX11, WindowType};
        attributes.with_platform_attributes(Box::new(
            WindowAttributesX11::default().with_x11_window_type(vec![WindowType::PopupMenu]),
        ))
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    attributes
}

#[cfg(target_os = "windows")]
fn working_area(_monitor: &MonitorHandle, [x, y]: [f32; 2]) -> Option<Rect> {
    use winsafe::{HMONITOR, POINT, co::MONITOR};
    let monitor = HMONITOR::MonitorFromPoint(
        POINT::with(x.round() as i32, y.round() as i32),
        MONITOR::DEFAULTTONEAREST,
    );
    let area = monitor.GetMonitorInfo().ok()?.rcWork;
    Some(Rect::new(
        area.left as f32,
        area.top as f32,
        (area.right - area.left) as f32,
        (area.bottom - area.top) as f32,
    ))
}

#[cfg(target_os = "macos")]
fn working_area(monitor: &MonitorHandle, _center: [f32; 2]) -> Option<Rect> {
    use objc2_app_kit::NSScreen;
    use objc2_foundation::{MainThreadMarker, NSNumber, NSString};
    let screens = NSScreen::screens(MainThreadMarker::new()?);
    let key = NSString::from_str("NSScreenNumber");
    let screen = screens.iter().find(|screen| {
        screen
            .deviceDescription()
            .objectForKey(&key)
            .and_then(|value| value.downcast::<NSNumber>().ok())
            .is_some_and(|number| u64::from(number.unsignedIntValue()) == monitor.native_id())
    })?;
    let frame = screen.frame();
    let visible = screen.visibleFrame();
    let scale = monitor.scale_factor();
    let origin = monitor.position()?;
    Some(Rect::new(
        (f64::from(origin.x) + (visible.origin.x - frame.origin.x) * scale) as f32,
        (f64::from(origin.y)
            + (frame.origin.y + frame.size.height - visible.origin.y - visible.size.height) * scale)
            as f32,
        (visible.size.width * scale) as f32,
        (visible.size.height * scale) as f32,
    ))
}

#[cfg(target_os = "linux")]
fn working_area(
    _monitor: &MonitorHandle,
    _center: [f32; 2],
    x11: Option<&super::files::X11Connection>,
) -> Option<Rect> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};
    let (connection, index) = x11?;
    let root = connection.setup().roots.get(*index)?.root;
    let atom = |name| Some(connection.intern_atom(true, name).ok()?.reply().ok()?.atom);
    let desktop = connection
        .get_property(
            false,
            root,
            atom(b"_NET_CURRENT_DESKTOP")?,
            AtomEnum::CARDINAL,
            0,
            1,
        )
        .ok()?
        .reply()
        .ok()?
        .value32()?
        .next()?;
    let area = connection
        .get_property(
            false,
            root,
            atom(b"_NET_WORKAREA")?,
            AtomEnum::CARDINAL,
            desktop.checked_mul(4)?,
            4,
        )
        .ok()?
        .reply()
        .ok()?;
    let mut values = area.value32()?;
    Some(Rect::new(
        values.next()? as i32 as f32,
        values.next()? as i32 as f32,
        values.next()? as f32,
        values.next()? as f32,
    ))
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn working_area(_monitor: &MonitorHandle, _center: [f32; 2]) -> Option<Rect> {
    None
}

#[cfg(test)]
#[path = "../../tests/support/native_popup.rs"]
mod tests;

#[cfg(test)]
mod presence_tests {
    use super::*;
    use fret_core::{NodeKind, NodeStyle, UiTree, layout::Length, text::TextLayoutCache};

    #[test]
    fn reopening_a_parent_layer_invalidates_a_native_child_even_without_a_modal() {
        fn surface() -> HostedSurface {
            let mut tree = UiTree::new();
            let root = tree.spawn(NodeKind::Box, NodeStyle::default());
            tree.node_mut(root)
                .unwrap()
                .set_bounds(Rect::new(0.0, 0.0, 120.0, 90.0))
                .unwrap();
            HostedSurface::new(tree, Default::default(), Default::default(), root)
        }

        let [main, mut parent, child] = std::array::from_fn(|_| surface());
        let (p, q) = (HostWindowId(2), HostWindowId(3));
        let issue = |id, child: &HostedSurface, parent: &HostedSurface, anchor| {
            let mut hop = NativePopupHop::new(id, child, popup_opener(parent, anchor).unwrap());
            hop.presentation.presented = true;
            hop
        };
        let parent_edge = issue(p, &parent, &main, main.root);
        let layer = parent.tree.spawn(NodeKind::Box, NodeStyle::default());
        let anchor = parent
            .tree
            .spawn_child(layer, NodeKind::Box, NodeStyle::default())
            .unwrap();
        parent
            .tree
            .node_mut(anchor)
            .unwrap()
            .set_bounds(Rect::new(8.0, 8.0, 64.0, 28.0))
            .unwrap();
        let popover = Layer::new(layer, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(parent.root);
        });
        parent.tree.open_layer(parent.root, popover).unwrap();
        let opening = parent.tree.layer_open_generation(layer).unwrap();
        let edge = issue(q, &child, &parent, anchor);
        let authorized = |parent: &HostedSurface| {
            authorizes_popup_hop(edge, q, &child, parent)
                && authorizes_popup_hop(parent_edge, p, parent, &main)
        };
        assert!(authorized(&parent));
        assert!(parent.tree.close_layer(layer));
        assert!(!authorized(&parent));
        parent.tree.open_layer(parent.root, popover).unwrap();
        assert_ne!(parent.tree.layer_open_generation(layer), Some(opening));
        assert_eq!(
            parent.tree.occupant_id(anchor),
            Some(edge.presentation.logical_opener)
        );
        assert!(!authorized(&parent));
        assert!(authorizes_popup_hop(
            issue(q, &child, &parent, anchor),
            q,
            &child,
            &parent
        ));
    }

    #[test]
    fn close_popup_retires_fallback_and_preserves_its_reopen_reservation() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let anchor = tree
            .spawn_child(
                root,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(64.0);
                    style.height = Length::Px(28.0);
                }),
            )
            .unwrap();
        let fallback_root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let request = NativePopup {
            owner: HostWindowId::PRIMARY,
            surface: SurfaceId(4),
            anchor,
            placement: Placement::default(),
            working_area: None,
            fallback_root,
        };
        let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
        let mut popups = InTreePopups::default();
        let mut text = TextLayoutCache::new();
        let screen = UiSurface::ScreenOverlay {
            width: 320.0,
            height: 240.0,
            scale_factor: 1.0,
        };
        ui.step(
            super::super::frame_input(root, screen, 0.0),
            &mut text,
            None,
        )
        .unwrap();

        popups.open(&mut ui, request).unwrap();
        ui.tree.set_exit_transition(fallback_root, true);
        assert!(popups.close(&mut ui, request.surface));
        assert!(popups.can_reopen(&ui, request));
        assert!(popups.contains(&ui, request.surface));
        let exit_epoch = ui.tree.transition_epoch(fallback_root).unwrap();
        assert!(!popups.close(&mut ui, request.surface));
        assert_eq!(ui.tree.transition_epoch(fallback_root), Some(exit_epoch));

        ui.tree.finish_exit_transition(fallback_root);
        popups.open(&mut ui, request).unwrap();
        let _ = ui.tree.tick_animations(0.0);
        assert_eq!(ui.tree.layer_surface(fallback_root), Some(root));
        assert!(!popups.can_reopen(&ui, request));
        assert_ne!(ui.tree.transition_epoch(fallback_root), Some(exit_epoch));
        assert_eq!(popups.0.len(), 1);

        assert!(popups.close(&mut ui, request.surface));
        ui.tree.finish_exit_transition(fallback_root);
        let _ = ui.tree.tick_animations(0.0);
        assert!(!popups.contains(&ui, request.surface));
        popups.open(&mut ui, request).unwrap();
        assert!(popups.close(&mut ui, request.surface));
        assert!(popups.sync_owner(Some(&mut ui), false, None));
        assert_eq!(ui.tree.layer_surface(fallback_root), None);
        assert!(popups.0.is_empty());
    }
}
