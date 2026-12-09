use std::time::Instant;

use dockspace::{
    DesktopDragInput, DockEffect, LogicalPoint, LogicalRect, PhysicalRect, ScaleFactor,
    SurfaceId as DockSurfaceId, SurfaceKind, ViewportCoordinateSpace, ViewportPlacement,
    ViewportSnapshot, ViewportWindowState,
};
use fret_core::InputResponse;
use fret_dockspace::native::{fit_to_monitors, native_pane, standalone_item};
use winit::{
    event_loop::ActiveEventLoop,
    window::{WindowAttributes, WindowId, WindowLevel},
};

use super::super::docking::{
    DOCK_SURFACE,
    native_dock::{
        DockWindowBinding, apply_bounds, client_bounds, desktop_cursor, monitors, move_preview,
        outer_bounds, placement_desktop_bounds, placement_logical_bounds,
        platform_coordinate_space, restore_bounds,
    },
};
use super::super::window::{WindowOptions, live_window, native_drop_target, window_attributes};
use super::super::{HostApp, HostError, HostSession, restore_surface};
use super::Driver;
use crate::{HostWindowId, SurfaceId};

impl<A: HostApp> Driver<A> {
    pub(super) fn restore_dock_windows(&mut self, event_loop: &dyn ActiveEventLoop) {
        let Some(dock) = &self.session.dock else {
            return;
        };
        for surface in dock.dock.to_layout().surfaces.into_iter().skip(1) {
            if let Err(error) = self.open_dock_window(
                event_loop,
                surface.id,
                surface.viewport_placement,
                None,
                false,
            ) {
                self.recover_dock_window(event_loop, surface.id, error);
            }
        }
    }

    pub(super) fn tear_out_dock_pane(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        surface: SurfaceId,
    ) -> Result<(), HostError> {
        if self.session.exiting || self.session.exit_pending.is_some() {
            return Err(HostError::SessionClosing);
        }
        if self
            .session
            .modal_blocks_target(HostWindowId::PRIMARY, Some(surface))
        {
            return Err(HostError::Dock);
        }
        let dock = self.session.dock.as_mut().ok_or(HostError::Dock)?;
        let item = dock.bound_item(surface).ok_or(HostError::Dock)?;
        let location = dock
            .dock
            .item_location(item)
            .ok_or(HostError::MissingSurface(surface))?;
        if location.surface != DOCK_SURFACE {
            return Err(HostError::SurfaceAlreadyPresented(surface));
        }
        let source = native_pane(&dock.dock, item).ok_or(HostError::Dock)?;
        dock.dock.pop_out(
            source,
            None,
            self.app.pane_title(surface).map(str::to_owned),
        )?;
        self.run_dock_effects(event_loop, Vec::new());
        Ok(())
    }

    fn open_dock_window(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        dock_surface: DockSurfaceId,
        placement: Option<ViewportPlacement>,
        title: Option<&str>,
        activate: bool,
    ) -> Result<(), HostError> {
        let host = &mut self.session;
        if host.exiting || host.exit_pending.is_some() {
            return Err(HostError::SessionClosing);
        }
        let dock = host.dock.as_ref().ok_or(HostError::Dock)?;
        if dock.native.window(dock_surface).is_some() {
            return Ok(());
        }
        if dock.dock.surface_kind(dock_surface) != Some(SurfaceKind::PopOut) {
            return Ok(());
        }
        let layout = dock.dock.to_layout();
        let surface = layout
            .surfaces
            .iter()
            .find(|surface| surface.id == dock_surface)
            .ok_or(HostError::Dock)?;
        let item = standalone_item(&dock.dock, surface).ok_or(HostError::Dock)?;
        let surface = dock.surface(item);
        if !restore_surface(&mut self.app, &mut host.surfaces, surface) {
            return Err(HostError::MissingSurface(surface));
        }
        let primary = host
            .windows
            .get(&HostWindowId::PRIMARY)
            .ok_or(HostError::WindowUnavailable(HostWindowId::PRIMARY))?;
        let work_areas = monitors(primary.window.as_ref());
        let target_scale = primary.window.scale_factor();
        let positioned = placement.and_then(|placement| {
            let bounds = placement_desktop_bounds(placement, target_scale)?;
            fit_to_monitors(bounds, work_areas.iter().map(|monitor| monitor.work_area))
        });
        let fallback_bounds = placement.and_then(placement_logical_bounds);
        let mut config = host.config.clone();
        config.title = title
            .or_else(|| self.app.pane_title(surface))
            .unwrap_or(&host.config.title)
            .into();
        config.position = None;
        let mut attributes = window_attributes(&config).with_active(false);
        if let Some(bounds) = positioned.or(fallback_bounds) {
            attributes = apply_bounds(attributes, bounds, positioned.is_some());
        }
        let id = HostWindowId(host.next_window);
        host.next_window += 1;
        host.open(event_loop, id, attributes, WindowOptions::from(&config))?;
        let window = host
            .windows
            .get_mut(&id)
            .ok_or(HostError::WindowUnavailable(id))?;
        if let Some(bounds) = positioned {
            restore_bounds(window.window.as_ref(), bounds);
        }
        if placement.is_some_and(|placement| placement.state == ViewportWindowState::Maximized) {
            window.window.set_maximized(true);
        }
        window.pending = Some(surface);
        let mut binding = DockWindowBinding::staging(
            dock_surface,
            host.surfaces[&surface].0.paint_identity(surface),
        );
        binding.activate = activate;
        host.dock
            .as_mut()
            .expect("installed dock workspace")
            .native
            .windows
            .insert(id, binding);
        window.request_redraw();
        if activate {
            self.retire_transfer_input(event_loop, HostWindowId::PRIMARY, surface);
            self.sync_popups(event_loop, HostWindowId::PRIMARY);
        }
        self.request_dock_redraw();
        Ok(())
    }

    pub(super) fn accept_dock_window_frame(
        &mut self,
        id: HostWindowId,
        surface: SurfaceId,
    ) -> Result<bool, HostError> {
        let host = &mut self.session;
        let Some(dock) = &mut host.dock else {
            return Ok(false);
        };
        if dock.native.route_is_live(id) {
            return Ok(false);
        }
        let item = dock.item(surface);
        let Some(binding) = dock.native.windows.get_mut(&id) else {
            return Err(HostError::Dock);
        };
        let window = host
            .windows
            .get(&id)
            .ok_or(HostError::WindowUnavailable(id))?;
        let owns_pane = dock
            .dock
            .item_location(item)
            .is_some_and(|location| location.surface == binding.surface);
        if !owns_pane
            || window.pending != Some(surface)
            || !window
                .extracted
                .is_some_and(|presented| binding.admit(presented))
        {
            return Err(HostError::Dock);
        }
        let activate = binding.activate;
        host.record_dock_window_placement(id);
        Ok(activate)
    }

    pub(super) fn dock_native_pane(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        surface: SurfaceId,
    ) -> Result<(), HostError> {
        let previous = self.session.active_document_context();
        self.session
            .dock
            .as_mut()
            .ok_or(HostError::Dock)?
            .dock_back(surface)?;
        self.run_dock_effects(event_loop, Vec::new());
        if let Some(primary) = live_window(&mut self.session.windows, HostWindowId::PRIMARY) {
            primary.activate();
        }
        self.publish_document_change(previous);
        self.request_dock_redraw();
        Ok(())
    }

    fn retire_transfer_input(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        surface: SurfaceId,
    ) {
        if id == HostWindowId::PRIMARY {
            self.cancel_pane_captures(event_loop, surface);
        }
        self.settle_surface_drag(event_loop, surface);
        let host = &mut self.session;
        if let Some((ui, _)) = host.surfaces.get_mut(&surface) {
            ui.tree.suspend_input_for_window_transfer(ui.root);
            ui.active_touches.clear();
        }
        if let Some(window) = live_window(&mut host.windows, id)
            && window.active == Some(surface)
        {
            window.show(None, &mut host.surfaces, Instant::now());
        }
        self.actions_for_surface(event_loop, id, surface, None, InputResponse::default());
    }

    pub(super) fn recover_dock_window_frame(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
    ) -> bool {
        let Some(dock) = &self.session.dock else {
            return false;
        };
        let Some(binding) = dock
            .native
            .binding(id)
            .filter(|_| !dock.native.route_is_live(id))
        else {
            return false;
        };
        self.recover_dock_window(event_loop, binding.surface, HostError::Dock);
        true
    }

    fn recover_dock_window(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        surface: DockSurfaceId,
        error: HostError,
    ) {
        self.app.on_error(HostWindowId::PRIMARY, &error.to_string());
        if let Some(dock) = &mut self.session.dock
            && dock.dock.surface_kind(surface) == Some(SurfaceKind::PopOut)
        {
            if let Err(error) = dock.dock.recover_surface_to_primary(surface) {
                self.app.on_error(HostWindowId::PRIMARY, &error.to_string());
            }
            self.run_dock_effects(event_loop, Vec::new());
            self.request_dock_redraw();
        }
    }

    pub(super) fn dock_window_destroyed(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        native: WindowId,
    ) {
        let Some(&id) = self.session.native.get(&native) else {
            return;
        };
        if self
            .session
            .windows
            .get(&id)
            .is_none_or(|window| window.retiring)
        {
            return;
        }
        let surface = self
            .session
            .dock
            .as_ref()
            .and_then(|dock| dock.native.binding(id))
            .map(|binding| binding.surface);
        if let Some(surface) = surface {
            self.recover_dock_window(event_loop, surface, HostError::WindowUnavailable(id));
        }
    }

    pub(super) fn run_dock_effects(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        effects: Vec<DockEffect>,
    ) {
        let Some(dock) = &mut self.session.dock else {
            return;
        };
        dock.native.effects.extend(effects);
        dock.native.effects.extend(dock.dock.drain_effects());
        let _ = dock.dock.drain_events();
        if dock.native.draining {
            return;
        }
        dock.native.draining = true;
        while let Some(effect) = self
            .session
            .dock
            .as_mut()
            .and_then(|dock| dock.native.effects.pop_front())
        {
            match effect {
                DockEffect::OpenSurface {
                    surface,
                    placement,
                    title,
                } => {
                    if let Err(error) = self.open_dock_window(
                        event_loop,
                        surface,
                        placement,
                        title.as_deref(),
                        true,
                    ) {
                        self.recover_dock_window(event_loop, surface, error);
                    }
                }
                DockEffect::CloseSurface { surface } => {
                    let dock = self
                        .session
                        .dock
                        .as_mut()
                        .expect("installed dock workspace");
                    dock.native.previews.remove(&surface);
                    let binding = dock
                        .native
                        .window(surface)
                        .and_then(|id| Some((id, dock.native.binding(id)?)));
                    if let Some((id, binding)) = binding
                        && self
                            .session
                            .windows
                            .get(&id)
                            .is_some_and(|window| !window.retiring)
                    {
                        let stale: Vec<_> = self
                            .session
                            .deferred_pane_close
                            .extract_if(|_, (_, plan)| {
                                plan.scope == dockspace::CloseScope::Surface(surface)
                            })
                            .collect();
                        for (generation, (_, plan)) in stale {
                            self.session.pane_close_during_exit.remove(&generation);
                            let _ = dock.resolve_close(&plan, super::super::CloseDecision::Cancel);
                        }
                        self.retire_transfer_input(event_loop, id, binding.pane.0);
                        self.session.retire(event_loop, id);
                        self.sync_popups(event_loop, id);
                        self.publish_document_context();
                    }
                }
                DockEffect::CreateProvisionalSurface {
                    surface,
                    bounds,
                    title,
                } => {
                    let attributes = WindowAttributes::default()
                        .with_title(title.unwrap_or_else(|| "Dock preview".into()))
                        .with_visible(false)
                        .with_active(false)
                        .with_resizable(false)
                        .with_window_level(WindowLevel::AlwaysOnTop);
                    if let Ok(window) =
                        event_loop.create_window(apply_bounds(attributes, bounds, true))
                        && window.set_cursor_hittest(false).is_ok()
                    {
                        move_preview(window.as_ref(), bounds);
                        window.set_visible(true);
                        self.session
                            .dock
                            .as_mut()
                            .expect("installed dock workspace")
                            .native
                            .previews
                            .insert(surface, window);
                    }
                }
                DockEffect::MoveSurface { surface, bounds } => {
                    let dock = self
                        .session
                        .dock
                        .as_ref()
                        .expect("installed dock workspace");
                    if let Some(window) = dock.native.previews.get(&surface) {
                        move_preview(window.as_ref(), bounds);
                    } else if let Some(id) = dock.native.window(surface)
                        && let Some(window) = live_window(&mut self.session.windows, id)
                    {
                        if window.window.outer_position().is_ok() {
                            restore_bounds(window.window.as_ref(), bounds);
                        } else {
                            let _ = window.window.request_surface_size(
                                winit::dpi::LogicalSize::new(bounds.width(), bounds.height())
                                    .into(),
                            );
                        }
                    }
                }
                DockEffect::UpdateSurfacePlacement { surface, placement } => {
                    let id = self
                        .session
                        .dock
                        .as_ref()
                        .expect("installed dock workspace")
                        .native
                        .window(surface);
                    if let Some(id) = id {
                        let work_areas = self
                            .session
                            .windows
                            .get(&HostWindowId::PRIMARY)
                            .map(|primary| monitors(primary.window.as_ref()))
                            .unwrap_or_default();
                        if let Some(window) = live_window(&mut self.session.windows, id) {
                            let target_scale = window.window.scale_factor();
                            let maximized = placement.state == ViewportWindowState::Maximized;
                            if !maximized && window.window.is_maximized() {
                                window.window.set_maximized(false);
                            }
                            if window.window.outer_position().is_ok() {
                                if let Some(bounds) =
                                    placement_desktop_bounds(placement, target_scale).and_then(
                                        |bounds| {
                                            fit_to_monitors(
                                                bounds,
                                                work_areas.iter().map(|monitor| monitor.work_area),
                                            )
                                            .or(Some(bounds))
                                        },
                                    )
                                {
                                    restore_bounds(window.window.as_ref(), bounds);
                                }
                            } else if let Some(bounds) = placement_logical_bounds(placement) {
                                let _ = window.window.request_surface_size(
                                    winit::dpi::LogicalSize::new(bounds.width(), bounds.height())
                                        .into(),
                                );
                            }
                            if maximized {
                                window.window.set_maximized(true);
                            }
                        }
                    }
                }
                DockEffect::SetSurfaceVisible { surface, visible } => {
                    let dock = self
                        .session
                        .dock
                        .as_ref()
                        .expect("installed dock workspace");
                    if let Some(window) = dock.native.previews.get(&surface) {
                        window.set_visible(visible);
                    }
                }
                DockEffect::SetSurfacePassthrough {
                    surface,
                    passthrough,
                } => {
                    let dock = self
                        .session
                        .dock
                        .as_ref()
                        .expect("installed dock workspace");
                    if let Some(window) = dock.native.previews.get(&surface) {
                        let _ = window.set_cursor_hittest(!passthrough);
                    }
                }
                DockEffect::ActivateSurface { surface } => {
                    self.activate_dock_surface(surface);
                }
                DockEffect::FocusItem {
                    surface: DOCK_SURFACE,
                    item,
                } => {
                    self.session
                        .dock
                        .as_mut()
                        .expect("installed dock workspace")
                        .pending_focus = Some(item);
                }
                DockEffect::FocusItem { surface, item } => {
                    if self.session.dock.as_ref().is_some_and(|dock| {
                        dock.dock
                            .item_location(item)
                            .is_some_and(|location| location.surface == surface)
                    }) {
                        self.activate_dock_surface(surface);
                    }
                }
            }
        }
        if let Some(dock) = &mut self.session.dock {
            dock.native.draining = false;
        }
    }

    fn activate_dock_surface(&mut self, surface: DockSurfaceId) {
        let Some(dock) = &mut self.session.dock else {
            return;
        };
        let Some(id) = dock.native.window(surface) else {
            return;
        };
        if dock.native.route_is_live(id) {
            if let Some(window) = live_window(&mut self.session.windows, id) {
                window.activate();
            }
        } else if let Some(binding) = dock.native.windows.get_mut(&id) {
            binding.activate = true;
        }
    }
}

impl HostSession {
    pub(super) fn dock_desktop_point(&self) -> Option<[f32; 2]> {
        let id = HostWindowId::PRIMARY;
        let cursor = desktop_cursor(self, id)?;
        let window = self.windows.get(&id)?;
        let client = client_bounds(
            window.window.as_ref(),
            outer_bounds(window.window.as_ref())?,
        )?;
        let scale = if cfg!(target_os = "macos") {
            window.window.scale_factor()
        } else {
            1.0
        };
        Some(window.input_mapping().logical_point([
            ((cursor.x() - client.x()) * scale) as f32,
            ((cursor.y() - client.y()) * scale) as f32,
        ]))
    }

    pub(super) fn record_dock_window_placement(&mut self, id: HostWindowId) {
        let Some(dock) = &mut self.dock else { return };
        let Some(binding) = dock
            .native
            .binding(id)
            .filter(|_| dock.native.route_is_live(id))
        else {
            return;
        };
        let Some(window) = self.windows.get(&id).filter(|window| !window.retiring) else {
            return;
        };
        let window = window.window.as_ref();
        if window.is_minimized() == Some(true) || window.fullscreen().is_some() {
            return;
        }
        if window.is_maximized() {
            if let Some(mut existing) = dock.dock.surface_viewport_placement(binding.surface) {
                existing.state = ViewportWindowState::Maximized;
                let _ = dock
                    .dock
                    .record_viewport_placement(binding.surface, existing);
            }
            return;
        }
        let scale_factor = window.scale_factor();
        let (bounds, coordinate_space) = match outer_bounds(window) {
            Some(bounds) => (bounds, platform_coordinate_space()),
            None => {
                let size = window.surface_size().to_logical::<f64>(scale_factor);
                let Ok(bounds) = PhysicalRect::new(0.0, 0.0, size.width, size.height) else {
                    return;
                };
                (bounds, ViewportCoordinateSpace::Logical)
            }
        };
        if bounds.width() >= 1.0
            && bounds.height() >= 1.0
            && let Ok(placement) = ViewportPlacement::new(
                bounds,
                coordinate_space,
                scale_factor,
                ViewportWindowState::Normal,
            )
        {
            let _ = dock
                .dock
                .record_viewport_placement(binding.surface, placement);
        }
    }

    pub(super) fn dock_desktop_drag(&self) -> Option<DesktopDragInput> {
        let id = HostWindowId::PRIMARY;
        let cursor = desktop_cursor(self, id)?;
        let window = self.windows.get(&id)?;
        let dock = self.dock.as_ref()?;
        let presentation = dock.presented.as_ref()?;
        let outer = outer_bounds(window.window.as_ref())?;
        let client = client_bounds(window.window.as_ref(), outer)?;
        let size = presentation.mapping.logical_size();
        let logical = LogicalRect::new(0.0, 0.0, size[0].into(), size[1].into()).ok()?;
        let hit = native_drop_target(self, id);
        let hovered = hit.filter(|(hit, _)| *hit == id).and_then(|(_, position)| {
            let point = window.point(position)?;
            LogicalPoint::new(point[0].into(), point[1].into()).ok()
        });
        Some(DesktopDragInput {
            cursor,
            hovered_surface: hovered.map(|_| DOCK_SURFACE),
            hovered_local_pos: hovered,
            over_foreign_window: hit.is_none() && client.contains(cursor),
            over_own_chrome: hit.is_some() && hovered.is_none(),
            monitors: monitors(window.window.as_ref()),
            viewports: vec![ViewportSnapshot {
                surface: DOCK_SURFACE,
                outer_bounds: outer,
                client_bounds: client,
                logical_bounds: logical,
                scale_factor: ScaleFactor::new(window.window.scale_factor()).ok()?,
                is_focused: window.has_focus(),
            }],
        })
    }
}
