//! Deterministic UI particles in surface-local logical pixels, advanced on host time.

mod physics;
mod projection;
mod spawn;

pub use physics::ForceField;
pub use projection::ParticleGpuInstance;
pub use spawn::{
    ColorCurve, CurveEase, EmitterConfig, EmitterShape, ParticleInit, ParticleRng, RangeF32,
    ScalarCurve,
};

use std::{collections::VecDeque, f64::consts::TAU};

use crate::{seconds, unit};

/// Behavior when all particle slots are occupied.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum OverflowPolicy {
    /// Reuse the slot of the earliest surviving spawn, including equal-age particles.
    #[default]
    EvictOldest,
    DropNew,
}

/// Host-selected accessibility policy for new spawns.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub enum ReducedMotionPolicy {
    #[default]
    Full,
    /// Scale burst counts down and reduce continuous emission rates.
    ScaleCount(f32),
    /// Replace each nonempty burst with one stationary fade at the emitter origin.
    StaticFlash { duration: f32 },
    /// Clear active particles immediately and pause all spawning.
    Skip,
}

impl ReducedMotionPolicy {
    fn rate_scale(self) -> f32 {
        match self {
            Self::Full => 1.0,
            Self::ScaleCount(scale) => unit(finite(scale)),
            Self::StaticFlash { duration } => f32::from(seconds(duration) > 0.0),
            Self::Skip => 0.0,
        }
    }

    fn burst_count(self, count: usize) -> usize {
        match self.rate_scale() {
            0.0 => 0,
            1.0 => count,
            scale => (count as f64 * f64::from(scale)) as usize,
        }
    }
}

/// Appearance of a projected particle.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub enum ParticleShape {
    #[default]
    SoftDisc,
    HardDisc,
    /// Thickness as a fraction of the outer radius, in `[0, 1]`.
    Ring {
        thickness: f32,
    },
    Diamond,
    /// Number of tips, clamped to `3..=16`.
    Star {
        points: u8,
    },
    Glow,
    Quad,
    /// Row-major frames within the UV rectangle, starting at the top left.
    Flipbook {
        uv_rect: [f32; 4],
        cols: u16,
        rows: u16,
        fps: f32,
        looping: bool,
    },
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ParticleBlend {
    #[default]
    Alpha,
    Additive,
}

/// Live particle state. A step hook can edit its motion or appearance in place.
#[derive(Debug)]
pub struct Particle {
    pub position: [f32; 2],
    pub velocity: [f32; 2],
    pub lifetime: f32,
    pub size: f32,
    pub aspect_ratio: f32,
    pub rotation_rad: f32,
    pub angular_velocity_rad: f32,
    pub size_curve: ScalarCurve,
    pub color_curve: ColorCurve,
    pub particle_shape: ParticleShape,
    pub blend: ParticleBlend,
    pub align_to_velocity: bool,
    pub user_data: u32,
    age: f64,
    arrived: bool,
    static_flash: bool,
}

impl Particle {
    fn new(init: ParticleInit, policy: ReducedMotionPolicy) -> Option<Self> {
        let flash = match policy {
            ReducedMotionPolicy::StaticFlash { duration } => Some(seconds(duration)),
            _ => None,
        };
        let lifetime = flash.unwrap_or_else(|| seconds(init.lifetime));
        if lifetime == 0.0 || !init.position.into_iter().all(f32::is_finite) {
            return None;
        }
        Some(Self {
            position: init.position,
            velocity: if flash.is_some() {
                [0.0; 2]
            } else {
                init.velocity.map(finite)
            },
            lifetime,
            size: seconds(init.size),
            aspect_ratio: seconds(init.aspect_ratio),
            rotation_rad: finite(init.rotation_rad),
            angular_velocity_rad: finite(init.angular_velocity_rad),
            size_curve: init.size_curve,
            color_curve: init.color_curve,
            particle_shape: init.particle_shape,
            blend: init.blend,
            align_to_velocity: flash.is_none() && init.align_to_velocity,
            user_data: init.user_data,
            age: 0.0,
            arrived: false,
            static_flash: flash.is_some(),
        })
    }

    /// Seconds since spawning.
    pub fn age(&self) -> f32 {
        self.age as f32
    }

    /// Fraction of the particle lifetime elapsed.
    pub fn progress(&self) -> f32 {
        unit((self.age / f64::from(self.lifetime)) as f32)
    }
}

/// The first arrival of a particle at any attraction field, with the host's spawn tag.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParticleArrival {
    pub position: [f32; 2],
    pub user_data: u32,
}

/// Continuous emission driven by the host's elapsed seconds.
#[derive(Debug, Clone)]
pub struct ParticleEmitter {
    pub config: EmitterConfig,
    pub rate_per_sec: f32,
    pub enabled: bool,
    /// Total running time in seconds. A `None` duration keeps emitting until disabled.
    pub duration: Option<f32>,
    elapsed: f64,
    fractional: f64,
}

impl ParticleEmitter {
    pub fn new(config: EmitterConfig, rate_per_sec: f32) -> Self {
        Self {
            config,
            rate_per_sec,
            enabled: true,
            duration: None,
            elapsed: 0.0,
            fractional: 0.0,
        }
    }

    pub fn with_duration(mut self, duration: f32) -> Self {
        self.duration = Some(duration);
        self
    }

    pub fn needs_frame(&self) -> bool {
        self.enabled && seconds(self.rate_per_sec) > 0.0 && self.remaining() > 0.0
    }

    /// Reports whether stepping this emitter into `pool` can still emit particles,
    /// accounting for pool capacity and its active [`ReducedMotionPolicy`].
    pub fn needs_frame_for(&self, pool: &UiParticlePool) -> bool {
        self.needs_frame_with_policy(pool.reduced_motion, pool.capacity())
    }

    /// Reports whether this emitter can still emit under `policy` into a pool of `capacity`.
    pub fn needs_frame_with_policy(&self, policy: ReducedMotionPolicy, capacity: usize) -> bool {
        capacity > 0 && policy.rate_scale() > 0.0 && self.needs_frame()
    }

    /// Advance a caller-owned emitter. At most one pool capacity can be spawned per step.
    /// A suspended emitter preserves its duration and fractional count.
    pub fn step_into(&mut self, pool: &mut UiParticlePool, dt: f32) -> usize {
        let count = self.advance(seconds(dt), pool.reduced_motion, pool.capacity());
        pool.emit(&self.config, count)
    }

    fn remaining(&self) -> f64 {
        self.duration.map_or(f64::INFINITY, |duration| {
            (f64::from(seconds(duration)) - self.elapsed).max(0.0)
        })
    }

    fn advance(&mut self, dt: f32, policy: ReducedMotionPolicy, capacity: usize) -> usize {
        if !self.needs_frame_with_policy(policy, capacity) {
            return 0;
        }
        let scale = policy.rate_scale();
        let dt = f64::from(dt).min(self.remaining());
        self.elapsed += dt;
        let emission = self.fractional + dt * f64::from(self.rate_per_sec) * f64::from(scale);
        self.fractional = emission.fract();
        (emission as usize).min(capacity)
    }
}

/// Fixed-capacity storage with stable spawn order and caller-injected time.
///
/// Construction reserves the particle slots, index queues, and arrival buffer.
/// Hosts may register emitters before animation starts, or step their own emitters
/// and combine their [`ParticleEmitter::needs_frame_for`] results with the pool's.
#[derive(Debug)]
pub struct UiParticlePool {
    particles: Box<[Option<Particle>]>,
    active: VecDeque<usize>,
    vacant: Vec<usize>,
    arrivals: Vec<ParticleArrival>,
    emitters: Vec<ParticleEmitter>,
    rng: ParticleRng,
    overflow: OverflowPolicy,
    reduced_motion: ReducedMotionPolicy,
}

impl UiParticlePool {
    pub fn with_capacity(capacity: usize, seed: u64) -> Self {
        Self {
            particles: std::iter::repeat_with(|| None).take(capacity).collect(),
            active: VecDeque::with_capacity(capacity),
            vacant: (0..capacity).rev().collect(),
            arrivals: Vec::with_capacity(capacity),
            emitters: Vec::new(),
            rng: ParticleRng::seed(seed),
            overflow: OverflowPolicy::default(),
            reduced_motion: ReducedMotionPolicy::default(),
        }
    }

    pub fn capacity(&self) -> usize {
        self.particles.len()
    }

    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    pub fn is_active(&self) -> bool {
        !self.active.is_empty()
    }

    pub fn needs_frame(&self) -> bool {
        self.is_active()
            || self
                .emitters
                .iter()
                .any(|emitter| emitter.needs_frame_for(self))
    }

    pub fn set_overflow_policy(&mut self, policy: OverflowPolicy) {
        self.overflow = policy;
    }

    pub fn set_reduced_motion_policy(&mut self, policy: ReducedMotionPolicy) {
        self.reduced_motion = policy;
        if policy == ReducedMotionPolicy::Skip {
            for index in self.active.drain(..) {
                self.particles[index] = None;
                self.vacant.push(index);
            }
        }
    }

    /// Register an emitter that the pool advances after stepping existing particles.
    pub fn add_emitter(&mut self, emitter: ParticleEmitter) {
        self.emitters.push(emitter);
    }

    pub fn emitters_mut(&mut self) -> &mut [ParticleEmitter] {
        &mut self.emitters
    }

    /// Active particles in oldest-to-newest paint order.
    pub fn particles(&self) -> impl ExactSizeIterator<Item = &Particle> {
        self.active.iter().map(|&index| {
            self.particles[index]
                .as_ref()
                .expect("active index has a particle")
        })
    }

    /// Spawn a configured burst. Returns the number admitted, including replacements.
    pub fn emit_burst(&mut self, count: usize, config: &EmitterConfig) -> usize {
        self.emit(config, self.reduced_motion.burst_count(count))
    }

    fn emit(&mut self, config: &EmitterConfig, count: usize) -> usize {
        let flash = matches!(self.reduced_motion, ReducedMotionPolicy::StaticFlash { .. });
        self.spawn(count, |rng, _| config.sample(rng, flash))
    }

    /// Generate initial conditions in request order using the pool's seeded RNG.
    /// Indices start at zero for each burst. A dropped request does not call `init`.
    pub fn spawn_with(
        &mut self,
        count: usize,
        mut init: impl FnMut(&mut ParticleRng, usize) -> ParticleInit,
    ) -> usize {
        self.spawn(self.reduced_motion.burst_count(count), |rng, index| {
            Some(init(rng, index))
        })
    }

    fn spawn(
        &mut self,
        count: usize,
        mut init: impl FnMut(&mut ParticleRng, usize) -> Option<ParticleInit>,
    ) -> usize {
        if self.capacity() == 0 {
            return 0;
        }
        let count = match self.reduced_motion {
            ReducedMotionPolicy::StaticFlash { .. } => count.min(1),
            _ => count,
        };
        let mut admitted = 0;
        for index in 0..count {
            if self.vacant.is_empty() && self.overflow == OverflowPolicy::DropNew {
                break;
            }
            let Some(particle) = init(&mut self.rng, index)
                .and_then(|init| Particle::new(init, self.reduced_motion))
            else {
                continue;
            };
            if let Some(slot) = self.vacant.pop().or_else(|| self.active.pop_front()) {
                self.particles[slot] = Some(particle);
                self.active.push_back(slot);
                admitted += 1;
            }
        }
        admitted
    }

    pub fn step(&mut self, dt: f32, fields: &[ForceField]) {
        self.step_with(dt, fields, |_, _| {});
    }

    /// Apply fields, run the hook, then integrate motion and collect arrivals. The
    /// hook receives time clipped to the particle's remaining life. Static flashes
    /// only advance their fade. Pool-owned emitters spawn at the end of the step.
    pub fn step_with(
        &mut self,
        dt: f32,
        fields: &[ForceField],
        mut update: impl FnMut(&mut Particle, f32),
    ) {
        let dt = seconds(dt);
        if dt == 0.0 {
            return;
        }
        let capacity = self.capacity();
        let mut expired = false;
        for &index in &self.active {
            let particle = self.particles[index]
                .as_mut()
                .expect("active index has a particle");
            let (alive, arrival) = particle.advance(dt, fields, &mut update);
            if let Some(arrival) = arrival.filter(|_| self.arrivals.len() < capacity) {
                self.arrivals.push(arrival);
            }
            if !alive {
                particle.lifetime = 0.0;
                expired = true;
            }
        }
        // Compact after the callbacks so unwinding leaves the slot indices intact.
        if expired {
            self.active.retain(|&index| {
                if self.particles[index]
                    .as_ref()
                    .is_some_and(|particle| particle.lifetime > 0.0)
                {
                    return true;
                }
                self.particles[index] = None;
                self.vacant.push(index);
                false
            });
        }
        for index in 0..self.emitters.len() {
            let emitter = &mut self.emitters[index];
            let count = emitter.advance(dt, self.reduced_motion, capacity);
            if count > 0 {
                let config = emitter.config;
                self.emit(&config, count);
            }
        }
    }

    /// Consume queued receipts in collection order. Up to `capacity()` receipts can
    /// wait for the host, with earlier receipts taking priority when the buffer is full.
    pub fn drain_arrivals(&mut self) -> impl ExactSizeIterator<Item = ParticleArrival> + '_ {
        self.arrivals.drain(..)
    }
}

fn finite(value: f32) -> f32 {
    if value.is_finite() { value } else { 0.0 }
}

fn add([ax, ay]: [f32; 2], [bx, by]: [f32; 2]) -> [f32; 2] {
    [ax + bx, ay + by]
}

fn sub([ax, ay]: [f32; 2], [bx, by]: [f32; 2]) -> [f32; 2] {
    [ax - bx, ay - by]
}

fn scale([x, y]: [f32; 2], amount: f32) -> [f32; 2] {
    [x * amount, y * amount]
}

fn rotation_after(rotation: f32, rate: f32, dt: f32) -> f32 {
    let rotation = f64::from(finite(rotation));
    let delta = f64::from(finite(rate)) * f64::from(dt);
    ((rotation + delta) % TAU) as f32
}
