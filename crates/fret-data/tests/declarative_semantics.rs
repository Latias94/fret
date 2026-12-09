use fret_core::{
    InputEvent, KeyCode, KeyStroke, NodeId, NodeKind, PseudoState, UiTree,
    semantics::{
        AriaCurrent, LiveRegion, SemanticsActions, SemanticsFlags, SemanticsNode, SemanticsRole,
    },
};
use fret_data::{
    DataStore, PathPrivacy, UiValue,
    blueprint::{parse_blueprint, parse_blueprint_with_file_id},
    patch::{CustomTagSpec, MountOptions, MountedBlueprint, mount_blueprint, patch_blueprint},
};
use fret_render::MaterialId;
use smol_str::SmolStr;

fn mount(source: &str, tree: &mut UiTree, store: &mut DataStore) -> MountedBlueprint {
    mount_blueprint(tree, store, parse_blueprint(source).unwrap(), "Main", None).unwrap()
}

fn children<const N: usize>(tree: &UiTree, parent: NodeId) -> [NodeId; N] {
    tree.children(parent).try_into().unwrap()
}

#[test]
fn aria_hidden_clears_focus_and_reveals_the_same_subtree_on_false_or_removal() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let hidden = store.key::<bool>("hidden");
    let label = store.key::<i64>("count");
    assert!(store.set_typed(hidden, false));
    assert!(store.set_typed(label, 1));
    let source = r#"
        @fret(1)

        template Main {
            box &group {
                aria-hidden: hidden
                button &child {
                    aria-label: f"Count {count}"
                }
            }
        }
    "#;
    let mut mounted = mount(source, &mut tree, &mut store);
    let root = mounted.root();
    let [group] = children(&tree, root);
    let [button] = children(&tree, group);
    for next in [true, false, true] {
        if next {
            assert!(tree.set_focus_in(root, button));
        } else {
            assert!(store.set_typed(label, 2));
        }
        assert!(store.set_typed(hidden, next));
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            tree.semantic_flags(group).contains(SemanticsFlags::HIDDEN),
            next
        );
        assert_eq!(
            tree.semantic_flags(button).contains(SemanticsFlags::HIDDEN),
            next
        );
        assert_eq!(tree.set_focus_in(root, button), !next);
        if next {
            assert_eq!(tree.focused(), None);
            assert!(tree.semantic_node(button).unwrap().actions.is_empty());
        } else {
            let semantics = tree.semantic_node(button).unwrap();
            assert!(semantics.actions.contains(SemanticsActions::FOCUS));
            assert_eq!(semantics.label.as_deref(), Some("Count 2"));
        }
    }

    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&source.replace("aria-hidden: hidden", "")).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(group), [button]);
    assert!(!tree.semantic_flags(button).contains(SemanticsFlags::HIDDEN));
    assert!(tree.set_focus_in(root, button));
}

#[test]
fn aria_hidden_and_host_semantics_hide_independently() {
    for reveal in ["aria-hidden: false", ""] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let source =
            |property| format!("@fret(1)\ntemplate Main {{ button &target {{ {property} }} }}");
        let hidden = source("aria-hidden: true");
        let mut mounted = mount(&hidden, &mut tree, &mut store);
        let root = mounted.root();
        let [button] = children(&tree, root);
        let set_host = |tree: &mut UiTree, hidden| {
            let semantics = SemanticsNode::new(SemanticsRole::Button).with(|node| {
                node.label = Some("Host label".into());
                node.flags.set(SemanticsFlags::HIDDEN, hidden);
            });
            tree.node_mut(button)
                .unwrap()
                .set_semantics(Some(semantics))
                .unwrap();
        };
        let assert_hidden = |tree: &mut UiTree, hidden: bool| {
            assert_eq!(
                tree.semantic_flags(button).contains(SemanticsFlags::HIDDEN),
                hidden
            );
            assert_eq!(tree.eligibility(button).is_a11y_projected(), !hidden);
            assert_eq!(tree.set_focus_in(root, button), !hidden);
        };
        let reload = |tree: &mut UiTree,
                      store: &mut DataStore,
                      mounted: &mut MountedBlueprint,
                      source: &str| {
            patch_blueprint(tree, store, mounted, parse_blueprint(source).unwrap()).unwrap();
            assert_eq!(tree.children(root), [button]);
        };
        let revealed = source(reveal);

        set_host(&mut tree, false);
        assert_hidden(&mut tree, true);
        reload(&mut tree, &mut store, &mut mounted, &revealed);
        assert_hidden(&mut tree, false);

        reload(&mut tree, &mut store, &mut mounted, &hidden);
        assert_eq!(tree.focused(), None);
        set_host(&mut tree, true);
        reload(&mut tree, &mut store, &mut mounted, &revealed);
        assert!(
            tree.authored_semantics(button)
                .unwrap()
                .flags
                .contains(SemanticsFlags::HIDDEN)
        );
        assert_hidden(&mut tree, true);
        set_host(&mut tree, false);
        assert_hidden(&mut tree, false);
    }
}

#[test]
fn aria_hidden_selector_recovers_when_disabled_binding_clears() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let disabled = store.key::<bool>("disabled");
    assert!(store.set_typed(disabled, false));
    let mut mounted = mount(
        r#"
        @fret(1)

        @style-facts { mode: String }
        style (button:disabled) {
            aria-hidden: true
        }
        style (button[mode="closed"]) {
            aria-hidden: true
        }
        template Main {
            button {
                disabled: disabled
            }
            button @fact(mode, disabled ? "closed" : "open")
        }
        "#,
        &mut tree,
        &mut store,
    );
    let root = mounted.root();
    let [button, matching_attr] = children(&tree, root);
    assert!(tree.set_focus_in(root, button));
    for hidden in [true, false] {
        assert!(store.set_typed(disabled, hidden));
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            tree.pseudo_state(button).contains(PseudoState::DISABLED),
            hidden
        );
        for node in [button, matching_attr] {
            assert_eq!(
                tree.semantic_flags(node).contains(SemanticsFlags::HIDDEN),
                hidden
            );
            assert_eq!(tree.set_focus_in(root, node), !hidden);
        }
    }
}

#[test]
fn enum_validation_agrees_between_static_analysis_and_mount() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    for (property, inline) in [
        ("role", true),
        ("cursor", true),
        ("role", false),
        ("cursor", false),
    ] {
        let source = if inline {
            format!("@fret(1)\ntemplate Main {{ button {{ {property}: true }} }}")
        } else {
            format!("@fret(1)\nstyle (button) {{ {property}: true }} template Main {{ button; }}")
        };
        let module = parse_blueprint(&source).unwrap().compile(&[]).unwrap();
        let errors = module.analyze().errors;
        assert_eq!(errors.len(), 1, "{source}");
        let error = module
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap_err();
        assert_eq!(error.span, errors[0].span, "{source}");
    }

    let source = r#"
        @fret(1)

        template Main {
            box
            box {
                role: null
                cursor: null
                aria-current: null
            }
            box {
                aria-current: true
            }
            box {
                aria-current: false
            }
        }
    "#;
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    assert!(module.analyze().errors.is_empty());
    let mounted = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let [plain, reset, current, previous] = children(&tree, mounted.root());
    let current_state = |id| {
        tree.semantic_node(id)
            .and_then(|node| node.properties?.current)
    };
    assert_eq!(
        tree.semantic_node(reset).unwrap().role,
        tree.semantic_node(plain).unwrap().role
    );
    assert_eq!(
        tree.style(reset).unwrap().cursor,
        tree.style(plain).unwrap().cursor
    );
    assert_eq!(current_state(reset), None);
    assert_eq!(current_state(current), Some(AriaCurrent::True));
    assert_eq!(current_state(previous), Some(AriaCurrent::False));
}

#[test]
fn authored_focus_modes_and_scope_links_survive_mount_and_patch() {
    use fret_core::{
        FocusMode,
        layout::{LayoutPass, ViewportMetrics},
    };

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let doc = |mode| {
        format!(
            r##"
@fret(1)

template Main {{
    button &opener {{
        focusable: true
        width: 30px
        height: 30px
    }}
    box &scope {{
        focus-scope: true
        trap-pointer: true
        return-focus: "#opener"
        button &disabled_focus {{
            focusable: false
        }}
        box &pointer_target {{
            focus-mode: {mode:?}
        }}
        box &spoken_target {{
            focus-mode: "accessibility"
        }}
        button &no_focus {{
            focus-mode: "none"
        }}
        box &keyboard_target {{
            focus-mode: "all"
        }}
    }}
}}
    "##
        )
    };
    let mut mounted = mount(&doc("click"), &mut tree, &mut store);
    let [opener, scope] = children(&tree, mounted.root());
    let nodes = children::<5>(&tree, scope);
    assert_eq!(tree.focus_mode(opener), FocusMode::All);
    assert_eq!(
        nodes.map(|id| tree.focus_mode(id)),
        [
            FocusMode::None,
            FocusMode::Click,
            FocusMode::Accessibility,
            FocusMode::None,
            FocusMode::All
        ]
    );
    let root = mounted.root();
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])));
    assert_eq!(tree.hit_test(root, [5.0, 5.0]), Some(opener));
    assert!(tree.set_focus_in(root, nodes[1]));
    assert!(tree.hit_test(root, [5.0, 5.0]).is_none());
    tree.set_focus_scope(scope, None);
    assert_eq!(tree.focused(), Some(opener));
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&doc("all")).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.focus_mode(nodes[1]), FocusMode::All);
}

#[test]
fn authored_focus_links_resolve_per_instance_and_trap_only_the_named_axis() {
    use fret_core::{
        ActiveInputDevice, NavDirection, SeatId, UiAction,
        layout::{LayoutPass, ViewportMetrics},
    };

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount(
        r##"
        @fret(1)

        template Group {
            param action: Value
            box &scope {
                focus-scope: true
                forward-focus: "#entry"
                nav-trap: "horizontal"
                flex-direction: "column"
                button &entry {
                    label: "Entry"
                    width: 60px
                    height: 22px
                    nav-right: "#destination"
                }
                button &destination {
                    label: "Destination"
                    width: 60px
                    height: 22px
                    nav-left: "block"
                    on click => emit (action)()
                }
            }
        }
        template Main {
            Group &first(action: "first.confirm")
            Group &second(action: "second.confirm")
            button &next_row {
                label: "Next row"
                position: "absolute"
                inset-top: 120px
                width: 60px
                height: 20px
            }
        }
    "##,
        &mut tree,
        &mut store,
    );
    let root = mounted.root();
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 160.0])));
    let [first, second, below] = children(&tree, root);
    let [first_entry, first_destination] = children(&tree, first);
    let [second_entry, second_destination] = children(&tree, second);
    let [one, two] = [SeatId(1), SeatId(2)];
    let device = ActiveInputDevice::Gamepad;
    let navigate = |tree: &mut UiTree, seat, direction| {
        tree.dispatch(
            root,
            InputEvent::Navigate {
                direction,
                device,
                seat,
            },
            Default::default(),
        )
        .consumed
    };

    assert!(tree.set_focus_for_seat(root, one, first));
    assert_eq!(tree.focused_for_seat(one), Some(first_entry));
    assert!(tree.set_focus_for_seat(root, two, second));
    assert_eq!(tree.focused_for_seat(two), Some(second_entry));
    assert!(navigate(&mut tree, one, NavDirection::Right));
    assert!(navigate(&mut tree, two, NavDirection::Right));
    assert_eq!(tree.focused_for_seat(one), Some(first_destination));
    assert_eq!(tree.focused_for_seat(two), Some(second_destination));
    assert!(navigate(&mut tree, two, NavDirection::Left));
    assert_eq!(tree.focused_for_seat(two), Some(second_destination));
    assert!(navigate(&mut tree, one, NavDirection::Right));
    assert_eq!(tree.focused_for_seat(one), Some(first_destination));
    for seat in [one, two] {
        assert!(
            tree.dispatch(
                root,
                InputEvent::Confirm { device, seat },
                Default::default()
            )
            .consumed
        );
    }
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let delivered: Vec<_> = actions
        .into_iter()
        .map(|action| match action {
            UiAction::Trigger {
                seat,
                source,
                action,
                surface,
                tx,
                ..
            } => (
                seat,
                source,
                store.action_interner().resolve(action).unwrap(),
                surface,
                tx,
            ),
            other => panic!("unexpected action {other:?}"),
        })
        .collect();
    let [first, second] = delivered[..] else {
        panic!("expected two actions");
    };
    assert_eq!(
        (first.0, first.1, first.2, first.3),
        (
            one,
            first_destination,
            "first.confirm",
            tree.surface_origin(root)
        )
    );
    assert_eq!(
        (second.0, second.1, second.2, second.3),
        (
            two,
            second_destination,
            "second.confirm",
            tree.surface_origin(root)
        )
    );
    assert_ne!(first.4, second.4);
    assert!(navigate(&mut tree, one, NavDirection::Down));
    assert_eq!(tree.focused_for_seat(one), Some(below));
    assert_eq!(tree.focused_for_seat(two), Some(second_destination));
}

#[test]
fn authored_context_layer_uses_the_trigger_point_and_modal_scrim_is_surface_sized() {
    use fret_core::{
        PointerButton, PointerId,
        behaviors::PlacementTarget,
        input::PointerPhase,
        layout::{LayoutPass, ViewportMetrics},
        paint::{PaintCache, extract_draw_list},
        text::TextLayoutCache,
    };
    use fret_render::{Color, DrawCmd, DrawList, Rect};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let show = store.key::<bool>("show_menu");
    let _ = store.set_typed(show, false);
    let mounted = mount(
        r#"
        @fret(1)

        action menu_open() = "menu.open"
        template Main {
            button &opener {
                label: "Context"
                width: 80px
                height: 24px
                on context_menu => emit menu_open()
            }
            box &menu @anchor-to(&opener) {
                key: "menu"
                layer: "menu"
                placement: "context-menu"
                open: show_menu
                width: 80px
                height: 32px
            }
            box &dialog {
                key: "dialog"
                layer: "modal"
                placement: "viewport-center"
                open: false
                width: 100px
                height: 60px
                scrim-color: #00000080
                backdrop-blur: 6
            }
        }
    "#,
        &mut tree,
        &mut store,
    );
    let root = mounted.root();
    let open_point = [37.0, 12.0];
    let layout =
        |tree: &mut UiTree| tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 180.0])));
    layout(&mut tree);
    let menu = tree.find_by_key(root, "menu").unwrap();
    let dialog = tree.find_by_key(root, "dialog").unwrap();
    let mouse = PointerId::Mouse;
    let secondary = PointerButton::Secondary;
    assert!(
        tree.dispatch(
            root,
            PointerPhase::Down(secondary).at(mouse, open_point),
            Default::default()
        )
        .consumed
    );
    assert_eq!(store.publish_frame(&mut tree, []).unwrap().actions.len(), 1);
    assert!(store.set_typed(show, true));
    let mut mounted = mounted;
    mounted.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree);
    assert_eq!(
        tree.layer_placement(menu).unwrap().target,
        PlacementTarget::Point(open_point)
    );
    assert_eq!(
        tree.visual_bounds(menu),
        Some(Rect::new(37.0, 12.0, 80.0, 32.0))
    );
    let source = r#"
        @fret(1)

        action menu_open() = "menu.open"
        template Main {
            button &opener {
                label: "Context"
                width: 80px
                height: 24px
                on context_menu => emit menu_open()
            }
            box &menu @anchor-to(&opener) {
                key: "menu"
                layer: "menu"
                placement: "context-menu"
                open: false
                width: 80px
                height: 32px
            }
            box &dialog {
                key: "dialog"
                layer: "modal"
                placement: "viewport-center"
                open: true
                width: 100px
                height: 60px
                scrim-color: #00000080
                backdrop-blur: 6
            }
        }
    "#;
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(source).unwrap(),
    )
    .unwrap();
    layout(&mut tree);
    assert_eq!(
        tree.visual_bounds(dialog),
        Some(Rect::new(70.0, 60.0, 100.0, 60.0))
    );
    let mut draw = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    let viewport = Rect::new(0.0, 0.0, 240.0, 180.0);
    assert_eq!(
        draw.commands()
            .iter()
            .filter(|op| matches!(op, DrawCmd::BackdropBlur { .. }))
            .count(),
        1
    );
    assert!(draw.commands().iter().any(
        |op| matches!(op, DrawCmd::BackdropBlur { bounds, radius: 6.0, .. } if *bounds == viewport)
    ));
    let tint = Color::from_srgb8(0, 0, 0, 128);
    assert!(draw.commands().iter().any(|op| matches!(op, DrawCmd::SdfQuad { bounds, fill, .. } if (*bounds, *fill) == (viewport, tint))));
}

#[test]
fn change_bound_editor_keeps_preedit_on_flush_and_retires_it_on_external_update() {
    let source = r#"
        @fret(1)
        template Main {
            text_input &editor { value <=> value using change }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let value = store.key::<SmolStr>("value");
    assert!(store.set_typed(value, "old".into()));
    let mut mounted = mount(source, &mut tree, &mut store);
    let root = mounted.root();
    let [editor] = children(&tree, root);
    tree.set_focus(Some(editor));
    assert!(tree.set_text_selection_utf16(editor, [0, 3]));
    assert!(
        tree.dispatch(
            root,
            InputEvent::ImePreedit {
                text: "界".into(),
                selection_utf16: None,
            },
            Default::default()
        )
        .consumed
    );
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(
        !tree
            .node_mut(editor)
            .unwrap()
            .apply_property("value", &UiValue::from("old"))
    );
    assert!(tree.marked_range_utf16(editor).is_some());
    assert_eq!(tree.text_edit(editor).unwrap().draft(), "界");

    assert!(store.set_typed(value, "new from host".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.text_edit(editor).unwrap().draft(), "new from host");
    assert_eq!(tree.marked_range_utf16(editor), None);
    assert!(
        !tree
            .dispatch(
                root,
                InputEvent::TextCommit("遅".into()),
                Default::default()
            )
            .consumed
    );
}

#[test]
fn authored_editor_hints_disclosure_and_live_regions_update_and_reset() {
    let source = r#"
        @fret(1)

        style (text_input) {
            placeholder: hint
        }
        template Main {
            text_input &editor {
                value <=> value using change
                secret: secret
                test-id: test_id
            }
            button &disclosure {
                aria-expanded: expanded
                test-id: "details"
            }
            text &status {
                aria-live: live
                value: "Saved"
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let hint = store.key::<SmolStr>("hint");
    let secret = store.key::<bool>("secret");
    let test_id = store.key::<SmolStr>("test_id");
    let expanded = store.key::<bool>("expanded");
    let live = store.key::<SmolStr>("live");
    let value = store.key::<SmolStr>("value");
    assert!(store.set_typed(hint, "Type a value".into()));
    assert!(store.set_typed(secret, false));
    assert!(store.set_typed(test_id, "field".into()));
    assert!(store.set_typed(expanded, false));
    assert!(store.set_typed(live, "polite".into()));
    assert!(store.set_typed(value, "initial".into()));
    let mut mounted = mount(source, &mut tree, &mut store);
    let [editor, disclosure, status] = children(&tree, mounted.root());
    let entry = tree.semantic_node(editor).unwrap();
    assert_eq!(entry.placeholder.as_deref(), Some("Type a value"));
    assert_eq!(entry.test_id.as_deref(), Some("field"));
    assert!(
        tree.semantic_flags(disclosure)
            .contains(SemanticsFlags::COLLAPSED)
    );
    assert_eq!(
        tree.semantic_node(status).unwrap().live,
        Some(LiveRegion::Polite)
    );

    assert!(store.set_typed(hint, "Type again".into()));
    assert!(store.set_typed(secret, true));
    assert!(store.set_typed(test_id, "new-field".into()));
    assert!(store.set_typed(expanded, true));
    assert!(store.set_typed(live, "assertive".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    let masked = tree.semantic_node(editor).unwrap();
    assert!(masked.flags.contains(SemanticsFlags::SECRET));
    assert_eq!(
        (masked.placeholder, masked.value, masked.test_id),
        (None, None, None)
    );
    let root = mounted.root();
    tree.set_focus(Some(editor));
    let _ = tree.dispatch(
        root,
        InputEvent::TextCommit("private".into()),
        Default::default(),
    );
    assert!(tree.text_edit(editor).unwrap().draft().contains("private"));
    assert!(tree.pending_actions().is_empty());
    assert_eq!(store.privacy(value.id()), Some(PathPrivacy::Public));
    assert_eq!(store.get(value.id()), Some(&UiValue::Str("initial".into())));
    assert!(
        tree.semantic_flags(disclosure)
            .contains(SemanticsFlags::EXPANDED)
    );
    assert_eq!(
        tree.semantic_node(status).unwrap().live,
        Some(LiveRegion::Assertive)
    );
    assert!(store.set_typed(live, "off".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.semantic_node(status).unwrap().live, None);

    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(
            r#"
@fret(1)

template Main {
    text_input &editor {
        value: "initial"
    }
    button &disclosure
    text &status {
        value: "Saved"
    }
}
"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        children::<3>(&tree, mounted.root()),
        [editor, disclosure, status]
    );
    let entry = tree.semantic_node(editor).unwrap();
    assert!(!entry.flags.contains(SemanticsFlags::SECRET));
    assert_eq!((entry.placeholder, entry.test_id), (None, None));
    assert!(
        !tree
            .semantic_flags(disclosure)
            .intersects(SemanticsFlags::EXPANDED | SemanticsFlags::COLLAPSED)
    );
}

fn meter_kind() -> NodeKind {
    NodeKind::Custom {
        material: MaterialId(11),
        vertex_count: 8,
    }
}

fn meter_semantics() -> SemanticsNode {
    SemanticsNode::new(SemanticsRole::Slider).with(|node| {
        node.label = Some("Default meter".into());
        node.flags = SemanticsFlags::INVALID;
        node.actions = SemanticsActions::SET_VALUE;
    })
}

const METER: CustomTagSpec = CustomTagSpec::new("meter", &[])
    .with_default_kind(meter_kind)
    .with_default_focusable(true)
    .with_default_semantics(meter_semantics);

#[test]
fn custom_tag_defaults_compose_with_authored_properties_and_reactive_semantics() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = parse_blueprint_with_file_id(
        r#"
        @fret(1)

        state label: String? = "Authored meter"
        style (meter:hover) {
            vertex-count: 14
        }
        template Main {
            meter &defaults
            meter &overrides {
                role: "status"
                aria-label: label
                aria-invalid: false
                focusable: false
                @material(17)
                vertex-count: 6
            }
        }
    "#,
        42,
    )
    .unwrap()
    .compile(&[METER])
    .unwrap()
    .mount(&mut tree, &mut store, "Main", MountOptions::default())
    .unwrap();
    let root = mounted.root();
    let [defaults, overrides] = children(&tree, root);
    let sem = tree.semantic_node(defaults).unwrap();
    assert_eq!(tree.kind(defaults), Some(&meter_kind()));
    assert_eq!(sem.role, SemanticsRole::Slider);
    assert_eq!(sem.label.as_deref(), Some("Default meter"));
    assert!(
        sem.actions
            .contains(SemanticsActions::SET_VALUE | SemanticsActions::FOCUS)
    );
    assert!(sem.flags.contains(SemanticsFlags::INVALID));
    assert_eq!(sem.source_span, mounted.source_span(defaults));
    assert_eq!(sem.source_span.unwrap().file_id, 42);

    for _ in 0..2 {
        let _ = tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke {
                    key: KeyCode::Tab,
                    physical_key: None,
                    modifiers: Default::default(),
                },
                repeat: false,
            },
            Default::default(),
        );
        assert_eq!(tree.focused(), Some(defaults));
    }
    assert!(tree.style(overrides).unwrap().focus_mode == fret_core::FocusMode::None);
    assert!(matches!(
        tree.kind(overrides),
        Some(NodeKind::Custom {
            material: MaterialId(17),
            vertex_count: 6
        })
    ));
    let sem = tree.semantic_node(overrides).unwrap();
    assert_eq!(sem.role, SemanticsRole::Status);
    assert_eq!(sem.label.as_deref(), Some("Authored meter"));
    assert!(!sem.flags.contains(SemanticsFlags::INVALID));
    let label = store
        .find_path(&mounted.namespace().qualify("label"))
        .unwrap();
    assert!(store.set(label, UiValue::Str("Updated meter".into())));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.semantic_node(overrides).unwrap().label.as_deref(),
        Some("Updated meter")
    );
    assert!(store.set(label, UiValue::Null));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.semantic_node(overrides).unwrap().label.as_deref(),
        Some("Default meter")
    );

    assert!(mounted.force_pseudo(&mut tree, &mut store, defaults, Some(PseudoState::HOVERED)));
    assert!(matches!(
        tree.kind(defaults),
        Some(NodeKind::Custom {
            material: MaterialId(11),
            vertex_count: 14
        })
    ));
    assert!(mounted.force_pseudo(&mut tree, &mut store, defaults, None));
    assert_eq!(tree.kind(defaults), Some(&meter_kind()));
}

#[test]
fn custom_tag_defaults_restore_on_reload_and_retire_on_retag() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = parse_blueprint(
        r#"
        @fret(1)

        template Main {
            meter &gauge {
                role: "status"
                aria-label: "Authored"
                focusable: false
                @material(17)
            }
        }
    "#,
    )
    .unwrap()
    .compile(&[METER])
    .unwrap();
    let mut mounted = mount
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let root = mounted.root();
    let [gauge] = children(&tree, root);
    let mut controller = tree.authored_semantics(gauge).unwrap().clone();
    controller.description = Some("Controller state".into());
    tree.node_mut(gauge)
        .unwrap()
        .set_semantics(Some(controller))
        .unwrap();

    let mut patch = |tree: &mut UiTree, source: &str| {
        patch_blueprint(
            tree,
            &mut store,
            &mut mounted,
            parse_blueprint(source).unwrap(),
        )
        .unwrap();
        assert_eq!(tree.children(root), [gauge]);
    };
    patch(
        &mut tree,
        r#"@fret(1)
template Main { meter &gauge }"#,
    );
    assert_eq!(tree.kind(gauge), Some(&meter_kind()));
    assert_eq!(
        tree.style(gauge).unwrap().focus_mode,
        fret_core::FocusMode::All
    );
    let sem = tree.semantic_node(gauge).unwrap();
    assert_eq!(sem.role, SemanticsRole::Slider);
    assert_eq!(sem.label.as_deref(), Some("Default meter"));
    assert_eq!(sem.description.as_deref(), Some("Controller state"));

    patch(
        &mut tree,
        r#"@fret(1)
template Main { box &gauge { aria-label: "Plain box" } }"#,
    );
    assert_eq!(tree.kind(gauge), Some(&NodeKind::Box));
    assert!(tree.style(gauge).unwrap().focus_mode == fret_core::FocusMode::None);
    let sem = tree.semantic_node(gauge).unwrap();
    assert_eq!(sem.role, SemanticsRole::Box);
    assert_eq!(sem.label.as_deref(), Some("Plain box"));
    assert!(!sem.actions.contains(SemanticsActions::SET_VALUE));
}

#[test]
fn authored_modal_autofocus_skips_disabled_targets_and_accepts_explicit_override() {
    use fret_core::behaviors::{Layer, LayerKind};
    use fret_core::{NodeKind, NodeStyle};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let modal = mount(
        r#"
        @fret(1)

        template Main {
            button {
                value: "Cancel"
            }
            button {
                value: "Disabled"
                disabled: true
                autofocus: true
            }
            text_input {
                value: "Title"
                autofocus: true
            }
        }
        "#,
        &mut tree,
        &mut store,
    );
    let dialog = modal.root();
    let [cancel, _, title] = children(&tree, dialog);
    tree.open_layer(surface, Layer::new(dialog, LayerKind::Modal))
        .unwrap();
    assert_eq!(tree.focused(), Some(title));
    assert!(tree.is_text_editing(title));
    assert!(tree.close_layer(dialog));
    tree.open_layer(
        surface,
        Layer::new(dialog, LayerKind::Modal).with(|layer| layer.initial_focus = Some(cancel)),
    )
    .unwrap();
    assert_eq!(tree.focused(), Some(cancel));
}

#[test]
fn links_stay_within_each_mount_template_instance_and_keyed_row() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let list = |keys: [i64; 2]| UiValue::List(keys.into_iter().map(UiValue::I64).collect());
    assert!(store.set(rows, list([1, 2])));
    let mut mounted = mount(
        r##"
        @fret(1)

        template Nested {
            button &nested {
                labelled-by: "#caption"
            }
        }
        template Field {
            param show: Bool
            box &field {
                box {
                    text_input &entry {
                        labelled-by: "#caption"
                        described-by: "#hint"
                    }
                }
                if (show) {
                    text &caption {
                        value: "Caption"
                    }
                }
                text &hint {
                    value: "Hint"
                }
                Nested()
                slot default
            }
        }
        template Main {
            text &caption {
                value: "Outer caption"
            }
            button &outside {
                labelled-by: "#hint"
            }
            Field &left(show: true) {
                button &projected {
                    labelled-by: "#caption"
                }
            }
            Field &right(show: false)
            for row in (rows) key (row.self) @key("rows") {
                box &row {
                    text_input &entry {
                        labelled-by: "#row_caption"
                    }
                    if (row == 1) {
                        text &row_caption {
                            value: "Row caption"
                        }
                    }
                }
            }
        }
        "##,
        &mut tree,
        &mut store,
    );
    let [outer_caption, outside, left, right, first, second] = children(&tree, mounted.root());
    let [left_box, caption, left_hint, left_nested, projected] = children(&tree, left);
    let [right_box, right_hint, right_nested] = children(&tree, right);
    let [left_entry] = children(&tree, left_box);
    let [right_entry] = children(&tree, right_box);
    let [first_entry, first_caption] = children(&tree, first);
    let [second_entry] = children(&tree, second);
    let other = mount(
        r##"@fret(1)
template Main { button { labelled-by: "#caption" } }"##,
        &mut tree,
        &mut store,
    );
    let [other_entry] = children(&tree, other.root());

    let assert_links = |tree: &UiTree| {
        for (id, label, description) in [
            (outside, None, None),
            (left_entry, Some(caption), Some(left_hint)),
            (right_entry, None, Some(right_hint)),
            (left_nested, None, None),
            (right_nested, None, None),
            (projected, Some(outer_caption), None),
            (first_entry, Some(first_caption), None),
            (second_entry, None, None),
            (other_entry, None, None),
        ] {
            let semantics = tree.semantic_node(id).unwrap();
            assert_eq!(
                (semantics.labelled_by, semantics.described_by),
                (label, description)
            );
        }
    };
    assert_links(&tree);
    assert!(store.set(rows, list([2, 1])));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(&tree.children(mounted.root())[4..], &[second, first]);
    assert_links(&tree);
}

#[test]
fn relation_lists_resolve_in_order_and_promote_the_next_live_target() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let show = store.key::<bool>("show_hint");
    assert!(store.set_typed(show, true));
    let mut mounted = mount(
        r##"
        @fret(1)

        template Main {
            text_input &entry {
                labelled-by: "#primary #heading #primary"
                described-by: "#hint #missing #error #hint"
            }
            text_input &malformed {
                labelled-by: "#primary #"
                described-by: "#hint error"
            }
            text &primary { value: "Name" }
            text &heading { value: "Contact" }
            if (show_hint == true) @key("hint-branch") {
                text &hint { value: "Use your legal name" }
            }
            text &error { value: "Name is required" }
        }
        "##,
        &mut tree,
        &mut store,
    );
    let [entry, malformed, primary, heading, hint, error] = children(&tree, mounted.root());
    let semantic = tree.semantic_node(entry).unwrap();
    assert_eq!(semantic.labelled_by, Some(primary));
    assert_eq!(semantic.described_by, Some(hint));
    assert!(semantic.labelled_by_targets().eq([primary, heading]));
    assert!(semantic.described_by_targets().eq([hint, error]));
    let malformed = tree.semantic_node(malformed).unwrap();
    assert_eq!(malformed.labelled_by, None);
    assert_eq!(malformed.described_by, None);

    assert!(store.set_typed(show, false));
    mounted.flush(&mut tree, &mut store).unwrap();
    let semantic = tree.semantic_node(entry).unwrap();
    assert_eq!(semantic.described_by, Some(error));
    assert!(semantic.described_by_targets().eq([error]));
}

#[test]
fn links_follow_bindings_target_lifetimes_and_source_reload() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let label = store.key::<SmolStr>("label_ref");
    let show = store.key::<bool>("show_hint");
    assert!(store.set_typed(label, "#first".into()));
    let mut mounted = mount(
        r##"
        @fret(1)

        template Main {
            text_input &entry {
                labelled-by: label_ref
                described-by: "#hint"
            }
            box &wrap {
                text &first {
                    value: "First"
                }
            }
            text &second {
                value: "Second"
            }
            if (show_hint == true) @key("hint-branch") {
                text &hint {
                    value: "Hint"
                }
            }
        }
        "##,
        &mut tree,
        &mut store,
    );
    let [entry, wrap, second] = children(&tree, mounted.root());
    let [first] = children(&tree, wrap);
    let links = |tree: &UiTree| {
        let semantics = tree.semantic_node(entry).unwrap();
        (semantics.labelled_by, semantics.described_by)
    };
    assert_eq!(links(&tree), (Some(first), None));

    assert!(store.set_typed(label, "#second".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(links(&tree), (Some(second), None));
    assert!(store.set_typed(show, true));
    mounted.flush(&mut tree, &mut store).unwrap();
    let [_, _, _, hint] = children(&tree, mounted.root());
    assert_eq!(links(&tree), (Some(second), Some(hint)));
    assert!(store.set_typed(show, false));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(links(&tree), (Some(second), None));
    assert!(tree.remove_subtree(second));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(links(&tree), (None, None));

    let replacement = parse_blueprint(
        r##"
        @fret(1)

        template Main {
            text_input &entry {
                described-by: "#hint"
            }
            text &hint {
                value: "New hint"
            }
            box &wrap {
                text &hint {
                    value: "Ambiguous hint"
                }
            }
        }
        "##,
    )
    .unwrap();
    patch_blueprint(&mut tree, &mut store, &mut mounted, replacement).unwrap();
    let [retained, new_hint, duplicate] = children(&tree, mounted.root());
    assert_eq!(retained, entry);
    assert_ne!(new_hint, hint);
    assert_eq!(links(&tree), (None, None));
    assert!(tree.remove_subtree(duplicate));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(links(&tree), (None, Some(new_hint)));

    let replacement = parse_blueprint(
        r#"@fret(1)
template Main { text_input &entry; text &hint { value: "New hint" } }"#,
    )
    .unwrap();
    patch_blueprint(&mut tree, &mut store, &mut mounted, replacement).unwrap();
    assert_eq!(tree.children(mounted.root()), &[entry, new_hint]);
    assert_eq!(links(&tree), (None, None));
}

#[test]
fn reactive_role_name_and_invalid_state_update_semantics_and_cascade() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let name = store.key::<SmolStr>("name");
    let role = store.key::<SmolStr>("sem_role");
    let invalid = store.key::<bool>("invalid");
    assert!(store.set_typed(name, "Decrease roughness".into()));
    assert!(store.set_typed(role, "spinbutton".into()));
    assert!(store.set_typed(invalid, true));
    let mut mounted = mount(
        r#"
        @fret(1)

        style (text_input:invalid) {
            border-width: 2
        }
        style (text_input:invalid:focus:selected) {
            border-width: 4
        }
        template Main {
            text_input &entry {
                role: sem_role
                aria-label: name
                aria-invalid: invalid
            }
        }
        "#,
        &mut tree,
        &mut store,
    );
    let [entry] = children(&tree, mounted.root());
    let semantics = tree.semantic_node(entry).unwrap();
    assert_eq!(semantics.role, SemanticsRole::SpinButton);
    assert_eq!(semantics.label.as_deref(), Some("Decrease roughness"));
    assert!(semantics.flags.contains(SemanticsFlags::INVALID));
    assert_eq!(tree.style(entry).unwrap().border_width, 2.0);

    assert!(tree.set_focus_in(mounted.root(), entry));
    tree.set_pseudo_state(entry, PseudoState::SELECTED, true);
    mounted.flush(&mut tree, &mut store).unwrap();
    let selected_and_focused = PseudoState::SELECTED | PseudoState::FOCUSED;
    assert!(
        tree.pseudo_state(entry)
            .contains(selected_and_focused | PseudoState::INVALID)
    );
    assert_eq!(tree.style(entry).unwrap().border_width, 4.0);

    assert!(store.set_typed(name, "Adjust roughness".into()));
    assert!(store.set_typed(role, "textbox".into()));
    assert!(store.set_typed(invalid, false));
    let stats = mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!((stats.bindings_evaluated, stats.bindings_patched), (3, 3));
    let semantics = tree.semantic_node(entry).unwrap();
    assert_eq!(semantics.role, SemanticsRole::TextInput);
    assert_eq!(semantics.label.as_deref(), Some("Adjust roughness"));
    assert!(!semantics.flags.contains(SemanticsFlags::INVALID));
    assert!(tree.pseudo_state(entry).contains(selected_and_focused));
    assert!(!tree.pseudo_state(entry).contains(PseudoState::INVALID));
    assert_eq!(tree.style(entry).unwrap().border_width, 0.0);

    let mut runtime = tree.authored_semantics(entry).unwrap().clone();
    runtime.test_id = Some("roughness".into());
    tree.node_mut(entry)
        .and_then(|mut node| node.set_semantics(Some(runtime)))
        .unwrap();
    tree.set_pseudo_state(entry, PseudoState::INVALID, true);
    let replacement = parse_blueprint(
        r#"@fret(1)
template Main { text_input &entry }"#,
    )
    .unwrap();
    patch_blueprint(&mut tree, &mut store, &mut mounted, replacement).unwrap();
    let semantics = tree.authored_semantics(entry).unwrap();
    assert_eq!(semantics.role, SemanticsRole::Auto);
    assert_eq!(semantics.label, None);
    assert_eq!(semantics.test_id.as_deref(), Some("roughness"));
    assert!(tree.pseudo_state(entry).contains(PseudoState::INVALID));
}

#[test]
fn new_pseudo_selectors_match_focus_ancestry_and_independent_bits() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let disabled = store.key::<bool>("locked");
    let mut mounted = mount(
        r#"
        @fret(1)

        style (box:focus-within) {
            width: 120px
        }
        style (text_input:disabled) {
            opacity: 0.25
        }
        style (text_input:read-only:indeterminate:open:exiting) {
            border-width: 5
        }
        template Main {
            box &form {
                disabled: locked
                text_input &entry
            }
        }
        "#,
        &mut tree,
        &mut store,
    );
    let [form] = children(&tree, mounted.root());
    let [entry] = children(&tree, form);
    assert!(tree.set_focus_in(mounted.root(), entry));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.style(form).unwrap().width,
        fret_core::layout::Length::Px(120.0)
    );

    assert!(store.set_typed(disabled, true));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(entry).unwrap().opacity, 0.25);
    assert_eq!(
        tree.style(form).unwrap().width,
        fret_core::layout::Length::Auto
    );
    assert!(store.set_typed(disabled, false));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(entry).unwrap().opacity, 1.0);

    let bits = [
        PseudoState::READ_ONLY,
        PseudoState::INDETERMINATE,
        PseudoState::OPEN,
        PseudoState::EXITING,
    ];
    let all = bits
        .into_iter()
        .fold(PseudoState::empty(), |set, bit| set | bit);
    assert!(mounted.force_pseudo(&mut tree, &mut store, entry, Some(all)));
    assert_eq!(tree.style(entry).unwrap().border_width, 5.0);
    for bit in bits {
        assert!(mounted.force_pseudo(&mut tree, &mut store, entry, Some(all - bit)));
        assert_eq!(tree.style(entry).unwrap().border_width, 0.0);
    }
}

#[test]
fn a11y_style_rules_preserve_text_and_resolve_scoped_ids_and_local_state() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount(
        r##"
        @fret(1)

        state help: String = "#error"
        style (text_input) {
            labelled-by: "#facade"
            aria-label: "50%"
            role: "textbox"
        }
        style (text_input:invalid) {
            described-by: help
            cursor: "not-allowed"
        }
        template Main {
            text &facade {
                value: "Caption"
            }
            text &error {
                value: "Bad value"
            }
            text_input &entry
        }
        "##,
        &mut tree,
        &mut store,
    );
    let [label, error, input] = children(&tree, mount.root());
    let semantics = tree.semantic_node(input).unwrap();
    assert_eq!(semantics.labelled_by, Some(label));
    assert_eq!(semantics.label.as_deref(), Some("50%"));
    assert_eq!(semantics.described_by, None);
    assert_eq!(semantics.role, SemanticsRole::TextInput);
    tree.set_pseudo_state(input, PseudoState::INVALID, true);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.semantic_node(input).unwrap().described_by, Some(error));
    assert_eq!(
        tree.style(input).unwrap().cursor,
        Some(fret_core::CursorIcon::NotAllowed)
    );
}

#[test]
fn authored_value_text_and_error_message_update_and_clear_with_bindings_and_patches() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let description = store.key::<SmolStr>("value_description");
    let show = store.key::<bool>("show_error");
    assert!(store.set_typed(description, "Low".into()));
    assert!(store.set_typed(show, false));
    let mut mounted = mount(
        r##"
        @fret(1)

        template Main {
            box &meter {
                key: "meter"
                role: "meter"
                aria-valuetext: value_description
            }
            text_input &field {
                key: "field"
                aria-errormessage: "#hint"
                aria-required: true
            }
            if (show_error) {
                text &hint {
                    value: "A value is required"
                }
            }
        }
        "##,
        &mut tree,
        &mut store,
    );
    let [meter, field] = children(&tree, mounted.root());
    let properties = |tree: &UiTree, node| tree.semantic_node(node).unwrap().properties.unwrap();
    assert_eq!(properties(&tree, meter).valuetext.as_deref(), Some("Low"));
    assert!(properties(&tree, field).error_message.is_none());

    assert!(store.set_typed(description, "High".into()));
    assert!(store.set_typed(show, true));
    mounted.flush(&mut tree, &mut store).unwrap();
    let [_, _, error] = children(&tree, mounted.root());
    assert_eq!(properties(&tree, meter).valuetext.as_deref(), Some("High"));
    assert_eq!(properties(&tree, field).error_message, Some(error));

    assert!(tree.remove_subtree(error));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(properties(&tree, field).error_message.is_none());
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(
            r#"@fret(1)
template Main { box { key: "meter"; role: "meter" } text_input { key: "field" } }"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(mounted.root()), &[meter, field]);
    assert!(tree.semantic_node(meter).unwrap().properties.is_none());
    assert!(tree.semantic_node(field).unwrap().properties.is_none());
}
