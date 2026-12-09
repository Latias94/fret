use std::collections::{HashMap, VecDeque};

use dockspace::{
    DockEffect, MonitorWorkArea, PhysicalPoint, PhysicalRect, ScaleFactor, SurfaceId,
    ViewportCoordinateSpace, ViewportPlacement,
};
use winit::{
    dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, Position, Size},
    window::{Window, WindowAttributes},
};

use super::super::{HostSession, SurfacePaintIdentity};
use crate::HostWindowId;

/// A native window presents exactly one retained pane. Pending bindings cannot receive input.
#[derive(Debug, Clone, Copy)]
pub(in crate::session) struct DockWindowBinding {
    pub surface: SurfaceId,
    pub pane: SurfacePaintIdentity,
    pub activate: bool,
    live: bool,
}

impl DockWindowBinding {
    pub fn staging(surface: SurfaceId, pane: SurfacePaintIdentity) -> Self {
        Self {
            surface,
            pane,
            activate: false,
            live: false,
        }
    }

    pub fn admit(&mut self, presented: SurfacePaintIdentity) -> bool {
        if self.pane != presented || self.live {
            return false;
        }
        self.live = true;
        true
    }
}

#[derive(Default)]
pub(in crate::session) struct NativeDock {
    pub windows: HashMap<HostWindowId, DockWindowBinding>,
    pub previews: HashMap<SurfaceId, Box<dyn Window>>,
    pub moved_device: Option<fret_core::input::InputDeviceId>,
    pub effects: VecDeque<DockEffect>,
    pub draining: bool,
}

impl NativeDock {
    pub fn binding(&self, window: HostWindowId) -> Option<DockWindowBinding> {
        self.windows.get(&window).copied()
    }

    pub fn route_is_live(&self, window: HostWindowId) -> bool {
        self.windows.get(&window).is_none_or(|binding| binding.live)
    }

    pub fn window(&self, surface: SurfaceId) -> Option<HostWindowId> {
        self.windows
            .iter()
            .find_map(|(&window, binding)| (binding.surface == surface).then_some(window))
    }
}

// AppKit uses points in global desktop space and physical pixels inside each Fret surface.
fn desktop_scale(window: &dyn Window) -> f64 {
    if cfg!(target_os = "macos") {
        window.scale_factor()
    } else {
        1.0
    }
}

pub fn outer_bounds(window: &dyn Window) -> Option<PhysicalRect> {
    let position = window.outer_position().ok()?;
    let size = window.outer_size();
    let scale = desktop_scale(window);
    PhysicalRect::new(
        f64::from(position.x) / scale,
        f64::from(position.y) / scale,
        f64::from(size.width) / scale,
        f64::from(size.height) / scale,
    )
    .ok()
}

pub fn client_bounds(window: &dyn Window, outer: PhysicalRect) -> Option<PhysicalRect> {
    let position = window.surface_position();
    let size = window.surface_size();
    let scale = desktop_scale(window);
    PhysicalRect::new(
        outer.x() + f64::from(position.x) / scale,
        outer.y() + f64::from(position.y) / scale,
        f64::from(size.width) / scale,
        f64::from(size.height) / scale,
    )
    .ok()
}

#[cfg(target_os = "macos")]
fn appkit_rect(rect: objc2_foundation::NSRect, desktop_height: f64) -> Option<PhysicalRect> {
    PhysicalRect::new(
        rect.origin.x,
        desktop_height - rect.origin.y - rect.size.height,
        rect.size.width,
        rect.size.height,
    )
    .ok()
}

pub fn monitors(window: &dyn Window) -> Vec<MonitorWorkArea> {
    if window.outer_position().is_err() {
        return Vec::new();
    }
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::NSScreen;
        use objc2_foundation::MainThreadMarker;
        let Some(main) = MainThreadMarker::new() else {
            return Vec::new();
        };
        let screens = NSScreen::screens(main);
        let Some(primary) = screens.firstObject() else {
            return Vec::new();
        };
        let height = primary.frame().size.height;
        screens
            .iter()
            .enumerate()
            .filter_map(|(index, screen)| {
                Some(MonitorWorkArea::logical_desktop(
                    appkit_rect(screen.visibleFrame(), height)?,
                    appkit_rect(screen.frame(), height)?,
                    ScaleFactor::new(screen.backingScaleFactor()).ok()?,
                    index == 0,
                ))
            })
            .collect()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let primary = window.primary_monitor();
        window
            .available_monitors()
            .filter_map(|monitor| {
                let position = monitor.position()?;
                let size = monitor.current_video_mode()?.size();
                let bounds = PhysicalRect::new(
                    position.x.into(),
                    position.y.into(),
                    size.width.into(),
                    size.height.into(),
                )
                .ok()?;
                #[cfg(target_os = "windows")]
                let work_area = windows_work_area(bounds).unwrap_or(bounds);
                #[cfg(not(target_os = "windows"))]
                let work_area = bounds;
                Some(MonitorWorkArea::physical(
                    work_area,
                    bounds,
                    ScaleFactor::new(monitor.scale_factor()).ok()?,
                    primary.as_ref() == Some(&monitor),
                ))
            })
            .collect()
    }
}

#[cfg(target_os = "windows")]
fn windows_work_area(bounds: PhysicalRect) -> Option<PhysicalRect> {
    use winsafe::{HMONITOR, RECT, co};

    let rect = RECT {
        left: bounds.x() as i32,
        top: bounds.y() as i32,
        right: bounds.max().x() as i32,
        bottom: bounds.max().y() as i32,
    };
    let work = HMONITOR::MonitorFromRect(rect, co::MONITOR::DEFAULTTONEAREST)
        .GetMonitorInfo()
        .ok()?
        .rcWork;
    PhysicalRect::new(
        work.left.into(),
        work.top.into(),
        f64::from(work.right) - f64::from(work.left),
        f64::from(work.bottom) - f64::from(work.top),
    )
    .ok()
}

pub fn desktop_cursor(host: &HostSession, source: HostWindowId) -> Option<PhysicalPoint> {
    let window = &host.windows.get(&source)?.window;
    if !super::super::window::supports_desktop_hit(window.as_ref()) {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::{NSEvent, NSScreen};
        use objc2_foundation::MainThreadMarker;
        let main = MainThreadMarker::new()?;
        let height = NSScreen::screens(main).firstObject()?.frame().size.height;
        let cursor = NSEvent::mouseLocation();
        PhysicalPoint::new(cursor.x, height - cursor.y).ok()
    }
    #[cfg(target_os = "windows")]
    {
        let cursor = winsafe::GetCursorPos().ok()?;
        PhysicalPoint::new(cursor.x.into(), cursor.y.into()).ok()
    }
    #[cfg(target_os = "linux")]
    {
        let cursor = host
            .x11
            .query_pointer(super::super::files::xid(window.as_ref())?)?;
        cursor
            .same_screen
            .then(|| PhysicalPoint::new(cursor.root_x.into(), cursor.root_y.into()).ok())
            .flatten()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    None
}

pub fn desktop_position(bounds: PhysicalRect) -> Position {
    if cfg!(target_os = "macos") {
        LogicalPosition::new(bounds.x(), bounds.y()).into()
    } else {
        PhysicalPosition::new(bounds.x().round() as i32, bounds.y().round() as i32).into()
    }
}

fn desktop_size(bounds: PhysicalRect) -> Size {
    if cfg!(target_os = "macos") {
        LogicalSize::new(bounds.width(), bounds.height()).into()
    } else {
        PhysicalSize::new(
            bounds.width().round() as u32,
            bounds.height().round() as u32,
        )
        .into()
    }
}

pub fn apply_bounds(
    attributes: WindowAttributes,
    bounds: PhysicalRect,
    positioned: bool,
) -> WindowAttributes {
    let size = if positioned {
        desktop_size(bounds)
    } else {
        LogicalSize::new(bounds.width(), bounds.height()).into()
    };
    let attributes = attributes.with_surface_size(size);
    if positioned && !cfg!(target_os = "macos") {
        attributes.with_position(desktop_position(bounds))
    } else {
        attributes
    }
}

/// Applies a saved outer rectangle after the platform knows the window insets.
pub fn restore_bounds(window: &dyn Window, bounds: PhysicalRect) {
    window.set_outer_position(desktop_position(bounds));
    let outer = window.outer_size();
    let inner = window.surface_size();
    let scale = desktop_scale(window);
    let width =
        (bounds.width() - f64::from(outer.width.saturating_sub(inner.width)) / scale).max(1.0);
    let height =
        (bounds.height() - f64::from(outer.height.saturating_sub(inner.height)) / scale).max(1.0);
    if let Ok(client) = PhysicalRect::new(bounds.x(), bounds.y(), width, height) {
        let size = desktop_size(client);
        if window.surface_size() != size.to_physical(window.scale_factor()) {
            let _ = window.request_surface_size(size);
        }
    }
}

pub fn move_preview(window: &dyn Window, bounds: PhysicalRect) {
    window.set_outer_position(desktop_position(bounds));
    let size = desktop_size(bounds);
    if window.surface_size() != size.to_physical(window.scale_factor()) {
        let _ = window.request_surface_size(size);
    }
}

fn scale_rect(rect: PhysicalRect, factor: f64) -> Option<PhysicalRect> {
    if !factor.is_finite() || factor <= 0.0 {
        return None;
    }
    PhysicalRect::new(
        rect.x() * factor,
        rect.y() * factor,
        rect.width() * factor,
        rect.height() * factor,
    )
    .ok()
}

pub fn platform_coordinate_space() -> ViewportCoordinateSpace {
    if cfg!(target_os = "macos") {
        ViewportCoordinateSpace::Logical
    } else {
        ViewportCoordinateSpace::Physical
    }
}

/// Converts a saved `ViewportPlacement` into the current platform's desktop coordinates
/// (logical points on AppKit, physical pixels on Win32/X11).
pub fn placement_desktop_bounds(
    placement: ViewportPlacement,
    target_scale: f64,
) -> Option<PhysicalRect> {
    match (placement.coordinate_space, platform_coordinate_space()) {
        (saved, current) if saved == current => Some(placement.bounds),
        (ViewportCoordinateSpace::Physical, ViewportCoordinateSpace::Logical) => {
            scale_rect(placement.bounds, 1.0 / placement.scale_factor)
        }
        (ViewportCoordinateSpace::Logical, ViewportCoordinateSpace::Physical) => {
            scale_rect(placement.bounds, target_scale)
        }
        _ => Some(placement.bounds),
    }
}

/// Converts a saved `ViewportPlacement` into logical pixels for unpositioned platforms (e.g. Wayland).
pub fn placement_logical_bounds(placement: ViewportPlacement) -> Option<PhysicalRect> {
    match placement.coordinate_space {
        ViewportCoordinateSpace::Logical => Some(placement.bounds),
        ViewportCoordinateSpace::Physical => {
            scale_rect(placement.bounds, 1.0 / placement.scale_factor)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::{NodeKind, NodeStyle, UiTree};

    #[test]
    fn only_the_extracted_pane_identity_can_activate_a_staged_window() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let surface = crate::SurfaceId::ROOT;
        let host = HostWindowId(2);
        let painted = (surface, tree.id(), root);
        let mut native = NativeDock::default();
        let binding = native
            .windows
            .entry(host)
            .or_insert_with(|| DockWindowBinding::staging(SurfaceId::new(2), painted));
        assert!(!binding.admit((surface, UiTree::new().id(), root)));
        assert!(!native.route_is_live(host));
        let binding = native.windows.get_mut(&host).unwrap();
        assert!(binding.admit(painted));
        assert!(!binding.admit(painted));
        assert!(native.route_is_live(host));
    }

    #[test]
    fn placement_bounds_convert_between_physical_and_logical_spaces() {
        let phys = PhysicalRect::new(300.0, 150.0, 900.0, 600.0).unwrap();
        let saved_phys = ViewportPlacement::physical(phys)
            .with_scale_factor(1.5)
            .unwrap();
        assert_eq!(
            placement_logical_bounds(saved_phys),
            Some(PhysicalRect::new(200.0, 100.0, 600.0, 400.0).unwrap())
        );

        let logical = PhysicalRect::new(200.0, 100.0, 600.0, 400.0).unwrap();
        let saved_logical = ViewportPlacement::logical(logical, 2.0).unwrap();
        assert_eq!(placement_logical_bounds(saved_logical), Some(logical));
        let expected_desktop = if cfg!(target_os = "macos") {
            logical
        } else {
            PhysicalRect::new(400.0, 200.0, 1200.0, 800.0).unwrap()
        };
        assert_eq!(
            placement_desktop_bounds(saved_logical, 2.0),
            Some(expected_desktop)
        );
    }
}
