use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, NodeId, PseudoState, UiAction, UiTree,
    ValueEdit, layout::Length,
};
use fret_data::{DataStore, PathPrivacy, UiValue, parse_blueprint, patch::mount_blueprint};

fn width(tree: &UiTree, id: NodeId) -> Length {
    tree.style(id).unwrap().width
}

#[test]
fn trace_orders_layer_specificity_and_pseudo_rules_under_inline_declarations() {
    let source = r##"
        tokens { accent "#224466"; paint $accent; }
        layer base components
        layer base { style "#probe" { width 10; } }
        layer components {
            style ".probe" { width 20; height 40; }
            style "#probe" { width 30; }
            style "#probe:hover" { width 50; background $paint; }
        }
        template Main { box id=probe class=probe height=60; }
        "##;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let blueprint = parse_blueprint(source).unwrap();
    let mut mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let id = tree.children(mount.root())[0];
    let trace = mount.cascade_trace(&tree, &store, id);
    let width_trace = trace
        .iter()
        .find(|trace| trace.property == "width")
        .unwrap();
    assert_eq!(width(&tree, id), Length::Px(30.0));
    assert_eq!(width_trace.winner, Some(2));
    assert_eq!(
        width_trace
            .declarations
            .iter()
            .map(|rule| (rule.layer.as_deref(), rule.specificity, rule.matches))
            .collect::<Vec<_>>(),
        [
            (Some("base"), (1, 0, 0), true),
            (Some("components"), (0, 1, 0), true),
            (Some("components"), (1, 0, 0), true),
            (Some("components"), (1, 1, 0), false),
        ]
    );
    let span = width_trace.declarations[2].source.unwrap();
    assert_eq!(Some(span), mount.property_source(id, "width"));
    assert!(
        source[span.start..span.start + span.len]
            .trim()
            .starts_with("width 30")
    );
    let height = trace
        .iter()
        .find(|trace| trace.property == "height")
        .unwrap();
    let inline = &height.declarations[height.winner.unwrap()];
    assert_eq!(height.winner, Some(1));
    assert_eq!(inline.selector, None);
    assert_eq!(inline.source, mount.property_source(id, "height"));
    assert_eq!(tree.style(id).unwrap().height, Length::Px(60.0));

    assert!(mount.force_pseudo(&mut tree, &mut store, id, Some(PseudoState::HOVERED)));
    let trace = mount.cascade_trace(&tree, &store, id);
    let width_trace = trace
        .iter()
        .find(|trace| trace.property == "width")
        .unwrap();
    assert_eq!(width_trace.winner, Some(3));
    assert_eq!(
        width_trace.declarations[3].selector.as_deref(),
        Some("#probe:hover")
    );
    assert_eq!(width(&tree, id), Length::Px(50.0));
    let background = trace
        .iter()
        .find(|trace| trace.property == "background")
        .unwrap();
    let tokens = &background.declarations[background.winner.unwrap()].token_dependencies;
    let names = ["$paint", "$accent"].map(|name| mount.namespace().qualify(name));
    assert_eq!(tokens, &names.map(|name| store.find_path(&name).unwrap()));
}

#[test]
fn trace_follows_edge_fallback_and_redacts_private_selector_state() {
    let source = r#"
        style ".item" { padding-top 6; }
        style ".item:hover" { padding "{padding}"; }
        style ".sensitive-class" { height 42; }
        style "box:disabled" { opacity 0.5; }
        template Main {
            box id=edges class=item;
            box id=dynamic class="{variant}";
            text_input id=editor secret=#true value="sensitive text";
            box id=control disabled="{locked}";
        }
        "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let padding = store.path("padding");
    let variant = store.path("variant");
    let locked = store.path("locked");
    assert!(store.set(padding, 8_i64.into()));
    assert!(store.set(variant, "sensitive-class".into()));
    assert!(store.set(locked, true.into()));
    let blueprint = parse_blueprint(source).unwrap();
    let mut mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let [edges, dynamic, editor, control]: [_; 4] = tree.children(mount.root()).try_into().unwrap();
    assert_eq!(tree.style(dynamic).unwrap().height, Length::Px(42.0));
    assert!(mount.cascade_trace(&tree, &store, editor).is_empty());
    assert!(store.set_privacy(variant, PathPrivacy::Secret));
    assert!(mount.cascade_trace(&tree, &store, dynamic).is_empty());
    assert!(!mount.cascade_trace(&tree, &store, control).is_empty());
    assert!(store.set_privacy(locked, PathPrivacy::Secret));
    assert!(mount.cascade_trace(&tree, &store, control).is_empty());
    assert!(mount.force_pseudo(&mut tree, &mut store, edges, Some(PseudoState::HOVERED)));
    let top_trace = |store: &DataStore, tree: &UiTree| {
        mount
            .cascade_trace(tree, store, edges)
            .into_iter()
            .find(|trace| trace.property == "padding-top")
            .unwrap()
    };
    assert_eq!(top_trace(&store, &tree).winner, Some(1));
    assert_eq!(tree.style(edges).unwrap().padding.top, Length::Px(8.0));
    assert!(store.set(padding, false.into()));
    assert_eq!(top_trace(&store, &tree).winner, None);
    store.flush(&mut tree);
    let fallback = top_trace(&store, &tree);
    assert_eq!(fallback.winner, Some(0));
    assert!(fallback.declarations[1].matches);
    assert_eq!(fallback.declarations[1].property, "padding");
    assert_eq!(tree.style(edges).unwrap().padding.top, Length::Px(6.0));
    assert!(store.set_privacy(padding, PathPrivacy::Secret));
    assert_eq!(top_trace(&store, &tree).winner, None);
}

#[test]
fn named_layers_precede_specificity_and_unlayered_rules_precede_named_layers() {
    let source = parse_blueprint(
        r##"
        layer "reset" "base" "components" "overrides"
        layer "overrides" { style ".item" { width 40; } }
        layer "reset" { style "#target.item" { width 10; height 10; } }
        layer "components" { style "#target.item" { width 30; height 30; } }
        style "box" { height 50; }
        layer "base" { style "#target.item" { width 20; height 20; } }
        template Main { box id=target class=item; }
        "##,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let style = tree.style(tree.children(mount.root())[0]).unwrap();
    assert_eq!(
        (style.width, style.height),
        (Length::Px(40.0), Length::Px(50.0))
    );
}

#[test]
fn specificity_precedes_caller_class_and_source_order_resolves_pseudo_ties() {
    let source = parse_blueprint(
        r##"
        layer "components" {
            style ".caller" { width 20; height 20; }
            style ".caller" { width 24; }
            style ".base" { width 10; height 10; }
            style ".base:disabled" { opacity 0.3; }
            style ".base:hover" { opacity 0.7; height 30; }
            style "#target" { height 40; }
        }
        template Control { box id=target class=base; }
        template Main { use Control class="{variant}"; }
        "##,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let variant = store.path("variant");
    assert!(store.set(variant, "caller".into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let id = tree.children(mount.root())[0];
    assert_eq!(width(&tree, id), Length::Px(24.0));
    assert!(mount.force_pseudo(
        &mut tree,
        &mut store,
        id,
        Some(PseudoState::DISABLED | PseudoState::HOVERED),
    ));
    let style = tree.style(id).unwrap();
    assert_eq!(style.height, Length::Px(40.0));
    assert_eq!(style.opacity, 0.7);
    assert!(store.set(variant, "other".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(width(&tree, id), Length::Px(10.0));
}

#[test]
fn inline_binding_still_owns_the_value_subscription_and_edit_target() {
    let source = parse_blueprint(
        r##"
        layer "components" { style "#editor:hover" { value "layer"; } }
        style "#editor:hover" { value "{other}"; }
        template Main { text_input id=editor bind:value="{message}"; }
        "##,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let message = store.path("message");
    assert!(store.set(message, "original".into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let id = tree.children(mount.root())[0];
    tree.set_pseudo_state(id, PseudoState::HOVERED, true);
    let other = store.path("other");
    assert!(store.set(other, "stylesheet".into()));
    assert!(store.set(message, "updated".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        mount.active_prop(&store, id, "value"),
        Some("updated".into())
    );
    let value = UiValue::from("typed");
    assert!(tree.edit_bound_value(
        id,
        "value",
        ValueEdit {
            mode: EditMode::Absolute(value.clone()),
            phase: EditPhase::Commit,
            trigger: CommitPolicy::Change,
            source_kind: ChangeSource::Keyboard,
        },
    ));
    assert!(
        matches!(tree.drain_actions().next(), Some(UiAction::SetPath {
        path, mode: EditMode::Absolute(edited), ..
    }) if path == message && edited == value)
    );
}

#[test]
fn negation_matches_compounds_and_uses_the_highest_argument_specificity() {
    let source = parse_blueprint(
        r##"
        style ".probe:not(.warn:hover, [variant='blocked'], text, ::part(hidden))" { height 21; }
        style ".probe:not([flag])" { min-height 12; }
        style ".probe:not(#missing, .other.other)" { width 30; }
        style ".probe.probe.probe.probe" { width 10; }
        style ".probe:not(.skip, .other)" { max-width 50; }
        style ".probe.probe.probe" { max-width 60; }
        style ".probe:not(box)" { min-width 8; }
        style ".probe:not(:rtl)" { max-height 40; }
        template Main {
            box class="probe warn"
            box class=probe variant=blocked
            text "Label" class=probe flag=#true
            box class=probe part=hidden direction=rtl
        }
        "##,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [warn, blocked, text, hidden]: [NodeId; 4] =
        tree.children(mount.root()).try_into().unwrap();
    let height = |tree: &UiTree, id| tree.style(id).unwrap().height;
    assert_eq!(height(&tree, warn), Length::Px(21.0));
    for id in [blocked, text, hidden] {
        assert_eq!(height(&tree, id), Length::Auto);
    }
    let style = tree.style(warn).unwrap();
    assert_eq!(style.width, Length::Px(30.0));
    assert_eq!(style.max_width, Length::Px(60.0));
    assert_eq!(style.min_height, Length::Px(12.0));
    assert_eq!(style.max_height, Length::Px(40.0));
    assert_eq!(tree.style(text).unwrap().min_height, Length::Auto);
    assert_eq!(tree.style(text).unwrap().min_width, Length::Px(8.0));
    assert_eq!(tree.style(hidden).unwrap().max_height, Length::Auto);
    for (hover, expected) in [(true, Length::Auto), (false, Length::Px(21.0))] {
        tree.set_pseudo_state(warn, PseudoState::HOVERED, hover);
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(height(&tree, warn), expected);
    }
}

#[test]
fn negation_rejects_combinators_nesting_and_malformed_lists() {
    for selector in [
        ":not(.first .second)",
        ":not(.first>.second)",
        ":not(.first+.second)",
        ":not(.first~.second)",
        ":not(:not(:hover))",
        ":not(.first, .second > .third)",
        ":not(.first,)",
        ":not(, .first)",
        ":not()",
        ":not(::before)",
        ":not(::part(parent)::part(child))",
        "box:hot",
    ] {
        let source = parse_blueprint(&format!(r#"style "{selector}" {{ width 12; }}"#)).unwrap();
        let error = source.compile(&[]).unwrap_err();
        assert!(
            error.message.contains("invalid style selector"),
            "{selector}: {error}"
        );
    }
}

#[test]
fn runtime_attributes_match_all_channels_and_only_invalidate_their_node() {
    let source = parse_blueprint(
        r#"
        style "[data-popup-open]" { height 12; }
        style "[data-popup-open='true']" { opacity 0.5; }
        style "[data-popup-open='preview']" { width 30; }
        style ".trigger:not([data-popup-open='true'])" { width 10; }
        style ".trigger:not([data-popup-open])" { height 20; }
        template Main {
            box class=trigger { box class=trigger; }
            box class=trigger data-popup-open=preview
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [trigger, authored]: [NodeId; 2] = tree.children(mount.root()).try_into().unwrap();
    let child = tree.children(trigger)[0];
    let popup_open = "data-popup-open";
    let tooltip = tree.intern_state_attr_channel("Tooltip");
    let popover = tree.intern_state_attr_channel("Popover");
    let appearance = |tree: &UiTree, id| {
        let style = tree.style(id).unwrap();
        (style.opacity, style.width, style.height)
    };
    assert_eq!(
        appearance(&tree, trigger),
        (1.0, Length::Px(10.0), Length::Px(20.0))
    );
    assert_eq!(
        appearance(&tree, authored),
        (1.0, Length::Px(10.0), Length::Px(12.0))
    );
    tree.clear_dirty();
    assert!(tree.set_state_attr(trigger, tooltip, "data-unused", Some("true")));
    assert!(!tree.has_dirty_visuals());

    for channel in [tooltip, popover] {
        assert!(tree.set_state_attr(trigger, channel, popup_open, Some("true")));
    }
    assert!(tree.has_dirty_visuals());
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.dirty_nodes(), &[trigger]);
    assert_eq!(
        appearance(&tree, trigger),
        (0.5, Length::Auto, Length::Px(12.0))
    );
    assert_eq!(
        appearance(&tree, child),
        (1.0, Length::Px(10.0), Length::Px(20.0))
    );

    tree.clear_dirty();
    assert!(tree.clear_state_attr_channel(trigger, tooltip));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.dirty_nodes().is_empty());
    assert_eq!(tree.state_attr(trigger, popup_open), Some("true"));

    assert!(tree.set_state_attr(trigger, tooltip, popup_open, Some("preview")));
    assert_eq!(tree.state_attr(trigger, popup_open), Some("preview"));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        appearance(&tree, trigger),
        (0.5, Length::Px(30.0), Length::Px(12.0))
    );
    assert!(tree.set_state_attr(authored, popover, popup_open, Some("true")));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        appearance(&tree, authored),
        (0.5, Length::Px(30.0), Length::Px(12.0))
    );

    assert!(tree.set_state_attr(trigger, popover, popup_open, None));
    assert!(tree.clear_state_attr_channel(trigger, tooltip));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        appearance(&tree, trigger),
        (1.0, Length::Px(10.0), Length::Px(20.0))
    );
}

#[test]
fn widened_pseudo_states_match_independently_through_reconciliation() {
    let source = parse_blueprint(
        r#"
        style "box:starting:ending:empty:placeholder-shown:dragging:resizing" { opacity 0.5; }
        template Main { box; }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let id = tree.children(mount.root())[0];
    let states = [
        PseudoState::STARTING,
        PseudoState::ENDING,
        PseudoState::EMPTY,
        PseudoState::PLACEHOLDER_SHOWN,
        PseudoState::DRAGGING,
        PseudoState::RESIZING,
    ];
    for (index, flag) in states.into_iter().enumerate() {
        assert_eq!(flag.bits(), 1 << (16 + index));
        tree.set_pseudo_state(id, flag, true);
    }
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(id).unwrap().opacity, 0.5);
    for flag in states {
        tree.set_pseudo_state(id, flag, false);
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.style(id).unwrap().opacity, 1.0);
        tree.set_pseudo_state(id, flag, true);
    }
}

#[test]
fn malformed_layers_are_diagnosed_at_their_declaration() {
    for source in [
        "layer",
        "layer first second {}",
        "layer first { box; }",
        "layer first { layer second; }",
    ] {
        assert!(parse_blueprint(source).is_err(), "{source}");
    }
    for source in [r#"layer "invalid name""#, "layer components rank=4"] {
        let error = parse_blueprint(source).unwrap().compile(&[]).unwrap_err();
        assert!(error.message.contains("layer name"), "{error}");
    }
}

#[test]
fn empty_layer_block_does_not_invert_explicit_layer_order() {
    let source = parse_blueprint(
        r#"
        layer "overrides" {}
        layer "base" "overrides"
        layer "base" { style ".item" { width 20; } }
        layer "overrides" { style ".item" { width 40; } }
        template Main { box class=item; }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    assert_eq!(
        width(&tree, tree.children(mount.root())[0]),
        Length::Px(40.0)
    );
}

#[test]
fn not_selector_inherits_outer_tag_for_attribute_aliases() {
    let source = parse_blueprint(
        r#"
        style "text" { width 10; }
        style "text:not([label='Hello'])" { width 99; }
        template Main {
            text label="Hello"
            text label="World"
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let children = tree.children(mount.root());
    assert_eq!(width(&tree, children[0]), Length::Px(10.0));
    assert_eq!(width(&tree, children[1]), Length::Px(99.0));
}

#[test]
fn hdr_darken_uses_raw_oklch_lightness_delta() {
    use fret_data::{
        PathId,
        expr::{CompiledExpr, EvalScratch},
    };
    use fret_render::Color;

    let expr = CompiledExpr::compile_expr("darken(hdr, 0.5)", |_| PathId(1)).unwrap();
    let values = [
        UiValue::Null,
        UiValue::Color(Color::from_linear(8.0, 8.0, 8.0, 1.0)),
    ];
    let UiValue::Color(out) = expr.evaluate(&values, None, &mut EvalScratch::default(), None)
    else {
        panic!("expected color");
    };
    // Raw OKLCH lightness of linear (8, 8, 8) is 2.0; subtracting 0.5 yields L = 1.5 -> 1.5^3 = 3.375.
    assert!((out.r - 3.375).abs() < 1e-3, "got {out:?}");
    assert!((out.g - 3.375).abs() < 1e-3, "got {out:?}");
    assert!((out.b - 3.375).abs() < 1e-3, "got {out:?}");
    assert_eq!(out.a, 1.0);
}
