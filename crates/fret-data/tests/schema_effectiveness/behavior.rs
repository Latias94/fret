use fret_core::{
    ActiveInputDevice, ContextLookup, InputEvent, KeyCode, KeyStroke, NodeKind, PseudoState,
    SeatId, UiAction,
    input::{CueTrigger, HapticKind},
    layout::Length,
    semantics::{
        AriaCurrent, LiveRegion, Orientation, SemanticsActions, SemanticsFlags, SemanticsRole,
        SortDirection,
    },
};
use fret_data::{
    DataStore, UiValue, parse_blueprint,
    patch::{MountDelta, MountOptions, TagSpec},
};
use fret_render::Color;

use super::super::{Coverage, Fixture};

pub(crate) fn check(coverage: &mut Coverage) {
    structure_and_cascade(coverage);
    semantics(coverage);
    input_state(coverage);
    commands_and_cues(coverage);
    asset_properties(coverage);
    controller_ports(coverage);
    motion(coverage);
}

fn structure_and_cascade(coverage: &mut Coverage) {
    coverage.general(&["id", "key", "class", "part", "when", "theme"]);
    coverage.pattern("class:*", "box", "class:wide");
    let mut scene = Fixture::new(
        r#"
@fret(1)

@tokens {
    ink: #000000
}
theme accent {
    @tokens {
        ink: #ff0000
    }
}
style (.static) {
    width: 19px
}
style (.wide) {
    width: 31px
}
template Main {
    box &identified @part(face) @theme(apply: "accent") {
        key: "identified"
        class: "static"
        background: $(ink)
    }
    box &keyed @class(wide, show) {
        key: "keyed"
    }
    if (show == true) {
        box &conditional { key: "conditional" }
    }
}
    "#,
    );
    let [identified, keyed] = scene.tree.children(scene.root()) else {
        panic!("expected two nodes before when=true")
    };
    assert_eq!(scene.find("identified"), *identified, "id");
    assert_eq!(scene.find("keyed"), *keyed, "key");
    let style = scene.tree.style(*identified).unwrap();
    assert_eq!(style.width, Length::Px(19.0), "class");
    assert_eq!(scene.mount.part(*identified), Some("face"), "part");
    assert_eq!(style.background, Color::from_srgb8(255, 0, 0, 255), "theme");
    let keyed = *keyed;
    assert_eq!(scene.tree.style(keyed).unwrap().width, Length::Auto);
    scene.set("show", true);
    assert_eq!(
        scene.tree.style(keyed).unwrap().width,
        Length::Px(31.0),
        "class:wide"
    );
    assert_eq!(scene.tree.children(scene.root()).len(), 3, "when");
    let conditional = scene.find("conditional");
    scene.set("show", false);
    assert!(scene.tree.kind(conditional).is_none(), "when");

    coverage.general(&["label", "value", "fallback"]);
    let mut scene = Fixture::new(
        r#"
        @fret(1)

        template Main {
            button {
                label: "Caption"
            }
            text {
                value: "Content"
            }
            text {
                value: t("untranslated")
                fallback: "Offline"
            }
            text {
                text: "Alias"
            }
            for entry in (rows) key (entry.self) {
                text {
                    value: entry
                }
            }
        }
    "#,
    );
    scene.set("rows", UiValue::List([UiValue::I64(7)].into()));
    let nodes = scene.tree.children(scene.root());
    assert_eq!(nodes.len(), 5);
    for (&node, expected) in nodes
        .iter()
        .zip(["Caption", "Content", "Offline", "Alias", "7"])
    {
        assert_eq!(
            scene.tree.kind(node),
            Some(&NodeKind::Text(expected.into()))
        );
    }
}

fn semantics(coverage: &mut Coverage) {
    let styled = |name, value| {
        coverage.general(&[name]);
        Fixture::styled("text_input", "", name, value)
    };
    observe_fields!(styled, |scene: &Fixture| scene.tree.semantic_node(scene.node()).unwrap();
        "role": r#""status""# => role = SemanticsRole::Status;
        "aria-label": r#""Name""# => label = Some("Name".into());
        "aria-live": r#""assertive""# => live = Some(LiveRegion::Assertive);
        "aria-orientation": r#""vertical""# => orientation = Some(Orientation::Vertical);
        "test-id": r#""entry""# => test_id = Some("entry".into());
        "placeholder": r#""Hint""# => placeholder = Some("Hint".into());
    );
    coverage.general(&[
        "aria-valuenow",
        "aria-invalid",
        "aria-expanded",
        "secret",
        "labelled-by",
        "described-by",
        "aria-valuetext",
        "aria-errormessage",
        "aria-required",
        "aria-busy",
        "aria-sort",
        "aria-keyshortcuts",
        "aria-current",
    ]);
    let scene = Fixture::new(
        r##"
        @fret(1)

        style (text_input) {
            aria-valuenow: 47
            aria-valuetext: "Nearly half"
            aria-invalid: true
            aria-expanded: true
            aria-required: true
            aria-busy: true
            aria-sort: "descending"
            aria-keyshortcuts: "Control+E"
            aria-current: true
            aria-errormessage: "#hint"
            labelled-by: "#caption"
            described-by: "#hint"
        }
        style (.private) {
            secret: true
        }
        template Main {
            text_input &field { key: "field" }
            text &caption {
                key: "caption"
                value: "Caption"
            }
            text &hint {
                key: "hint"
                value: "Hint"
            }
            text_input &private {
                key: "private"
                class: "private"
                value: "hidden"
            }
        }
    "##,
    );
    let semantics = scene.tree.semantic_node(scene.find("field")).unwrap();
    assert_eq!(semantics.numeric.unwrap().value, 47.0, "aria-valuenow");
    assert!(
        semantics.flags.contains(SemanticsFlags::INVALID),
        "aria-invalid"
    );
    assert!(
        semantics.flags.contains(SemanticsFlags::EXPANDED),
        "aria-expanded"
    );
    assert_eq!(
        semantics.labelled_by,
        Some(scene.find("caption")),
        "labelled-by"
    );
    assert_eq!(
        semantics.described_by,
        Some(scene.find("hint")),
        "described-by"
    );
    let properties = semantics.properties.unwrap();
    assert_eq!(properties.valuetext.as_deref(), Some("Nearly half"));
    assert_eq!(properties.error_message, Some(scene.find("hint")));
    assert_eq!(properties.required, Some(true));
    assert_eq!(properties.busy, Some(true));
    assert_eq!(properties.sort_direction, Some(SortDirection::Descending));
    assert_eq!(properties.keyshortcuts.as_deref(), Some("Control+E"));
    assert_eq!(properties.current, Some(AriaCurrent::True));
    let private = scene.tree.semantic_node(scene.find("private")).unwrap();
    assert!(private.flags.contains(SemanticsFlags::SECRET), "secret");
    assert_eq!(private.value, None);
    let private_properties = private.properties.unwrap();
    assert_eq!(private_properties.required, Some(true));
    assert_eq!(private_properties.error_message, Some(scene.find("hint")));
    assert_eq!(private_properties.valuetext, None);
    assert_eq!(private_properties.busy, None);
    assert_eq!(private_properties.sort_direction, None);
    assert_eq!(private_properties.keyshortcuts, None);
    assert_eq!(private_properties.current, None);

    coverage.general(&["aria-hidden"]);
    let mut scene = Fixture::new(
        r#"@fret(1)
style (button) { aria-hidden: true } template Main { button &entry { key: "entry" } }"#,
    );
    let button = scene.node();
    let root = scene.root();
    let hidden = scene.tree.semantic_node(button).unwrap();
    assert!(hidden.flags.contains(SemanticsFlags::HIDDEN));
    assert!(!scene.tree.eligibility(button).is_a11y_projected());
    assert!(!scene.tree.set_focus_in(root, button));
    fret_data::patch::patch_blueprint(
        &mut scene.tree,
        &mut scene.store,
        &mut scene.mount,
        parse_blueprint(
            r#"
@fret(1)

style (button) {
    aria-hidden: true
}
template Main {
    button &entry {
        key: "entry"
        aria-hidden: false
    }
}
"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(scene.find("entry"), button);
    assert!(
        !scene
            .tree
            .semantic_flags(button)
            .contains(SemanticsFlags::HIDDEN)
    );
    assert!(scene.tree.eligibility(button).is_a11y_projected());
    assert!(scene.tree.set_focus_in(root, button));
}

fn input_state(coverage: &mut Coverage) {
    for (name, state) in [
        ("disabled", PseudoState::DISABLED),
        ("checked", PseudoState::CHECKED),
        ("selected", PseudoState::SELECTED),
        ("read-only", PseudoState::READ_ONLY),
    ] {
        coverage.general(&[name]);
        let scene = Fixture::styled("text_input", "", name, "true");
        assert!(
            scene.tree.pseudo_state(scene.node()).contains(state),
            "{name}"
        );
    }

    coverage.general(&["commit"]);
    let mut scene = Fixture::new(
        r#"@fret(1)
template Main { text_input { value <=> draft using enter } }"#,
    );
    scene.set("draft", "First");
    assert!(scene.tree.set_focus_in(scene.root(), scene.node()));
    let _ = scene.dispatch(InputEvent::TextCommit("!".into()));
    assert!(
        scene
            .store
            .publish_frame(&mut scene.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    let _ = scene.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
        repeat: false,
    });
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let path = scene.store.find_path("draft").unwrap();
    assert!(
        matches!(actions.as_slice(), [UiAction::SetPath { path: target, .. }] if *target == path),
        "commit"
    );

    coverage.general(&["tooltip"]);
    let mut scene = Fixture::new(
        r#"
@fret(1)

template Main {
    button {
        value: "Info"
        tooltip: "More details"
        width: 40px
        height: 20px
    }
}
"#,
    );
    scene.layout();
    assert!(scene.tree.run_semantic_navigation(
        scene.root(),
        scene.node(),
        SemanticsActions::SHOW_TOOLTIP,
        None
    ));
    let tooltip = scene.tree.surface_layers(scene.root()).next().unwrap();
    assert_eq!(
        scene.tree.kind(tooltip.root),
        Some(&NodeKind::Text("More details".into()))
    );
}

fn commands_and_cues(coverage: &mut Coverage) {
    coverage.general(&["key-context", "arg"]);
    coverage.pattern("context-slot:*", "button", "context-slot:document");
    coverage.pattern("on-*", "button", "on-click");
    coverage.pattern("cue-*", "button", "cue-click");
    let mut scene = Fixture::new(
        r#"
        @fret(1)

        action save(Value) = "save"
        style (button) {
            @cue(click, "sound/confirm.ogg", haptic: "light", param: 0.5)
        }
        template Main {
            button {
                value: "Save"
                key-context: "Editor"
                command-context { document: 42 }
                on click => emit save("ready")
            }
        }
    "#,
    );
    let button = scene.node();
    scene.tree.set_cue_capacity(8);
    assert!(scene.tree.set_focus_in(scene.root(), button));
    let context = scene
        .tree
        .capture_command_context(scene.root(), SeatId::PRIMARY, None)
        .unwrap();
    assert_eq!(
        context
            .tags()
            .iter()
            .map(|tag| tag.0.as_str())
            .collect::<Vec<_>>(),
        ["Editor"],
        "key-context"
    );
    assert_eq!(
        context.slot("document"),
        ContextLookup::Found(&UiValue::I64(42)),
        "context-slot:document"
    );
    assert!(
        scene
            .dispatch(InputEvent::Confirm {
                seat: SeatId::PRIMARY,
                device: ActiveInputDevice::Gamepad
            })
            .consumed
    );
    assert_trigger(&mut scene, "save", Some("ready"));
    let cues: Vec<_> = scene.tree.drain_cues().collect();
    let [cue] = cues.as_slice() else {
        panic!("expected one cue, got {cues:?}")
    };
    assert_eq!(
        (
            cue.source,
            cue.trigger,
            cue.cue.0.as_str(),
            cue.haptic,
            cue.param
        ),
        (
            button,
            CueTrigger::Click,
            "sound/confirm.ogg",
            HapticKind::Light,
            Some(0.5)
        )
    );
}

fn assert_trigger(scene: &mut Fixture, name: &str, argument: Option<&str>) {
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, payload, .. }]
        if scene.store.action_interner().resolve(*action) == Some(name)
            && payload.as_ref().and_then(UiValue::as_str) == argument),
        "expected {name} with {argument:?}, got {actions:?}"
    );
}

fn asset_properties(coverage: &mut Coverage) {
    for name in ["font", "image"] {
        coverage.general(&[name]);
        let source = format!(
            r#"@fret(1)
template Main {{ box {{ {name}: "assets/probe.bin"; }} }}"#
        );
        let manifest = parse_blueprint(&source)
            .unwrap()
            .extract_manifest()
            .unwrap();
        let [entry] = manifest.assets.as_slice() else {
            panic!("{name} should produce one asset dependency")
        };
        assert_eq!(entry.name, "assets/probe.bin", "{name}");
    }
    for (name, consumer, replacement) in [
        ("src", "sprite", "`texture`"),
        ("font-src", "text", "`font-family`"),
    ] {
        coverage.general(&[name]);
        for tag in ["box", consumer] {
            let source = format!(
                r#"@fret(1)
template Main {{ {tag} {{ {name}: "assets/probe.bin"; }} }}"#
            );
            let error = parse_blueprint(&source)
                .unwrap()
                .compile(&[])
                .expect_err(&source);
            assert!(error.message.contains(&format!("`{name}`")), "{error}");
            assert!(error.message.contains(replacement), "{error}");
        }
    }
}

fn controller_ports(coverage: &mut Coverage) {
    for (name, first, second) in [
        ("item-key", UiValue::from("alpha"), UiValue::from("beta")),
        ("closable", false.into(), true.into()),
        ("dirty", false.into(), true.into()),
        ("expanded", false.into(), true.into()),
    ] {
        coverage.general(&[name]);
        let mut store = DataStore::new();
        let input = store.path("input");
        assert!(store.set(input, first.clone()));
        let mut scene = Fixture::mount(
            &format!("@fret(1)\ntemplate Main {{ probe {{ {name}: input; }} }}"),
            store,
            &[TagSpec::new("probe", &[])],
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        );
        let node = scene.node();
        assert_eq!(scene.mount.tag(node), Some("probe"));
        assert_eq!(
            scene.mount.active_prop(&scene.store, node, name),
            Some(first),
            "{name}"
        );
        assert_eq!(
            scene.mount.take_delta(&mut scene.store).spawned,
            [node],
            "{name}"
        );
        scene.set("input", second.clone());
        assert_eq!(
            scene.mount.take_delta(&mut scene.store),
            MountDelta {
                props_changed: vec![node],
                ..Default::default()
            },
            "{name}"
        );
        assert_eq!(
            scene.mount.active_prop(&scene.store, node, name),
            Some(second),
            "{name}"
        );
    }
}

fn motion(coverage: &mut Coverage) {
    coverage.general(&["animation-delay", "layout-transition"]);
    let mut scene = Fixture::new(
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
        style (.immediate) {
            @animation(track: "fade", frames: "fade", duration: 1000.0ms, curve: "linear", fill: "both")
        }
        style (.delayed) {
            @animation(track: "fade", frames: "fade", duration: 1000.0ms, curve: "linear", delay: 500.0ms, fill: "both")
        }
        style (.staggered) {
            @animation(track: "fade", frames: "fade", duration: 1000.0ms, curve: "linear", fill: "both")
            animation-delay: 250.0
        }
        template Main {
            box {
                class: "immediate"
            }
            box {
                class: "delayed"
            }
            box {
                class: "staggered"
            }
        }
    "#,
    );
    assert!(scene.tree.tick_animations(0.5));
    let opacity: Vec<_> = scene
        .tree
        .children(scene.root())
        .iter()
        .map(|&id| scene.tree.style(id).unwrap().opacity)
        .collect();
    assert_eq!(
        opacity,
        [0.5, 0.0, 0.25],
        "duration, delay and animation-delay"
    );

    let mut scene = Fixture::new(
        r#"
        @fret(1)

        style (.moving) {
            layout-transition: 1000ms
        }
        template Main {
            box {
                width: 200px
                height: 20px
                box {
                    width: offset
                    height: 20px
                }
                box &child {
                    key: "child"
                    class: "moving"
                    width: 20px
                    height: 20px
                }
            }
        }
    "#,
    );
    let child = scene.find("child");
    scene.set("offset", 20_i64);
    scene.layout();
    assert_eq!(scene.tree.visual_bounds(child).unwrap().x, 20.0);
    scene.set("offset", 60_i64);
    scene.layout();
    assert_eq!(scene.tree.bounds(child).unwrap().x, 60.0);
    assert!(scene.tree.tick_animations(0.5));
    assert_eq!(
        scene.tree.visual_bounds(child).unwrap().x,
        40.0,
        "layout-transition"
    );
}
