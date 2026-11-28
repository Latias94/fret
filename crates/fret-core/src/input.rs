//! Host-agnostic input events, change provenance, `UiAction` queue, and 3D raycast projection.

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

use crate::{NodeId, PathId, UiValue};

/// Interned action identifier emitted by interactive UI nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct ActionId(pub u32);

/// Interns action names into stable identifiers.
#[derive(Debug, Default, Clone)]
pub struct ActionInterner {
    ids: FxHashMap<SmolStr, ActionId>,
    names: Vec<SmolStr>,
}

impl ActionInterner {
    pub fn intern(&mut self, name: &str) -> ActionId {
        if let Some(&id) = self.ids.get(name) {
            return id;
        }
        let id = ActionId(self.names.len() as u32);
        let name = SmolStr::new(name);
        self.ids.insert(name.clone(), id);
        self.names.push(name);
        id
    }

    pub fn resolve(&self, id: ActionId) -> Option<&str> {
        self.names.get(id.0 as usize).map(SmolStr::as_str)
    }
}

/// Gamepad/keyboard directional navigation inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NavDirection {
    Up,
    Down,
    Left,
    Right,
}

/// Causality source tagging UI actions and mutations (supports Undo/telemetry/modality).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ChangeSource {
    Mouse,
    Touch,
    Gamepad,
    Keyboard,
    #[default]
    Programmatic,
    Agent,
}

/// Two-phase edit lifecycle enabling Undo/Redo coalescing across continuous drags (`ADR-0002`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum EditPhase {
    Begin,
    Live,
    #[default]
    Commit,
    Cancel,
}

/// When a two-way property sends its committed value to the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommitPolicy {
    #[default]
    Change,
    Blur,
    Enter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteBinding {
    pub path: PathId,
    pub commit: CommitPolicy,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ValueEdit {
    pub value: UiValue,
    pub phase: EditPhase,
    pub trigger: CommitPolicy,
    pub source_kind: ChangeSource,
}

/// Host-agnostic UI input event (2D screen, 3D raycast-projected, keyboard, IME, and gamepad).
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    PointerMove { x: f32, y: f32 },
    PointerDown { x: f32, y: f32, button: u8 },
    PointerUp { x: f32, y: f32, button: u8 },
    Wheel { dx: f32, dy: f32 },
    Navigate(NavDirection),
    Confirm,
    Cancel,
    TextCommit(SmolStr),
}

/// Action emitted by UI interaction for the host engine to consume at a deterministic frame point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum UiAction {
    Trigger {
        source: NodeId,
        action: ActionId,
        source_kind: ChangeSource,
    },
    SetPath {
        source: NodeId,
        path: PathId,
        value: UiValue,
        phase: EditPhase,
        source_kind: ChangeSource,
    },
}

/// 3D picking ray in world space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ray3 {
    pub origin: [f32; 3],
    pub dir: [f32; 3],
}

/// Finite 3D world-space UI quad used for diegetic raycast hit-testing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldUiQuad {
    pub origin: [f32; 3],
    pub right: [f32; 3],
    pub down: [f32; 3],
    pub width_px: f32,
    pub height_px: f32,
    pub pixels_per_unit: f32,
}

/// Projects a 3D ray onto a finite UI quad in world space and returns local logical pixel coordinates.
pub fn ray_plane_to_ui_point(ray: Ray3, quad: WorldUiQuad) -> Option<(f32, f32)> {
    if quad.pixels_per_unit <= 0.0 || quad.width_px <= 0.0 || quad.height_px <= 0.0 {
        return None;
    }

    let normal = cross(quad.right, quad.down);
    let denom = dot(ray.dir, normal);
    if denom.abs() < 1e-6 {
        return None;
    }

    let diff = sub(quad.origin, ray.origin);
    let t = dot(diff, normal) / denom;
    if t < 0.0 {
        return None;
    }

    let hit = [
        ray.origin[0] + ray.dir[0] * t,
        ray.origin[1] + ray.dir[1] * t,
        ray.origin[2] + ray.dir[2] * t,
    ];
    let local = sub(hit, quad.origin);
    let world_w = quad.width_px / quad.pixels_per_unit;
    let world_h = quad.height_px / quad.pixels_per_unit;

    let u = dot(local, quad.right) / world_w + 0.5;
    let v = dot(local, quad.down) / world_h + 0.5;
    if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
        Some((u * quad.width_px, v * quad.height_px))
    } else {
        None
    }
}

#[inline]
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
