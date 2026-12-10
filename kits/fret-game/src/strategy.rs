//! Headless console settings, model inspection, and turn order previews.

use fret_base::RowKey;
use fret_core::{
    ActionId, InputDeviceId, InputEvent, InputResponse, KeyCode, KeyStroke, NodeId, PhysicalKey,
    PointerButton, PointerId,
};
use fret_data::SurfaceEnvironment;
use rustc_hash::FxHashMap;

/// Selects an index in a row of host-supplied options.
#[derive(Debug)]
pub struct StepperRow {
    option_count: usize,
    selected: Option<usize>,
}

impl StepperRow {
    /// The initial index is clamped to the row. An empty row has no selection.
    pub fn new(option_count: usize, selected: usize) -> Self {
        Self {
            option_count,
            selected: option_count.checked_sub(1).map(|last| selected.min(last)),
        }
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Steps by a signed number of options. Returns the new index when it changes.
    pub fn step(&mut self, delta: isize) -> Option<usize> {
        let selected = self.selected?;
        let index = selected
            .saturating_add_signed(delta)
            .min(self.option_count - 1);
        if selected == index {
            return None;
        }
        self.selected = Some(index);
        self.selected
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeybindOutcome {
    Captured {
        action: ActionId,
        stroke: KeyStroke,
    },
    Conflict {
        action: ActionId,
        stroke: KeyStroke,
        bound_to: ActionId,
    },
    Cancelled {
        action: ActionId,
    },
}

/// Captures one routed keystroke and proposes a rebind to the host.
#[derive(Debug, Default)]
pub struct KeybindCapture {
    action: Option<ActionId>,
}

impl KeybindCapture {
    pub fn action(&self) -> Option<ActionId> {
        self.action
    }

    pub fn begin(&mut self, action: ActionId) -> bool {
        if self.action.is_some() {
            return false;
        }
        self.action = Some(action);
        true
    }

    pub fn cancel(&mut self) -> Option<KeybindOutcome> {
        self.action
            .take()
            .map(|action| KeybindOutcome::Cancelled { action })
    }

    /// Checks the host's current single-stroke bindings in the applicable context.
    /// A conflict reports the first matching other action and keeps capture open.
    /// Escape cancels capture. Repeats and standalone modifiers leave it open.
    pub fn key_down(
        &mut self,
        stroke: &KeyStroke,
        repeat: bool,
        bindings: &[(ActionId, KeyStroke)],
    ) -> Option<KeybindOutcome> {
        let action = self.action?;
        if repeat {
            return None;
        }
        if stroke.key == KeyCode::Escape {
            return self.cancel();
        }
        if stroke.key.is_modifier()
            || (stroke.key == KeyCode::Unidentified && stroke.physical_key.is_none())
        {
            return None;
        }

        let stroke = KeyStroke {
            modifiers: stroke.modifiers.without_locks(),
            ..stroke.clone()
        };
        if let Some((bound_to, _)) = bindings
            .iter()
            .find(|(other, binding)| *other != action && binding_matches(binding, &stroke))
        {
            return Some(KeybindOutcome::Conflict {
                action,
                stroke,
                bound_to: *bound_to,
            });
        }
        self.action = None;
        Some(KeybindOutcome::Captured { action, stroke })
    }
}

fn binding_matches(binding: &KeyStroke, stroke: &KeyStroke) -> bool {
    if binding.modifiers.without_locks() != stroke.modifiers {
        return false;
    }
    if let Some(key) = binding.physical_key {
        return stroke.physical_key == Some(key);
    }
    if stroke
        .physical_key
        .and_then(PhysicalKey::numpad_key)
        .as_ref()
        == Some(&binding.key)
    {
        return true;
    }
    match (&binding.key, &stroke.key) {
        (KeyCode::Character(a), KeyCode::Character(b)) => a
            .chars()
            .flat_map(char::to_lowercase)
            .eq(b.chars().flat_map(char::to_lowercase)),
        (KeyCode::Character(a), KeyCode::Dead(Some(b))) => {
            a.chars().flat_map(char::to_lowercase).eq(b.to_lowercase())
        }
        (KeyCode::Dead(Some(a)), KeyCode::Dead(Some(b))) => a.to_lowercase().eq(b.to_lowercase()),
        _ => binding.key == stroke.key,
    }
}

/// Luminance ratios for a host's HDR output target and Fret surface environment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdrCalibration {
    sdr_white_scale: f32,
    hdr_headroom: f32,
}

impl HdrCalibration {
    /// `reference_white_nits` is the target's luminance at linear 1.0. The calibrated
    /// SDR white is relative to that reference, and peak headroom is relative to SDR white.
    pub fn new(reference_white_nits: f32, sdr_white_nits: f32, peak_nits: f32) -> Option<Self> {
        if ![reference_white_nits, sdr_white_nits, peak_nits]
            .into_iter()
            .all(|nits| nits.is_finite() && nits > 0.0)
            || peak_nits < sdr_white_nits
        {
            return None;
        }
        let sdr_white_scale = sdr_white_nits / reference_white_nits;
        let hdr_headroom = peak_nits / sdr_white_nits;
        (sdr_white_scale.is_finite() && sdr_white_scale > 0.0 && hdr_headroom.is_finite())
            .then_some(Self {
                sdr_white_scale,
                hdr_headroom,
            })
    }

    /// Pass this to the renderer's HDR white scale setting.
    pub fn sdr_white_scale(&self) -> f32 {
        self.sdr_white_scale
    }

    pub fn hdr_headroom(&self) -> f32 {
        self.hdr_headroom
    }

    pub fn apply_to_environment(&self, environment: &mut SurfaceEnvironment) {
        environment.hdr_headroom = self.hdr_headroom;
    }
}

#[derive(Debug, Clone, Copy)]
struct DollDrag {
    device: InputDeviceId,
    pointer: PointerId,
    start_x: f32,
    start_yaw: f64,
}

/// Bounded zoom and turntable yaw for a host-rendered model.
#[derive(Debug)]
pub struct PaperDollStage {
    min_zoom: f32,
    max_zoom: f32,
    zoom: f32,
    radians_per_pixel: f32,
    yaw_rad: f64,
    drag: Option<DollDrag>,
}

impl PaperDollStage {
    pub fn new(min_zoom: f32, max_zoom: f32, radians_per_pixel: f32) -> Option<Self> {
        if ![min_zoom, max_zoom, radians_per_pixel]
            .into_iter()
            .all(|value| value.is_finite() && value > 0.0)
            || min_zoom > max_zoom
        {
            return None;
        }
        Some(Self {
            min_zoom,
            max_zoom,
            zoom: 1.0_f32.clamp(min_zoom, max_zoom),
            radians_per_pixel,
            yaw_rad: 0.0,
            drag: None,
        })
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    pub fn yaw_rad(&self) -> f64 {
        self.yaw_rad
    }

    /// Multiplies the current zoom and returns whether it changed.
    pub fn zoom_by(&mut self, factor: f32) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        let zoom = (self.zoom * factor).clamp(self.min_zoom, self.max_zoom);
        if zoom == self.zoom {
            return false;
        }
        self.zoom = zoom;
        true
    }

    pub fn active_pointer(&self) -> Option<PointerId> {
        self.drag.map(|drag| drag.pointer)
    }

    /// Handles input after the host dispatches it on the stage's interactive viewport surface.
    /// Continue delivering the owning pointer's motion, release and cancellation after it leaves
    /// the viewport, as well as focus loss on that surface. Positions are surface-local logical pixels.
    pub fn handle_input(
        &mut self,
        viewport: NodeId,
        event: &InputEvent,
        response: &InputResponse,
    ) -> bool {
        if matches!(event, InputEvent::WindowFocus(false)) {
            return self.cancel_active_drag();
        }
        if response.suppressed {
            return false;
        }
        let device = response.pointer_device;
        match *event {
            InputEvent::PointerDown {
                id,
                point,
                button: PointerButton::Primary,
            } if response
                .viewport_hit
                .is_some_and(|(target, _)| target == viewport) =>
            {
                self.begin_drag_for_device(device, id, point[0])
            }
            InputEvent::PointerMove { id, point, .. } => {
                self.drag_to_for_device(device, id, point[0])
            }
            InputEvent::PointerUp {
                id,
                button: PointerButton::Primary,
                ..
            } => self.end_drag_for_device(device, id),
            InputEvent::PointerCancel { id } => self.cancel_drag_for_device(device, id),
            _ => false,
        }
    }

    /// Starts an already routed drag on the default device. `x` is in logical pixels.
    pub fn begin_drag(&mut self, pointer: PointerId, x: f32) -> bool {
        self.begin_drag_for_device(InputDeviceId::DEFAULT, pointer, x)
    }

    fn begin_drag_for_device(&mut self, device: InputDeviceId, pointer: PointerId, x: f32) -> bool {
        if self.drag.is_some() || !x.is_finite() {
            return false;
        }
        self.drag = Some(DollDrag {
            device,
            pointer,
            start_x: x,
            start_yaw: self.yaw_rad,
        });
        true
    }

    pub fn drag_to(&mut self, pointer: PointerId, x: f32) -> bool {
        self.drag_to_for_device(InputDeviceId::DEFAULT, pointer, x)
    }

    fn drag_to_for_device(&mut self, device: InputDeviceId, pointer: PointerId, x: f32) -> bool {
        let Some(drag) = self.owned_drag(device, pointer).filter(|_| x.is_finite()) else {
            return false;
        };
        let dx = f64::from(x) - f64::from(drag.start_x);
        let yaw = drag.start_yaw + dx * f64::from(self.radians_per_pixel);
        self.yaw_rad = yaw.rem_euclid(std::f64::consts::TAU);
        true
    }

    pub fn end_drag(&mut self, pointer: PointerId) -> bool {
        self.end_drag_for_device(InputDeviceId::DEFAULT, pointer)
    }

    fn end_drag_for_device(&mut self, device: InputDeviceId, pointer: PointerId) -> bool {
        if self.owned_drag(device, pointer).is_none() {
            return false;
        }
        self.drag = None;
        true
    }

    /// Capture loss restores the yaw at press time.
    pub fn cancel_drag(&mut self, pointer: PointerId) -> bool {
        self.cancel_drag_for_device(InputDeviceId::DEFAULT, pointer)
    }

    fn cancel_drag_for_device(&mut self, device: InputDeviceId, pointer: PointerId) -> bool {
        self.owned_drag(device, pointer).is_some() && self.cancel_active_drag()
    }

    fn cancel_active_drag(&mut self) -> bool {
        let Some(drag) = self.drag.take() else {
            return false;
        };
        self.yaw_rad = drag.start_yaw;
        true
    }

    fn owned_drag(&self, device: InputDeviceId, pointer: PointerId) -> Option<DollDrag> {
        self.drag
            .filter(|drag| drag.device == device && drag.pointer == pointer)
    }
}

/// A portrait's change in turn position. An absent source is an insertion and an
/// absent destination is a removal. Keys identify turn instances, including repeat actors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionPreviewDelta {
    pub key: RowKey,
    pub from_index: Option<usize>,
    pub to_index: Option<usize>,
}

#[derive(Debug)]
struct TurnPreview {
    order: Vec<RowKey>,
    ghosts: Vec<ActionPreviewDelta>,
}

/// Keeps the accepted order visible while the host previews an action's consequences.
#[derive(Debug, Default)]
pub struct TurnOrderTrack {
    order: Vec<RowKey>,
    preview: Option<TurnPreview>,
}

impl TurnOrderTrack {
    /// Orders contain unique keys. Actors with multiple turns supply a key for each turn.
    pub fn new(order: Vec<RowKey>) -> Option<Self> {
        let mut track = Self::default();
        track.set_order(order).then_some(track)
    }

    pub fn order(&self) -> &[RowKey] {
        &self.order
    }

    /// Replaces the authoritative order and retires any preview on success.
    pub fn set_order(&mut self, order: Vec<RowKey>) -> bool {
        if order_indices(&order).len() != order.len() {
            return false;
        }
        self.order = order;
        self.preview = None;
        true
    }

    /// Compares a host-predicted order with the accepted order. An identical order
    /// clears the preview. Duplicate keys leave the active preview intact.
    pub fn preview(&mut self, order: Vec<RowKey>) -> bool {
        let next = order_indices(&order);
        if next.len() != order.len() {
            return false;
        }
        let before = order_indices(&self.order);
        let mut ghosts = Vec::new();
        for (index, key) in order.iter().enumerate() {
            let from_index = before.get(key).copied();
            if from_index != Some(index) {
                ghosts.push(ActionPreviewDelta {
                    key: key.clone(),
                    from_index,
                    to_index: Some(index),
                });
            }
        }
        for (index, key) in self.order.iter().enumerate() {
            if !next.contains_key(key) {
                ghosts.push(ActionPreviewDelta {
                    key: key.clone(),
                    from_index: Some(index),
                    to_index: None,
                });
            }
        }
        self.preview = (!ghosts.is_empty()).then_some(TurnPreview { order, ghosts });
        true
    }

    pub fn preview_order(&self) -> Option<&[RowKey]> {
        self.preview
            .as_ref()
            .map(|preview| preview.order.as_slice())
    }

    /// Destination ghosts are in preview order, followed by removals in accepted order.
    pub fn ghosts(&self) -> &[ActionPreviewDelta] {
        self.preview
            .as_ref()
            .map_or(&[], |preview| preview.ghosts.as_slice())
    }

    pub fn commit_preview(&mut self) -> bool {
        let Some(preview) = self.preview.take() else {
            return false;
        };
        self.order = preview.order;
        true
    }

    pub fn cancel_preview(&mut self) -> bool {
        self.preview.take().is_some()
    }
}

fn order_indices(order: &[RowKey]) -> FxHashMap<&RowKey, usize> {
    order
        .iter()
        .enumerate()
        .map(|(index, key)| (key, index))
        .collect()
}
