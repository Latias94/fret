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
        style ".pulse" { animation pulse "1s" linear iterations=infinite; transition opacity "200ms" linear; }
        style ".essential" { animation pulse "1s" linear iterations=infinite essential=#true; }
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
        "animation pulse \"1s\" linear iterations=infinite;",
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

#[test]
fn delayed_keyframes_apply_all_fill_modes_and_yield_to_binding_updates() {
    let source = r##"
        tokens { tint "#ff0000"; }
        keyframes pulse {
            at 0 { opacity 0.2; bg "#ff000000"; origin-x 0.25; }
            at 1 { opacity 0.8; bg $tint; origin-x 1; }
        }
        style ".none" { animation pulse "1s" delay="250ms" iterations=2 direction=alternate; }
        style ".forwards" { animation pulse "1s" delay="250ms" iterations=2 direction=alternate fill=forwards; }
        style ".backwards" { animation pulse "1s" delay="250ms" iterations=2 direction=alternate fill=backwards; }
        style ".both" { animation pulse "1s" delay="250ms" iterations=2 direction=alternate fill=both; }
        template Main {
            box class=none opacity="{base}"
            box class=forwards opacity="{base}"
            box class=backwards opacity="{base}"
            box class=both opacity="{base}"
        }
    "##;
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

    let source = r##"
        state visible #true
        keyframes leave { at 0 { opacity 0.8; }; at 1 { opacity 0; }; }
        style ".leave" { exit leave "1s"; }
        template Main {
            if "{visible}" { button "If" id=branch class=leave opacity=0.8 on-animation-end="ended"; }
            for item=row in="{rows}" key=id {
                button "Row" class=leave opacity=0.8 on-animation-end="ended"
            }
        }
    "##;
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
        assert_eq!(tree.style(id).unwrap().opacity, 0.8);
    }
    let _ = tree.tick_animations(1.0);
    assert!(store.drain_actions(&mut tree).is_empty());

    assert!(store.set(visible, false.into()));
    assert!(store.set(rows, empty_rows));
    mounted.flush(&mut tree, &mut store).unwrap();
    let _ = tree.tick_animations(1.0);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.children(mounted.root()).is_empty());
    assert!(tree.kind(branch).is_none());
    let mut ended = store
        .drain_actions(&mut tree)
        .into_iter()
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
        keyframes leave { at 0 { opacity 1; }; at 1 { opacity 0; }; }
        style ".row" { exit leave "1s"; }
        template Main {
            for item=row in="{rows}" key=id {
                box class=row { text "{row.label}"; }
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

    let source = r##"
        state open #false
        keyframes leave { at 0 { opacity 0.8; }; at 1 { opacity 0; }; }
        style ".modal" { exit leave "1s"; }
        template Main {
            button "Open" id=trigger width=80 height=20
            box id=dialog class=modal layer=modal anchor="#trigger" placement=below-start bind:open="{open}" opacity=0.8 width=80 height=40 {
                button "OK" width=40 height=20
            }
        }
    "##;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount(source, &mut tree, &mut store);
    let root = mounted.root();
    let [trigger, dialog]: [_; 2] = tree.children(root).try_into().unwrap();
    let accept = tree.children(dialog)[0];
    let open = store
        .find_path(&mounted.namespace().qualify("open"))
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 120.0])));
    tree.set_focus(Some(trigger));
    for elapsed in [0.5, 1.0] {
        assert!(store.set(open, true.into()));
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.focused(), Some(accept));
        assert_eq!(tree.style(dialog).unwrap().opacity, 0.8);

        assert!(store.set(open, false.into()));
        mounted.flush(&mut tree, &mut store).unwrap();
        assert!(tree.pseudo_state(dialog).contains(PseudoState::EXITING));
        assert_eq!(tree.focused(), Some(trigger));
        let _ = tree.tick_animations(elapsed);
        assert_eq!(tree.layer_surface(dialog), (elapsed < 1.0).then_some(root));
    }
    assert!(store.set(open, true.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        mounted.active_prop(&store, dialog, "open"),
        Some(true.into())
    );
    assert_eq!(tree.layer_surface(dialog), Some(root));
    assert_eq!(tree.focused(), Some(accept));
    assert_eq!(tree.style(dialog).unwrap().opacity, 0.8);
    assert!(!tree.pseudo_state(dialog).contains(PseudoState::EXITING));
}

#[test]
fn layout_transition_moves_visual_geometry_without_running_layout_again() {
    use fret_core::{
        UiAction,
        layout::{LayoutPass, ViewportMetrics},
    };

    let source = r##"
        style ".animated" { layout-transition "1s" linear; }
        template Main {
            box flex-direction=row width=200 height=20 {
                box width="{offset}" height=20
                box class=animated width=20 height=20 on-transition-end="settled"
            }
        }
    "##;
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
        matches!(store.drain_actions(&mut tree).as_slice(), [UiAction::Trigger { source, action, .. }]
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
