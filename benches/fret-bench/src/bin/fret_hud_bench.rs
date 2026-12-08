#![forbid(unsafe_code)]

use std::{fmt::Write as _, num::NonZeroU32};

use fret_bench::{
    FramePacer, Report,
    fixtures::PAGE_SIZE,
    fret_support::{
        FrameOutput, archive, compile,
        offscreen::{Offscreen, capture_if_requested},
        retained_grid,
    },
    measure, print_reports, quantile, sample, sample_with, samples_or, wanted, warmup,
};
use fret_core::{NodeId, NodeKind, UiTree};
use fret_data::{
    DataStore, GpuAdmissionLimits, GpuSurfaceBounds, MountId, SandboxPolicy, UiValue,
    parse_blueprint,
    patch::{CompiledIr, MountOptions, patch_blueprint},
};
use fret_game::{
    combat::{DamageNumberEvent, DamageNumberMotion, DamageNumberPool, format_damage_into},
    mount::{GAME_TAGS, GameHudMount},
};
use fret_render::Color;
use serde_json::json;

const HZ: u32 = 240;
const SLOTS: usize = 128;
const LOCAL_FRAME_BUDGET_MS: f64 = 1000.0 / HZ as f64;

fn main() {
    let mut reports = Vec::new();
    for (case, workload) in [
        ("HudTelemetry", telemetry as fn() -> Report),
        ("HudScene10k", scene),
        ("HudReload5000", reload),
        ("HudRejectFretb", reject),
    ] {
        if wanted(case) {
            reports.push(workload());
        }
    }
    print_reports("fret-hud-bench", &reports);
}

fn telemetry() -> Report {
    const TELEMETRY: usize = 16;
    let mut source = String::from(
        r#"@fret(1)
template Main {
    col { width: 960px; height: 768px
        row { height: 24px
"#,
    );
    for channel in 0..TELEMETRY {
        writeln!(source, r#"text("0") {{ key: "counter-{channel}"; width: 56px; height: 22px; white-space: "nowrap"; clip-children: true; font-size: 12px; color: #ffffff }}"#).unwrap();
    }
    source.push_str(r#"}
        game_damage_numbers { key: "damage"; width: 944px; height: 720px; pointer-filter: "ignore-tree"
"#);
    for slot in 0..SLOTS {
        writeln!(source, r#"text("0") @part(slot) {{ key: "damage-{slot}"; item-key: "{slot}"; position: "absolute"; inset-left: 0px; inset-top: 0px; width: 64px; height: 22px; clip-children: true; white-space: "nowrap"; font-size: 12px; color: #ffffff }}"#).unwrap();
    }
    source.push_str("}}}");

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let module = compile(&source, GAME_TAGS);
    let mount = module
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let damage = tree.find_by_key(root, "damage").unwrap();
    let damage_mount = GameHudMount::attach(&mut tree, &store, &mount, damage).unwrap();
    let counters: [_; TELEMETRY] = std::array::from_fn(|channel| {
        tree.find_by_key(root, &format!("counter-{channel}"))
            .unwrap()
    });
    let motion = DamageNumberMotion {
        duration: 2.0,
        drift: [8.0, -18.0],
        arc_height: 12.0,
    };
    let event = |number| DamageNumberEvent {
        amount: (100 + number % 9_900) as f32,
        critical: number % 5 == 0,
    };
    let position = |number| {
        [
            (number % 16) as f32 * 54.0,
            (number % 8) as f32 * 72.0 + 28.0,
        ]
    };
    let mut pool = DamageNumberPool::new(SLOTS);
    for slot in 0..SLOTS {
        assert_eq!(
            pool.spawn_at(event(slot), motion, position(slot)),
            Some(slot)
        );
    }
    let mut output = FrameOutput::default();
    output.extract(&mut tree, root, PAGE_SIZE);
    let mut pacer = FramePacer::new(HZ);
    let dt = pacer.dt().as_secs_f32();
    let samples = samples_or(60 * HZ as usize);
    let report = sample_with(
        "HudTelemetry",
        "Hostless 240 Hz update of 16 changing fixed-box numeric labels and a 128-slot fret-game DamageNumberPool with one new event per frame. Includes projection, layout gate and DrawList through text extraction",
        warmup(),
        samples,
        |index| {
            let deadline = pacer.start_frame(index);
            let measurement = measure(|| {
                for (channel, &node) in counters.iter().enumerate() {
                    let mut buffer = [0; 23];
                    let value = format_damage_into(&mut buffer, event(index + channel * 611));
                    tree.set_text_decorative_fixed(node, value).unwrap();
                }
                pool.tick(dt);
                assert!(
                    pool.spawn_at_evicting(event(index + SLOTS), motion, position(index + SLOTS))
                        .is_some()
                );
                assert!(damage_mount.project_damage(&mut tree, &pool));
                output.extract(&mut tree, root, PAGE_SIZE);
                None
            });
            pacer.finish_frame(deadline);
            assert!(output.list.glyphs().len() >= SLOTS + TELEMETRY);
            let mut buffer = [0; 23];
            let expected = format_damage_into(&mut buffer, event(index));
            assert!(
                matches!(tree.kind(counters[0]), Some(NodeKind::Text(value)) if value == expected)
            );
            measurement
        },
    );
    if std::env::var_os("FRET_BENCH_CAPTURE_DIR").is_some() {
        match Offscreen::new(PAGE_SIZE, false) {
            Ok(mut gpu) => {
                gpu.render(&output);
                capture_if_requested(&gpu, "HudTelemetry");
            }
            Err(reason) => eprintln!("HudTelemetry capture skipped: {reason}"),
        }
    }
    report.with_details(json!({"pacing": pacer.receipt(), "budget_ms": LOCAL_FRAME_BUDGET_MS, "allocated_bytes_budget": 0, "damage_slots": SLOTS, "telemetry_channels": TELEMETRY, "gpu": null}))
}

fn scene() -> Report {
    let mut gpu = match Offscreen::new(PAGE_SIZE, true) {
        Ok(gpu) => gpu,
        Err(reason) => return Report::skip("HudScene10k", reason),
    };
    let mut retained = None;
    let spawn = allocation_counter::measure(|| {
        let mut tree = UiTree::new();
        let (root, last) = retained_grid(&mut tree);
        retained = Some((tree, root, last));
    });
    let (mut tree, root, last) = retained.unwrap();
    let mut output = FrameOutput::default();
    let layout = allocation_counter::measure(|| {
        fret_bench::fret_support::layout_with_text(
            &mut tree,
            &mut output.text,
            (PAGE_SIZE[0] as f32, PAGE_SIZE[1] as f32),
        );
    });
    assert_eq!(tree.len(), 10_000);
    let mut pacer = FramePacer::new(HZ);
    let mut deltas = Vec::new();
    let mut baselines = Vec::new();
    let report = sample(
        "HudScene10k",
        "10,000 retained nodes with one fill update per frame, CPU extraction, Fret wgpu staging and instanced rendering in the caller's color/depth pass. Paired scene-only submissions alternate order with scene + UI",
        |index| {
            let render = |gpu: &mut Offscreen, output: &mut FrameOutput, tree: &mut UiTree| {
                measure(|| {
                    indicator(tree, last, index);
                    output.extract(tree, root, PAGE_SIZE);
                    Some(gpu.render(output))
                })
            };
            let baseline = |gpu: &mut Offscreen| {
                measure(|| {
                    gpu.render_scene();
                    None
                })
            };
            let deadline = pacer.start_frame(index);
            let (frame, base) = if index.is_multiple_of(2) {
                let base = baseline(&mut gpu);
                (render(&mut gpu, &mut output, &mut tree), base)
            } else {
                (render(&mut gpu, &mut output, &mut tree), baseline(&mut gpu))
            };
            pacer.finish_frame(deadline);
            if deadline.is_some() {
                baselines.push(base.elapsed_ms());
                deltas.push(frame.elapsed_ms() - base.elapsed_ms());
            }
            assert_eq!(output.list.commands().len(), 9_900);
            frame
        },
    );
    if std::env::var_os("FRET_BENCH_CAPTURE_DIR").is_some() {
        gpu.render(&output);
        capture_if_requested(&gpu, "HudScene10k");
    }
    report.with_details(json!({
        "pacing": pacer.receipt(), "render_target": gpu.receipt(), "size_px": PAGE_SIZE,
        "deadline_scope": "both paired submissions", "scene_only_median_ms": quantile(&mut baselines, 500),
        "paired_net_median_ms": quantile(&mut deltas, 500), "paired_net_p99_ms": quantile(&mut deltas, 990),
        "paired_net_p999_ms": quantile(&mut deltas, 999), "nodes": 10_000,
        "tree_heap_bytes": spawn.bytes_current + layout.bytes_current, "tree_heap_budget_bytes": 8_600_000,
    }))
}

fn reload_source(alternate: bool) -> String {
    let mut source = String::from("@fret(1)\ntemplate Main { col { key: \"page\"\n");
    let fill = if alternate { "#e77c95" } else { "#23324b" };
    for row in 0..49 {
        writeln!(source, "row {{ key: \"row-{row}\"").unwrap();
        for cell in 0..101 {
            let color = if row == 0 && cell == 0 {
                fill
            } else {
                "#23324b"
            };
            writeln!(
                source,
                "box {{ key: \"cell-{cell}\"; width: 8px; height: 8px; bg: {color} }}"
            )
            .unwrap();
        }
        source.push_str("}\n");
    }
    source.push_str("}}");
    source
}

fn reload() -> Report {
    let sources = [reload_source(false), reload_source(true)];
    let module = compile(&sources[0], &[]);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let root = mount.root();
    let changed = tree.find_by_key(root, "cell-0").unwrap();
    assert_eq!(tree.len(), 5_000);
    let mut output = FrameOutput::default();
    output.extract(&mut tree, root, PAGE_SIZE);
    let mut pacer = FramePacer::new(HZ);
    let mut reloads = Vec::new();
    let mut baseline = Vec::new();
    let mut alternate = false;
    let report = sample(
        "HudReload5000",
        "240 Hz hostless frames during keyed 5,000-node live reload every 24 frames. Parse before frame start, measure main-thread compile and patch publication plus layout and DrawList",
        |index| {
            let patch = index.is_multiple_of(24).then(|| {
                alternate = !alternate;
                parse_blueprint(&sources[usize::from(alternate)]).unwrap()
            });
            let reloading = patch.is_some();
            let mut publication_ms = None;
            let deadline = pacer.start_frame(index);
            let measurement = measure(|| {
                if let Some(patch) = patch {
                    let start = std::time::Instant::now();
                    patch_blueprint(&mut tree, &mut store, &mut mount, patch).unwrap();
                    publication_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
                }
                output.extract(&mut tree, root, PAGE_SIZE);
                None
            });
            pacer.finish_frame(deadline);
            if deadline.is_some() {
                if let Some(ms) = publication_ms {
                    reloads.push(ms);
                } else {
                    baseline.push(measurement.elapsed_ms());
                }
            }
            assert_eq!(tree.len(), 5_000);
            assert_eq!(mount.root(), root);
            if reloading {
                assert_eq!(tree.find_by_key(root, "cell-0"), Some(changed));
                assert_eq!(
                    tree.style(changed).unwrap().background,
                    if alternate {
                        Color::from_srgb8(231, 124, 149, 255)
                    } else {
                        Color::from_srgb8(35, 50, 75, 255)
                    }
                );
            }
            measurement
        },
    );
    report.with_details(json!({
        "pacing": pacer.receipt(), "nodes": 5_000, "reload_count": reloads.len(),
        "publication_p99_ms": quantile(&mut reloads, 990), "publication_max_ms": reloads.last(),
        "baseline_frame_p99_ms": quantile(&mut baseline, 990), "reload_perturbation_budget_ms": 0.5,
    }))
}

fn reject() -> Report {
    let module = compile(
        "@fret(1)\ntemplate Main { box { width: 128px; height: 64px; bg: #23324b } }",
        &[],
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let mut output = FrameOutput::default();
    output.extract(&mut tree, mount.root(), PAGE_SIZE);
    let candidate = compile(
        "@fret(1)\ntemplate Main { box { isolate-layer: true; width: 256px; height: 256px } }",
        &[],
    );
    let (bytes, manifest) = archive(&candidate);
    let namespace = MountId("mod.bench".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.gpu_surface = Some(GpuSurfaceBounds {
        attachment_extent: PAGE_SIZE,
        max_scale: 1.0,
        max_samples_per_pixel: NonZeroU32::MIN,
    });
    policy.limits.gpu = GpuAdmissionLimits {
        max_isolated_layers: 0,
        ..policy.limits.gpu
    };
    let live = tree.len();
    let revision = store.value_revision();
    let mut pacer = FramePacer::new(HZ);
    let mut boundary = String::new();
    sample("HudRejectFretb", "Attempt to admit a FRETB2 isolated layer against a zero-layer host budget with an existing live mount. Verify rejection and draw the existing HUD", |index| {
        let mut rejection = None;
        let deadline = pacer.start_frame(index);
        let measurement = measure(|| {
            rejection = Some(match CompiledIr::load_fretb(&bytes, &manifest, &[], &policy, Some(&namespace)) {
                Ok(candidate) => candidate.mount(&mut tree, &mut store, "Main", MountOptions {
                    namespace: Some(namespace.clone()), ..Default::default()
                }).expect_err("over-budget mount").to_string(),
                Err(error) => error.to_string(),
            });
            output.extract(&mut tree, mount.root(), PAGE_SIZE);
            None
        });
        pacer.finish_frame(deadline);
        let error = rejection.unwrap();
        assert!(error.contains("IsolatedLayers"), "{error}");
        assert_eq!(tree.len(), live);
        assert_eq!(store.value_revision(), revision);
        assert_eq!(output.list.commands().len(), 1);
        boundary = error;
        measurement
    }).with_details(json!({"pacing": pacer.receipt(), "archive_bytes": bytes.len(), "max_isolated_layers": 0, "rejection": boundary}))
}

fn indicator(tree: &mut UiTree, node: NodeId, frame: usize) {
    let fill = if frame.is_multiple_of(2) {
        Color::WHITE
    } else {
        Color::from_srgb8(35, 50, 75, 255)
    };
    assert!(
        tree.node_mut(node)
            .unwrap()
            .apply_property("bg", &UiValue::Color(fill))
    );
}
