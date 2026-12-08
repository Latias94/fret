use std::time::{Duration, Instant};

use fret_core::{CursorIcon, LockOwner, SurfaceMapping, UiScalePolicy, UiScaleSnap, layout::Edges};
use fret_render::UiSurface;
use winit::{
    dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize},
    event_loop::{ActiveEventLoop, ControlFlow},
    window::{
        CursorGrabMode, ImeCapabilities, ImeEnableRequest, ImeRequest, ImeRequestData,
        ImeRequestError, ImeSurroundingText, Window,
    },
};

use super::super::HostedSurface;
use super::ime::ImeUpdate;
use super::native_drop::{FileDrag, winit_file_drag};
use super::pointer::PlatformPointer;
use crate::records;

#[cfg(test)]
#[path = "../../../tests/support/window_seam.rs"]
pub(super) mod tests;

// Winit's constructor accepts lengths strictly below its advertised limit.
pub(super) const IME_SURROUNDING_MAX_BYTES: usize = ImeSurroundingText::MAX_TEXT_BYTES - 1;

/// The native input and window operations required by a hosted surface.
pub(in crate::session) trait PlatformWindowSeam {
    type Event;
    type EventLoop: ?Sized;

    fn coordinates(&self, zoom: f64) -> SurfaceCoordinates;
    fn pointer_event(&self, event: &Self::Event) -> Option<PlatformPointer>;
    fn file_drag_event(
        &self,
        events: &Self::EventLoop,
        drag: &mut FileDrag,
        event: Self::Event,
        enabled: bool,
    );
    fn redraw(&self);
    fn focused(&self) -> bool;
    fn activate(&self);
    fn cursor(&self, icon: CursorIcon);
    fn grab(&self, mode: CursorGrab) -> bool;
    fn cursor_visible(&self, visible: bool);
    fn warp_cursor(&self, _position: PhysicalPosition<f64>) -> bool {
        false
    }
    fn supports_surrounding_text(&self) -> bool;
    fn ime_update(&self, update: ImeUpdate) -> bool;

    fn release_pointer_capture(&self, owner: &mut LockOwner, show_cursor: bool) -> bool {
        let released = apply_cursor_lock(
            owner,
            LockOwner::None,
            true,
            |mode| self.grab(mode),
            |visible| self.cursor_visible(visible && show_cursor),
        );
        if !released {
            self.cursor_visible(true);
        }
        released
    }

    fn redraw_before(&self, now: Instant, deadline: Option<Instant>) -> Option<Instant> {
        if deadline.is_some_and(|deadline| deadline <= now) {
            self.redraw();
            None
        } else {
            deadline
        }
    }
}

impl PlatformWindowSeam for dyn Window + '_ {
    type Event = winit::event::WindowEvent;
    type EventLoop = dyn ActiveEventLoop;

    fn coordinates(&self, zoom: f64) -> SurfaceCoordinates {
        let size = self.surface_size();
        SurfaceCoordinates::new([size.width, size.height], self.scale_factor(), zoom)
    }

    fn pointer_event(&self, event: &Self::Event) -> Option<PlatformPointer> {
        PlatformPointer::from_winit(event)
    }

    fn file_drag_event(
        &self,
        events: &Self::EventLoop,
        drag: &mut FileDrag,
        event: Self::Event,
        enabled: bool,
    ) {
        winit_file_drag(events, drag, event, enabled);
    }

    fn redraw(&self) {
        self.request_redraw();
    }

    fn focused(&self) -> bool {
        self.has_focus()
    }

    fn activate(&self) {
        self.focus_window();
    }

    fn cursor(&self, icon: CursorIcon) {
        if let Some(icon) = super::super::input::cursor_icon(icon) {
            self.set_cursor(icon.into());
        }
    }

    fn grab(&self, mode: CursorGrab) -> bool {
        self.set_cursor_grab(match mode {
            CursorGrab::Release => CursorGrabMode::None,
            CursorGrab::Lock => CursorGrabMode::Locked,
            CursorGrab::Confine => CursorGrabMode::Confined,
        })
        .is_ok()
    }

    fn cursor_visible(&self, visible: bool) {
        self.set_cursor_visible(visible);
    }

    fn warp_cursor(&self, position: PhysicalPosition<f64>) -> bool {
        self.set_cursor_position(position.into()).is_ok()
    }

    fn supports_surrounding_text(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
            matches!(
                self.window_handle().map(|handle| handle.as_raw()),
                Ok(RawWindowHandle::Wayland(_))
            )
        }
        #[cfg(not(target_os = "linux"))]
        false
    }

    fn ime_update(&self, update: ImeUpdate) -> bool {
        let area = |[x, y, width, height]: [f64; 4]| {
            ImeRequestData::default().with_cursor_area(
                LogicalPosition::new(x, y).into(),
                LogicalSize::new(width, height).into(),
            )
        };
        let request = match update {
            ImeUpdate::Enable(rect) => {
                let mut caps = ImeCapabilities::new().with_cursor_area();
                let mut data = area(rect);
                if self.supports_surrounding_text() {
                    caps = caps.with_surrounding_text();
                    let Ok(empty) = ImeSurroundingText::new(String::new(), 0, 0) else {
                        return false;
                    };
                    data = data.with_surrounding_text(empty);
                }
                let Some(enable) = ImeEnableRequest::new(caps, data) else {
                    return false;
                };
                match self.request_ime_update(ImeRequest::Enable(enable)) {
                    Err(ImeRequestError::AlreadyEnabled) => ImeRequest::Update(area(rect)),
                    result => return result.is_ok(),
                }
            }
            ImeUpdate::Disable => ImeRequest::Disable,
            ImeUpdate::CursorArea(rect) => ImeRequest::Update(area(rect)),
            ImeUpdate::Surrounding {
                text,
                cursor,
                anchor,
            } => {
                let Ok(surrounding) = ImeSurroundingText::new(text, cursor, anchor) else {
                    return false;
                };
                ImeRequest::Update(ImeRequestData::default().with_surrounding_text(surrounding))
            }
        };
        self.request_ime_update(request).is_ok()
    }
}

#[cfg(not(target_os = "windows"))]
pub(in crate::session) fn surface_origin(window: &dyn Window) -> Option<PhysicalPosition<i32>> {
    let outer = window.outer_position().ok()?;
    let offset = window.surface_position();
    Some(PhysicalPosition::new(
        outer.x.saturating_add(offset.x),
        outer.y.saturating_add(offset.y),
    ))
}

#[cfg(target_os = "windows")]
pub(in crate::session) fn surface_origin(window: &dyn Window) -> Option<PhysicalPosition<i32>> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winsafe::{EnumThreadWindows, GetCurrentThreadId, POINT};

    let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    // Winit beta.4 returns the GetClientRect origin, which omits the title bar and frame.
    let mut origin = None;
    let _ = EnumThreadWindows(GetCurrentThreadId(), |hwnd| {
        if hwnd.ptr() as isize != handle.hwnd.get() {
            return true;
        }
        origin = hwnd
            .ClientToScreen(POINT::default())
            .ok()
            .map(|point| PhysicalPosition::new(point.x, point.y));
        false
    });
    origin
}

pub(in crate::session) fn wait_until(
    event_loop: &dyn ActiveEventLoop,
    now: Instant,
    deadline: Option<Instant>,
) {
    event_loop.set_control_flow(match deadline {
        Some(deadline) => ControlFlow::WaitUntil(deadline.max(now)),
        None => ControlFlow::Wait,
    });
}

records! {
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct SurfaceCoordinates {
        pub pixels: [u32; 2], dpi: f64, zoom: f64, policy: UiScalePolicy, snap: UiScaleSnap,
    }
    impl SurfaceCoordinates {
        /// Normalizes unusable scale components to 1.0.
        pub fn new(pixels: [u32; 2], dpi: f64, zoom: f64) -> Self {
            let fallback = |value| if valid_scale(value) { value } else { 1.0 };
            let (dpi, zoom) = (fallback(dpi), fallback(zoom));
            let (dpi, zoom) = if valid_scale(dpi * zoom) { (dpi, zoom) } else { (1.0, 1.0) };
            Self { pixels, dpi, zoom, policy: UiScalePolicy::NativeDpi, snap: UiScaleSnap::Continuous }
        }
        pub fn scale(self) -> f64 { f64::from(self.mapping().scale()) }
        pub fn dpi(self) -> f64 { self.dpi }
        pub fn zoom(self) -> f64 { self.zoom }
        pub(in crate::session) fn set_zoom(&mut self, zoom: f64) { *self = Self::new(self.pixels, self.dpi, zoom).with_policy(self.policy, self.snap); }
        #[must_use]
        pub fn with_policy(mut self, policy: UiScalePolicy, snap: UiScaleSnap) -> Self { self.policy = policy; self.snap = snap; self }
        pub fn logical(self, xy: [f64; 2]) -> [f32; 2] { self.mapping().logical_point(xy.map(|p| p as f32)) }
        pub fn logical_delta(self, xy: [f64; 2]) -> [f32; 2] { xy.map(|p| (p / self.scale()) as f32) }
        pub fn surface(self) -> UiSurface { self.mapping().render_surface() }
        pub fn mapping(self) -> SurfaceMapping { self.mapping_with_safe_area(Edges::default()) }
        pub(in crate::session) fn mapping_with_safe_area(self, safe_area: Edges<f32>) -> SurfaceMapping {
            self.policy.resolve(self.pixels.map(|px| px as f32), self.dpi as f32, self.zoom as f32, self.snap,
                safe_area.map(|edge| edge * self.dpi as f32))
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::session) enum PointerCaptureFallback {
    Cancel,
    Retain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorGrab {
    Release,
    Lock,
    Confine,
}

pub(in crate::session) fn apply_cursor_lock(
    current: &mut LockOwner,
    owner: LockOwner,
    hide_widget_cursor: bool,
    mut grab: impl FnMut(CursorGrab) -> bool,
    set_visible: impl FnOnce(bool),
) -> bool {
    let visible = match owner {
        LockOwner::None => true,
        LockOwner::FretWidget => !hide_widget_cursor,
        LockOwner::EngineFpsLook | LockOwner::EngineCameraOrbit => false,
    };
    if owner == *current {
        if owner == LockOwner::FretWidget {
            set_visible(visible);
        }
        return true;
    }
    if *current != LockOwner::None && owner != LockOwner::None {
        return false;
    }
    let grabbed = if owner == LockOwner::None {
        grab(CursorGrab::Release)
    } else {
        grab(CursorGrab::Lock) || grab(CursorGrab::Confine)
    };
    if grabbed || owner == LockOwner::None {
        set_visible(visible);
        *current = owner;
    }
    grabbed
}

#[test]
fn failed_native_cursor_release_still_clears_ownership_and_reveals_the_cursor() {
    let mut owner = LockOwner::FretWidget;
    let mut visible = false;
    let mut grab_modes = Vec::new();
    assert!(!apply_cursor_lock(
        &mut owner,
        LockOwner::None,
        true,
        |mode| {
            grab_modes.push(mode);
            false
        },
        |show| visible = show,
    ));
    assert_eq!(grab_modes, [CursorGrab::Release]);
    assert_eq!(owner, LockOwner::None);
    assert!(visible);
}
impl SurfaceCoordinates {
    /// Updates the DPI while retaining the last physical extent until a resize event.
    /// Returns a clamped physical size when the estimated platform proposal exceeds `limit`.
    pub fn change_dpi(
        &mut self,
        dpi: f64,
        size: PhysicalSize<u32>,
        limit: Option<u32>,
    ) -> Option<PhysicalSize<u32>> {
        let previous_dpi = self.dpi;
        *self = Self::new(self.pixels, dpi, self.zoom).with_policy(self.policy, self.snap);
        let limit = limit?;
        if self.dpi == previous_dpi || size.width == 0 || size.height == 0 {
            return None;
        }
        let proposed = size.to_logical::<f64>(previous_dpi).to_physical(self.dpi);
        oversized_proposal(proposed, limit)
    }
}

pub(super) fn oversized_proposal(size: PhysicalSize<u32>, limit: u32) -> Option<PhysicalSize<u32>> {
    let [width, height] = clamped_pixels(size, limit);
    (size.width != 0 && size.height != 0 && (width != size.width || height != size.height))
        .then_some(PhysicalSize::new(width.max(1), height.max(1)))
}

fn valid_scale(value: f64) -> bool {
    let scale = value as f32;
    scale > 0.0 && scale.is_finite() && (f64::from(u32::MAX) / value) < f64::from(f32::MAX)
}

pub(super) fn clamped_pixels(size: PhysicalSize<u32>, limit: u32) -> [u32; 2] {
    [size.width.min(limit), size.height.min(limit)]
}

pub(in crate::session) struct CaretClock(Instant);

impl CaretClock {
    pub(super) fn new(now: Instant) -> Self {
        Self(now)
    }

    pub(in crate::session) fn tick(&mut self, ui: &mut HostedSurface, now: Instant) -> bool {
        let previous = std::mem::replace(&mut self.0, now);
        if ui.tree.has_pending_touch_highlight() {
            ui.tree.sample_frame_time(ui.control_clock_ns(now));
        }
        ui.tree
            .tick_caret(now.duration_since(previous).as_secs_f32())
    }

    pub(in crate::session) fn tick_for_wait(
        &mut self,
        ui: &mut HostedSurface,
        now: Instant,
    ) -> (bool, Option<Instant>) {
        let changed = self.tick(ui, now);
        let deadline = ui
            .tree
            .caret_redraw_after(ui.root)
            .map(|seconds| now + Duration::from_secs_f32(seconds));
        (changed, deadline)
    }
}
