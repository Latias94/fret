use std::sync::Arc;

use fret_render::UiSurface;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::{
    DispatchOptions, HoverTracking, InputDeviceId, InputEvent, InputResponse, InputSample,
    Modifiers, PointerButton, PointerId, PointerPhase, ScrollPhase, ScrollSample,
    ScrollSessionState, ScrollSourceId, TransferDragHandoff,
};
use crate::{NodeId, SurfaceMapping, UiTree};

/// Sets the overlay boundary of a presenting root.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OverlayHostScope {
    /// Ordinary screen or offscreen presentation.
    #[default]
    Surface,
    /// Keep overlays and their input shields within the world panel's logical viewport.
    WorldSpace3D,
}

/// A world ray. The direction need not be normalized, provided scene hits use the same ray.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ray3 {
    /// World-space point at ray parameter zero.
    pub origin: [f32; 3],
    /// World-space change per unit of the ray parameter.
    pub dir: [f32; 3],
}

/// A centered panel with world-space basis vectors per model unit (including scale and shear).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldUiQuad {
    /// World-space center of the panel.
    pub origin: [f32; 3],
    /// World-space vector for one model unit to the panel's right.
    pub right: [f32; 3],
    /// World-space vector for one model unit toward the panel's bottom.
    pub down: [f32; 3],
    /// Logical width used for rendering and hit testing.
    pub width_px: f32,
    /// Logical height used for rendering and hit testing.
    pub height_px: f32,
    /// Number of logical pixels per model unit before applying the world transform.
    pub pixels_per_unit: f32,
}

/// Ray intersection expressed in the panel's logical input coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldUiHit {
    /// Horizontal position from the panel's left edge in logical pixels.
    pub x: f32,
    /// Vertical position from the panel's top edge in logical pixels.
    pub y: f32,
    /// Ray parameter `t`. With a unit ray direction this is a world-space distance.
    pub distance: f32,
    /// Whether the ray approached from the panel's front after applying its transform.
    pub front_facing: bool,
}

/// The face culled by the caller's render pass. An unmirrored panel faces model +Z.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorldUiFace {
    /// The front face defined by the transformed panel basis.
    Front,
    /// The reverse face of the panel.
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
    /// Stable surface key used to route the hit back to the caller's panel.
    pub id: S,
    /// Geometry corresponding to the presented panel.
    pub quad: WorldUiQuad,
    /// Face to exclude from fresh picking, or `None` for two-sided hits.
    pub cull: Option<WorldUiFace>,
}

/// Whether a scene hit is nearer than or coincident with a UI hit along the same ray.
/// Both distances use the ray's original direction and scale.
pub fn ray_depth_occluded(hit_distance: f32, scene_distance: Option<f32>) -> bool {
    hit_distance.is_finite()
        && hit_distance >= 0.0
        && scene_distance.is_some_and(|depth| depth >= 0.0 && depth <= hit_distance)
}

impl<S> WorldUiPanel<S> {
    fn depth_hit(&self, ray: Ray3, scene_distance: Option<f32>) -> Option<(WorldUiHit, bool)> {
        let hit = self.quad.pick(ray, self.cull)?;
        Some((hit, ray_depth_occluded(hit.distance, scene_distance)))
    }

    /// Projects `[data-occluded="true"]` onto this panel's UI root using the host's ray
    /// sample. A miss, culled hit, or visible hit clears this projection.
    /// Express `scene_distance` as a parameter along the same ray. Returns whether the
    /// projection changed. Routing and capture still use their own ray sample.
    pub fn project_occlusion(
        &self,
        tree: &mut UiTree,
        root: NodeId,
        ray: Ray3,
        scene_distance: Option<f32>,
    ) -> bool {
        let occluded = self
            .depth_hit(ray, scene_distance)
            .is_some_and(|(_, occluded)| occluded);
        let channel = tree.intern_state_attr_channel("fret.world-panel-occlusion");
        tree.set_state_attr(root, channel, "data-occluded", occluded.then_some("true"))
    }
}

/// Host destination of an arbitrated world-pointer route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorldPointerTarget<S> {
    /// Screen-space HUD routed ahead of world picks.
    Hud,
    /// World-space UI panel identified by its host surface key.
    Panel(S),
    /// Scene input handled by the host.
    Scene,
}

/// UI ownership for motion of a physical pointer after world-surface arbitration.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PointerVerdict {
    /// The scene owns pointer motion, or there is no current UI route.
    #[default]
    PassThrough,
    /// Fret is receiving hover without an active press.
    HoverPassive,
    /// The first held button routes pointer motion to Fret until it ends.
    CapturedInteractive,
}

impl UiTree {
    /// Offers a physical overlay event to the HUD. Letterbox bars pass fresh gestures through;
    /// owned moves, releases and terminal scroll phases retain logical coordinates even
    /// outside the content.
    #[must_use]
    pub fn dispatch_mapped_surface_pointer(
        &mut self,
        root: NodeId,
        mapping: SurfaceMapping,
        sample: impl Into<InputSample>,
        options: DispatchOptions<'_>,
    ) -> InputResponse {
        self.input.keymap_claimed = false;
        let mut sample = sample.into();
        if self.suppress_emulated_input(&sample.event, sample.origin) {
            self.start_number_wheel_dispatch();
            return self.finish_input_dispatch(
                root,
                self.seat_for_input(&sample.event, InputDeviceId::DEFAULT),
                super::suppressed_input(),
            );
        }
        if let InputEvent::KeyedScrollCancel { sample, .. } = &mut sample.event {
            sample.point = mapping.logical_point(sample.point);
        }
        let Some((id, phase, physical_point)) = sample
            .event
            .pointer()
            .map(|pointer| (pointer.id, pointer.phase, pointer.point))
        else {
            return self.dispatch_classified_surface_pointer(root, sample.event, options);
        };
        let owned = match phase {
            PointerPhase::Move(_) | PointerPhase::Up(_) => self.input.buttons.iter().any(|press| {
                press.device == InputDeviceId::DEFAULT
                    && press.key.0 == id
                    && press.surface == Some(root)
            }),
            PointerPhase::Down(PointerButton::Secondary) => {
                self.capture(id)
                    .is_some_and(|capture| capture.surface == root)
                    || self
                        .legacy_transfer(id)
                        .is_some_and(|(_, transfer)| transfer.root == root)
            }
            PointerPhase::TrackpadScroll(_, _, ScrollPhase::Ended | ScrollPhase::Cancelled) => true,
            _ => false,
        };
        let point = if owned {
            mapping.logical_point(physical_point)
        } else if let Some(point) = mapping.hit_point(physical_point) {
            point
        } else {
            if matches!(phase, PointerPhase::Move(_)) {
                self.forget_pointer_in(root, id);
            }
            self.start_number_wheel_dispatch();
            return self.finish_input_dispatch(
                root,
                self.seat_for_input(&sample.event, InputDeviceId::DEFAULT),
                InputResponse::default(),
            );
        };
        if let InputEvent::Pen(pen) = &mut sample.event {
            Arc::make_mut(pen).map_surface(mapping, point);
            return self.dispatch_classified_surface_pointer(root, sample.event, options);
        }
        let phase = match phase {
            PointerPhase::Move(delta) => PointerPhase::Move(delta.map(|px| px / mapping.scale())),
            PointerPhase::Wheel(delta, modifiers) => {
                PointerPhase::Wheel(delta.map(|px| px / mapping.scale()), modifiers)
            }
            PointerPhase::TrackpadScroll(delta, modifiers, phase) => {
                PointerPhase::TrackpadScroll(delta.map(|px| px / mapping.scale()), modifiers, phase)
            }
            other => other,
        };
        self.dispatch_classified_surface_pointer(root, phase.at(id, point), options)
    }

    /// Dispatch on one candidate surface during HUD/world/scene arbitration. A surface that
    /// passes a press through relinquishes its button bookkeeping immediately. Only the owner
    /// will receive a matching release or cancellation from [`WorldPointerRouter`]. Wheels and
    /// non-primary buttons can visit several surfaces while hover follows the pointer route.
    #[must_use]
    pub fn dispatch_surface_pointer(
        &mut self,
        root: NodeId,
        sample: impl Into<InputSample>,
        options: DispatchOptions<'_>,
    ) -> InputResponse {
        self.input.keymap_claimed = false;
        let sample = sample.into();
        if self.suppress_emulated_input(&sample.event, sample.origin) {
            self.start_number_wheel_dispatch();
            return self.finish_input_dispatch(
                root,
                self.seat_for_input(&sample.event, InputDeviceId::DEFAULT),
                super::suppressed_input(),
            );
        }
        self.dispatch_classified_surface_pointer(root, sample.event, options)
    }

    fn dispatch_classified_surface_pointer(
        &mut self,
        root: NodeId,
        event: InputEvent,
        options: DispatchOptions<'_>,
    ) -> InputResponse {
        let pointer = event.pointer().map(|pointer| (pointer.id, pointer.phase));
        let hover = match pointer.map(|(_, phase)| phase) {
            Some(
                PointerPhase::Move(_)
                | PointerPhase::Down(PointerButton::Primary)
                | PointerPhase::Up(PointerButton::Primary),
            ) => HoverTracking::Candidate,
            _ => HoverTracking::Preserve,
        };
        let response = self.dispatch_classified_input(root, event, options, hover);
        if !response.consumed
            && let Some((id, phase)) = pointer
        {
            if let PointerPhase::Down(button) = phase {
                self.input.buttons.retain(|press| {
                    press.device != InputDeviceId::DEFAULT
                        || press.key != (id, button)
                        || press.surface != Some(root)
                });
                self.clear_outside_press(root, id, button);
            }
            if matches!(
                phase,
                PointerPhase::Move(_) | PointerPhase::Down(PointerButton::Primary)
            ) {
                self.forget_pointer_in(root, id);
            }
        }
        response
    }
}

#[derive(Debug, Clone, Copy)]
struct WorldPress<S> {
    button: PointerButton,
    owner: WorldPointerTarget<S>,
    // Capture deltas start at the press even when a different surface owns hover.
    point: [f32; 2],
}

/// Press ownership for one physical pointer in one presenting window. Keep it through button-up.
#[derive(Debug)]
pub struct WorldPointerRouter<S> {
    pointer: PointerId,
    ray_id: u32,
    buttons: SmallVec<[WorldPress<S>; 2]>,
    last: Option<(WorldPointerTarget<S>, [f32; 2])>,
    phased_scroll: Option<ScrollRecipients<S>>,
    scroll_sources: FxHashMap<ScrollSourceId, WorldScroll<S>>,
}

type ScrollRecipients<S> = SmallVec<[(WorldPointerTarget<S>, [f32; 2]); 2]>;

#[derive(Debug)]
struct WorldScroll<S> {
    recipients: ScrollRecipients<S>,
    state: ScrollSessionState,
    last_input_ns: u64,
}

enum RouteFailure {
    MissingPress,
    Unprojectable,
}

impl<S: Copy + Eq> WorldPointerRouter<S> {
    /// `ray_id` identifies this pointer on world panels, including during simultaneous touches.
    pub fn new(pointer: PointerId, ray_id: u32) -> Self {
        Self {
            pointer,
            ray_id,
            buttons: SmallVec::new(),
            last: None,
            phased_scroll: None,
            scroll_sources: FxHashMap::default(),
        }
    }

    /// Returns the physical pointer represented by this router.
    pub fn pointer(&self) -> PointerId {
        self.pointer
    }
    /// Returns the motion owner of the first held button, or `None` with no pressed button.
    pub fn owner(&self) -> Option<WorldPointerTarget<S>> {
        self.buttons.first().map(|press| press.owner)
    }

    /// Reads the first held button's motion owner, or the current unpressed hover route.
    /// This query is O(1) and performs no additional picking or dispatch.
    pub fn pointer_verdict(&self) -> PointerVerdict {
        use WorldPointerTarget::Scene;
        match self.owner() {
            Some(Scene) => PointerVerdict::PassThrough,
            Some(_) => PointerVerdict::CapturedInteractive,
            None if !matches!(self.pointer, PointerId::Touch(_))
                && self.last.is_some_and(|(target, _)| target != Scene) =>
            {
                PointerVerdict::HoverPassive
            }
            None => PointerVerdict::PassThrough,
        }
    }

    fn id(&self, target: WorldPointerTarget<S>) -> PointerId {
        match target {
            WorldPointerTarget::Panel(_) => PointerId::Ray(self.ray_id),
            _ => self.pointer,
        }
    }

    /// Routes a transported drag through HUD, visible panels, then the scene. The pointer's
    /// original press remains owned by its current recipient until the host accepts the handoff.
    pub fn route_transfer_handoff(
        &self,
        handoff: TransferDragHandoff,
        screen: [f32; 2],
        ray: Ray3,
        scene_distance: Option<f32>,
        panels: &[WorldUiPanel<S>],
        mut offer: impl FnMut(WorldPointerTarget<S>, TransferDragHandoff, [f32; 2]) -> bool,
    ) -> WorldPointerTarget<S> {
        use WorldPointerTarget::{Hud, Panel, Scene};
        if offer(Hud, handoff, screen) {
            return Hud;
        }
        for (id, hit) in visible_panel_hits(ray, scene_distance, panels) {
            if offer(Panel(id), handoff, [hit.x, hit.y]) {
                return Panel(id);
            }
        }
        offer(Scene, handoff, screen);
        Scene
    }

    /// Offers a scroll with its physical source and timestamp intact. The callback receives
    /// the mapped event and its keyed sample. A projection failure cancels only this source
    /// at the last known points of the surfaces that received it.
    /// Start each source with `Started`. Momentum can continue with `Moved` after the first `Ended`.
    pub fn route_scroll_sample(
        &mut self,
        sample: ScrollSample,
        modifiers: Modifiers,
        ray: Ray3,
        scene_distance: Option<f32>,
        panels: &[WorldUiPanel<S>],
        mut dispatch: impl FnMut(WorldPointerTarget<S>, InputEvent, Option<ScrollSample>) -> bool,
    ) -> Option<WorldPointerTarget<S>> {
        use ScrollSessionState::{AwaitMomentum, Direct, NativeMomentum};

        self.scroll_sources.retain(|_, scroll| {
            scroll.state != AwaitMomentum
                || UiTree::scroll_handoff_open(scroll.last_input_ns, sample.time_ns)
        });
        let active = self.scroll_sources.remove(&sample.source);
        let (recipients, state) = match (sample.phase, active) {
            (ScrollPhase::Started, None) => (None, Direct),
            (ScrollPhase::Started, Some(active)) => {
                self.scroll_sources.insert(sample.source, active);
                return None;
            }
            (_, Some(active)) => (Some(active.recipients), active.state),
            (_, None) => return None,
        };
        let finger_ended = sample.phase == ScrollPhase::Ended && state == Direct;
        // Keep the finger-phase recipients through the native momentum handoff.
        let ended = if finger_ended {
            recipients.clone()
        } else {
            None
        };
        let mut recipients = recipients.unwrap_or_default();
        let mut forward = |target, event| {
            let local_sample = match event {
                InputEvent::TrackpadScroll {
                    point,
                    delta,
                    phase,
                    ..
                } => Some(ScrollSample {
                    point,
                    delta,
                    phase,
                    ..sample
                }),
                InputEvent::KeyedScrollCancel { sample, .. } => Some(sample),
                _ => None,
            };
            dispatch(target, event, local_sample)
        };
        let phase = PointerPhase::TrackpadScroll(sample.delta, modifiers, sample.phase);
        let result = self.route_pointer(
            phase,
            sample.point,
            ray,
            scene_distance,
            panels,
            track_scroll_recipients(&mut recipients, &mut forward),
        );
        let Ok(result) = result else {
            for (target, point) in recipients {
                forward(
                    target,
                    InputEvent::KeyedScrollCancel {
                        id: self.id(target),
                        sample: ScrollSample {
                            point,
                            phase: ScrollPhase::Cancelled,
                            delta: [0.0; 2],
                            ..sample
                        },
                    },
                );
            }
            return None;
        };
        let recipients =
            self.finish_scroll_route(Some(result), recipients, sample.phase, modifiers, forward);
        if let Some(recipients) = recipients.or(ended) {
            let state = if finger_ended {
                AwaitMomentum
            } else if state == AwaitMomentum {
                NativeMomentum
            } else {
                state
            };
            self.scroll_sources.insert(
                sample.source,
                WorldScroll {
                    recipients,
                    state,
                    last_input_ns: sample.time_ns,
                },
            );
        }
        Some(result)
    }

    /// Settles the keyed scroll streams of a retiring world surface or window.
    pub fn cancel_scroll_samples(
        &mut self,
        surface: Option<WorldPointerTarget<S>>,
        time_ns: u64,
        dispatch: impl FnMut(WorldPointerTarget<S>, ScrollSample),
    ) {
        self.cancel_keyed_scroll(surface, Some(time_ns), dispatch);
    }

    fn cancel_keyed_scroll(
        &mut self,
        surface: Option<WorldPointerTarget<S>>,
        time_ns: Option<u64>,
        mut dispatch: impl FnMut(WorldPointerTarget<S>, ScrollSample),
    ) {
        self.scroll_sources.retain(|&source, scroll| {
            let time_ns = time_ns.unwrap_or(scroll.last_input_ns);
            let previous_count = scroll.recipients.len();
            scroll.recipients.retain(|entry| {
                let (target, point) = *entry;
                if surface.is_some_and(|surface| surface != target) {
                    return true;
                }
                dispatch(
                    target,
                    ScrollSample {
                        source,
                        point,
                        phase: ScrollPhase::Cancelled,
                        delta: [0.0; 2],
                        time_ns,
                    },
                );
                false
            });
            surface.is_some()
                && (scroll.recipients.len() == previous_count || !scroll.recipients.is_empty())
        });
    }

    /// The HUD and scene use `screen` in logical pixels. Panel events use panel-local pixels.
    /// Return `InputResponse::consumed` from [`UiTree::dispatch_surface_pointer`]. Scene occluders win exact depth ties.
    /// Coincident panels are tried in slice order. Only a fresh down can acquire ownership.
    /// Motion follows the first held button, and each release follows its own press. Unclaimed
    /// chord presses and wheels can pass to the scene without changing the original owner.
    /// An explicitly phased scroll settles every UI surface it visited, even after the ray leaves it.
    pub fn route(
        &mut self,
        phase: PointerPhase,
        screen: [f32; 2],
        ray: Ray3,
        scene_distance: Option<f32>,
        panels: &[WorldUiPanel<S>],
        mut dispatch: impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool,
    ) -> Option<WorldPointerTarget<S>> {
        if matches!(
            phase,
            PointerPhase::TrackpadScroll(_, _, ScrollPhase::Started)
        ) {
            self.cancel_phased_scroll(&mut dispatch);
            self.phased_scroll = Some(SmallVec::new());
        }
        if let PointerPhase::TrackpadScroll(_, modifiers, scroll_phase) = phase
            && let Some(mut recipients) = self.phased_scroll.take()
        {
            let result = self.route_pointer(
                phase,
                screen,
                ray,
                scene_distance,
                panels,
                track_scroll_recipients(&mut recipients, &mut dispatch),
            );
            let result = self.finish_pointer_route(result, &mut dispatch);
            self.phased_scroll =
                self.finish_scroll_route(result, recipients, scroll_phase, modifiers, dispatch);
            result
        } else {
            let result =
                self.route_pointer(phase, screen, ray, scene_distance, panels, &mut dispatch);
            self.finish_pointer_route(result, dispatch)
        }
    }

    fn finish_pointer_route(
        &mut self,
        result: Result<WorldPointerTarget<S>, RouteFailure>,
        mut dispatch: impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool,
    ) -> Option<WorldPointerTarget<S>> {
        if matches!(result, Err(RouteFailure::Unprojectable)) {
            self.cancel_phased_scroll(&mut dispatch);
            self.cancel_pointer_contacts(dispatch);
        }
        result.ok()
    }

    fn finish_scroll_route(
        &self,
        result: Option<WorldPointerTarget<S>>,
        recipients: ScrollRecipients<S>,
        phase: ScrollPhase,
        modifiers: Modifiers,
        mut dispatch: impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool,
    ) -> Option<ScrollRecipients<S>> {
        if result.is_none() {
            self.finish_scroll(recipients, ScrollPhase::Cancelled, modifiers, &mut dispatch);
        } else if matches!(phase, ScrollPhase::Ended | ScrollPhase::Cancelled) {
            self.finish_scroll(recipients, phase, modifiers, &mut dispatch);
        } else {
            return Some(recipients);
        }
        None
    }

    fn route_pointer(
        &mut self,
        phase: PointerPhase,
        screen: [f32; 2],
        ray: Ray3,
        scene_distance: Option<f32>,
        panels: &[WorldUiPanel<S>],
        mut dispatch: impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool,
    ) -> Result<WorldPointerTarget<S>, RouteFailure> {
        use WorldPointerTarget::{Hud, Panel, Scene};
        let previous = self.owner();
        if previous == Some(Scene)
            && matches!(
                phase,
                PointerPhase::Wheel(..) | PointerPhase::TrackpadScroll(..)
            )
            && dispatch(Hud, self.event(Hud, phase, screen))
        {
            return Ok(Hud);
        }
        let released = match phase {
            PointerPhase::Up(button) => Some(
                self.buttons
                    .iter()
                    .position(|press| press.button == button)
                    .ok_or(RouteFailure::MissingPress)?,
            ),
            PointerPhase::Down(button)
                if self.buttons.iter().any(|press| press.button == button) =>
            {
                return previous.ok_or(RouteFailure::MissingPress);
            }
            _ => None,
        };
        if let Some(target) = released.map(|index| self.buttons[index].owner).or(previous) {
            let point = match target {
                Panel(id) => panels
                    .iter()
                    .find(|panel| panel.id == id)
                    .and_then(|panel| panel.quad.project_capture(ray))
                    .map(|hit| [hit.x, hit.y])
                    .ok_or(RouteFailure::Unprojectable)?,
                Hud | Scene => screen,
            };
            let consumed = dispatch(target, self.event(target, phase, point));
            let (recipient, press_point) = if !consumed
                && target != Scene
                && matches!(
                    phase,
                    PointerPhase::Wheel(..)
                        | PointerPhase::TrackpadScroll(..)
                        | PointerPhase::Down(_)
                ) {
                dispatch(Scene, phase.at(self.pointer, screen));
                (Scene, screen)
            } else {
                (target, point)
            };
            if !matches!(
                phase,
                PointerPhase::Wheel(..) | PointerPhase::TrackpadScroll(..)
            ) {
                for press in self
                    .buttons
                    .iter_mut()
                    .filter(|press| press.owner == target)
                {
                    press.point = point;
                }
            }
            if let PointerPhase::Down(button) = phase {
                self.buttons.push(WorldPress {
                    button,
                    owner: recipient,
                    point: press_point,
                });
            }
            if let Some(index) = released {
                self.buttons.remove(index);
            }
            if previous == Some(target) {
                self.update_hover(target, phase, point, &mut dispatch);
            }
            return Ok(recipient);
        }

        let mut offer = |target, point| {
            if dispatch(target, self.event(target, phase, point)) || target == Scene {
                self.update_hover(target, phase, point, &mut dispatch);
                if let PointerPhase::Down(button) = phase {
                    self.buttons.push(WorldPress {
                        button,
                        owner: target,
                        point,
                    });
                }
                true
            } else {
                if matches!(phase, PointerPhase::Move(_))
                    && self.last.is_some_and(|(previous, _)| previous == target)
                {
                    self.clear_hover(&mut dispatch);
                }
                false
            }
        };
        if offer(Hud, screen) {
            return Ok(Hud);
        }
        for (id, hit) in visible_panel_hits(ray, scene_distance, panels) {
            if offer(Panel(id), [hit.x, hit.y]) {
                return Ok(Panel(id));
            }
        }
        offer(Scene, screen);
        Ok(Scene)
    }

    fn update_hover(
        &mut self,
        target: WorldPointerTarget<S>,
        phase: PointerPhase,
        point: [f32; 2],
        dispatch: &mut impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool,
    ) {
        if matches!(
            phase,
            PointerPhase::Move(_) | PointerPhase::Down(PointerButton::Primary)
        ) {
            if self.last.is_some_and(|(previous, _)| previous != target) {
                self.clear_hover(dispatch);
            }
            self.last = Some((target, point));
        } else if matches!(phase, PointerPhase::Up(PointerButton::Primary))
            && self.last.is_some_and(|(previous, _)| previous == target)
        {
            self.last = Some((target, point));
        }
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
                    .buttons
                    .first()
                    .filter(|press| press.owner == target)
                    .map(|press| press.point)
                    .or_else(|| {
                        self.last
                            .filter(|(owner, _)| *owner == target)
                            .map(|(_, point)| point)
                    })
                    .unwrap_or(point);
                PointerPhase::Move([point[0] - previous[0], point[1] - previous[1]])
            }
            other => other,
        };
        phase.at(self.id(target), point)
    }

    /// Clear hover on ordinary pointer exit. A captured gesture can continue outside the window.
    pub fn leave(&mut self, mut dispatch: impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool) {
        if self.owner() != self.last.map(|(target, _)| target) {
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

    fn finish_scroll(
        &self,
        recipients: ScrollRecipients<S>,
        phase: ScrollPhase,
        modifiers: Modifiers,
        dispatch: &mut impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool,
    ) {
        let event = PointerPhase::TrackpadScroll([0.0; 2], modifiers, phase);
        for (target, point) in recipients {
            dispatch(target, self.event(target, event, point));
        }
    }

    fn cancel_phased_scroll(
        &mut self,
        dispatch: &mut impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool,
    ) {
        if let Some(recipients) = self.phased_scroll.take() {
            self.finish_scroll(
                recipients,
                ScrollPhase::Cancelled,
                Modifiers::default(),
                dispatch,
            );
        }
    }

    fn dispatch_keyed_scroll_cancels(
        &mut self,
        surface: Option<WorldPointerTarget<S>>,
        dispatch: &mut impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool,
    ) {
        let (pointer, ray_id) = (self.pointer, self.ray_id);
        self.cancel_keyed_scroll(surface, None, |target, sample| {
            let id = if matches!(target, WorldPointerTarget::Panel(_)) {
                PointerId::Ray(ray_id)
            } else {
                pointer
            };
            dispatch(target, InputEvent::KeyedScrollCancel { id, sample });
        });
    }

    /// End all gestures on focus loss or platform capture loss.
    /// Keyed scrolls receive `KeyedScrollCancel` with their original source and last sample time.
    pub fn cancel(&mut self, mut dispatch: impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool) {
        self.cancel_phased_scroll(&mut dispatch);
        self.dispatch_keyed_scroll_cancels(None, &mut dispatch);
        self.cancel_pointer_contacts(dispatch);
    }

    fn cancel_pointer_contacts(
        &mut self,
        mut dispatch: impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool,
    ) {
        if self.buttons.is_empty() {
            self.leave(dispatch);
            return;
        }
        if self
            .last
            .is_some_and(|(target, _)| !self.buttons.iter().any(|press| press.owner == target))
        {
            self.clear_hover(&mut dispatch);
        }
        self.last = None;
        for (index, press) in self.buttons.iter().enumerate() {
            let target = press.owner;
            if !self.buttons[..index]
                .iter()
                .any(|prior| prior.owner == target)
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
    /// Other surfaces that received the same scroll source remain active.
    pub fn remove_surface(
        &mut self,
        surface: WorldPointerTarget<S>,
        mut dispatch: impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool,
    ) {
        if let Some(recipients) = &mut self.phased_scroll
            && let Some(index) = recipients.iter().position(|(target, _)| *target == surface)
        {
            let (_, point) = recipients.swap_remove(index);
            let phase = PointerPhase::TrackpadScroll(
                [0.0; 2],
                Modifiers::default(),
                ScrollPhase::Cancelled,
            );
            dispatch(surface, self.event(surface, phase, point));
        }
        self.dispatch_keyed_scroll_cancels(Some(surface), &mut dispatch);
        let hovered = self.last.is_some_and(|(target, _)| target == surface);
        let pressed = self.buttons.len();
        self.buttons.retain(|press| press.owner != surface);
        if self.buttons.len() != pressed {
            self.last = self.last.filter(|(target, _)| *target != surface);
            dispatch(
                surface,
                InputEvent::PointerCancel {
                    id: self.id(surface),
                },
            );
        } else if hovered {
            self.clear_hover(&mut dispatch);
        }
    }
}

fn track_scroll_recipients<S: Copy + Eq>(
    recipients: &mut ScrollRecipients<S>,
    mut dispatch: impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool,
) -> impl FnMut(WorldPointerTarget<S>, InputEvent) -> bool {
    move |target, event| {
        if target != WorldPointerTarget::Scene
            && let Some(pointer) = event.pointer()
            && let PointerPhase::TrackpadScroll(_, modifiers, phase) = pointer.phase
        {
            let known = recipients.iter().position(|(prior, _)| *prior == target);
            let terminal = matches!(phase, ScrollPhase::Ended | ScrollPhase::Cancelled);
            match (terminal, known) {
                (true, Some(index)) => {
                    recipients.swap_remove(index);
                }
                (false, Some(index)) => recipients[index].1 = pointer.point,
                (false, None) => {
                    recipients.push((target, pointer.point));
                    if phase == ScrollPhase::Moved {
                        let started =
                            PointerPhase::TrackpadScroll([0.0; 2], modifiers, ScrollPhase::Started);
                        dispatch(target, started.at(pointer.id, pointer.point));
                    }
                }
                (true, None) => {}
            }
        }
        dispatch(target, event)
    }
}

fn visible_panel_hits<S: Copy>(
    ray: Ray3,
    scene_distance: Option<f32>,
    panels: &[WorldUiPanel<S>],
) -> SmallVec<[(S, WorldUiHit); 4]> {
    let mut hits = SmallVec::<[(S, WorldUiHit); 4]>::new();
    for panel in panels {
        if let Some((hit, false)) = panel.depth_hit(ray, scene_distance) {
            hits.push((panel.id, hit));
        }
    }
    hits.sort_by(|a, b| a.1.distance.total_cmp(&b.1.distance));
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ActionId, InputDeviceId, NodeKind, NodeStyle, PhysicalSequenceId, PointerFilter,
        PseudoState,
    };
    use fret_render::Rect;

    #[test]
    fn panel_occlusion_projection_agrees_with_fresh_pick_and_preserves_capture() {
        use WorldPointerTarget::{Panel, Scene};

        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.set_bounds(root, Rect::new(0.0, 0.0, 100.0, 80.0));
        let panel = WorldUiPanel {
            id: (),
            quad: WorldUiQuad {
                origin: [0.0; 3],
                right: [1.0, 0.0, 0.0],
                down: [0.0, -1.0, 0.0],
                width_px: 100.0,
                height_px: 80.0,
                pixels_per_unit: 100.0,
            },
            cull: Some(WorldUiFace::Back),
        };
        let ray = Ray3 {
            origin: [0.0, 0.0, 4.0],
            dir: [0.0, 0.0, -2.0],
        };
        let mut router = WorldPointerRouter::new(PointerId::Mouse, 3);
        let route = |tree: &mut UiTree, router: &mut WorldPointerRouter<()>, phase, ray, depth| {
            router.route(phase, [0.0; 2], ray, depth, &[panel], |target, event| {
                target == Panel(())
                    && tree
                        .dispatch_surface_pointer(root, event, Default::default())
                        .consumed
            })
        };
        let down = PointerPhase::Down(PointerButton::Primary);
        let up = PointerPhase::Up(PointerButton::Primary);
        assert!(panel.project_occlusion(&mut tree, root, ray, Some(2.0)));
        assert_eq!(tree.state_attr(root, "data-occluded"), Some("true"));
        assert!(!panel.project_occlusion(&mut tree, root, ray, Some(1.0)));
        assert_eq!(
            route(&mut tree, &mut router, down, ray, Some(2.0)),
            Some(Scene)
        );
        assert_eq!(
            route(&mut tree, &mut router, up, ray, Some(2.0)),
            Some(Scene)
        );
        assert!(panel.project_occlusion(&mut tree, root, ray, Some(f32::NAN)));
        assert_eq!(tree.state_attr(root, "data-occluded"), None);
        assert_eq!(
            route(&mut tree, &mut router, down, ray, Some(3.0)),
            Some(Panel(()))
        );

        assert!(panel.project_occlusion(&mut tree, root, ray, Some(1.0)));
        assert_eq!(
            route(&mut tree, &mut router, up, ray, Some(1.0)),
            Some(Panel(()))
        );
        assert!(tree.pointer_capture(PointerId::Ray(3)).is_none());
        let miss = Ray3 {
            origin: [1.0, 0.0, 4.0],
            ..ray
        };
        assert!(panel.project_occlusion(&mut tree, root, miss, Some(1.0)));
        assert_eq!(tree.state_attr(root, "data-occluded"), None);
        assert_eq!(
            route(&mut tree, &mut router, down, miss, Some(1.0)),
            Some(Scene)
        );
    }

    #[test]
    fn pointer_verdict_uses_press_owner_through_a_scene_orbit() {
        use WorldPointerTarget::{Hud, Scene};

        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                pointer_filter: PointerFilter::IgnoreSelf,
                ..Default::default()
            },
        );
        let hud = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        tree.set_bounds(root, Rect::new(0.0, 0.0, 100.0, 80.0));
        tree.set_bounds(hud, Rect::new(0.0, 0.0, 50.0, 80.0));
        tree.set_click_action(hud, Some(ActionId(1)));
        let ray = Ray3 {
            origin: [0.0; 3],
            dir: [0.0, 0.0, -1.0],
        };
        let mut router = WorldPointerRouter::<()>::new(PointerId::Mouse, 3);
        let attempted_hud_events = std::cell::Cell::new(0);
        let route = |tree: &mut UiTree, router: &mut WorldPointerRouter<()>, phase, x| {
            router.route(phase, [x, 30.0], ray, None, &[], |target, event| {
                target == Hud && {
                    if !matches!(event, InputEvent::PointerLeave { .. }) {
                        attempted_hud_events.set(attempted_hud_events.get() + 1);
                    }
                    tree.dispatch_surface_pointer(root, event, Default::default())
                        .consumed
                }
            })
        };
        let motion = PointerPhase::Move([0.0; 2]);
        assert_eq!(router.pointer_verdict(), PointerVerdict::PassThrough);
        assert_eq!(route(&mut tree, &mut router, motion, 25.0), Some(Hud));
        assert_eq!(router.pointer_verdict(), PointerVerdict::HoverPassive);
        assert!(tree.pseudo_state(hud).contains(PseudoState::HOVERED));
        assert_eq!(
            route(
                &mut tree,
                &mut router,
                PointerPhase::Down(PointerButton::Secondary),
                75.0
            ),
            Some(Scene)
        );
        assert_eq!(router.pointer_verdict(), PointerVerdict::PassThrough);
        let fresh_hud_events = attempted_hud_events.get();
        assert_eq!(route(&mut tree, &mut router, motion, 25.0), Some(Scene));
        assert!(
            !tree
                .pseudo_state(hud)
                .intersects(PseudoState::HOVERED | PseudoState::ACTIVE)
        );
        assert_eq!(
            route(
                &mut tree,
                &mut router,
                PointerPhase::Up(PointerButton::Secondary),
                25.0
            ),
            Some(Scene)
        );
        assert_eq!(attempted_hud_events.get(), fresh_hud_events);
        assert!(tree.drain_actions().next().is_none());
        assert_eq!(router.pointer_verdict(), PointerVerdict::PassThrough);
        assert_eq!(
            route(
                &mut tree,
                &mut router,
                PointerPhase::Down(PointerButton::Primary),
                25.0
            ),
            Some(Hud)
        );
        assert_eq!(
            router.pointer_verdict(),
            PointerVerdict::CapturedInteractive
        );
        assert_eq!(route(&mut tree, &mut router, motion, 75.0), Some(Hud));
        assert_eq!(
            router.pointer_verdict(),
            PointerVerdict::CapturedInteractive
        );
        assert_eq!(
            route(
                &mut tree,
                &mut router,
                PointerPhase::Up(PointerButton::Primary),
                75.0
            ),
            Some(Hud)
        );
        assert_ne!(
            router.pointer_verdict(),
            PointerVerdict::CapturedInteractive
        );
    }

    #[test]
    fn physical_scroll_ends_on_each_visited_panel_without_ending_another_device() {
        use WorldPointerTarget::{Hud, Panel, Scene};

        let panels = [-1.0, 1.0].map(|x| WorldUiPanel {
            id: if x < 0.0 { 1 } else { 2 },
            quad: WorldUiQuad {
                origin: [x, 0.0, 0.0],
                right: [1.0, 0.0, 0.0],
                down: [0.0, -1.0, 0.0],
                width_px: 100.0,
                height_px: 100.0,
                pixels_per_unit: 100.0,
            },
            cull: None,
        });
        let source = |device| ScrollSourceId {
            device: InputDeviceId(device),
            pointer: PointerId::Mouse,
            sequence: PhysicalSequenceId(1),
        };
        let first = source(1);
        let second = source(2);
        let mut router = WorldPointerRouter::new(PointerId::Mouse, 7);
        let mut events = Vec::new();
        let mut route = |source, phase, x, time_ns| {
            router.route_scroll_sample(
                ScrollSample {
                    source,
                    phase,
                    time_ns,
                    point: [30.0; 2],
                    delta: [0.0, 10.0],
                },
                Modifiers::default(),
                Ray3 {
                    origin: [x, 0.0, 2.0],
                    dir: [0.0, 0.0, -1.0],
                },
                None,
                &panels,
                |target, event, sample| {
                    let sample = sample.unwrap();
                    assert_eq!(sample.source, source);
                    assert_eq!(sample.time_ns, time_ns);
                    if matches!(target, Panel(_)) {
                        assert_eq!(event.pointer_id(), Some(PointerId::Ray(7)));
                        assert_eq!(sample.point, [50.0; 2]);
                    }
                    events.push((target, sample));
                    matches!(target, Panel(_))
                },
            )
        };
        assert_eq!(route(first, ScrollPhase::Started, -1.0, 1), Some(Panel(1)));
        assert_eq!(route(second, ScrollPhase::Started, 1.0, 2), Some(Panel(2)));
        assert_eq!(route(first, ScrollPhase::Moved, 1.0, 3), Some(Panel(2)));
        assert_eq!(route(first, ScrollPhase::Ended, 3.0, 4), Some(Scene));
        assert_eq!(route(first, ScrollPhase::Moved, -1.0, 5), Some(Panel(1)));
        assert_eq!(route(first, ScrollPhase::Ended, 3.0, 6), Some(Scene));
        for time_ns in [4, 6] {
            for target in [Hud, Panel(1), Panel(2)] {
                assert_eq!(
                    events
                        .iter()
                        .filter(|&&(recipient, sample)| {
                            recipient == target
                                && sample.source == first
                                && sample.phase == ScrollPhase::Ended
                                && sample.time_ns == time_ns
                        })
                        .count(),
                    1
                );
            }
        }
        assert!(events.iter().all(|&(_, sample)| sample.source != second || sample.phase == ScrollPhase::Started));
        let mut cancelled = Vec::new();
        router.cancel_scroll_samples(None, 7, |target, sample| {
            assert_eq!(sample.source, second);
            assert_eq!(sample.phase, ScrollPhase::Cancelled);
            cancelled.push(target);
        });
        assert_eq!(cancelled, [Hud, Panel(2)]);
    }
}
