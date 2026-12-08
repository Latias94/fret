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
fn per_seat_activatable_stack_routes_real_core_dispatch_verdicts_independently() {
    use fret_core::{FocusMode, InputRoutingVerdict, NavDirection};

    let mut tree = UiTree::new();
    let hud = tree.spawn(NodeKind::Box, NodeStyle::default());
    let p1_menu = tree
        .spawn_child(
            hud,
            NodeKind::Box,
            NodeStyle::default().with(|s| s.focus_mode = FocusMode::All),
        )
        .unwrap();
    let p2_menu = tree
        .spawn_child(
            hud,
            NodeKind::Box,
            NodeStyle::default().with(|s| s.focus_mode = FocusMode::All),
        )
        .unwrap();

    let p1 = SeatId::PRIMARY;
    let p2 = SeatId(1);
    let p3 = SeatId(2);
    let mut stack = ActivatableStack::new(&mut tree, hud, InputRoutePolicy::GAME_ONLY).unwrap();

    // Seat 1 stays GAME_ONLY while Seat 2 pushes UI_ONLY on the same HUD.
    stack
        .push_for_seat(&mut tree, p2, p2_menu, InputRoutePolicy::UI_ONLY)
        .unwrap();
    assert!(tree.set_focus_for_seat(hud, p2, p2_menu));

    let p1_resp = tree.dispatch(
        hud,
        InputEvent::Navigate {
            direction: NavDirection::Down,
            device: ActiveInputDevice::Gamepad,
            seat: p1,
        },
        Default::default(),
    );
    let p2_resp = tree.dispatch(
        hud,
        InputEvent::Navigate {
            direction: NavDirection::Down,
            device: ActiveInputDevice::Gamepad,
            seat: p2,
        },
        Default::default(),
    );
    assert_eq!(p1_resp.verdict, InputRoutingVerdict::PassToEngine);
    assert_ne!(
        p2_resp.verdict,
        InputRoutingVerdict::PassToEngine,
        "secondary seat with UI_ONLY layer must route to UI in Core dispatch"
    );

    // Reverse: Seat 1 pushes UI_ONLY while Seat 2 pops back to GAME_ONLY and Seat 3 never touched stack.
    stack
        .push_for_seat(&mut tree, p1, p1_menu, InputRoutePolicy::UI_ONLY)
        .unwrap();
    assert!(tree.set_focus_for_seat(hud, p1, p1_menu));
    assert_eq!(stack.pop_for_seat(&mut tree, p2).unwrap(), Some(p2_menu));

    let p1_ui = tree.dispatch(
        hud,
        InputEvent::Navigate {
            direction: NavDirection::Up,
            device: ActiveInputDevice::Gamepad,
            seat: p1,
        },
        Default::default(),
    );
    let p2_game = tree.dispatch(
        hud,
        InputEvent::Navigate {
            direction: NavDirection::Up,
            device: ActiveInputDevice::Gamepad,
            seat: p2,
        },
        Default::default(),
    );
    let p3_game = tree.dispatch(
        hud,
        InputEvent::Navigate {
            direction: NavDirection::Up,
            device: ActiveInputDevice::Gamepad,
            seat: p3,
        },
        Default::default(),
    );
    assert_ne!(p1_ui.verdict, InputRoutingVerdict::PassToEngine);
    assert_eq!(
        p2_game.verdict,
        InputRoutingVerdict::PassToEngine,
        "primary seat UI_ONLY must not override secondary seat GAME_ONLY"
    );
    assert_eq!(
        p3_game.verdict,
        InputRoutingVerdict::PassToEngine,
        "primary seat UI_ONLY must not override untouched seat inheriting HUD base GAME_ONLY"
    );
    let scope = tree
        .scope_tree()
        .scope_for(hud, fret_core::ScopeKind::ActiveStack)
        .unwrap();
    assert_eq!(
        tree.scope_record(scope).unwrap().policy.input_route_policy,
        fret_core::InputRoutePolicy::UiOnly
    );
    assert_eq!(
        tree.scope_record_for_seat(scope, p3)
            .unwrap()
            .policy
            .input_route_policy,
        fret_core::InputRoutePolicy::EngineOnly
    );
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

    // Non-finite material parameters (NaN, +Inf, -Inf) must sanitize cleanly without panicking.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let s = RadialSweepParams {
            progress: bad,
            start_angle_rad: bad,
            inner_radius: bad,
            outer_radius: bad,
            active_color: [bad; 4],
            track_color: [bad; 4],
        }
        .to_payload();
        let inner = f32::from_le_bytes(s.bytes[8..12].try_into().unwrap());
        let outer = f32::from_le_bytes(s.bytes[12..16].try_into().unwrap());
        assert!(inner.is_finite() && outer.is_finite() && inner < outer && outer <= 0.5);

        let g = SegmentedGaugeParams {
            fill: bad,
            segments: bad,
            gap: bad,
            ghost: bad,
            fill_color: [bad; 4],
            track_color: [bad; 4],
            ghost_color: [bad; 4],
        }
        .to_payload();
        let segs = f32::from_le_bytes(g.bytes[4..8].try_into().unwrap());
        assert!(segs.is_finite() && segs >= 1.0);

        let r = MaskedReticleParams {
            spread: bad,
            thickness: bad,
            hit_flash: bad,
            inner_mask: bad,
            reticle_color: [bad; 4],
            hit_color: [bad; 4],
        }
        .to_payload();
        let spread = f32::from_le_bytes(r.bytes[0..4].try_into().unwrap());
        assert!(spread.is_finite() && (0.02..=0.45).contains(&spread));
    }
}

#[test]
fn damage_pool_extreme_anchor_and_drift_stay_finite() {
    let mut pool = DamageNumberPool::new(1);
    let motion = DamageNumberMotion {
        duration: 1.0,
        drift: [f32::MAX, f32::MAX],
        arc_height: 0.0,
    };
    let slot = pool
        .spawn_at(
            DamageNumberEvent {
                amount: 42.0,
                critical: false,
            },
            motion,
            [f32::MAX, f32::MAX],
        )
        .unwrap();
    pool.tick(0.5);
    let projected = pool.project(slot).unwrap();
    assert!(projected.offset[0].is_finite());
    assert!(projected.offset[1].is_finite());
}

#[test]
fn dialog_box_advances_on_extended_grapheme_clusters_matching_core() {
    let mut dialog = DialogBox::new("e\u{0301}X", 10.0).unwrap();
    assert_eq!(dialog.total_chars(), 2);
    assert!(dialog.tick(0.1));
    assert_eq!(dialog.visible_chars(), 1);
    assert_eq!(dialog.visible_text(), "e\u{0301}");
    assert!(!dialog.is_complete());
    assert!(dialog.tick(0.1));
    assert_eq!(dialog.visible_chars(), 2);
    assert_eq!(dialog.visible_text(), "e\u{0301}X");
    assert!(dialog.is_complete());

    // ZWJ family emoji + punctuation is 2 grapheme clusters.
    dialog.set_line("👨\u{200d}👩\u{200d}👧\u{200d}👦!");
    assert_eq!(dialog.total_chars(), 2);
    assert!(dialog.tick(0.1));
    assert_eq!(dialog.visible_chars(), 1);
    assert!(!dialog.is_complete());
    assert!(dialog.tick(0.1));
    assert_eq!(dialog.visible_chars(), 2);
    assert!(dialog.is_complete());
}

#[test]
fn shared_chat_overlay_preserves_other_seat_pointer_filter_and_ticks_once() {
    use fret_core::PointerFilter;
    use fret_game::chat::{ChatOverlay, ChatTiming};

    let mut tree = UiTree::new();
    let hud = tree.spawn(NodeKind::Box, NodeStyle::default());
    let chat_root = tree
        .spawn_child(hud, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let p1 = SeatId::PRIMARY;
    let p2 = SeatId(1);
    let mut stack = ActivatableStack::new(&mut tree, hud, InputRoutePolicy::GAME_ONLY).unwrap();
    let mut chat = ChatOverlay::new(
        &mut tree,
        &stack,
        chat_root,
        ChatTiming {
            hold_seconds: 1.0,
            fade_in_seconds: 0.0,
            fade_out_seconds: 1.0,
        },
    )
    .unwrap();
    assert!(
        chat.set_open_for_seat(&mut tree, &mut stack, p1, true)
            .unwrap()
    );
    assert!(
        chat.set_open_for_seat(&mut tree, &mut stack, p2, true)
            .unwrap()
    );
    assert_eq!(
        tree.style(chat_root).unwrap().pointer_filter,
        PointerFilter::Pass
    );

    // Closing seat 2 must keep chat_root interactive for seat 1 and stay visible!
    assert!(
        chat.set_open_for_seat(&mut tree, &mut stack, p2, false)
            .unwrap()
    );
    assert_eq!(
        tree.style(chat_root).unwrap().pointer_filter,
        PointerFilter::Pass,
        "closing seat 2 must not disable pointer hits for seat 1 on shared chat root"
    );
    chat.tick(&stack, 0.5);
    assert_eq!(chat.project_for_seat(&stack, p1).opacity, 1.0);
    assert!(chat.project_for_seat(&stack, p1).open);
    assert!(!chat.project_for_seat(&stack, p2).open);

    // Closing seat 1 now disables pointer hits and begins fade-out once per frame.
    assert!(
        chat.set_open_for_seat(&mut tree, &mut stack, p1, false)
            .unwrap()
    );
    assert_eq!(
        tree.style(chat_root).unwrap().pointer_filter,
        PointerFilter::IgnoreTree
    );
    chat.tick(&stack, 0.5);
    assert!((chat.project(&stack).opacity - 0.5).abs() < 1e-4);
}

#[test]
fn activatable_stack_detach_restores_seat_default_scope_and_cancel_only_resolves_escape() {
    use fret_core::FocusMode;
    use fret_core::behaviors::DismissReason;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let prev_pane = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let hud = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let panel = tree
        .spawn_child(hud, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let popup = tree
        .spawn_child(panel, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let outside = tree
        .spawn_child(hud, NodeKind::Box, NodeStyle::default())
        .unwrap();

    // Host had a previous default scope before the HUD stack attached.
    assert!(tree.set_seat_default_scope(SeatId::PRIMARY, Some(prev_pane)));
    let mut stack = ActivatableStack::new(&mut tree, hud, InputRoutePolicy::GAME_ONLY).unwrap();
    stack
        .push(&mut tree, panel, InputRoutePolicy::UI_ONLY)
        .unwrap();
    assert_eq!(tree.seat_default_scope(SeatId::PRIMARY), Some(panel));

    // Open a managed popover that queues a FocusOutside dismiss attempt (NOT Escape).
    tree.open_layer(
        hud,
        Layer::new(popup, LayerKind::Popover).with(|layer| {
            layer.dismiss_on_escape = true;
            layer.dismiss_on_focus_outside = true;
            layer.managed_dismissal = true;
        }),
    )
    .unwrap();
    let _ = tree
        .node_mut(popup)
        .unwrap()
        .edit_style(|s| s.focus_mode = FocusMode::All);
    let _ = tree
        .node_mut(outside)
        .unwrap()
        .edit_style(|s| s.focus_mode = FocusMode::All);
    assert!(tree.set_focus_in(hud, popup));
    assert!(tree.set_focus_in(hud, outside));

    // Cancel must NOT swallow the unrelated FocusOutside attempt; it pops the stack instead.
    let outcome = stack.handle_cancel(&mut tree, SeatId::PRIMARY).unwrap();
    assert_eq!(outcome, CancelOutcome::Popped(Some(panel)));
    let remaining: Vec<_> = tree.drain_dismiss_attempts().collect();
    assert!(
        remaining
            .iter()
            .any(|attempt| attempt.reason == DismissReason::FocusOutside),
        "FocusOutside attempt must remain for the host to resolve independently"
    );

    // Detaching restores the host's previous default scope.
    stack.detach(&mut tree).unwrap();
    assert_eq!(tree.seat_default_scope(SeatId::PRIMARY), Some(prev_pane));
}

#[test]
fn hud_mount_detach_clears_state_attrs_skips_nested_tags_and_handles_utf8_truncation() {
    let source = r#"@fret(1)
    template Main {
        col {
            width: 640px; height: 480px
            game_damage_numbers {
                key: "dmg"
                width: 200px; height: 60px
                box @part(slot) {
                    key: "d0"; item-key: "0"; width: 120px; height: 24px
                    button { key: "nested"; text("KeepButton") { key: "btn_txt" } }
                    text("0") { key: "val_txt" }
                }
            }
            game_combat_feed {
                key: "feed"
                width: 300px; height: 40px
                text("old") @part(slot) { key: "f0"; item-key: "0"; width: 280px; height: 22px; clip-children: true; white-space: "nowrap" }
            }
        }
    }
    "#;
    let mut tags = fret_base::CONTROL_TAGS.to_vec();
    tags.extend_from_slice(GAME_TAGS);
    let mut ui = FretTester::mount_with_options(
        parse_blueprint(source).unwrap(),
        "Main",
        (640.0, 480.0),
        &tags,
        DataStore::new(),
        MountOptions {
            track_changes: true,
            ..MountOptions::default()
        },
    )
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();

    let dmg_node = ui.tree.find_by_key(ui.root(), "dmg").unwrap();
    let feed_node = ui.tree.find_by_key(ui.root(), "feed").unwrap();
    let mut dmg_mount = ui
        .with_mount(|tree, store, _, mounted| GameHudMount::attach(tree, store, mounted, dmg_node))
        .unwrap()
        .unwrap();
    let feed_mount = ui
        .with_mount(|tree, store, _, mounted| GameHudMount::attach(tree, store, mounted, feed_node))
        .unwrap()
        .unwrap();

    let mut pool = DamageNumberPool::new(1);
    pool.spawn(
        DamageNumberEvent {
            amount: 555.0,
            critical: true,
        },
        DamageNumberMotion {
            duration: 1.0,
            drift: [0.0, 0.0],
            arc_height: 0.0,
        },
    )
    .unwrap();
    assert!(dmg_mount.project_damage(&mut ui.tree, &pool));

    let d0 = ui.tree.find_by_key(ui.root(), "d0").unwrap();
    let btn_txt = ui.tree.find_by_key(ui.root(), "btn_txt").unwrap();
    let val_txt = ui.tree.find_by_key(ui.root(), "val_txt").unwrap();
    assert_eq!(
        ui.tree.kind(btn_txt),
        Some(&NodeKind::Text("KeepButton".into()))
    );
    assert_eq!(ui.tree.kind(val_txt), Some(&NodeKind::Text("555!".into())));
    assert_eq!(ui.tree.state_attr(d0, "data-critical"), Some("true"));

    // Detaching MUST clear controller-owned data-critical on reused node d0!
    dmg_mount.detach(&mut ui.tree);
    assert_eq!(ui.tree.state_attr(d0, "data-critical"), None);

    // Combat feed mid-UTF-8 truncation must trim cleanly to valid UTF-8 prefix instead of keeping stale text.
    let mut feed = CombatFeed::new(1, 1);
    assert!(feed.record(FeedLane::Regular, 1u32, "好".repeat(30), 1, 5.0));
    assert!(
        feed_mount.project_combat_feed(&mut ui.tree, &feed, FeedLane::Regular, |e, buf| {
            let bytes = e.payload.as_bytes();
            let n = bytes.len().min(buf.len()); // 64 splits a 3-byte UTF-8 CJK character!
            buf[..n].copy_from_slice(&bytes[..n]);
            n
        })
    );
    let f0 = ui.tree.find_by_key(ui.root(), "f0").unwrap();
    // 64 bytes of 3-byte "好" -> 21 complete chars (63 bytes), NOT stale "old"!
    let expected = "好".repeat(21);
    assert_eq!(ui.tree.kind(f0), Some(&NodeKind::Text(expected.into())));
}
