use fret_render::UiSurface;
use smallvec::SmallVec;

use super::{DispatchOptions, InputEvent, InputResponse, PointerButton, PointerId, PointerPhase};
use crate::{NodeId, UiTree};

/// A world ray. The direction need not be normalized, provided scene hits use the same ray.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ray3 {
    pub origin: [f32; 3],
    pub dir: [f32; 3],
}

/// A centered panel with world-space basis vectors per model unit (including scale and shear).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldUiQuad {
    pub origin: [f32; 3],
    pub right: [f32; 3],
    pub down: [f32; 3],
    pub width_px: f32,
    pub height_px: f32,
    pub pixels_per_unit: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldUiHit {
    pub x: f32,
    pub y: f32,
    /// Ray parameter `t`. With a unit ray direction this is a world-space distance.
    pub distance: f32,
    pub front_facing: bool,
}

/// The face culled by the caller's render pass. An unmirrored panel faces model +Z.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorldUiFace {
    Front,
    Back,
}

impl WorldUiQuad {
    /// Takes the same affine column-major model matrix and logical pixel extent used to render.
    pub fn from_surface(surface: UiSurface) -> Option<Self> {
        let UiSurface::WorldSpace3D {
            width,
            height,
            pixels_per_unit,
            model_matrix: m,
            ..
        } = surface
        else {
            return None;
        };
        if !m.iter().flatten().all(|v| v.is_finite())
            || [m[0][3], m[1][3], m[2][3], m[3][3]] != [0.0, 0.0, 0.0, 1.0]
            || ![width, height, pixels_per_unit].into_iter().all(positive)
        {
            return None;
        }
        let quad = Self {
            origin: [m[3][0], m[3][1], m[3][2]],
            right: [m[0][0], m[0][1], m[0][2]],
            down: [-m[1][0], -m[1][1], -m[1][2]],
            width_px: width,
            height_px: height,
            pixels_per_unit,
        };
        let normal = cross(quad.right, quad.down);
        positive(dot(normal, normal)).then_some(quad)
    }

    /// Fresh pick against the finite, optionally culled quad.
    pub fn pick(self, ray: Ray3, cull: Option<WorldUiFace>) -> Option<WorldUiHit> {
        let hit = self.project_capture(ray)?;
        let face = if hit.front_facing {
            WorldUiFace::Front
        } else {
            WorldUiFace::Back
        };
        (cull != Some(face)
            && (0.0..=self.width_px).contains(&hit.x)
            && (0.0..=self.height_px).contains(&hit.y))
        .then_some(hit)
    }

    /// Projects onto the infinite panel plane, including back faces and positions outside the UI.
    /// A parallel, degenerate or backward intersection cannot continue a captured gesture.
    pub fn project_capture(self, ray: Ray3) -> Option<WorldUiHit> {
        if ![self.width_px, self.height_px, self.pixels_per_unit]
            .into_iter()
            .all(positive)
        {
            return None;
        }
        let normal = cross(self.right, self.down);
        let normal_sq = dot(normal, normal);
        let denom = dot(ray.dir, normal);
        let epsilon = 1e-6 * normal_sq.sqrt() * dot(ray.dir, ray.dir).sqrt();
        if !denom.is_finite() || denom.abs() <= epsilon {
            return None;
        }
        let offset = std::array::from_fn(|i| ray.origin[i] - self.origin[i]);
        let distance = -dot(offset, normal) / denom;
        if !distance.is_finite() || distance < 0.0 {
            return None;
        }
        let local = std::array::from_fn(|i| offset[i] + ray.dir[i] * distance);
        let project =
            |axis, extent| dot(axis, normal) / normal_sq * self.pixels_per_unit + extent * 0.5;
        let x: f32 = project(cross(local, self.down), self.width_px);
        let y: f32 = project(cross(self.right, local), self.height_px);
        (x.is_finite() && y.is_finite()).then_some(WorldUiHit {
            x,
            y,
            distance,
            front_facing: denom > 0.0,
        })
    }
}

fn positive(x: f32) -> bool {
    x.is_finite() && x > 0.0
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// A presented panel and its stable, caller-owned surface key.
#[derive(Debug, Clone, Copy)]
pub struct WorldUiPanel<S> {
    pub id: S,
    pub quad: WorldUiQuad,
    pub cull: Option<WorldUiFace>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorldPointerTarget<S> {
    Hud,
    Panel(S),
    Scene,
}

impl UiTree {
    /// Dispatch on one candidate surface during HUD/world/scene arbitration. A surface that
    /// passes a press through relinquishes its button bookkeeping immediately. Only the owner
    /// will receive a matching release or cancellation from [`WorldPointerRouter`].
    #[must_use]
    pub fn dispatch_surface_pointer(
        &mut self,
        root: NodeId,
        event: InputEvent,
        options: DispatchOptions<'_>,
    ) -> InputResponse {
        let down = match event {
            InputEvent::PointerDown { id, button, .. } => Some((id, button)),
            _ => None,
        };
        let response = self.dispatch(root, event, options);
        if !response.consumed
            && let Some(key) = down
        {
            self.input
                .buttons
                .retain(|press| press.key != key || press.surface != Some(root));
        }
        response
    }
}

/// Press ownership for one physical pointer in one presenting window. Keep it through button-up.
#[derive(Debug)]
pub struct WorldPointerRouter<S> {
    pointer: PointerId,
    ray_id: u32,
    buttons: SmallVec<[(PointerButton, WorldPointerTarget<S>); 2]>,
    last: Option<(WorldPointerTarget<S>, [f32; 2])>,
}

impl<S: Copy + Eq> WorldPointerRouter<S> {
    /// `ray_id` identifies this pointer on world panels, including during simultaneous touches.
    pub fn new(pointer: PointerId, ray_id: u32) -> Self {
        Self {
            pointer,
            ray_id,
            buttons: SmallVec::new(),
            last: None,
        }
    }

    pub fn pointer(&self) -> PointerId {
        self.pointer
    }
    pub fn owner(&self) -> Option<WorldPointerTarget<S>> {
        self.buttons.first().map(|&(_, target)| target)
    }

    fn id(&self, target: WorldPointerTarget<S>) -> PointerId {
        match target {
            WorldPointerTarget::Panel(_) => PointerId::Ray(self.ray_id),
            _ => self.pointer,
        }
    }

    /// The HUD and scene use `screen` in logical pixels. Panel events use panel-local pixels.
    /// Return `InputResponse::consumed` from [`UiTree::dispatch_surface_pointer`]. Scene occluders win exact depth ties.
    /// Coincident panels are tried in slice order. Only a fresh down can acquire ownership.
    /// Motion follows the first held button, and each release follows its own press. Unclaimed
    /// chord presses and wheels can pass to the scene without changing the original owner.
    pub fn route(
        &mut self,
        phase: PointerPhase,
        screen: [f32; 2],
        ray: Ray3,
        scene_distance: Option<f32>,
        panels: &[WorldUiPanel<S>],
        mut dispatch: impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool,
    ) -> Option<WorldPointerTarget<S>> {
        use WorldPointerTarget::{Hud, Panel, Scene};
        let previous = self.owner();
        let released = match phase {
            PointerPhase::Up(button) => {
                Some(self.buttons.iter().position(|&(held, _)| held == button)?)
            }
            PointerPhase::Down(button) if self.buttons.iter().any(|&(held, _)| held == button) => {
                return previous;
            }
            _ => None,
        };
        if let Some(target) = released.map(|index| self.buttons[index].1).or(previous) {
            let point = match target {
                Panel(id) => {
                    let hit = panels
                        .iter()
                        .find(|panel| panel.id == id)
                        .and_then(|panel| panel.quad.project_capture(ray));
                    let Some(hit) = hit else {
                        self.cancel(dispatch);
                        return None;
                    };
                    [hit.x, hit.y]
                }
                Hud | Scene => screen,
            };
            let consumed = dispatch(target, self.event(target, phase, point));
            let recipient = if !consumed
                && target != Scene
                && matches!(phase, PointerPhase::Wheel(..) | PointerPhase::Down(_))
            {
                dispatch(Scene, phase.at(self.pointer, screen));
                Scene
            } else {
                target
            };
            if let PointerPhase::Down(button) = phase {
                self.buttons.push((button, recipient));
            }
            if let Some(index) = released {
                self.buttons.remove(index);
            }
            if previous == Some(target) && !matches!(phase, PointerPhase::Wheel(..)) {
                self.last = Some((target, point));
                if self.owner().is_some_and(|owner| owner != target) {
                    self.clear_hover(&mut dispatch);
                }
            }
            return Some(recipient);
        }

        let mut offer = |target, point| {
            if dispatch(target, self.event(target, phase, point)) || target == Scene {
                if self.last.is_some_and(|(previous, _)| previous != target) {
                    self.leave(&mut dispatch);
                }
                self.last = Some((target, point));
                if let PointerPhase::Down(button) = phase {
                    self.buttons.push((button, target));
                }
                true
            } else {
                let id = self.id(target);
                dispatch(target, InputEvent::PointerLeave { id });
                if self.last.is_some_and(|(previous, _)| previous == target) {
                    self.last = None;
                }
                false
            }
        };
        if offer(Hud, screen) {
            return Some(Hud);
        }
        let mut hits = SmallVec::<[(_, _); 4]>::new();
        let occluder = scene_distance.filter(|t| *t >= 0.0);
        for panel in panels {
            if let Some(hit) = panel.quad.pick(ray, panel.cull)
                && occluder.is_none_or(|t| hit.distance < t)
            {
                hits.push((panel.id, hit));
            }
        }
        hits.sort_by(|a, b| a.1.distance.total_cmp(&b.1.distance));
        for (id, hit) in hits {
            if offer(Panel(id), [hit.x, hit.y]) {
                return Some(Panel(id));
            }
        }
        offer(Scene, screen);
        Some(Scene)
    }

    fn event(
        &self,
        target: WorldPointerTarget<S>,
        phase: PointerPhase,
        point: [f32; 2],
    ) -> InputEvent {
        let phase = match phase {
            PointerPhase::Move(_) => {
                let previous = self
                    .last
                    .filter(|(owner, _)| *owner == target)
                    .map_or(point, |(_, p)| p);
                PointerPhase::Move([point[0] - previous[0], point[1] - previous[1]])
            }
            other => other,
        };
        phase.at(self.id(target), point)
    }

    /// Clear hover on ordinary pointer exit. A captured gesture can continue outside the window.
    pub fn leave(&mut self, mut dispatch: impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool) {
        if self.buttons.is_empty() {
            self.clear_hover(&mut dispatch);
        }
    }

    fn clear_hover(
        &mut self,
        dispatch: &mut impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool,
    ) {
        if let Some((last, _)) = self.last.take() {
            dispatch(last, InputEvent::PointerLeave { id: self.id(last) });
        }
    }

    /// End a gesture on focus loss, platform capture loss, or an unprojectable captured ray.
    pub fn cancel(&mut self, mut dispatch: impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool) {
        if self.buttons.is_empty() {
            self.leave(dispatch);
            return;
        }
        self.last = None;
        for (index, &(_, target)) in self.buttons.iter().enumerate() {
            if !self.buttons[..index]
                .iter()
                .any(|&(_, prior)| prior == target)
            {
                dispatch(
                    target,
                    InputEvent::PointerCancel {
                        id: self.id(target),
                    },
                );
            }
        }
        self.buttons.clear();
    }

    /// Call while the retiring surface and its controllers can still receive their terminal event.
    pub fn remove_surface(
        &mut self,
        surface: WorldPointerTarget<S>,
        dispatch: impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool,
    ) {
        if self.last.is_some_and(|(target, _)| target == surface)
            || self.buttons.iter().any(|&(_, target)| target == surface)
        {
            self.cancel(dispatch);
        }
    }
}
