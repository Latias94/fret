#![forbid(unsafe_code)]

use std::{f32::consts::LN_2, hint::black_box};

use fret_game::{
    materials::{GAME_MATERIAL_RECIPES, UI_PARTICLES, UI_PARTICLES_PARAMS, UiParticlesParams},
    particles::{
        ColorCurve, CurveEase, EmitterConfig, EmitterShape, ForceField, OverflowPolicy, Particle,
        ParticleArrival, ParticleBlend, ParticleEmitter, ParticleGpuInstance, ParticleInit,
        ParticleRng, ParticleShape, RangeF32, ReducedMotionPolicy, ScalarCurve, UiParticlePool,
    },
};
use fret_render::{
    BorderWidths, Color, Corners, DrawCmd, DrawList, MaterialId, Rect, TextureId, UvRect,
};

const BOUNDS: Rect = Rect::new(0.0, 0.0, 200.0, 200.0);

fn record(pool: &UiParticlePool) -> [f32; 16] {
    let mut bytes = Vec::new();
    assert_eq!(pool.append_gpu_bytes(&mut bytes), 1);
    assert_eq!(bytes.len(), 64);
    std::array::from_fn(|word| {
        f32::from_le_bytes(bytes[word * 4..word * 4 + 4].try_into().unwrap())
    })
}

fn close(actual: f32, expected: f32) {
    assert!((actual - expected).abs() < 1e-5, "{actual} != {expected}");
}

fn tags(pool: &UiParticlePool) -> Vec<u32> {
    pool.particles()
        .map(|particle| particle.user_data)
        .collect()
}

#[test]
fn seeded_simulations_produce_identical_uploads() {
    fn simulate(seed: u64) -> Vec<u8> {
        let mut pool = UiParticlePool::with_capacity(12, seed);
        let sparks = EmitterConfig::spark_burst([30.0, 50.0]);
        assert_eq!(pool.emit_burst(16, &sparks), 16);
        pool.step(0.05, &[]);
        let mut bytes = Vec::new();
        assert_eq!(pool.append_gpu_bytes(&mut bytes), 12);
        assert_eq!(bytes.len(), 12 * size_of::<ParticleGpuInstance>());
        bytes
    }

    assert_eq!(ParticleRng::seed(0).next_u64(), 0xe220_a839_7b1d_cdaf);
    assert_eq!(simulate(42), simulate(42));
    assert_ne!(simulate(42), simulate(43));
}

#[test]
fn rng_samples_stay_in_their_ranges() {
    let mut rng = ParticleRng::seed(53);
    for _ in 0..96 {
        assert!((-6.0..=2.0).contains(&rng.range_f32(2.0, -6.0)));
        assert_eq!(rng.range_f32(4.0, 4.0), 4.0);
        let [x, y] = rng.unit_circle();
        close(x.hypot(y), 1.0);
        let [x, y] = rng.unit_disc();
        assert!(x.hypot(y) <= 1.000_001);
        let [x, y] = rng.ring(7.0, 3.0);
        assert!((3.0..=7.0).contains(&x.hypot(y)));
    }
}

#[test]
fn overflow_policies_keep_a_stable_birth_order_after_expiry() {
    let mut pool = UiParticlePool::with_capacity(3, 2);
    assert_eq!(
        pool.spawn_with(3, |_, i| ParticleInit {
            lifetime: if i == 1 { 0.125 } else { 1.0 },
            user_data: i as u32,
            ..Default::default()
        }),
        3
    );
    pool.step(0.25, &[]);
    assert_eq!(tags(&pool), [0, 2]);
    let spawn = |user_data| ParticleInit {
        user_data,
        ..Default::default()
    };
    pool.set_overflow_policy(OverflowPolicy::DropNew);
    assert_eq!(
        pool.spawn_with(4, |_, i| {
            assert_eq!(i, 0);
            spawn(3)
        }),
        1
    );
    assert_eq!(tags(&pool), [0, 2, 3]);
    pool.set_overflow_policy(OverflowPolicy::EvictOldest);
    assert_eq!(
        pool.spawn_with(1, |_, _| ParticleInit {
            lifetime: f32::NAN,
            ..spawn(9)
        }),
        0
    );
    assert_eq!(pool.spawn_with(2, |_, i| spawn(4 + i as u32)), 2);
    assert_eq!(tags(&pool), [3, 4, 5]);

    let mut empty = UiParticlePool::with_capacity(0, 0);
    assert_eq!(empty.spawn_with(1, |_, _| panic!("no slots")), 0);
    assert!(!empty.needs_frame());
}

#[test]
fn declarative_emitter_shapes_sample_their_geometry() {
    let center = [10.0, 12.0];
    let rect = Rect::new(4.0, 8.0, 12.0, 8.0);
    let shapes = [
        EmitterShape::Point(center),
        EmitterShape::Circle {
            center,
            radius: 8.0,
        },
        EmitterShape::Ring {
            center,
            inner_radius: 4.0,
            outer_radius: 8.0,
        },
        EmitterShape::RectEdge(rect),
        EmitterShape::RectArea(rect),
        EmitterShape::Line {
            start: [0.0, 2.0],
            end: [8.0, 6.0],
        },
    ];
    for shape in shapes {
        let mut pool = UiParticlePool::with_capacity(48, 11);
        let config = EmitterConfig {
            shape,
            radial_velocity: RangeF32::constant(3.0),
            ..Default::default()
        };
        assert_eq!(pool.emit_burst(48, &config), 48);
        for particle in pool.particles() {
            let [x, y] = particle.position;
            let [vx, vy] = particle.velocity;
            let radius = (x - center[0]).hypot(y - center[1]);
            close(vx.hypot(vy), 3.0);
            match shape {
                EmitterShape::Point(_) => assert_eq!(particle.position, center),
                EmitterShape::Circle { .. } => assert!(radius <= 8.0),
                EmitterShape::Ring { .. } => {
                    assert!((4.0..=8.0).contains(&radius));
                    close(vx * (y - center[1]) - vy * (x - center[0]), 0.0);
                    assert!(vx * (x - center[0]) + vy * (y - center[1]) > 0.0);
                }
                EmitterShape::RectEdge(_) => {
                    assert!(rect.contains(x, y));
                    assert!(x == 4.0 || x == 16.0 || y == 8.0 || y == 16.0);
                }
                EmitterShape::RectArea(_) => assert!(rect.contains(x, y)),
                EmitterShape::Line { .. } => {
                    assert!((0.0..=8.0).contains(&x));
                    close(y, 2.0 + x * 0.5);
                }
            }
        }
    }
}

#[test]
fn custom_spawn_and_step_integrate_after_gravity_and_drag() {
    let mut pool = UiParticlePool::with_capacity(2, 49);
    assert_eq!(
        pool.spawn_with(2, |rng, i| ParticleInit {
            position: [4.0 * i as f32, rng.range_f32(7.0, 7.0)],
            velocity: [4.0, 0.0],
            angular_velocity_rad: 2.0,
            lifetime: 2.0,
            ..Default::default()
        }),
        2
    );
    let fields = [
        ForceField::Gravity([0.0, 4.0]),
        ForceField::LinearDrag(LN_2 * 2.0),
    ];
    pool.step_with(0.5, &fields, |particle: &mut Particle, dt| {
        assert_eq!(dt, 0.5);
        assert_eq!(particle.velocity, [2.0, 1.0]);
        particle.velocity[0] += 2.0;
        particle.user_data = 17;
    });
    for (index, particle) in pool.particles().enumerate() {
        assert_eq!(particle.position, [2.0 + 4.0 * index as f32, 7.5]);
        assert_eq!(particle.rotation_rad, 1.0);
        assert_eq!(particle.age(), 0.5);
        assert_eq!(particle.user_data, 17);
    }
    for dt in [-1.0, 0.0, f32::NAN, f32::INFINITY] {
        pool.step_with(dt, &fields, |_, _| panic!("zero dt"));
    }
    assert_eq!(pool.particles().next().unwrap().age(), 0.5);
}

#[test]
fn vortex_pulls_and_rotates_particles_within_its_radius() {
    let mut pool = UiParticlePool::with_capacity(2, 3);
    pool.spawn_with(2, |_, i| ParticleInit {
        position: [2.0 + 6.0 * i as f32, 0.0],
        lifetime: 1.0,
        ..Default::default()
    });
    pool.step(
        0.5,
        &[ForceField::Vortex {
            center: [0.0; 2],
            tangential_accel: 8.0,
            radial_pull: 4.0,
            max_radius: 5.0,
        }],
    );
    let mut particles = pool.particles();
    assert_eq!(particles.next().unwrap().position, [1.0, 2.0]);
    assert_eq!(particles.next().unwrap().velocity, [0.0; 2]);
}

#[test]
fn turbulence_is_seeded_and_changes_velocity() {
    fn turbulent(seed: u32, frequency: f32) -> [f32; 2] {
        let mut pool = UiParticlePool::with_capacity(1, 0);
        pool.spawn_with(1, |_, _| ParticleInit {
            position: [0.25, -0.375],
            ..Default::default()
        });
        pool.step(
            0.125,
            &[ForceField::Turbulence {
                frequency,
                amplitude: 5.0,
                seed,
            }],
        );
        pool.particles().next().unwrap().velocity
    }

    assert_eq!(turbulent(27, 1.0), turbulent(27, 1.0));
    assert_ne!(turbulent(27, 1.0), turbulent(28, 1.0));
    assert_ne!(turbulent(27, 1.0), [0.0; 2]);
    assert_eq!(turbulent(27, 0.0), [0.0; 2]);
}

#[test]
fn point_attractor_emits_the_swept_hit_and_kills_the_particle() {
    let mut pool = UiParticlePool::with_capacity(1, 0);
    pool.spawn_with(1, |_, _| ParticleInit {
        lifetime: 2.0,
        user_data: 91,
        ..Default::default()
    });
    pool.step(
        1.0,
        &[ForceField::Attractor {
            target: [10.0, 0.0],
            strength: 8.0,
            damping: LN_2,
            arrival_radius: 1.0,
            kill_on_arrive: true,
        }],
    );
    assert!(!pool.needs_frame());
    assert_eq!(
        pool.drain_arrivals().collect::<Vec<_>>(),
        [ParticleArrival {
            position: [9.0, 0.0],
            user_data: 91
        }]
    );
    assert_eq!(pool.drain_arrivals().len(), 0);
}

#[test]
fn rect_attractor_reports_edges_and_rounded_radius_once_per_particle() {
    let mut pool = UiParticlePool::with_capacity(4, 0);
    let starts = [[0.0, 12.0], [10.0, 12.0], [0.0, 9.4], [0.0, 8.5]];
    pool.spawn_with(4, |_, i| ParticleInit {
        position: starts[i],
        velocity: if i == 1 { [0.0; 2] } else { [20.0, 0.0] },
        lifetime: 2.0,
        user_data: 100 + i as u32,
        ..Default::default()
    });
    let rect = Rect::new(8.0, 10.0, 4.0, 5.0);
    let fields = [ForceField::AttractToRect {
        rect,
        strength: 0.0,
        damping: 0.0,
        arrival_radius: 1.0,
        kill_on_arrive: false,
    }];
    pool.step(1.0, &fields);
    pool.step(0.125, &fields);
    let events = pool.drain_arrivals().collect::<Vec<_>>();
    assert_eq!(events.len(), 3);
    assert_eq!(
        events[0],
        ParticleArrival {
            position: [7.0, 12.0],
            user_data: 100
        }
    );
    assert_eq!(
        events[1],
        ParticleArrival {
            position: [10.0, 12.0],
            user_data: 101
        }
    );
    assert_eq!(events[2].user_data, 102);
    close(events[2].position[0], 7.2);
    assert_eq!(events[2].position[1], 9.4);

    pool.step(
        0.125,
        &[ForceField::AttractToRect {
            rect,
            strength: 4.0,
            damping: 0.0,
            arrival_radius: 0.0,
            kill_on_arrive: true,
        }],
    );
    assert_eq!(tags(&pool), [100, 102, 103]);
    assert_eq!(pool.drain_arrivals().len(), 0);
    let first = pool.particles().next().unwrap();
    close(first.velocity[0], 14.75);
    assert_eq!(first.velocity[1], 0.0);
}

#[test]
fn arrival_queue_is_bounded_and_reused() {
    let mut pool = UiParticlePool::with_capacity(1, 0);
    let at_target = ForceField::Attractor {
        target: [0.0; 2],
        strength: 0.0,
        damping: 0.0,
        arrival_radius: 0.0,
        kill_on_arrive: true,
    };
    for user_data in 1..=2 {
        pool.spawn_with(1, |_, _| ParticleInit {
            user_data,
            ..Default::default()
        });
        pool.step(0.125, &[at_target]);
        assert!(!pool.is_active());
    }
    assert_eq!(
        pool.drain_arrivals().collect::<Vec<_>>(),
        [ParticleArrival {
            position: [0.0; 2],
            user_data: 1
        }]
    );
    pool.spawn_with(1, |_, _| ParticleInit {
        user_data: 3,
        ..Default::default()
    });
    pool.step(0.125, &[at_target]);
    assert_eq!(pool.drain_arrivals().next().unwrap().user_data, 3);
}

#[test]
fn inline_curves_sort_replace_and_ease_between_stops() {
    let mut size = ScalarCurve::new(&[(1.0, 0.0), (0.0, 2.0), (0.5, 1.0)], CurveEase::EaseIn);
    assert_eq!(size.evaluate(-1.0), 2.0);
    assert_eq!(size.evaluate(0.25), 1.75);
    assert_eq!(size.evaluate(1.5), 0.0);
    for (index, time) in [0.125, 0.25, 0.375, 0.625, 0.875].into_iter().enumerate() {
        assert!(size.set_stop(time, index as f32));
    }
    assert!(!size.set_stop(0.75, 8.0));
    assert!(size.set_stop(0.5, 4.0));
    assert_eq!(size.evaluate(0.5), 4.0);
    assert_eq!(CurveEase::EaseOut.apply(0.25), 0.4375);
    assert_eq!(CurveEase::SmoothStep.apply(0.25), 0.15625);

    let color = ColorCurve::new(
        &[(1.0, [0.0, 0.0, 1.0, 0.0]), (0.0, [1.0, 0.5, 0.0, 1.0])],
        CurveEase::Linear,
    );
    assert_eq!(color.evaluate(0.25), [0.75, 0.375, 0.25, 0.75]);
    assert_eq!(ColorCurve::default().evaluate(0.5), [1.0; 4]);
}

#[test]
fn projection_samples_lifetime_curves_and_aligns_to_velocity() {
    let mut pool = UiParticlePool::with_capacity(1, 0);
    pool.spawn_with(1, |_, _| ParticleInit {
        size: 20.0,
        aspect_ratio: 2.0,
        lifetime: 1.0,
        velocity: [0.0, 20.0],
        align_to_velocity: true,
        blend: ParticleBlend::Additive,
        particle_shape: ParticleShape::Star { points: 5 },
        size_curve: ScalarCurve::new(&[(0.0, 1.0), (1.0, 0.0)], CurveEase::Linear),
        color_curve: ColorCurve::new(
            &[(0.0, [1.0, 0.0, 0.0, 1.0]), (1.0, [0.0, 1.0, 0.0, 0.0])],
            CurveEase::Linear,
        ),
        ..Default::default()
    });
    pool.step(0.5, &[]);
    let instance = record(&pool);
    assert_eq!(instance[..4], [0.0, 10.0, 10.0, 5.0]);
    close(instance[4], 0.0);
    close(instance[5], 1.0);
    assert_eq!(
        instance[6..],
        [4.15625, 1.0, 0.5, 0.5, 0.0, 0.5, 0.0, 0.0, 1.0, 1.0]
    );
}

#[test]
fn flipbook_advances_in_a_subrect_and_can_hold_its_last_frame() {
    for looping in [false, true] {
        let mut pool = UiParticlePool::with_capacity(1, 2);
        pool.spawn_with(1, |_, _| ParticleInit {
            lifetime: 2.0,
            particle_shape: ParticleShape::Flipbook {
                uv_rect: [0.25, 0.0, 0.75, 0.5],
                cols: 2,
                rows: 2,
                fps: 8.0,
                looping,
            },
            ..Default::default()
        });
        assert_eq!(record(&pool)[12..], [0.25, 0.0, 0.5, 0.25]);
        pool.step(0.25, &[]);
        assert_eq!(record(&pool)[12..], [0.25, 0.25, 0.5, 0.5]);
        pool.step(0.375, &[]);
        let expected = if looping {
            [0.5, 0.0, 0.75, 0.25]
        } else {
            [0.5, 0.25, 0.75, 0.5]
        };
        assert_eq!(record(&pool)[12..], expected);
    }
}

#[test]
fn invalid_frame_times_and_rates_do_not_feed_an_emitter() {
    let mut pool = UiParticlePool::with_capacity(2, 12);
    let mut emitter = ParticleEmitter::new(EmitterConfig::default(), 4.0).with_duration(0.25);
    for dt in [f32::NAN, f32::NEG_INFINITY, f32::INFINITY, 0.0, -1.0] {
        assert_eq!(emitter.step_into(&mut pool, dt), 0);
    }
    emitter.enabled = false;
    assert_eq!(emitter.step_into(&mut pool, 0.5), 0);
    emitter.enabled = true;
    emitter.rate_per_sec = f32::INFINITY;
    assert!(!emitter.needs_frame());
    assert_eq!(emitter.step_into(&mut pool, 0.5), 0);
    emitter.rate_per_sec = 4.0;
    assert!(emitter.needs_frame());
    assert_eq!(emitter.step_into(&mut pool, 0.125), 0);
    assert_eq!(emitter.step_into(&mut pool, 0.5), 1);
    assert!(!emitter.needs_frame());
}

#[test]
fn reduced_count_scales_bursts_and_accumulates_fractional_streams() {
    let mut pool = UiParticlePool::with_capacity(16, 19);
    let config = EmitterConfig {
        lifetime: RangeF32::constant(0.25),
        ..Default::default()
    };
    pool.set_reduced_motion_policy(ReducedMotionPolicy::ScaleCount(0.25));
    assert_eq!(pool.emit_burst(8, &config), 2);
    pool.add_emitter(ParticleEmitter::new(config, 4.0).with_duration(1.0));
    pool.step(0.5, &[]);
    assert!(!pool.is_active());
    assert!(pool.needs_frame());
    pool.step(0.5, &[]);
    assert_eq!(pool.active_count(), 1);
    pool.step(0.25, &[]);
    assert!(!pool.needs_frame());

    pool.set_reduced_motion_policy(ReducedMotionPolicy::ScaleCount(1.5));
    assert_eq!(pool.emit_burst(8, &config), 8);
    for scale in [-1.0, f32::NAN, f32::INFINITY] {
        pool.set_reduced_motion_policy(ReducedMotionPolicy::ScaleCount(scale));
        assert_eq!(pool.emit_burst(8, &config), 0);
    }
}

#[test]
fn static_flash_stays_at_the_emitter_origin_and_skip_quiesces() {
    let mut pool = UiParticlePool::with_capacity(4, 19);
    let mut config = EmitterConfig::spark_burst([40.0, 50.0]);
    config.shape = EmitterShape::RectEdge(Rect::new(30.0, 30.0, 20.0, 40.0));
    config.rotation_rad = RangeF32::constant(0.25);
    config.angular_velocity_rad = RangeF32::constant(5.0);
    pool.set_reduced_motion_policy(ReducedMotionPolicy::StaticFlash { duration: 0.25 });
    assert_eq!(pool.emit_burst(20, &config), 1);
    let original = record(&pool);
    pool.step_with(0.125, &[ForceField::Gravity([0.0, 30.0])], |_, _| {
        panic!("flash is stationary")
    });
    let faded = record(&pool);
    assert_eq!(faded[..2], [40.0, 50.0]);
    assert_eq!(faded[..8], original[..8]);
    assert_eq!(faded[11], original[11] * 0.5);
    pool.step(0.125, &[]);
    assert!(!pool.needs_frame());

    pool.add_emitter(ParticleEmitter::new(config, 8.0));
    assert!(pool.needs_frame());
    pool.step(0.125, &[]);
    assert!(pool.is_active());
    pool.set_reduced_motion_policy(ReducedMotionPolicy::Skip);
    assert!(!pool.is_active() && !pool.needs_frame());
    assert_eq!(pool.emit_burst(8, &config), 0);
    assert_eq!(pool.spawn_with(8, |_, _| panic!("skip spawn")), 0);
    pool.step(0.25, &[]);
    assert_eq!(pool.active_count(), 0);
    pool.set_reduced_motion_policy(ReducedMotionPolicy::Full);
    assert!(pool.needs_frame());
    pool.emitters_mut()[0].enabled = false;
    assert!(!pool.needs_frame());

    // Caller-owned continuous emitters must also quiesce under Skip / ScaleCount(0) / capacity 0.
    let mut caller_emitter = ParticleEmitter::new(config, 10.0);
    assert!(caller_emitter.needs_frame());
    assert!(caller_emitter.needs_frame_for(&pool));
    pool.set_reduced_motion_policy(ReducedMotionPolicy::Skip);
    assert!(!caller_emitter.needs_frame_for(&pool));
    assert_eq!(caller_emitter.step_into(&mut pool, 0.5), 0);
    pool.set_reduced_motion_policy(ReducedMotionPolicy::ScaleCount(0.0));
    assert!(!caller_emitter.needs_frame_for(&pool));
    let zero_pool = UiParticlePool::with_capacity(0, 1);
    assert!(!caller_emitter.needs_frame_for(&zero_pool));
}

#[test]
fn material_payload_is_little_endian_and_draw_has_one_command() {
    let mut list = DrawList::new();
    let mut pool = UiParticlePool::with_capacity(2, 2);
    let material = MaterialId(5);
    assert!(!pool.emit_vertex_pulled_material(&mut list, BOUNDS, material, 3, 0.5));
    pool.spawn_with(2, |_, _| ParticleInit::default());
    for bounds in [
        Rect::new(0.0, 0.0, 0.0, 1.0),
        Rect::new(0.0, f32::NAN, 2.0, 2.0),
    ] {
        assert!(!pool.emit_vertex_pulled_material(&mut list, bounds, material, 3, 0.5));
    }
    let base = 0xf321_4567;
    assert!(pool.emit_vertex_pulled_material(&mut list, BOUNDS, material, base, 0.5));
    let [
        DrawCmd::CustomMaterial {
            bounds,
            material: id,
            payload,
            opacity,
            vertex_count,
        },
    ] = list.commands()
    else {
        panic!("expected one particle draw");
    };
    assert_eq!(
        (*bounds, *id, *opacity, *vertex_count),
        (BOUNDS, material, 0.5, 12)
    );
    assert_eq!(
        list.material_payload(*payload).unwrap(),
        [0x67, 0x45, 0x21, 0xf3, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    );

    let params = UiParticlesParams {
        base_particle: 3,
        particle_count: 25,
        softness: 0.5,
        time: 2.0,
    }
    .to_payload();
    assert_eq!(
        params.as_bytes(),
        [3, 0, 0, 0, 25, 0, 0, 0, 0, 0, 0, 63, 0, 0, 0, 64]
    );
}

#[test]
fn draw_list_projects_discs_rings_and_atlas_sprites() {
    let mut pool = UiParticlePool::with_capacity(3, 0);
    let shapes = [
        ParticleShape::Glow,
        ParticleShape::Ring { thickness: 0.25 },
        ParticleShape::Flipbook {
            uv_rect: [0.5, 0.5, 1.0, 1.0],
            cols: 2,
            rows: 1,
            fps: 4.0,
            looping: false,
        },
    ];
    pool.spawn_with(3, |_, i| ParticleInit {
        position: [20.0 + 20.0 * i as f32, 50.0],
        size: 12.0,
        particle_shape: shapes[i],
        color_curve: ColorCurve::constant([0.5, 0.25, 1.0, 1.0]),
        ..Default::default()
    });
    pool.step(0.25, &[]);
    let mut draw_list = DrawList::new();
    assert_eq!(
        pool.emit_draw_list(&mut draw_list, Some(TextureId(2)), 0.5),
        3
    );
    let [
        DrawCmd::SdfQuad {
            bounds: disc,
            paint: Some(disc_paint),
            ..
        },
        DrawCmd::SdfQuad {
            bounds: ring,
            fill,
            border_width,
            paint: Some(ring_paint),
            opacity,
        },
        DrawCmd::Sprite {
            bounds: sprite,
            texture,
            uv,
            tint,
            ..
        },
    ] = draw_list.commands()
    else {
        panic!("expected an SDF disc, SDF ring, and sprite");
    };
    assert_eq!(*disc, Rect::new(14.0, 44.0, 12.0, 12.0));
    assert_eq!(
        draw_list.quad_paint(*disc_paint).unwrap().corners,
        Corners::all(6.0)
    );
    assert_eq!(*ring, Rect::new(34.0, 44.0, 12.0, 12.0));
    assert_eq!(
        (*fill, *border_width, *opacity),
        (Color::TRANSPARENT, BorderWidths::all(1.5), 0.5)
    );
    assert_eq!(
        draw_list.quad_paint(*ring_paint).unwrap().border_color.a,
        1.0
    );
    assert_eq!(
        (*sprite, *texture),
        (Rect::new(54.0, 44.0, 12.0, 12.0), TextureId(2))
    );
    assert_eq!(
        *uv,
        UvRect {
            u0: 0.75,
            v0: 0.5,
            u1: 1.0,
            v1: 1.0
        }
    );
    assert_eq!(*tint, Color::from_linear(0.5, 0.25, 1.0, 0.5));

    draw_list.clear();
    assert_eq!(pool.emit_draw_list(&mut draw_list, None, 1.0), 3);
    assert!(
        draw_list
            .commands()
            .iter()
            .all(|cmd| matches!(cmd, DrawCmd::SdfQuad { .. }))
    );
}

#[test]
fn warmed_pool_spawn_step_upload_and_material_draw_allocate_nothing() {
    let mut pool = UiParticlePool::with_capacity(64, 7);
    let mut list = DrawList::new();
    let mut upload = Vec::with_capacity(pool.capacity() * size_of::<ParticleGpuInstance>());
    let sparks = EmitterConfig::spark_burst([40.0, 50.0]);
    pool.add_emitter(ParticleEmitter::new(
        EmitterConfig::radial_glow([40.0, 50.0]),
        90.0,
    ));
    let fields = [ForceField::AttractToRect {
        rect: BOUNDS,
        strength: 0.0,
        damping: 0.0,
        arrival_radius: 0.0,
        kill_on_arrive: false,
    }];
    let mut frame = || {
        pool.step(1.0 / 60.0, &fields);
        assert_eq!(pool.emit_burst(8, &sparks), 8);
        black_box(pool.drain_arrivals().count());
        list.clear();
        upload.clear();
        assert_eq!(
            pool.append_gpu_bytes(&mut upload) as usize,
            pool.active_count()
        );
        assert!(pool.emit_vertex_pulled_material(&mut list, BOUNDS, MaterialId(3), 0, 1.0));
        black_box((&upload, &list));
    };
    frame();
    // fret-test measures with allocation_counter::measure. Zero allocation calls
    // also implies zero bytes. Keeping the existing dev dependency preserves --locked.
    let ((), allocations) = fret_test::measure_allocations(|| {
        for _ in 0..96 {
            frame();
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn particle_material_declares_frets_vertex_pulling_and_clip_contract() {
    assert!(GAME_MATERIAL_RECIPES.contains(&UI_PARTICLES));
    assert_eq!(UI_PARTICLES.payload_bytes, 16);
    assert_eq!(UI_PARTICLES.uniforms, UI_PARTICLES_PARAMS);
    assert_eq!(
        UI_PARTICLES
            .uniforms
            .iter()
            .map(|slot| (slot.byte_offset, slot.byte_len))
            .collect::<Vec<_>>(),
        [(0, 4), (4, 4), (8, 4), (12, 4)]
    );
    for required in [
        "@group(1) @binding(0) var<storage, read> particle_words: array<u32>",
        "@vertex fn vs_main",
        "@builtin(vertex_index)",
        "@builtin(instance_index)",
        "fret_vertex(world_pos, uv, instance)",
        "@fragment fn fs_main",
        "@fragment fn fs_atlas",
        "fret_clip_coverage(frame, item.clip)",
        "fret_material_opacity(item)",
        "fret_target_color(",
        "@location(7) @interpolate(flat) atlas_rect: vec4<f32>",
        "textureDimensions(particle_atlas, 0)",
    ] {
        assert!(UI_PARTICLES.wgsl.contains(required), "missing {required}");
    }
}

#[test]
fn extreme_swept_arrival_keeps_receipt_inside_euclidean_target_region() {
    let mut pool = UiParticlePool::with_capacity(1, 0);
    let far = (1u64 << 60) as f32;
    let speed = (1u64 << 61) as f32;
    pool.spawn_with(1, |_, _| ParticleInit {
        position: [-far, 0.0],
        velocity: [speed, 0.0],
        lifetime: 2.0,
        user_data: 77,
        ..Default::default()
    });
    let target = Rect::new(32.0, 0.0, 0.0, 0.0);
    let radius = 1.0_f32;
    pool.step(
        1.0,
        &[ForceField::AttractToRect {
            rect: target,
            strength: 0.0,
            damping: 0.0,
            arrival_radius: radius,
            kill_on_arrive: true,
        }],
    );
    let arrivals: Vec<ParticleArrival> = pool.drain_arrivals().collect();
    assert_eq!(arrivals.len(), 1);
    let [ax, ay] = arrivals[0].position;
    assert!(ax.is_finite() && ay.is_finite());
    let dist = (f64::from(ax) - 32.0).hypot(f64::from(ay));
    assert!(
        dist <= f64::from(radius),
        "arrival point [{ax}, {ay}] must lie inside arrival region (dist={dist} > {radius})"
    );
    assert_eq!([ax, ay], [31.0, 0.0]);
}

#[test]
fn fallback_draw_list_draws_quad_solid_even_when_atlas_is_present() {
    let mut pool = UiParticlePool::with_capacity(2, 0);
    let shapes = [
        ParticleShape::Quad,
        ParticleShape::Flipbook {
            uv_rect: [0.0, 0.0, 0.5, 1.0],
            cols: 2,
            rows: 1,
            fps: 1.0,
            looping: false,
        },
    ];
    pool.spawn_with(2, |_, i| ParticleInit {
        position: [20.0 + 30.0 * i as f32, 20.0],
        size: 10.0,
        particle_shape: shapes[i],
        color_curve: ColorCurve::constant([1.0, 0.5, 0.25, 1.0]),
        ..Default::default()
    });
    let mut list = DrawList::new();
    assert_eq!(pool.emit_draw_list(&mut list, Some(TextureId(9)), 1.0), 2);
    assert!(
        matches!(
            list.commands(),
            [DrawCmd::SdfQuad { .. }, DrawCmd::Sprite { .. }]
        ),
        "plain Quad must emit SdfQuad solid color while Flipbook samples the atlas"
    );
}
