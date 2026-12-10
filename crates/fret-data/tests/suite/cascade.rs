use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, NodeId, PseudoState, UiAction, UiTree,
    ValueEdit, layout::Length,
};
use fret_data::{DataStore, PathPrivacy, UiValue, parse_blueprint, patch::mount_blueprint};

fn width(tree: &UiTree, id: NodeId) -> Length {
    tree.style(id).unwrap().width
}

#[test]
fn numeric_facts_match_literals_in_their_declared_type() {
    let source = r#"@fret(1)
@style-facts {
    score: Number
    rank: Int
}
extern host_number: Number = "host.number"
style (.score[score=1]) { opacity: 0.5 }
style (.score[score=1.5]) { opacity: 0.25 }
style (.rank[rank=1][score=1.0]) { opacity: 0.75 }
template Main {
    box @fact(score, 1.0) { class: "score" }
    box @fact(score, host_number) { class: "score" }
    box @fact(score, 1) @fact(rank, 1) { class: "rank" }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let number = store.path("host.number");
    assert!(store.set(number, 1.into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let [literal, bound, rank]: [NodeId; 3] = tree.children(mount.root()).try_into().unwrap();
    let opacity = |tree: &UiTree, node| tree.style(node).unwrap().opacity;
    assert_eq!(
        [literal, bound, rank].map(|node| opacity(&tree, node)),
        [0.5, 0.5, 0.75]
    );
    for (value, expected) in [(1.5.into(), 0.25), (2.0.into(), 1.0), (1.0.into(), 0.5)] {
        assert!(store.set(number, value));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(opacity(&tree, bound), expected);
    }
}

#[test]
fn trace_orders_layer_specificity_and_pseudo_rules_under_inline_declarations() {
    let source = r#"
@fret(1)

@tokens {
    accent: #224466
    paint: $(accent)
}
layer base {
    style (&probe) {
        opacity: 0.1
    }
}
layer components {
    style (.probe) {
        opacity: 0.2
        height: 40px
    }
    style (&probe) {
        opacity: 0.3
    }
    style (&probe:hover) {
        opacity: 0.5
        background: $(paint)
    }
}
template Main {
    box &probe {
        class: "probe"
        height: 60px
    }
}
        "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let blueprint = parse_blueprint(source).unwrap();
    let mut mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let id = tree.children(mount.root())[0];
    let trace = mount.cascade_trace(&tree, &store, id);
    let opacity_trace = trace
        .iter()
        .find(|trace| trace.property == "opacity")
        .unwrap();
    assert_eq!(tree.style(id).unwrap().opacity, 0.3);
    assert_eq!(opacity_trace.winner, Some(3));
    assert_eq!(
        opacity_trace
            .declarations
            .iter()
            .map(|rule| (
                rule.layer.as_deref(),
                rule.selector.as_deref(),
                rule.matches
            ))
            .collect::<Vec<_>>(),
        [
            (Some("base"), Some("&probe"), true),
            (Some("components"), Some("&probe:hover"), false),
            (Some("components"), Some(".probe"), true),
            (Some("components"), Some("&probe"), true),
        ]
    );
    let span = opacity_trace.declarations[opacity_trace.winner.unwrap()]
        .source
        .unwrap();
    assert_eq!(Some(span), mount.property_source(id, "opacity"));
    assert!(
        source[span.start..span.start + span.len]
            .trim()
            .contains("0.3")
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
    let opacity_trace = trace
        .iter()
        .find(|trace| trace.property == "opacity")
        .unwrap();
    assert_eq!(opacity_trace.winner, Some(3));
    assert_eq!(
        opacity_trace.declarations[3].selector.as_deref(),
        Some("&probe:hover")
    );
    assert_eq!(tree.style(id).unwrap().opacity, 0.5);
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
        @fret(1)

        extern variant: "sensitive-class" | ""
        style (.item) {
            padding-top: 6px
        }
        style (.item.override) {
            padding: padding
        }
        style (.sensitive-class) {
            height: 42px
        }
        style (box:disabled) {
            opacity: 0.5
        }
        template Main {
            box &edges {
                class: override_edges ? "item override" : "item"
            }
            box &dynamic {
                class: variant
            }
            text_input &editor {
                secret: true
                value: "sensitive text"
            }
            box &control {
                disabled: locked
            }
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
    let override_edges = store.path("override_edges");
    assert!(store.set(override_edges, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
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
        r#"
        @fret(1)

        // Legacy layer order: reset, base, components, overrides
        layer overrides {
            style (.item) {
                width: 40px
            }
        }
        layer reset {
            style (&target.item) {
                width: 10px
                height: 10px
            }
        }
        layer components {
            style (&target.item) {
                width: 30px
            }
        }
        style (box) {
            height: 50px
        }
        layer base {
            style (&target.item) {
                width: 20px
                height: 20px
            }
        }
        template Main {
            box &target {
                class: "item"
            }
        }
        "#,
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
fn refined_selectors_precede_base_and_source_order_resolves_pseudo_ties() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        extern variant: "caller" | "other"
        layer components {
            style (.base) {
                width: 10px
                height: 10px
            }
            style (.caller) {
                width: 20px
                height: 20px
            }
            style (.caller) {
                width: 24px
            }
            style (.base:disabled) {
                opacity: 0.3
            }
            style (.base:hover) {
                opacity: 0.7
            }
            style (&target.base) {
                height: 40px
            }
        }
        template Control {
            param class: "caller" | "other"
            box &target {
                class: "base"
            }
        }
        template Main {
            Control(class: variant)
        }
        "#,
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
        r#"
        @fret(1)

        layer components {
            style (&editor:focus) {
                value: "layer"
            }
        }
        style (&editor:focus) {
            value: other
        }
        template Main {
            text_input &editor {
                value <=> message
            }
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let message = store.path("message");
    assert!(store.set(message, "original".into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let id = tree.children(mount.root())[0];
    assert!(tree.set_focus_for_seat(mount.root(), fret_core::SeatId::PRIMARY, id));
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
fn negation_matches_compounds_and_uses_one_refined_tier() {
    let source = parse_blueprint(
        r#"
@fret(1)

@style-facts {
    variant: String
    flag: Bool
}
style (.probe:not(.warn:hover, [variant="blocked"], .label, .hidden)) {
    opacity: 0.21
}
style (.probe:not([flag])) {
    min-height: 12px
}
style (.probe:not(.missing, .other.other)) {
    width: 30px
}
style (.probe.probe.probe.probe) {
    width: 10px
}
style (.probe:not(.skip, .other)) {
    max-width: 50px
}
style (.probe.probe.probe) {
    max-width: 60px
}
style (.probe:not(.panel)) {
    min-width: 8px
}
style (.probe:not(:rtl)) {
    max-height: 40px
}
template Main {
    box {
        class: "probe panel warn"
    }
    box @fact(variant, "blocked") {
        class: "probe panel"
    }
    text @fact(flag, true) {
        value: "Label"
        class: "probe label"
    }
    box {
        class: "probe panel hidden"
        direction: "rtl"
    }
}
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [warn, blocked, text, hidden]: [NodeId; 4] =
        tree.children(mount.root()).try_into().unwrap();
    let opacity = |tree: &UiTree, id| tree.style(id).unwrap().opacity;
    assert_eq!(opacity(&tree, warn), 0.21);
    for id in [blocked, text, hidden] {
        assert_eq!(opacity(&tree, id), 1.0);
    }
    let style = tree.style(warn).unwrap();
    assert_eq!(style.width, Length::Px(10.0));
    assert_eq!(style.max_width, Length::Px(60.0));
    assert_eq!(style.min_height, Length::Px(12.0));
    assert_eq!(style.max_height, Length::Px(40.0));
    assert_eq!(tree.style(text).unwrap().min_height, Length::Auto);
    assert_eq!(tree.style(text).unwrap().min_width, Length::Px(8.0));
    assert_eq!(tree.style(hidden).unwrap().max_height, Length::Auto);
    for (hover, expected) in [(true, 1.0), (false, 0.21)] {
        tree.set_pseudo_state(warn, PseudoState::HOVERED, hover);
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(opacity(&tree, warn), expected);
    }
}

#[test]
fn negation_rejects_combinators_nesting_and_malformed_lists() {
    for selector in [
        ":not(.first .second)",
        ":not(.first>.second)",
        ":not(.first~.second)",
        ":not(:not(:hover))",
        ":not(.first, .second > .third)",
        ":not(, .first)",
        ":not()",
        ":not(::before)",
        ":not(::part(parent)::part(child))",
        ":hot",
    ] {
        let error = parse_blueprint(&format!(
            "@fret(1)\nstyle (box{selector}) {{ opacity: 0.5; }}"
        ))
        .and_then(|source| source.compile(&[]))
        .unwrap_err();
        assert!(
            error.span.start > "@fret(1)\nstyle (".len(),
            "{selector}: {error}"
        );
    }
}

#[test]
fn rtl_tracks_effective_layout_direction_in_mixed_subtrees() {
    use fret_core::layout::{Direction, LayoutPass, ViewportMetrics};

    let source = parse_blueprint(
        r#"@fret(1)
        extern flow: String
        style (.region) { direction: flow }
        style (.sample:rtl) { opacity: 0.25 }
        style (.sample:not(:rtl)) { opacity: 0.75 }
        template Sample {
            box { class: "sample"; width: 20px; margin-start: 12px; }
        }
        template Main {
            col { key: "changing"; class: "region"; width: 100px; align-items: "start";
                Sample &inherited
                col { key: "ltr"; direction: "ltr"; Sample &isolated }
            }
            col { key: "sibling"; direction: "rtl"; Sample &sibling_item }
        }"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let dir = store.path("flow");
    assert!(store.set(dir, "rtl".into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let changing = tree.find_by_key(mount.root(), "changing").unwrap();
    let ltr = tree.find_by_key(mount.root(), "ltr").unwrap();
    let sibling = tree.find_by_key(mount.root(), "sibling").unwrap();
    let inherited = tree.children(changing)[0];
    let isolated = tree.children(ltr)[0];
    let sibling_item = tree.children(sibling)[0];
    let opacity = |tree: &UiTree, node| tree.style(node).unwrap().opacity;
    let offset = |tree: &mut UiTree| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])));
        tree.bounds(inherited).unwrap().x - tree.bounds(changing).unwrap().x
    };
    assert_eq!(opacity(&tree, inherited), 0.25);
    assert_eq!(offset(&mut tree), 68.0);
    assert_eq!(opacity(&tree, isolated), 0.75);
    assert_eq!(opacity(&tree, sibling_item), 0.25);

    for (dir_value, expected, start) in [("ltr", 0.75, 12.0), ("inherit", 0.75, 12.0)] {
        assert!(store.set(dir, dir_value.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(opacity(&tree, inherited), expected);
        assert_eq!(offset(&mut tree), start);
        assert_eq!(opacity(&tree, isolated), 0.75);
        assert_eq!(opacity(&tree, sibling_item), 0.25);
    }
    tree.set_root_language(Direction::Rtl, None);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(opacity(&tree, inherited), 0.25);
    assert_eq!(offset(&mut tree), 68.0);
    assert_eq!(opacity(&tree, isolated), 0.75);
    assert_eq!(opacity(&tree, sibling_item), 0.25);
}

#[test]
fn a_child_mount_inherits_direction_in_the_same_publication_as_its_parent() {
    let parent = parse_blueprint(
        r#"@fret(1)
        extern flow: String
        template Main { col { direction: flow } }"#,
    )
    .unwrap();
    let child = parse_blueprint(
        r#"@fret(1)
        style (.sample:rtl) { opacity: 0.25 }
        style (.sample:not(:rtl)) { opacity: 0.75 }
        template Main { box { class: "sample" } }"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let flow = store.path("flow");
    assert!(store.set(flow, "ltr".into()));
    let mut parent = mount_blueprint(&mut tree, &mut store, parent, "Main", None).unwrap();
    let mut child = mount_blueprint(&mut tree, &mut store, child, "Main", None).unwrap();
    let container = tree.children(parent.root())[0];
    let node = tree.children(child.root())[0];
    tree.append_child(container, child.root()).unwrap();

    for (direction, opacity) in [("rtl", 0.25), ("ltr", 0.75)] {
        assert!(store.set(flow, direction.into()));
        store
            .flush_mounts(&mut tree, [&mut child, &mut parent])
            .unwrap();
        assert_eq!(tree.style(node).unwrap().opacity, opacity);
    }
}

#[test]
fn rtl_rematches_descendants_when_a_bound_class_changes_direction() {
    let source = parse_blueprint(
        r#"@fret(1)
        extern reverse: Bool
        style (.reverse) { direction: "rtl" }
        style (.sample:rtl) { opacity: 0.25 }
        style (.sample:not(:rtl)) { opacity: 0.75 }
        template Main {
            col { class: reverse ? "reverse" : ""; box { class: "sample" } }
        }"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let reverse = store.path("reverse");
    assert!(store.set(reverse, false.into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let sample = tree.children(tree.children(mount.root())[0])[0];

    for (value, expected) in [(false, 0.75), (true, 0.25), (false, 0.75)] {
        let _ = store.set(reverse, value.into());
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.style(sample).unwrap().opacity, expected);
    }
}

#[test]
fn rtl_follows_layer_layout_parent_changes() {
    use fret_core::layout::{Direction, LayoutPass, ViewportMetrics};

    let source = parse_blueprint(
        r#"@fret(1)
        extern placement: String
        style (.sample:rtl) { opacity: 0.25 }
        style (.sample:not(:rtl)) { opacity: 0.75 }
        template Main {
            col { direction: "rtl";
                col { layer: "persistent"; placement: placement;
                    key: "panel"; width: 100px; height: 40px; align-items: "start";
                    box { class: "sample"; width: 20px; height: 20px; margin-start: 12px; }
                }
            }
        }"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let placement = store.path("placement");
    assert!(store.set(placement, "viewport-center".into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let panel = tree.find_by_key(mount.root(), "panel").unwrap();
    let child = tree.children(panel)[0];
    let check = |tree: &mut UiTree, expected_opacity, expected_offset| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])));
        let offset = tree.bounds(child).unwrap().x - tree.bounds(panel).unwrap().x;
        assert_eq!(offset, expected_offset);
        assert_eq!(tree.style(child).unwrap().opacity, expected_opacity);
    };
    check(&mut tree, 0.75, 12.0);
    tree.set_root_language(Direction::Rtl, None);
    mount.flush(&mut tree, &mut store).unwrap();
    check(&mut tree, 0.25, 68.0);
    tree.set_root_language(Direction::Ltr, None);
    mount.flush(&mut tree, &mut store).unwrap();
    check(&mut tree, 0.75, 12.0);

    assert!(store.set(placement, "".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    check(&mut tree, 0.25, 68.0);
}

#[test]
fn runtime_attributes_match_all_channels_and_only_invalidate_their_node() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        style (.trigger[data-popup-open]) {
            height: 12px
        }
        style (.trigger[data-popup-open="true"]) {
            opacity: 0.5
        }
        style (.trigger[data-popup-open="preview"]) {
            width: 30px
        }
        style (.trigger:not([data-popup-open="true"])) {
            width: 10px
        }
        style (.trigger:not([data-popup-open])) {
            height: 20px
        }
        template Main {
            box {
                class: "trigger"
                box {
                    class: "trigger"
                }
            }
            box {
                class: "trigger"
                data-popup-open: "preview"
            }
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
        @fret(1)

        style (box:starting:ending:empty:placeholder-shown:dragging:resizing) {
            opacity: 0.5
        }
        template Main {
            box
        }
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
    for declaration in [
        "layer",
        "layer invalid {}",
        "layer base { box; }",
        "layer base { layer overrides {} }",
    ] {
        let source = format!("@fret(1)\n{declaration}");
        let error = parse_blueprint(&source).unwrap_err();
        assert_eq!(error.diagnostics[0].line, 2, "{error}");
    }
}

#[test]
fn empty_layer_block_does_not_invert_explicit_layer_order() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        layer overrides {
        }
        // Legacy layer order: base, overrides
        layer base {
            style (.item) {
                width: 20px
            }
        }
        layer overrides {
            style (.item) {
                width: 40px
            }
        }
        template Main {
            box {
                class: "item"
            }
        }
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
        @fret(1)

        style (text) {
            width: 10px
        }
        style (text:not([label="Hello"])) {
            width: 99px
        }
        template Main {
            text {
                label: "Hello"
            }
            text {
                label: "World"
            }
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
