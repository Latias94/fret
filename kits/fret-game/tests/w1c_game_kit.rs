use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use fret_core::{
    ActiveInputDevice, InputEvent, NodeKind, NodeStyle, SeatId, UiTree,
    behaviors::{Layer, LayerKind},
    layout::{AlignItems, Length, Overflow, ViewportMetrics},
    observe::{CoreFrameStats, UiObserver},
    paint::PaintCache,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::MountOptions,
};
use fret_game::{
    combat::{CombatFeed, DamageNumberEvent, DamageNumberMotion, DamageNumberPool, FeedLane},
    hud_root::{SplitScreenPreset, TvSafeArea},
    materials::{
        GAME_MATERIAL_RECIPES, MaskedReticleParams, RadialSweepParams, SegmentedGaugeParams,
    },
    mount::{GAME_TAGS, GameHudMount},
    narrative::DialogBox,
    spatial::{MarkerRayDepth, WorldMarker, WorldMarkerPlacement},
    stack::{ActivatableStack, CancelOutcome, InputRoutePolicy, PromptDevice},
};
use fret_render::{DrawList, Rect};
use fret_test::{FretTester, measure_allocations};

#[derive(Default)]
struct LayoutCounter(AtomicUsize);

impl UiObserver for LayoutCounter {
    fn on_frame(&self, stats: CoreFrameStats) {
        self.0.fetch_add(stats.layout_passes, Ordering::Relaxed);
    }
}

#[test]
fn damage_pool_128_slots_updates_real_amounts_with_zero_relayouts_and_zero_steady_allocs() {
    let mut source = String::from(
        "@fret(1)\ntemplate Main {\n  game_damage_numbers {\n    key: \"dmg\"\n    width: 400px\n    height: 300px\n    pointer-filter: \"ignore-tree\"\n",
    );
    for idx in 0..128 {
        source.push_str(&format!(
            "    text(\"0\") @part(slot) {{ key: \"d{idx}\"; item-key: \"{idx}\"; position: \"absolute\"; inset-left: 0px; inset-top: 0px; width: 64px; height: 22px; clip-children: true; white-space: \"nowrap\" }}\n"
        ));
    }
    source.push_str("  }\n}\n");

    let blueprint = parse_blueprint(&source).unwrap();
    let mut ui = FretTester::mount_with_options(
        blueprint,
        "Main",
        (640.0, 480.0),
        GAME_TAGS,
        DataStore::new(),
        MountOptions {
            track_changes: true,
            ..MountOptions::default()
        },
    )
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();

    let dmg_node = ui.tree.find_by_key(ui.root(), "dmg").unwrap();
    let mount = ui
        .with_mount(|tree, store, _, mounted| GameHudMount::attach(tree, store, mounted, dmg_node))
        .unwrap()
        .unwrap();

    let mut pool = DamageNumberPool::new(128);
    let motion = DamageNumberMotion {
        duration: 1.0,
        drift: [8.0, -24.0],
        arc_height: 10.0,
    };
    for i in 0..128 {
        let idx = pool
            .spawn_at(
                DamageNumberEvent {
                    amount: (100 + i) as f32,
                    critical: i % 5 == 0,
                },
                motion,
                [(i % 8) as f32 * 40.0, (i / 8) as f32 * 16.0],
            )
            .unwrap();
        assert_eq!(idx, i);
    }
    // Pool is full -> spawn_evicting deterministically evicts slot 0 (oldest sequence).
    let evicted = pool
        .spawn_at_evicting(
            DamageNumberEvent {
                amount: 999.0,
                critical: true,
            },
            motion,
            [10.0, 20.0],
        )
        .unwrap();
    assert_eq!(evicted, 0);

    // Warm paint, DrawList glyph capacity, observer invalidations, and text cache with 2 frames (incl. tick motion).
    let mut text = TextLayoutCache::new();
    if let Some(glyph) = ui.draw_list().glyphs().first() {
        text.register_font_blob(ui.glyph_font(glyph.key.font_id).unwrap().face.data.clone());
    }
    let mut cache = PaintCache::new();
    let mut list = DrawList::new();
    let input = SurfaceFrameInput::new(
        ui.root(),
        ViewportMetrics::new([640.0, 480.0]),
        1.0,
        1.0 / 60.0,
    );
    let observer = Arc::new(LayoutCounter::default());
    ui.tree.set_observer(Some(observer.clone()));
    for _ in 0..2 {
        pool.tick(1.0 / 60.0);
        assert!(mount.project_damage(&mut ui.tree, &pool));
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
        });
    }

    // Verify real text & critical attribute updated on slot 0 ("999!", data-critical="true") and slot 1 ("101", None).
    let d0 = ui.tree.find_by_key(ui.root(), "d0").unwrap();
    let d1 = ui.tree.find_by_key(ui.root(), "d1").unwrap();
    assert_eq!(ui.tree.kind(d0), Some(&NodeKind::Text("999!".into())));
    assert_eq!(ui.tree.state_attr(d0, "data-critical"), Some("true"));
    assert_eq!(ui.tree.kind(d1), Some(&NodeKind::Text("101".into())));
    assert_eq!(ui.tree.state_attr(d1, "data-critical"), None);

    observer.0.store(0, Ordering::Relaxed);
    // 1. Live unseen text mutation inside `project_damage` itself must allocate 0 bytes and trigger 0 relayouts.
    let _ = pool.spawn_at_evicting(
        DamageNumberEvent {
            amount: 987.0,
            critical: false,
        },
        motion,
        [20.0, 30.0],
    );
    let (_, project_allocs) = measure_allocations(|| {
        assert!(mount.project_damage(&mut ui.tree, &pool));
    });
    assert_eq!(
        project_allocs, 0,
        "project_damage must perform 0 heap allocations even when mutating unseen slot text"
    );
    assert_eq!(ui.tree.kind(d1), Some(&NodeKind::Text("987".into())));
    // Warm the new string's shaped entry once in TextLayoutCache; verify 0 Taffy relayouts.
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
    });

    // 2. Full steady-state 128-slot motion across 30 frames: 0 relayouts and 0 heap allocations.
    let (_, allocs) = measure_allocations(|| {
        for _ in 0..30 {
            pool.tick(1.0 / 60.0);
            assert!(mount.project_damage(&mut ui.tree, &pool));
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
            });
        }
    });
    assert_eq!(
        observer.0.load(Ordering::Relaxed),
        0,
        "128 pooled damage slots must trigger 0 Taffy relayouts"
    );
    assert_eq!(
        allocs, 0,
        "steady-state 128-slot damage projection + paint must perform 0 heap allocations"
    );
}

#[test]
fn combat_feed_and_world_markers_project_without_relayout_and_honor_behind_camera() {
    let source = r#"@fret(1)
    template Main {
        col {
            width: 640px; height: 480px
            game_combat_feed {
                key: "feed"
                width: 300px; height: 60px
                text("") @part(slot) { key: "f0"; item-key: "0"; width: 280px; height: 22px; clip-children: true; white-space: "nowrap" }
                text("") @part(slot) { key: "f1"; item-key: "1"; width: 280px; height: 22px; clip-children: true; white-space: "nowrap" }
            }
            game_world_markers {
                key: "markers"
                width: 640px; height: 400px
                box @part(slot) { key: "m0"; item-key: "0"; position: "absolute"; width: 24px; height: 24px }
                box @part(slot) { key: "m1"; item-key: "1"; position: "absolute"; width: 24px; height: 24px }
            }
        }
    }
    "#;
    let mut ui = FretTester::mount_with_options(
        parse_blueprint(source).unwrap(),
        "Main",
        (640.0, 480.0),
        GAME_TAGS,
        DataStore::new(),
        MountOptions {
            track_changes: true,
            ..MountOptions::default()
        },
    )
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();

    let feed_node = ui.tree.find_by_key(ui.root(), "feed").unwrap();
    let markers_node = ui.tree.find_by_key(ui.root(), "markers").unwrap();
    let feed_mount = ui
        .with_mount(|tree, store, _, mounted| GameHudMount::attach(tree, store, mounted, feed_node))
        .unwrap()
        .unwrap();
    let marker_mount = ui
        .with_mount(|tree, store, _, mounted| {
            GameHudMount::attach(tree, store, mounted, markers_node)
        })
        .unwrap()
        .unwrap();

    let mut feed = CombatFeed::new(2, 1);
    assert!(feed.record(FeedLane::Regular, 1u32, "Loot +5", 5, 3.0));
    assert!(
        feed_mount.project_combat_feed(&mut ui.tree, &feed, FeedLane::Regular, |e, buf| {
            let bytes = e.payload.as_bytes();
            let n = bytes.len().min(buf.len());
            buf[..n].copy_from_slice(&bytes[..n]);
            n
        })
    );
    let f0 = ui.tree.find_by_key(ui.root(), "f0").unwrap();
    let f1 = ui.tree.find_by_key(ui.root(), "f1").unwrap();
    assert_eq!(ui.tree.kind(f0), Some(&NodeKind::Text("Loot +5".into())));
    assert_eq!(ui.tree.state_attr(f0, "data-state"), Some("active"));
    assert_eq!(ui.tree.state_attr(f1, "data-state"), Some("vacant"));

    // Identity-like projection where z maps to w so negative z is behind camera (w <= 0).
    let view_proj = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 1.0],
        [0.0, 0.0, 0.0, 0.0],
    ];
    let viewport = Rect::new(0.0, 0.0, 640.0, 400.0);
    let safe = Rect::new(32.0, 20.0, 576.0, 360.0);
    let onscreen = WorldMarker {
        id: 1,
        position: [0.0, 0.0, 2.0],
    }
    .project(
        &view_proj,
        viewport,
        safe,
        Some(MarkerRayDepth {
            marker_t: 10.0,
            scene_t: Some(4.0),
        }),
    )
    .unwrap();
    let behind = WorldMarker {
        id: 2,
        position: [0.5, 0.0, -1.0],
    }
    .project(&view_proj, viewport, safe, None)
    .unwrap();
    assert!(matches!(
        onscreen.placement,
        WorldMarkerPlacement::Onscreen(_)
    ));
    assert!(onscreen.occluded);
    assert!(matches!(
        behind.placement,
        WorldMarkerPlacement::Offscreen(ind) if ind.behind_camera
    ));

    assert!(marker_mount.project_world_markers(&mut ui.tree, &[Some(onscreen), Some(behind)]));
    let m0 = ui.tree.find_by_key(ui.root(), "m0").unwrap();
    let m1 = ui.tree.find_by_key(ui.root(), "m1").unwrap();
    assert_eq!(ui.tree.state_attr(m0, "data-occluded"), Some("true"));
    assert_eq!(ui.tree.state_attr(m0, "data-offscreen"), None);
    assert_eq!(ui.tree.state_attr(m1, "data-offscreen"), Some("true"));
    assert_eq!(ui.tree.state_attr(m1, "data-behind-camera"), Some("true"));
}

#[test]
fn per_seat_activatable_stack_gates_cancel_on_dismiss_attempt_and_isolates_seats() {
    let mut tree = UiTree::new();
    let hud = tree.spawn(NodeKind::Box, NodeStyle::default());
    let p1_menu = tree
        .spawn_child(hud, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let p2_menu = tree
        .spawn_child(hud, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let popup = tree
        .spawn_child(p1_menu, NodeKind::Box, NodeStyle::default())
        .unwrap();

    let p1 = SeatId::PRIMARY;
    let p2 = SeatId(1);
    let mut stack = ActivatableStack::new(&mut tree, hud, InputRoutePolicy::GAME_ONLY).unwrap();
    stack
        .push_for_seat(&mut tree, p1, p1_menu, InputRoutePolicy::UI_ONLY)
        .unwrap();
    stack
        .push_for_seat(&mut tree, p2, p2_menu, InputRoutePolicy::GAME_AND_UI)
        .unwrap();
    assert_eq!(stack.active_node_for_seat(p1), p1_menu);
    assert_eq!(stack.active_node_for_seat(p2), p2_menu);

    // Open a dismissible popup layer inside p1's menu.
    tree.open_layer_for_seat(
        hud,
        Layer::new(popup, LayerKind::Popover).with(|layer| {
            layer.dismiss_on_escape = true;
            layer.managed_dismissal = true;
        }),
        p1,
    )
    .unwrap();
    let _ = tree.dispatch(
        hud,
        InputEvent::Cancel {
            device: ActiveInputDevice::Gamepad,
            seat: p1,
        },
        Default::default(),
    );
    // First Cancel/B dismisses popup via DismissAttempt and MUST NOT pop p1's menu or disturb p2!
    let outcome = stack.handle_cancel(&mut tree, p1).unwrap();
    assert!(matches!(outcome, CancelOutcome::Dismissed { attempts: 1 }));
    assert_eq!(stack.active_node_for_seat(p1), p1_menu);
    assert_eq!(stack.active_node_for_seat(p2), p2_menu);

    // Second Cancel/B pops only p1's menu; p2 stays open.
    let popped = stack.handle_cancel(&mut tree, p1).unwrap();
    assert_eq!(popped, CancelOutcome::Popped(Some(p1_menu)));
    assert_eq!(stack.active_node_for_seat(p1), hud);
    assert_eq!(stack.active_node_for_seat(p2), p2_menu);

    // PromptDevice::GamepadSteamDeck exists and is distinct.
    assert_ne!(PromptDevice::GamepadSteamDeck, PromptDevice::GamepadXbox);
}

#[test]
fn dialog_box_apply_to_tree_uses_after_shaping_visible_chars_without_relayout() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| {
            s.width = Length::Px(240.0);
            s.height = Length::Px(100.0);
            s.align_items = AlignItems::FLEX_START;
        }),
    );
    let text_node = tree
        .spawn_child(
            root,
            NodeKind::Text("".into()),
            NodeStyle::default().with(|s| {
                s.width = Length::Px(200.0);
                s.overflow_x = Overflow::Hidden;
            }),
        )
        .unwrap();
    let _ = tree
        .node_mut(text_node)
        .unwrap()
        .apply_property("white-space", &fret_core::UiValue::Str("normal".into()));

    let mut dialog = DialogBox::new("Welcome back, commander!", 20.0).unwrap();
    assert!(dialog.apply_to_tree(&mut tree, text_node, false));
    assert_eq!(
        tree.kind(text_node),
        Some(&NodeKind::Text("Welcome back, commander!".into()))
    );
    assert_eq!(
        tree.text_style(text_node).and_then(|s| s.visible_chars),
        Some(0)
    );

    let mut cache = TextLayoutCache::new();
    tree.layout(
        fret_core::layout::LayoutPass::new(ViewportMetrics::new([240.0, 100.0]))
            .with_text(&mut cache, 1.0),
    );
    let observer = Arc::new(LayoutCounter::default());
    tree.set_observer(Some(observer.clone()));

    assert!(dialog.tick(0.25));
    assert!(dialog.apply_to_tree(&mut tree, text_node, false));
    assert!(dialog.visible_chars() >= 4);
    tree.layout(
        fret_core::layout::LayoutPass::new(ViewportMetrics::new([240.0, 100.0]))
            .with_text(&mut cache, 1.0),
    );
    assert_eq!(
        observer.0.load(Ordering::Relaxed),
        0,
        "AfterShaping visible_chars progression must not trigger Taffy relayout"
    );

    // Reduced-motion snaps immediately to full line (None).
    assert!(dialog.apply_to_tree(&mut tree, text_node, true));
    assert_eq!(
        tree.text_style(text_node).and_then(|s| s.visible_chars),
        None
    );
}

#[test]
fn split_screen_tv_overscan_and_material_recipes_satisfy_contracts() {
    let vp = Rect::new(0.0, 0.0, 1920.0, 1080.0);
    let title = TvSafeArea::TitleSafe90.rect(vp).unwrap();
    let action = TvSafeArea::ActionSafe95.rect(vp).unwrap();
    assert_eq!(
        (title.x, title.y, title.width, title.height),
        (96.0, 54.0, 1728.0, 972.0)
    );
    assert_eq!(
        (action.x, action.y, action.width, action.height),
        (48.0, 27.0, 1824.0, 1026.0)
    );

    assert_eq!(SplitScreenPreset::Quad4P.seat_count(), 4);
    assert_eq!(
        SplitScreenPreset::Quad4P.pane(vp, 3),
        Some(Rect::new(960.0, 540.0, 960.0, 540.0))
    );
    assert_eq!(SplitScreenPreset::Horizontal2P.pane(vp, 2), None);

    assert_eq!(GAME_MATERIAL_RECIPES.len(), 4);
    let gauge = SegmentedGaugeParams {
        fill: 0.75,
        segments: 10.0,
        gap: 0.1,
        ghost: 0.9,
        fill_color: [0.2, 0.9, 0.4, 1.0],
        track_color: [0.1, 0.1, 0.1, 0.8],
        ghost_color: [0.9, 0.7, 0.2, 0.8],
    }
    .to_payload();
    assert_eq!(gauge.len, 64);
    let reticle = MaskedReticleParams {
        spread: 0.12,
        thickness: 0.01,
        hit_flash: 0.5,
        inner_mask: 0.03,
        reticle_color: [1.0, 1.0, 1.0, 1.0],
        hit_color: [1.0, 0.2, 0.2, 1.0],
    }
    .to_payload();
    assert_eq!(reticle.len, 48);
    let sweep = RadialSweepParams {
        progress: 0.5,
        start_angle_rad: -std::f32::consts::FRAC_PI_2,
        inner_radius: 0.3,
        outer_radius: 0.48,
        active_color: [0.5, 0.9, 0.8, 1.0],
        track_color: [0.1, 0.2, 0.3, 0.6],
    }
    .to_payload();
    assert_eq!(sweep.len, 48);
}
