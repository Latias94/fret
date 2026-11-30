use fret_core::{
    ActiveInputDevice, DirtyFlags, InputEvent, NodeKind, PointerButton, PointerId, PseudoState,
    UiTree,
    input::{CueTrigger, HapticKind},
};
use fret_data::{
    DataStore, MountId, PathOrigin, UiValue, parse_blueprint,
    patch::{MountedBlueprint, mount_blueprint, patch_blueprint},
    store::FlushStats,
};
use fret_render::Rect;

fn mount(source: &str, tree: &mut UiTree, store: &mut DataStore) -> MountedBlueprint {
    mount_blueprint(tree, store, parse_blueprint(source).unwrap(), "Main", None).unwrap()
}

#[test]
fn tree_tokens_are_mirrored_before_expansion_and_binding_flush() {
    let source = r#"
        computed pad "ui.input.device == 'gamepad'"
        state saved "{$env.reduced-motion}"
        template Main {
            text id=prompt "{ui.input.device}"
            if "{pad}" { text id=hint "Press A"; }
            text id=motion "{$env.reduced-motion}"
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
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        Some(MountId("hud".into())),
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
    for path in ["ui.input.device", "$env.reduced-motion"] {
        assert_eq!(
            store.origin(store.find_path(path).unwrap()),
            Some(PathOrigin::Token)
        );
    }

    let _ = tree.dispatch(
        root,
        confirm(ActiveInputDevice::Keyboard),
        Default::default(),
    );
    tree.set_reduced_motion(false);
    let rejected = source.replace("{pad}", "{ui.input.device}");
    assert!(
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mounted,
            parse_blueprint(&rejected).unwrap()
        )
        .is_err()
    );
    let device = store.find_path("ui.input.device").unwrap();
    assert_eq!(store.get(device).and_then(UiValue::as_str), Some("gamepad"));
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
        style button {
            cue-hover "audio/hover.ogg"
            cue-focus "audio/focus.ogg" haptic=medium
            cue-click "audio/style.ogg"
            cue-disabled "audio/disabled.ogg" haptic=heavy
        }
        template Main {
            button id=target label="Target" cue-click="@kit/audio/click.ogg" haptic=light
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
        .map(|cue| (cue.source, cue.trigger, cue.cue.0.as_str(), cue.haptic))
        .collect();
    assert_eq!(
        contents,
        [
            (
                target,
                CueTrigger::Hover,
                "audio/hover.ogg",
                HapticKind::None
            ),
            (
                target,
                CueTrigger::Focus,
                "audio/focus.ogg",
                HapticKind::Medium
            ),
            (
                target,
                CueTrigger::Click,
                "@kit/audio/click.ogg",
                HapticKind::Light
            ),
            (
                target,
                CueTrigger::Disabled,
                "audio/disabled.ogg",
                HapticKind::Heavy
            ),
        ]
    );
    assert!(store.drain_actions(&mut tree).is_empty());

    tree.set_pseudo_state(target, PseudoState::DISABLED, false);
    let clear = source.replace(
        r#"cue-click="@kit/audio/click.ogg" haptic=light"#,
        "cue-click=#null",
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
        style box {
            transition translate-x (ms)200 linear
            transition translate-y "0.2s" linear
            transition opacity duration="200ms" curve=linear
        }
        style "box:hover" { translate-x 20; translate-y 40; opacity 0; }
        template Main { box id=target; }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(source, &mut tree, &mut store);
    let target = tree.children(mounted.root())[0];
    tree.set_pseudo_state(target, PseudoState::HOVERED, true);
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
    tree.set_pseudo_state(target, PseudoState::HOVERED, false);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.transform(target).is_none());
    assert!(tree.tick_animations(0.05));
    assert_eq!(tree.style(target).unwrap().opacity, 0.5);
    let _ = tree.tick_animations(0.05);
    assert_eq!(tree.style(target).unwrap().opacity, 1.0);
}

#[test]
fn a_store_flush_starts_a_transition_after_an_idle_tick() {
    let source = r#"
        style box { transition opacity "200ms" linear; }
        template Main { box opacity="{alpha}"; }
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
fn keyframes_stay_at_their_playhead_through_reload_and_can_be_removed() {
    let source = r#"
        style ".pulse" { animation pulse "1s" linear loop=#true; transition opacity "200ms" linear; }
        style ".essential" { animation pulse "1s" linear loop=#true essential=#true; }
        keyframes pulse { at 1.0 { opacity 1; translate-x "20px"; }; at 0.0 { opacity 0; translate-x 0; }; }
        template Main { box id=regular class=pulse opacity="{underlying}"; box id=essential class=essential; }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let base = store.key::<f64>("underlying");
    let _ = store.set_typed(base, 0.75);
    let mut mounted = mount(source, &mut tree, &mut store);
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
    let modified = source.replace("class=pulse", "class=pulse width=120");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&modified).unwrap(),
    )
    .unwrap();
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
        "animation pulse \"1s\" linear loop=#true;",
        "animation #null;",
    );
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&removed).unwrap(),
    )
    .unwrap();
    let _ = tree.tick_animations(0.101);
    assert_eq!(tree.style(regular).unwrap().opacity, 0.625);
    assert!(tree.transform(regular).is_none());
}

#[test]
fn invalid_motion_declarations_cannot_partially_patch_a_mount() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount("template Main { box id=stable; }", &mut tree, &mut store);
    let id = tree.children(mounted.root())[0];
    mounted.take_delta(&mut store);
    for (declaration, message) in [
        (
            r#"style box { transition width "180ms" linear; }"#,
            "unsupported motion property",
        ),
        (
            r#"style box { transition opacity "180ms" steps 0 end; }"#,
            "invalid motion curve",
        ),
        (
            r#"style box { animation missing (s)1; }"#,
            "unknown keyframes",
        ),
        (
            r#"keyframes pulse { at 1.1 { opacity 0; }; }"#,
            "offset in 0..=1",
        ),
        (
            r#"style box { cue-focus "audio/focus.ogg" haptic=strong; }"#,
            "light, medium, or heavy",
        ),
    ] {
        let source =
            format!("{declaration}\nstate discarded 1\ntemplate Main {{ box id=replacement; }}");
        let error = patch_blueprint(
            &mut tree,
            &mut store,
            &mut mounted,
            parse_blueprint(&source).unwrap(),
        )
        .unwrap_err();
        assert!(error.message.contains(message), "{error}");
        assert!(error.span.len > 0);
        assert_eq!(tree.children(mounted.root()), &[id]);
        assert!(store.find_path("discarded").is_none());
        assert_eq!(mounted.take_delta(&mut store), Default::default());
    }
    assert!(parse_blueprint("style box { transition opacity 180; }").is_err());
}

#[test]
fn authored_null_cue_clears_a_runtime_cue_on_a_retained_button() {
    use fret_core::input::{CueId, CueSpec};

    let mut tree = UiTree::new();
    tree.set_cue_capacity(128);
    let mut store = DataStore::new();
    let mut mounted = mount(
        r#"template Main { button id=field "Open"; }"#,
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
        }),
    );
    let confirm = InputEvent::Confirm {
        seat: fret_core::SeatId::PRIMARY,
        device: ActiveInputDevice::Keyboard,
    };
    let _ = tree.dispatch(root, confirm.clone(), Default::default());
    assert_eq!(tree.drain_cues().len(), 1);
    let replacement = r#"template Main { button id=field "Open" cue-click=#null; }"#;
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
