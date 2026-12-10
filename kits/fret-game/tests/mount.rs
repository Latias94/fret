use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use accesskit_consumer::{Tree, TreeChangeHandler};
use fret_a11y::{Accessibility, GraftTarget, accesskit};
use fret_core::{
    DirtyFlags, NodeId, NodeKind, NodeStyle,
    layout::{Edges, Length, Position, ViewportMetrics},
    observe::{CoreFrameStats, UiObserver},
    paint::PaintCache,
    text::TextLayoutCache,
};
use fret_data::{
    ColorScheme, DataStore, SurfaceEnvironment, UiBlueprint,
    asset::{
        AssetBytes, AssetProvider, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
        load_blueprint,
    },
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::MountOptions,
};
use fret_game::{
    combat::{CombatFeed, DamageNumberEvent, DamageNumberMotion, DamageNumberPool, FeedLane},
    compass::CompassTape,
    hud_root::HudRoot,
    mount::{GAME_TAGS, GameHudMount, HudMountError, ResourceBarPaths},
    resource_bar::{ResourceBar, TrailDecay},
    telemetry::ThreatRing,
};
use fret_render::{Color, DrawList};
use fret_test::{FretTester, golden::CpuGoldenRenderer, measure_allocations};
use fret_ui_assets::BuiltinAssetProvider;

const SIZE: (f32, f32) = (960.0, 540.0);
const MOTION: DamageNumberMotion = DamageNumberMotion {
    duration: 1.5,
    drift: [12.0, -18.0],
    arc_height: 12.0,
};
const DAMAGE: DamageNumberEvent = DamageNumberEvent {
    amount: 18.0,
    critical: false,
};
const FORWARD: [f32; 3] = [0.0, 0.0, -1.0];

fn fixture(source: &'static [u8]) -> UiBlueprint {
    let builtin = BuiltinAssetProvider::new();
    let mut memory = MemoryAssetProvider::new(builtin.package_roots().clone());
    memory
        .insert("play_in_editor.fret", AssetBytes::Static(source))
        .unwrap();
    let mut assets = CompositeAssetProvider::new(memory, builtin).unwrap();
    let uri = assets
        .package_roots()
        .resolve("play_in_editor.fret")
        .unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &uri).unwrap() else {
        panic!("built-in assets are available synchronously");
    };
    blueprint
}

const SKIN: &[u8] = include_bytes!("fixtures/play_in_editor.fret");

fn hud(bar: &ResourceBar) -> (FretTester, ResourceBarPaths) {
    let mut store = DataStore::new();
    let paths = ResourceBarPaths::bind(&mut store, "play.health").unwrap();
    assert!(paths.publish(&mut store, bar.project()));
    let progress = store.key("play.objective");
    let status = store.path("editor.status");
    assert!(store.set_typed(progress, 0.25_f64));
    assert!(store.set(status, "Scene ready".into()));
    let mut ui = FretTester::mount_with_options(
        fixture(SKIN),
        "PlayInEditor",
        SIZE,
        GAME_TAGS,
        store,
        MountOptions {
            track_changes: true,
            ..MountOptions::default()
        },
    )
    .unwrap();
    let initial = ui.pump(Duration::ZERO).unwrap();
    assert!(
        initial.stats.layout_passes > 0,
        "layout counter must observe initial layout"
    );
    (ui, paths)
}

fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn attach(ui: &mut FretTester, key: &str) -> GameHudMount {
    let node = node(ui, key);
    ui.with_mount(|tree, store, _, mount| GameHudMount::attach(tree, store, mount, node))
        .unwrap()
        .unwrap()
}

fn pooled_text_hud(tag: &str) -> FretTester {
    let source = format!(
        r#"@fret(1)
style (.hidden) {{ opacity: 0 }}
template Main {{
    {tag} {{
        key: "pool"
        text("") @part(slot) {{
            key: "active"; item-key: "0"; width: 120px; height: 24px
            clip-children: true; white-space: "nowrap"; class: "hidden"
        }}
        box @part(slot) {{
            key: "faded"; item-key: "1"; width: 120px; height: 24px; opacity: 0.25
            text("") {{
                key: "faded-text"; width: 120px; height: 24px
                clip-children: true; white-space: "nowrap"
            }}
        }}
        text("Placeholder") @part(slot) {{
            key: "unused"; item-key: "2"; width: 120px; height: 24px; class: "hidden"
        }}
    }}
}}"#,
    );
    let mut ui = FretTester::mount_with_options(
        parse_blueprint(&source).unwrap(),
        "Main",
        SIZE,
        GAME_TAGS,
        DataStore::new(),
        MountOptions {
            track_changes: true,
            ..MountOptions::default()
        },
    )
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    ui
}

#[test]
fn damage_numbers_detach_clears_active_and_expired_slots() {
    let mut ui = pooled_text_hud("game_damage_numbers");
    let mut mount = attach(&mut ui, "pool");
    let active = node(&ui, "active");
    let faded = node(&ui, "faded");
    let faded_text = node(&ui, "faded-text");
    let unused = node(&ui, "unused");
    let active_bounds = ui.tree.paint_bounds(active).unwrap();

    let mut pool = DamageNumberPool::new(2);
    let critical = DamageNumberEvent {
        critical: true,
        ..DAMAGE
    };
    assert_eq!(pool.spawn_at(critical, MOTION, [8.0, 12.0]), Some(0));
    assert_eq!(
        pool.spawn(
            DAMAGE,
            DamageNumberMotion {
                duration: 0.25,
                ..MOTION
            }
        ),
        Some(1)
    );
    assert!(mount.project_damage(&mut ui.tree, &pool));
    assert_eq!(ui.tree.style(faded).unwrap().opacity, 1.0);
    pool.tick(0.25);
    assert!(mount.project_damage(&mut ui.tree, &pool));
    assert_eq!(ui.tree.kind(active), Some(&NodeKind::Text("18!".into())));
    assert_eq!(ui.tree.kind(faded_text), Some(&NodeKind::Text("18".into())));
    assert!(ui.tree.style(active).unwrap().opacity > 0.0);
    assert_eq!(ui.tree.style(faded).unwrap().opacity, 0.0);
    assert_eq!(ui.tree.state_attr(active, "data-critical"), Some("true"));
    assert_ne!(ui.tree.paint_bounds(active).unwrap(), active_bounds);

    mount.detach(&mut ui.tree);

    assert_eq!(ui.tree.kind(active), Some(&NodeKind::Text("".into())));
    assert_eq!(ui.tree.kind(faded_text), Some(&NodeKind::Text("".into())));
    assert_eq!(
        ui.tree.kind(unused),
        Some(&NodeKind::Text("Placeholder".into()))
    );
    assert_eq!(ui.tree.style(active).unwrap().opacity, 0.0);
    assert_eq!(ui.tree.style(faded).unwrap().opacity, 0.25);
    assert_eq!(ui.tree.state_attr(active, "data-critical"), None);
    assert_eq!(ui.tree.paint_bounds(active).unwrap(), active_bounds);
    assert!(!mount.project_damage(&mut ui.tree, &pool));
}

#[test]
fn combat_feed_detach_clears_active_and_expired_slots() {
    let mut ui = pooled_text_hud("game_combat_feed");
    let mut mount = attach(&mut ui, "pool");
    let active = node(&ui, "active");
    let faded = node(&ui, "faded");
    let faded_text = node(&ui, "faded-text");
    let unused = node(&ui, "unused");

    let lane = FeedLane::Regular;
    let mut feed = CombatFeed::new(2, 0);
    assert!(feed.record(lane, 1, "Loot", 1, 2.0));
    assert!(feed.record(lane, 2, "Assist", 1, 0.25));
    let format = |entry: &fret_game::combat::FeedEntry<i32, &str>, buffer: &mut [u8; 64]| {
        let bytes = entry.payload.as_bytes();
        buffer[..bytes.len()].copy_from_slice(bytes);
        bytes.len()
    };
    assert!(mount.project_combat_feed(&mut ui.tree, &feed, lane, format));
    assert_eq!(ui.tree.state_attr(faded, "data-state"), Some("active"));
    feed.tick(0.25);
    assert!(mount.project_combat_feed(&mut ui.tree, &feed, lane, format));
    assert_eq!(ui.tree.kind(active), Some(&NodeKind::Text("Loot".into())));
    assert_eq!(
        ui.tree.kind(faded_text),
        Some(&NodeKind::Text("Assist".into()))
    );
    assert_eq!(ui.tree.style(active).unwrap().opacity, 1.0);
    assert_eq!(ui.tree.style(faded).unwrap().opacity, 0.0);
    assert_eq!(ui.tree.state_attr(active, "data-state"), Some("active"));
    assert_eq!(ui.tree.state_attr(faded, "data-state"), Some("vacant"));

    mount.detach(&mut ui.tree);

    assert_eq!(ui.tree.kind(active), Some(&NodeKind::Text("".into())));
    assert_eq!(ui.tree.kind(faded_text), Some(&NodeKind::Text("".into())));
    assert_eq!(
        ui.tree.kind(unused),
        Some(&NodeKind::Text("Placeholder".into()))
    );
    assert_eq!(ui.tree.style(active).unwrap().opacity, 0.0);
    assert_eq!(ui.tree.style(faded).unwrap().opacity, 0.25);
    assert_eq!(ui.tree.state_attr(active, "data-state"), None);
    assert_eq!(ui.tree.state_attr(faded, "data-state"), None);
    assert!(!mount.project_combat_feed(&mut ui.tree, &feed, lane, format));
}

#[test]
fn vacant_combat_feed_slots_leave_accesskit_without_losing_layout_or_occupancy() {
    let mut ui = pooled_text_hud("game_combat_feed");
    let carrier = node(&ui, "faded");
    let text = node(&ui, "faded-text");
    let unused = node(&ui, "unused");
    let bounds = ui.tree.bounds(carrier).unwrap();
    let occupant = ui.tree.occupant_id(carrier).unwrap();
    let mount = attach(&mut ui, "pool");
    let lane = FeedLane::Regular;
    let mut feed = CombatFeed::new(2, 0);
    let format = |entry: &fret_game::combat::FeedEntry<i32, &str>, buffer: &mut [u8; 64]| {
        let bytes = entry.payload.as_bytes();
        buffer[..bytes.len()].copy_from_slice(bytes);
        bytes.len()
    };
    let root = ui.root();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut layout = TextLayoutCache::new();
    let graft = GraftTarget {
        tree_id: accesskit::TreeId::ROOT,
        scale: 1.0,
    };
    let initial = bridge.update(&ui.tree, root, &mut layout, graft);
    let mut initial = initial.into_iter();
    let mut consumer = Tree::new(initial.next().unwrap(), true);
    let mut changes = Changes::default();
    for update in initial {
        consumer.update_and_process_changes(update, &mut changes);
    }
    assert!(bridge.published_id(unused).is_none());
    assert!(bridge.published_id(text).is_none());

    assert!(feed.record(lane, 1, "Loot", 1, 2.0));
    for (key, label) in [(2, "Assist"), (3, "Shield")] {
        assert!(feed.record(lane, key, label, 1, 0.25));
        assert!(mount.project_combat_feed(&mut ui.tree, &feed, lane, format));
        for update in bridge.update(&ui.tree, root, &mut layout, graft) {
            consumer.update_and_process_changes(update, &mut changes);
        }
        let live_id = bridge.published_id(text).unwrap();
        assert!(
            consumer
                .state()
                .node_by_tree_local_id(live_id, accesskit::TreeId::ROOT)
                .is_some()
        );
        assert_eq!(ui.tree.kind(text), Some(&NodeKind::Text(label.into())));
        feed.tick(0.25);
        assert!(mount.project_combat_feed(&mut ui.tree, &feed, lane, format));
        for update in bridge.update(&ui.tree, root, &mut layout, graft) {
            consumer.update_and_process_changes(update, &mut changes);
        }
        assert!(
            consumer
                .state()
                .node_by_tree_local_id(live_id, accesskit::TreeId::ROOT)
                .is_none()
        );
        assert_eq!(ui.tree.bounds(carrier), Some(bounds));
        assert!(occupant.is_live_in(&ui.tree));
    }
}

#[test]
fn resource_bar_mirrors_all_four_physical_intervals_in_rtl() {
    let mut bar = ResourceBar::new(
        0.75,
        1.0,
        TrailDecay::Linear {
            units_per_second: 1.0,
        },
    );
    bar.set_current(0.5);
    bar.set_preview_delta(-0.25);
    bar.set_shield(0.125);
    let (mut ui, _) = hud(&bar);
    let mount = attach(&mut ui, "health");
    let nodes = ["current", "ghost", "preview", "shield"].map(|key| node(&ui, key));
    let health = node(&ui, "health");
    assert!(mount.project_resource(&mut ui.tree, bar.project()));
    ui.pump(Duration::ZERO).unwrap();
    let ltr = nodes.map(|node| ui.tree.paint_bounds(node).unwrap());
    ui.tree
        .set_root_language(fret_core::layout::Direction::Rtl, None);
    ui.pump(Duration::ZERO).unwrap();
    assert!(mount.project_resource(&mut ui.tree, bar.project()));
    ui.pump(Duration::ZERO).unwrap();
    let root = ui.tree.bounds(health).unwrap();
    for (node, bounds) in nodes.into_iter().zip(ltr) {
        let rtl = ui.tree.paint_bounds(node).unwrap();
        assert_eq!(rtl.width, bounds.width);
        assert_eq!(
            rtl.x - root.x,
            root.width - (bounds.x - root.x + bounds.width)
        );
    }
}

fn forward(yaw: f32) -> [f32; 3] {
    let (sin, cos) = yaw.to_radians().sin_cos();
    [sin, 0.0, -cos]
}

#[derive(Default)]
struct LayoutCount(AtomicUsize);

impl UiObserver for LayoutCount {
    fn on_frame(&self, stats: CoreFrameStats) {
        self.0.fetch_add(stats.layout_passes, Ordering::Relaxed);
    }
}

#[test]
fn mounted_120_hz_game_telemetry_paints_without_allocating_or_relayout() {
    let mut bar = ResourceBar::new(
        1.0,
        0.125,
        TrailDecay::Linear {
            units_per_second: 0.5,
        },
    );
    let (mut ui, paths) = hud(&bar);
    let mut opaque_shield = bar.project();
    opaque_shield.shield = 1.0;
    assert!(paths.publish(&mut ui.store, opaque_shield));
    let root = ui.tree.parent(node(&ui, "health")).unwrap();
    let sticky_style = NodeStyle::default().with(|style| {
        style.width = Length::Px(1.0);
        style.height = Length::Px(1.0);
        style.position = Position::Sticky;
    });
    for _ in 0..9 {
        let sticky = ui.tree.spawn(NodeKind::Box, sticky_style.clone());
        ui.tree.append_child(root, sticky).unwrap();
    }
    ui.pump(Duration::ZERO).unwrap();
    let health = attach(&mut ui, "health");
    let compass = attach(&mut ui, "tape");
    let threats = attach(&mut ui, "threats");
    let damage = attach(&mut ui, "damage");
    let tape = CompassTape::new(90.0, 0.0).unwrap();
    let mut ring = ThreatRing::new(1);
    let mut pool = DamageNumberPool::new(1);
    assert_eq!(ring.record(FORWARD, 1.0, 1.5), Some(0));
    assert_eq!(pool.spawn(DAMAGE, MOTION), Some(0));
    let ids = [
        "current",
        "ghost",
        "preview",
        "shield-ink",
        "waypoint",
        "bearing",
        "damage-number",
    ]
    .map(|key| node(&ui, key));
    let [
        current,
        ghost,
        preview,
        shield_ink,
        waypoint,
        bearing,
        damage_number,
    ] = ids;
    assert!(health.project_resource(&mut ui.tree, bar.project()));
    assert!(compass.project_compass(&mut ui.tree, &[tape.project(-30.0, 0.0, 1.0)]));
    assert!(threats.project_threats(&mut ui.tree, &ring, forward(-30.0)));
    assert!(damage.project_damage(&mut ui.tree, &pool));
    ui.pump(Duration::ZERO).unwrap();
    let timestep = 1.0 / 120.0;
    let mut text = TextLayoutCache::new();
    let glyph = &ui.draw_list().glyphs()[0];
    text.register_font_blob(ui.glyph_font(glyph.key.font_id).unwrap().face.data.clone());
    let mut cache = PaintCache::new();
    let mut list = DrawList::new();
    let input = SurfaceFrameInput::new(ui.root(), ViewportMetrics::new(SIZE.into()), 1.0, timestep);
    let mut present = |ui: &mut FretTester| {
        SurfaceFrame {
            tree: &mut ui.tree,
            store: &mut ui.store,
            text: &mut text,
            paint_cache: &mut cache,
            draw_list: &mut list,
        }
        .finish(input, |input, tree, text| {
            input.layout(tree, text);
            None
        })
    };
    present(&mut ui);
    let layout_bounds = ids.map(|id| ui.tree.bounds(id).unwrap());
    let initial_waypoint = ui.tree.paint_bounds(waypoint).unwrap();
    let initial_damage = ui.tree.paint_bounds(damage_number).unwrap();
    let initial_threat = ui.tree.paint_bounds(bearing).unwrap();
    let observer = Arc::new(LayoutCount::default());
    ui.tree.set_observer(Some(observer.clone()));
    // Warm the changed paint transforms and opacity lanes before taking the budget.
    let mut warming = bar.project();
    warming.current = 0.5;
    warming.ghost_trail = 0.8;
    warming.preview = 0.4;
    warming.shield = 0.25;
    assert!(health.project_resource(&mut ui.tree, warming));
    assert!(compass.project_compass(&mut ui.tree, &[tape.project(1.0, 0.0, 1.0)]));
    assert!(threats.project_threats(&mut ui.tree, &ring, forward(1.0)));
    pool.tick(timestep);
    assert!(damage.project_damage(&mut ui.tree, &pool));
    assert!(present(&mut ui).repainted);
    let (_, allocations) = measure_allocations(|| {
        let ui = &mut ui;
        for frame in 1..=120 {
            let fraction = frame as f32 / 120.0;
            if frame == 1 {
                bar.set_current(0.5);
            }
            bar.set_preview_delta(-0.2 * fraction);
            bar.set_shield(fraction);
            bar.tick(timestep);
            ring.tick(timestep);
            pool.tick(timestep);
            let sample = bar.project();
            assert!(health.project_resource(&mut ui.tree, sample));
            let yaw = -30.0 + 60.0 * fraction;
            assert!(compass.project_compass(&mut ui.tree, &[tape.project(yaw, 0.0, 1.0)]));
            assert!(threats.project_threats(&mut ui.tree, &ring, forward(yaw)));
            assert!(damage.project_damage(&mut ui.tree, &pool));
            let presented = present(ui);
            assert!(presented.repainted, "frame {frame} must repaint");
            assert_eq!(observer.0.load(Ordering::Relaxed), 0, "frame {frame}");
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(ids.map(|id| ui.tree.bounds(id).unwrap()), layout_bounds);
    assert_eq!(
        ui.tree.paint_bounds(current).unwrap().width,
        layout_bounds[0].width * 0.5
    );
    assert!(
        (ui.tree.paint_bounds(ghost).unwrap().width - layout_bounds[1].width * 0.5625).abs() < 0.01
    );
    assert!(
        (ui.tree.paint_bounds(preview).unwrap().width - layout_bounds[2].width * 0.2).abs() < 0.01
    );
    assert_eq!(ui.tree.style(shield_ink).unwrap().opacity, 1.0);
    assert!(ui.tree.paint_bounds(waypoint).unwrap().x < initial_waypoint.x);
    assert!(ui.tree.paint_bounds(damage_number).unwrap().y < initial_damage.y);
    assert_ne!(ui.tree.paint_bounds(bearing).unwrap(), initial_threat);
    assert!(ui.tree.style(damage_number).unwrap().opacity < 0.5);
    assert!(ui.check_layout_anomalies().is_empty());

    ui.tree.mark_dirty(ui.root(), DirtyFlags::PAINT);
    ui.pump(Duration::ZERO).unwrap();
    let rendered = CpuGoldenRenderer::default().capture(&ui).unwrap().image;
    let hud_backdrop = rendered.pixel(0, rendered.size()[1] - 1).unwrap();
    let tape_bounds = ui.tree.bounds(node(&ui, "tape")).unwrap();
    let tape_backdrop = rendered
        .pixel(tape_bounds.x as u32, tape_bounds.y as u32 + 1)
        .unwrap();
    for (key, backdrop) in [
        ("waypoint", tape_backdrop),
        ("bearing-ink", hud_backdrop),
        ("damage-number", hud_backdrop),
    ] {
        let bounds = ui.tree.paint_bounds(node(&ui, key)).unwrap();
        assert!(rendered.ink_bounds(bounds, backdrop, 3).is_some(), "{key}");
    }
}

#[test]
fn hud_layout_keeps_content_inside_the_local_safe_area_in_rtl() {
    let mut ui = FretTester::mount(
        parse_blueprint(
            r#"@fret(1)
template Main {
    row { width: 960px; height: 320px
        box { width: 640px; height: 320px }
        box { key: "pane"; width: 320px; height: 320px; direction: "rtl"
            box { key: "safe"; box { key: "fill"; width: 100%; height: 100% } }
        }
    }
}"#,
        )
        .unwrap(),
        "Main",
        (960.0, 320.0),
        &[],
    )
    .unwrap();
    let content = node(&ui, "safe");
    let mut pane_metrics = ViewportMetrics::new([320.0, 320.0]);
    pane_metrics.safe_area = Edges {
        left: 40.0,
        right: 4.0,
        top: 24.0,
        bottom: 16.0,
    };
    let hud = HudRoot::new(0.8).unwrap();
    let local = hud
        .apply_layout(&mut ui.tree, content, pane_metrics)
        .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let pane = ui.tree.bounds(node(&ui, "pane")).unwrap();
    let laid_out = ui.tree.bounds(content).unwrap();
    assert_eq!(laid_out, local.translated([pane.x, pane.y]));
    assert_eq!(ui.tree.bounds(node(&ui, "fill")), Some(laid_out));
    assert_eq!(local.width, 224.0);
    assert_eq!(local.height, 280.0);
}

#[test]
fn warmed_threat_and_damage_pools_tick_and_reuse_slots_without_allocating() {
    let mut ring = ThreatRing::new(8);
    let mut pool = DamageNumberPool::new(8);
    let motion = DamageNumberMotion {
        duration: 0.125,
        ..MOTION
    };
    assert_eq!(ring.record(FORWARD, 1.0, 0.125), Some(0));
    assert_eq!(pool.spawn(DAMAGE, motion), Some(0));
    let (_, allocs) = measure_allocations(|| {
        for frame in 0..120 {
            let yaw = frame as f32;
            if frame % 15 == 0 {
                ring.record(forward(yaw), 0.5, motion.duration);
                pool.spawn(DAMAGE, motion);
            }
            for sample in ring.projections(forward(yaw)) {
                std::hint::black_box(sample);
            }
            for slot in 0..pool.capacity() {
                std::hint::black_box(pool.project(slot));
            }
            ring.tick(1.0 / 120.0);
            pool.tick(1.0 / 120.0);
        }
    });
    assert_eq!(allocs, 0);
}

#[derive(Default)]
struct Changes {
    labels: Vec<String>,
    values: Vec<f64>,
}

impl TreeChangeHandler for Changes {
    fn node_added(&mut self, _: &accesskit_consumer::NodeRef<'_>) {}

    fn node_updated(
        &mut self,
        old: &accesskit_consumer::NodeRef<'_>,
        new: &accesskit_consumer::NodeRef<'_>,
    ) {
        if new.role() == accesskit::Role::Status
            && old.label() != new.label()
            && let Some(label) = new.label()
        {
            self.labels.push(label);
        }
        if new.role() == accesskit::Role::ProgressIndicator
            && old.numeric_value() != new.numeric_value()
            && let Some(value) = new.numeric_value()
        {
            self.values.push(value);
        }
    }

    fn focus_moved(
        &mut self,
        _: Option<&accesskit_consumer::NodeRef<'_>>,
        _: Option<&accesskit_consumer::NodeRef<'_>>,
    ) {
    }
    fn node_removed(&mut self, _: &accesskit_consumer::NodeRef<'_>) {}
}

fn accessible<'a>(
    consumer: &'a Tree,
    bridge: &Accessibility,
    node: NodeId,
) -> accesskit_consumer::NodeRef<'a> {
    consumer
        .state()
        .node_by_tree_local_id(bridge.published_id(node).unwrap(), accesskit::TreeId::ROOT)
        .unwrap()
}

#[test]
fn single_tree_pie_preserves_lexical_themes_and_updates_live_accesskit() {
    let mut bar = ResourceBar::new(
        0.75,
        0.0,
        TrailDecay::Linear {
            units_per_second: 1.0,
        },
    );
    let (mut ui, _) = hud(&bar);
    let health = attach(&mut ui, "health");
    let health_node = node(&ui, "health");
    let studio = ui.tree.parent(node(&ui, "indicator")).unwrap();
    let objective = node(&ui, "game-objective");
    let objective_meter = ui
        .mounted()
        .unwrap()
        .live_nodes()
        .find(|&id| {
            ui.tree.semantic_node(id).is_some_and(|semantic| {
                semantic.role == fret_core::semantics::SemanticsRole::ProgressIndicator
                    && semantic.label.as_deref() == Some("Secure relay")
            })
        })
        .unwrap();
    let mut environment = SurfaceEnvironment::new(ViewportMetrics::new(SIZE.into()), 1.0, 1.0);
    let root = ui.root();
    environment.color_scheme = Some(ColorScheme::Dark);
    ui.store
        .set_surface_environment(&ui.tree, root, environment);
    assert!(health.project_resource(&mut ui.tree, bar.project()));
    ui.pump(Duration::ZERO).unwrap();
    let background = |ui: &FretTester, node| ui.tree.style(node).unwrap().background;
    let game_panel = Color::from_hex("#0B1420F5").unwrap();
    assert_eq!(background(&ui, studio), Color::from_hex("#1B1B1B").unwrap());
    assert_eq!(background(&ui, objective), game_panel);
    let width = ui.tree.bounds(objective).unwrap().width;

    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut text = TextLayoutCache::new();
    let graft = GraftTarget {
        tree_id: accesskit::TreeId::ROOT,
        scale: 1.0,
    };
    let mut initial = bridge.update(&ui.tree, root, &mut text, graft).into_iter();
    let mut consumer = Tree::new(initial.next().unwrap(), true);
    let mut changes = Changes::default();
    for update in initial {
        consumer.update_and_process_changes(update, &mut changes);
    }
    assert_eq!(
        accessible(&consumer, &bridge, studio).role(),
        accesskit::Role::Status
    );
    assert_eq!(
        accessible(&consumer, &bridge, studio).label().as_deref(),
        Some("Scene ready")
    );
    let meter = accessible(&consumer, &bridge, health_node);
    assert_eq!(meter.role(), accesskit::Role::ProgressIndicator);
    assert_eq!(meter.label().as_deref(), Some("Health"));
    assert_eq!(meter.numeric_value(), Some(75.0));
    assert_eq!(meter.max_numeric_value(), Some(100.0));
    assert_eq!(
        accessible(&consumer, &bridge, objective_meter).numeric_value(),
        Some(25.0)
    );

    ui.with_mount(|tree, store, _, mount| mount.set_themes(tree, store, ["game::tv".into()]))
        .unwrap()
        .unwrap();
    environment.color_scheme = Some(ColorScheme::Light);
    ui.store
        .set_surface_environment(&ui.tree, root, environment);
    let status = ui.store.path("editor.status");
    let progress = ui.store.key("play.objective");
    assert!(ui.store.set(status, "Running simulation".into()));
    assert!(ui.store.set_typed(progress, 0.75_f64));
    bar.set_current(0.5);
    assert!(health.project_resource(&mut ui.tree, bar.project()));
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.bounds(objective).unwrap().width, width * 1.5);
    assert_eq!(background(&ui, studio), Color::from_hex("#DFDFE3").unwrap());
    assert_eq!(background(&ui, objective), game_panel);
    changes = Changes::default();
    for update in bridge.update(&ui.tree, root, &mut text, graft) {
        consumer.update_and_process_changes(update, &mut changes);
    }
    assert_eq!(changes.labels, ["Running simulation"]);
    changes.values.sort_unstable_by(f64::total_cmp);
    assert_eq!(changes.values, [50.0, 75.0]);
    assert_eq!(
        accessible(&consumer, &bridge, health_node).numeric_value(),
        Some(50.0)
    );
    assert_eq!(
        accessible(&consumer, &bridge, objective_meter).numeric_value(),
        Some(75.0)
    );
    environment.high_contrast = true;
    ui.store
        .set_surface_environment(&ui.tree, root, environment);
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(background(&ui, studio), Color::from_hex("#050506").unwrap());
    assert_eq!(background(&ui, objective), Color::BLACK);
    assert_eq!(node(&ui, "game-objective"), objective);
    assert_eq!(ui.tree.parent(node(&ui, "indicator")), Some(studio));
    assert!(ui.check_layout_anomalies().is_empty());
}

#[test]
fn mount_binding_rejects_foreign_trees_and_releases_removed_parts() {
    let bar = ResourceBar::new(
        0.5,
        0.0,
        TrailDecay::Linear {
            units_per_second: 1.0,
        },
    );
    let (mut ui, paths) = hud(&bar);
    let mut health = attach(&mut ui, "health");
    let (mut foreign, _) = hud(&bar);
    let health_node = node(&ui, "health");
    ui.with_mount(|tree, _, _, mount| {
        assert!(matches!(
            GameHudMount::attach(tree, &foreign.store, mount, health_node),
            Err(HudMountError::WrongMount)
        ));
    })
    .unwrap();
    assert!(!paths.publish(&mut foreign.store, bar.project()));
    assert!(!health.project_resource(&mut foreign.tree, bar.project()));
    assert_eq!(
        foreign
            .sync_mount(|tree, store, mount, delta| health.sync(tree, store, mount, &delta))
            .unwrap(),
        Err(HudMountError::WrongMount)
    );
    assert!(health.project_resource(&mut ui.tree, bar.project()));
    ui.with_mount(|tree, store, _, mount| {
        let delta = mount.unmount(tree, store);
        health.sync(tree, store, mount, &delta).unwrap();
    })
    .unwrap();
    assert!(!health.project_resource(&mut ui.tree, bar.project()));
}

#[test]
fn empty_hud_accepts_only_the_store_for_its_mount() {
    let blueprint = parse_blueprint(
        "@fret(1)\ntemplate Main { game_damage_numbers { key: \"empty-damage\" } }",
    )
    .unwrap();
    let mut ui = FretTester::mount(blueprint, "Main", SIZE, GAME_TAGS).unwrap();
    let root = node(&ui, "empty-damage");
    let foreign = DataStore::new();
    ui.with_mount(|tree, store, _, mount| {
        assert!(matches!(
            GameHudMount::attach(tree, &foreign, mount, root),
            Err(HudMountError::WrongMount)
        ));
        let hud = GameHudMount::attach(tree, store, mount, root).unwrap();
        assert!(hud.project_damage(tree, &DamageNumberPool::new(0)));
    })
    .unwrap();
}
