use fret_core::{
    ActiveInputDevice, DirtyFlags, InputEvent, NodeKind, PointerButton, PointerId, PseudoState,
    UiTree,
    input::{CueTrigger, HapticKind},
};
use fret_data::{
    BlueprintNode, DataStore, MountId, PropExpr, UiValue, parse_blueprint,
    patch::{MountedBlueprint, mount_blueprint, patch_blueprint},
    store::FlushStats,
};
use fret_render::{Color, Rect};

fn mount(source: &str, tree: &mut UiTree, store: &mut DataStore) -> MountedBlueprint {
    mount_blueprint(tree, store, parse_blueprint(source).unwrap(), "Main", None).unwrap()
}

fn normalize_material_motion(nodes: &mut [BlueprintNode]) {
    let material_property = |name: &str| match name {
        "material-param-float-0" => Some("material-param.float.0"),
        "material-param-vec4-16" => Some("material-param.vec4.16"),
        _ => None,
    };
    for node in nodes {
        if let Some(name) = material_property(&node.tag) {
            node.tag = name.into();
        }
        if node.tag == "transition" {
            let entry = &mut std::sync::Arc::make_mut(&mut node.entries)[0];
            if let Some(name) = entry.as_str().and_then(material_property) {
                entry.value = PropExpr::Literal(name.into());
            }
        }
        normalize_material_motion(&mut node.children);
    }
}

#[test]
fn starting_and_ending_share_one_reversible_transition() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(
        r#"
        @fret(1)

        state present: Bool = true
        style (.phase) {
            opacity: 1
            @transition(opacity, 1000.0ms, "linear")
        }
        style (.phase:starting) {
            opacity: 0
        }
        style (.phase:ending) {
            opacity: 0
        }
        template Main {
            if (present) {
                box &child {
                    class: "phase"
                }
            }
        }
        "#,
        &mut tree,
        &mut store,
    );
    let present = store
        .find_path(&mounted.namespace().qualify("present"))
        .unwrap();
    let node = tree.children(mounted.root())[0];
    let opacity = |tree: &UiTree| tree.style(node).unwrap().opacity;
    assert!(tree.pseudo_state(node).contains(PseudoState::STARTING));
    assert_eq!(opacity(&tree), 0.0);
    assert!(tree.tick_animations(0.0));
    assert!(!tree.pseudo_state(node).contains(PseudoState::STARTING));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(opacity(&tree), 0.0);
    assert!(tree.tick_animations(0.25));
    assert_eq!(opacity(&tree), 0.25);
    assert!(tree.tick_animations(0.75));
    assert_eq!(opacity(&tree), 1.0);

    assert!(store.set(present, false.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    let ending = PseudoState::ENDING | PseudoState::EXITING;
    assert!(tree.pseudo_state(node).contains(ending));
    assert_eq!(opacity(&tree), 1.0);
    assert!(tree.tick_animations(0.5));
    assert_eq!(opacity(&tree), 0.5);
    assert!(store.set(present, true.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(mounted.root()), &[node]);
    assert!(
        !tree
            .pseudo_state(node)
            .intersects(ending | PseudoState::STARTING)
    );
    assert_eq!(opacity(&tree), 0.5);
    assert!(tree.tick_animations(0.25));
    assert!((0.5..1.0).contains(&opacity(&tree)));
    assert!(tree.tick_animations(1.0));
    assert_eq!(opacity(&tree), 1.0);

    assert!(store.set(present, false.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    let _ = tree.tick_animations(1.0);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.kind(node).is_none());
}

#[test]
fn named_tracks_and_stagger_use_the_reactive_row_scope() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let stagger = store.path("stagger");
    let rows = store.path("rows");
    assert!(store.set(stagger, 100_i64.into()));
    assert!(store.set(rows, UiValue::List([1_i64.into(), 2_i64.into()].into())));
    let mut mounted = mount(
        r#"
        @fret(1)

        keyframes fade {
            from {
                opacity: 0
            }
            to {
                opacity: 1
            }
        }
        keyframes slide {
            from {
                translate-x: 0
            }
            to {
                translate-x: 20
            }
        }
        style (.stagger) {
            @animation(track: "fade", frames: "fade", duration: 200.0ms, curve: "linear", fill: "both")
            @animation(track: "slide", frames: "slide", duration: 200.0ms, curve: "linear", fill: "both")
        }
        template Main {
            for row, idx in (rows) key (row.self) {
                box {
                    class: "stagger"
                    animation-delay: f"{idx * stagger}ms"
                }
            }
            box {
                class: "stagger"
                animation-delay: stagger
            }
        }
        "#,
        &mut tree,
        &mut store,
    );
    let [first, second, numeric]: [_; 3] = tree.children(mounted.root()).try_into().unwrap();
    let opacity = |tree: &UiTree, node| tree.style(node).unwrap().opacity;
    let translation = |tree: &UiTree, node| {
        tree.transform(node)
            .map_or(0.0, |transform| transform.translate[0])
    };
    assert!(tree.tick_animations(0.05));
    assert_eq!(opacity(&tree, first), 0.25);
    assert_eq!(translation(&tree, first), 5.0);
    for delayed in [second, numeric] {
        assert_eq!(opacity(&tree, delayed), 0.0);
        assert_eq!(translation(&tree, delayed), 0.0);
    }
    assert!(tree.pause_animation(first, Some("fade")));
    assert!(tree.tick_animations(0.1));
    assert_eq!(opacity(&tree, first), 0.25);
    assert!((translation(&tree, first) - 15.0).abs() < 0.001);
    assert!((opacity(&tree, second) - 0.25).abs() < 0.001);
    assert!((opacity(&tree, numeric) - 0.25).abs() < 0.001);

    assert!(store.set(stagger, 200_i64.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(opacity(&tree, first), 0.25);
    assert_eq!(opacity(&tree, second), 0.0);
    assert_eq!(opacity(&tree, numeric), 0.0);
    assert!(tree.tick_animations(0.1));
    assert_eq!(opacity(&tree, second), 0.0);
}

#[test]
fn clearing_one_animation_leaves_other_tracks_at_their_playhead() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let clear = store.path("clear");
    assert!(store.set(clear, false.into()));
    let mut mounted = mount(
        r#"
        @fret(1)

        keyframes fade {
            from {
                opacity: 0
            }
            to {
                opacity: 1
            }
        }
        keyframes slide {
            from {
                translate-x: 0
            }
            to {
                translate-x: 40
            }
        }
        style (.moving:not(.clear)) {
            @animation(track: "fade", frames: "fade", duration: 1000ms, curve: "linear", fill: "both")
        }
        style (.moving) {
            @animation(track: "slide", frames: "slide", duration: 1000.0ms, curve: "linear", fill: "both")
        }
        template Main {
            box @class(clear, clear) {
                class: "moving"
            }
        }
        "#,
        &mut tree,
        &mut store,
    );
    let node = tree.children(mounted.root())[0];
    let translate = |tree: &UiTree| tree.transform(node).unwrap().translate[0];
    assert!(tree.tick_animations(0.25));
    assert_eq!(tree.style(node).unwrap().opacity, 0.25);
    assert_eq!(translate(&tree), 10.0);
    assert!(store.set(clear, true.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(node).unwrap().opacity, 1.0);
    assert_eq!(translate(&tree), 10.0);
    assert!(tree.tick_animations(0.25));
    assert_eq!(translate(&tree), 20.0);
}

#[test]
fn popup_style_metrics_update_on_placement_and_clear_on_close() {
    use fret_core::layout::{LayoutPass, Length, ViewportMetrics};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let open = store.path("open");
    assert!(store.set(open, true.into()));
    let mut mounted = mount(
        r#"
        @fret(1)

        style (.popup) {
            max-height: $(self.available-height) ?? 500px
        }
        template Main {
            box &anchor {
                width: 40px
                height: 20px
            }
            box @anchor-to(&anchor) {
                class: "popup"
                layer: "popover"
                placement: "below-start"
                width: 120px
                height: 80px
                max-width: $(self.available-width) ?? 500px
                open <=> open
            }
            box {
                max-width: $(self.available-width) ?? 17px
            }
        }
        "#,
        &mut tree,
        &mut store,
    );
    let [anchor, popup, sibling]: [_; 3] = tree.children(mounted.root()).try_into().unwrap();
    let limits = |tree: &UiTree| {
        let style = tree.style(popup).unwrap();
        [style.max_width, style.max_height]
    };
    let fallback = [Length::Px(500.0); 2];
    assert_eq!(limits(&tree), fallback);
    let mut previous = fallback;
    for size in [[260.0, 240.0], [210.0, 190.0]] {
        tree.layout(LayoutPass::new(ViewportMetrics::new(size)));
        assert!(store.has_pending_layout_feedback(&tree, mounted.root()));
        mounted.flush(&mut tree, &mut store).unwrap();
        let available = tree.layer_placement(popup).unwrap().available_size;
        assert_eq!(limits(&tree), available.map(Length::Px));
        assert_ne!(limits(&tree), previous);
        assert_eq!(tree.style(sibling).unwrap().max_width, Length::Px(17.0));
        previous = limits(&tree);
    }

    tree.node_mut(anchor)
        .unwrap()
        .set_transform(fret_core::Transform2d {
            translate: [0.0, 12.0],
            ..Default::default()
        })
        .unwrap();
    tree.reconcile_pointer_hover(mounted.root());
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        limits(&tree),
        tree.layer_placement(popup)
            .unwrap()
            .available_size
            .map(Length::Px)
    );
    assert_ne!(limits(&tree)[1], previous[1]);

    assert!(store.set(open, false.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.layer_placement(popup).is_none());
    assert_eq!(limits(&tree), fallback);
}

#[test]
fn placed_popover_exposes_selector_state_and_accepts_reactive_pivots() {
    use fret_core::behaviors::{PlacementAlign, PlacementSide};
    use fret_core::layout::{LayoutPass, ViewportMetrics};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let origin = store.path("pivot");
    let mut mounted = mount(
        r#"
        @fret(1)

        state open: Bool = false
        style (.popup[data-side="bottom"][data-align="start"][data-popup-open]) {
            background: #406080
        }
        style (.popup) {
            opacity: 1
            @transition(opacity, 1000.0ms, "linear")
        }
        style (.popup:starting) {
            opacity: 0
        }
        style (.popup:ending) {
            opacity: 0
        }
        template Main {
            button &anchor {
                value: "Open"
                width: 20px
                height: 20px
            }
            box @anchor-to(&anchor) {
                class: "popup"
                layer: "popover"
                placement: "below-start"
                width: 80px
                height: 40px
                scale-x: 0.5
                scale-y: 0.5
                transform-origin: pivot
                open <=> open
            }
        }
        "#,
        &mut tree,
        &mut store,
    );
    let open = store
        .find_path(&mounted.namespace().qualify("open"))
        .unwrap();
    let popup = tree.children(mounted.root())[1];
    let layout =
        |tree: &mut UiTree| tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 120.0])));
    let opacity = |tree: &UiTree| tree.style(popup).unwrap().opacity;
    layout(&mut tree);
    let _ = tree.tick_animations(0.0);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(store.set(open, true.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(opacity(&tree), 0.0);
    let placed = tree.layer_placement(popup).unwrap();
    assert_eq!(
        (placed.side, placed.align),
        (PlacementSide::Below, PlacementAlign::Start)
    );
    let arrow = placed.arrow.unwrap();
    assert_eq!(arrow.edge, PlacementSide::Above);
    assert_eq!(arrow.offset, 10.0);
    assert!(placed.available_size[0] > placed.bounds.width);
    assert!(placed.available_size[1] > placed.bounds.height);
    assert_eq!(
        tree.style(popup).unwrap().background,
        Color::from_hex("#406080").unwrap()
    );
    let visual = tree.visual_bounds(popup).unwrap();
    assert_eq!(visual.x, placed.bounds.x + arrow.offset * 0.5);
    assert_eq!(visual.y, placed.bounds.y);

    assert!(store.set(origin, "center".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.visual_bounds(popup).unwrap().y, placed.bounds.y + 10.0);
    assert!(store.set(origin, UiValue::Null));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.visual_bounds(popup).unwrap(), visual);

    assert!(tree.tick_animations(0.0));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.tick_animations(1.0));
    assert_eq!(opacity(&tree), 1.0);
    assert!(store.set(open, false.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(
        tree.pseudo_state(popup)
            .contains(PseudoState::ENDING | PseudoState::EXITING)
    );
    assert!(!tree.state_attr_matches(popup, "data-popup-open", None));
    assert!(tree.state_attr_matches(popup, "data-side", Some("bottom")));
    assert!(tree.tick_animations(0.5));
    assert_eq!(opacity(&tree), 0.5);
    assert!(store.set(open, true.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(
        !tree
            .pseudo_state(popup)
            .intersects(PseudoState::ENDING | PseudoState::EXITING | PseudoState::STARTING)
    );
    assert!(tree.state_attr_matches(popup, "data-popup-open", Some("true")));
    assert_eq!(opacity(&tree), 0.5);
    assert!(tree.tick_animations(0.25));
    assert!((0.5..1.0).contains(&opacity(&tree)));
}

#[test]
fn mount_input_is_scoped_before_expansion_and_binding_flush() {
    let source = r#"
        @fret(1)

        computed pad: Value = ui.input.device == "gamepad"
        state saved: Value = $(env.reduced-motion)
        template Main {
            text &prompt {
                value: ui.input.device
            }
            if (pad) {
                text &hint {
                    value: "Press A"
                }
            }
            text &motion {
                value: $(env.reduced-motion)
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let root = tree.spawn(NodeKind::Box, Default::default());
    let confirm = |device| InputEvent::Confirm {
        seat: fret_core::SeatId::PRIMARY,
        device,
    };
    let _ = tree.dispatch(
        root,
        confirm(ActiveInputDevice::Gamepad),
        Default::default(),
    );
    tree.set_reduced_motion(true);
    let mut mounted = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            fret_data::patch::MountOptions {
                namespace: Some(MountId("hud".into())),
                environment: fret_data::patch::EnvironmentScope::Shared(root),
                ..Default::default()
            },
        )
        .unwrap();
    let [prompt, hint, motion] = tree.children(mounted.root()).try_into().unwrap();
    assert_eq!(tree.kind(prompt), Some(&NodeKind::Text("gamepad".into())));
    assert_eq!(tree.kind(hint), Some(&NodeKind::Text("Press A".into())));
    assert_eq!(tree.kind(motion), Some(&NodeKind::Text("true".into())));
    assert_eq!(
        store.get(store.find_path("hud.saved").unwrap()),
        Some(&UiValue::Bool(true))
    );
    assert!(store.find_path("ui.input.device").is_none());

    let _ = tree.dispatch(
        root,
        confirm(ActiveInputDevice::Keyboard),
        Default::default(),
    );
    tree.set_reduced_motion(false);
    let rejected = source.replace("if (pad)", "if (ui.input.device)");
    assert!(
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mounted,
            parse_blueprint(&rejected).unwrap()
        )
        .is_err()
    );
    assert!(store.find_path("ui.input.device").is_none());
    assert_eq!(tree.children(mounted.root()), &[prompt, hint, motion]);
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(source).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(mounted.root()), &[prompt, motion]);
    assert_eq!(tree.kind(prompt), Some(&NodeKind::Text("keyboard".into())));
    assert_eq!(tree.kind(motion), Some(&NodeKind::Text("false".into())));
    assert_eq!(
        store.get(store.find_path("hud.saved").unwrap()),
        Some(&UiValue::Bool(true))
    );

    let _ = tree.dispatch(
        root,
        confirm(ActiveInputDevice::Gamepad),
        Default::default(),
    );
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 1);
    assert_eq!(
        mounted.active_prop(&store, prompt, "value"),
        Some(UiValue::Str("gamepad".into()))
    );
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(mounted.root()).len(), 3);
    assert_eq!(
        mounted.flush(&mut tree, &mut store).unwrap(),
        FlushStats::default()
    );
}

#[test]
fn style_and_element_cues_cascade_and_drain_separately_from_actions() {
    let source = r#"
        @fret(1)

        style (button) {
            @cue(hover, "audio/hover.ogg")
            @cue(focus, "audio/focus.ogg", haptic: "medium", param: 0.5)
            @cue(click, "audio/style.ogg")
            @cue(disabled, "audio/disabled.ogg", haptic: "heavy")
        }
        template Main {
            button &target {
                label: "Target"
                @cue(click, "@kit/assets/audio/click.ogg", haptic: "light", param: 0.75)
            }
        }
    "#;
    let mut tree = UiTree::new();
    tree.set_cue_capacity(128);
    let mut store = DataStore::new();
    let mut mounted = mount(source, &mut tree, &mut store);
    let root = mounted.root();
    let target = tree.children(root)[0];
    tree.node_mut(target)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 30.0, 30.0)))
        .unwrap();
    let _ = tree.dispatch(
        root,
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            delta: [8.0, 0.0],
            point: [4.0, 4.0],
        },
        Default::default(),
    );
    tree.set_focus(Some(target));
    let confirm = InputEvent::Confirm {
        seat: fret_core::SeatId::PRIMARY,
        device: ActiveInputDevice::Gamepad,
    };
    let _ = tree.dispatch(root, confirm.clone(), Default::default());
    tree.set_pseudo_state(target, PseudoState::DISABLED, true);
    let _ = tree.dispatch(
        root,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [4.0, 4.0],
        },
        Default::default(),
    );
    let cues = tree.drain_cues().collect::<Vec<_>>();
    let contents: Vec<_> = cues
        .iter()
        .map(|cue| {
            (
                cue.source,
                cue.trigger,
                cue.cue.0.as_str(),
                cue.haptic,
                cue.param,
            )
        })
        .collect();
    assert_eq!(
        contents,
        [
            (
                target,
                CueTrigger::Hover,
                "audio/hover.ogg",
                HapticKind::None,
                None,
            ),
            (
                target,
                CueTrigger::Focus,
                "audio/focus.ogg",
                HapticKind::Medium,
                Some(0.5),
            ),
            (
                target,
                CueTrigger::Click,
                "@kit/assets/audio/click.ogg",
                HapticKind::Light,
                Some(0.75),
            ),
            (
                target,
                CueTrigger::Disabled,
                "audio/disabled.ogg",
                HapticKind::Heavy,
                None,
            ),
        ]
    );
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );

    tree.set_pseudo_state(target, PseudoState::DISABLED, false);
    let clear = source.replace(
        r#"@cue(click, "@kit/assets/audio/click.ogg", haptic: "light", param: 0.75)"#,
        "@cue(click, null)",
    );
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&clear).unwrap(),
    )
    .unwrap();
    tree.set_focus(Some(target));
    tree.reconcile_pointer_hover(root);
    drop(tree.drain_cues());
    let _ = tree.dispatch(root, confirm, Default::default());
    assert!(tree.drain_cues().next().is_none());
}

#[test]
fn transitions_retarget_both_axes_and_honor_reduced_motion() {
    let source = r#"
        @fret(1)

        style (box) {
            @transition(translate-x, 200ms, "linear")
            @transition(translate-y, 200.0ms, "linear")
            @transition(opacity, 200.0ms, "linear")
        }
        style (box:focus) {
            translate-x: 20
            translate-y: 40
            opacity: 0
        }
        template Main {
            box &target
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(source, &mut tree, &mut store);
    let target = tree.children(mounted.root())[0];
    tree.set_pseudo_state(target, PseudoState::FOCUSED, true);
    assert!(!tree.tick_animations(0.0));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.has_active_animations());
    assert!(tree.transform(target).is_none());
    tree.clear_dirty();
    assert!(tree.tick_animations(0.1));
    assert_eq!(tree.transform(target).unwrap().translate, [10.0, 20.0]);
    assert_eq!(tree.style(target).unwrap().opacity, 0.5);
    assert_eq!(
        tree.dirty_flags(target),
        DirtyFlags::PAINT | DirtyFlags::HIT
    );

    tree.set_reduced_motion(true);
    assert_eq!(tree.transform(target).unwrap().translate, [20.0, 40.0]);
    assert_eq!(tree.style(target).unwrap().opacity, 0.0);
    tree.set_pseudo_state(target, PseudoState::FOCUSED, false);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.transform(target).is_none());
    assert_eq!(tree.style(target).unwrap().opacity, 1.0);
    assert!(!tree.has_active_animations());
}

#[test]
fn hover_enter_and_leave_before_the_first_tick_cancel_the_color_transition() {
    let source = r#"
        @fret(1)

        style (box) {
            bg: #000000
            @transition(bg, 100.0ms, "linear")
        }
        style (box:hover) {
            bg: #ffffff
        }
        template Main {
            box &target
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(source, &mut tree, &mut store);
    let target = tree.children(mounted.root())[0];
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
fn a_store_flush_starts_a_transition_after_an_idle_tick() {
    let source = r#"
        @fret(1)

        style (box) {
            @transition(opacity, 200.0ms, "linear")
        }
        template Main {
            box {
                opacity: alpha
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let alpha = store.key::<f64>("alpha");
    let _ = store.set_typed(alpha, 1.0);
    let mounted = mount(source, &mut tree, &mut store);
    let node = tree.children(mounted.root())[0];

    let _ = store.set_typed(alpha, 0.0);
    assert!(!tree.tick_animations(0.0));
    assert_eq!(store.flush(&mut tree).bindings_patched, 1);
    assert!(tree.has_active_animations());
    let _ = tree.tick_animations(0.1);
    assert_eq!(tree.style(node).unwrap().opacity, 0.5);
    let _ = tree.tick_animations(0.1);
    assert_eq!(tree.style(node).unwrap().opacity, 0.0);
    assert!(!tree.has_active_animations());
}

#[test]
fn animation_accepts_local_keyframes_name() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount(
        r#"@fret(1)
        keyframes pulse { from { opacity: 0 } to { opacity: 1 } }
        template Main {
            box @animation(frames: pulse, track: "pulse", duration: 1s, curve: "linear")
        }
        "#,
        &mut tree,
        &mut store,
    );
    let node = tree.children(mounted.root())[0];
    assert!(tree.tick_animations(0.5));
    assert_eq!(tree.style(node).unwrap().opacity, 0.5);
}

#[test]
fn animation_accepts_qualified_keyframes_name() {
    use fret_data::asset::{
        AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint,
    };

    let mut provider = MemoryAssetProvider::default();
    for (path, source) in [
        (
            "root.fret",
            r#"@fret(1)
            import "motion.fret" as motion
            style (.pulse) {
                @animation(frames: motion::pulse, track: "pulse", duration: 1s, curve: "linear")
            }
            template Main { box { class: "pulse" } }
            "#,
        ),
        (
            "motion.fret",
            r#"@fret(1)
            export keyframes pulse { from { opacity: 0 } to { opacity: 1 } }
            "#,
        ),
    ] {
        provider
            .insert(path, AssetBytes::Static(source.as_bytes()))
            .unwrap();
    }
    let LoadOutcome::Ready(blueprint) =
        load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap()
    else {
        panic!("expected resident motion modules");
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let node = tree.children(mounted.root())[0];
    assert!(tree.tick_animations(0.5));
    assert_eq!(tree.style(node).unwrap().opacity, 0.5);
}

#[test]
fn choreography_edge_sides_lower_to_unique_fields() {
    let blueprint = parse_blueprint(
        r#"@fret(1)
        enum Mode { A, B, C, D }
        state mode: Mode = A
        template Main {
            choreography flow(mode) {
                from Mode::A | B -> C | Mode::D {}
                from * -> A {}
            }
            box
        }
        "#,
    )
    .unwrap();
    let template = blueprint.declarations("template").next().unwrap();
    let choreography = template
        .children
        .iter()
        .find(|node| node.tag == "@choreography")
        .unwrap();
    let [grouped, wildcard] = choreography.children.as_slice() else {
        panic!("expected a grouped edge and a wildcard edge");
    };
    for (edge, from, to) in [(grouped, "Mode::A|B", "C|Mode::D"), (wildcard, "*", "A")] {
        assert_eq!(
            edge.entries
                .iter()
                .map(|entry| (entry.name.as_deref(), entry.as_str()))
                .collect::<Vec<_>>(),
            [(Some("from"), Some(from)), (Some("to"), Some(to))],
        );
    }
    blueprint.compile(&[]).unwrap();
}

#[test]
fn keyframes_animate_outer_and_inset_shadows_in_the_same_stack() {
    let source = r#"
        @fret(1)

        @tokens {
            bevel: #ffffff80
        }
        style (.animated) {
            @animation(track: "shadow-motion", frames: "shadow_motion", duration: 1000ms, curve: "linear")
        }
        keyframes shadow_motion {
            from {
                shadow-blur: 0
                shadow-color: #000000
                shadow-offset-x: 0px
                inset-shadow-offset-y: 1px
                inset-shadow-color: $(bevel)
            }
            to {
                shadow-blur: 8px
                shadow-color: #ffffff
                shadow-offset-x: 6px
                inset-shadow-offset-y: -1px
                inset-shadow-color: #ffffff00
            }
        }
        template Main {
            box {
                class: "animated"
                box-shadow: "0 3px 2px #000, inset 0 1px #fff"
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount(source, &mut tree, &mut store);
    let node = tree.children(mounted.root())[0];
    let _ = tree.tick_animations(0.5);
    let decoration = tree.style(node).unwrap().decoration.unwrap();
    let [outer, inset] = decoration.shadows.as_slice() else {
        panic!("expected an outer and an inset shadow");
    };
    assert_eq!(
        (outer.inset, outer.blur, outer.offset),
        (false, 4.0, [3.0; 2])
    );
    assert_eq!(outer.color, Color::from_linear(0.5, 0.5, 0.5, 1.0));
    assert_eq!(
        (inset.inset, inset.blur, inset.offset),
        (true, 0.0, [0.0; 2])
    );
    assert_eq!(inset.color, Color::WHITE.modulate_alpha(64.0 / 255.0));
}

#[test]
fn keyframes_stay_at_their_playhead_through_reload_and_can_be_removed() {
    let source = r#"
        @fret(1)

        style (.pulse) {
            @animation(track: "pulse", frames: "pulse", duration: 1000.0ms, curve: "linear", iterations: "infinite")
            @transition(opacity, 200.0ms, "linear")
        }
        style (.essential) {
            @animation(track: "essential", frames: "pulse", duration: 1000ms, curve: "linear", iterations: "infinite")
        }
        keyframes pulse {
            to {
                opacity: 1
                translate-x: 20px
            }
            from {
                opacity: 0
                translate-x: 0
            }
        }
        template Main {
            box &regular {
                class: "pulse"
                opacity: underlying
            }
            box &essential {
                class: "essential"
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let base = store.key::<f64>("underlying");
    let _ = store.set_typed(base, 0.75);
    let document = |source| {
        let mut document = parse_blueprint(source).unwrap();
        let animation = &mut document
            .declarations
            .iter_mut()
            .find(|node| {
                node.tag == "style"
                    && node.arg(0).and_then(|arg| arg.as_str()) == Some(".essential")
            })
            .unwrap()
            .children[0];
        let mut entries = animation.entries.to_vec();
        entries.push(fret_data::BlueprintEntry {
            name: Some("essential".into()),
            value: PropExpr::Literal(true.into()),
            annotation: None,
            span: animation.span,
        });
        animation.entries = entries.into();
        document
    };
    let mut mounted =
        mount_blueprint(&mut tree, &mut store, document(source), "Main", None).unwrap();
    let [regular, essential] = tree.children(mounted.root()).try_into().unwrap();
    let _ = tree.tick_animations(0.25);
    assert_eq!(tree.style(regular).unwrap().opacity, 0.25);
    assert_eq!(tree.transform(regular).unwrap().translate[0], 5.0);
    let _ = store.set_typed(base, 0.625);
    assert_eq!(store.flush(&mut tree).bindings_patched, 0);
    assert_eq!(
        mounted.active_prop(&store, regular, "opacity"),
        Some(UiValue::F64(0.625))
    );
    assert_eq!(tree.style(regular).unwrap().opacity, 0.25);
    let modified = source.replace(r#"class: "pulse""#, "class: \"pulse\"; width: 120px");
    patch_blueprint(&mut tree, &mut store, &mut mounted, document(&modified)).unwrap();
    assert_eq!(tree.style(regular).unwrap().opacity, 0.25);
    let _ = tree.tick_animations(0.25);
    assert_eq!(tree.style(regular).unwrap().opacity, 0.5);

    tree.set_reduced_motion(true);
    assert_eq!(tree.style(regular).unwrap().opacity, 0.0);
    assert!(tree.transform(regular).is_none());
    let _ = tree.tick_animations(0.25);
    assert_eq!(tree.style(regular).unwrap().opacity, 0.0);
    assert_eq!(tree.style(essential).unwrap().opacity, 0.75);

    let removed = source.replace(
        r#"@animation(track: "pulse", frames: "pulse", duration: 1000.0ms, curve: "linear", iterations: "infinite")"#,
        "",
    );
    patch_blueprint(&mut tree, &mut store, &mut mounted, document(&removed)).unwrap();
    let _ = tree.tick_animations(0.101);
    assert_eq!(tree.style(regular).unwrap().opacity, 0.625);
    assert!(tree.transform(regular).is_none());
}

#[test]
fn invalid_motion_declarations_cannot_partially_patch_a_mount() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(
        "@fret(1)\ntemplate Main { box &stable }",
        &mut tree,
        &mut store,
    );
    let id = tree.children(mounted.root())[0];
    mounted.take_delta(&mut store);
    for (declaration, message) in [
        (
            r#"@fret(1)
style (box) { @transition(width, 180.0ms, "linear") }"#,
            "unsupported motion property",
        ),
        (
            r#"@fret(1)
style (box) { @transition(opacity, 180.0ms, "steps") }"#,
            "invalid motion curve",
        ),
        (
            r#"@fret(1)
style (box) { @animation(track: "missing", frames: "missing", duration: 1000ms, curve: "linear") }"#,
            "unknown keyframes",
        ),
        (
            "@fret(1)\nkeyframes pulse { 110.00000000000001% { opacity: 0 } }",
            "keyframe offset must be from, to or 0%..100%",
        ),
        (
            r#"@fret(1)
style (box) { @cue(focus, "audio/focus.ogg", haptic: "strong") }"#,
            "light, medium, or heavy",
        ),
        (
            r#"@fret(1)
style (box) { @cue(navigate, "audio/nav.ogg", param: 10000000000000000303786028427003666890752.0) }"#,
            "finite cue parameter",
        ),
        (
            "@fret(1)\nkeyframes marker { to { emit (action)() } }",
            "literal action name",
        ),
        (
            r#"
@fret(1)

action allowed() = "allowed"
keyframes marker {
    to {
        emit ("undeclared")()
    }
}
"#,
            "action is not declared",
        ),
        (
            "@fret(1)\naction allowed()\nkeyframes marker { 50% { emit allowed() } }",
            "emit is allowed only at to or 100%",
        ),
        (
            "@fret(1)\naction allowed()\nkeyframes marker { 99.99999999999999999% { emit allowed() } }",
            "emit is allowed only at to or 100%",
        ),
        (
            r#"@fret(1)
keyframes marker { from { material-param-vec4-16: "1 2 3" } }"#,
            "material parameter of the declared type",
        ),
    ] {
        let source = format!(
            "{declaration}\nstate discarded: Int = 1\ntemplate Main {{ box &replacement }}"
        );
        let error = parse_blueprint(&source)
            .and_then(|mut document| {
                normalize_material_motion(&mut document.declarations);
                patch_blueprint(&mut tree, &mut store, &mut mounted, document)
            })
            .unwrap_err();
        assert!(error.message.contains(message), "{error}");
        assert!(error.span.len > 0);
        assert_eq!(tree.children(mounted.root()), &[id]);
        assert!(store.find_path("discarded").is_none());
        assert_eq!(mounted.take_delta(&mut store), Default::default());
    }
    assert!(
        parse_blueprint(
            r#"@fret(1)
style (box) { @transition(opacity, 180, "linear") }"#
        )
        .is_err()
    );
}

#[test]
fn authored_null_cue_clears_a_runtime_cue_on_a_retained_button() {
    use fret_core::input::{CueId, CueSpec};

    let mut tree = UiTree::new();
    tree.set_cue_capacity(128);
    let mut store = DataStore::new();
    let mut mounted = mount(
        r#"@fret(1)
template Main { button &field { value: "Open" } }"#,
        &mut tree,
        &mut store,
    );
    let root = mounted.root();
    let button = tree.children(root)[0];
    tree.set_focus(Some(button));
    tree.set_cue(
        button,
        CueTrigger::Click,
        Some(CueSpec {
            cue: CueId("runtime.open".into()),
            haptic: HapticKind::None,
            param: None,
        }),
    );
    let confirm = InputEvent::Confirm {
        seat: fret_core::SeatId::PRIMARY,
        device: ActiveInputDevice::Keyboard,
    };
    let _ = tree.dispatch(root, confirm.clone(), Default::default());
    assert_eq!(tree.drain_cues().len(), 1);
    let replacement = r#"@fret(1)
template Main { button &field { value: "Open"; @cue(click, null) } }"#;
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(replacement).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(root), &[button]);
    let _ = tree.dispatch(root, confirm, Default::default());
    assert!(tree.drain_cues().next().is_none());
}

#[test]
fn delayed_keyframes_apply_all_fill_modes_and_yield_to_binding_updates() {
    let source = r#"
        @fret(1)

        @tokens {
            tint: #ff0000
        }
        keyframes pulse {
            from {
                opacity: 0.2
                bg: #ff000000
                origin-x: 0.25
            }
            to {
                opacity: 0.8
                bg: $(tint)
                origin-x: 1
            }
        }
        style (.none) {
            @animation(track: "pulse", frames: "pulse", duration: 1000.0ms, curve: "linear", delay: 250.0ms, iterations: 2, direction: "alternate")
        }
        style (.forwards) {
            @animation(track: "pulse", frames: "pulse", duration: 1000.0ms, curve: "linear", delay: 250.0ms, iterations: 2, direction: "alternate", fill: "forwards")
        }
        style (.backwards) {
            @animation(track: "pulse", frames: "pulse", duration: 1000.0ms, curve: "linear", delay: 250.0ms, iterations: 2, direction: "alternate", fill: "backwards")
        }
        style (.both) {
            @animation(track: "pulse", frames: "pulse", duration: 1000.0ms, curve: "linear", delay: 250.0ms, iterations: 2, direction: "alternate", fill: "both")
        }
        template Main {
            box {
                class: "none"
                opacity: base
            }
            box {
                class: "forwards"
                opacity: base
            }
            box {
                class: "backwards"
                opacity: base
            }
            box {
                class: "both"
                opacity: base
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let base = store.key::<f64>("base");
    assert!(store.set_typed(base, 0.6));
    let mut mounted = mount(source, &mut tree, &mut store);
    let nodes: [_; 4] = tree.children(mounted.root()).try_into().unwrap();
    let opacities = |tree: &UiTree| nodes.map(|node| tree.style(node).unwrap().opacity);

    assert_eq!(opacities(&tree), [0.6, 0.6, 0.2, 0.2]);
    let _ = tree.tick_animations(0.75);
    assert_eq!(opacities(&tree), [0.5; 4]);
    let sample = tree.style(nodes[0]).unwrap().background;
    assert_eq!(sample, fret_render::Color::from_linear(1.0, 0.0, 0.0, 0.5));
    assert_eq!(tree.transform(nodes[0]).unwrap().origin[0], 0.625);

    assert!(store.set_typed(base, 0.7));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(opacities(&tree), [0.5; 4]);
    let _ = tree.tick_animations(0.75);
    for opacity in opacities(&tree) {
        assert!((opacity - 0.65).abs() < 0.0001);
    }
    let _ = tree.tick_animations(0.75);
    assert_eq!(opacities(&tree), [0.7, 0.2, 0.7, 0.2]);
    assert!(!tree.has_active_animations());
    assert!(nodes.into_iter().all(|id| !tree.animation_running(id)));
    assert!(store.set_typed(base, 0.9));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(opacities(&tree), [0.9; 4]);
}

#[test]
fn authored_exits_keep_if_and_keyed_rows_inert_until_completion_or_reuse() {
    use fret_core::{UiAction, semantics::SemanticsFlags};

    let source = r#"
        @fret(1)

        action ended() = "ended"
        state visible: Bool = true
        keyframes leave {
            from {
                opacity: 0.8
            }
            to {
                opacity: 0
            }
        }
        style (.leave) {
            @animation(track: "leave", frames: "leave", duration: 1000.0ms, curve: "linear", phase: "exit")
        }
        template Main {
            if (visible) {
                button &branch {
                    value: "If"
                    class: "leave"
                    opacity: 0.8
                    on animation-end => emit ended()
                }
            }
            for row in (rows) key (row.id) {
                button {
                    value: "Row"
                    class: "leave"
                    opacity: 0.8
                    on animation-end => emit ended()
                }
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let original = UiValue::List(
        [UiValue::Object(
            std::collections::BTreeMap::from([("id".into(), UiValue::I64(1))]).into(),
        )]
        .into(),
    );
    assert!(store.set(rows, original.clone()));
    let mut mounted = mount(source, &mut tree, &mut store);
    let [branch, row]: [_; 2] = tree.children(mounted.root()).try_into().unwrap();
    let visible = store
        .find_path(&mounted.namespace().qualify("visible"))
        .unwrap();
    let empty_rows = UiValue::List(Vec::new().into());
    tree.set_focus(Some(branch));
    assert_eq!(tree.focused(), Some(branch));

    assert!(store.set(visible, false.into()));
    assert!(store.set(rows, empty_rows.clone()));
    mounted.flush(&mut tree, &mut store).unwrap();
    for id in [branch, row] {
        assert!(tree.pseudo_state(id).contains(PseudoState::EXITING));
        assert!(tree.semantic_flags(id).contains(SemanticsFlags::HIDDEN));
        assert_ne!(tree.focused(), Some(id));
    }
    let _ = tree.tick_animations(0.5);
    assert_eq!(tree.style(branch).unwrap().opacity, 0.4);
    assert!(store.set(visible, true.into()));
    assert!(store.set(rows, original));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(mounted.root()), &[branch, row]);
    for id in [branch, row] {
        assert!(!tree.pseudo_state(id).contains(PseudoState::EXITING));
        assert_eq!(tree.style(id).unwrap().opacity, 0.4);
    }
    let _ = tree.tick_animations(1.0);
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    for id in [branch, row] {
        assert_eq!(tree.style(id).unwrap().opacity, 0.8);
    }

    assert!(store.set(visible, false.into()));
    assert!(store.set(rows, empty_rows));
    mounted.flush(&mut tree, &mut store).unwrap();
    let _ = tree.tick_animations(1.0);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.children(mounted.root()).is_empty());
    assert!(tree.kind(branch).is_none());
    let mut ended = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .map(|action| match action {
            UiAction::Trigger { source, action, .. } => {
                assert_eq!(store.action_interner().resolve(action), Some("ended"));
                source
            }
            action => panic!("unexpected action {action:?}"),
        })
        .collect::<Vec<_>>();
    ended.sort_unstable();
    let mut expected = [branch, row];
    expected.sort_unstable();
    assert_eq!(ended, expected);
}

#[test]
fn if_exit_freezes_bound_text_when_starting_clears_before_the_same_flush() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let present = store.key::<bool>("present");
    let message = store.path("message");
    assert!(store.set_typed(present, true));
    assert!(store.set(message, "Last visible text".into()));
    let mut mounted = mount(
        r#"
        @fret(1)

        keyframes leave {
            from {
                opacity: 0.8
            }
            to {
                opacity: 0
            }
        }
        style (.message) {
            @animation(track: "leave", frames: "leave", duration: 1000.0ms, curve: "linear", phase: "exit")
        }
        style (.message:starting) {
            opacity: 0.8
        }
        template Main {
            if (present) {
                text &message {
                    value: message
                    class: "message"
                }
            }
        }
        "#,
        &mut tree,
        &mut store,
    );
    let node = tree.children(mounted.root())[0];
    assert!(tree.pseudo_state(node).contains(PseudoState::STARTING));
    assert!(tree.tick_animations(0.0));
    assert!(!tree.pseudo_state(node).contains(PseudoState::STARTING));
    assert!(store.set_typed(present, false));
    assert!(store.set(message, "".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.pseudo_state(node).contains(PseudoState::EXITING));
    assert_eq!(
        tree.kind(node),
        Some(&NodeKind::Text("Last visible text".into()))
    );
}

#[test]
fn exiting_overlay_keeps_projected_attributes_across_unrelated_structural_updates() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let open = store.key::<bool>("open");
    let show = store.key::<bool>("show");
    assert!(store.set_typed(open, true));
    assert!(store.set_typed(show, false));
    let mut mounted = mount(
        r#"
        @fret(1)

        keyframes leave {
            from {
                opacity: 1
            }
            to {
                opacity: 0
            }
        }
        style (.overlay) {
            @animation(track: "leave", frames: "leave", duration: 1000.0ms, curve: "linear", phase: "exit")
        }
        style (box[data-visual-selected]) {
            opacity: 0.5
        }
        template Main {
            box &source { key: "source" }
            box {
                key: "overlay"
                layer: "modal"
                class: "overlay"
                open: open
                box @visual-from(&source, selected) { key: "part" }
            }
            if (show) {
                box { key: "unrelated" }
            }
        }
        "#,
        &mut tree,
        &mut store,
    );
    let root = mounted.root();
    let source = tree.find_by_key(root, "source").unwrap();
    let overlay = tree.find_by_key(root, "overlay").unwrap();
    let part = tree.find_by_key(overlay, "part").unwrap();
    let attr = "data-visual-selected";
    tree.set_pseudo_state(source, PseudoState::SELECTED, true);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.state_attr(part, attr), Some("true"));
    assert_eq!(tree.style(part).unwrap().opacity, 0.5);

    assert!(store.set_typed(open, false));
    assert!(store.set_typed(show, true));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.pseudo_state(overlay).contains(PseudoState::EXITING));
    assert!(tree.find_by_key(root, "unrelated").is_some());
    tree.set_pseudo_state(source, PseudoState::SELECTED, false);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.state_attr(part, attr), Some("true"));
    assert_eq!(tree.style(part).unwrap().opacity, 0.5);

    assert!(store.set_typed(open, true));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.state_attr(part, attr), None);
    assert_eq!(tree.style(part).unwrap().opacity, 1.0);
    tree.set_pseudo_state(source, PseudoState::SELECTED, true);
    assert_eq!(tree.state_attr(part, attr), Some("true"));
}

#[test]
fn synchronous_if_exit_delivers_each_authored_end_after_removal() {
    use fret_core::UiAction;

    for (duration, reduced) in [("100ms", true), ("0ms", false)] {
        for handler in [
            "on animation-end => emit ended()",
            "on animation-end => { emit ended() }",
        ] {
            let source = format!(
                r#"
                @fret(1)
                action ended()
                keyframes leave {{ from {{ opacity: 1 }} to {{ opacity: 0 }} }}
                style (.leave) {{ @animation(track: "leave", frames: "leave", duration: {duration}, curve: "linear", phase: "exit") }}
                template Main {{ if (present) {{ box {{ class: "leave"; {handler} }} }} }}
                "#
            );
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            tree.set_reduced_motion(reduced);
            let present = store.key::<bool>("present");
            assert!(store.set_typed(present, true));
            let mut mounted = mount(&source, &mut tree, &mut store);
            let branch = tree.children(mounted.root())[0];
            assert!(store.set_typed(present, false));
            mounted.flush(&mut tree, &mut store).unwrap();
            assert!(tree.kind(branch).is_none());
            assert!(matches!(
                store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
                [UiAction::Trigger { source, action, .. }]
                    if *source == branch && store.action_interner().resolve(*action) == Some("ended")
            ));
            assert!(
                store
                    .publish_frame(&mut tree, [])
                    .unwrap()
                    .actions
                    .is_empty()
            );
        }
    }
}

#[test]
fn canceled_layer_exit_reconciles_the_current_open_port() {
    for reopen in [false, true] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let open = store.key::<bool>("open");
        assert!(store.set_typed(open, true));
        let mut mounted = mount(
            r#"
            @fret(1)

            action ended() = "ended"
            keyframes leave {
                from {
                    opacity: 1
                }
                to {
                    opacity: 0
                }
            }
            style (.overlay) {
                @animation(track: "leave", frames: "leave", duration: 1000.0ms, curve: "linear", phase: "exit")
            }
            template Main {
                box {
                    key: "overlay"
                    layer: "modal"
                    class: "overlay"
                    open: open
                    on animation-end => emit ended()
                }
            }
            "#,
            &mut tree,
            &mut store,
        );
        let root = mounted.root();
        let overlay = tree.find_by_key(root, "overlay").unwrap();
        assert!(store.set_typed(open, false));
        mounted.flush(&mut tree, &mut store).unwrap();
        assert!(tree.tick_animations(0.5));
        assert_eq!(tree.style(overlay).unwrap().opacity, 0.5);

        tree.cancel_exit(overlay);
        if reopen {
            assert!(store.set_typed(open, true));
        }
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.layer_surface(overlay), reopen.then_some(root));
        assert_eq!(
            tree.state_attr(overlay, "data-popup-open"),
            reopen.then_some("true")
        );
        assert!(!tree.pseudo_state(overlay).contains(PseudoState::EXITING));
        if reopen {
            assert_eq!(tree.style(overlay).unwrap().opacity, 0.5);
        }
        let _ = tree.tick_animations(1.0);
        assert_eq!(tree.style(overlay).unwrap().opacity, 1.0);
        assert!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
    }
}

#[test]
fn logically_deleted_exits_freeze_subscriptions_and_revoke_queued_descendant_handlers() {
    use fret_core::{ChangeSource, EventKind, NodeKind};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let label = store.path("label");
    assert!(store.set(rows, vec![UiValue::I64(7)].into()));
    assert!(store.set(label, "Before exit".into()));
    let mut mounted = mount(
        r#"
        @fret(1)

        action clicked() = "clicked"
        keyframes leave {
            from {
                opacity: 1
            }
            to {
                opacity: 0
            }
        }
        style (.row) {
            @animation(track: "leave", frames: "leave", duration: 1000.0ms, curve: "linear", phase: "exit")
        }
        template Main {
            for row in (rows) key (row.self) {
                box {
                    class: "row"
                    box {
                        button {
                            on click => {
                                emit clicked()
                            }
                            text {
                                value: label
                            }
                        }
                    }
                }
            }
        }
    "#,
        &mut tree,
        &mut store,
    );
    let row = tree.children(mounted.root())[0];
    let button = tree.children(tree.children(row)[0])[0];
    let text = tree.children(button)[0];
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
    assert!(store.set(rows, Vec::<UiValue>::new().into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.animation_running(row));
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );

    assert!(store.set(label, "After exit".into()));
    let _ = tree.tick_animations(0.5);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(text), Some(&NodeKind::Text("Before exit".into())));
    assert_eq!(tree.style(row).unwrap().opacity, 0.5);

    assert!(store.set(rows, vec![UiValue::I64(7)].into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(mounted.root()), [row]);
    assert_eq!(tree.kind(text), Some(&NodeKind::Text("After exit".into())));
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
    assert_eq!(store.publish_frame(&mut tree, []).unwrap().actions.len(), 1);
}

#[test]
fn an_exiting_keyed_row_keeps_its_last_label_until_it_is_removed() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let row_value = |label: &str| {
        UiValue::List(
            vec![UiValue::Object(
                std::collections::BTreeMap::from([
                    ("id".into(), UiValue::I64(1)),
                    ("label".into(), UiValue::Str(label.into())),
                ])
                .into(),
            )]
            .into(),
        )
    };
    let empty = UiValue::List(Vec::new().into());
    assert!(store.set(rows, row_value("Keep me")));
    let mut mounted = mount(
        r#"
        @fret(1)

        keyframes leave {
            from {
                opacity: 1
            }
            to {
                opacity: 0
            }
        }
        style (.row) {
            @animation(track: "leave", frames: "leave", duration: 1000.0ms, curve: "linear", phase: "exit")
        }
        template Main {
            for row in (rows) key (row.id) {
                box {
                    class: "row"
                    text {
                        value: row.label
                    }
                }
            }
        }
    "#,
        &mut tree,
        &mut store,
    );
    let row = tree.children(mounted.root())[0];
    let label = tree.children(row)[0];
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("Keep me".into())));

    assert!(store.set(rows, empty.clone()));
    mounted.flush(&mut tree, &mut store).unwrap();
    let _ = tree.tick_animations(0.5);
    store.flush(&mut tree);
    assert!(tree.pseudo_state(row).contains(PseudoState::EXITING));
    assert_eq!(tree.style(row).unwrap().opacity, 0.5);
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("Keep me".into())));

    assert!(store.set(rows, row_value("Updated")));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(mounted.root()), &[row]);
    assert!(!tree.pseudo_state(row).contains(PseudoState::EXITING));
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("Updated".into())));

    assert!(store.set(rows, empty));
    mounted.flush(&mut tree, &mut store).unwrap();
    let _ = tree.tick_animations(1.0);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.children(mounted.root()).is_empty());
    assert!(tree.kind(label).is_none());
}

#[test]
fn closing_a_declarative_modal_restores_focus_and_reopening_restores_authored_paint() {
    use fret_core::layout::{LayoutPass, ViewportMetrics};

    let source = r#"
        @fret(1)

        state open: Bool = false
        state title: String = "Last title"
        keyframes enter {
            from {
                opacity: 0
                scale-x: 0.96
            }
            to {
                opacity: 0.8
                scale-x: 1
            }
        }
        keyframes leave {
            from {
                opacity: 0.8
                scale-x: 1
            }
            to {
                opacity: 0
                scale-x: 0.96
            }
        }
        style (.modal) {
            @animation(track: "enter", frames: "enter", duration: 1000.0ms, curve: "linear")
            @animation(track: "leave", frames: "leave", duration: 1000.0ms, curve: "linear", phase: "exit")
        }
        template Main {
            button &trigger {
                value: "Open"
                width: 80px
                height: 20px
            }
            box &dialog @anchor-to(&trigger) {
                class: "modal"
                layer: "modal"
                placement: "below-start"
                open <=> open
                opacity: 0.8
                width: 80px
                height: 40px
                button {
                    value: "OK"
                    width: 40px
                    height: 20px
                }
                if (title != "") {
                    text &title {
                        value: title
                    }
                }
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(source, &mut tree, &mut store);
    let root = mounted.root();
    let [trigger, dialog]: [_; 2] = tree.children(root).try_into().unwrap();
    let accept = tree.children(dialog)[0];
    let title = tree.children(dialog)[1];
    let title_path = store
        .find_path(&mounted.namespace().qualify("title"))
        .unwrap();
    let open = store
        .find_path(&mounted.namespace().qualify("open"))
        .unwrap();
    let layout = |tree: &mut UiTree| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 120.0])));
    };
    layout(&mut tree);
    tree.set_focus(Some(trigger));
    assert!(store.set(open, true.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree);
    assert_eq!(tree.focused(), Some(accept));
    assert_eq!(tree.style(dialog).unwrap().opacity, 0.0);
    assert!(tree.tick_animations(0.5));
    assert_eq!(tree.style(dialog).unwrap().opacity, 0.4);
    assert!(tree.tick_animations(0.5));
    assert_eq!(tree.style(dialog).unwrap().opacity, 0.8);
    assert!(!tree.has_active_animations());

    assert!(store.set(title_path, "".into()));
    assert!(store.set(open, false.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.pseudo_state(dialog).contains(PseudoState::EXITING));
    assert_eq!(
        tree.kind(title),
        Some(&fret_core::NodeKind::Text("Last title".into()))
    );
    assert_eq!(tree.focused(), Some(trigger));
    assert!(tree.tick_animations(0.5));
    assert_eq!(tree.style(dialog).unwrap().opacity, 0.4);
    assert_eq!(tree.layer_surface(dialog), Some(root));

    assert!(store.set(open, true.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree);
    assert_eq!(tree.layer_surface(dialog), Some(root));
    assert_eq!(tree.focused(), Some(accept));
    assert!(!tree.pseudo_state(dialog).contains(PseudoState::EXITING));
    assert_eq!(tree.style(dialog).unwrap().opacity, 0.4);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.kind(title).is_none());
    assert!(tree.tick_animations(0.25));
    tree.set_reduced_motion(true);
    assert_eq!(tree.style(dialog).unwrap().opacity, 0.8);
    assert!(tree.transform(dialog).is_none());
    assert!(!tree.has_active_animations());

    tree.set_reduced_motion(false);
    assert!(store.set(open, false.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.tick_animations(0.25));
    tree.set_reduced_motion(true);
    assert_eq!(tree.layer_surface(dialog), None);
    assert!(!tree.has_active_animations());
    assert!(!tree.pseudo_state(dialog).contains(PseudoState::EXITING));

    assert!(store.set(open, true.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree);
    assert_eq!(tree.layer_surface(dialog), Some(root));
    assert_eq!(tree.style(dialog).unwrap().opacity, 0.8);
    assert!(!tree.has_active_animations());
    assert!(store.set(open, false.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.layer_surface(dialog), None);
    assert!(!tree.has_active_animations());
}

#[test]
fn reopen_invalidates_resolved_and_unresolved_exit_completions() {
    for handler in [
        "on animation-end => emit completed()",
        "on animation-end => { emit completed() }",
    ] {
        for resolve_first in [true, false] {
            let source = format!(
                r#"
@fret(1)

action completed() = "completed"
state open: Bool = true
keyframes leave {{
    from {{
        opacity: 1
    }}
    to {{
        opacity: 0
    }}
}}
style (.fade) {{
    @animation(track: "leave", frames: "leave", duration: 100.0ms, curve: "linear", phase: "exit")
}}
template Main {{
    box &overlay {{
        layer: "modal"
        class: "fade"
        open: open
        {handler}
    }}
}}
            "#
            );
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let mut mounted = mount(&source, &mut tree, &mut store);
            let overlay = tree.children(mounted.root())[0];
            let open = store
                .find_path(&mounted.namespace().qualify("open"))
                .unwrap();
            let mut previous = 0;
            for reopen in [true, false] {
                assert!(store.set(open, false.into()));
                mounted.flush(&mut tree, &mut store).unwrap();
                let epoch = tree.transition_epoch(overlay).unwrap();
                assert!(epoch > previous);
                previous = epoch;
                let _ = tree.tick_animations(0.2);
                let published = resolve_first.then(|| {
                    let batch = store.publish_frame(&mut tree, []).unwrap();
                    let [completion] = batch.actions.try_into().unwrap();
                    completion
                });
                if reopen {
                    assert!(store.set(open, true.into()));
                    mounted.flush(&mut tree, &mut store).unwrap();
                    assert!(tree.layers().contains(overlay));
                }
                if let Some(published) = published {
                    assert_eq!(published.is_deliverable_in(&tree), !reopen);
                }
                let batch = store.publish_frame(&mut tree, []).unwrap();
                assert_eq!(batch.actions.len(), usize::from(!reopen && !resolve_first));
            }
        }
    }
}

#[test]
fn synchronous_modal_exits_restore_base_paint_and_emit_one_end_action() {
    use fret_core::UiAction;

    for (duration, reduced) in [("100ms", true), ("0ms", false)] {
        let source = format!(
            r#"
            @fret(1)
            action ended()
            state open: Bool = true
            keyframes leave {{ from {{ opacity: 0.8 }} to {{ opacity: 0 }} }}
            style (.modal) {{ @animation(track: "leave", frames: "leave", duration: {duration}, curve: "linear", phase: "exit") }}
            template Main {{
                box &dialog {{
                    class: "modal"; layer: "modal"; open <=> open; opacity: 0.8
                    on animation-end => emit ended()
                }}
            }}
            "#
        );
        let mut tree = UiTree::new();
        tree.set_reduced_motion(reduced);
        let mut store = DataStore::new();
        let mut mounted = mount(&source, &mut tree, &mut store);
        let root = mounted.root();
        let dialog = tree.children(root)[0];
        assert_eq!(tree.layer_surface(dialog), Some(root));
        let open = store
            .find_path(&mounted.namespace().qualify("open"))
            .unwrap();
        assert!(store.set(open, false.into()));
        mounted.flush(&mut tree, &mut store).unwrap();
        assert!(
            !tree.layers().contains(dialog),
            "duration={duration}, reduced={reduced}"
        );
        assert!(!tree.pseudo_state(dialog).contains(PseudoState::EXITING));
        assert_eq!(tree.style(dialog).unwrap().opacity, 0.8);
        assert!(!tree.has_active_animations());
        let _ = tree.tick_animations(1.0);
        assert!(matches!(
            store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
            [UiAction::Trigger { source, action, .. }]
                if *source == dialog && store.action_interner().resolve(*action) == Some("ended")
        ));
    }
}

#[test]
fn layout_transition_moves_visual_geometry_without_running_layout_again() {
    use fret_core::{
        UiAction,
        layout::{LayoutPass, ViewportMetrics},
    };

    let source = r#"
        @fret(1)

        action settled() = "settled"
        template Main {
            box {
                flex-direction: "row"
                width: 200px
                height: 20px
                box {
                    width: offset
                    height: 20px
                }
                box {
                    layout-transition: 1000ms
                    width: 20px
                    height: 20px
                    on transition-end => emit settled()
                }
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let offset = store.path("offset");
    assert!(store.set(offset, UiValue::I64(20)));
    let mut mounted = mount(source, &mut tree, &mut store);
    let item = tree.children(tree.children(mounted.root())[0])[1];
    let layout =
        |tree: &mut UiTree| tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])));
    layout(&mut tree);
    assert_eq!(tree.visual_bounds(item).unwrap().x, 20.0);
    assert!(store.set(offset, UiValue::I64(60)));
    mounted.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(item).unwrap().x, 60.0);
    assert_eq!(tree.visual_bounds(item).unwrap().x, 20.0);
    tree.clear_dirty();
    let _ = tree.tick_animations(0.5);
    assert_eq!(tree.visual_bounds(item).unwrap().x, 40.0);
    assert!(!tree.dirty_flags(item).contains(DirtyFlags::LAYOUT));
    let _ = tree.tick_animations(0.5);
    assert_eq!(tree.visual_bounds(item).unwrap().x, 60.0);
    assert!(!tree.has_active_animations());
    assert!(
        matches!(store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(), [UiAction::Trigger { source, action, .. }]
        if *source == item && store.action_interner().resolve(*action) == Some("settled"))
    );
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
fn timeline_markers_follow_crossings_and_preserve_source_order_on_reverse_passes() {
    use fret_core::{SeatId, UiAction};

    let mut tree = UiTree::new();
    tree.set_cue_capacity(16);
    let mut store = DataStore::new();
    let document = parse_blueprint(
        r#"
        @fret(1)

        action ended() = "ended"
        action far_edge() = "far-edge"
        action started() = "started"
        keyframes timeline {
            to {
                emit far_edge()
            }
            75% {
                @cue(marker, "sounds/late.ogg")
            }
            from {
                @cue(marker, "sounds/near-edge.ogg")
            }
            35% {
                @cue(marker, "sounds/impact.ogg", haptic: "light", param: 0.4)
                @cue(marker, "sounds/release.ogg")
            }
        }
        style (.pulse) {
            @animation(track: "timeline", frames: "timeline", duration: 1000.0ms, curve: "ease-in", delay: 125.0ms, iterations: 2, direction: "alternate")
        }
        template Main {
            box {
                class: "pulse"
                on animation-start => emit started()
                on animation-end => emit ended()
            }
        }
    "#,
    )
    .unwrap();
    let mounted = mount_blueprint(&mut tree, &mut store, document, "Main", None).unwrap();
    let id = tree.children(mounted.root())[0];
    let names = |tree: &mut UiTree, store: &mut DataStore| {
        store
            .publish_frame(tree, [])
            .unwrap()
            .into_actions()
            .map(|action| {
                let UiAction::Trigger {
                    source,
                    action,
                    seat,
                    ..
                } = action
                else {
                    panic!("unexpected action {action:?}");
                };
                assert_eq!((source, seat), (id, SeatId::PRIMARY));
                store.action_interner().resolve(action).unwrap().to_owned()
            })
            .collect::<Vec<_>>()
    };
    let check_cues = |tree: &mut UiTree, expected: &[&str]| {
        let cues = tree.drain_cues();
        assert_eq!(cues.len(), expected.len());
        for (cue, &name) in cues.zip(expected) {
            assert_eq!(
                (cue.source, cue.trigger, cue.seat),
                (id, CueTrigger::AnimationMarker, SeatId::PRIMARY)
            );
            assert_eq!(cue.cue.0, name);
            if name == "sounds/impact.ogg" {
                assert_eq!((cue.haptic, cue.param), (HapticKind::Light, Some(0.4)));
            }
        }
    };
    assert!(names(&mut tree, &mut store).is_empty());
    check_cues(&mut tree, &[]);
    let _ = tree.tick_animations(0.125);
    assert_eq!(names(&mut tree, &mut store), ["started"]);
    check_cues(&mut tree, &["sounds/near-edge.ogg"]);
    let _ = tree.tick_animations(1.75);
    assert_eq!(names(&mut tree, &mut store), ["far-edge"]);
    check_cues(
        &mut tree,
        &[
            "sounds/impact.ogg",
            "sounds/release.ogg",
            "sounds/late.ogg",
            "sounds/late.ogg",
            "sounds/impact.ogg",
            "sounds/release.ogg",
        ],
    );
    let _ = tree.tick_animations(0.25);
    assert_eq!(names(&mut tree, &mut store), ["ended"]);
    check_cues(&mut tree, &["sounds/near-edge.ogg"]);
    let _ = tree.tick_animations(0.25);
    assert!(names(&mut tree, &mut store).is_empty());
    check_cues(&mut tree, &[]);
    assert!(!tree.animation_running(id));
}

#[test]
fn reduced_motion_snaps_a_delayed_animation_and_publishes_its_terminal_emits() {
    use fret_core::{ChangeSource, SeatId, UiAction};

    let mut tree = UiTree::new();
    tree.set_cue_capacity(16);
    let mut store = DataStore::new();
    let mounted = mount(
        r#"
        @fret(1)

        action started()
        action settled()
        action ready()
        action ended()
        keyframes entrance {
            from { opacity: 0.25 }
            50% { @cue(marker, "sounds/middle.ogg") }
            1e2% {
                opacity: 0.75
                emit settled()
                @cue(marker, "sounds/terminal.ogg")
                emit ready()
            }
        }
        style (&panel) {
            @animation(track: "entrance", frames: "entrance", duration: 1000ms, delay: 250ms, iterations: 3, fill: "forwards", curve: "linear")
            @cue(animation-start, "sounds/start.ogg")
        }
        template Main {
            box &panel {
                on animation-start => emit started()
                on animation-end => emit ended()
            }
        }
    "#,
        &mut tree,
        &mut store,
    );
    let id = tree.children(mounted.root())[0];
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(tree.style(id).unwrap().opacity, 1.0);

    tree.set_reduced_motion(true);
    assert_eq!(tree.style(id).unwrap().opacity, 0.75);
    assert!(!tree.animation_running(id));
    assert!(tree.drain_cues().next().is_none());
    let batch = store.publish_frame(&mut tree, []).unwrap();
    assert!(
        batch
            .into_actions()
            .map(|event| match event {
                UiAction::Trigger {
                    source,
                    action,
                    payload: None,
                    source_kind: ChangeSource::Programmatic,
                    seat: SeatId::PRIMARY,
                    ..
                } if source == id => store.action_interner().resolve(action).unwrap(),
                _ => panic!("unexpected action {event:?}"),
            })
            .eq(["started", "settled", "ready", "ended"])
    );

    let _ = tree.tick_animations(3.0);
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert!(tree.drain_cues().next().is_none());
}

#[test]
fn focus_animation_lifecycle_and_markers_retain_the_gamepad_seat() {
    use fret_core::{
        ChangeSource, NavDirection, SeatId, UiAction,
        layout::{LayoutPass, ViewportMetrics},
    };

    let mut tree = UiTree::new();
    tree.set_cue_capacity(16);
    let mut store = DataStore::new();
    let mut mounted = mount(
        r#"
        @fret(1)

        action cancelled() = "cancelled"
        action started() = "started"
        keyframes timeline {
            12.5% {
                @cue(marker, "sounds/crossed.ogg", param: 0.5)
            }
        }
        style (.pulse:focus) {
            @animation(track: "timeline", frames: "timeline", duration: 1000.0ms, curve: "linear")
        }
        style (.pulse) {
            @cue(animation-start, "sounds/start.ogg", param: 0.25)
            @cue(animation-cancel, "sounds/cancel.ogg", param: 0.75)
        }
        template Main {
            box {
                flex-direction: "row"
                button &first {
                    width: 60px
                    height: 30px
                }
                button &second {
                    class: "pulse"
                    width: 60px
                    height: 30px
                    on animation-start => emit started()
                    on animation-cancel => emit cancelled()
                }
            }
        }
    "#,
        &mut tree,
        &mut store,
    );
    let root = mounted.root();
    let [first, second]: [_; 2] = tree.children(tree.children(root)[0]).try_into().unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 100.0])));
    let seat = SeatId(7);
    assert!(tree.set_focus_for_seat(root, seat, first));
    for (direction, focus) in [(NavDirection::Right, second), (NavDirection::Left, first)] {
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
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let names: Vec<_> = actions
        .iter()
        .map(|action| match action {
            UiAction::Trigger {
                source,
                action,
                source_kind: ChangeSource::Gamepad,
                seat: origin,
                ..
            } => {
                assert_eq!((*source, *origin), (second, seat));
                store.action_interner().resolve(*action).unwrap()
            }
            _ => panic!("unexpected action {action:?}"),
        })
        .collect();
    assert_eq!(names, ["started", "cancelled"]);
    let cues: Vec<_> = tree
        .drain_cues()
        .map(|cue| {
            assert_eq!(
                (cue.source, cue.source_kind),
                (second, ChangeSource::Gamepad)
            );
            (cue.trigger, cue.param, cue.seat)
        })
        .collect();
    assert_eq!(
        cues,
        [
            (CueTrigger::AnimationStart, Some(0.25), seat),
            (CueTrigger::AnimationMarker, Some(0.5), seat),
            (CueTrigger::AnimationCancel, Some(0.75), seat)
        ]
    );
}

#[test]
fn two_seats_change_the_same_buttons_animation_before_a_single_flush() {
    use fret_core::{ChangeSource, SeatId, UiAction};

    let mut tree = UiTree::new();
    tree.set_cue_capacity(16);
    let mut store = DataStore::new();
    let mut mounted = mount(
        r#"
        @fret(1)

        action cancelled() = "cancelled"
        action play() = "play"
        keyframes focus {
            from {
                @cue(marker, "sounds/focused.ogg")
            }
        }
        keyframes engaged {
            from {
                @cue(marker, "sounds/engaged.ogg")
            }
        }
        style (button:focus) {
            @animation(track: "pulse", frames: "focus", duration: 1000ms, curve: "linear")
        }
        style (button:engaged) {
            @animation(track: "pulse", frames: "engaged", duration: 2000ms, curve: "linear")
        }
        template Main {
            button &play {
                value: "Play"
                on click => emit play()
                on animation-cancel => emit cancelled()
            }
        }
    "#,
        &mut tree,
        &mut store,
    );
    let root = mounted.root();
    let button = tree.children(root)[0];
    let [one, two] = [SeatId(1), SeatId(2)];
    assert!(tree.set_focus_for_seat(root, one, button));
    assert!(tree.set_focus_for_seat(root, two, button));
    assert!(
        tree.dispatch(
            root,
            InputEvent::Confirm {
                device: ActiveInputDevice::Gamepad,
                seat: two
            },
            Default::default()
        )
        .consumed
    );
    assert!(tree.gamepad_engaged_for_seat(two));
    assert_eq!(store.publish_frame(&mut tree, []).unwrap().actions.len(), 1);

    mounted.flush(&mut tree, &mut store).unwrap();
    let observed = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .map(|action| match action {
            UiAction::Trigger {
                source,
                action,
                source_kind,
                seat,
                ..
            } => {
                assert_eq!(source, button);
                (
                    store.action_interner().resolve(action).unwrap(),
                    source_kind,
                    seat,
                )
            }
            _ => panic!("unexpected {action:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(observed, [("cancelled", ChangeSource::Programmatic, one)]);
    let cues = tree.drain_cues().collect::<Vec<_>>();
    let observed = cues
        .iter()
        .map(|cue| {
            assert_eq!(
                (cue.source, cue.trigger),
                (button, CueTrigger::AnimationMarker)
            );
            (cue.cue.0.as_str(), cue.source_kind, cue.seat)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        observed,
        [
            ("sounds/focused.ogg", ChangeSource::Programmatic, one),
            ("sounds/engaged.ogg", ChangeSource::Gamepad, two),
        ]
    );
}

#[test]
fn reloaded_timeline_resolves_new_declared_actions_before_reconciling_nodes() {
    use fret_core::UiAction;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(
        r#"@fret(1)
action old() = "old"; template Main { box &live { width: 32px } }"#,
        &mut tree,
        &mut store,
    );
    let id = tree.children(mounted.root())[0];
    let candidate = r#"
        @fret(1)

        action old() = "old"
        action ready() = "ready"
        keyframes timeline {
            to {
                emit ready()
            }
        }
        style (&live) {
            @animation(track: "timeline", frames: "timeline", duration: 1000.0ms, curve: "linear")
        }
        template Main {
            box &live {
                width: 48px
            }
        }
    "#;
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(candidate).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(mounted.root()), &[id]);
    let bad = candidate
        .replace("emit ready()", r#"emit ("missing")()"#)
        .replace("width: 48px", "width: 72px");
    let error = patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&bad).unwrap(),
    )
    .unwrap_err();
    assert!(error.message.contains("action is not declared"), "{error}");
    assert_eq!(
        tree.style(id).unwrap().width,
        fret_core::layout::Length::Px(48.0)
    );
    let _ = tree.tick_animations(1.0);
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { source, action, .. }]
        if *source == id && store.action_interner().resolve(*action) == Some("ready"))
    );
}

#[test]
fn placed_layer_starts_its_timeline_and_zero_offset_marker_after_layout() {
    use fret_core::{
        UiAction,
        layout::{LayoutPass, ViewportMetrics},
    };

    let mut tree = UiTree::new();
    tree.set_cue_capacity(16);
    let mut store = DataStore::new();
    let mounted = mount(
        r#"
        @fret(1)

        action started() = "started"
        keyframes entrance {
            from {
                opacity: 0
                @cue(marker, "sounds/placed.ogg")
            }
            to {
                opacity: 1
            }
        }
        style (.entrance) {
            @animation(track: "entrance", frames: "entrance", duration: 1000.0ms, curve: "linear")
        }
        template Main {
            box &panel {
                class: "entrance"
                layer: "modal"
                placement: "viewport-center"
                width: 80px
                height: 40px
                on animation-start => emit started()
            }
        }
    "#,
        &mut tree,
        &mut store,
    );
    let id = tree.children(mounted.root())[0];
    assert!(tree.layer_placement(id).is_none());
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(tree.style(id).unwrap().opacity, 1.0);
    assert!(tree.drain_cues().next().is_none());
    let viewport = ViewportMetrics::new([240.0, 100.0]);
    tree.layout(LayoutPass::new(viewport));
    assert!(tree.layer_placement(id).is_some());
    assert_eq!(tree.style(id).unwrap().opacity, 0.0);
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let names: Vec<_> = actions
        .iter()
        .map(|action| match action {
            UiAction::Trigger { action, .. } => store.action_interner().resolve(*action).unwrap(),
            _ => panic!("unexpected action {action:?}"),
        })
        .collect();
    assert_eq!(names, ["started"]);
    let [cue] = tree.drain_cues().collect::<Vec<_>>().try_into().unwrap();
    assert_eq!((cue.source, cue.trigger), (id, CueTrigger::AnimationMarker));
    assert_eq!(cue.cue.0, "sounds/placed.ogg");
    tree.layout(LayoutPass::new(viewport));
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert!(tree.drain_cues().next().is_none());
}

#[test]
fn popup_part_waits_for_placement_and_uses_the_opening_seat() {
    use fret_core::{
        ChangeSource, SeatId, UiAction,
        behaviors::{Layer, LayerKind, PlacementTarget},
        layout::{LayoutPass, ViewportMetrics},
    };

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount(
        r#"
@fret(1)

action opened() = "opened"
keyframes entrance {
    from { opacity: 0.5 }
    to { opacity: 1 }
}
style (.popup) {
    @animation(track: "entrance", frames: "entrance", duration: 1000.0ms, curve: "linear")
}
template Main {
    box @part(popup) {
        class: "popup"
        width: 80px
        height: 40px
        on animation-start => emit opened()
    }
}
    "#,
        &mut tree,
        &mut store,
    );
    let root = mounted.root();
    let popup = tree.children(root)[0];
    tree.park_layer(popup).unwrap();
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    let seat = SeatId(3);
    tree.set_deferred_animation_origin(popup, ChangeSource::Gamepad, seat);
    tree.open_layer(
        root,
        Layer::new(popup, LayerKind::Menu).with(|layer| {
            layer.placement_target = Some(PlacementTarget::ViewportCenter);
        }),
    )
    .unwrap();
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 100.0])));
    assert!(
        matches!(store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(), [UiAction::Trigger {
        source, action, seat: origin, source_kind: ChangeSource::Gamepad, ..
    }] if *source == popup && *origin == seat && store.action_interner().resolve(*action) == Some("opened"))
    );
}

#[test]
fn sandbox_timeline_emits_only_granted_namespaced_actions_and_cues() {
    use fret_core::UiAction;
    use fret_data::{ActionPermission, BlueprintDraft, PatchOp, SandboxPolicy, ValidationKind};

    let source = parse_blueprint(
        r#"
        @fret(1)

        action strike() = "strike"
        keyframes timeline {
            35% {
                @cue(marker, "sounds/strike.ogg")
            }
            to {
                emit strike()
            }
        }
        style (.anim) {
            @animation(track: "timeline", frames: "timeline", duration: 1000.0ms, curve: "linear")
        }
        template Main {
            box {
                class: "anim"
            }
        }
    "#,
    )
    .unwrap();
    let manifest = source.extract_manifest().unwrap();
    assert!(
        manifest
            .actions
            .iter()
            .any(|action| action.name == "strike")
    );
    assert!(
        manifest
            .assets
            .iter()
            .any(|asset| asset.name == "sounds/strike.ogg")
    );

    let mut draft = BlueprintDraft::new(source);
    let namespace = MountId("mod.hud".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    let mut tree = UiTree::new();
    tree.set_cue_capacity(16);
    let mut store = DataStore::new();
    for denied in [ValidationKind::Action, ValidationKind::Asset] {
        let issues = draft
            .mount(
                &mut tree,
                &mut store,
                "Main",
                Some(namespace.clone()),
                &policy,
            )
            .unwrap_err();
        assert_eq!(issues[0].kind, denied);
        assert!(tree.is_empty());
        assert!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        policy.allow_action(
            "mod.hud.strike",
            ActionPermission {
                confirmation: Some("Confirm strike".into()),
            },
        );
    }
    policy.allow_asset("sounds/strike.ogg");
    let mut mounted = draft
        .mount(
            &mut tree,
            &mut store,
            "Main",
            Some(namespace.clone()),
            &policy,
        )
        .unwrap();
    let id = tree.children(mounted.root())[0];
    let _ = tree.tick_animations(0.5);
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    let [cue] = tree.drain_cues().collect::<Vec<_>>().try_into().unwrap();
    assert_eq!(cue.cue.0, "sounds/strike.ogg");

    let style = parse_blueprint(r#"@fret(1)
style (.anim) { @animation(track: "timeline", frames: "timeline", duration: 2000.0ms, curve: "linear") }"#)
        .unwrap()
        .declarations
        .remove(0);
    let issues = draft
        .apply(
            &mut tree,
            &mut store,
            &mut mounted,
            &SandboxPolicy::for_mount(namespace),
            [PatchOp::UpsertStyle { style }],
        )
        .unwrap_err();
    assert_eq!(issues[0].kind, ValidationKind::Action);
    assert_eq!(tree.children(mounted.root()), &[id]);
    let _ = tree.tick_animations(0.5);
    assert!(!tree.animation_running(id));
    assert!(
        matches!(store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(), [UiAction::Trigger { source, action, .. }]
        if *source == id && store.action_interner().resolve(*action) == Some("mod.hud.strike")
            && mounted.action_confirmation(&store, *action) == Some("Confirm strike"))
    );
    assert!(tree.drain_cues().next().is_none());
}

#[test]
fn authored_material_values_drive_transitions_and_restore_keyframe_bases() {
    use fret_core::{
        layout::{LayoutPass, ViewportMetrics},
        paint::{PaintCache, extract_draw_list},
        text::TextLayoutCache,
    };
    use fret_render::{DrawCmd, DrawList, MaterialId};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let amount = store.key::<f64>("amount");
    let vector = store.key::<[f32; 4]>("vector");
    assert!(store.set_typed(amount, 2.0));
    assert!(store.set_typed(vector, [0.0, 1.0, 2.0, 3.0]));
    let mut document = parse_blueprint(
        r#"
        @fret(1)

        keyframes sweep {
            from {
                material-param-float-0: 0
                material-param-vec4-16: "0 0 0 0"
            }
            to {
                material-param-float-0: 4
                material-param-vec4-16: "4 8 12 16"
            }
        }
        style (.transition) {
            @transition(material-param-float-0, 1000.0ms, "linear")
            @transition(material-param-vec4-16, 1000.0ms, "linear")
        }
        style (.sweep) {
            @animation(track: "sweep", frames: "sweep", duration: 1000.0ms, curve: "linear")
        }
        template Main {
            custom {
                @material(1, params: {float_0: amount, vec4_16: vector})
                class: "transition"
                width: 20px
                height: 20px
            }
            custom {
                @material(1, params: {float_0: amount, vec4_16: "1 2 3 4"})
                class: "sweep"
                width: 20px
                height: 20px
            }
        }
    "#,
    )
    .unwrap();
    normalize_material_motion(&mut document.declarations);
    let mut mounted = mount_blueprint(&mut tree, &mut store, document, "Main", None).unwrap();
    let [transition, animation]: [_; 2] = tree.children(mounted.root()).try_into().unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])));
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let mut inspect = |tree: &UiTree, node| {
        extract_draw_list(tree, node, &mut text, &mut paint, 1.0, &mut list);
        let [
            DrawCmd::CustomMaterial {
                material: MaterialId(1),
                payload,
                ..
            },
        ] = list.commands()
        else {
            panic!("expected a custom material draw");
        };
        let bytes = list.material_payload(*payload).unwrap();
        let [float, x, y, z, w] = [0, 16, 20, 24, 28]
            .map(|offset| f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()));
        (float, [x, y, z, w])
    };
    assert_eq!(inspect(&tree, transition), (2.0, [0.0, 1.0, 2.0, 3.0]));
    assert_eq!(inspect(&tree, animation), (0.0, [0.0; 4]));
    assert!(store.set_typed(amount, 6.0));
    assert!(store.set_typed(vector, [4.0, 5.0, 6.0, 7.0]));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(inspect(&tree, transition), (2.0, [0.0, 1.0, 2.0, 3.0]));
    assert!(tree.tick_animations(0.5));
    assert_eq!(inspect(&tree, transition), (4.0, [2.0, 3.0, 4.0, 5.0]));
    assert_eq!(inspect(&tree, animation), (2.0, [2.0, 4.0, 6.0, 8.0]));
    assert!(tree.tick_animations(0.5));
    assert_eq!(inspect(&tree, transition), (6.0, [4.0, 5.0, 6.0, 7.0]));
    assert_eq!(inspect(&tree, animation), (6.0, [1.0, 2.0, 3.0, 4.0]));
    assert!(!tree.has_active_animations());
}

#[test]
fn late_bound_material_keeps_parameters_set_before_the_shader_arrives() {
    use fret_core::{
        layout::{LayoutPass, ViewportMetrics},
        paint::{PaintCache, extract_draw_list},
        text::TextLayoutCache,
    };
    use fret_render::{DrawCmd, DrawList, MaterialId};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let shader = store.key::<i64>("shader");
    let glow = store.key::<f64>("glow");
    let mut mounted = mount(
        r#"
            @fret(1)

            template Main {
                box {
                    @material(shader, params: {float_0: 0.75, float_4: glow})
                    width: 20px
                    height: 20px
                }
            }
            "#,
        &mut tree,
        &mut store,
    );
    let id = tree.children(mounted.root())[0];
    assert!(matches!(tree.kind(id), Some(NodeKind::Box)));
    assert!(store.set_typed(glow, 0.25));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(matches!(tree.kind(id), Some(NodeKind::Box)));
    assert!(store.set_typed(shader, 7));
    mounted.flush(&mut tree, &mut store).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])));
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, id, &mut text, &mut paint, 1.0, &mut list);
    let expected = [0.75f32, 0.25].map(f32::to_le_bytes);
    assert!(
        matches!(list.commands(), [DrawCmd::CustomMaterial { material: MaterialId(7), payload, .. }]
        if list.material_payload(*payload) == Some(expected.as_flattened()))
    );
}

#[test]
fn reactive_box_shadow_without_longhand_overrides_updates_keyframe_base_without_pop() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let shadow = store.path("shadow");
    assert!(store.set(shadow, UiValue::Str("0 4px 8px #00000080".into())));
    let mut mounted = mount(
        r#"
        @fret(1)

        keyframes lift {
            from {
                shadow-offset-y: 0
            }
            to {
                shadow-offset-y: 20
            }
        }
        style (.card) {
            @animation(track: "lift", frames: "lift", duration: 1000.0ms, curve: "linear")
        }
        template Main {
            box {
                class: "card"
                width: 40px
                height: 40px
                box-shadow: shadow
            }
        }
        "#,
        &mut tree,
        &mut store,
    );
    let id = tree.children(mounted.root())[0];
    let _ = tree.tick_animations(0.5);
    assert_eq!(
        tree.style(id).unwrap().decoration.unwrap().shadows[0].offset[1],
        10.0
    );
    assert!(store.set(shadow, UiValue::Str("0 12px 8px #00000080".into())));
    mounted.flush(&mut tree, &mut store).unwrap();
    // Updating the reactive binding must preserve the live animated sample (10px), not pop to 12px.
    assert_eq!(
        tree.style(id).unwrap().decoration.unwrap().shadows[0].offset[1],
        10.0
    );
    let _ = tree.tick_animations(0.5);
    // After the non-filling keyframe ends, it restores to the updated reactive binding (12px).
    assert_eq!(
        tree.style(id).unwrap().decoration.unwrap().shadows[0].offset[1],
        12.0
    );
}

#[test]
fn custom_presence_freezes_payload_and_rejects_structurally_invalid_close() {
    use fret_data::{
        patch::{CustomTagSpec, mount_blueprint_with_tags},
        schema::{ControlPortSpec, PortKind, PortPhase, PropSpec, PropType},
    };
    const TAG: CustomTagSpec = CustomTagSpec::new("overlay", &[])
        .with_properties(&[PropSpec::new("visible", PropType::Bool)])
        .with_control_metadata(
            &[ControlPortSpec {
                name: "visible",
                kind: PortKind::Bool,
                phase: PortPhase::Presence,
                default_prop: None,
                request_action: None,
            }],
            &[],
        );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [visible, title, rows, ordinary] =
        ["visible", "title", "rows", "ordinary"].map(|name| store.path(name));
    assert!(store.set(visible, true.into()));
    assert!(store.set(title, "old title".into()));
    assert!(store.set(rows, vec![UiValue::I64(1)].into()));
    assert!(store.set(ordinary, true.into()));
    let source = r#"
        @fret(1)

        computed derived: Value = len(rows)
        keyframes leave {
            from {
                opacity: 1
            }
            to {
                opacity: 0
            }
        }
        style (.overlay) {
            @animation(track: "leave", frames: "leave", duration: 1000.0ms, curve: "linear", phase: "exit")
        }
        template Main {
            overlay {
                key: "overlay"
                layer: "modal"
                class: "overlay"
                visible: visible
                text {
                    key: "title"
                    value: title
                }
                button {
                    key: "focus"
                    value: "Focus"
                }
            }
            box &ordinary {
                open: ordinary
            }
            text &derived {
                value: derived
            }
            for row in (rows) key (row.self) {
                text {
                    value: row
                }
            }
        }
    "#;
    let mut mount = mount_blueprint_with_tags(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
        &[TAG],
    )
    .unwrap();
    let root = mount.root();
    let overlay = tree.find_by_key(root, "overlay").unwrap();
    let text = tree.find_by_key(overlay, "title").unwrap();
    assert_eq!(tree.layer_surface(overlay), Some(root));
    assert!(store.set(ordinary, false.into()));
    mount
        .flush_with_presence(&mut tree, &mut store, |_, _, _, nodes| {
            panic!("ordinary property settled as presence: {nodes:?}")
        })
        .unwrap();
    let epoch = tree.transition_epoch(overlay);
    let focus = tree.find_by_key(overlay, "focus").unwrap();
    tree.set_focus(Some(focus));
    assert!(tree.capture_pointer(fret_core::input::PointerCapture {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        target: focus,
        pointer_lock: false,
        cancel_on_escape: true,
    }));
    let capture = tree.pointer_capture(PointerId::Mouse);
    let derived = store
        .find_path(&mount.namespace().qualify("derived"))
        .unwrap();
    let revision = store.revision(derived);
    store.set_system_locale(Some("ar"), fret_core::layout::Direction::Rtl);
    let locale = tree.root_locale().map(str::to_owned);
    let direction = tree.root_direction();
    tree.clear_dirty();
    assert!(store.set(visible, false.into()));
    assert!(store.set(title, UiValue::Null));
    assert!(store.set(rows, vec![UiValue::I64(1), UiValue::I64(1)].into()));
    let value_revision = store.value_revision();
    assert!(mount.flush(&mut tree, &mut store).is_err());
    assert_eq!(store.get(derived), Some(&UiValue::I64(1)));
    assert_eq!(store.revision(derived), revision);
    assert_eq!(store.value_revision(), value_revision);
    assert_eq!(tree.root_locale(), locale.as_deref());
    assert_eq!(tree.root_direction(), direction);
    assert!(tree.dirty_nodes().is_empty());
    assert_eq!(tree.focused(), Some(focus));
    assert!(tree.pointer_capture(PointerId::Mouse) == capture);
    assert_eq!(tree.layer_surface(overlay), Some(root));
    assert_eq!(tree.transition_epoch(overlay), epoch);
    assert!(!tree.pseudo_state(overlay).contains(PseudoState::EXITING));
    assert_eq!(tree.kind(text), Some(&NodeKind::Text("old title".into())));
    assert!(store.set(rows, vec![UiValue::I64(1), UiValue::I64(2)].into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.pseudo_state(overlay).contains(PseudoState::EXITING));
    assert_eq!(tree.kind(text), Some(&NodeKind::Text("old title".into())));
    assert!(tree.tick_animations(0.25));
    assert!(store.set(visible, true.into()));
    assert!(store.set(title, "new title".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(!tree.pseudo_state(overlay).contains(PseudoState::EXITING));
    assert_eq!(tree.kind(text), Some(&NodeKind::Text("new title".into())));
}

const VISIBLE_OVERLAY: fret_data::patch::CustomTagSpec =
    fret_data::patch::CustomTagSpec::new("overlay", &[])
        .with_properties(&[
            fret_data::schema::PropSpec::new("visible", fret_data::schema::PropType::Bool),
            fret_data::schema::PropSpec::new("default-visible", fret_data::schema::PropType::Bool),
        ])
        .with_control_metadata(
            &[fret_data::schema::ControlPortSpec {
                name: "visible",
                kind: fret_data::schema::PortKind::Bool,
                phase: fret_data::schema::PortPhase::Presence,
                default_prop: Some("default-visible"),
                request_action: None,
            }],
            &[],
        );

const EXIT_STYLE: &str = r#"
    @fret(1)

    keyframes leave {
        from {
            opacity: 1
        }
        to {
            opacity: 0
        }
    }
    style (.overlay) {
        @animation(track: "leave", frames: "leave", duration: 1000.0ms, curve: "linear", phase: "exit")
    }
"#;

#[test]
fn sandbox_binding_budget_fails_before_overlay_retirement() {
    use fret_data::{BlueprintDraft, SandboxPolicy, patch::MountOptions};
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let visible = store.path("visible");
    let title = store.path("title");
    assert!(store.set(visible, true.into()));
    assert!(store.set(title, "short".into()));
    let source = format!(
        r#"{EXIT_STYLE}
        template Main {{
            overlay &overlay {{ layer: "modal"; class: "overlay"; visible: visible }}
            text &sibling {{ value: title }}
        }}"#
    );
    let namespace = MountId("mod.overlay".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.allow_read("visible");
    policy.allow_read("title");
    policy.limits.max_string_bytes = 32;
    let mut mount = BlueprintDraft::new(parse_blueprint(&source).unwrap())
        .mount_with_tags(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                namespace: Some(namespace),
                ..Default::default()
            },
            &policy,
            &[VISIBLE_OVERLAY],
        )
        .unwrap();
    let overlay = tree.children(mount.root())[0];
    let epoch = tree.transition_epoch(overlay);
    assert!(store.set(visible, false.into()));
    assert!(store.set(title, "x".repeat(33).as_str().into()));
    assert!(
        mount
            .flush_with_presence(&mut tree, &mut store, |_, _, _, _| panic!(
                "retired before validation"
            ))
            .is_err()
    );
    assert_eq!(tree.layer_surface(overlay), Some(mount.root()));
    assert_eq!(tree.transition_epoch(overlay), epoch);
    assert!(!tree.pseudo_state(overlay).contains(PseudoState::EXITING));
}

#[test]
fn layout_presence_closes_before_clearing_payload() {
    use fret_core::layout::{LayoutPass, ViewportMetrics};
    use fret_data::patch::mount_blueprint_with_tags;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let title = store.path("title");
    assert!(store.set(title, "before".into()));
    let source = format!(
        r#"{EXIT_STYLE}
        template Main {{
            overlay {{
                layer: "modal"; class: "overlay"; width: 140px; visible: $(self.width) < 100
                text {{ value: title }}
            }}
        }}"#
    );
    let mut mount = mount_blueprint_with_tags(
        &mut tree,
        &mut store,
        parse_blueprint(&source).unwrap(),
        "Main",
        None,
        &[VISIBLE_OVERLAY],
    )
    .unwrap();
    let root = mount.root();
    let overlay = tree.children(root)[0];
    let title_node = tree.children(overlay)[0];
    assert_eq!(tree.layer_surface(overlay), Some(root));
    tree.layout(LayoutPass::new(ViewportMetrics::new([400.0, 300.0])));
    assert!(store.set(title, UiValue::Null));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.pseudo_state(overlay).contains(PseudoState::EXITING));
    assert_eq!(
        tree.kind(title_node),
        Some(&NodeKind::Text("before".into()))
    );
}

#[test]
fn reopening_reconciles_rows_deferred_during_exit() {
    use fret_data::patch::mount_blueprint_with_tags;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let visible = store.path("visible");
    let rows = store.path("rows");
    assert!(store.set(visible, true.into()));
    assert!(store.set(rows, vec![UiValue::from("A")].into()));
    let source = format!(
        r#"{EXIT_STYLE}
        template Main {{
            overlay {{
                layer: "modal"; class: "overlay"; visible: visible
                for row in (rows) key (row.self) {{ text {{ value: row }} }}
            }}
        }}"#
    );
    let mut mount = mount_blueprint_with_tags(
        &mut tree,
        &mut store,
        parse_blueprint(&source).unwrap(),
        "Main",
        None,
        &[VISIBLE_OVERLAY],
    )
    .unwrap();
    let overlay = tree.children(mount.root())[0];
    let old = tree.children(overlay)[0];
    assert!(store.set(visible, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(store.set(rows, vec![UiValue::from("B")].into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(overlay), &[old]);
    assert!(store.set(visible, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.kind(old).is_none());
    assert_eq!(
        tree.kind(tree.children(overlay)[0]),
        Some(&NodeKind::Text("B".into()))
    );
    assert!(!tree.pseudo_state(overlay).contains(PseudoState::EXITING));
}

#[test]
fn plain_open_on_an_external_modal_is_not_presence() {
    use fret_data::{
        patch::{CustomTagSpec, mount_blueprint_with_tags},
        schema::{PropSpec, PropType},
    };
    const TAG: CustomTagSpec = CustomTagSpec::new("external", &[])
        .with_properties(&[PropSpec::new("open", PropType::Bool)]);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let open = store.path("open");
    assert!(store.set(open, true.into()));
    let mut mount = mount_blueprint_with_tags(
        &mut tree,
        &mut store,
        parse_blueprint(
            r#"@fret(1)
template Main { external { layer: "modal"; open: open } }"#,
        )
        .unwrap(),
        "Main",
        None,
        &[TAG],
    )
    .unwrap();
    let node = tree.children(mount.root())[0];
    assert!(store.set(open, false.into()));
    mount
        .flush_with_presence(&mut tree, &mut store, |_, _, _, _| {
            panic!("plain open is not a presence port")
        })
        .unwrap();
    assert_eq!(tree.layer_surface(node), Some(mount.root()));
    assert_eq!(mount.presence_value(&store, node), None);
}

#[test]
fn null_presence_is_rejected_at_mount_and_flush() {
    use fret_data::patch::mount_blueprint_with_tags;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let visible = store.path("visible");
    let default = store.path("default_visible");
    assert!(store.set(default, true.into()));
    let program = || {
        parse_blueprint(
            r#"
@fret(1)

template Main {
    overlay {
        layer: "modal"
        visible: visible
        default-visible: default_visible
    }
}
"#,
        )
        .unwrap()
    };
    let _ = store.set(visible, UiValue::Null);
    assert!(
        mount_blueprint_with_tags(
            &mut tree,
            &mut store,
            program(),
            "Main",
            None,
            &[VISIBLE_OVERLAY]
        )
        .is_err()
    );
    assert!(store.set(visible, true.into()));
    let mut mount = mount_blueprint_with_tags(
        &mut tree,
        &mut store,
        program(),
        "Main",
        None,
        &[VISIBLE_OVERLAY],
    )
    .unwrap();
    let node = tree.children(mount.root())[0];
    let epoch = tree.transition_epoch(node);
    assert!(store.set(default, UiValue::Null));
    assert!(mount.flush(&mut tree, &mut store).is_err());
    assert_eq!(tree.layer_surface(node), Some(mount.root()));
    assert_eq!(tree.transition_epoch(node), epoch);
    assert!(store.set(default, true.into()));
    assert!(store.set(visible, UiValue::Null));
    assert!(mount.flush(&mut tree, &mut store).is_err());
    assert_eq!(tree.layer_surface(node), Some(mount.root()));
    assert_eq!(tree.transition_epoch(node), epoch);
}
