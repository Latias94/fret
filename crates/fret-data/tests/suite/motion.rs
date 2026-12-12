use fret_core::{
    ActiveInputDevice, ChangeSource, DirtyFlags, FocusMode, InputEvent, NodeId, NodeKind,
    PseudoState, SeatId, UiAction, UiTree,
    layout::{AxisSizing, DisplayMode, LayoutPass, Length, ViewportMetrics},
};
use fret_data::{
    DataStore, SurfaceEnvironment, UiValue, parse_blueprint,
    patch::{MountOptions, MountedBlueprint, mount_blueprint, patch_blueprint},
    runtime::{BundleMountOptions, FretBundle},
};
use fret_render::Color;

fn mount(source: &str, tree: &mut UiTree, store: &mut DataStore) -> MountedBlueprint {
    mount_blueprint(tree, store, parse_blueprint(source).unwrap(), "Main", None).unwrap()
}

fn reload(source: &str, tree: &mut UiTree, store: &mut DataStore, mounted: &mut MountedBlueprint) {
    patch_blueprint(tree, store, mounted, parse_blueprint(source).unwrap()).unwrap();
}

fn opacity(tree: &UiTree, node: NodeId) -> f32 {
    tree.style(node).unwrap().opacity
}

fn layout(tree: &mut UiTree, size: [f32; 2]) {
    tree.layout(LayoutPass::new(ViewportMetrics::new(size)));
}

fn actions(tree: &mut UiTree, store: &DataStore) -> Vec<(NodeId, String)> {
    tree.drain_actions()
        .map(|event| match event {
            UiAction::Trigger {
                source,
                action,
                payload: None,
                ..
            } => (
                source,
                store.action_interner().resolve(action).unwrap().to_owned(),
            ),
            _ => panic!("unexpected action {event:?}"),
        })
        .collect()
}

#[test]
fn named_tracks_and_stagger_use_the_reactive_row_scope() {
    let source = r#"@fret(1)
extern readonly stagger: Duration = "stagger"
keyframes fade { from { opacity: 0 } to { opacity: 1 } }
keyframes slide { from { x: 0px } to { x: 20px } }
export component Main() {
    col &list {
        for item, idx in [1, 2] key item {
            row @animation(track: "fade", frames: fade, duration: 200ms, delay: idx * stagger, curve: .linear, fill: .both)
                @animation(track: "slide", frames: slide, duration: 200ms, delay: idx * stagger, curve: .linear, fill: .both)
        }
        row @animation(track: "fade", frames: fade, duration: 200ms, delay: stagger, curve: .linear, fill: .both)
            @animation(track: "slide", frames: slide, duration: 200ms, delay: stagger, curve: .linear, fill: .both)
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let stagger = store.path("stagger");
    assert!(store.set(stagger, UiValue::F64(100.0)));
    let mut mounted = mount(source, &mut tree, &mut store);
    let [first, second, delayed]: [NodeId; 3] = tree
        .children(mounted.named_node("list").unwrap())
        .try_into()
        .unwrap();
    let translation = |tree: &UiTree, node| {
        tree.transform(node)
            .map_or(0.0, |transform| transform.translate[0])
    };
    assert!(tree.tick_animations(0.05));
    assert_eq!(
        [
            opacity(&tree, first),
            opacity(&tree, second),
            opacity(&tree, delayed)
        ],
        [0.25, 0.0, 0.0]
    );
    assert_eq!(
        [
            translation(&tree, first),
            translation(&tree, second),
            translation(&tree, delayed)
        ],
        [5.0, 0.0, 0.0]
    );
    assert!(tree.pause_animation(first, Some("fade")));
    assert!(tree.tick_animations(0.1));
    assert_eq!(opacity(&tree, first), 0.25);
    assert!((translation(&tree, first) - 15.0).abs() < 0.001);
    assert!((opacity(&tree, second) - 0.25).abs() < 0.001);
    assert!((opacity(&tree, delayed) - 0.25).abs() < 0.001);

    assert!(store.set(stagger, UiValue::F64(200.0)));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(opacity(&tree, first), 0.25);
    assert_eq!(opacity(&tree, second), 0.0);
    assert_eq!(opacity(&tree, delayed), 0.0);
}

#[test]
fn clearing_one_animation_leaves_other_tracks_at_their_playhead() {
    let source = r#"@fret(1)
extern readonly clear: Bool = "clear"
keyframes fade { from { opacity: 0 } to { opacity: 1 } }
keyframes slide { from { x: 0px } to { x: 40px } }
export component Main() {
    row &target @animation(track: "slide", frames: slide, duration: 1s, curve: .linear, fill: .both) {
        when !clear {
            @animation(track: "fade", frames: fade, duration: 1s, curve: .linear, fill: .both)
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let clear = store.path("clear");
    assert!(store.set(clear, UiValue::Bool(false)));
    let mut mounted = mount(source, &mut tree, &mut store);
    let node = mounted.named_node("target").unwrap();
    let translate = |tree: &UiTree| tree.transform(node).unwrap().translate[0];
    assert!(tree.tick_animations(0.25));
    assert_eq!(opacity(&tree, node), 0.25);
    assert_eq!(translate(&tree), 10.0);
    assert!(store.set(clear, UiValue::Bool(true)));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(opacity(&tree, node), 1.0);
    assert_eq!(translate(&tree), 10.0);
    assert!(tree.tick_animations(0.25));
    assert_eq!(translate(&tree), 20.0);
}

#[test]
fn anchored_portal_tracks_layout_movement_and_reactive_pivot() {
    let source = r#"@fret(1)
extern readonly pivot: Ratio = "pivot"
extern readonly offset: Length = "offset"
export component Main() {
    col &surface(w: 260px, h: 240px) @portal_host(space: .local, clip: .panel, modal: .local) {
        row(h: offset)
        frame &opener(w: 40px, h: 20px)
        frame &popup(w: 100px, h: 50px, scale: 0.5, pivot: (pivot, pivot))
            @portal(to: &surface) @anchor_to(&opener, placement: .bottom_start, collision: .flip_shift)
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let pivot = store.path("pivot");
    let offset = store.path("offset");
    assert!(store.set(pivot, UiValue::F64(0.25)));
    assert!(store.set(offset, Length::Px(0.0).into()));
    let mut mounted = mount(source, &mut tree, &mut store);
    let [opener, popup] = ["opener", "popup"].map(|name| mounted.named_node(name).unwrap());
    for (distance, origin) in [(0.0, 0.25), (35.0, 0.75)] {
        let _ = store.set(pivot, UiValue::F64(origin));
        let _ = store.set(offset, Length::Px(distance).into());
        mounted.flush(&mut tree, &mut store).unwrap();
        layout(&mut tree, [260.0, 240.0]);
        let anchor = tree.bounds(opener).unwrap();
        assert_eq!(anchor.y, distance);
        assert_eq!(
            tree.layer_placement(popup).unwrap().bounds.y,
            anchor.y + anchor.height
        );
        assert_eq!(tree.transform(popup).unwrap().origin, [origin as f32; 2]);
    }
}

#[test]
fn mount_environment_is_available_before_state_initialization_and_expansion() {
    let source = r#"@fret(1)
extern readonly gamepad: Bool = "seat.gamepad"
export component Main() {
    state initial_preference: Bool = $env.prefers_reduced_motion
    out initial: Bool = initial_preference
    out reduced: Bool = $env.prefers_reduced_motion
    col {
        if gamepad { text &hint("Press A") }
        row &width(w: $view.w)
    }
}
"#;
    let bundle = FretBundle::compile_single_module(source).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let gamepad = store.path("seat.gamepad");
    assert!(store.set(gamepad, UiValue::Bool(true)));
    let viewport = ViewportMetrics::new([240.0, 160.0]);
    let mut environment = SurfaceEnvironment::new(viewport, 96.0, 1.0);
    environment.reduced_motion = Some(true);
    let options = BundleMountOptions {
        extern_paths: &[gamepad],
        environment: Some(environment),
        ..Default::default()
    };
    let mut mounted = bundle
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let hint = mounted.named_node("hint").unwrap();
    let port = |name: &str| {
        mounted
            .entry_ports()
            .iter()
            .find(|port| port.port_name_hash == fret_loader::blake3_64(name.as_bytes()))
            .unwrap()
            .port_id
    };
    let [initial, reduced] = [port("initial"), port("reduced")];
    assert_eq!(mounted.output(initial), Some(&UiValue::Bool(true)));
    assert_eq!(mounted.output(reduced), Some(&UiValue::Bool(true)));
    assert_eq!(tree.style(hint).unwrap().display_mode, DisplayMode::Auto);

    assert!(store.set(gamepad, UiValue::Bool(false)));
    environment.reduced_motion = Some(false);
    mounted.set_surface_environment(environment);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mounted.output(initial), Some(&UiValue::Bool(true)));
    assert_eq!(mounted.output(reduced), Some(&UiValue::Bool(false)));
    assert!(tree.kind(hint).is_none());
    let allocations = allocation_counter::measure(|| mounted.flush(&mut tree, &mut store).unwrap());
    assert_eq!(allocations.count_total, 0, "{allocations:?}");
}

#[test]
fn transitions_retarget_both_axes_and_honor_reduced_motion() {
    let source = r#"@fret(1)
export component Main() {
    row &target
        @transition(prop: .x, duration: 200ms, curve: .linear)
        @transition(prop: .y, duration: 200ms, curve: .linear)
        @transition(prop: .opacity, duration: 200ms, curve: .linear) {
        when .focused {
            x: 20px
            y: 40px
            opacity: 0
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(source, &mut tree, &mut store);
    let target = mounted.named_node("target").unwrap();
    tree.set_pseudo_state(target, PseudoState::FOCUSED, true);
    assert!(!tree.tick_animations(0.0));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.has_active_animations());
    tree.clear_dirty();
    assert!(tree.tick_animations(0.1));
    assert_eq!(tree.transform(target).unwrap().translate, [10.0, 20.0]);
    assert_eq!(opacity(&tree, target), 0.5);
    assert_eq!(
        tree.dirty_flags(target),
        DirtyFlags::PAINT | DirtyFlags::HIT
    );

    tree.set_reduced_motion(true);
    assert_eq!(tree.transform(target).unwrap().translate, [20.0, 40.0]);
    assert_eq!(opacity(&tree, target), 0.0);
    tree.set_pseudo_state(target, PseudoState::FOCUSED, false);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.transform(target).is_none());
    assert_eq!(opacity(&tree, target), 1.0);
    assert!(!tree.has_active_animations());
}

#[test]
fn hover_enter_and_leave_before_the_first_tick_cancel_the_color_transition() {
    let source = r#"@fret(1)
export component Main() {
    row &target(bg: #000000) @transition(prop: .bg, duration: 100ms, curve: .linear) {
        when .hover { bg: #ffffff }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(source, &mut tree, &mut store);
    let target = mounted.named_node("target").unwrap();
    tree.set_pseudo_state(target, PseudoState::HOVERED, true);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.has_active_animations());
    assert_eq!(tree.style(target).unwrap().background, Color::BLACK);

    tree.set_pseudo_state(target, PseudoState::HOVERED, false);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(!tree.tick_animations(0.05));
    assert_eq!(tree.style(target).unwrap().background, Color::BLACK);
    assert!(!tree.has_active_animations());
}

#[test]
fn data_flush_starts_a_transition_after_an_idle_tick() {
    let source = r#"@fret(1)
extern readonly alpha: Number = "alpha"
export component Main() {
    row &target(opacity: alpha) @transition(prop: .opacity, duration: 200ms, curve: .linear)
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let alpha = store.key::<f64>("alpha");
    assert!(store.set_typed(alpha, 1.0));
    let mut mounted = mount(source, &mut tree, &mut store);
    let node = mounted.named_node("target").unwrap();
    assert!(store.set_typed(alpha, 0.0));
    assert!(!tree.tick_animations(0.0));
    store.flush_mounts(&mut tree, [&mut mounted]).unwrap();
    assert!(tree.has_active_animations());
    assert!(tree.tick_animations(0.1));
    assert_eq!(opacity(&tree, node), 0.5);
    assert!(tree.tick_animations(0.1));
    assert_eq!(opacity(&tree, node), 0.0);
    assert!(!tree.has_active_animations());
}

#[test]
fn infinite_tracks_survive_reload_and_only_essential_motion_continues() {
    let source = r#"@fret(1)
extern readonly underlying: Number = "underlying"
keyframes pulse {
    from { opacity: 0; x: 0px }
    to { opacity: 1; x: 20px }
}
export component Main() {
    col {
        row &regular(opacity: underlying)
            @animation(track: "pulse", frames: pulse, duration: 1s, curve: .linear, iterations: .infinite)
        row &essential
            @animation(track: "essential", frames: pulse, duration: 1s, curve: .linear, iterations: .infinite, reduced_motion: .keep)
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let base = store.key::<f64>("underlying");
    assert!(store.set_typed(base, 0.75));
    let mut mounted = mount(source, &mut tree, &mut store);
    let [regular, essential] =
        ["regular", "essential"].map(|name| mounted.named_node(name).unwrap());
    assert!(tree.tick_animations(0.25));
    assert_eq!(opacity(&tree, regular), 0.25);
    assert_eq!(tree.transform(regular).unwrap().translate[0], 5.0);
    assert!(store.set_typed(base, 0.625));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(opacity(&tree, regular), 0.25);
    let revised = source.replace("&regular(opacity:", "&regular(w: 120px, opacity:");
    reload(&revised, &mut tree, &mut store, &mut mounted);
    assert_eq!(mounted.named_node("regular"), Some(regular));
    assert_eq!(opacity(&tree, regular), 0.25);
    assert!(tree.tick_animations(0.25));
    assert_eq!(opacity(&tree, regular), 0.5);

    tree.set_reduced_motion(true);
    assert_eq!(opacity(&tree, regular), 0.0);
    assert!(tree.transform(regular).is_none());
    assert!(tree.tick_animations(0.25));
    assert_eq!(opacity(&tree, regular), 0.0);
    assert_eq!(opacity(&tree, essential), 0.75);

    let removed = revised.replace(r#"@animation(track: "pulse", frames: pulse, duration: 1s, curve: .linear, iterations: .infinite)"#, "");
    reload(&removed, &mut tree, &mut store, &mut mounted);
    assert_eq!(opacity(&tree, regular), 0.625);
    assert!(tree.transform(regular).is_none());
    assert_eq!(opacity(&tree, essential), 0.75);
}

#[test]
fn invalid_motion_declarations_cannot_partially_patch_a_mount() {
    let source = "@fret(1)\nexport component Main() { row &stable }";
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut mount = module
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
    let stable = mount.named_node("stable").unwrap();
    mount.take_delta(&mut store);
    for (decl, attach) in [
        ("", "@transition(prop: .display, duration: 180ms)"),
        (
            "",
            "@transition(prop: .opacity, duration: 180ms, curve: .steps)",
        ),
        (
            "",
            r#"@animation(track: "missing", frames: missing, duration: 1s)"#,
        ),
        ("keyframes invalid { 110% { opacity: 0 } }", ""),
        ("keyframes invalid { to { emit missing() } }", ""),
        ("", "@transition(prop: .opacity, duration: 180)"),
    ] {
        let candidate = format!(
            "@fret(1)\n{decl}\nstate discarded: Int = 1\nexport component Main() {{ row &replacement {attach} }}\n"
        );
        let result = parse_blueprint(&candidate)
            .and_then(|blueprint| patch_blueprint(&mut tree, &mut store, &mut mount, blueprint));
        let error = result.expect_err(&candidate);
        assert!(error.span.len > 0, "{candidate}: {error}");
        assert_eq!(tree.children(mount.root()), [stable]);
        assert!(store.find_path("discarded").is_none());
        assert_eq!(mount.take_delta(&mut store), Default::default());
    }
}

#[test]
fn delayed_keyframes_apply_all_fill_modes_and_yield_to_binding_updates() {
    let source = r#"@fret(1)
extern readonly base: Number = "base"
tokens Palette as palette { tint: Color = #ff0000 }
keyframes pulse {
    from { opacity: 0.2; bg: #ff000000; pivot: (0.25, 0.5) }
    to { opacity: 0.8; bg: $palette.tint; pivot: (1.0, 0.5) }
}
export component Main() {
    row &none(opacity: base)
        @animation(track: "pulse", frames: pulse, duration: 1s, curve: .linear, delay: 250ms, iterations: 2, direction: .alternate, fill: .none)
    row &forwards(opacity: base)
        @animation(track: "pulse", frames: pulse, duration: 1s, curve: .linear, delay: 250ms, iterations: 2, direction: .alternate, fill: .forwards)
    row &backwards(opacity: base)
        @animation(track: "pulse", frames: pulse, duration: 1s, curve: .linear, delay: 250ms, iterations: 2, direction: .alternate, fill: .backwards)
    row &both(opacity: base)
        @animation(track: "pulse", frames: pulse, duration: 1s, curve: .linear, delay: 250ms, iterations: 2, direction: .alternate, fill: .both)
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let base = store.key::<f64>("base");
    assert!(store.set_typed(base, 0.6));
    let mut mounted = mount(source, &mut tree, &mut store);
    let nodes =
        ["none", "forwards", "backwards", "both"].map(|name| mounted.named_node(name).unwrap());
    let opacities = |tree: &UiTree| nodes.map(|node| opacity(tree, node));
    assert_eq!(opacities(&tree), [0.6, 0.6, 0.2, 0.2]);
    assert!(tree.tick_animations(0.75));
    assert_eq!(opacities(&tree), [0.5; 4]);
    assert_eq!(
        tree.style(nodes[0]).unwrap().background,
        Color::from_linear(1.0, 0.0, 0.0, 0.5)
    );
    assert_eq!(tree.transform(nodes[0]).unwrap().origin[0], 0.625);

    assert!(store.set_typed(base, 0.7));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(opacities(&tree), [0.5; 4]);
    assert!(tree.tick_animations(0.75));
    assert!(
        opacities(&tree)
            .into_iter()
            .all(|value| (value - 0.65).abs() < 1e-4)
    );
    assert!(tree.tick_animations(0.75));
    assert_eq!(opacities(&tree), [0.7, 0.2, 0.7, 0.2]);
    assert!(!tree.has_active_animations());
    assert!(nodes.into_iter().all(|node| !tree.animation_running(node)));
    assert!(store.set_typed(base, 0.9));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(opacities(&tree), [0.9; 4]);
}

fn start_layout_flip(
    curve: fret_core::behaviors::Curve,
    duration: f32,
) -> (UiTree, fret_core::NodeId) {
    use fret_core::{
        NodeStyle,
        behaviors::TransitionSpec,
        layout::{FlexDirection, LayoutPass, Length, ViewportMetrics},
    };

    let mut tree = UiTree::new();
    let horizontal = NodeStyle::default().with(|style| style.flex_direction = FlexDirection::Row);
    let root = tree.spawn(NodeKind::Box, horizontal);
    let tile = NodeStyle::default().with(|style| {
        style.width = Length::Px(20.0);
        style.height = Length::Px(20.0);
    });
    let spacer = tree.spawn_child(root, NodeKind::Box, tile.clone()).unwrap();
    let moving = tree.spawn_child(root, NodeKind::Box, tile).unwrap();
    tree.set_layout_transition(moving, Some(TransitionSpec { curve, duration }));
    let viewport = ViewportMetrics::new([200.0, 100.0]);
    tree.layout(LayoutPass::new(viewport));
    tree.node_mut(spacer)
        .unwrap()
        .edit_style(|style| style.width = Length::Px(60.0))
        .unwrap();
    tree.layout(LayoutPass::new(viewport));
    assert_eq!(tree.bounds(moving).unwrap().x, 60.0);
    assert_eq!(tree.visual_bounds(moving).unwrap().x, 20.0);
    (tree, moving)
}

#[test]
fn layout_transition_preserves_bezier_overshoot() {
    let (mut tree, moving) = start_layout_flip(
        fret_core::behaviors::Curve::CubicBezier(0.25, 2.0, 0.75, 2.0),
        1.0,
    );
    assert!(tree.tick_animations(0.5));
    assert!((tree.visual_bounds(moving).unwrap().x - 85.0).abs() < 0.01);
    assert!(tree.tick_animations(0.5));
    assert_eq!(tree.visual_bounds(moving).unwrap().x, 60.0);
    assert!(!tree.has_active_animations());
}

#[test]
fn layout_transition_spring_advances_in_seconds_and_rebounds_to_rest() {
    let spring = fret_core::behaviors::Curve::Spring {
        response: 0.4,
        damping: 0.2,
    };
    let (mut tree, moving) = start_layout_flip(spring, 0.1);
    let (mut second_tree, second_moving) = start_layout_flip(spring, 0.9);

    assert!(tree.tick_animations(0.05));
    assert!(second_tree.tick_animations(0.02));
    assert!(second_tree.tick_animations(0.03));
    let early = tree.visual_bounds(moving).unwrap().x;
    assert!((28.0..32.0).contains(&early));
    assert!((second_tree.visual_bounds(second_moving).unwrap().x - early).abs() < 0.001);

    assert!(tree.tick_animations(0.15));
    assert!(tree.visual_bounds(moving).unwrap().x > 70.0);
    assert!(tree.tick_animations(0.20));
    assert!(tree.visual_bounds(moving).unwrap().x < 55.0);
    let _ = tree.tick_animations(5.0);
    assert_eq!(tree.visual_bounds(moving).unwrap().x, 60.0);
    assert!(!tree.has_active_animations());
}

#[test]
fn layout_transition_moves_visual_geometry_without_running_layout_again() {
    let (mut tree, moving) = start_layout_flip(fret_core::behaviors::Curve::Linear, 1.0);
    tree.clear_dirty();
    assert!(tree.tick_animations(0.5));
    assert_eq!(tree.bounds(moving).unwrap().x, 60.0);
    assert_eq!(tree.visual_bounds(moving).unwrap().x, 40.0);
    assert!(!tree.dirty_flags(moving).contains(DirtyFlags::LAYOUT));
    assert!(tree.tick_animations(0.5));
    assert_eq!(tree.visual_bounds(moving).unwrap().x, 60.0);
    assert!(!tree.has_active_animations());
}

#[test]
fn timeline_markers_follow_crossings_and_preserve_source_order_on_reverse_passes() {
    let source = r#"@fret(1)
action near() = "near"
action first() = "first"
action second() = "second"
action late() = "late"
action far() = "far"
keyframes timeline {
    to { opacity: 1; emit far() }
    75% { emit late() }
    from { opacity: 0; emit near() }
    35% { emit first(); emit second() }
}
export component Main() {
    row &target @animation(track: "timeline", frames: timeline, duration: 1s, curve: .ease_in, delay: 125ms, iterations: 2, direction: .alternate)
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount(source, &mut tree, &mut store);
    let id = mounted.named_node("target").unwrap();
    assert!(tree.pending_actions().is_empty());
    for (dt, expected) in [
        (0.125, &["near"][..]),
        (1.0, &["first", "second", "late", "far"]),
        (1.0, &["late", "first", "second", "near"]),
        (0.25, &[]),
    ] {
        let _ = tree.tick_animations(dt);
        let delivered = actions(&mut tree, &store);
        assert!(delivered.iter().all(|(source, _)| *source == id));
        assert!(
            delivered
                .iter()
                .map(|(_, name)| name.as_str())
                .eq(expected.iter().copied()),
            "{delivered:?}"
        );
    }
    assert!(!tree.animation_running(id));
}

#[test]
fn reduced_motion_snaps_a_delayed_animation_and_publishes_its_terminal_emits() {
    let source = r#"@fret(1)
action middle() = "middle"
action settled() = "settled"
action ready() = "ready"
keyframes entrance {
    from { opacity: 0.25 }
    50% { emit middle() }
    100% { opacity: 0.75; emit settled(); emit ready() }
}
export component Main() {
    row &panel @animation(track: "entrance", frames: entrance, duration: 1s, delay: 250ms, iterations: 3, fill: .forwards, curve: .linear)
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount(source, &mut tree, &mut store);
    let panel = mounted.named_node("panel").unwrap();
    assert!(tree.pending_actions().is_empty());
    assert_eq!(opacity(&tree, panel), 1.0);
    tree.set_reduced_motion(true);
    assert_eq!(opacity(&tree, panel), 0.75);
    assert!(!tree.animation_running(panel));
    assert_eq!(
        actions(&mut tree, &store),
        [(panel, "settled".into()), (panel, "ready".into())]
    );
    let _ = tree.tick_animations(3.0);
    assert!(tree.pending_actions().is_empty());
    assert!(tree.drain_cues().next().is_none());
}

#[test]
fn focus_animation_markers_retain_the_gamepad_seat() {
    let source = r#"@fret(1)
action crossed() = "crossed"
keyframes timeline { from { opacity: 0.9 } 12.5% { emit crossed() } to { opacity: 1 } }
export component Main() {
    row(w: 240px, h: 40px) {
        row &first(w: 60px, h: 30px)
        row &second(w: 60px, h: 30px) {
            when .focused { @animation(track: "timeline", frames: timeline, duration: 1s, curve: .linear) }
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(source, &mut tree, &mut store);
    let root = mounted.root();
    let [first, second] = ["first", "second"].map(|name| mounted.named_node(name).unwrap());
    for node in [first, second] {
        tree.set_control_focus_mode(node, Some(FocusMode::All));
    }
    layout(&mut tree, [240.0, 100.0]);
    let seat = SeatId(7);
    assert!(tree.set_focus_for_seat(root, seat, first));
    for (direction, focus) in [
        (fret_core::NavDirection::Right, second),
        (fret_core::NavDirection::Left, first),
    ] {
        let _ = tree.dispatch(
            root,
            InputEvent::Navigate {
                direction,
                device: ActiveInputDevice::Gamepad,
                seat,
            },
            Default::default(),
        );
        assert_eq!(tree.focused_for_seat(seat), Some(focus));
        mounted.flush(&mut tree, &mut store).unwrap();
        let _ = tree.tick_animations(0.25);
    }
    let [action] = tree.pending_actions() else {
        panic!("expected one crossed marker")
    };
    assert!(
        matches!(action, UiAction::Trigger { source, action, source_kind: ChangeSource::Gamepad, seat: origin, .. }
        if *source == second && *origin == seat && store.action_interner().resolve(*action) == Some("crossed"))
    );
    assert!(!tree.animation_running(second));
}

#[test]
fn reloaded_timeline_resolves_new_declared_actions_before_reconciling_nodes() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(
        "@fret(1)\nexport component Main() { row &live(w: 32px) }",
        &mut tree,
        &mut store,
    );
    let id = mounted.named_node("live").unwrap();
    let candidate = r#"@fret(1)
action ready() = "ready"
keyframes timeline { from { opacity: 0 } to { opacity: 1; emit ready() } }
export component Main() {
    row &live(w: 48px) @animation(track: "timeline", frames: timeline, duration: 1s, curve: .linear)
}
"#;
    reload(candidate, &mut tree, &mut store, &mut mounted);
    assert_eq!(mounted.named_node("live"), Some(id));
    let bad = candidate
        .replace("emit ready()", "emit missing()")
        .replace("48px", "72px");
    let result = parse_blueprint(&bad)
        .and_then(|blueprint| patch_blueprint(&mut tree, &mut store, &mut mounted, blueprint));
    assert!(result.is_err());
    assert_eq!(
        tree.style(id).unwrap().w,
        Some(AxisSizing::Fixed(Length::Px(48.0)))
    );
    assert!(tree.tick_animations(1.0));
    assert_eq!(actions(&mut tree, &store), [(id, "ready".into())]);
}

const EXIT: &str = r#"@fret(1)
extern readonly shown: Bool = "shown"
extern readonly caption: String = "caption"
action complete() = "complete"
keyframes enter { from { opacity: 0 } to { opacity: 1 } }
keyframes leave { from { opacity: 1 } to { opacity: 0; emit complete() } }
export component Main() {
    col(w: 200px, h: 100px) {
        if shown {
            frame &panel(w: 80px, h: 30px)
                @animation(frames: enter, track: "enter", duration: 1s, curve: .linear, phase: .enter)
                @animation(frames: leave, track: "leave", duration: 1s, curve: .linear, phase: .exit) {
                text &label(caption)
            }
        }
    }
}
"#;

#[test]
fn entering_and_exiting_keep_one_retained_node_and_resume_from_the_live_sample() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let shown = store.path("shown");
    let caption = store.path("caption");
    assert!(store.set(shown, UiValue::Bool(true)));
    assert!(store.set(caption, "Draft".into()));
    let mut mount = mount(EXIT, &mut tree, &mut store);
    let panel = mount.named_node("panel").unwrap();
    let label = mount.named_node("label").unwrap();
    assert_eq!(opacity(&tree, panel), 0.0);
    assert!(tree.tick_animations(0.25));
    assert_eq!(opacity(&tree, panel), 0.25);
    assert!(tree.tick_animations(0.75));
    layout(&mut tree, [200.0, 100.0]);
    let bounds = tree.bounds(panel).unwrap();
    assert_eq!(opacity(&tree, panel), 1.0);

    assert!(store.set(shown, UiValue::Bool(false)));
    assert!(store.set(caption, "New draft".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.exit_snapshot_bounds(panel), Some(bounds));
    assert_eq!(tree.text_content(label).unwrap().as_str(), "Draft");
    assert!(tree.tick_animations(0.5));
    assert_eq!(opacity(&tree, panel), 0.5);
    assert!(store.set(shown, UiValue::Bool(true)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mount.named_node("panel"), Some(panel));
    assert!(!tree.is_exiting_snapshot(panel));
    assert_eq!(tree.text_content(label).unwrap().as_str(), "New draft");
    assert_eq!(opacity(&tree, panel), 0.5);
    assert!(tree.tick_animations(0.25));
    assert!((0.5..1.0).contains(&opacity(&tree, panel)));
    let _ = tree.tick_animations(1.0);
    assert!(tree.pending_actions().is_empty());

    assert!(store.set(shown, UiValue::Bool(false)));
    mount.flush(&mut tree, &mut store).unwrap();
    let _ = tree.tick_animations(1.0);
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(!tree.is_exiting_snapshot(panel));
    assert!(tree.kind(panel).is_none());
    assert_eq!(actions(&mut tree, &store), [(panel, "complete".into())]);
}

#[test]
fn visible_disabled_branch_retains_its_exit_animation() {
    let source = r#"@fret(1)
extern readonly shown: Bool = "shown"
keyframes fade { from { opacity: 1 } to { opacity: 0 } }
export component Main() {
    col(w: 200px, h: 100px) {
        if shown {
            frame &panel(w: 80px, h: 30px, disabled: true)
                @animation(frames: fade, track: "fade", duration: 100ms, curve: .linear, phase: .exit)
        }
    }
}
"#;
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let shown = store.path("shown");
    assert!(store.set(shown, true.into()));
    let mut mounted = mount(source, &mut tree, &mut store);
    let panel = mounted.named_node("panel").unwrap();
    layout(&mut tree, [200.0, 100.0]);
    let bounds = tree.bounds(panel).unwrap();
    assert!(tree.is_painted(panel));
    assert!(!tree.is_available(panel));

    assert!(store.set(shown, false.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.exit_snapshot_bounds(panel), Some(bounds));
    assert!(tree.tick_animations(0.05));
    assert!((opacity(&tree, panel) - 0.5).abs() < 0.001);
    let _ = tree.tick_animations(0.051);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.kind(panel).is_none());
}

#[test]
fn named_exit_tracks_run_concurrently_and_retain_the_node_until_the_longest_finishes() {
    let source = r#"@fret(1)
extern readonly shown: Bool = "shown"
action faded() = "faded"
action slid() = "slid"
keyframes fade { from { opacity: 1 } to { opacity: 0; emit faded() } }
keyframes slide { from { x: 0px } to { x: 36px; emit slid() } }
export component Main() {
    col(w: 200px, h: 100px) {
        if shown {
            frame &panel(w: 80px, h: 30px)
                @animation(frames: fade, track: "fade", duration: 100ms, curve: .linear, phase: .exit)
                @animation(frames: slide, track: "slide", duration: 180ms, curve: .linear, phase: .exit)
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let shown = store.path("shown");
    assert!(store.set(shown, UiValue::Bool(true)));
    let mut mounted = mount(source, &mut tree, &mut store);
    let panel = mounted.named_node("panel").unwrap();
    layout(&mut tree, [200.0, 100.0]);

    assert!(store.set(shown, UiValue::Bool(false)));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.is_exiting_snapshot(panel));

    assert!(tree.tick_animations(0.05));
    assert!((opacity(&tree, panel) - 0.5).abs() < 0.001);
    assert!((tree.transform(panel).unwrap().translate[0] - 10.0).abs() < 0.001);
    assert!(tree.pending_actions().is_empty());

    assert!(tree.tick_animations(0.07));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.is_exiting_snapshot(panel));
    assert_eq!(opacity(&tree, panel), 0.0);
    assert!((tree.transform(panel).unwrap().translate[0] - 24.0).abs() < 0.001);
    assert_eq!(actions(&mut tree, &store), [(panel, "faded".into())]);

    assert!(tree.tick_animations(0.059));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.animation_running(panel));
    assert!(tree.is_exiting_snapshot(panel));
    assert!(tree.pending_actions().is_empty());

    let _ = tree.tick_animations(0.002);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.kind(panel).is_none());
    assert_eq!(actions(&mut tree, &store), [(panel, "slid".into())]);
}

#[test]
fn synchronous_exit_publishes_terminal_emit_once_after_interaction_is_revoked() {
    for (duration, reduced_motion) in [("0ms", false), ("1s", true)] {
        let mut tree = UiTree::new();
        tree.set_reduced_motion(reduced_motion);
        let mut store = DataStore::new();
        let shown = store.path("shown");
        let caption = store.path("caption");
        assert!(store.set(shown, UiValue::Bool(true)));
        assert!(store.set(caption, "Draft".into()));
        let source = EXIT.replace(
            "track: \"leave\", duration: 1s",
            &format!("track: \"leave\", duration: {duration}"),
        );
        let mut mounted = mount(&source, &mut tree, &mut store);
        let panel = mounted.named_node("panel").unwrap();
        tree.set_control_focus_mode(panel, Some(FocusMode::All));
        layout(&mut tree, [200.0, 100.0]);
        assert!(tree.set_focus_in(mounted.root(), panel));
        assert!(store.set(shown, UiValue::Bool(false)));
        mounted.flush(&mut tree, &mut store).unwrap();
        assert!(!tree.is_exiting_snapshot(panel));
        assert!(tree.kind(panel).is_none());
        assert_ne!(tree.focused(), Some(panel));
        assert_eq!(actions(&mut tree, &store), [(panel, "complete".into())]);
        let _ = tree.tick_animations(1.0);
        mounted.flush(&mut tree, &mut store).unwrap();
        assert!(tree.pending_actions().is_empty());
    }
}

#[test]
fn a_keyed_row_exit_freezes_the_label_and_reuses_the_node_when_the_key_returns() {
    let source = r#"@fret(1)
struct Item { id: Int; label: String }
extern readonly rows: List<Item> = "rows"
keyframes leave { from { opacity: 1 } to { opacity: 0 } }
export component Main() {
    col &list(w: 200px, h: 100px) {
        for item in rows key item.id {
            frame(w: 80px, h: 30px) @animation(frames: leave, track: "leave", duration: 1s, curve: .linear, phase: .exit) {
                text(item.label)
            }
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let one =
        |label: &str| UiValue::List([UiValue::List([UiValue::I64(1), label.into()].into())].into());
    let empty = UiValue::List([].into());
    assert!(store.set(rows, one("Keep me")));
    let mut mounted = mount(source, &mut tree, &mut store);
    let list = mounted.named_node("list").unwrap();
    let row = tree.children(list)[0];
    let label = tree.children(row)[0];
    assert_eq!(tree.text_content(label).unwrap().as_str(), "Keep me");
    layout(&mut tree, [200.0, 100.0]);

    assert!(store.set(rows, empty.clone()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.is_exiting_snapshot(row));
    assert!(tree.tick_animations(0.5));
    assert_eq!(opacity(&tree, row), 0.5);
    assert_eq!(tree.text_content(label).unwrap().as_str(), "Keep me");

    assert!(store.set(rows, one("Updated")));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(list), [row]);
    assert!(!tree.is_exiting_snapshot(row));
    assert_eq!(tree.text_content(label).unwrap().as_str(), "Updated");
    assert!(store.set(rows, empty));
    mounted.flush(&mut tree, &mut store).unwrap();
    let _ = tree.tick_animations(1.0);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.children(list).is_empty());
    assert!(tree.kind(label).is_none());
}

#[test]
fn placed_portal_starts_its_timeline_and_zero_offset_marker_after_layout() {
    let source = r#"@fret(1)
action placed() = "placed"
keyframes enter { from { opacity: 0; emit placed() } to { opacity: 1 } }
export component Main() {
    stack &surface(w: 240px, h: 100px) @portal_host(space: .local, clip: .panel, modal: .local) {
        frame &opener(w: 60px, h: 20px)
        frame &popup(w: 80px, h: 40px) @portal(to: &surface) @anchor_to(&opener, placement: .bottom_start)
            @animation(frames: enter, track: "entrance", duration: 200ms, curve: .linear, phase: .enter)
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount(source, &mut tree, &mut store);
    let [opener, popup] = ["opener", "popup"].map(|name| mounted.named_node(name).unwrap());
    assert!(tree.pending_actions().is_empty());
    let _ = tree.tick_animations(0.5);
    assert_eq!(opacity(&tree, popup), 0.0);
    assert!(tree.pending_actions().is_empty());

    layout(&mut tree, [240.0, 100.0]);
    let anchor = tree.bounds(opener).unwrap();
    assert_eq!(
        tree.layer_placement(popup).unwrap().bounds.y,
        anchor.y + anchor.height
    );
    assert_eq!(actions(&mut tree, &store), [(popup, "placed".into())]);
    assert!(tree.tick_animations(0.1));
    assert_eq!(opacity(&tree, popup), 0.5);
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn abi_timeline_emits_only_host_granted_actions() {
    let source = r#"@fret(1)
action strike() = "hud.strike"
action hush() = "hud.hush"
keyframes timeline {
    35% { emit hush() }
    to { opacity: 0.75; emit strike() }
}
export component Main() {
    row &panel @animation(track: "timeline", frames: timeline, duration: 1s, curve: .linear, fill: .forwards)
}
"#;
    for granted in [&[][..], &["hud.strike"][..]] {
        let bundle = FretBundle::compile_single_module(source).unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mounted = bundle
            .mount(
                "Main",
                &mut tree,
                &mut store,
                BundleMountOptions {
                    actions: granted,
                    ..Default::default()
                },
            )
            .unwrap();
        let panel = mounted.named_node("panel").unwrap();
        assert!(tree.tick_animations(0.5));
        assert!(tree.pending_actions().is_empty());
        assert!(tree.tick_animations(0.5));
        assert_eq!(opacity(&tree, panel), 0.75);
        let delivered = actions(&mut tree, &store);
        assert!(delivered.iter().all(|(source, _)| *source == panel));
        assert!(
            delivered
                .iter()
                .map(|(_, name)| name.as_str())
                .eq(granted.iter().copied()),
            "{delivered:?}"
        );
        assert!(!tree.animation_running(panel));
    }
}

#[test]
fn fractional_iterations_stop_at_the_fraction_in_playback_direction() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
keyframes fade { from { opacity: 0.25 } to { opacity: 0.75 } }
export component Main() {
    col {
        row &zero @animation(frames: fade, track: "zero", duration: 1s, iterations: 0.0, fill: .forwards, curve: .linear)
        row &half @animation(frames: fade, track: "half", duration: 1s, iterations: 0.5, fill: .forwards, curve: .linear)
        row &repeat @animation(frames: fade, track: "repeat", duration: 1s, iterations: 1.5, fill: .forwards, curve: .linear)
        row &alternate @animation(frames: fade, track: "alternate", duration: 1s, iterations: 1.5, direction: .alternate, fill: .forwards, curve: .linear)
    }
}
"#,
    ).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mut mount = bundle
        .mount("Main", &mut tree, &mut store, BundleMountOptions::default())
        .unwrap();
    let [zero, half, repeat, alternate] =
        ["zero", "half", "repeat", "alternate"].map(|name| mount.named_node(name).unwrap());

    assert!(!tree.animation_running(zero));
    assert_eq!(opacity(&tree, zero), 0.25);
    assert!(tree.tick_animations(0.5));
    assert_eq!(opacity(&tree, half), 0.5);
    assert!(!tree.animation_running(half));
    assert!(tree.tick_animations(0.75));
    assert!((opacity(&tree, repeat) - 0.375).abs() < 1e-6);
    assert!((opacity(&tree, alternate) - 0.625).abs() < 1e-6);

    tree.set_reduced_motion(true);
    mount.flush(&mut tree, &mut store).unwrap();
    for node in [half, repeat, alternate] {
        assert_eq!(opacity(&tree, node), 0.5);
        assert!(!tree.animation_running(node));
    }
}
