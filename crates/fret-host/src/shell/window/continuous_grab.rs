//! Degradable continuous pointer grab for infinite numeric scrubbing.
//!
//! Prefers native `CursorGrabMode::Locked` with raw `DeviceEvent::PointerMotion`
//! displacement. When native lock is unavailable, degrades cleanly to cursor
//! warping via `set_cursor_position` with warp-echo suppression so displacement
//! always comes from exactly one source, and restores the original cursor
//! position on release, Escape cancel, or window blur.

use super::window_seam::CursorGrab;

const DEFAULT_EDGE_MARGIN: f64 = 32.0;
const WARP_ECHO_TOLERANCE_PX: f64 = 1.5;

/// Active acquisition strategy for a continuous widget scrub.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ContinuousGrabMode {
    #[default]
    Inactive,
    /// Native pointer lock succeeded; raw `DeviceEvent::PointerMotion` is the sole displacement source.
    Locked,
    /// Native pointer lock failed; cursor warps back to `anchor` near surface edges and
    /// `CursorMoved` deltas (minus suppressed warp echoes) are the sole displacement source.
    Warp {
        anchor: [f64; 2],
        pending_warp: Option<[f64; 2]>,
    },
    /// Native lock and warp both failed; pointer is confined within the window.
    Confined,
}

/// Host-side state machine for infinite scrub cursor grab and restoration.
#[derive(Debug, Clone, Copy, Default)]
pub struct ContinuousGrab {
    mode: ContinuousGrabMode,
    origin: Option<[f64; 2]>,
    last_cursor: Option<[f64; 2]>,
    bounds: [f64; 2],
    margin: f64,
}

impl ContinuousGrab {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mode(&self) -> ContinuousGrabMode {
        self.mode
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.mode, ContinuousGrabMode::Inactive)
    }

    /// Returns true only when `DeviceEvent::PointerMotion` should supply scrub deltas.
    pub fn uses_device_motion(&self) -> bool {
        matches!(self.mode, ContinuousGrabMode::Locked)
    }

    /// Returns true when cursor warping owns scrub deltas.
    pub fn is_warp(&self) -> bool {
        matches!(self.mode, ContinuousGrabMode::Warp { .. })
    }

    pub(crate) fn uses_cursor_motion(&self) -> bool {
        matches!(
            self.mode,
            ContinuousGrabMode::Warp { .. } | ContinuousGrabMode::Confined
        )
    }

    /// Captured physical cursor origin to restore on release, Escape, or blur.
    pub fn origin(&self) -> Option<[f64; 2]> {
        self.origin
    }

    /// Enters continuous grab: tries `Locked`, degrades to `Warp` via `set_cursor_pos`,
    /// then falls back to `Confined`.
    pub fn begin(
        &mut self,
        origin: Option<[f64; 2]>,
        bounds: [f64; 2],
        mut grab: impl FnMut(CursorGrab) -> bool,
        mut set_cursor_pos: impl FnMut([f64; 2]) -> bool,
    ) -> ContinuousGrabMode {
        let valid_origin = origin.filter(|pos| pos.iter().all(|v| v.is_finite()));
        self.origin = valid_origin;
        self.last_cursor = valid_origin;
        self.bounds = [bounds[0].max(0.0), bounds[1].max(0.0)];
        self.margin = compute_margin(self.bounds);

        if grab(CursorGrab::Lock) {
            self.mode = ContinuousGrabMode::Locked;
            return self.mode;
        }

        let confined = grab(CursorGrab::Confine);
        if let Some(anchor) = safe_anchor(self.bounds)
            && set_cursor_pos(anchor)
        {
            if self.last_cursor.is_none() {
                self.last_cursor = Some(anchor);
            }
            self.mode = ContinuousGrabMode::Warp {
                anchor,
                pending_warp: Some(anchor),
            };
            return self.mode;
        }

        if confined {
            self.mode = ContinuousGrabMode::Confined;
        } else {
            self.mode = ContinuousGrabMode::Inactive;
            self.origin = None;
            self.last_cursor = None;
        }
        self.mode
    }

    /// Updates surface physical bounds when resized mid-scrub.
    pub fn update_bounds(&mut self, bounds: [f64; 2]) {
        self.bounds = [bounds[0].max(0.0), bounds[1].max(0.0)];
        self.margin = compute_margin(self.bounds);
        if let ContinuousGrabMode::Warp { anchor, .. } = &mut self.mode
            && let Some(next_anchor) = safe_anchor(self.bounds)
        {
            *anchor = next_anchor;
        }
    }

    /// Filters raw `DeviceEvent::PointerMotion`. Only emits displacement in `Locked` mode so
    /// `Warp` mode never double-counts motion from both device and window events.
    pub fn on_device_motion(&self, delta: [f64; 2]) -> Option<[f64; 2]> {
        if !matches!(self.mode, ContinuousGrabMode::Locked) {
            return None;
        }
        delta.iter().all(|v| v.is_finite()).then_some(delta)
    }

    /// Processes a physical `CursorMoved` sample in `Warp` or `Confined` mode.
    ///
    /// Suppresses synthetic warp echoes, computes the incremental physical delta,
    /// and re-centers the cursor when approaching a surface edge in `Warp` mode.
    pub fn on_cursor_moved(
        &mut self,
        position: [f64; 2],
        mut set_cursor_pos: impl FnMut([f64; 2]) -> bool,
    ) -> Option<[f64; 2]> {
        if !position.iter().all(|v| v.is_finite()) {
            return None;
        }
        if self.mode == ContinuousGrabMode::Confined {
            let previous = self.last_cursor.replace(position)?;
            let delta = [position[0] - previous[0], position[1] - previous[1]];
            return (delta != [0.0; 2] && delta.iter().all(|axis| axis.is_finite()))
                .then_some(delta);
        }
        let ContinuousGrabMode::Warp {
            anchor,
            pending_warp,
        } = &mut self.mode
        else {
            return None;
        };

        if let Some(expected) = *pending_warp {
            if (position[0] - expected[0]).abs() <= WARP_ECHO_TOLERANCE_PX
                && (position[1] - expected[1]).abs() <= WARP_ECHO_TOLERANCE_PX
            {
                *pending_warp = None;
                self.last_cursor = Some(position);
                return None;
            }
            // Distinguish an in-flight pre-warp move (still near the pre-warp cursor)
            // from a post-warp move whose exact echo was coalesced with subsequent motion.
            if let Some(previous) = self.last_cursor
                && dist_sq(position, previous) < dist_sq(position, expected)
            {
                self.last_cursor = Some(position);
                let delta = [position[0] - previous[0], position[1] - previous[1]];
                return ((delta[0] != 0.0) || (delta[1] != 0.0)).then_some(delta);
            }
            *pending_warp = None;
            self.last_cursor = Some(position);
            let delta = [position[0] - expected[0], position[1] - expected[1]];
            if near_edge(position, self.bounds, self.margin) && set_cursor_pos(*anchor) {
                *pending_warp = Some(*anchor);
            }
            return ((delta[0] != 0.0) || (delta[1] != 0.0)).then_some(delta);
        }

        let previous = self.last_cursor.replace(position).unwrap_or(*anchor);
        let delta = [position[0] - previous[0], position[1] - previous[1]];

        if near_edge(position, self.bounds, self.margin) && set_cursor_pos(*anchor) {
            *pending_warp = Some(*anchor);
        }

        ((delta[0] != 0.0) || (delta[1] != 0.0)).then_some(delta)
    }

    /// Releases the grab and restores the cursor to the captured press origin.
    pub fn end(
        &mut self,
        mut grab: impl FnMut(CursorGrab) -> bool,
        mut set_cursor_pos: impl FnMut([f64; 2]) -> bool,
    ) -> Option<[f64; 2]> {
        let was_active = self.is_active();
        let origin = self.origin.take();
        self.mode = ContinuousGrabMode::Inactive;
        self.last_cursor = None;
        if was_active {
            let _ = grab(CursorGrab::Release);
            if let Some(origin) = origin {
                let _ = set_cursor_pos(origin);
                return Some(origin);
            }
        }
        None
    }
}

fn compute_margin(bounds: [f64; 2]) -> f64 {
    let min_dim = bounds[0].min(bounds[1]);
    if min_dim <= 4.0 {
        0.0
    } else {
        DEFAULT_EDGE_MARGIN.min(min_dim * 0.25)
    }
}

fn safe_anchor(bounds: [f64; 2]) -> Option<[f64; 2]> {
    (bounds[0].is_finite() && bounds[1].is_finite() && bounds[0] >= 4.0 && bounds[1] >= 4.0)
        .then_some([(bounds[0] * 0.5).round(), (bounds[1] * 0.5).round()])
}

fn dist_sq(a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    dx * dx + dy * dy
}

fn near_edge(pos: [f64; 2], bounds: [f64; 2], margin: f64) -> bool {
    if bounds[0] <= 0.0 || bounds[1] <= 0.0 || margin <= 0.0 {
        return false;
    }
    pos[0] <= margin
        || pos[0] >= bounds[0] - margin
        || pos[1] <= margin
        || pos[1] >= bounds[1] - margin
}
