//! World-relative threat bearings and caller-timed reticle feedback.

use crate::{seconds, unit, unit_direction};

const MERGE_DEG: f32 = 15.0;

#[derive(Debug, Clone, Copy)]
struct Threat {
    /// X/Z projection of the reported world direction.
    world_origin_dir: [f32; 2],
    strength: f32,
    hits: u32,
    lifetime: f32,
    remaining: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThreatProjection {
    /// Clockwise from the camera's horizontal forward direction, in radians.
    pub bearing_rad: f32,
    pub strength: f32,
    pub hits: u32,
    pub alpha: f32,
}

/// Fixed slots with stable indices until expiry or replacement. Space is allocated at creation.
#[derive(Debug)]
pub struct ThreatRing {
    slots: Box<[Option<Threat>]>,
}

impl ThreatRing {
    pub fn new(capacity: usize) -> Self {
        Self {
            slots: vec![None; capacity].into_boxed_slice(),
        }
    }

    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// Records a direction from the player toward the source in a right-handed Y-up world.
    /// A merge refreshes the nearest 15-degree sector around its original direction.
    /// A full pool replaces the slot closest to expiry, breaking ties by slot index.
    pub fn record(
        &mut self,
        world_origin_dir: [f32; 3],
        strength: f32,
        lifetime_secs: f32,
    ) -> Option<usize> {
        let direction = horizontal(world_origin_dir)?;
        let lifetime = seconds(lifetime_secs);
        if lifetime == 0.0 {
            return None;
        }
        let threshold = MERGE_DEG.to_radians().cos() - f32::EPSILON;
        let mut merge = None;
        let mut best_dot = threshold;
        let mut vacant = None;
        let mut replacement = None;
        let mut earliest = f32::INFINITY;
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(threat) = slot else {
                vacant.get_or_insert(index);
                continue;
            };
            let alignment = dot(threat.world_origin_dir, direction);
            if alignment >= threshold && (merge.is_none() || alignment > best_dot) {
                best_dot = alignment;
                merge = Some(index);
            }
            if threat.remaining < earliest {
                earliest = threat.remaining;
                replacement = Some(index);
            }
        }
        let strength = unit(strength);
        if let Some(index) = merge
            && let Some(threat) = &mut self.slots[index]
        {
            threat.hits = threat.hits.saturating_add(1);
            threat.strength = threat.strength.max(strength);
            threat.remaining = threat.remaining.max(lifetime);
            threat.lifetime = threat.remaining;
            return Some(index);
        }
        let index = vacant.or(replacement)?;
        self.slots[index] = Some(Threat {
            world_origin_dir: direction,
            strength,
            hits: 1,
            lifetime,
            remaining: lifetime,
        });
        Some(index)
    }

    pub fn tick(&mut self, dt: f32) {
        let dt = seconds(dt);
        for slot in &mut self.slots {
            if let Some(threat) = slot {
                threat.remaining -= dt;
                if threat.remaining <= 0.0 {
                    *slot = None;
                }
            }
        }
    }

    /// Samples the current camera yaw once. A vertical forward vector has no defined yaw.
    pub fn projections(
        &self,
        camera_forward: [f32; 3],
    ) -> impl ExactSizeIterator<Item = Option<ThreatProjection>> + '_ {
        let forward = horizontal(camera_forward);
        self.slots.iter().map(move |slot| {
            let forward = forward?;
            let threat = (*slot)?;
            let right = [-forward[1], forward[0]];
            Some(ThreatProjection {
                bearing_rad: dot(right, threat.world_origin_dir)
                    .atan2(dot(forward, threat.world_origin_dir)),
                strength: threat.strength,
                hits: threat.hits,
                alpha: threat.remaining / threat.lifetime,
            })
        })
    }

    pub fn project(&self, slot: usize, camera_forward: [f32; 3]) -> Option<ThreatProjection> {
        self.projections(camera_forward).nth(slot).flatten()
    }
}

fn horizontal([x, y, z]: [f32; 3]) -> Option<[f32; 2]> {
    y.is_finite().then(|| unit_direction([x, z])).flatten()
}

fn dot(a: [f32; 2], b: [f32; 2]) -> f32 {
    a[0] * b[0] + a[1] * b[1]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitmarkerKind {
    Normal,
    Crit,
    Armor,
    Kill,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitmarkerProjection {
    pub kind: HitmarkerKind,
    pub alpha: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct Hitmarker {
    kind: HitmarkerKind,
    total_secs: f32,
    remaining_secs: f32,
}

impl Hitmarker {
    pub fn new(kind: HitmarkerKind, lifetime_secs: f32) -> Option<Self> {
        let total_secs = seconds(lifetime_secs);
        (total_secs > 0.0).then_some(Self {
            kind,
            total_secs,
            remaining_secs: total_secs,
        })
    }

    pub fn tick(&mut self, dt: f32) {
        self.remaining_secs = (self.remaining_secs - seconds(dt)).max(0.0);
    }

    pub fn project(&self) -> Option<HitmarkerProjection> {
        (self.remaining_secs > 0.0).then_some(HitmarkerProjection {
            kind: self.kind,
            alpha: self.remaining_secs / self.total_secs,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MuzzleParallax {
    /// Camera-space offset from the center ray, in +X right and +Y up coordinates.
    pub lateral_offset: [f32; 2],
    /// Positive forward distance, in the same units as the lateral offset.
    pub forward_depth: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReticleProjection {
    /// Radius in logical pixels for the supplied angular half-spread.
    pub spread_radius: f32,
    /// Logical pixel offset from viewport center, with +Y down.
    pub center_offset: [f32; 2],
    pub hitmarker: Option<HitmarkerProjection>,
}

#[derive(Debug, Default)]
pub struct DynamicReticle {
    hitmarker: Option<Hitmarker>,
}

impl DynamicReticle {
    pub fn show_hit(&mut self, kind: HitmarkerKind, lifetime_secs: f32) -> bool {
        let Some(hit) = Hitmarker::new(kind, lifetime_secs) else {
            return false;
        };
        self.hitmarker = Some(hit);
        true
    }

    pub fn tick(&mut self, dt: f32) {
        if let Some(hit) = &mut self.hitmarker {
            hit.tick(dt);
            if hit.project().is_none() {
                self.hitmarker = None;
            }
        }
    }

    /// `fov_y_deg` is a full vertical FOV, clamped to `[1, 179]` degrees.
    /// The muzzle offset is limited to the viewport. A nonpositive depth leaves it centered.
    pub fn project(
        &self,
        fov_y_deg: f32,
        viewport: [f32; 2],
        spread_half_angle_deg: f32,
        muzzle: Option<MuzzleParallax>,
    ) -> Option<ReticleProjection> {
        if !fov_y_deg.is_finite()
            || !spread_half_angle_deg.is_finite()
            || !viewport
                .into_iter()
                .all(|extent| extent.is_finite() && extent > 0.0)
        {
            return None;
        }
        let half_fov = f64::from(fov_y_deg.clamp(1.0, 179.0)) * 0.5;
        let focal_length = f64::from(viewport[1]) * 0.5 / half_fov.to_radians().tan();
        let spread = f64::from(spread_half_angle_deg.clamp(0.0, 89.5));
        let spread_radius = (focal_length * spread.to_radians().tan()).min(f64::from(f32::MAX));
        let center_offset = muzzle
            .filter(|muzzle| {
                seconds(muzzle.forward_depth) > 0.0
                    && muzzle.lateral_offset.into_iter().all(f32::is_finite)
            })
            .map_or([0.0; 2], |muzzle| {
                let [x, y] = muzzle.lateral_offset;
                let factor = focal_length / f64::from(muzzle.forward_depth);
                std::array::from_fn(|axis| {
                    let limit = f64::from(viewport[axis]) * 0.5;
                    (f64::from([x, -y][axis]) * factor).clamp(-limit, limit) as f32
                })
            });
        Some(ReticleProjection {
            spread_radius: spread_radius as f32,
            center_offset,
            hitmarker: self.hitmarker.as_ref().and_then(Hitmarker::project),
        })
    }
}
