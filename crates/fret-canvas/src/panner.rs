//! Pane-local input ownership and double-precision viewport math.

use fret_core::{InputDeviceId, KeyCode, PointerButton, PointerId};
use fret_render::Rect;

use super::geometry::{Wide, offset, rect_axis, sub};

/// Maximum number of visible grid lines across both axes.
pub const MAX_GRID_LINES: usize = 512;
const MAJOR_EVERY: f64 = 5.0;
const MINOR_PIXELS: f64 = 24.0;

/// Coordinate that varies across parallel grid lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridAxis {
    /// Vertical lines spaced along X.
    X,
    /// Horizontal lines spaced along Y.
    Y,
}

/// A visible grid line with its label for axis rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct GridTick {
    /// Coordinate axis of this line.
    pub axis: GridAxis,
    /// Coordinate in the data space.
    pub data: f64,
    /// Position along the corresponding screen axis in logical pixels.
    pub screen: f64,
    /// Major ticks have labels. Minor ticks have an empty label.
    pub label: String,
    /// Whether to use the major-line style and label.
    pub major: bool,
}

/// Position and weight of a grid line, without a formatted label.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridLine {
    /// Coordinate axis of this line.
    pub axis: GridAxis,
    /// Coordinate in the data space.
    pub data: f64,
    /// Position along the corresponding screen axis in logical pixels.
    pub screen: f64,
    /// Whether to use the major-line style.
    pub major: bool,
}

/// Visible grid and its spacing at the current zoom.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewGrid {
    /// Spacing of adjacent lines in data units.
    pub minor_step: f64,
    /// Infinite when the major spacing exceeds the representable data range.
    pub major_step: f64,
    /// Lines intersecting the pane, with formatted major values.
    pub ticks: Vec<GridTick>,
}

#[derive(Debug, Clone, Copy)]
struct PanCapture {
    contact: (InputDeviceId, PointerId),
    button: PointerButton,
    start: [f64; 2],
    center: [f64; 2],
}

/// Uniform zoom in logical pixels per data unit, with positive Y down in both spaces.
#[derive(Debug)]
pub struct ViewPanner {
    pane: Rect,
    center: [f64; 2],
    zoom: f64,
    min_zoom: f64,
    max_zoom: f64,
    pan_bounds: Option<Rect>,
    capture: Option<PanCapture>,
}

impl ViewPanner {
    /// Creates a pane centered on the data origin at a zoom near one.
    /// The pane must have positive extent and zoom limits must be finite and ordered.
    pub fn new(pane: Rect, min_zoom: f64, max_zoom: f64) -> Option<Self> {
        if !valid_rect(pane)
            || pane.width == 0.0
            || pane.height == 0.0
            || !min_zoom.is_finite()
            || !max_zoom.is_finite()
            || min_zoom <= 0.0
            || max_zoom < min_zoom
        {
            return None;
        }
        let view = Self {
            pane,
            center: [0.0; 2],
            zoom: 1.0_f64.clamp(min_zoom, max_zoom),
            min_zoom,
            max_zoom,
            pan_bounds: None,
            capture: None,
        };
        view.valid_center(view.center, view.zoom).then_some(view)
    }

    /// Current factor from data units to logical pixels.
    pub fn zoom(&self) -> f64 {
        self.zoom
    }

    /// Current data coordinate at the pane center.
    pub fn center(&self) -> [f64; 2] {
        self.center
    }

    /// Changes the viewport while preserving zoom and center. Rejects changes during a pan.
    pub fn set_pane(&mut self, pane: Rect) -> bool {
        if self.capture.is_some() || !valid_rect(pane) || pane.width == 0.0 || pane.height == 0.0 {
            return false;
        }
        let old = std::mem::replace(&mut self.pane, pane);
        if !self.valid_center(self.center, self.zoom) {
            self.pane = old;
            return false;
        }
        true
    }

    /// Optional bounds on the data coordinate at the pane center.
    pub fn set_pan_bounds(&mut self, bounds: Option<Rect>) -> bool {
        if self.capture.is_some() || bounds.is_some_and(|rect| !valid_rect(rect)) {
            return false;
        }
        let old = std::mem::replace(&mut self.pan_bounds, bounds);
        if !self.set_view(self.center, self.zoom) {
            self.pan_bounds = old;
            return false;
        }
        true
    }

    /// Sets the center and zoom subject to current pan bounds and zoom limits.
    pub fn set_view(&mut self, center: [f64; 2], zoom: f64) -> bool {
        self.capture.is_none() && zoom.is_finite() && zoom > 0.0 && self.apply_view(center, zoom)
    }

    /// Converts a point in logical pixels to the viewport's data coordinates.
    pub fn screen_to_data(&self, point: [f64; 2]) -> [f64; 2] {
        let pane_center = rect_center(self.pane);
        std::array::from_fn(|axis| {
            self.center[axis] + (point[axis] - pane_center[axis]) / self.zoom
        })
    }

    /// Converts data coordinates to logical pixels in the pane's screen space.
    pub fn data_to_screen(&self, point: [f64; 2]) -> [f64; 2] {
        let pane_center = rect_center(self.pane);
        std::array::from_fn(|axis| {
            (point[axis] - self.center[axis]) * self.zoom + pane_center[axis]
        })
    }

    /// The pane in data coordinates, rounded outward to `Rect` precision for culling.
    /// An unrepresentable axis has an infinite extent and a clamped, finite origin.
    pub fn visible_data_rect(&self) -> Rect {
        let axis = |center: f64, size: f32| {
            let half = (f64::from(size) * 0.5) / self.zoom;
            let min = center - half;
            rect_axis(min, center + half).unwrap_or_else(|| {
                let mut start = min.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32;
                if f64::from(start) > min && start > f32::MIN {
                    start = start.next_down();
                }
                (start, f32::INFINITY)
            })
        };
        let (x, width) = axis(self.center[0], self.pane.width);
        let (y, height) = axis(self.center[1], self.pane.height);
        Rect::new(x, y, width, height)
    }

    /// Projects through an aspect-fit minimap. Points outside either rectangle extrapolate.
    pub fn data_to_minimap(point: [f64; 2], data_bounds: Rect, minimap: Rect) -> Option<[f64; 2]> {
        minimap_projection(point, data_bounds, minimap, false)
    }

    /// Inverse of [`Self::data_to_minimap`]. Letterbox coordinates also extrapolate.
    pub fn minimap_to_data(point: [f64; 2], data_bounds: Rect, minimap: Rect) -> Option<[f64; 2]> {
        minimap_projection(point, data_bounds, minimap, true)
    }

    /// True claims this press. Route only this pointer's motion and matching release to the pane
    /// until the capture ends. A captured drag continues through the pane edge.
    pub fn begin_pan(
        &mut self,
        pointer: PointerId,
        button: PointerButton,
        point: [f64; 2],
        space_held: bool,
    ) -> bool {
        self.begin_pan_for_device(InputDeviceId::DEFAULT, pointer, button, point, space_held)
    }

    /// Begins a pan owned by one physical device and pointer.
    pub fn begin_pan_for_device(
        &mut self,
        device: InputDeviceId,
        pointer: PointerId,
        button: PointerButton,
        point: [f64; 2],
        space_held: bool,
    ) -> bool {
        if self.capture.is_some()
            || !self.contains(point)
            || !(button == PointerButton::Middle || button == PointerButton::Primary && space_held)
        {
            return false;
        }
        self.capture = Some(PanCapture {
            contact: (device, pointer),
            button,
            start: point,
            center: self.center,
        });
        true
    }

    /// Pointer currently driving the pan gesture, if any.
    pub fn captured_pointer(&self) -> Option<PointerId> {
        self.captured_contact().map(|(_, pointer)| pointer)
    }

    /// Physical device and pointer currently driving the pan gesture, if any.
    pub fn captured_contact(&self) -> Option<(InputDeviceId, PointerId)> {
        self.capture.map(|capture| capture.contact)
    }

    /// Returns whether the motion belongs to the active capture, even at a pan limit.
    pub fn update_pan(&mut self, pointer: PointerId, point: [f64; 2]) -> bool {
        self.update_pan_for_device(InputDeviceId::DEFAULT, pointer, point)
    }

    /// Applies motion only from the device and pointer that own the pan.
    pub fn update_pan_for_device(
        &mut self,
        device: InputDeviceId,
        pointer: PointerId,
        point: [f64; 2],
    ) -> bool {
        let Some(capture) = self.capture_for(device, pointer) else {
            return false;
        };
        self.apply_pan(capture, point);
        true
    }

    fn apply_pan(&mut self, capture: PanCapture, point: [f64; 2]) {
        let center = std::array::from_fn(|axis| {
            capture.center[axis] - (point[axis] - capture.start[axis]) / self.zoom
        });
        self.apply_view(center, self.zoom);
    }

    /// Ends the pan if the given pointer and button own the capture.
    pub fn end_pan(&mut self, pointer: PointerId, button: PointerButton) -> bool {
        self.end_pan_for_device(InputDeviceId::DEFAULT, pointer, button)
    }

    /// Ends the pan only for the owning device, pointer, and button.
    pub fn end_pan_for_device(
        &mut self,
        device: InputDeviceId,
        pointer: PointerId,
        button: PointerButton,
    ) -> bool {
        self.take_pan(device, pointer, button).is_some()
    }

    /// Applies the final position of the owning pointer's matching release.
    pub fn finish_pan(
        &mut self,
        pointer: PointerId,
        button: PointerButton,
        point: [f64; 2],
    ) -> bool {
        self.finish_pan_for_device(InputDeviceId::DEFAULT, pointer, button, point)
    }

    /// Applies the final position only for the owning device, pointer, and button.
    pub fn finish_pan_for_device(
        &mut self,
        device: InputDeviceId,
        pointer: PointerId,
        button: PointerButton,
        point: [f64; 2],
    ) -> bool {
        let Some(capture) = self.take_pan(device, pointer, button) else {
            return false;
        };
        self.apply_pan(capture, point);
        true
    }

    fn capture_for(&self, device: InputDeviceId, pointer: PointerId) -> Option<PanCapture> {
        self.capture
            .filter(|capture| capture.contact == (device, pointer))
    }

    fn take_pan(
        &mut self,
        device: InputDeviceId,
        pointer: PointerId,
        button: PointerButton,
    ) -> Option<PanCapture> {
        self.capture
            .take_if(|capture| capture.contact == (device, pointer) && capture.button == button)
    }

    /// Escape or capture loss restores the center at press time.
    pub fn cancel_pan(&mut self, pointer: PointerId) -> bool {
        self.cancel_pan_for_device(InputDeviceId::DEFAULT, pointer)
    }

    /// Restores the press-time center only for the owning device and pointer.
    pub fn cancel_pan_for_device(&mut self, device: InputDeviceId, pointer: PointerId) -> bool {
        let Some(capture) = self.capture_for(device, pointer) else {
            return false;
        };
        self.center = capture.center;
        self.capture = None;
        true
    }

    /// Zooms about a cursor inside this pane. Pan bounds can constrain the anchored result.
    pub fn zoom_at(&mut self, cursor: [f64; 2], factor: f64) -> bool {
        if self.capture.is_some() || !self.contains(cursor) || !factor.is_finite() || factor <= 0.0
        {
            return false;
        }
        let zoom = (self.zoom * factor).clamp(self.min_zoom, self.max_zoom);
        if zoom == self.zoom {
            return true;
        }
        let anchor = self.screen_to_data(cursor);
        let pane_center = rect_center(self.pane);
        let center =
            std::array::from_fn(|axis| anchor[axis] - (cursor[axis] - pane_center[axis]) / zoom);
        self.apply_view(center, zoom)
    }

    /// Takes a wheel delta in logical pixels, positive for zooming in.
    pub fn zoom_wheel(&mut self, cursor: [f64; 2], delta: f64) -> bool {
        delta.is_finite() && self.zoom_at(cursor, (delta * 0.01).clamp(-700.0, 700.0).exp())
    }

    /// Takes the incremental magnification from a routed pinch event.
    pub fn zoom_pinch(&mut self, cursor: [f64; 2], magnification: f64) -> bool {
        self.zoom_at(cursor, 1.0 + magnification)
    }

    /// Fits nonempty bounds in the pane with padding per edge. A point centers at the current
    /// zoom. `None`, invalid bounds, or padding that leaves no content area leave the view intact.
    pub fn fit_to_bounds(&mut self, data_bounds: Option<Rect>, padding: f64) -> bool {
        let Some(bounds) = data_bounds.filter(|&rect| valid_rect(rect)) else {
            return false;
        };
        let size = [f64::from(self.pane.width), f64::from(self.pane.height)];
        let available = size.map(|length| length - 2.0 * padding);
        if !padding.is_finite() || padding < 0.0 || available.iter().any(|&length| length <= 0.0) {
            return false;
        }
        let mut zoom = match (bounds.width, bounds.height) {
            (0.0, 0.0) => self.zoom,
            (0.0, height) => available[1] / f64::from(height),
            (width, 0.0) => available[0] / f64::from(width),
            (width, height) => {
                (available[0] / f64::from(width)).min(available[1] / f64::from(height))
            }
        };
        zoom = zoom.clamp(self.min_zoom, self.max_zoom);
        self.set_view(rect_center(bounds), zoom)
    }

    /// Call for a routed, unmodified key press while this pane owns keyboard focus.
    pub fn fit_on_key(&mut self, key: &KeyCode, bounds: Option<Rect>, padding: f64) -> bool {
        matches!(key, KeyCode::Character(text) if text.eq_ignore_ascii_case("f"))
            && self.fit_to_bounds(bounds, padding)
    }

    /// An origin-aligned 1/2/5 grid, with at most [`MAX_GRID_LINES`] visible ticks.
    pub fn grid(&self) -> ViewGrid {
        let minor_step = self.minor_step();
        ViewGrid {
            minor_step,
            major_step: minor_step * MAJOR_EVERY,
            ticks: self
                .grid_lines_at(minor_step)
                .map(|line| GridTick {
                    axis: line.axis,
                    data: line.data,
                    screen: line.screen,
                    label: if line.major {
                        tick_label(line.data, minor_step)
                    } else {
                        String::new()
                    },
                    major: line.major,
                })
                .collect(),
        }
    }

    /// Iterates the same visible grid as [`Self::grid`] without allocating or formatting labels.
    pub fn grid_lines(&self) -> impl Iterator<Item = GridLine> + '_ {
        self.grid_lines_at(self.minor_step())
    }

    fn grid_lines_at(&self, minor_step: f64) -> impl Iterator<Item = GridLine> + '_ {
        let has_major = (minor_step * MAJOR_EVERY).is_finite();
        let (start, end) = rect_edges(self.pane);
        let min = self.screen_to_data(start);
        let max = self.screen_to_data(end);
        let screen_center = rect_center(self.pane);
        [GridAxis::X, GridAxis::Y]
            .into_iter()
            .enumerate()
            .flat_map(move |(index, axis)| {
                let first = (min[index] / minor_step).ceil();
                (0..MAX_GRID_LINES / 2)
                    .map(move |offset| {
                        let tick_index = first + offset as f64;
                        (tick_index, normalize_zero(tick_index * minor_step))
                    })
                    .take_while(move |&(_, data)| {
                        data.is_finite() && data <= max[index] && data + minor_step != data
                    })
                    .filter_map(move |(tick_index, data)| {
                        let screen = (data - self.center[index]) * self.zoom + screen_center[index];
                        (start[index]..=end[index])
                            .contains(&screen)
                            .then_some(GridLine {
                                axis,
                                data,
                                screen,
                                major: has_major && tick_index.rem_euclid(MAJOR_EVERY) == 0.0,
                            })
                    })
            })
    }

    /// Rounds each data coordinate to the nearest major or minor grid line.
    pub fn snap_to_grid(&self, point: [f64; 2], major: bool) -> [f64; 2] {
        let step = self.minor_step() * if major { MAJOR_EVERY } else { 1.0 };
        point.map(|value| {
            let snapped = (value / step).round() * step;
            if snapped.is_finite() {
                normalize_zero(snapped)
            } else {
                value
            }
        })
    }

    fn minor_step(&self) -> f64 {
        let span = f64::from(self.pane.width.max(self.pane.height));
        let pixels = MINOR_PIXELS.max(span / (MAX_GRID_LINES / 2 - 1) as f64);
        let desired = (pixels / self.zoom).max(f64::MIN_POSITIVE);
        let power = 10.0_f64.powi(desired.log10().floor() as i32);
        [1.0, 2.0, 5.0, 10.0]
            .map(|factor| factor * power)
            .into_iter()
            .find(|&step| step >= desired)
            .unwrap_or(f64::INFINITY)
    }

    fn contains(&self, point: [f64; 2]) -> bool {
        let (start, end) = rect_edges(self.pane);
        (0..2).all(|axis| point[axis] >= start[axis] && point[axis] < end[axis])
    }

    fn valid_center(&self, center: [f64; 2], zoom: f64) -> bool {
        let lengths = [self.pane.width, self.pane.height].map(f64::from);
        let screen_origin = [self.pane.x, self.pane.y].map(f64::from);
        (0..2).all(|axis| {
            let length = lengths[axis];
            let pixel = length.min(1.0);
            let screen_edge = screen_origin[axis]
                .abs()
                .max((screen_origin[axis] + length).abs());
            let data_edge = center[axis].abs() + (length * 0.5) / zoom;
            data_edge.is_finite()
                && pixel > screen_edge.next_up() - screen_edge
                && pixel / zoom > data_edge.next_up() - data_edge
        })
    }

    fn apply_view(&mut self, mut center: [f64; 2], zoom: f64) -> bool {
        let zoom = zoom.clamp(self.min_zoom, self.max_zoom);
        if !center.into_iter().all(f64::is_finite) {
            return false;
        }
        if let Some(bounds) = self.pan_bounds {
            let (min, max) = rect_edges(bounds);
            center = std::array::from_fn(|axis| center[axis].clamp(min[axis], max[axis]));
        }
        if !self.valid_center(center, zoom) {
            return false;
        }
        self.center = center;
        self.zoom = zoom;
        true
    }
}

fn minimap_projection(point: Wide, data: Rect, minimap: Rect, inverse: bool) -> Option<Wide> {
    if ![data, minimap]
        .into_iter()
        .all(|rect| valid_rect(rect) && rect.width > 0.0 && rect.height > 0.0)
    {
        return None;
    }
    let scale = (f64::from(minimap.width) / f64::from(data.width))
        .min(f64::from(minimap.height) / f64::from(data.height));
    let point = if inverse {
        offset(
            rect_center(data),
            sub(point, rect_center(minimap)),
            1.0 / scale,
        )
    } else {
        offset(rect_center(minimap), sub(point, rect_center(data)), scale)
    };
    point.into_iter().all(f64::is_finite).then_some(point)
}

fn rect_edges(rect: Rect) -> ([f64; 2], [f64; 2]) {
    let min = [f64::from(rect.x), f64::from(rect.y)];
    (
        min,
        [
            min[0] + f64::from(rect.width),
            min[1] + f64::from(rect.height),
        ],
    )
}

fn rect_center(rect: Rect) -> [f64; 2] {
    let (min, max) = rect_edges(rect);
    std::array::from_fn(|axis| min[axis].midpoint(max[axis]))
}

fn valid_rect(rect: Rect) -> bool {
    [rect.x, rect.y, rect.width, rect.height]
        .into_iter()
        .all(f32::is_finite)
        && rect.width >= 0.0
        && rect.height >= 0.0
}

fn normalize_zero(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

fn tick_label(data: f64, step: f64) -> String {
    let decimals = (-step.log10().floor()).max(0.0) as usize;
    if data != 0.0 && (decimals > 8 || data.abs() >= 1e9) {
        format!("{data:e}")
    } else {
        format!("{data:.width$}", width = decimals.min(8))
    }
}
