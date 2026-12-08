use fret_core::input::{KeyCode, KeyStroke, Modifiers};
use fret_core::layout::{LayoutPass, Length, ViewportMetrics};
use fret_core::semantics::{SemanticsFlags, SemanticsRole};
use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, EventKind, InputEvent, NodeKind, PseudoState,
    UiAction, UiTree, ValueEdit,
};
use fret_data::{
    DataStore, UiValue,
    blueprint::parse_blueprint,
    patch::{mount_blueprint, patch_blueprint},
};
use fret_render::{Color, IconStyle, Rect, StrokeLineCap, StrokeLineJoin};

#[test]
fn a_component_retains_its_root_while_class_attributes_and_action_change() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        extern variant: "outline" | "solid"
        extern open: Bool
        extern command: String
        extern item: Int
        @style-facts { variant: String }
        style (button.base.caller[variant="outline"]) {
            bg: #ff0000
        }
        style (button.base) {
            width: 52px
        }
        template Control {
            param title: String = "Proceed"
            param variant: "outline" | "solid" = "outline"
            param open: Bool = false
            param on_click: Value = null
            param payload: Value = null
            forward root: Props<Layout, Paint>
            button &button @class(is-open, open) @fact(variant, variant) ...root {
                class: f"base {variant}"
                on click => emit (on_click)(payload)
                icon {
                    path: "M0 0 L12 3 L2 14 Z"
                    width: 12px
                    height: 12px
                }
                text {
                    value: title
                }
            }
        }
        template Main {
            Control(variant: variant, open: open, on_click: command, payload: item) {
                root {
                    class: "caller"
                    height: 32px
                }
            }
            button &peer {
                value: "Peer"
            }
        }
    "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let variant = store.path("variant");
    let open = store.path("open");
    let command = store.path("command");
    let item = store.path("item");
    assert!(store.set(variant, "outline".into()));
    assert!(store.set(command, "submit".into()));
    assert!(store.set(item, UiValue::I64(17)));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let root = mount.root();
    let [button, peer]: [_; 2] = tree.children(root).try_into().unwrap();
    let [icon, caption]: [_; 2] = tree.children(button).try_into().unwrap();
    assert_eq!(tree.kind(button), Some(&NodeKind::Box));
    assert!(matches!(tree.kind(icon), Some(NodeKind::Icon(icon)) if icon.paths().len() == 1));
    assert_eq!(tree.kind(caption), Some(&NodeKind::Text("Proceed".into())));
    assert_eq!(
        tree.authored_semantics(button).unwrap().role,
        SemanticsRole::Button
    );
    assert_eq!(tree.style(button).unwrap().height, Length::Px(32.0));
    assert_eq!(
        tree.style(button).unwrap().background,
        Color::from_srgb8(255, 0, 0, 255)
    );
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    assert!(
        matches!(&store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>()[..],
        [UiAction::Trigger { action, payload: Some(UiValue::I64(17)), .. }]
        if store.action_interner().resolve(*action) == Some("submit"))
    );

    tree.clear_dirty();
    assert!(store.set(variant, "solid".into()));
    assert!(store.set(open, UiValue::Bool(true)));
    assert!(store.set(command, "rename".into()));
    assert!(store.set(item, UiValue::I64(29)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(root), &[button, peer]);
    assert!(!tree.dirty_nodes().contains(&peer));
    assert_eq!(tree.style(button).unwrap().background, Color::TRANSPARENT);
    assert_eq!(tree.style(button).unwrap().width, Length::Px(52.0));
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Keyboard));
    assert!(
        matches!(&store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>()[..],
        [UiAction::Trigger { action, payload: Some(UiValue::I64(29)), .. }]
        if store.action_interner().resolve(*action) == Some("rename"))
    );
}

#[test]
fn icon_paths_and_paint_follow_bindings_and_stylesheet_reload() {
    const PATH: &str = "M4 4H20V20H4Z M8 8H16V16H8Z";
    const LINE: &str = "M4 12H20";
    let source = |style| {
        parse_blueprint(&format!(
            r"
@fret(1)

extern glyph_path: String
extern glyph_rule: String
extern glyph_width: Number?
style (icon) {{
    {style}
}}
template Main {{
    icon &glyph {{
        path: glyph_path
    }}
}}
            ",
        ))
        .unwrap()
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("glyph_path");
    let width = store.path("glyph_width");
    let rule = store.path("glyph_rule");
    assert!(store.set(path, PATH.into()));
    assert!(store.set(width, 2.0.into()));
    assert!(store.set(rule, "evenodd".into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        source("fill-rule: glyph_rule; stroke-width: glyph_width;"),
        "Main",
        None,
    )
    .unwrap();
    let node = tree.children(mount.root())[0];
    let inspect = |tree: &UiTree, data: &str, style| {
        let Some(NodeKind::Icon(icon)) = tree.kind(node) else {
            panic!("expected the retained icon");
        };
        assert_eq!(icon.paths().len(), 1);
        assert_eq!(icon.paths()[0].data, data);
        assert_eq!(icon.paths()[0].style, style);
        icon.id()
    };
    inspect(&tree, PATH, IconStyle::Stroke { width: 2.0 });
    assert!(store.set(path, LINE.into()));
    assert!(store.set(width, 1.75.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    inspect(&tree, LINE, IconStyle::Stroke { width: 1.75 });
    assert!(store.set(width, UiValue::Null));
    assert!(store.set(path, PATH.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    inspect(&tree, PATH, IconStyle::EvenOddFill);
    assert!(store.set(rule, "nonzero".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    inspect(&tree, PATH, IconStyle::Fill);

    assert!(store.set(width, 1.75.into()));
    let stroke = || source(r#"stroke-width: 1.75px; fill-rule: "evenodd";"#);
    patch_blueprint(&mut tree, &mut store, &mut mount, stroke()).unwrap();
    let stroke_id = inspect(&tree, PATH, IconStyle::Stroke { width: 1.75 });
    patch_blueprint(&mut tree, &mut store, &mut mount, stroke()).unwrap();
    assert_eq!(
        inspect(&tree, PATH, IconStyle::Stroke { width: 1.75 }),
        stroke_id
    );
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        source(r#"stroke-width: glyph_width; fill-rule: "nonzero";"#),
    )
    .unwrap();
    assert_eq!(
        inspect(&tree, PATH, IconStyle::Stroke { width: 1.75 }),
        stroke_id
    );
    assert!(store.set(width, UiValue::Null));
    mount.flush(&mut tree, &mut store).unwrap();
    inspect(&tree, PATH, IconStyle::Fill);
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        source(r#"fill-rule: "evenodd";"#),
    )
    .unwrap();
    inspect(&tree, PATH, IconStyle::EvenOddFill);
    patch_blueprint(&mut tree, &mut store, &mut mount, source("")).unwrap();
    inspect(&tree, PATH, IconStyle::Fill);
}

#[test]
fn authored_icons_share_stroke_properties_across_literal_and_bound_paths() {
    let blueprint = parse_blueprint(
        r#"
        @fret(1)

        style (icon) {
            stroke-width: 2
            stroke-linecap: cap
            stroke-linejoin: "bevel"
        }
        template Main {
            icon {
                path: ["M5 8H25", "M5 18H25"]
                view-box: "5 8 20 10"
            }
            icon {
                path: paths
                view-box: glyph_box
                stroke-linejoin: join
            }
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let paths = store.path("paths");
    let view_box = store.path("glyph_box");
    let cap = store.path("cap");
    let join = store.path("join");
    let first_paths = || Vec::from([UiValue::from("M5 8H25"), UiValue::from("M5 18H25")]);
    assert!(store.set(paths, first_paths().into()));
    assert!(store.set(view_box, [5.0, 8.0, 20.0, 10.0].into()));
    assert!(store.set(cap, "square".into()));
    assert!(store.set(join, "miter".into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let [literal, bound]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    let inspect = |tree: &UiTree, node, bounds, cap, join, svg: &[&str]| {
        let Some(NodeKind::Icon(icon)) = tree.kind(node) else {
            panic!("expected an icon");
        };
        assert_eq!(icon.view_box(), bounds);
        assert!(
            icon.paths()
                .iter()
                .map(|path| path.data.as_ref())
                .eq(svg.iter().copied())
        );
        for path in icon.paths() {
            assert_eq!(path.style, IconStyle::Stroke { width: 2.0 });
            assert_eq!((path.line_cap, path.line_join), (cap, join));
        }
        icon.id()
    };
    let bounds = Rect::new(5.0, 8.0, 20.0, 10.0);
    let svg = ["M5 8H25", "M5 18H25"];
    let literal_mask = inspect(
        &tree,
        literal,
        bounds,
        StrokeLineCap::Square,
        StrokeLineJoin::Bevel,
        &svg,
    );
    let bound_mask = inspect(
        &tree,
        bound,
        bounds,
        StrokeLineCap::Square,
        StrokeLineJoin::Miter,
        &svg,
    );

    assert!(store.set(cap, "butt".into()));
    assert!(store.set(join, UiValue::Null));
    assert!(store.set(
        paths,
        Vec::from(["M2 4H16".into(), "M8 4V20".into()]).into()
    ));
    assert!(store.set(view_box, [2.0, 4.0, 14.0, 16.0].into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_ne!(
        literal_mask,
        inspect(
            &tree,
            literal,
            bounds,
            StrokeLineCap::Butt,
            StrokeLineJoin::Bevel,
            &svg
        )
    );
    assert_ne!(
        bound_mask,
        inspect(
            &tree,
            bound,
            Rect::new(2.0, 4.0, 14.0, 16.0),
            StrokeLineCap::Butt,
            StrokeLineJoin::Round,
            &["M2 4H16", "M8 4V20"],
        )
    );
}

#[test]
fn icon_fill_rule_rejects_unknown_literals() {
    for source in [
        r#"@fret(1)
template Main { icon { fill-rule: "invalid" } }"#,
        r#"@fret(1)
style (icon) { fill-rule: "invalid" } template Main { icon }"#,
    ] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let result = mount_blueprint(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Main",
            None,
        );
        assert!(
            result
                .unwrap_err()
                .message
                .contains("invalid `fill-rule` value")
        );
        assert!(tree.is_empty());
    }
}

#[test]
fn mixed_named_and_default_slots_keep_caller_scope_and_bind_scoped_arguments() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        template Panel {
            param value: String = "component"
            box &panel {
                slot default
                if (has_slot("footer")) {
                    slot footer(item: value)
                }
                else {
                    text {
                        value: "No footer"
                    }
                }
            }
        }
        template Main {
            Panel() {
                text {
                    value: caller
                }
                slot footer {
                    text {
                        value: f"{item}: {caller}"
                    }
                }
            }
            Panel(value: "another")
        }
    "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let caller = store.path("caller");
    assert!(store.set(caller, "outside".into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [with_footer, without_footer]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    let [body, footer]: [_; 2] = tree.children(with_footer).try_into().unwrap();
    let empty = tree.children(without_footer)[0];
    assert_eq!(tree.kind(body), Some(&NodeKind::Text("outside".into())));
    assert_eq!(
        tree.kind(footer),
        Some(&NodeKind::Text("component: outside".into()))
    );
    assert_eq!(tree.kind(empty), Some(&NodeKind::Text("No footer".into())));
    assert!(store.set(caller, "updated".into()));
    assert_eq!(
        mount
            .flush(&mut tree, &mut store)
            .unwrap()
            .bindings_evaluated,
        2
    );
    assert_eq!(
        tree.kind(footer),
        Some(&NodeKind::Text("component: updated".into()))
    );
}

#[test]
fn explicit_parameter_contract_rejects_unknown_arguments() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        template Panel {
            param title: String = "Summary"
            text {
                value: title
            }
        }
        template Main {
            Panel(titel: "Typo")
        }
    "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let error = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap_err();
    assert!(error.message.contains("unknown argument `titel`"));
    assert!(tree.is_empty());
}

#[test]
fn forwarded_arguments_check_the_final_receivers_parameter_type() {
    let source = |kind, argument| {
        parse_blueprint(&format!(
            r#"
            @fret(1)
            extern name: String = "document.name"
            template Inner {{
                param inout value: Number
                text(value)
            }}
            template Wrapper {{
                param inout value: {kind}
                Inner(value: value)
            }}
            template Main {{ Wrapper({argument}) }}
            "#
        ))
        .unwrap()
    };
    for argument in [r#"value: "wrong""#, "value <=> name"] {
        let error = mount_blueprint(
            &mut UiTree::new(),
            &mut DataStore::new(),
            source("String", argument),
            "Main",
            None,
        )
        .unwrap_err();
        assert!(
            error.message.contains("requires `float`, got `string`")
                || error.message == "expression type does not match its declaration",
            "{error:?}"
        );
    }
    let module = source("Number", "value: 2.0").compile(&[]).unwrap();
    let analysis = module.analyze();
    assert!(analysis.errors.is_empty(), "{:?}", analysis.errors);
}

#[test]
fn same_name_parameter_forwarding_checks_the_receiving_type() {
    let source = |wrapper, argument| {
        format!(
            r#"
            @fret(1)
            extern name: String = "document.name"
            extern number: Number = "document.number"
            template Inner {{ param inout value: Number; text(value) }}
            template Wrapper {{ {wrapper} }}
            template Main {{ Wrapper({argument}) }}
            "#
        )
    };
    let passthrough = "param inout value: Number; Inner(value: value)";
    for (wrapper, argument, expected) in [
        (
            passthrough,
            r#"value: "wrong""#,
            "requires `float`, got `string`",
        ),
        (
            passthrough,
            "value <=> name",
            "requires `float`, got `string`",
        ),
        (
            "param value: Int; Inner(value: value)",
            "value: 2.5",
            "requires `int`, got `float`",
        ),
    ] {
        let source = source(wrapper, argument);
        let result = mount_blueprint(
            &mut UiTree::new(),
            &mut DataStore::new(),
            parse_blueprint(&source).unwrap(),
            "Main",
            None,
        );
        let Err(error) = result else {
            panic!("expected a type error for {wrapper} with {argument}");
        };
        assert!(
            error.message.contains(expected)
                || matches!(
                    error.message.as_str(),
                    "value does not match its declared type"
                        | "expression type does not match its declaration"
                ),
            "{error:?}"
        );
        let span = error.span;
        assert!(argument.ends_with(&source[span.start..span.start + span.len]));
    }

    for (wrapper, argument) in [
        (passthrough, "value <=> number"),
        ("param value: Int; Inner(value: value)", "value: 2"),
        (
            "param inout value: String; Inner(value: 1.0)",
            "value <=> name",
        ),
        (
            "param inout value: String; Inner(value: number)",
            "value <=> name",
        ),
    ] {
        let module = parse_blueprint(&source(wrapper, argument))
            .unwrap()
            .compile(&[])
            .unwrap();
        let analysis = module.analyze();
        assert!(analysis.errors.is_empty(), "{:?}", analysis.errors);
    }
}

#[test]
fn an_authored_modal_traps_focus_and_dismisses_through_its_binding() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        state open: Bool = false
        computed caption: Value = message ?? "default"
        template Main {
            button &trigger {
                value: "Open"
                width: 80px
                height: 20px
            }
            box &popup @anchor-to(&trigger) {
                layer: "modal"
                placement: "below-start"
                open <=> open
                width: 100px
                height: 60px
                button &accept {
                    value: "OK"
                    width: 30px
                    height: 20px
                }
                text {
                    value: caption
                }
            }
        }
    "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let message = store.path("message");
    assert!(store.set(message, "initial".into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let root = mount.root();
    let [trigger, popup]: [_; 2] = tree.children(root).try_into().unwrap();
    let [accept, label]: [_; 2] = tree.children(popup).try_into().unwrap();
    let open = store.find_path(&mount.namespace().qualify("open")).unwrap();
    let layout =
        |tree: &mut UiTree| tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 160.0])));
    layout(&mut tree);
    tree.set_focus(Some(trigger));
    assert_eq!(tree.focused(), Some(trigger));
    assert!(tree.semantic_flags(label).contains(SemanticsFlags::HIDDEN));
    assert!(store.set(message, "pending".into()));
    let parked = mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        (parked.derived_evaluated, parked.bindings_evaluated),
        (0, 0)
    );
    assert!(store.set(open, UiValue::Bool(true)));
    mount.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree);
    assert_eq!(tree.layer_surface(popup), Some(root));
    assert_eq!(tree.focused(), Some(accept));
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("pending".into())));
    assert!(tree.pseudo_state(popup).contains(PseudoState::OPEN));
    let trigger_bounds = tree.visual_bounds(trigger).unwrap();
    assert!(tree.visual_bounds(popup).unwrap().y >= trigger_bounds.y + trigger_bounds.height);
    assert!(
        tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Escape, Modifiers::default()),
                repeat: false,
            },
            Default::default()
        )
        .consumed
    );
    let attempt = tree.drain_dismiss_attempts().next().unwrap();
    assert!(tree.resolve_dismiss_attempt(attempt, true));
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(store.get(open), Some(&UiValue::Bool(false)));
    assert_eq!(tree.layer_surface(popup), None);
    assert_eq!(tree.focused(), Some(trigger));
    assert!(tree.semantic_flags(label).contains(SemanticsFlags::HIDDEN));
}

#[test]
fn parked_caption_catches_up_when_its_own_display_binding_reveals_it() {
    for shared_reader in [false, true] {
        let source = parse_blueprint(
            r#"
            @fret(1)

            computed caption: Value = message ?? "empty"
            computed display_mode: Value = visible ? "flex" : "none"
            template Main {
                box &branch {
                    key: "branch"
                    display: display_mode
                    text &parked {
                        key: "parked"
                        value: caption
                    }
                }
            }
        "#,
        )
        .unwrap();
        let mut tree = UiTree::new();
        let mut peer_tree = UiTree::new();
        let mut store = DataStore::new();
        let visible = store.key::<bool>("visible");
        let message = store.path("message");
        assert!(store.set_typed(visible, false));
        assert!(store.set(message, "first".into()));
        let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
        let branch = tree.find_by_key(mount.root(), "branch").unwrap();
        let parked = tree.find_by_key(branch, "parked").unwrap();
        let before = tree.kind(parked).cloned();
        let caption = store
            .find_path(&mount.namespace().qualify("caption"))
            .unwrap();
        let peer = shared_reader.then(|| {
            let node = peer_tree.spawn(NodeKind::Text("".into()), Default::default());
            store.replace_bindings(
                &peer_tree,
                node,
                [(
                    "value".into(),
                    fret_data::expr::CompiledExpr::Direct(caption),
                    None,
                )],
            );
            store.flush(&mut peer_tree);
            node
        });

        assert!(store.set(message, "while hidden".into()));
        let hidden = mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(hidden.derived_evaluated, usize::from(shared_reader));
        assert_eq!(hidden.bindings_evaluated, 0);
        assert_eq!(tree.kind(parked), before.as_ref());
        if let Some(peer) = peer {
            store.flush(&mut peer_tree);
            assert_eq!(
                peer_tree.kind(peer),
                Some(&NodeKind::Text("while hidden".into()))
            );
        }

        assert!(store.set(message, "latest".into()));
        assert!(store.set_typed(visible, true));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            tree.style(branch).unwrap().display,
            fret_core::layout::Display::Flex
        );
        assert_eq!(tree.kind(parked), Some(&NodeKind::Text("latest".into())));
        if let Some(peer) = peer {
            store.flush(&mut peer_tree);
            assert_eq!(peer_tree.kind(peer), Some(&NodeKind::Text("latest".into())));
        }
    }
}

#[test]
fn selector_reveal_flushes_parked_derived_values_and_bindings_immediately() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        style (.branch:not([data-revealed])) {
            display: "none"
        }
        computed caption: Value = message ?? "empty"
        template Main {
            box &branch {
                key: "branch"
                class: "branch"
                text &caption {
                    key: "caption"
                    value: caption
                }
            }
        }
    "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let message = store.path("message");
    assert!(store.set(message, "first".into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let branch = tree.find_by_key(mount.root(), "branch").unwrap();
    let label = tree.find_by_key(branch, "caption").unwrap();
    let channel = tree.intern_state_attr_channel("Reveal");

    assert!(!tree.eligibility(branch).is_painted());
    assert!(store.set(message, "while hidden".into()));
    let stats = mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!((stats.derived_evaluated, stats.bindings_evaluated), (0, 0));

    assert!(tree.set_state_attr(branch, channel, "data-revealed", Some("true")));
    let stats = mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.eligibility(branch).is_painted());
    assert_eq!(
        tree.kind(label),
        Some(&NodeKind::Text("while hidden".into()))
    );
    assert_eq!(stats.derived_evaluated, 1);
}

#[test]
fn an_edit_projects_back_to_one_dotted_key_row_without_reexpanding_siblings() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        template Main {
            for row, index in (rows) key (row.meta.id) {
                box {
                    text {
                        value: f"Row {index}"
                    }
                    text_input {
                        value <=> row.name
                    }
                }
            }
        }
    "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let row = |id, name: &str| {
        UiValue::Object(
            std::collections::BTreeMap::from([
                (
                    "meta".into(),
                    UiValue::Object(
                        std::collections::BTreeMap::from([("id".into(), UiValue::I64(id))]).into(),
                    ),
                ),
                ("name".into(), name.into()),
            ])
            .into(),
        )
    };
    assert!(store.set(rows, UiValue::List([row(5, "old"), row(6, "peer")].into())));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [first, second]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    let [index, target]: [_; 2] = tree.children(first).try_into().unwrap();
    assert_eq!(tree.kind(index), Some(&NodeKind::Text("Row 0".into())));
    assert!(tree.edit_bound_value(
        target,
        "value",
        ValueEdit {
            mode: EditMode::Absolute("new".into()),
            phase: EditPhase::Commit,
            trigger: CommitPolicy::Change,
            source_kind: ChangeSource::Keyboard,
        }
    ));
    let Some(UiAction::SetPath {
        path,
        mode: EditMode::Absolute(value),
        ..
    }) = tree.drain_actions().next()
    else {
        panic!("expected a projected write");
    };
    assert!(
        matches!(store.row_projection(path), Some((source, "meta.id", fret_data::ValueKey::I64(5), "name")) if source == rows)
    );
    assert!(store.set(path, value));
    tree.clear_dirty();
    let stats = mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(stats.bindings_evaluated, 1);
    assert_eq!(tree.kind(target), Some(&NodeKind::Text("new".into())));
    assert_eq!(tree.children(mount.root()), &[first, second]);
    assert!(!tree.dirty_nodes().contains(&second));
    assert_eq!(
        store.get(rows),
        Some(&UiValue::List([row(5, "new"), row(6, "peer")].into()))
    );
}
