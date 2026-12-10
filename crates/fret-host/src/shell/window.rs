use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use accesskit_xplat::Adapter;
use fret_core::{CursorIcon, LockOwner, SurfaceMapping};
use fret_data::frame::SurfaceFrameInput;
use winit::{
    dpi::PhysicalPosition, dpi::PhysicalSize, event::Modifiers as NativeModifiers, window::Window,
};

#[cfg(feature = "backend-cpu")]
use super::cpu::WindowCpu;
use super::input::{TouchPositions, TrackpadHandoff};
use super::key::input_modifiers;
use super::popup::{InTreePopups, PopupWindow};
use super::{HostApp, HostEnvironment, HostedSurface, SurfacePaintIdentity, Surfaces, frame_input};
use crate::a11y::{Accessibility, GraftTarget};
use crate::{HostSessionDriver, HostWindowId, PlatformEffect, SurfaceId, accessors, records};

mod accessibility;
pub(crate) mod continuous_grab;
mod ime;
mod lifecycle;
mod native_drop;
mod pointer;
mod presenter;
mod window_seam;

pub(super) use accessibility::{AccessibilityScroll, sample_accessibility_scroll};
pub use continuous_grab::{ContinuousGrab, ContinuousGrabMode};
use ime::ImeCache;
pub(super) use ime::ImeSessionStamp;
pub(super) use lifecycle::window_attributes;
use native_drop::FileDrag;
pub(super) use native_drop::{native_drop_target, supports_desktop_hit};
#[cfg(test)]
pub(super) use pointer::mouse_button;
pub(super) use pointer::{
    ContactPhase, MouseSample, PlatformDevice, PlatformPointer, TouchSample, platform_device,
};
#[cfg(feature = "backend-wgpu")]
pub(super) use presenter::WindowGpu;
pub(super) use presenter::WindowOptions;
use window_seam::CaretClock;
pub use window_seam::CursorGrab;
pub(super) use window_seam::PlatformWindowSeam;
pub(super) use window_seam::PointerCaptureFallback;
pub use window_seam::SurfaceCoordinates;
pub(super) use window_seam::apply_cursor_lock;
pub(super) use window_seam::surface_origin;
pub(super) use window_seam::wait_until;

records! {
    pub(super) struct NativeWindow {
        pub(super) accesskit: Adapter,
        pub(super) window: Arc<dyn Window>, inner_size: PhysicalSize<u32>,
        #[cfg(feature = "backend-wgpu")]
        pub(super) gpu: Option<WindowGpu>,
        #[cfg(feature = "backend-wgpu")]
        pub(super) compositor_frame: crate::surface::CompositorFrame,
        #[cfg(feature = "backend-cpu")]
        pub(super) cpu: Option<WindowCpu>,
        #[cfg(feature = "backend-wgpu")]
        surface_dirty: bool,
        pub(super) options: WindowOptions,
        pub(super) coordinates: SurfaceCoordinates,
        pub(super) environment: HostEnvironment,
        safe_area: fret_core::layout::Edges<f32>, root_font_size: f32,
        pub(super) revealed: bool, pub(super) occluded: bool,
        focused: bool,
        pub(super) a11y: Accessibility, pub(super) modifiers: NativeModifiers,
        a11y_sampled_at: Option<Instant>,
        pub(super) semantic_flush: bool,
        pub(super) texture_revision: u64,
        #[cfg(feature = "backend-cpu")]
        pub(super) sim_frame_at: Option<Instant>,
        pub(super) cursor: Option<PhysicalPosition<f64>>, pub(super) lock: LockOwner, pub(super) frame: Option<Instant>,
        pub(super) cursor_outside: bool,
        pub(super) trackpad: TrackpadHandoff,
        #[cfg(target_os = "windows")]
        pub(super) fractional_wheel: super::input::FractionalWheelTail,
        pub(super) caret_clock: CaretClock,
        ime: ImeCache,
        pub(super) pane_placement: Option<fret_dockspace::PanePlacement>,
        pub(super) dock_mapping: Option<SurfaceMapping>,
        pub(super) dock_escape: bool,
        ui_cursor: CursorIcon,
        pub(super) dock_cursor: Option<CursorIcon>,
        lock_cursor_visible: bool,
        pub(super) scrub_mapping: Option<SurfaceMapping>,
        pub(super) scrub_press: Option<super::input::PhysicalPress>,
        pub(super) continuous_grab: ContinuousGrab,
        pub(super) touches: TouchPositions,
        pub(super) files: FileDrag,
        pub(super) popup: Option<PopupWindow>,
        pub(super) in_tree_popups: InTreePopups,
        pub(super) extracted: Option<SurfacePaintIdentity>, pub(super) retiring: bool, pub(super) active: Option<SurfaceId>,
        pub(super) pending: Option<SurfaceId>,
    }
}

impl NativeWindow {
    accessors! {
        fn new(window: Arc<dyn Window>, accesskit: Adapter, options: WindowOptions) -> Self = {
            let focused = window.focused();
            let inner_size = window.surface_size();
            let coordinates = window.coordinates(1.0)
                .with_policy(options.scale_policy, options.scale_snap);
            let mut environment = HostEnvironment::native(window.as_ref(), None, None);
            environment.theme = options.theme.or(environment.theme);
            Self {
                environment, options,
                safe_area: Default::default(),
                root_font_size: fret_core::layout::ViewportMetrics::new([0.0; 2]).root_font_size,
                revealed: false, occluded: false,
                focused,
                window, inner_size, coordinates, accesskit,
                #[cfg(feature = "backend-wgpu")]
                gpu: None,
                #[cfg(feature = "backend-wgpu")]
                compositor_frame: Default::default(),
                #[cfg(feature = "backend-wgpu")]
                surface_dirty: false,
                #[cfg(feature = "backend-cpu")]
                cpu: None,
                a11y: Accessibility::default(),
                a11y_sampled_at: None,
                semantic_flush: false, texture_revision: 0,
                #[cfg(feature = "backend-cpu")]
                sim_frame_at: None,
                modifiers: NativeModifiers::default(), cursor: None, lock: LockOwner::None,
                cursor_outside: false, trackpad: TrackpadHandoff::default(),
                #[cfg(target_os = "windows")]
                fractional_wheel: super::input::FractionalWheelTail::default(),
                caret_clock: CaretClock::new(Instant::now()), ime: ImeCache::default(),
                pane_placement: None, dock_mapping: None, dock_escape: false,
                ui_cursor: CursorIcon::Default,
                dock_cursor: None,
                lock_cursor_visible: true,
                scrub_mapping: None,
                scrub_press: None,
                continuous_grab: ContinuousGrab::new(),
                touches: TouchPositions::default(),
                files: FileDrag::default(),
                popup: None,
                in_tree_popups: InTreePopups::default(),
                frame: None, extracted: None, retiring: false, active: None, pending: None,
            }
        };
    }

    pub(super) fn show(
        &mut self,
        surface: Option<SurfaceId>,
        surfaces: &mut Surfaces,
        now: Instant,
    ) -> Option<SurfaceId> {
        if self.active == surface {
            if surface.is_none() {
                self.clear_accessibility();
            }
            return self.active;
        }
        let mut previous_ui = self.active_surface(surfaces).map(|(_, ui)| ui);
        self.in_tree_popups.close_all(previous_ui.as_deref_mut());
        if let Some(ui) = previous_ui {
            self.ime.discard_retired_preedit(ui);
            self.caret_clock.tick(ui, now);
        } else {
            self.caret_clock = CaretClock::new(now);
        }
        self.invalidate_ime_session();
        self.a11y.reset();
        self.a11y_sampled_at = None;
        if self.dock_mapping.is_none() {
            self.touches.clear();
            self.files = FileDrag::default();
            let _ = self.trackpad.retire(now);
        }
        self.pane_placement = None;
        self.set_lock(LockOwner::None);
        let previous = std::mem::replace(&mut self.active, surface);
        self.semantic_flush = false;
        if surface.is_none() {
            self.clear_accessibility();
        }
        previous
    }

    fn clear_accessibility(&mut self) {
        self.a11y
            .clear_window_if_active(|update| self.accesskit.update_if_active(update));
    }

    pub(super) fn set_accessibility_active(&mut self, active: bool) {
        self.a11y.set_active(active);
        self.a11y_sampled_at = None;
    }

    pub(super) fn publish_accessibility(
        &mut self,
        active: Option<(SurfaceId, &mut HostedSurface)>,
        app: &mut impl HostApp,
        text: &mut fret_core::text::TextLayoutCache,
        now: Instant,
    ) -> Option<Instant> {
        publish_accessibility(
            &mut self.a11y,
            active,
            self.coordinates,
            (text, app),
            &mut self.a11y_sampled_at,
            now,
            |update| self.accesskit.update_if_active(update),
        )
    }

    pub(super) fn active_surface<'a>(
        &self,
        surfaces: &'a mut Surfaces,
    ) -> Option<(SurfaceId, &'a mut HostedSurface)> {
        let surface = self.active?;
        Some((surface, &mut surfaces.get_mut(&surface)?.0))
    }

    pub(super) fn set_modifiers(&mut self, modifiers: NativeModifiers, surfaces: &mut Surfaces) {
        self.modifiers = modifiers;
        if let Some((_, ui)) = self.active_surface(surfaces) {
            ui.tree.set_input_modifiers(input_modifiers(modifiers));
        }
    }

    pub(super) fn frame_input(&self, ui: &HostedSurface, dt: f32) -> SurfaceFrameInput {
        if let Some(pane) = self.pane_placement {
            return self.pane_input(pane, ui, dt, 0, self.input_mapping());
        }
        let mapping = self.coordinates.mapping_with_safe_area(self.safe_area);
        let mut input = frame_input(ui.root, mapping.render_surface(), dt).with_mapping(mapping);
        input.viewport.root_font_size = self.root_font_size;
        if self.popup.is_some() {
            input.root_sizing = fret_core::layout::RootSizing::Pane;
        }
        input
    }

    pub(super) fn pane_input(
        &self,
        pane: fret_dockspace::PanePlacement,
        ui: &HostedSurface,
        dt: f32,
        epoch: u64,
        mapping: SurfaceMapping,
    ) -> SurfaceFrameInput {
        let scale = mapping.scale();
        let size = [
            pane.layout_bounds.width * scale,
            pane.layout_bounds.height * scale,
        ];
        let local = SurfaceMapping::new(
            size,
            fret_render::Rect::new(0.0, 0.0, size[0], size[1]),
            mapping.dpi(),
            scale,
            [0.0; 4],
        );
        let mut input = pane
            .frame_input(ui.root, local.render_surface(), dt, epoch)
            .with_mapping(local);
        input.viewport.root_font_size = self.root_font_size;
        input
    }

    pub(super) fn sync_surface_environment(
        &mut self,
        surface: SurfaceId,
        ui: &mut HostedSurface,
        app: &mut impl super::HostApp,
        input: &mut SurfaceFrameInput,
    ) {
        self.safe_area = self
            .environment
            .sync(surface, ui, app, input, self.coordinates);
        self.root_font_size = input.viewport.root_font_size;
    }

    pub(super) fn point(&self, cursor: PhysicalPosition<f64>) -> Option<[f32; 2]> {
        self.input_mapping()
            .hit_point([cursor.x as f32, cursor.y as f32])
    }

    pub(super) fn input_mapping(&self) -> SurfaceMapping {
        self.dock_mapping
            .unwrap_or_else(|| self.coordinates.mapping())
    }

    pub(super) fn request_redraw(&self) {
        self.window.redraw();
    }

    pub(super) fn redraw_before(&self, now: Instant, deadline: Option<Instant>) -> Option<Instant> {
        self.window.redraw_before(now, deadline)
    }

    pub(super) fn has_focus(&self) -> bool {
        self.focused
    }

    pub(super) fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }

    pub(super) fn activate(&self) {
        self.window.activate();
    }

    pub(super) fn set_ui_cursor(&mut self, icon: CursorIcon) -> bool {
        if self.ui_cursor == icon {
            return false;
        }
        let previous = self.effective_cursor();
        self.ui_cursor = icon;
        self.sync_cursor(previous);
        true
    }

    pub(super) fn apply_input_effects(
        &mut self,
        tree: &fret_core::UiTree,
        cursor: CursorIcon,
        changed: bool,
    ) {
        for effect in HostSessionDriver::input_effects(tree, self.ui_cursor, cursor, changed) {
            self.apply_platform_effect(effect);
        }
    }

    fn apply_platform_effect(&mut self, effect: PlatformEffect) {
        match effect {
            PlatformEffect::SetCursor(cursor) => {
                self.set_ui_cursor(cursor);
            }
            PlatformEffect::SetImeCursorArea(area) => {
                self.window.ime_update(ime::ImeUpdate::CursorArea(area));
            }
            PlatformEffect::ReleasePointerCapture => {
                self.set_lock(LockOwner::None);
            }
            PlatformEffect::RequestRedraw => self.request_redraw(),
            _ => {}
        }
    }

    pub(super) fn set_dock_cursor(&mut self, icon: Option<CursorIcon>) {
        let previous = self.effective_cursor();
        self.dock_cursor = icon;
        self.sync_cursor(previous);
    }

    fn effective_cursor(&self) -> CursorIcon {
        self.dock_cursor.unwrap_or(self.ui_cursor)
    }

    fn sync_cursor(&self, previous: CursorIcon) {
        let icon = self.effective_cursor();
        if previous == icon {
            return;
        }
        self.window.cursor(icon);
        self.window
            .cursor_visible(self.lock_cursor_visible && icon != CursorIcon::None);
    }

    pub(super) fn reveal_on_present(&mut self) {
        if !self.revealed {
            self.revealed = true;
            if self.window.is_visible() != Some(true) {
                self.window.set_visible(true);
            }
        }
    }

    #[cfg(feature = "backend-wgpu")]
    pub(super) fn publish_compositor_layers(
        &mut self,
        id: HostWindowId,
        app: &mut impl super::HostApp,
    ) {
        self.compositor_frame
            .publish(|placements| app.compositor_layers(id, &self.window, placements));
    }

    #[cfg(feature = "backend-wgpu")]
    pub(super) fn clear_compositor_layers(
        &mut self,
        id: HostWindowId,
        app: &mut impl super::HostApp,
    ) {
        self.compositor_frame.placements.clear();
        self.publish_compositor_layers(id, app);
    }

    pub(super) fn pointer_lock(
        &mut self,
        request: bool,
        hide_cursor: bool,
        fallback: PointerCaptureFallback,
    ) -> bool {
        if !matches!(self.lock, LockOwner::None | LockOwner::FretWidget) {
            return !request;
        }
        if !request {
            self.set_lock(LockOwner::None);
            return true;
        }
        if self.scrub_mapping.is_some() && self.lock == LockOwner::None {
            return true;
        }
        if self.set_lock_with_cursor(LockOwner::FretWidget, hide_cursor) {
            return true;
        }
        if fallback == PointerCaptureFallback::Retain {
            self.scrub_mapping = Some(self.input_mapping());
            return true;
        }
        false
    }

    pub(super) fn set_lock(&mut self, owner: LockOwner) -> bool {
        self.set_lock_with_cursor(owner, true)
    }

    pub(super) fn release_on_blur(&mut self, now: Instant) {
        self.touches.clear();
        let _ = self.trackpad.retire(now);
        self.files.leave();
        for effect in HostSessionDriver::platform_effects(None, None, false, true) {
            self.apply_platform_effect(effect);
        }
        self.invalidate_ime_session();
    }

    fn set_lock_with_cursor(&mut self, owner: LockOwner, hide_widget_cursor: bool) -> bool {
        let cursor = self.effective_cursor();
        if owner == LockOwner::None {
            self.scrub_mapping = None;
            self.scrub_press = None;
            self.lock_cursor_visible = true;
            if self.continuous_grab.is_active() {
                if let Some(restored) = self.continuous_grab.end(
                    |mode| self.window.grab(mode),
                    |pos| {
                        self.window
                            .warp_cursor(PhysicalPosition::new(pos[0], pos[1]))
                    },
                ) {
                    self.cursor = Some(PhysicalPosition::new(restored[0], restored[1]));
                }
                self.lock = LockOwner::None;
                self.window.cursor_visible(cursor != CursorIcon::None);
                return true;
            }
            return self
                .window
                .release_pointer_capture(&mut self.lock, cursor != CursorIcon::None);
        }
        if owner == LockOwner::FretWidget && self.lock == LockOwner::None {
            let mode = self.continuous_grab.begin(
                self.cursor.map(|pos| [pos.x, pos.y]),
                self.coordinates.pixels.map(f64::from),
                |mode| self.window.grab(mode),
                |pos| {
                    self.window
                        .warp_cursor(PhysicalPosition::new(pos[0], pos[1]))
                },
            );
            if mode != ContinuousGrabMode::Inactive {
                let visible = !hide_widget_cursor;
                self.lock = LockOwner::FretWidget;
                self.lock_cursor_visible = visible;
                self.window
                    .cursor_visible(visible && cursor != CursorIcon::None);
                if self.scrub_mapping.is_none() {
                    self.scrub_mapping = Some(self.input_mapping());
                }
                return true;
            }
            return false;
        }
        let applied = apply_cursor_lock(
            &mut self.lock,
            owner,
            hide_widget_cursor,
            |mode| self.window.grab(mode),
            |visible| {
                self.lock_cursor_visible = visible;
                self.window
                    .cursor_visible(visible && cursor != CursorIcon::None);
            },
        );
        if owner == LockOwner::FretWidget && applied && self.scrub_mapping.is_none() {
            self.scrub_mapping = Some(self.input_mapping());
        }
        applied
    }
}

pub(super) fn publish_accessibility(
    bridge: &mut Accessibility,
    active: Option<(SurfaceId, &mut HostedSurface)>,
    coordinates: SurfaceCoordinates,
    (text, app): (&mut fret_core::text::TextLayoutCache, &mut impl HostApp),
    sampled_at: &mut Option<Instant>,
    now: Instant,
    deliver: impl FnMut(&mut dyn FnMut() -> accesskit::TreeUpdate),
) -> Option<Instant> {
    let Some((surface, ui)) = active else {
        *sampled_at = None;
        bridge.clear_window_if_active(deliver);
        return None;
    };
    if !bridge.is_active() {
        return None;
    }
    app.publish_virtual_viewports(surface, ui, bridge);
    let target = GraftTarget {
        tree_id: ui.tree_id,
        scale: coordinates.scale(),
    };
    let frame = sample_accessibility_scroll(ui, sampled_at, now);
    bridge.update_if_active_with_scroll(&ui.tree, ui.root, text, target, frame, deliver);
    // A due update is left pending if the adapter declined its factory. Retry at its next event.
    bridge
        .next_scroll_update_after()
        .filter(|dt| !dt.is_zero())
        .map(|dt| now + dt)
}

pub(super) type Windows = HashMap<HostWindowId, NativeWindow>;
pub(super) fn live_window(windows: &mut Windows, id: HostWindowId) -> Option<&mut NativeWindow> {
    windows.get_mut(&id).filter(|window| !window.retiring)
}
